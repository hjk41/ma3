//! Independent Scheme B state/reload and filesystem boundary contracts.
use ma3::sync_client;
use serde_json::json;
use sha2::{Digest,Sha256};
use axum::{Json,Router,routing::get};

struct Fixture { address:String, server:tokio::task::JoinHandle<()> }
impl Fixture { fn uri(&self)->String { self.address.clone() } }
impl Drop for Fixture { fn drop(&mut self) { self.server.abort(); } }

async fn fixture(manifest_path:&str,contents:&str)->Fixture {
    let digest=format!("{:x}",Sha256::digest(contents.as_bytes()));
    let manifest=json!({
            "skill_bundle_version":"1.6.1","tool_schema_version":"ma3.mcp.v2","sync_tooling_version":"1.6.1",
            "files":[{"path":manifest_path,"url":"/client/test-asset","sha256":digest}]
        });
    let contents=contents.to_owned();
    let app=Router::new()
        .route("/client/manifest.json",get(move ||{let value=manifest.clone();async move {Json(value)}}))
        .route("/client/test-asset",get(move ||{let value=contents.clone();async move {value}}));
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address=format!("http://{}",listener.local_addr().unwrap());
    Fixture{address,server:tokio::spawn(async move {axum::serve(listener,app).await.unwrap();})}
}

#[tokio::test]
async fn fresh_sync_uses_the_install_root_state_and_requires_initial_mcp_reload(){
    let server=fixture("mcp-tools.json","{\"tools\":[]}").await;
    let tmp=tempfile::tempdir().unwrap();let install=tmp.path().join("agent-client");
    sync_client::sync(&server.uri(),&install,None,false).await.unwrap();
    let state_path=install.join("ma3-client.json");
    assert!(state_path.exists(),"default Scheme B state belongs directly in MA3_CLIENT_INSTALL_DIR");
    let state:serde_json::Value=serde_json::from_slice(&std::fs::read(state_path).unwrap()).unwrap();
    assert_eq!(state["mcp_reload_required"],true,"first install must request schema/tool reload");
}

#[tokio::test]
async fn same_version_changed_tool_schema_hash_still_requests_reload(){
    let old=fixture("mcp-tools.json","{\"tools\":[]}").await;
    let new=fixture("mcp-tools.json","{\"tools\":[{\"name\":\"changed\"}]}").await;
    let tmp=tempfile::tempdir().unwrap();let install=tmp.path().join("agent-client");
    let state=tmp.path().join("state.json");
    sync_client::sync(&old.uri(),&install,Some(&state),false).await.unwrap();
    let check=sync_client::check(&new.uri(),&install,Some(&state)).await.unwrap();
    assert_eq!(check["mcp_reload_required"],true,"tool hash changes count even if version strings stay the same");
    assert_eq!(check["update_required"],true);
    sync_client::sync(&new.uri(),&install,Some(&state),false).await.unwrap();
    let stored:serde_json::Value=serde_json::from_slice(&std::fs::read(state).unwrap()).unwrap();
    assert_eq!(stored["mcp_reload_required"],true);
}

#[tokio::test]
async fn manifest_paths_cannot_escape_the_install_directory(){
    let tmp=tempfile::tempdir().unwrap();let install=tmp.path().join("agent-client");
    for manifest_path in ["../outside.txt",tmp.path().join("absolute.txt").to_str().unwrap()] {
        let server=fixture(manifest_path,"must stay within installation").await;
        let _=sync_client::sync(&server.uri(),&install,None,false).await;
        assert!(!tmp.path().join("outside.txt").exists(),"manifest traversal escaped installation root");
        assert!(!tmp.path().join("absolute.txt").exists(),"absolute manifest path escaped installation root");
    }
}
