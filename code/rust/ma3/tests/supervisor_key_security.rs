//! Independent real HTTP key capability, credential precedence and CSRF checks.
use axum::{body::{Body, to_bytes}, http::{Request, StatusCode, HeaderMap}};
use ma3::{config::Config, server::{AppState, build_state, router}};
use secrecy::SecretString;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn fixture(dev: bool) -> (AppState, axum::Router, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let mut config = Config::from_env().unwrap();
    config.database_url = SecretString::from(format!("sqlite:///{}", directory.path().join("keys.db").display()));
    config.local_auth = true;
    config.local_auth_open_registration = true;
    config.bootstrap_selfhost = false;
    config.disable_embeddings = true;
    config.embedding_api_key = None;
    config.rate_limit_enabled = false;
    config.dev_auth = dev;
    config.dev_api_key = SecretString::from("supervisor-explicit-dev-only".to_owned());
    config.writer_api_keys.clear();
    config.maintainer_api_keys.clear();
    config.public_base_url = Some("http://fixture.invalid".parse().unwrap());
    config.api_key_encryption_secret = SecretString::from("supervisor-key-fixture-only".to_owned());
    let state = build_state(config).await.unwrap();
    (state.clone(), router(state), directory)
}

async fn send(app: &axum::Router, request: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1024*1024).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn register(app: &axum::Router, username: &str) -> Value {
    let (status, _, value) = send(app, Request::post("/api/auth/register")
        .header("content-type", "application/json")
        .body(Body::from(json!({"username":username,"display_name":username,
            "password":"supervisor-password-123","api_key":{"label":"initial"}}).to_string())).unwrap()).await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    value["api_key"].clone()
}

async fn login(app: &axum::Router, username: &str) -> String {
    let (status, headers, _) = send(app, Request::post("/auth/login")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(format!("username={username}&password=supervisor-password-123"))).unwrap()).await;
    assert!(status.is_redirection());
    headers.get_all("set-cookie").iter().filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("ma3_session=")).unwrap().split(';').next().unwrap().to_owned()
}

#[tokio::test]
async fn updating_an_owned_key_cannot_grant_another_users_private_library() {
    let (state, app, _directory) = fixture(false).await;
    register(&app, "ownerqa").await;
    let bob = register(&app, "memberqa").await;
    sqlx::query("INSERT INTO libraries(id,org_id,name,visibility,kind,owner_principal_id) VALUES ('secret-other','org_default','secret','private','custom','user:local:ownerqa')")
        .execute(&state.db.pool).await.unwrap();
    let key = bob["plaintext_key"].as_str().unwrap();
    let id = bob["key_id"].as_str().unwrap();
    let before = ma3::repo::key_grants(&state.db, id).await.unwrap();
    let (status, _, value) = send(&app, Request::patch(format!("/api/keys/{id}"))
        .header("x-api-key", key).header("content-type", "application/json")
        .body(Body::from(json!({"grants":[{"library_id":"secret-other","role":"writer"}]}).to_string())).unwrap()).await;
    assert!(matches!(status, StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN), "{status}: {value}");
    assert_eq!(ma3::repo::key_grants(&state.db, id).await.unwrap(), before,
        "rejecting an invalid grant must preserve every existing capability atomically");
}

#[tokio::test]
async fn deleted_key_removes_grants_and_cannot_fall_back_to_a_valid_browser_session() {
    let (state, app, _directory) = fixture(false).await;
    let key = register(&app, "deleteqa").await;
    let cookie = login(&app, "deleteqa").await;
    let id = key["key_id"].as_str().unwrap();
    let (status, _, value) = send(&app, Request::delete(format!("/api/keys/{id}"))
        .header("host", "fixture.invalid").header("origin", "http://fixture.invalid")
        .header("cookie", &cookie).body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(ma3::repo::key_grants(&state.db, id).await.unwrap().is_empty());
    let (status, _, value) = send(&app, Request::post("/mcp")
        .header("cookie", &cookie).header("x-api-key", key["plaintext_key"].as_str().unwrap())
        .header("content-type", "application/json").body(Body::from(json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ma3_whoami","arguments":{}}
        }).to_string())).unwrap()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED,
        "an explicitly invalid credential must not inherit a different auth mechanism: {value}");
}

#[tokio::test]
async fn dev_mode_has_no_hardcoded_writer_test_key_exception() {
    let (_state, app, _directory) = fixture(true).await;
    let (status, _, value) = send(&app, Request::post("/mcp")
        .header("x-api-key", "writer-test-key").header("content-type", "application/json")
        .body(Body::from(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"ma3_context","arguments":{"problem":"synthetic guard question","task_type":"debug_network"}
        }}).to_string())).unwrap()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "only configured credentials authenticate: {value}");
}

#[tokio::test]
async fn ui_form_accepts_same_origin_referer_and_rejects_foreign_origin_or_missing_headers() {
    let (_state, app, _directory) = fixture(false).await;
    register(&app, "refererqa").await;
    let cookie = login(&app, "refererqa").await;
    for (origin, referer, expected) in [
        (None, Some("http://fixture.invalid/ui/keys/"), StatusCode::SEE_OTHER),
        (None, Some("https://evil.invalid/ui/keys/"), StatusCode::FORBIDDEN),
        (Some("https://evil.invalid"), Some("http://fixture.invalid/ui/keys/"), StatusCode::FORBIDDEN),
        (None, None, StatusCode::FORBIDDEN),
    ] {
        let mut request = Request::post("/ui/keys/create").header("host", "fixture.invalid")
            .header("cookie", &cookie).header("content-type", "application/x-www-form-urlencoded");
        if let Some(origin) = origin { request = request.header("origin", origin); }
        if let Some(referer) = referer { request = request.header("referer", referer); }
        let (status, _, value) = send(&app, request.body(Body::from(
            "label=referer-form&grant_personal=writer&grant_community=writer")).unwrap()).await;
        assert_eq!(status, expected, "origin={origin:?} referer={referer:?}: {value}");
    }
}
