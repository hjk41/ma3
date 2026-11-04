//! PostgreSQL-only reembedding roundtrip against a loopback mock provider.
//!
//! The test creates and drops its own uniquely named scratch database on the
//! owned 127.0.0.1:15439 fixture. It never touches ma3_contract or any other
//! pre-existing database, and it never contacts a real embedding provider.

use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    routing::{get, post},
};
use ma3::{
    config::{Config, EMBEDDING_FORMAT, FLASH_DIMENSIONS, FLASH_MODEL},
    database::Database,
    embedding::{content_hash, document_text},
    reembedding::ReembeddingService,
    schema,
};
use secrecy::SecretString;
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgPoolOptions};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use url::Url;
use uuid::Uuid;

const PAYLOAD: &str = r#"{"tags":["postgres"]}"#;

fn admin_url() -> String {
    std::env::var("MA3_TEST_ADMIN_DATABASE_URL")
        .or_else(|_| std::env::var("MA3_TEST_DATABASE_URL"))
        .unwrap_or_else(|_| {
            "postgresql://ma3_contract@127.0.0.1:15439/ma3_contract".to_owned()
        })
}

fn assert_owned_loopback(url: &Url) {
    assert_eq!(url.scheme(), "postgresql", "only PostgreSQL fixtures are allowed");
    assert_eq!(url.host_str(), Some("127.0.0.1"), "only the owned loopback fixture is allowed");
    assert_eq!(url.port(), Some(15439), "only the owned loopback fixture is allowed");
}

fn scratch_url(admin_url: &str, name: &str) -> String {
    let mut url = Url::parse(admin_url).expect("admin URL must parse");
    url.set_path(&format!("/{name}"));
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

async fn create_database(admin_url: &str, name: &str) {
    assert!(name.starts_with("ma3_reembed_test_"));
    assert_ne!(name, "ma3_contract");
    assert_ne!(name, "ma3_rust_fresh_20261104");
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(admin_url)
        .await
        .expect("cannot connect to owned PostgreSQL admin fixture");
    sqlx::query(&format!("CREATE DATABASE \"{name}\""))
        .execute(&pool)
        .await
        .expect("cannot create scratch database");
    pool.close().await;
}

async fn drop_database(admin_url: &str, name: &str) {
    assert!(name.starts_with("ma3_reembed_test_"));
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(admin_url)
        .await
        .expect("cannot reconnect to owned PostgreSQL admin fixture");
    sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\""))
        .execute(&pool)
        .await
        .expect("cannot drop scratch database");
    pool.close().await;
}

#[derive(Clone)]
struct MockState {
    uploaded: Arc<Mutex<Vec<(String, String)>>>,
    validation_errors: Arc<Mutex<Vec<String>>>,
    polls: Arc<AtomicUsize>,
}

impl MockState {
    fn new() -> Self {
        Self {
            uploaded: Arc::new(Mutex::new(Vec::new())),
            validation_errors: Arc::new(Mutex::new(Vec::new())),
            polls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn error(&self, message: impl Into<String>) {
        self.validation_errors.lock().unwrap().push(message.into());
    }
}

async fn upload(State(state): State<MockState>, body: Bytes) -> Json<Value> {
    let text = String::from_utf8_lossy(&body);
    let mut uploaded = Vec::new();
    for raw in text.split('\n') {
        let line = raw.trim().trim_end_matches('\r');
        if !line.starts_with('{') {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            state.error(format!("uploaded line is not JSON: {line}"));
            continue;
        };
        let Some(custom_id) = value.get("custom_id").and_then(Value::as_str) else {
            state.error("uploaded line has no custom_id");
            continue;
        };
        let Some(input) = value
            .get("body")
            .and_then(|body| body.get("input"))
            .and_then(Value::as_array)
        else {
            state.error(format!("{custom_id} has no input array"));
            continue;
        };
        if input.len() != 1 {
            state.error(format!(
                "{custom_id} must contain exactly one document, got {}",
                input.len()
            ));
        }
        let Some(document) = input.first().and_then(Value::as_str) else {
            state.error(format!("{custom_id} input is not a document string"));
            continue;
        };
        if value.get("body").and_then(|body| body.get("model")).and_then(Value::as_str)
            != Some(FLASH_MODEL)
        {
            state.error(format!("{custom_id} used the wrong embedding model"));
        }
        uploaded.push((custom_id.to_owned(), document.to_owned()));
    }
    if uploaded.is_empty() {
        state.error("upload had no single-input JSONL lines");
    }
    *state.uploaded.lock().unwrap() = uploaded;
    Json(json!({"id": "fixture-input-file"}))
}

async fn create_batch(State(state): State<MockState>, Json(body): Json<Value>) -> Json<Value> {
    if body.get("input_file_id").and_then(Value::as_str) != Some("fixture-input-file") {
        state.error("batch create did not reference the uploaded file");
    }
    if body.get("endpoint").and_then(Value::as_str) != Some("/v1/embeddings") {
        state.error("batch create used the wrong endpoint");
    }
    if body
        .get("metadata")
        .and_then(|metadata| metadata.get("chunk_key"))
        .and_then(Value::as_str)
        .is_none()
    {
        state.error("batch create has no durable chunk_key metadata");
    }
    Json(json!({"id": "fixture-batch"}))
}

async fn batch_status(State(state): State<MockState>) -> Json<Value> {
    let poll = state.polls.fetch_add(1, Ordering::SeqCst);
    if poll == 0 {
        Json(json!({
            "id": "fixture-batch",
            "status": "in_progress",
            "output_file_id": null,
            "error_file_id": null
        }))
    } else {
        Json(json!({
            "id": "fixture-batch",
            "status": "completed",
            "output_file_id": "fixture-output",
            "error_file_id": null
        }))
    }
}

async fn output(State(state): State<MockState>) -> String {
    let uploaded = state.uploaded.lock().unwrap().clone();
    let mut output = String::new();
    // Deliberately reverse the response order: ingestion must map by custom_id,
    // never by response position.
    for (position, (custom_id, _document)) in uploaded.iter().enumerate().rev() {
        let mut vector = vec![0.0f64; FLASH_DIMENSIONS];
        vector[0] = 1.0;
        vector[1 + position % (FLASH_DIMENSIONS - 1)] = (position + 1) as f64;
        output.push_str(
            &json!({
                "custom_id": custom_id,
                "response": {
                    "status_code": 200,
                    "body": {"data": [{"index": 0, "embedding": vector}]}
                }
            })
            .to_string(),
        );
        output.push('\n');
    }
    output
}

async fn embedding(Json(body): Json<Value>) -> Json<Value> {
    let inputs = body
        .get("input")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut data = Vec::new();
    for (index, _) in inputs.iter().enumerate() {
        let mut vector = vec![0.0f64; FLASH_DIMENSIONS];
        vector[0] = 1.0;
        vector[1 + index % (FLASH_DIMENSIONS - 1)] = (index + 1) as f64;
        data.push(json!({"index": index, "embedding": vector}));
    }
    Json(json!({"model": FLASH_MODEL, "data": data}))
}

async fn spawn_mock_provider() -> (String, MockState, tokio::task::JoinHandle<()>) {
    let state = MockState::new();
    let router = Router::new()
        .route("/files", post(upload))
        .route("/files/fixture-output/content", get(output))
        .route("/batches", post(create_batch))
        .route("/batches/fixture-batch", get(batch_status))
        .route("/embeddings", post(embedding))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (format!("http://{address}/"), state, handle)
}

async fn insert_record(db: &Database, id: &str, problem: &str) -> Result<String> {
    let payload: Value = serde_json::from_str(PAYLOAD)?;
    let text = document_text(problem, "resolved", "summary", &payload);
    sqlx::query(&db.sql(
        "INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at)
         VALUES (?,'lib_default','active',?,'resolved','summary',CAST(? AS JSONB),'2026-11-04T00:00:00Z')",
    ))
    .bind(id)
    .bind(problem)
    .bind(PAYLOAD)
    .execute(&db.pool)
    .await?;
    Ok(content_hash(&text))
}

async fn run_roundtrip(scratch_url: String) -> Result<()> {
    let db = Database::connect(&SecretString::from(scratch_url)).await?;
    schema::initialize(&db).await?;

    let mut expected_hashes = HashMap::new();
    for (id, problem) in [
        ("pg_rec_a", "postgres batch alpha"),
        ("pg_rec_b", "postgres batch beta"),
        ("pg_rec_c", "postgres batch gamma"),
    ] {
        expected_hashes.insert(id.to_owned(), insert_record(&db, id, problem).await?);
    }

    let (base, mock, server) = spawn_mock_provider().await;
    let mut config = Config::from_env()?;
    config.embedding_api_key = Some(SecretString::from("loopback-mock-key".to_owned()));
    config.embedding_base_url = base.parse()?;
    config.embedding_batch_base_url = base.parse()?;
    config.embedding_timeout = Duration::from_secs(5);
    config.embedding_max_retries = 0;
    config.disable_embeddings = false;

    let service = ReembeddingService::new(&config, db.clone())?;
    let migration = service.create_migration().await?;
    ensure!(service.plan_jobs(&migration.id).await? == 1, "expected one batch job");

    let job: String = sqlx::query_scalar(&db.sql(
        "SELECT id FROM embedding_batch_jobs WHERE migration_id=?",
    ))
    .bind(&migration.id)
    .fetch_one(&db.pool)
    .await?;
    let items = sqlx::query(&db.sql(
        "SELECT custom_id,record_id,content_hash,document_index,item_count
         FROM embedding_batch_items WHERE job_id=? ORDER BY record_id",
    ))
    .bind(&job)
    .fetch_all(&db.pool)
    .await?;
    ensure!(items.len() == 3, "expected three planned items");
    let mut custom_ids = std::collections::HashSet::new();
    for item in &items {
        let custom_id: String = item.try_get("custom_id")?;
        let record_id: String = item.try_get("record_id")?;
        let hash: String = item.try_get("content_hash")?;
        ensure!(item.try_get::<i64, _>("document_index")? == 0);
        ensure!(item.try_get::<i64, _>("item_count")? == 1);
        ensure!(
            custom_id == content_hash(&format!("{record_id}\u{1f}{hash}")),
            "custom_id must be durable per record/content hash"
        );
        ensure!(custom_ids.insert(custom_id), "custom_ids must be distinct");
        ensure!(expected_hashes.get(&record_id) == Some(&hash));
    }

    service.submit_job(&job).await?;
    let submitted = sqlx::query(&db.sql(
        "SELECT status,provider_batch_id,input_file_id FROM embedding_batch_jobs WHERE id=?",
    ))
    .bind(&job)
    .fetch_one(&db.pool)
    .await?;
    ensure!(submitted.try_get::<String, _>("status")? == "submitted");
    ensure!(
        submitted.try_get::<Option<String>, _>("provider_batch_id")?.as_deref()
            == Some("fixture-batch")
    );
    ensure!(
        submitted.try_get::<Option<String>, _>("input_file_id")?.as_deref()
            == Some("fixture-input-file")
    );

    service.poll_job(&job).await?;
    let status: String = sqlx::query_scalar(&db.sql(
        "SELECT status FROM embedding_batch_jobs WHERE id=?",
    ))
    .bind(&job)
    .fetch_one(&db.pool)
    .await?;
    ensure!(status == "in_progress", "first poll should only observe in_progress");

    service.poll_job(&job).await?;
    let (status, completed): (String, i64) = {
        let row = sqlx::query(&db.sql(
            "SELECT status,completed_items FROM embedding_batch_jobs WHERE id=?",
        ))
        .bind(&job)
        .fetch_one(&db.pool)
        .await?;
        (row.try_get("status")?, row.try_get("completed_items")?)
    };
    ensure!(status == "completed", "job should complete after output ingestion");
    ensure!(completed == 3, "all three items should be completed");

    let versioned = sqlx::query(&db.sql(
        "SELECT record_id,content_hash FROM record_embeddings_versioned
         WHERE model=? AND dimensions=? AND input_format=?",
    ))
    .bind(FLASH_MODEL)
    .bind(FLASH_DIMENSIONS as i64)
    .bind(EMBEDDING_FORMAT)
    .fetch_all(&db.pool)
    .await?;
    ensure!(versioned.len() == 3);
    for row in &versioned {
        let record_id: String = row.try_get("record_id")?;
        let hash: String = row.try_get("content_hash")?;
        ensure!(
            expected_hashes.get(&record_id) == Some(&hash),
            "stored vector hash must match the planned content"
        );
    }

    let coverage = service.coverage(&migration.id).await?;
    ensure!(coverage.covered == 3, "coverage must include all batch records");
    ensure!(coverage.missing == 0);
    ensure!(coverage.complete, "migration should be complete: {coverage:?}");

    let outbox_hash = insert_record(&db, "pg_rec_outbox", "postgres outbox delta").await?;
    ReembeddingService::enqueue_outbox(&db, "pg_rec_outbox", &outbox_hash, "upsert").await?;
    ensure!(service.process_outbox(10).await? == 1, "outbox delta should be encoded once");
    let outbox_hash_stored: Option<String> = sqlx::query_scalar(&db.sql(
        "SELECT content_hash FROM record_embeddings_versioned
         WHERE record_id=? AND model=? AND dimensions=? AND input_format=?",
    ))
    .bind("pg_rec_outbox")
    .bind(FLASH_MODEL)
    .bind(FLASH_DIMENSIONS as i64)
    .bind(EMBEDDING_FORMAT)
    .fetch_optional(&db.pool)
    .await?;
    ensure!(outbox_hash_stored.as_deref() == Some(outbox_hash.as_str()));
    let pending_outbox: i64 = sqlx::query_scalar(&db.sql(
        "SELECT COUNT(*) FROM embedding_outbox WHERE record_id=?",
    ))
    .bind("pg_rec_outbox")
    .fetch_one(&db.pool)
    .await?;
    ensure!(pending_outbox == 0, "successful outbox work must be removed");

    let validation_errors = mock.validation_errors.lock().unwrap().clone();
    ensure!(
        validation_errors.is_empty(),
        "mock provider rejected the request shape: {validation_errors:?}"
    );
    let uploaded = mock.uploaded.lock().unwrap().clone();
    ensure!(uploaded.len() == 3, "mock provider should receive three JSONL lines");
    ensure!(
        uploaded.iter().all(|(custom_id, _)| custom_ids.contains(custom_id)),
        "uploaded custom_ids must match durable item mappings"
    );

    server.abort();
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires the owned loopback PostgreSQL fixture on 127.0.0.1:15439"]
async fn postgres_reembedding_batch_roundtrip_uses_mock_provider() {
    let admin_url = admin_url();
    let parsed = Url::parse(&admin_url).expect("admin URL must parse");
    assert_owned_loopback(&parsed);
    let name = format!("ma3_reembed_test_{}", Uuid::new_v4().simple());
    create_database(&admin_url, &name).await;
    let scratch = scratch_url(&admin_url, &name);

    let result = tokio::spawn(async move { run_roundtrip(scratch).await }).await;
    drop_database(&admin_url, &name).await;

    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => panic!("PostgreSQL reembedding roundtrip failed: {error:#}"),
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}
