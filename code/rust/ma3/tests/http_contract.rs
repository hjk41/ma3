//! End-to-end HTTP/MCP contract checks against an in-process Axum router.
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use ma3::{
    config::Config,
    server::{AppState, build_state, router},
};
use secrecy::SecretString;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn state() -> AppState {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("ma3.db");
    std::mem::forget(directory);
    let mut config = Config::from_env().unwrap();
    config.database_url = SecretString::from(format!("sqlite:///{}", path.display()));
    config.local_auth = true;
    config.local_auth_open_registration = true;
    config.disable_embeddings = true;
    config.embedding_api_key = None;
    config.bootstrap_selfhost = false;
    config.rate_limit_enabled = true;
    config.api_key_encryption_secret = SecretString::from("http-contract-secret".to_owned());
    config.public_base_url = None;
    build_state(config).await.unwrap()
}

async fn send(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn json_request(method: &str, uri: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn key_request(method: &str, uri: &str, key: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-api-key", key)
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn register(app: &axum::Router) -> String {
    let (status, value) = send(
        app,
        json_request(
            "POST",
            "/api/auth/register",
            json!({
                "username": "alice",
                "password": "password123",
                "display_name": "Alice",
                "api_key": {"label": "laptop"}
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    value["api_key"]["plaintext_key"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn health_is_public_and_reports_local_auth() {
    let state = state().await;
    let app = router(state);
    let (status, value) = send(
        &app,
        Request::builder()
            .uri("/healthz")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["status"], "ok");
    assert!(value["features"]
        .as_array()
        .unwrap()
        .iter()
        .any(|feature| feature == "local_auth"));
}

#[tokio::test]
async fn register_me_and_key_management_work_together() {
    let state = state().await;
    let app = router(state);
    let key = register(&app).await;
    let (status, me) = send(
        &app,
        key_request("GET", "/api/me", &key, Value::Null),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["principal_id"], "user:local:alice");
    assert_eq!(me["plan_code"], "free");
    let (status, keys) = send(
        &app,
        key_request("GET", "/api/keys", &key, Value::Null),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{keys}");
    assert_eq!(keys["keys"].as_array().unwrap().len(), 1);
    let (status, created) = send(
        &app,
        key_request(
            "POST",
            "/api/keys",
            &key,
            json!({"label": "second", "grants": [{"library_id": "lib_default", "role": "writer"}]}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert!(created["plaintext_key"]
        .as_str()
        .unwrap()
        .starts_with("ma3k_"));
}

#[tokio::test]
async fn mcp_report_then_context_returns_the_record() {
    let state = state().await;
    let app = router(state);
    let key = register(&app).await;
    let (status, report) = send(
        &app,
        key_request(
            "POST",
            "/mcp",
            &key,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "ma3_report", "arguments": {
                    "problem": "disk full error",
                    "outcome": "fixed",
                    "result_summary": "clean logs",
                    "evidence": [{"kind": "test", "summary": "journalctl"}]
                }}
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["result"]["structuredContent"]["status"], "active");
    let (status, context) = send(
        &app,
        key_request(
            "POST",
            "/mcp",
            &key,
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": "ma3_context", "arguments": {"problem": "disk full"}}
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{context}");
    let body = &context["result"]["structuredContent"];
    let mut records: Vec<Value> = body["cases"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|case| case["records"].as_array().cloned().unwrap_or_default())
        .collect();
    records.extend(
        body["ungrouped_records"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    );
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["problem"], "disk full error");
}

#[tokio::test]
async fn anonymous_context_is_rejected_but_whoami_is_allowed() {
    let state = state().await;
    let app = router(state);
    let (_, context) = send(
        &app,
        json_request(
            "POST",
            "/mcp",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ma3_context","arguments":{"problem":"x"}}}),
        ),
    )
    .await;
    assert_eq!(context["error"]["code"], -32001);
    let (_, whoami) = send(
        &app,
        json_request(
            "POST",
            "/mcp",
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ma3_whoami","arguments":{}}}),
        ),
    )
    .await;
    assert_eq!(whoami["result"]["structuredContent"]["caller"]["principal_id"], "anonymous");
}

#[tokio::test]
async fn per_account_override_is_enforced_across_the_mcp_endpoint() {
    let state = state().await;
    let db = state.db.clone();
    let app = router(state);
    let key = register(&app).await;
    let billing_account: String = sqlx::query_scalar("SELECT billing_account_id FROM api_keys LIMIT 1")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO quota_overrides(billing_account_id,quota_key,value) VALUES (?,?,?)",
    )
    .bind(&billing_account)
    .bind("rpm")
    .bind(1i64)
    .execute(&db.pool)
    .await
    .unwrap();
    let call = || {
        key_request(
            "POST",
            "/mcp",
            &key,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ma3_doctor","arguments":{}}}),
        )
    };
    let (first, _) = send(&app, call()).await;
    assert_eq!(first, StatusCode::OK);
    let (second, body) = send(&app, call()).await;
    assert_eq!(second, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["code"], -32029);
}

#[tokio::test]
async fn browser_login_sets_a_fernet_session_cookie_and_me_accepts_it() {
    let state = state().await;
    let app = router(state);
    let _key = register(&app).await;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("username=alice&password=password123"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert!(cookie.starts_with("ma3_session=local.v1."));
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/me")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn session_and_api_key_share_one_account_budget() {
    let state = state().await;
    let db = state.db.clone();
    let app = router(state);
    let key = register(&app).await;
    let billing_account: String = sqlx::query_scalar("SELECT billing_account_id FROM api_keys LIMIT 1")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO quota_overrides(billing_account_id,quota_key,value) VALUES (?, 'rpm', 1)")
        .bind(&billing_account)
        .execute(&db.pool)
        .await
        .unwrap();
    let (status, _) = send(
        &app,
        key_request(
            "POST",
            "/mcp",
            &key,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ma3_doctor","arguments":{}}}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("username=alice&password=password123"))
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let (status, body) = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, cookie)
            .body(Body::from(
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ma3_doctor","arguments":{}}}).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["code"], -32029);
}
