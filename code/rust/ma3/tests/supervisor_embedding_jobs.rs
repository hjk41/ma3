//! Independent failure-injection acceptance for live incremental embedding jobs.
use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::{get, post}};
use ma3::{config::{Config, EMBEDDING_FORMAT, FLASH_MODEL}, database::Database,
          embedding::{content_hash, serialize_f32_le}, reembedding::ReembeddingService, schema};
use secrecy::SecretString;
use serde_json::json;
use sqlx::Row;
use std::{sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::Duration};
use tokio::sync::Notify;

async fn fresh() -> Database {
    let db = Database::connect(&SecretString::from("sqlite::memory:".to_owned())).await.unwrap();
    schema::initialize(&db).await.unwrap();
    sqlx::query("INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at) VALUES ('record-a','lib_default','active','alpha','resolved','summary','{}','2026-01-01T00:00:00Z')")
        .execute(&db.pool).await.unwrap();
    db
}

fn hash(problem: &str) -> String { content_hash(&format!("{problem}. resolved. summary")) }

async fn provider(db: Database, router: Router) -> (ReembeddingService, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move { axum::serve(listener, router).await.unwrap(); });
    let mut config = Config::from_env().unwrap();
    config.embedding_api_key = Some(SecretString::from("supervisor-fixture-key".to_owned()));
    config.embedding_base_url = format!("http://{address}/").parse().unwrap();
    config.embedding_batch_base_url = config.embedding_base_url.clone();
    config.embedding_timeout = Duration::from_secs(5);
    config.embedding_max_retries = 0;
    config.disable_embeddings = false;
    (ReembeddingService::new(&config, db).unwrap(), handle)
}

fn embedding_response() -> Json<serde_json::Value> {
    let mut vector = vec![0.0f32; 1024]; vector[0] = 1.0;
    Json(json!({"model":FLASH_MODEL,"data":[{"index":0,"embedding":vector}]}))
}

#[tokio::test]
async fn newer_content_job_survives_an_older_inflight_encoding() {
    let db = fresh().await;
    let arrived = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let router = Router::new().route("/embeddings", post({
        let arrived = arrived.clone(); let release = release.clone();
        move || { let arrived = arrived.clone(); let release = release.clone(); async move {
            arrived.notify_one(); release.notified().await; embedding_response()
        }}
    }));
    let (service, server) = provider(db.clone(), router).await;
    ReembeddingService::enqueue_outbox(&db, "record-a", &hash("alpha"), "upsert").await.unwrap();
    let job = tokio::spawn(async move { service.process_outbox(1).await });
    tokio::time::timeout(Duration::from_secs(3), arrived.notified()).await.unwrap();
    sqlx::query("UPDATE records SET problem='beta' WHERE id='record-a'").execute(&db.pool).await.unwrap();
    ReembeddingService::enqueue_outbox(&db, "record-a", &hash("beta"), "upsert").await.unwrap();
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), job).await.unwrap().unwrap().unwrap();
    server.abort();
    let row = sqlx::query("SELECT content_hash,status FROM embedding_outbox WHERE record_id='record-a'")
        .fetch_optional(&db.pool).await.unwrap();
    assert!(row.is_some(), "old completion must not delete the newer content job");
    let row = row.unwrap();
    assert_eq!(row.try_get::<String,_>("content_hash").unwrap(), hash("beta"));
    assert_ne!(row.try_get::<String,_>("status").unwrap(), "superseded");
}

#[tokio::test]
async fn two_workers_do_not_encode_the_same_claimed_job_twice() {
    let db = fresh().await;
    let arrived = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route("/embeddings", post({
        let arrived = arrived.clone(); let release = release.clone(); let calls = calls.clone();
        move || { let arrived = arrived.clone(); let release = release.clone(); let calls = calls.clone(); async move {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                arrived.notify_one(); release.notified().await;
            }
            embedding_response()
        }}
    }));
    let (service, server) = provider(db.clone(), router).await;
    ReembeddingService::enqueue_outbox(&db, "record-a", &hash("alpha"), "upsert").await.unwrap();
    let first = service.clone();
    let job = tokio::spawn(async move { first.process_outbox(1).await });
    tokio::time::timeout(Duration::from_secs(3), arrived.notified()).await.unwrap();
    let second = tokio::time::timeout(Duration::from_secs(1), service.process_outbox(1)).await;
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), job).await.unwrap().unwrap().unwrap();
    server.abort();
    assert!(second.is_ok(), "another worker should skip an active durable lease");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "same content should not be billed twice concurrently");
}

#[tokio::test]
async fn delete_jobs_remove_vectors_without_calling_an_embedding_model() {
    let db = fresh().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route("/embeddings", post({
        let calls = calls.clone(); move || { let calls = calls.clone(); async move {
            calls.fetch_add(1, Ordering::SeqCst); embedding_response()
        }}
    }));
    let (service, server) = provider(db.clone(), router).await;
    let mut vector = vec![0.0f32; 1024]; vector[0] = 1.0;
    sqlx::query("INSERT INTO record_embeddings_versioned(record_id,model,dimensions,input_format,content_hash,embedding,created_at) VALUES ('record-a',?,1024,?,?,?,'2026-01-01T00:00:00Z')")
        .bind(FLASH_MODEL).bind(EMBEDDING_FORMAT).bind(hash("alpha"))
        .bind(serialize_f32_le(&vector)).execute(&db.pool).await.unwrap();
    sqlx::query("DELETE FROM records WHERE id='record-a'").execute(&db.pool).await.unwrap();
    ReembeddingService::enqueue_outbox(&db, "record-a", &hash("alpha"), "delete").await.unwrap();
    service.process_outbox(1).await.unwrap();
    server.abort();
    let vectors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM record_embeddings_versioned WHERE record_id='record-a'")
        .fetch_one(&db.pool).await.unwrap();
    let jobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embedding_outbox WHERE record_id='record-a'")
        .fetch_one(&db.pool).await.unwrap();
    assert_eq!(vectors, 0, "deleted record vectors must be removed");
    assert_eq!(jobs, 0, "delete operations must finish rather than retry forever");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

async fn uncertain_creation_is_recoverable(malformed_success: bool) {
    let db = fresh().await;
    let offline = ReembeddingService::offline(db.clone());
    let migration = offline.create_migration().await.unwrap();
    offline.plan_jobs(&migration.id).await.unwrap();
    let row = sqlx::query("SELECT id,idempotency_key FROM embedding_batch_jobs LIMIT 1").fetch_one(&db.pool).await.unwrap();
    let id: String = row.try_get("id").unwrap();
    let chunk_key: String = row.try_get("idempotency_key").unwrap();
    let creates = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route("/files", post(|| async { Json(json!({"id":"fixture-input-file"})) }))
        .route("/batches", post({
            let creates = creates.clone(); move || { let creates = creates.clone(); async move {
                creates.fetch_add(1, Ordering::SeqCst);
                if malformed_success { (StatusCode::OK, "{").into_response() }
                else { (StatusCode::INTERNAL_SERVER_ERROR, "response lost after creation").into_response() }
            }}
        }).get(move || { let key = chunk_key.clone(); let migration_id = migration.id.clone(); async move {
            Json(json!({"data":[{"id":"fixture-created-batch","input_file_id":"fixture-input-file",
                "metadata":{"chunk_key":key,"migration_id":migration_id},"status":"in_progress"}],"has_more":false}))
        }}));
    let (service, server) = provider(db.clone(), router).await;
    let _ = service.submit_job(&id).await;
    let recovered = service.reconcile_ambiguous(&id).await;
    server.abort();
    assert!(recovered.is_ok(), "unknown create outcome must remain reconcilable: {recovered:?}");
    assert_eq!(recovered.unwrap().as_deref(), Some("fixture-created-batch"));
    assert_eq!(creates.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn created_batch_is_recovered_after_malformed_success_response() {
    uncertain_creation_is_recoverable(true).await;
}

#[tokio::test]
async fn created_batch_is_recovered_after_an_uncertain_server_error() {
    uncertain_creation_is_recoverable(false).await;
}

#[tokio::test]
async fn migration_can_finish_after_a_record_changes_while_its_batch_is_running() {
    let db = fresh().await;
    let offline = ReembeddingService::offline(db.clone());
    let migration = offline.create_migration().await.unwrap();
    offline.plan_jobs(&migration.id).await.unwrap();
    let row = sqlx::query("SELECT job_id,custom_id FROM embedding_batch_items LIMIT 1")
        .fetch_one(&db.pool).await.unwrap();
    let job_id: String = row.try_get("job_id").unwrap();
    let custom_id: String = row.try_get("custom_id").unwrap();
    let mut old_vector = vec![0.0f32;1024]; old_vector[0] = 1.0;
    let output = json!({"custom_id":custom_id,"response":{"status_code":200,"body":{
        "model":FLASH_MODEL,"data":[{"index":0,"embedding":old_vector}]}}}).to_string()+"\n";
    let router = Router::new()
        .route("/files", post(|| async { Json(json!({"id":"fixture-input"})) }))
        .route("/batches", post(|| async { Json(json!({"id":"fixture-success-batch"})) }))
        .route("/batches/fixture-success-batch", get(|| async {
            Json(json!({"status":"completed","output_file_id":"fixture-output","error_file_id":null}))
        }))
        .route("/files/fixture-output/content", get(move || { let output = output.clone(); async move { output } }))
        .route("/embeddings", post(|Json(body):Json<serde_json::Value>| async move {
            assert!(body["input"][0].as_str().unwrap().starts_with("beta."));
            let mut current = vec![0.0f32;1024]; current[1] = 1.0;
            Json(json!({"model":FLASH_MODEL,"data":[{"index":0,"embedding":current}]}))
        }));
    let (service, server) = provider(db.clone(), router).await;
    service.submit_job(&job_id).await.unwrap();
    sqlx::query("UPDATE records SET problem='beta' WHERE id='record-a'").execute(&db.pool).await.unwrap();
    service.poll_job(&job_id).await.unwrap();
    service.process_outbox(10).await.unwrap();
    let coverage = service.coverage(&migration.id).await.unwrap();
    server.abort();
    assert_eq!(coverage.covered,1);
    assert_eq!(coverage.missing,0);
    assert!(coverage.complete,
        "historical stale output must not permanently block a fully repaired current corpus: {coverage:?}");
}

#[tokio::test]
async fn known_terminal_failed_jobs_can_be_planned_again_without_manual_database_edits() {
    let db = fresh().await;
    let service = ReembeddingService::offline(db.clone());
    let migration = service.create_migration().await.unwrap();
    service.plan_jobs(&migration.id).await.unwrap();
    sqlx::query("UPDATE embedding_batch_jobs SET status='failed',error='fixture terminal provider failure'")
        .execute(&db.pool).await.unwrap();
    sqlx::query("UPDATE embedding_batch_items SET status='failed',error='fixture terminal provider failure'")
        .execute(&db.pool).await.unwrap();
    service.plan_jobs(&migration.id).await.unwrap();
    let planned:i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embedding_batch_jobs WHERE status='planned'")
        .fetch_one(&db.pool).await.unwrap();
    assert!(planned>0, "uncovered records with known failed attempts must remain resumable");
}

#[tokio::test]
async fn batch_upload_errors_do_not_echo_provider_secrets_or_private_input() {
    let db=fresh().await;
    let offline=ReembeddingService::offline(db.clone());
    let migration=offline.create_migration().await.unwrap();
    offline.plan_jobs(&migration.id).await.unwrap();
    let id:String=sqlx::query_scalar("SELECT id FROM embedding_batch_jobs LIMIT 1")
        .fetch_one(&db.pool).await.unwrap();
    let router=Router::new().route("/files",post(||async {
        (StatusCode::UNAUTHORIZED,Json(json!({"error":{"code":"invalid_key",
            "message":"supervisor-fixture-key PRIVATE-RECORD-TEXT"}})))
    }));
    let (service,server)=provider(db.clone(),router).await;
    let result=service.submit_job(&id).await;
    server.abort();
    let stored:Option<String>=sqlx::query_scalar("SELECT error FROM embedding_batch_jobs WHERE id=?")
        .bind(&id).fetch_one(&db.pool).await.unwrap();
    let message=format!("{result:?} {}",stored.unwrap_or_default());
    assert!(!message.contains("supervisor-fixture-key"));
    assert!(!message.contains("PRIVATE-RECORD-TEXT"));
}
