//! Independent HTTP contract for `ma3_doctor` vector namespace accounting.
//!
//! The fixture is a disposable local SQLite database. Old MiniLM rows remain in
//! `record_embeddings`, while only the configured Flash namespace in
//! `record_embeddings_versioned` may contribute to `embeddings_indexed`.
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use ma3::{
    config::{Config, EMBEDDING_FORMAT, FLASH_DIMENSIONS, FLASH_MODEL},
    server::{AppState, build_state, router},
};
use secrecy::SecretString;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn state() -> AppState {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("doctor-namespace.db");
    std::mem::forget(directory);
    let mut config = Config::from_env().unwrap();
    config.database_url = SecretString::from(format!("sqlite:///{}", path.display()));
    config.local_auth = true;
    config.local_auth_open_registration = true;
    config.disable_embeddings = true;
    config.embedding_api_key = None;
    config.bootstrap_selfhost = false;
    config.rate_limit_enabled = true;
    config.api_key_encryption_secret = SecretString::from("doctor-namespace-secret".to_owned());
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

fn key_request(key: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-api-key", key)
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn register(app: &axum::Router) -> String {
    let (status, value) = send(
        app,
        Request::builder()
            .method("POST")
            .uri("/api/auth/register")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "username": "doctor",
                    "password": "password123",
                    "display_name": "Doctor",
                    "api_key": {"label": "namespace"}
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    value["api_key"]["plaintext_key"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn doctor(app: &axum::Router, key: &str) -> Value {
    let (status, value) = send(
        app,
        key_request(
            key,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ma3_doctor","arguments":{}}}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(value.get("error").is_none(), "{value}");
    value["result"]["structuredContent"].clone()
}

async fn insert_legacy_minilm(db: &ma3::database::Database, record_id: &str) {
    sqlx::query(
        "INSERT INTO record_embeddings(record_id,embedding,model,created_at,library_id,status)
         VALUES (?,?,'sentence-transformers/all-MiniLM-L6-v2','2026-11-04T00:00:00Z','lib_default','active')",
    )
    .bind(record_id)
    .bind(vec![0u8; 384 * 4])
    .execute(&db.pool)
    .await
    .unwrap();
}

async fn insert_versioned(
    db: &ma3::database::Database,
    record_id: &str,
    model: &str,
    dimensions: i64,
    input_format: &str,
) {
    sqlx::query(
        "INSERT INTO record_embeddings_versioned
         (record_id,model,dimensions,input_format,content_hash,embedding,created_at)
         VALUES (?,?,?,?,?,?,'2026-11-04T00:00:00Z')",
    )
    .bind(record_id)
    .bind(model)
    .bind(dimensions)
    .bind(input_format)
    .bind("hash")
    .bind(vec![0u8; FLASH_DIMENSIONS * 4])
    .execute(&db.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn doctor_counts_only_the_configured_flash_namespace() {
    let state = state().await;
    let db = state.db.clone();
    let app = router(state);
    let key = register(&app).await;

    for index in 0..3 {
        insert_legacy_minilm(&db, &format!("legacy-{index}")).await;
    }
    insert_versioned(
        &db,
        "current-a",
        FLASH_MODEL,
        FLASH_DIMENSIONS as i64,
        EMBEDDING_FORMAT,
    )
    .await;
    insert_versioned(
        &db,
        "current-b",
        FLASH_MODEL,
        FLASH_DIMENSIONS as i64,
        EMBEDDING_FORMAT,
    )
    .await;
    insert_versioned(
        &db,
        "wrong-model",
        "sentence-transformers/all-MiniLM-L6-v2",
        FLASH_DIMENSIONS as i64,
        EMBEDDING_FORMAT,
    )
    .await;
    insert_versioned(&db, "wrong-dimensions", FLASH_MODEL, 384, EMBEDDING_FORMAT).await;
    insert_versioned(
        &db,
        "wrong-format",
        FLASH_MODEL,
        FLASH_DIMENSIONS as i64,
        "other-format",
    )
    .await;

    let before = doctor(&app, &key).await;
    assert_eq!(before["status"], "ok");
    assert_eq!(before["embeddings_indexed"], 2, "{before}");
    for field in [
        "service_version",
        "records",
        "active_records",
        "embeddings_enabled",
        "search_mode",
        "database",
        "vector_scan_limit",
        "vector_scan_truncated",
        "pgvector_ready",
        "dev_auth_enabled",
        "tools",
        "billing_schema_ok",
    ] {
        assert!(before.get(field).is_some(), "doctor contract lost {field}: {before}");
    }

    sqlx::query("DELETE FROM record_embeddings")
        .execute(&db.pool)
        .await
        .unwrap();
    let legacy_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM record_embeddings")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(legacy_rows, 0);

    let after = doctor(&app, &key).await;
    assert_eq!(after["status"], "ok");
    assert_eq!(after["embeddings_indexed"], 2, "{after}");
}

#[tokio::test]
async fn doctor_surfaces_namespace_query_failures_instead_of_reporting_zero() {
    let state = state().await;
    let db = state.db.clone();
    let app = router(state);
    let key = register(&app).await;

    sqlx::query("DROP TABLE record_embeddings_versioned")
        .execute(&db.pool)
        .await
        .unwrap();
    let (status, value) = send(
        &app,
        key_request(
            &key,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ma3_doctor","arguments":{}}}),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["error"]["code"], -32000, "{value}");
    assert!(
        value["result"].is_null(),
        "a failed namespace query must not return a zero-valued doctor result: {value}"
    );
}
