mod mcp_support;

use std::fs;
use std::path::PathBuf;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use mcp_support::{initialize, request, rpc, setup};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

fn snapshot_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots")
        .join(name)
}

fn assert_snapshot(name: &str, actual: &str) {
    let path = snapshot_path(name);
    if std::env::var("UPDATE_SNAPSHOTS").as_deref() == Ok("1") {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!(
            "missing snapshot {}; run with UPDATE_SNAPSHOTS=1",
            path.display()
        )
    });
    assert_eq!(actual, expected, "snapshot {} changed", path.display());
}

#[sqlx::test(migrations = false)]
async fn tools_list_snapshot(pool: PgPool) {
    let env = setup(pool).await;
    let response = rpc(env.app, request(1, "tools/list", json!({})), None, None).await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.body.unwrap();
    let pretty = format!(
        "{}\n",
        serde_json::to_string_pretty(&body["result"]).unwrap()
    );
    assert_snapshot("tools_list.json", &pretty);
}

#[sqlx::test(migrations = false)]
async fn instructions_snapshot(pool: PgPool) {
    let env = setup(pool).await;
    let response = initialize(env.app, "2025-11-25", None).await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.body.unwrap();
    let instructions = body["result"]["instructions"].as_str().unwrap();
    assert_snapshot("instructions.txt", instructions);
}

#[sqlx::test(migrations = false)]
async fn initialize_negotiates_supported_versions(pool: PgPool) {
    let env = setup(pool).await;
    for version in ["2025-11-25", "2025-06-18", "2025-03-26"] {
        let response = initialize(env.app.clone(), version, Some(("agent", "1.0"))).await;
        assert_eq!(response.status, StatusCode::OK);
        let body = response.body.unwrap();
        assert_eq!(body["result"]["protocolVersion"], version);
        assert_eq!(body["result"]["serverInfo"]["name"], "ma3");
        assert_eq!(body["result"]["serverInfo"]["title"], "ma3");
        assert_eq!(
            body["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
        assert!(response.headers.get("mcp-session-id").is_some());
    }

    let unknown = initialize(env.app, "2000-01-01", None).await;
    assert_eq!(
        unknown.body.unwrap()["result"]["protocolVersion"],
        "2025-11-25"
    );
}

#[sqlx::test(migrations = false)]
async fn protocol_errors_and_get(pool: PgPool) {
    let env = setup(pool).await;

    let unknown = rpc(
        env.app.clone(),
        request(9, "no/such/method", json!({})),
        Some(&env.key),
        None,
    )
    .await;
    assert_eq!(unknown.status, StatusCode::OK);
    assert_eq!(unknown.body.unwrap()["error"]["code"], -32601);

    let batch = rpc(
        env.app.clone(),
        json!([request(1, "ping", json!({}))]),
        None,
        None,
    )
    .await;
    assert_eq!(batch.status, StatusCode::OK);
    assert_eq!(batch.body.unwrap()["error"]["code"], -32600);

    let ping = rpc(env.app.clone(), request(1, "ping", json!({})), None, None).await;
    assert_eq!(ping.status, StatusCode::OK);
    assert_eq!(ping.body.unwrap()["result"], json!({}));

    let get = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/mcp")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(get.headers().get("allow").unwrap(), "POST");

    let notification = rpc(
        env.app,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        None,
        None,
    )
    .await;
    assert_eq!(notification.status, StatusCode::ACCEPTED);
    assert!(notification.body.is_none());
}

#[sqlx::test(migrations = false)]
async fn tools_list_is_open_but_other_calls_need_auth(pool: PgPool) {
    let env = setup(pool).await;

    let list = rpc(
        env.app.clone(),
        request(1, "tools/list", json!({})),
        None,
        None,
    )
    .await;
    assert_eq!(list.status, StatusCode::OK);
    let tools = list.body.unwrap()["result"]["tools"].clone();
    let names: Vec<&str> = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "ma3_search",
            "ma3_get",
            "ma3_write",
            "ma3_attest",
            "ma3_manage",
            "ma3_whoami",
            "ma3_send_feedback"
        ]
    );

    let denied = mcp_support::tools_call(
        env.app.clone(),
        "not-a-real-key",
        None,
        "ma3_whoami",
        json!({}),
    )
    .await;
    assert_eq!(denied.status, StatusCode::UNAUTHORIZED);
    let challenge = denied
        .headers
        .get("www-authenticate")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(challenge.starts_with("Bearer resource_metadata="));
    assert_eq!(denied.body.unwrap()["error"]["code"], -32001);

    let empty = env
        .app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(empty.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], -32600);
}
