//! Durable, resumable migration of existing records into the Flash vector space.
//!
//! Existing `record_embeddings` rows are never modified, which keeps rollback to
//! the old MiniLM vectors possible. New vectors live in
//! `record_embeddings_versioned` keyed by model, dimensions and input format.
//!
//! Batch jobs are planned with deterministic idempotency keys. A batch creation
//! that times out is marked `ambiguous` and is never automatically re-submitted;
//! it can only be adopted after listing provider batches and matching metadata.
use crate::config::{
    EMBEDDING_FORMAT, FLASH_DIMENSIONS, FLASH_MODEL,
};
use crate::database::{Backend, Database};
use crate::embedding::{
    EmbeddingClient, batch_request_line, content_hash, document_text, parse_embeddings,
    serialize_f32_le,
};
use anyhow::{Context, Result, bail, ensure};
use chrono::Utc;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use url::Url;
use uuid::Uuid;

/// Records per provider job. Each record still occupies its own JSONL line and
/// request, so the provider only ever returns `index: 0` for a single input.
pub const BATCH_DOCUMENTS_PER_LINE: usize = 20;
pub const BATCH_ENDPOINT: &str = "/v1/embeddings";
pub const BATCH_COMPLETION_WINDOW: &str = "24h";

const MAX_BATCH_METADATA_BODY: usize = 2 * 1024 * 1024;
const MAX_BATCH_FILE_BODY: usize = 64 * 1024 * 1024;
const MAX_BATCH_OUTPUT_LINE: usize = 4 * 1024 * 1024;
const MAX_BATCH_OUTPUT_LINES: usize = 100_000;
const MAX_SAFE_FIELD_CHARS: usize = 80;
const MAX_STORED_ERROR_CHARS: usize = 512;

#[derive(Clone, Debug, Serialize)]
pub struct EmbeddingSpace {
    pub id: String,
    pub model: String,
    pub dimensions: i64,
    pub input_format: String,
    pub status: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Migration {
    pub id: String,
    pub space_id: String,
    pub model: String,
    pub status: String,
    pub total_eligible: i64,
    pub completed: i64,
    pub failed: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Coverage {
    pub migration_id: String,
    pub total_eligible: i64,
    pub covered: i64,
    pub missing: i64,
    pub mismatched: i64,
    pub failed: i64,
    pub pending_jobs: i64,
    pub complete: bool,
}

#[derive(Clone)]
struct RecordText {
    id: String,
    hash: String,
}

#[derive(Clone, Debug)]
pub struct PlannedChunk {
    pub custom_id: String,
    pub documents: Vec<String>,
    pub records: Vec<(String, String, usize)>, // record_id, content_hash, index
}

#[derive(Clone)]
pub struct ReembeddingService {
    db: Database,
    client: Option<EmbeddingClient>,
    batch_base: Option<Url>,
    api_key: Option<SecretString>,
    http: reqwest::Client,
    model: String,
    dimensions: usize,
    input_format: String,
}

impl ReembeddingService {
    pub fn new(config: &crate::config::Config, db: Database) -> Result<Self> {
        let client = EmbeddingClient::new(config)?;
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(format!("ma3/{}", config.service_version))
            .build()?;
        Ok(Self {
            db,
            client: Some(client),
            batch_base: Some(config.embedding_batch_base_url.clone()),
            api_key: config.embedding_api_key.clone(),
            http,
            model: config.embedding_model.clone(),
            dimensions: config.embedding_dimensions,
            input_format: EMBEDDING_FORMAT.to_owned(),
        })
    }

    /// Used by unit tests for planning/coverage without any network client.
    pub fn offline(db: Database) -> Self {
        Self {
            db,
            client: None,
            batch_base: None,
            api_key: None,
            http: reqwest::Client::new(),
            model: FLASH_MODEL.to_owned(),
            dimensions: FLASH_DIMENSIONS,
            input_format: EMBEDDING_FORMAT.to_owned(),
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn dimensions(&self) -> usize {
        self.dimensions
    }

    fn require_client(&self) -> Result<&EmbeddingClient> {
        self.client
            .as_ref()
            .context("embedding client is not configured")
    }

    fn require_batch(&self) -> Result<(&Url, &SecretString)> {
        let base = self.batch_base.as_ref().context("batch API is not configured")?;
        let key = self
            .api_key
            .as_ref()
            .context("embedding API credential is not configured")?;
        Ok((base, key))
    }

    pub async fn ensure_space(&self) -> Result<EmbeddingSpace> {
        let space_id = space_id(&self.model, self.dimensions, &self.input_format);
        sqlx::query(&self.db.sql(
            "INSERT INTO embedding_spaces(id,model,dimensions,input_format,status,created_at)
             VALUES (?,?,?,?,'building',?) ON CONFLICT(id) DO NOTHING",
        ))
        .bind(&space_id)
        .bind(&self.model)
        .bind(self.dimensions as i64)
        .bind(&self.input_format)
        .bind(now())
        .execute(&self.db.pool)
        .await?;
        let row = sqlx::query(&self.db.sql(
            "SELECT id,model,dimensions,input_format,status FROM embedding_spaces WHERE id=?",
        ))
        .bind(&space_id)
        .fetch_one(&self.db.pool)
        .await?;
        Ok(EmbeddingSpace {
            id: row.try_get("id")?,
            model: row.try_get("model")?,
            dimensions: row.try_get("dimensions")?,
            input_format: row.try_get("input_format")?,
            status: row.try_get("status")?,
        })
    }

    pub async fn create_migration(&self) -> Result<Migration> {
        let space = self.ensure_space().await?;
        let id = format!("mig_{}", Uuid::new_v4().simple());
        let timestamp = now();
        sqlx::query(&self.db.sql(
            "INSERT INTO embedding_migrations
             (id,space_id,model,dimensions,input_format,status,created_at,updated_at)
             VALUES (?,?,?,?,?,'planned',?,?)",
        ))
        .bind(&id)
        .bind(&space.id)
        .bind(&self.model)
        .bind(self.dimensions as i64)
        .bind(&self.input_format)
        .bind(&timestamp)
        .bind(&timestamp)
        .execute(&self.db.pool)
        .await?;
        self.load_migration(&id).await
    }

    pub async fn load_migration(&self, id: &str) -> Result<Migration> {
        let row = sqlx::query(&self.db.sql(
            "SELECT id,space_id,model,status,total_eligible,completed,failed
             FROM embedding_migrations WHERE id=?",
        ))
        .bind(id)
        .fetch_optional(&self.db.pool)
        .await?
        .with_context(|| format!("unknown migration {id}"))?;
        Ok(Migration {
            id: row.try_get("id")?,
            space_id: row.try_get("space_id")?,
            model: row.try_get("model")?,
            status: row.try_get("status")?,
            total_eligible: row.try_get("total_eligible")?,
            completed: row.try_get("completed")?,
            failed: row.try_get("failed")?,
        })
    }

    async fn eligible_records(&self) -> Result<Vec<RecordText>> {
        let payload_column = match self.db.backend {
            Backend::Sqlite => "payload_json",
            Backend::Postgres => "payload_json::text",
        };
        let sql = format!(
            "SELECT id,problem,outcome,result_summary,{payload_column} AS payload_text
             FROM records
             WHERE status <> 'trashed'
             ORDER BY created_at, id"
        );
        let rows = sqlx::query(&self.db.sql(&sql))
            .fetch_all(&self.db.pool)
            .await?;
        let mut records = Vec::new();
        for row in rows {
            let payload: Value = row
                .try_get::<Option<String>, _>("payload_text")
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_else(|| json!({}));
            let text = document_text(
                &row.try_get::<String, _>("problem").unwrap_or_default(),
                &row.try_get::<String, _>("outcome").unwrap_or_default(),
                &row.try_get::<String, _>("result_summary").unwrap_or_default(),
                &payload,
            );
            if text.trim().is_empty() {
                continue;
            }
            records.push(RecordText {
                id: row.try_get("id")?,
                hash: content_hash(&text),
            });
        }
        Ok(records)
    }

    /// Plan deterministic chunks for records not already covered by a matching
    /// content hash. Safe to run repeatedly; existing chunks are not recreated.
    pub async fn plan_jobs(&self, migration_id: &str) -> Result<usize> {
        let migration = self.load_migration(migration_id).await?;
        ensure!(
            migration.model == self.model
                && migration.space_id == space_id(&self.model, self.dimensions, &self.input_format),
            "migration belongs to a different vector space"
        );
        let records = self.eligible_records().await?;
        let total_eligible = records.len() as i64;
        let covered: HashMap<String, String> = sqlx::query(&self.db.sql(
            "SELECT record_id,content_hash FROM record_embeddings_versioned
             WHERE model=? AND dimensions=? AND input_format=?",
        ))
        .bind(&self.model)
        .bind(self.dimensions as i64)
        .bind(&self.input_format)
        .fetch_all(&self.db.pool)
        .await?
        .into_iter()
        .filter_map(|row| {
            Some((
                row.try_get::<String, _>("record_id").ok()?,
                row.try_get::<String, _>("content_hash").ok()?,
            ))
        })
        .collect();

        let assigned: HashMap<String, String> = sqlx::query(&self.db.sql(
            "SELECT i.record_id,i.content_hash
             FROM embedding_batch_items i
             JOIN embedding_batch_jobs j ON j.id=i.job_id
             WHERE j.migration_id=? AND j.status <> 'failed'",
        ))
        .bind(migration_id)
        .fetch_all(&self.db.pool)
        .await?
        .into_iter()
        .filter_map(|row| {
            Some((
                row.try_get::<String, _>("record_id").ok()?,
                row.try_get::<String, _>("content_hash").ok()?,
            ))
        })
        .collect();
        let pending: Vec<RecordText> = records
            .into_iter()
            .filter(|record| covered.get(&record.id) != Some(&record.hash))
            .filter(|record| assigned.get(&record.id) != Some(&record.hash))
            .collect();

        let mut created = 0usize;
        for chunk in pending.chunks(BATCH_DOCUMENTS_PER_LINE) {
            let fingerprint = chunk
                .iter()
                .map(|record| format!("{}:{}", record.id, record.hash))
                .collect::<Vec<_>>()
                .join("|");
            let idempotency_key = format!("{migration_id}:{}", content_hash(&fingerprint));
            let job_id = format!("job_{}", content_hash(&idempotency_key));
            let timestamp = now();
            // Reserve the job and all its items atomically. A crash or trigger
            // failure must never leave a job without its records.
            let mut transaction = self.db.pool.begin().await?;
            let inserted = sqlx::query(&self.db.sql(
                "INSERT INTO embedding_batch_jobs
                 (id,migration_id,idempotency_key,status,expected_items,created_at,updated_at)
                 VALUES (?,?,?,'planned',?,?,?) ON CONFLICT(idempotency_key) DO NOTHING",
            ))
            .bind(&job_id)
            .bind(migration_id)
            .bind(&idempotency_key)
            .bind(chunk.len() as i64)
            .bind(&timestamp)
            .bind(&timestamp)
            .execute(&mut *transaction)
            .await?;
            if inserted.rows_affected() == 0 {
                // A terminal failed job with the same content fingerprint is
                // safe to retry: reuse its reservation instead of creating a
                // duplicate billable batch or requiring manual DB edits.
                let existing = sqlx::query(&self.db.sql(
                    "SELECT id,status FROM embedding_batch_jobs WHERE idempotency_key=?",
                ))
                .bind(&idempotency_key)
                .fetch_optional(&mut *transaction)
                .await?;
                if let Some(existing) = existing {
                    let existing_id: String = existing.try_get("id")?;
                    let existing_status: String = existing.try_get("status")?;
                    if existing_status == "failed" {
                        sqlx::query(&self.db.sql(
                            "UPDATE embedding_batch_jobs SET status='planned',error=NULL,
                               provider_batch_id=NULL,input_file_id=NULL,output_file_id=NULL,
                               error_file_id=NULL,expected_items=?,completed_items=0,
                               submitted_at=NULL,completed_at=NULL,updated_at=? WHERE id=?",
                        ))
                        .bind(chunk.len() as i64)
                        .bind(now())
                        .bind(&existing_id)
                        .execute(&mut *transaction)
                        .await?;
                        sqlx::query(&self.db.sql(
                            "UPDATE embedding_batch_items SET status='pending',error=NULL,updated_at=? WHERE job_id=?",
                        ))
                        .bind(now())
                        .bind(&existing_id)
                        .execute(&mut *transaction)
                        .await?;
                        // A terminally failed job never produced usable output.
                        // Replanning it is safe, but it must be rewritten to the
                        // corrected one-document-per-line request shape.
                        for record in chunk {
                            let rewritten = sqlx::query(&self.db.sql(
                                "UPDATE embedding_batch_items
                                 SET custom_id=?,document_index=0,item_count=1,updated_at=?
                                 WHERE job_id=? AND record_id=? AND content_hash=?",
                            ))
                            .bind(item_custom_id(&record.id, &record.hash))
                            .bind(now())
                            .bind(&existing_id)
                            .bind(&record.id)
                            .bind(&record.hash)
                            .execute(&mut *transaction)
                            .await?;
                            ensure!(
                                rewritten.rows_affected() == 1,
                                "failed batch job item mapping is incomplete"
                            );
                        }
                        transaction.commit().await?;
                        created += 1;
                        continue;
                    }
                }
                transaction.rollback().await?;
                continue;
            }
            for record in chunk {
                // One durable custom_id per record/content hash. The provider
                // returns exactly one vector at index 0 for each such line.
                let custom_id = item_custom_id(&record.id, &record.hash);
                sqlx::query(&self.db.sql(
                    "INSERT INTO embedding_batch_items
                     (job_id,custom_id,record_id,content_hash,document_index,item_count,status,created_at,updated_at)
                     VALUES (?,?,?,?,0,1,'pending',?,?) ON CONFLICT(job_id,custom_id,record_id) DO NOTHING",
                ))
                .bind(&job_id)
                .bind(&custom_id)
                .bind(&record.id)
                .bind(&record.hash)
                .bind(&timestamp)
                .bind(&timestamp)
                .execute(&mut *transaction)
                .await?;
            }
            transaction.commit().await?;
            created += 1;
        }

        sqlx::query(&self.db.sql(
            "UPDATE embedding_migrations SET total_eligible=?, updated_at=? WHERE id=?",
        ))
        .bind(total_eligible)
        .bind(now())
        .bind(migration_id)
        .execute(&self.db.pool)
        .await?;
        Ok(created)
    }

    /// Build a JSONL file and create one provider batch. Callers must never
    /// interpret a timeout as safe-to-retry; the job remains `ambiguous`.
    pub async fn submit_job(&self, job_id: &str) -> Result<()> {
        let job = sqlx::query(&self.db.sql(
            "SELECT id,status,idempotency_key,migration_id FROM embedding_batch_jobs WHERE id=?",
        ))
        .bind(job_id)
        .fetch_optional(&self.db.pool)
        .await?
        .with_context(|| format!("unknown batch job {job_id}"))?;
        let status: String = job.try_get("status")?;
        if status == "ambiguous" {
            bail!("batch job {job_id} is ambiguous; reconcile instead of resubmitting");
        }
        if status == "batch_submitting" {
            // The process died or lost the response after the durable
            // reservation. Never create again; switch to reconciliation.
            sqlx::query(&self.db.sql(
                "UPDATE embedding_batch_jobs SET status='ambiguous',error=?,updated_at=? WHERE id=?",
            ))
            .bind("stale batch_submitting reservation recovered")
            .bind(now())
            .bind(job_id)
            .execute(&self.db.pool)
            .await?;
            return Ok(());
        }
        if status != "planned" {
            return Ok(());
        }
        let (base, key) = self.require_batch()?;
        let idempotency_key: String = job.try_get("idempotency_key")?;
        let chunk = self.chunk_for_job(job_id).await?;
        ensure!(!chunk.is_empty(), "batch job has no records");
        // A planned job is never billable yet, so normalizing its item mapping
        // here is safe and also repairs any job queued by an older build.
        self.ensure_single_input_items(job_id, &chunk).await?;
        let mut jsonl = String::new();
        for (custom_id, documents) in self.group_documents(job_id).await? {
            ensure!(
                documents.len() == 1,
                "batch requests must contain exactly one document per line"
            );
            jsonl.push_str(&serde_json::to_string(&batch_request_line(&custom_id, &documents))?);
            jsonl.push('\n');
        }

        let file = self.upload_batch_file(base, key, jsonl.as_bytes()).await?;
        let status_update = sqlx::query(&self.db.sql(
            "UPDATE embedding_batch_jobs SET input_file_id=?,status='batch_submitting',updated_at=?
             WHERE id=? AND status='planned'",
        ))
        .bind(&file)
        .bind(now())
        .bind(job_id)
        .execute(&self.db.pool)
        .await?;
        ensure!(status_update.rows_affected() == 1, "batch job state changed concurrently");

        let body = json!({
            "input_file_id": file,
            "endpoint": BATCH_ENDPOINT,
            "completion_window": BATCH_COMPLETION_WINDOW,
            "metadata": {
                "migration_id": job.try_get::<String, _>("migration_id").unwrap_or_default(),
                "chunk_key": idempotency_key
            }
        });
        let response = self
            .http
            .post(base.join("batches")?)
            .bearer_auth(key.expose_secret())
            .json(&body)
            .send()
            .await;
        match response {
            Ok(response) if response.status().is_success() => {
                let status = response.status();
                let text = read_bounded_response(
                    response,
                    MAX_BATCH_METADATA_BODY,
                    "batch create response",
                )
                .await
                .unwrap_or_default();
                match serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|value| value.get("id").and_then(Value::as_str).map(str::to_owned))
                {
                    Some(batch_id) => {
                        sqlx::query(&self.db.sql(
                            "UPDATE embedding_batch_jobs SET provider_batch_id=?,status='submitted',
                             submitted_at=?,updated_at=? WHERE id=?",
                        ))
                        .bind(batch_id)
                        .bind(now())
                        .bind(now())
                        .bind(job_id)
                        .execute(&self.db.pool)
                        .await?;
                    }
                    None => {
                        // A 2xx with an unparseable body may still have created a
                        // billable batch. Never resubmit automatically.
                        sqlx::query(&self.db.sql(
                            "UPDATE embedding_batch_jobs SET status='ambiguous',error=?,updated_at=? WHERE id=?",
                        ))
                        .bind(format!(
                            "ambiguous batch create: HTTP {} response missing id",
                            status.as_u16()
                        ))
                        .bind(now())
                        .bind(job_id)
                        .execute(&self.db.pool)
                        .await?;
                    }
                }
            }
            Ok(response) => {
                let status = response.status();
                let ambiguous = status.is_server_error();
                let text = read_bounded_response(
                    response,
                    MAX_BATCH_METADATA_BODY,
                    "batch create error response",
                )
                .await
                .unwrap_or_default();
                let value: Option<Value> = serde_json::from_str(&text).ok();
                let summary =
                    provider_error_summary("batch create", Some(status.as_u16()), value.as_ref());
                sqlx::query(&self.db.sql(
                    "UPDATE embedding_batch_jobs SET status=?,error=?,updated_at=? WHERE id=?",
                ))
                .bind(if ambiguous { "ambiguous" } else { "failed" })
                .bind(summary)
                .bind(now())
                .bind(job_id)
                .execute(&self.db.pool)
                .await?;
            }
            Err(error) if error.is_timeout() || error.is_connect() => {
                // Billable creation may have succeeded. Do not retry automatically
                // and never persist transport details that might include secrets.
                sqlx::query(&self.db.sql(
                    "UPDATE embedding_batch_jobs SET status='ambiguous',error=?,updated_at=? WHERE id=?",
                ))
                .bind("ambiguous batch creation: request outcome unknown")
                .bind(now())
                .bind(job_id)
                .execute(&self.db.pool)
                .await?;
            }
            Err(error) => return Err(error).context("batch create request failed"),
        }
        Ok(())
    }

    async fn chunk_for_job(&self, job_id: &str) -> Result<Vec<(String, String, usize)>> {
        let rows = sqlx::query(&self.db.sql(
            "SELECT record_id,content_hash,document_index FROM embedding_batch_items
             WHERE job_id=? ORDER BY record_id",
        ))
        .bind(job_id)
        .fetch_all(&self.db.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| {
                (
                    row.try_get::<String, _>("record_id").unwrap_or_default(),
                    row.try_get::<String, _>("content_hash").unwrap_or_default(),
                    row.try_get::<i64, _>("document_index").unwrap_or(0) as usize,
                )
            })
            .collect())
    }

    /// Rewrite an unsubmitted job into the provider-safe shape: one document per
    /// request line, document index 0, and a distinct stable custom_id per
    /// record/content hash. This never runs for a submitted or ambiguous job.
    async fn ensure_single_input_items(
        &self,
        job_id: &str,
        chunk: &[(String, String, usize)],
    ) -> Result<()> {
        for (record_id, hash, _) in chunk {
            let custom_id = item_custom_id(record_id, hash);
            let updated = sqlx::query(&self.db.sql(
                "UPDATE embedding_batch_items
                 SET custom_id=?,document_index=0,item_count=1,updated_at=?
                 WHERE job_id=? AND record_id=? AND content_hash=?",
            ))
            .bind(&custom_id)
            .bind(now())
            .bind(job_id)
            .bind(record_id)
            .bind(hash)
            .execute(&self.db.pool)
            .await?;
            ensure!(
                updated.rows_affected() == 1,
                "batch job item mapping is incomplete"
            );
        }
        Ok(())
    }

    async fn group_documents(&self, job_id: &str) -> Result<Vec<(String, Vec<String>)>> {
        let rows = sqlx::query(&self.db.sql(
            "SELECT custom_id,record_id,content_hash,document_index
             FROM embedding_batch_items WHERE job_id=? ORDER BY record_id",
        ))
        .bind(job_id)
        .fetch_all(&self.db.pool)
        .await?;
        ensure!(!rows.is_empty(), "batch job has no records");
        let mut seen = HashSet::with_capacity(rows.len());
        let mut lines = Vec::with_capacity(rows.len());
        for row in rows {
            let custom_id: String = row.try_get("custom_id")?;
            let record_id: String = row.try_get("record_id")?;
            let expected_hash: String = row.try_get("content_hash")?;
            let document_index: i64 = row.try_get("document_index")?;
            ensure!(
                document_index == 0,
                "batch item is not a single-input request"
            );
            ensure!(
                seen.insert(custom_id.clone()),
                "batch job custom ids must be unique"
            );
            let text = self.record_text(&record_id).await?;
            ensure!(
                content_hash(&text) == expected_hash,
                "record {record_id} changed after the batch was planned; outbox must catch up"
            );
            lines.push((custom_id, vec![text]));
        }
        Ok(lines)
    }

    async fn record_text(&self, record_id: &str) -> Result<String> {
        let payload_column = match self.db.backend {
            Backend::Sqlite => "payload_json",
            Backend::Postgres => "payload_json::text",
        };
        let sql = format!(
            "SELECT problem,outcome,result_summary,{payload_column} AS payload_text
             FROM records WHERE id=?"
        );
        let row = sqlx::query(&self.db.sql(&sql))
            .bind(record_id)
            .fetch_optional(&self.db.pool)
            .await?
            .with_context(|| format!("record {record_id} disappeared"))?;
        let payload: Value = row
            .try_get::<Option<String>, _>("payload_text")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| json!({}));
        Ok(document_text(
            &row.try_get::<String, _>("problem").unwrap_or_default(),
            &row.try_get::<String, _>("outcome").unwrap_or_default(),
            &row.try_get::<String, _>("result_summary").unwrap_or_default(),
            &payload,
        ))
    }

    async fn upload_batch_file(&self, base: &Url, key: &SecretString, bytes: &[u8]) -> Result<String> {
        let part = reqwest::multipart::Part::bytes(bytes.to_vec())
            .file_name("ma3-batch.jsonl")
            .mime_str("application/jsonl")?;
        let form = reqwest::multipart::Form::new()
            .text("purpose", "batch")
            .part("file", part);
        let response = self
            .http
            .post(base.join("files")?)
            .bearer_auth(key.expose_secret())
            .multipart(form)
            .send()
            .await
            .context("batch file upload failed")?;
        let status = response.status();
        let text = read_bounded_response(
            response,
            MAX_BATCH_METADATA_BODY,
            "batch file upload response",
        )
        .await
        .unwrap_or_default();
        if !status.is_success() {
            let value: Option<Value> = serde_json::from_str(&text).ok();
            bail!(
                "{}",
                provider_error_summary("batch file upload", Some(status.as_u16()), value.as_ref())
            );
        }
        let value: Value = serde_json::from_str(&text).context("batch file response is not JSON")?;
        value
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .context("batch file response has no id")
    }

    pub async fn reconcile_ambiguous(&self, job_id: &str) -> Result<Option<String>> {
        let (base, key) = self.require_batch()?;
        let row = sqlx::query(&self.db.sql(
            "SELECT idempotency_key,status FROM embedding_batch_jobs WHERE id=?",
        ))
        .bind(job_id)
        .fetch_one(&self.db.pool)
        .await?;
        let chunk_key: String = row.try_get("idempotency_key")?;
        let status: String = row.try_get("status")?;
        ensure!(status == "ambiguous", "job is not ambiguous");

        let mut after: Option<String> = None;
        let mut found: Option<String> = None;
        for _ in 0..20 {
            let url = match &after {
                Some(after) => base.join(&format!("batches?limit=100&after={after}"))?,
                None => base.join("batches?limit=100")?,
            };
            let response = self
                .http
                .get(url)
                .bearer_auth(key.expose_secret())
                .send()
                .await?;
            if !response.status().is_success() {
                break;
            }
            let text = read_bounded_response(
                response,
                MAX_BATCH_METADATA_BODY,
                "batch list response",
            )
            .await?;
            let value: Value =
                serde_json::from_str(&text).context("batch list response is not JSON")?;
            let items = value
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            found = items
                .iter()
                .find(|item| {
                    item.get("metadata")
                        .and_then(|m| m.get("chunk_key"))
                        .and_then(Value::as_str)
                        == Some(chunk_key.as_str())
                })
                .and_then(|item| item.get("id").and_then(Value::as_str))
                .map(str::to_owned);
            if found.is_some() || !value.get("has_more").and_then(Value::as_bool).unwrap_or(false) {
                break;
            }
            after = value
                .get("last_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| items.last().and_then(|item| item.get("id").and_then(Value::as_str).map(str::to_owned)));
            if after.is_none() {
                break;
            }
        }
        if let Some(batch_id) = found {
            sqlx::query(&self.db.sql(
                "UPDATE embedding_batch_jobs SET provider_batch_id=?,status='submitted',updated_at=?
                 WHERE id=?",
            ))
            .bind(&batch_id)
            .bind(now())
            .bind(job_id)
            .execute(&self.db.pool)
            .await?;
            Ok(Some(batch_id))
        } else {
            Ok(None)
        }
    }

    /// Poll one non-terminal job and download its output when complete.
    pub async fn poll_job(&self, job_id: &str) -> Result<()> {
        let (base, key) = self.require_batch()?;
        let row = sqlx::query(&self.db.sql(
            "SELECT provider_batch_id,status FROM embedding_batch_jobs WHERE id=?",
        ))
        .bind(job_id)
        .fetch_one(&self.db.pool)
        .await?;
        let status: String = row.try_get("status")?;
        if matches!(status.as_str(), "completed" | "failed" | "ambiguous" | "planned") {
            return Ok(());
        }
        let batch_id: String = row
            .try_get::<Option<String>, _>("provider_batch_id")?
            .context("job has no provider batch id")?;
        let response = self
            .http
            .get(base.join(&format!("batches/{batch_id}"))?)
            .bearer_auth(key.expose_secret())
            .send()
            .await?;
        let http_status = response.status();
        let text = read_bounded_response(
            response,
            MAX_BATCH_METADATA_BODY,
            "batch status response",
        )
        .await?;
        if !http_status.is_success() {
            let value: Option<Value> = serde_json::from_str(&text).ok();
            bail!(
                "{}",
                provider_error_summary("batch status", Some(http_status.as_u16()), value.as_ref())
            );
        }
        let value: Value = serde_json::from_str(&text).context("batch status is not JSON")?;
        let provider_status = value
            .get("status")
            .and_then(Value::as_str)
            .context("batch status response has no status")?
            .to_owned();
        // Never copy an arbitrary provider string into the durable job status.
        ensure!(
            matches!(
                provider_status.as_str(),
                "validating"
                    | "queued"
                    | "pending"
                    | "in_progress"
                    | "running"
                    | "finalizing"
                    | "completed"
                    | "failed"
                    | "expired"
                    | "cancelling"
                    | "cancelled"
            ),
            "batch status response has an unexpected status"
        );
        let output_file = value.get("output_file_id").and_then(Value::as_str);
        let error_file = value.get("error_file_id").and_then(Value::as_str);
        sqlx::query(&self.db.sql(
            "UPDATE embedding_batch_jobs SET status=?,output_file_id=?,error_file_id=?,updated_at=?
             WHERE id=?",
        ))
        .bind(&provider_status)
        .bind(output_file)
        .bind(error_file)
        .bind(now())
        .bind(job_id)
        .execute(&self.db.pool)
        .await?;

        if provider_status == "completed" {
            if let Some(file) = output_file {
                let content = self.download_file(base, key, file).await?;
                self.apply_output(job_id, &content).await?;
            }
            if let Some(file) = error_file {
                let content = self.download_file(base, key, file).await?;
                self.apply_errors(job_id, &content).await?;
            }
            sqlx::query(&self.db.sql(
                "UPDATE embedding_batch_jobs SET completed_at=?,updated_at=? WHERE id=?",
            ))
            .bind(now())
            .bind(now())
            .bind(job_id)
            .execute(&self.db.pool)
            .await?;
        } else if matches!(provider_status.as_str(), "failed" | "expired" | "cancelled") {
            sqlx::query(&self.db.sql(
                "UPDATE embedding_batch_jobs SET status='failed',error=?,updated_at=? WHERE id=?",
            ))
            .bind(provider_error_summary(
                "batch failed",
                Some(http_status.as_u16()),
                Some(&value),
            ))
            .bind(now())
            .bind(job_id)
            .execute(&self.db.pool)
            .await?;
        }
        Ok(())
    }

    async fn download_file(&self, base: &Url, key: &SecretString, file_id: &str) -> Result<String> {
        let response = self
            .http
            .get(base.join(&format!("files/{file_id}/content"))?)
            .bearer_auth(key.expose_secret())
            .send()
            .await?;
        let status = response.status();
        let content = read_bounded_response(response, MAX_BATCH_FILE_BODY, "batch file content").await?;
        if !status.is_success() {
            let value: Option<Value> = serde_json::from_str(&content).ok();
            bail!(
                "{}",
                provider_error_summary("batch file download", Some(status.as_u16()), value.as_ref())
            );
        }
        Ok(content)
    }

    async fn apply_output(&self, job_id: &str, content: &str) -> Result<usize> {
        let items = self.items_for_job(job_id).await?;
        let mut applied = 0usize;
        let mut line_count = 0usize;
        for line in content.lines().filter(|line| !line.trim().is_empty()) {
            line_count += 1;
            ensure!(
                line_count <= MAX_BATCH_OUTPUT_LINES,
                "batch output has too many lines"
            );
            ensure!(
                line.len() <= MAX_BATCH_OUTPUT_LINE,
                "batch output line exceeds size limit"
            );
            let value: Value = serde_json::from_str(line).context("invalid batch output line")?;
            let custom_id = value
                .get("custom_id")
                .and_then(Value::as_str)
                .context("batch output line has no custom_id")?;
            let Some(group) = items.get(custom_id) else {
                continue;
            };
            if value.get("error").is_some_and(|error| !error.is_null()) {
                let summary = provider_error_summary("batch item failed", None, Some(&value));
                self.mark_items_failed(job_id, custom_id, &summary).await?;
                continue;
            }
            let body = value
                .get("response")
                .and_then(|response| response.get("body"));
            let Some(body) = body else { continue };
            let vectors = match parse_embeddings(body, group.len(), self.dimensions) {
                Ok(vectors) => vectors,
                Err(error) => {
                    self.mark_items_failed(job_id, custom_id, &error.to_string()).await?;
                    continue;
                }
            };
            for (record_id, hash, index) in group {
                // The record must still match the content hash planned for this
                // batch item. If it changed while the batch was in flight, never
                // store a stale vector; the outbox owns the newer content.
                let current_hash = match self.record_text(record_id).await {
                    Ok(current) => Some(content_hash(&current)),
                    Err(_) => None,
                };
                match current_hash {
                    Some(current_hash) if current_hash == *hash => {}
                    Some(current_hash) => {
                        ReembeddingService::enqueue_outbox(
                            &self.db,
                            record_id,
                            &current_hash,
                            "upsert",
                        )
                        .await?;
                        sqlx::query(&self.db.sql(
                            "UPDATE embedding_batch_items SET status='failed',error=?,updated_at=?
                             WHERE job_id=? AND custom_id=? AND record_id=?",
                        ))
                        .bind("record content changed after batch plan")
                        .bind(now())
                        .bind(job_id)
                        .bind(custom_id)
                        .bind(record_id)
                        .execute(&self.db.pool)
                        .await?;
                        continue;
                    }
                    None => {
                        sqlx::query(&self.db.sql(
                            "UPDATE embedding_batch_items SET status='failed',error=?,updated_at=?
                             WHERE job_id=? AND custom_id=? AND record_id=?",
                        ))
                        .bind("record disappeared after batch plan")
                        .bind(now())
                        .bind(job_id)
                        .bind(custom_id)
                        .bind(record_id)
                        .execute(&self.db.pool)
                        .await?;
                        continue;
                    }
                }
                let vector = &vectors[*index];
                self.store_vector(record_id, hash, vector).await?;
                sqlx::query(&self.db.sql(
                    "UPDATE embedding_batch_items SET status='completed',error=NULL,updated_at=?
                     WHERE job_id=? AND custom_id=? AND record_id=?",
                ))
                .bind(now())
                .bind(job_id)
                .bind(custom_id)
                .bind(record_id)
                .execute(&self.db.pool)
                .await?;
                applied += 1;
            }
        }
        self.refresh_job_counts(job_id).await?;
        Ok(applied)
    }

    async fn apply_errors(&self, job_id: &str, content: &str) -> Result<()> {
        let mut line_count = 0usize;
        for line in content.lines().filter(|line| !line.trim().is_empty()) {
            line_count += 1;
            ensure!(
                line_count <= MAX_BATCH_OUTPUT_LINES,
                "batch error file has too many lines"
            );
            ensure!(
                line.len() <= MAX_BATCH_OUTPUT_LINE,
                "batch error file line exceeds size limit"
            );
            let value: Value = serde_json::from_str(line).context("invalid batch error line")?;
            if let Some(custom_id) = value.get("custom_id").and_then(Value::as_str) {
                let summary = provider_error_summary("batch item failed", None, Some(&value));
                self.mark_items_failed(job_id, custom_id, &summary).await?;
            }
        }
        Ok(())
    }

    async fn items_for_job(
        &self,
        job_id: &str,
    ) -> Result<HashMap<String, Vec<(String, String, usize)>>> {
        let rows = sqlx::query(&self.db.sql(
            "SELECT custom_id,record_id,content_hash,document_index
             FROM embedding_batch_items WHERE job_id=? ORDER BY custom_id,document_index",
        ))
        .bind(job_id)
        .fetch_all(&self.db.pool)
        .await?;
        let mut map: HashMap<String, Vec<(String, String, usize)>> = HashMap::new();
        for row in rows {
            map.entry(row.try_get("custom_id")?)
                .or_default()
                .push((
                    row.try_get("record_id")?,
                    row.try_get("content_hash")?,
                    row.try_get::<i64, _>("document_index")? as usize,
                ));
        }
        Ok(map)
    }

    async fn mark_items_failed(&self, job_id: &str, custom_id: &str, error: &str) -> Result<()> {
        sqlx::query(&self.db.sql(
            "UPDATE embedding_batch_items SET status='failed',error=?,updated_at=?
             WHERE job_id=? AND custom_id=?",
        ))
        .bind(truncate(error, MAX_STORED_ERROR_CHARS))
        .bind(now())
        .bind(job_id)
        .bind(custom_id)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    async fn store_vector(&self, record_id: &str, hash: &str, vector: &[f32]) -> Result<()> {
        ensure!(
            vector.len() == self.dimensions,
            "refusing to store a mismatched vector space"
        );
        let row = sqlx::query(&self.db.sql(
            "SELECT library_id,status,created_by FROM records WHERE id=?",
        ))
        .bind(record_id)
        .fetch_optional(&self.db.pool)
        .await?;
        let Some(row) = row else { return Ok(()) };
        let library_id: String = row.try_get("library_id")?;
        let status: String = row.try_get("status")?;
        let created_by: Option<String> = row.try_get("created_by").ok();
        let blob = serialize_f32_le(vector);
        sqlx::query(&self.db.sql(
            "INSERT INTO record_embeddings_versioned
             (record_id,model,dimensions,input_format,content_hash,library_id,status,created_by,embedding,created_at)
             VALUES (?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(record_id,model,dimensions,input_format) DO UPDATE SET
               content_hash=excluded.content_hash,
               library_id=excluded.library_id,
               status=excluded.status,
               created_by=excluded.created_by,
               embedding=excluded.embedding,
               created_at=excluded.created_at",
        ))
        .bind(record_id)
        .bind(&self.model)
        .bind(self.dimensions as i64)
        .bind(&self.input_format)
        .bind(hash)
        .bind(library_id)
        .bind(status)
        .bind(created_by)
        .bind(blob)
        .bind(now())
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    async fn refresh_job_counts(&self, job_id: &str) -> Result<()> {
        let completed: i64 = sqlx::query_scalar(&self.db.sql(
            "SELECT COUNT(*) FROM embedding_batch_items WHERE job_id=? AND status='completed'",
        ))
        .bind(job_id)
        .fetch_one(&self.db.pool)
        .await?;
        let failed: i64 = sqlx::query_scalar(&self.db.sql(
            "SELECT COUNT(*) FROM embedding_batch_items WHERE job_id=? AND status='failed'",
        ))
        .bind(job_id)
        .fetch_one(&self.db.pool)
        .await?;
        let expected: i64 = sqlx::query_scalar(&self.db.sql(
            "SELECT COUNT(*) FROM embedding_batch_items WHERE job_id=?",
        ))
        .bind(job_id)
        .fetch_one(&self.db.pool)
        .await?;
        let status = if completed + failed >= expected {
            if failed > 0 { "failed" } else { "completed" }
        } else {
            "in_progress"
        };
        sqlx::query(&self.db.sql(
            "UPDATE embedding_batch_jobs SET completed_items=?,status=?,updated_at=? WHERE id=?",
        ))
        .bind(completed)
        .bind(status)
        .bind(now())
        .bind(job_id)
        .execute(&self.db.pool)
        .await?;
        sqlx::query(&self.db.sql(
            "UPDATE embedding_migrations SET completed=
               (SELECT COUNT(*) FROM embedding_batch_items i
                JOIN embedding_batch_jobs j ON j.id=i.job_id
                WHERE j.migration_id=embedding_migrations.id AND i.status='completed'),
             failed=
               (SELECT COUNT(*) FROM embedding_batch_items i
                JOIN embedding_batch_jobs j ON j.id=i.job_id
                WHERE j.migration_id=embedding_migrations.id AND i.status='failed'),
             updated_at=?
             WHERE id=(SELECT migration_id FROM embedding_batch_jobs WHERE id=?)",
        ))
        .bind(now())
        .bind(job_id)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn coverage(&self, migration_id: &str) -> Result<Coverage> {
        let migration = self.load_migration(migration_id).await?;
        // Coverage is computed against current eligible content hashes, not only
        // rows planned in this migration, so records already carrying a matching
        // versioned vector are correctly counted as covered.
        let records = self.eligible_records().await?;
        let versioned: HashMap<String, String> = sqlx::query(&self.db.sql(
            "SELECT record_id,content_hash FROM record_embeddings_versioned
             WHERE model=? AND dimensions=? AND input_format=?",
        ))
        .bind(&self.model)
        .bind(self.dimensions as i64)
        .bind(&self.input_format)
        .fetch_all(&self.db.pool)
        .await?
        .into_iter()
        .filter_map(|row| {
            Some((
                row.try_get::<String, _>("record_id").ok()?,
                row.try_get::<String, _>("content_hash").ok()?,
            ))
        })
        .collect();
        let total_eligible = records.len() as i64;
        let covered = records
            .iter()
            .filter(|record| versioned.get(&record.id) == Some(&record.hash))
            .count() as i64;
        let mismatched = records
            .iter()
            .filter(|record| {
                versioned
                    .get(&record.id)
                    .is_some_and(|hash| hash != &record.hash)
            })
            .count() as i64;
        let pending_jobs: i64 = sqlx::query_scalar(&self.db.sql(
            "SELECT COUNT(*) FROM embedding_batch_jobs
             WHERE migration_id=? AND status NOT IN ('completed','failed')",
        ))
        .bind(migration_id)
        .fetch_one(&self.db.pool)
        .await?;
        let failed: i64 = sqlx::query_scalar(&self.db.sql(
            "SELECT COUNT(*) FROM embedding_batch_items i
             JOIN embedding_batch_jobs j ON j.id=i.job_id
             WHERE j.migration_id=? AND i.status='failed'",
        ))
        .bind(migration_id)
        .fetch_one(&self.db.pool)
        .await?;
        let missing = (total_eligible - covered).max(0);
        // A failed historical item is not a permanent blocker when the current
        // corpus is fully covered and no job is still pending: incremental
        // outbox repair may have replaced that content already.
        let complete =
            total_eligible > 0 && missing == 0 && mismatched == 0 && pending_jobs == 0;
        sqlx::query(&self.db.sql(
            "UPDATE embedding_migrations
             SET total_eligible=?, completed=?, failed=?, status=?, updated_at=? WHERE id=?",
        ))
        .bind(total_eligible)
        .bind(covered)
        .bind(failed)
        .bind(if complete { "completed" } else { "in_progress" })
        .bind(now())
        .bind(migration_id)
        .execute(&self.db.pool)
        .await?;
        if complete {
            sqlx::query(&self.db.sql(
                "UPDATE embedding_spaces SET status='ready' WHERE id=?",
            ))
            .bind(migration.space_id)
            .execute(&self.db.pool)
            .await
            .ok();
        }
        Ok(Coverage {
            migration_id: migration_id.to_owned(),
            total_eligible,
            covered,
            missing,
            mismatched,
            failed,
            pending_jobs,
            complete,
        })
    }

    /// Durable outbox entry for a write during (or after) migration.
    pub async fn enqueue_outbox(
        db: &Database,
        record_id: &str,
        hash: &str,
        operation: &str,
    ) -> Result<()> {
        let timestamp = now();
        sqlx::query(&db.sql(
            "INSERT INTO embedding_outbox
             (id,record_id,content_hash,operation,status,attempts,created_at,updated_at)
             VALUES (?,?,?,?,'pending',0,?,?)
             ON CONFLICT(record_id) DO UPDATE SET
               content_hash=excluded.content_hash,
               operation=excluded.operation,
               status='pending',
               next_attempt_at=NULL,
               last_error=NULL,
               updated_at=excluded.updated_at",
        ))
        .bind(format!("ob_{}", Uuid::new_v4().simple()))
        .bind(record_id)
        .bind(hash)
        .bind(operation)
        .bind(&timestamp)
        .bind(&timestamp)
        .execute(&db.pool)
        .await?;
        Ok(())
    }

    /// Process due outbox rows with the synchronous online API.
    ///
    /// Each row is claimed with a durable lease before any network call, so two
    /// processes (or two blue/green slots) cannot encode the same content twice.
    pub async fn process_outbox(&self, limit: usize) -> Result<usize> {
        let client = self.require_client()?;
        let lease_until = (Utc::now() + chrono::Duration::seconds(300))
            .to_rfc3339();
        let claim_token = Uuid::new_v4().simple().to_string();
        let candidates = sqlx::query(&self.db.sql(
            "SELECT id,record_id,content_hash,operation,content_hash AS expected_hash
             FROM embedding_outbox
             WHERE status='pending'
               AND (next_attempt_at IS NULL OR next_attempt_at<=?)
               AND (lease_until IS NULL OR lease_until<=?)
             ORDER BY created_at LIMIT ?",
        ))
        .bind(now())
        .bind(now())
        .bind(limit as i64)
        .fetch_all(&self.db.pool)
        .await?;
        let mut processed = 0usize;
        for row in candidates {
            let outbox_id: String = row.try_get("id")?;
            let record_id: String = row.try_get("record_id")?;
            let expected_hash: String = row.try_get("content_hash")?;
            let operation: String = row.try_get("operation")?;
            let claimed = sqlx::query(&self.db.sql(
                "UPDATE embedding_outbox SET status='processing', lease_until=?, claimed_by=?, updated_at=?
                 WHERE id=? AND status='pending'
                   AND (lease_until IS NULL OR lease_until<=?)",
            ))
            .bind(&lease_until)
            .bind(&claim_token)
            .bind(now())
            .bind(&outbox_id)
            .bind(now())
            .execute(&self.db.pool)
            .await?;
            if claimed.rows_affected() == 0 {
                continue;
            }
            if operation == "delete" {
                sqlx::query(&self.db.sql(
                    "DELETE FROM record_embeddings_versioned WHERE record_id=?",
                ))
                .bind(&record_id)
                .execute(&self.db.pool)
                .await?;
                sqlx::query(&self.db.sql(
                    "DELETE FROM embedding_outbox WHERE id=? AND claimed_by=?",
                ))
                .bind(&outbox_id)
                .bind(&claim_token)
                .execute(&self.db.pool)
                .await?;
                processed += 1;
                continue;
            }
            let text = match self.record_text(&record_id).await {
                Ok(text) => text,
                Err(error) => {
                    self.fail_outbox(&outbox_id, &claim_token, &error.to_string()).await?;
                    continue;
                }
            };
            let hash = content_hash(&text);
            if hash != expected_hash {
                // The record changed while this job was in flight. Keep the row
                // durable for the newer content instead of deleting it or storing
                // a vector for stale text.
                sqlx::query(&self.db.sql(
                    "UPDATE embedding_outbox SET content_hash=?, status='pending', lease_until=NULL,
                       claimed_by=NULL, updated_at=?
                     WHERE id=? AND content_hash=?",
                ))
                .bind(&hash)
                .bind(now())
                .bind(&outbox_id)
                .bind(&expected_hash)
                .execute(&self.db.pool)
                .await?;
                continue;
            }
            match client.embed_inputs(std::slice::from_ref(&text)).await {
                Ok(mut vectors) => {
                    if let Some(vector) = vectors.pop() {
                        self.store_vector(&record_id, &hash, &vector).await?;
                    }
                    sqlx::query(&self.db.sql(
                        "DELETE FROM embedding_outbox WHERE id=? AND content_hash=? AND claimed_by=?",
                    ))
                    .bind(&outbox_id)
                    .bind(&expected_hash)
                    .bind(&claim_token)
                    .execute(&self.db.pool)
                    .await?;
                    processed += 1;
                }
                Err(error) => {
                    self.fail_outbox(&outbox_id, &claim_token, &error.to_string())
                        .await?
                }
            }
        }
        Ok(processed)
    }

    async fn fail_outbox(&self, outbox_id: &str, claim_token: &str, error: &str) -> Result<()> {
        let row = sqlx::query(&self.db.sql(
            "SELECT attempts FROM embedding_outbox WHERE id=?",
        ))
        .bind(outbox_id)
        .fetch_one(&self.db.pool)
        .await?;
        let attempts: i64 = row.try_get::<i64, _>("attempts")? + 1;
        let delay_minutes = (1i64 << attempts.min(8)).min(360);
        let next = chrono::Utc::now() + chrono::Duration::minutes(delay_minutes);
        sqlx::query(&self.db.sql(
            "UPDATE embedding_outbox SET attempts=?,next_attempt_at=?,last_error=?,updated_at=?,
               status='pending', lease_until=NULL, claimed_by=NULL
             WHERE id=? AND claimed_by=?",
        ))
        .bind(attempts)
        .bind(next.to_rfc3339())
        .bind(truncate(error, MAX_STORED_ERROR_CHARS))
        .bind(now())
        .bind(outbox_id)
        .bind(claim_token)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn list_jobs(&self, migration_id: &str) -> Result<Vec<Value>> {
        let rows = sqlx::query(&self.db.sql(
            "SELECT id,status,expected_items,completed_items,provider_batch_id,error
             FROM embedding_batch_jobs WHERE migration_id=? ORDER BY created_at",
        ))
        .bind(migration_id)
        .fetch_all(&self.db.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| {
                json!({
                    "id": row.try_get::<String,_>("id").unwrap_or_default(),
                    "status": row.try_get::<String,_>("status").unwrap_or_default(),
                    "expected_items": row.try_get::<i64,_>("expected_items").unwrap_or(0),
                    "completed_items": row.try_get::<i64,_>("completed_items").unwrap_or(0),
                    "provider_batch_id": row.try_get::<Option<String>,_>("provider_batch_id").ok().flatten(),
                    "error": row.try_get::<Option<String>,_>("error").ok().flatten(),
                })
            })
            .collect())
    }
}

/// Stable provider request id for one record version. The content hash is part
/// of the identity so changed content is never mistaken for an older request.
fn item_custom_id(record_id: &str, hash: &str) -> String {
    content_hash(&format!("{record_id}\u{1f}{hash}"))
}

/// Read a provider response without ever buffering more than `limit` bytes.
/// Content-Length is only a hint, so the stream itself is bounded.
async fn read_bounded_response(
    mut response: reqwest::Response,
    limit: usize,
    label: &str,
) -> Result<String> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        bail!("{label} exceeds size limit");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("{label} read failed"))?
    {
        ensure!(
            body.len().saturating_add(chunk.len()) <= limit,
            "{label} exceeds size limit"
        );
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).with_context(|| format!("{label} is not UTF-8"))
}

fn lookup<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

fn safe_token(value: &Value, path: &[&str]) -> Option<String> {
    let raw = match lookup(value, path)? {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    let token: String = raw
        .chars()
        .take(MAX_SAFE_FIELD_CHARS)
        .filter(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | ':' | '/')
        })
        .collect();
    (!token.is_empty()).then_some(token)
}

fn safe_number(value: &Value, path: &[&str]) -> Option<u64> {
    lookup(value, path)?.as_u64()
}

fn push_field(parts: &mut Vec<String>, name: &str, token: Option<String>) {
    if let Some(token) = token {
        let entry = format!("{name}={token}");
        if !parts.iter().any(|existing| existing == &entry) {
            parts.push(entry);
        }
    }
}

/// Only bounded status/code/request-id metadata may enter durable storage.
/// Provider messages, bodies and document text are never copied.
fn provider_error_summary(label: &str, status: Option<u16>, value: Option<&Value>) -> String {
    let mut parts = Vec::new();
    let status = status.or_else(|| {
        value
            .and_then(|value| safe_number(value, &["response", "status_code"]))
            .map(|code| code.min(u16::MAX as u64) as u16)
    });
    if let Some(status) = status {
        parts.push(format!("status={status}"));
    }
    if let Some(value) = value {
        push_field(&mut parts, "code", safe_token(value, &["error", "code"]));
        push_field(
            &mut parts,
            "code",
            safe_token(value, &["response", "body", "error", "code"]),
        );
        push_field(&mut parts, "code", safe_token(value, &["code"]));
        push_field(&mut parts, "code", safe_token(value, &["error", "type"]));
        push_field(&mut parts, "request_id", safe_token(value, &["request_id"]));
        push_field(
            &mut parts,
            "request_id",
            safe_token(value, &["response", "request_id"]),
        );
        push_field(
            &mut parts,
            "request_id",
            safe_token(value, &["error", "request_id"]),
        );
        if let Some(errors) = value.get("errors").and_then(Value::as_array) {
            for error in errors.iter().take(5) {
                push_field(&mut parts, "code", safe_token(error, &["code"]));
                push_field(&mut parts, "code", safe_token(error, &["type"]));
                push_field(
                    &mut parts,
                    "request_id",
                    safe_token(error, &["request_id"]),
                );
            }
        }
    }
    let message = if parts.is_empty() {
        format!("{label} failed")
    } else {
        format!("{label}: {}", parts.join(" "))
    };
    truncate(&message, MAX_STORED_ERROR_CHARS)
}

fn space_id(model: &str, dimensions: usize, format: &str) -> String {
    format!(
        "space_{}_{}_{}",
        model.replace(['.', '/', '-'], "_"),
        dimensions,
        &content_hash(format)[..16]
    )
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

fn truncate(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;
    use secrecy::SecretString;

    async fn test_db() -> Database {
        let db = Database::connect(&SecretString::from("sqlite::memory:".to_owned()))
            .await
            .unwrap();
        schema::initialize(&db).await.unwrap();
        db
    }

    async fn insert_record(db: &Database, id: &str, problem: &str) {
        sqlx::query(
            "INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at)
             VALUES (?, 'lib_default','active',?,'outcome','summary','{\"tags\":[\"tag\"]}','2025-01-01T00:00:00Z')",
        )
        .bind(id)
        .bind(problem)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn planning_chunks_records_and_is_idempotent() {
        let db = test_db().await;
        for index in 0..45 {
            insert_record(&db, &format!("rec_{index}"), &format!("problem {index}")).await;
        }
        let service = ReembeddingService::offline(db.clone());
        let migration = service.create_migration().await.unwrap();
        assert_eq!(service.plan_jobs(&migration.id).await.unwrap(), 3);
        assert_eq!(service.plan_jobs(&migration.id).await.unwrap(), 0);
        let items: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM embedding_batch_items i
             JOIN embedding_batch_jobs j ON j.id=i.job_id WHERE j.migration_id=?",
        )
        .bind(&migration.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(items, 45);
        let migration = service.load_migration(&migration.id).await.unwrap();
        assert_eq!(migration.total_eligible, 45);
    }

    #[tokio::test]
    async fn plan_skips_records_with_matching_versioned_hash() {
        let db = test_db().await;
        insert_record(&db, "rec_a", "alpha").await;
        insert_record(&db, "rec_b", "beta").await;
        let service = ReembeddingService::offline(db.clone());
        let migration = service.create_migration().await.unwrap();
        service.plan_jobs(&migration.id).await.unwrap();
        let text = "alpha. outcome. summary. tag";
        sqlx::query(
            "INSERT INTO record_embeddings_versioned
             (record_id,model,dimensions,input_format,content_hash,library_id,status,embedding,created_at)
             VALUES ('rec_a',?,?,?,?, 'lib_default','active',?,'2025-01-01T00:00:00Z')",
        )
        .bind(FLASH_MODEL)
        .bind(FLASH_DIMENSIONS as i64)
        .bind(EMBEDDING_FORMAT)
        .bind(content_hash(text))
        .bind(vec![0u8; FLASH_DIMENSIONS * 4])
        .execute(&db.pool)
        .await
        .unwrap();
        let newer = service.create_migration().await.unwrap();
        assert_eq!(service.plan_jobs(&newer.id).await.unwrap(), 1);
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM embedding_batch_items i
             JOIN embedding_batch_jobs j ON j.id=i.job_id WHERE j.migration_id=?",
        )
        .bind(&newer.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn outbox_is_durable_and_deduplicated() {
        let db = test_db().await;
        insert_record(&db, "rec_a", "alpha").await;
        ReembeddingService::enqueue_outbox(&db, "rec_a", "hash1", "upsert")
            .await
            .unwrap();
        ReembeddingService::enqueue_outbox(&db, "rec_a", "hash2", "upsert")
            .await
            .unwrap();
        let rows = sqlx::query("SELECT content_hash,status FROM embedding_outbox")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].try_get::<String, _>("content_hash").unwrap(), "hash2");
        assert_eq!(rows[0].try_get::<String, _>("status").unwrap(), "pending");
    }

    #[test]
    fn batch_output_parses_custom_id_and_index() {
        let value: Value = serde_json::from_str(
            r#"{"custom_id":"c1","response":{"status_code":200,"body":{"data":[{"index":1,"embedding":[0,1]},{"index":0,"embedding":[1,0]}]}}}"#,
        )
        .unwrap();
        let body = value.get("response").unwrap().get("body").unwrap();
        let vectors = parse_embeddings(body, 2, 2).unwrap();
        assert_eq!(vectors[0], vec![1.0, 0.0]);
        assert_eq!(vectors[1], vec![0.0, 1.0]);
    }

    #[tokio::test]
    async fn ambiguous_jobs_are_never_auto_resubmitted() {
        let db = test_db().await;
        let service = ReembeddingService::offline(db.clone());
        let migration = service.create_migration().await.unwrap();
        insert_record(&db, "rec_a", "alpha").await;
        service.plan_jobs(&migration.id).await.unwrap();
        let job: String = sqlx::query_scalar("SELECT id FROM embedding_batch_jobs LIMIT 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE embedding_batch_jobs SET status='ambiguous' WHERE id=?")
            .bind(&job)
            .execute(&db.pool)
            .await
            .unwrap();
        let error = service.submit_job(&job).await.unwrap_err().to_string();
        assert!(error.contains("ambiguous"));
    }

    #[tokio::test]
    async fn coverage_counts_pre_existing_matching_vectors() {
        let db = test_db().await;
        insert_record(&db, "rec_a", "alpha").await;
        let service = ReembeddingService::offline(db.clone());
        let text = "alpha. outcome. summary. tag";
        sqlx::query(
            "INSERT INTO record_embeddings_versioned
             (record_id,model,dimensions,input_format,content_hash,library_id,status,embedding,created_at)
             VALUES ('rec_a',?,?,?,?, 'lib_default','active',?,'2025-01-01T00:00:00Z')",
        )
        .bind(FLASH_MODEL)
        .bind(FLASH_DIMENSIONS as i64)
        .bind(EMBEDDING_FORMAT)
        .bind(content_hash(text))
        .bind(vec![0u8; FLASH_DIMENSIONS * 4])
        .execute(&db.pool)
        .await
        .unwrap();
        let migration = service.create_migration().await.unwrap();
        assert_eq!(service.plan_jobs(&migration.id).await.unwrap(), 0);
        let coverage = service.coverage(&migration.id).await.unwrap();
        assert_eq!(coverage.total_eligible, 1);
        assert_eq!(coverage.covered, 1);
        assert!(coverage.complete);
    }

    #[tokio::test]
    async fn batch_output_is_mapped_by_custom_id_and_index_into_coverage() {
        let db = test_db().await;
        insert_record(&db, "rec_a", "alpha").await;
        let service = ReembeddingService::offline(db.clone());
        let migration = service.create_migration().await.unwrap();
        service.plan_jobs(&migration.id).await.unwrap();
        let job: String = sqlx::query_scalar("SELECT id FROM embedding_batch_jobs LIMIT 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let custom_id: String = sqlx::query_scalar(
            "SELECT custom_id FROM embedding_batch_items WHERE job_id=? LIMIT 1",
        )
        .bind(&job)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        let mut vector = vec![0.0f64; FLASH_DIMENSIONS];
        vector[0] = 1.0;
        let line = json!({
            "custom_id": custom_id,
            "response": {"status_code": 200, "body": {"data": [{"index": 0, "embedding": vector}]}}
        })
        .to_string();
        let applied = service.apply_output(&job, &line).await.unwrap();
        assert_eq!(applied, 1);
        let coverage = service.coverage(&migration.id).await.unwrap();
        assert_eq!(coverage.covered, 1);
        assert!(coverage.complete, "{:?}", coverage);
    }


    #[tokio::test]
    async fn batch_output_never_stores_a_vector_for_changed_content() {
        let db = test_db().await;
        insert_record(&db, "rec_a", "alpha").await;
        let service = ReembeddingService::offline(db.clone());
        let migration = service.create_migration().await.unwrap();
        service.plan_jobs(&migration.id).await.unwrap();
        let job: String = sqlx::query_scalar("SELECT id FROM embedding_batch_jobs LIMIT 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let custom_id: String = sqlx::query_scalar(
            "SELECT custom_id FROM embedding_batch_items WHERE job_id=? LIMIT 1",
        )
        .bind(&job)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE records SET problem='changed after plan' WHERE id='rec_a'")
            .execute(&db.pool)
            .await
            .unwrap();
        let mut vector = vec![0.0f64; FLASH_DIMENSIONS];
        vector[0] = 1.0;
        let line = json!({
            "custom_id": custom_id,
            "response": {"status_code": 200, "body": {"data": [{"index": 0, "embedding": vector}]}}
        })
        .to_string();
        service.apply_output(&job, &line).await.unwrap();
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM record_embeddings_versioned")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(stored, 0);
        let outbox: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embedding_outbox WHERE status='pending'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(outbox, 1);
    }

    #[tokio::test]
    async fn new_jobs_use_one_single_input_line_per_record() {
        let db = test_db().await;
        for index in 0..25 {
            insert_record(&db, &format!("rec_{index:03}"), &format!("problem {index}")).await;
        }
        let service = ReembeddingService::offline(db.clone());
        let migration = service.create_migration().await.unwrap();
        assert_eq!(service.plan_jobs(&migration.id).await.unwrap(), 2);

        let rows = sqlx::query(
            "SELECT i.custom_id,i.record_id,i.content_hash,i.document_index,i.item_count
             FROM embedding_batch_items i JOIN embedding_batch_jobs j ON j.id=i.job_id
             WHERE j.migration_id=?",
        )
        .bind(&migration.id)
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 25);
        let mut custom_ids = HashSet::new();
        for row in &rows {
            let custom_id: String = row.try_get("custom_id").unwrap();
            let record_id: String = row.try_get("record_id").unwrap();
            let hash: String = row.try_get("content_hash").unwrap();
            assert_eq!(row.try_get::<i64, _>("document_index").unwrap(), 0);
            assert_eq!(row.try_get::<i64, _>("item_count").unwrap(), 1);
            assert_eq!(custom_id, item_custom_id(&record_id, &hash));
            assert!(custom_ids.insert(custom_id), "custom ids must be distinct");
        }

        let jobs: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM embedding_batch_jobs WHERE migration_id=? ORDER BY id",
        )
        .bind(&migration.id)
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(jobs.len(), 2);
        for job in jobs {
            let expected: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM embedding_batch_items WHERE job_id=?")
                    .bind(&job)
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            let lines = service.group_documents(&job).await.unwrap();
            assert_eq!(lines.len() as i64, expected);
            let mut line_ids = HashSet::new();
            for (custom_id, documents) in lines {
                assert_eq!(
                    documents.len(),
                    1,
                    "each JSONL request must contain exactly one document"
                );
                assert!(line_ids.insert(custom_id), "line custom ids must be distinct");
            }
            assert_eq!(line_ids.len() as i64, expected);
        }
    }

    #[tokio::test]
    async fn failed_legacy_job_is_replanned_as_single_input_lines() {
        let db = test_db().await;
        for index in 0..3 {
            insert_record(&db, &format!("rec_{index}"), &format!("problem {index}")).await;
        }
        let service = ReembeddingService::offline(db.clone());
        let migration = service.create_migration().await.unwrap();
        service.plan_jobs(&migration.id).await.unwrap();
        let job: String = sqlx::query_scalar("SELECT id FROM embedding_batch_jobs LIMIT 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();

        // Simulate a job queued by an older build: one shared custom_id for all
        // documents with per-item indices.
        let record_ids: Vec<String> = sqlx::query_scalar(
            "SELECT record_id FROM embedding_batch_items WHERE job_id=? ORDER BY record_id",
        )
        .bind(&job)
        .fetch_all(&db.pool)
        .await
        .unwrap();
        for (index, record_id) in record_ids.iter().enumerate() {
            sqlx::query(
                "UPDATE embedding_batch_items
                 SET custom_id='legacy-shared',document_index=?,item_count=?
                 WHERE job_id=? AND record_id=?",
            )
            .bind(index as i64)
            .bind(record_ids.len() as i64)
            .bind(&job)
            .bind(record_id)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        sqlx::query("UPDATE embedding_batch_jobs SET status='failed',error='legacy format' WHERE id=?")
            .bind(&job)
            .execute(&db.pool)
            .await
            .unwrap();

        assert_eq!(service.plan_jobs(&migration.id).await.unwrap(), 1);
        let status: String = sqlx::query_scalar("SELECT status FROM embedding_batch_jobs WHERE id=?")
            .bind(&job)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(status, "planned");
        let rows = sqlx::query(
            "SELECT custom_id,record_id,content_hash,document_index,item_count
             FROM embedding_batch_items WHERE job_id=?",
        )
        .bind(&job)
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 3);
        let mut custom_ids = HashSet::new();
        for row in &rows {
            let record_id: String = row.try_get("record_id").unwrap();
            let hash: String = row.try_get("content_hash").unwrap();
            let custom_id: String = row.try_get("custom_id").unwrap();
            assert_eq!(row.try_get::<i64, _>("document_index").unwrap(), 0);
            assert_eq!(row.try_get::<i64, _>("item_count").unwrap(), 1);
            assert_eq!(custom_id, item_custom_id(&record_id, &hash));
            assert!(custom_ids.insert(custom_id));
        }
    }

    #[tokio::test]
    async fn duplicate_provider_indices_fail_items_without_storing_vectors() {
        let db = test_db().await;
        insert_record(&db, "rec_a", "alpha").await;
        insert_record(&db, "rec_b", "beta").await;
        let service = ReembeddingService::offline(db.clone());
        let migration = service.create_migration().await.unwrap();
        service.plan_jobs(&migration.id).await.unwrap();
        let job: String = sqlx::query_scalar("SELECT id FROM embedding_batch_jobs LIMIT 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let record_ids: Vec<String> = sqlx::query_scalar(
            "SELECT record_id FROM embedding_batch_items WHERE job_id=? ORDER BY record_id",
        )
        .bind(&job)
        .fetch_all(&db.pool)
        .await
        .unwrap();
        for (index, record_id) in record_ids.iter().enumerate() {
            sqlx::query(
                "UPDATE embedding_batch_items
                 SET custom_id='shared-line',document_index=?,item_count=2
                 WHERE job_id=? AND record_id=?",
            )
            .bind(index as i64)
            .bind(&job)
            .bind(record_id)
            .execute(&db.pool)
            .await
            .unwrap();
        }

        let mut vector = vec![0.0f64; FLASH_DIMENSIONS];
        vector[0] = 1.0;
        let line = json!({
            "custom_id": "shared-line",
            "response": {"status_code": 200, "body": {"data": [
                {"index": 0, "embedding": vector.clone()},
                {"index": 0, "embedding": vector}
            ]}}
        })
        .to_string();
        let applied = service.apply_output(&job, &line).await.unwrap();
        assert_eq!(applied, 0, "duplicate provider indices must never be reordered");
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM record_embeddings_versioned")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(stored, 0);
        let errors: Vec<String> = sqlx::query_scalar(
            "SELECT error FROM embedding_batch_items WHERE job_id=? ORDER BY record_id",
        )
        .bind(&job)
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(errors.len(), 2);
        for error in errors {
            assert!(error.contains("duplicate embedding index 0"), "{error}");
        }
    }

    #[tokio::test]
    async fn batch_item_errors_store_only_bounded_metadata() {
        let db = test_db().await;
        insert_record(&db, "rec_a", "alpha").await;
        let service = ReembeddingService::offline(db.clone());
        let migration = service.create_migration().await.unwrap();
        service.plan_jobs(&migration.id).await.unwrap();
        let row = sqlx::query("SELECT job_id,custom_id FROM embedding_batch_items LIMIT 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let job: String = row.try_get("job_id").unwrap();
        let custom_id: String = row.try_get("custom_id").unwrap();
        let line = json!({
            "custom_id": custom_id,
            "error": {
                "code": "invalid_request_error",
                "message": "PRIVATE-DOCUMENT-CONTENT test-key-never-log"
            }
        })
        .to_string();
        service.apply_output(&job, &line).await.unwrap();
        let error: String = sqlx::query_scalar(
            "SELECT error FROM embedding_batch_items WHERE job_id=? AND custom_id=?",
        )
        .bind(&job)
        .bind(&custom_id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert!(!error.contains("PRIVATE-DOCUMENT-CONTENT"));
        assert!(!error.contains("test-key-never-log"));
        assert!(error.contains("code=invalid_request_error"));
        assert!(error.chars().count() <= MAX_STORED_ERROR_CHARS + 1);
    }

    #[test]
    fn provider_error_summary_never_copies_messages() {
        let value = json!({
            "errors": [{"code": "rate_limited", "message": "PRIVATE-DOCUMENT-CONTENT"}],
            "request_id": "req-123"
        });
        let summary = provider_error_summary("batch failed", Some(429), Some(&value));
        assert!(summary.contains("status=429"));
        assert!(summary.contains("code=rate_limited"));
        assert!(summary.contains("request_id=req-123"));
        assert!(!summary.contains("PRIVATE-DOCUMENT-CONTENT"));
        assert!(summary.chars().count() <= MAX_STORED_ERROR_CHARS + 1);
    }
}
