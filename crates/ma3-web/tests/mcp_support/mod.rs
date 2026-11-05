#![allow(dead_code)]

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use chrono::{Duration, TimeZone, Utc};
use ma3_app::account;
use ma3_app::actor::Credential;
use ma3_app::adapters::FakeEmbedder;
use ma3_app::context::AppCtx;
use ma3_app::ports::FixedClock;
use ma3_store::repo::spaces;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

pub struct TestEnv {
    pub ctx: AppCtx,
    pub app: Router,
    pub user_id: String,
    pub key: String,
}

pub async fn setup(pool: PgPool) -> TestEnv {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = AppCtx::with_clock(
        pool,
        Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 11, 4, 12, 0, 12).unwrap(),
        )),
    )
    .with_embedder(Arc::new(FakeEmbedder::new()));
    let user_id = "user:mcp-tester".to_owned();
    sqlx::query(
        "INSERT INTO users (id, public_id, display_name) VALUES ($1, $2, $3) \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(&user_id)
    .bind("u_mcptester01")
    .bind("MCP Tester")
    .execute(&ctx.pool)
    .await
    .unwrap();
    spaces::ensure_personal_space(&ctx.pool, &user_id, "sp_mcp_tester")
        .await
        .unwrap();

    let user = ma3_store::repo::users::find_by_id(&ctx.pool, &user_id)
        .await
        .unwrap()
        .unwrap();
    let session_actor = account::build_actor(
        &ctx,
        &user,
        Credential::Session {
            session_id: "audit".to_owned(),
        },
        None,
    );
    let key = account::create_key(&ctx, &session_actor, "test", false, None, None, None)
        .await
        .unwrap()
        .plaintext;
    let app = ma3_web::router(ctx.clone());
    TestEnv {
        ctx,
        app,
        user_id,
        key,
    }
}

pub async fn readonly_key(env: &TestEnv) -> String {
    let user = ma3_store::repo::users::find_by_id(&env.ctx.pool, &env.user_id)
        .await
        .unwrap()
        .unwrap();
    let session_actor = account::build_actor(
        &env.ctx,
        &user,
        Credential::Session {
            session_id: "audit".to_owned(),
        },
        None,
    );
    account::create_key(&env.ctx, &session_actor, "readonly", true, None, None, None)
        .await
        .unwrap()
        .plaintext
}

pub async fn restricted_expiring_key(env: &TestEnv) -> String {
    let user = ma3_store::repo::users::find_by_id(&env.ctx.pool, &env.user_id)
        .await
        .unwrap()
        .unwrap();
    let session_actor = account::build_actor(
        &env.ctx,
        &user,
        Credential::Session {
            session_id: "audit".to_owned(),
        },
        None,
    );
    let expires_at = env.ctx.clock.now() + Duration::hours(2);
    account::create_key(
        &env.ctx,
        &session_actor,
        "restricted",
        false,
        Some(vec!["sp_mcp_tester".to_owned()]),
        None,
        Some(expires_at),
    )
    .await
    .unwrap()
    .plaintext
}

pub struct RpcResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Option<Value>,
}

pub async fn rpc(
    app: Router,
    body: Value,
    key: Option<&str>,
    session: Option<&str>,
) -> RpcResponse {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("content-type", "application/json");
    if let Some(key) = key {
        builder = builder.header("authorization", format!("Bearer {key}"));
    }
    if let Some(session) = session {
        builder = builder.header("mcp-session-id", session);
    }
    let response = app
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = if bytes.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&bytes).unwrap())
    };
    RpcResponse {
        status,
        headers,
        body,
    }
}

pub fn request(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

pub async fn initialize(app: Router, version: &str, client: Option<(&str, &str)>) -> RpcResponse {
    let mut params = json!({"protocolVersion": version, "capabilities": {}});
    if let Some((name, version)) = client {
        params["clientInfo"] = json!({"name": name, "version": version});
    }
    rpc(app, request(1, "initialize", params), None, None).await
}

pub async fn tools_call(
    app: Router,
    key: &str,
    session: Option<&str>,
    name: &str,
    arguments: Value,
) -> RpcResponse {
    rpc(
        app,
        request(
            2,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        ),
        Some(key),
        session,
    )
    .await
}

pub const TITLE: &str = "Resolve a flaky integration test";
pub const SUMMARY: &str =
    "Use a deterministic clock and reset the shared database before each test run.";

pub fn write_arguments() -> Value {
    json!({
        "title": TITLE,
        "summary": SUMMARY,
        "outcome": "resolved",
        "tags": ["testing", "flaky"],
    })
}

pub fn error_code(body: &Value) -> &str {
    body["result"]["structuredContent"]["error"]["code"]
        .as_str()
        .unwrap_or("")
}

pub fn content_text(body: &Value) -> &str {
    body["result"]["content"][0]["text"].as_str().unwrap_or("")
}
