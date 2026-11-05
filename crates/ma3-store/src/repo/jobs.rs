//! Postgres-backed job queue (architecture §11).
//!
//! Claiming uses `FOR UPDATE SKIP LOCKED`, which lets any number of workers
//! share the queue without handing out the same job twice. Leases make a job
//! claimable again if its worker dies before completing it.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;

use crate::Result;

/// A row from the `jobs` table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub dedupe_key: Option<String>,
    pub payload: Value,
    pub run_at: DateTime<Utc>,
    pub attempts: i32,
    pub max_attempts: i32,
    pub locked_by: Option<String>,
    pub locked_until: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub done_at: Option<DateTime<Utc>>,
}

/// Enqueue a job.
///
/// When `dedupe_key` is supplied and a job with that key already exists, the
/// insert is ignored and `Ok(None)` is returned.
pub async fn enqueue(
    pool: &PgPool,
    kind: &str,
    payload: Value,
    run_at: Option<DateTime<Utc>>,
    dedupe_key: Option<&str>,
) -> Result<Option<i64>> {
    let row = sqlx::query!(
        r#"
        INSERT INTO jobs (kind, payload, run_at, dedupe_key)
        VALUES ($1, $2, COALESCE($3, now()), $4)
        ON CONFLICT (dedupe_key) DO NOTHING
        RETURNING id
        "#,
        kind,
        payload,
        run_at,
        dedupe_key,
    )
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| r.id))
}

/// Claim up to `limit` runnable jobs for `worker_id`.
///
/// A job is runnable when it is not done, its `run_at` has passed and its
/// lease is absent or expired. The lease is extended by `lease`.
pub async fn claim(
    pool: &PgPool,
    worker_id: &str,
    limit: i64,
    lease: Duration,
) -> Result<Vec<Job>> {
    claim_kinds(pool, worker_id, limit, lease, None).await
}

/// Claim due jobs, restricted to `kinds` when given.
///
/// During a blue/green switch the old release keeps polling for a few seconds;
/// restricting the claim to the kinds a worker can run stops it from burning
/// attempts on job kinds that only the new release knows.
pub async fn claim_kinds(
    pool: &PgPool,
    worker_id: &str,
    limit: i64,
    lease: Duration,
    kinds: Option<&[String]>,
) -> Result<Vec<Job>> {
    let lease_secs = lease.as_secs_f64();

    let jobs = sqlx::query_as!(
        Job,
        r#"
        UPDATE jobs
        SET locked_by = $1,
            locked_until = now() + ($3::double precision * interval '1 second'),
            attempts = attempts + 1
        WHERE id IN (
            SELECT id FROM jobs
            WHERE done_at IS NULL
              AND run_at <= now()
              AND (locked_until IS NULL OR locked_until < now())
              AND ($4::text[] IS NULL OR kind = ANY($4))
            ORDER BY run_at
            LIMIT $2
            FOR UPDATE SKIP LOCKED
        )
        RETURNING *
        "#,
        worker_id,
        limit,
        lease_secs,
        kinds as Option<&[String]>,
    )
    .fetch_all(pool)
    .await?;

    Ok(jobs)
}

/// Number of outstanding (not done) jobs per kind, for the metrics gauge.
pub async fn pending_counts(pool: &PgPool) -> Result<Vec<(String, i64)>> {
    let rows = sqlx::query!(
        r#"
        SELECT kind, count(*) AS "pending!"
        FROM jobs
        WHERE done_at IS NULL
        GROUP BY kind
        ORDER BY kind
        "#,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.kind, row.pending))
        .collect())
}

/// Mark the first outstanding job with `dedupe_key` as completed.
///
/// Used to cancel a scheduled `publish_pending` job when the author publishes
/// early (architecture §5).
pub async fn cancel_by_dedupe_key(pool: &PgPool, dedupe_key: &str) -> Result<u64> {
    let result = sqlx::query!(
        r#"
        UPDATE jobs
        SET done_at = now(), locked_until = NULL, locked_by = NULL
        WHERE dedupe_key = $1 AND done_at IS NULL
        "#,
        dedupe_key,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Cancel every outstanding publish job for a record (`publish:<id>` and
/// `publish:<id>:<stamp>` variants).
pub async fn cancel_publish_jobs(pool: &PgPool, record_id: &str) -> Result<u64> {
    let result = sqlx::query!(
        r#"
        UPDATE jobs
        SET done_at = now(), locked_until = NULL, locked_by = NULL
        WHERE done_at IS NULL
          AND (dedupe_key = 'publish:' || $1 OR dedupe_key LIKE 'publish:' || $1 || ':%')
        "#,
        record_id,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Release a job's dedupe key so a later event can enqueue the same kind of
/// work again. Used by reconcilers that coalesce bursts but must not block
/// future events after they finish.
pub async fn release_dedupe_key(pool: &PgPool, id: i64) -> Result<()> {
    sqlx::query("UPDATE jobs SET dedupe_key = NULL WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Mark a job as successfully completed.
pub async fn complete(pool: &PgPool, id: i64) -> Result<()> {
    sqlx::query!(
        r#"
        UPDATE jobs
        SET done_at = now(), locked_until = NULL, locked_by = NULL
        WHERE id = $1
        "#,
        id,
    )
    .execute(pool)
    .await?;

    Ok(())
}

/// Record a failure and either reschedule the job or mark it dead.
///
/// `backoff` is added to `run_at` while attempts remain. Once
/// `attempts >= max_attempts` the job is marked done (dead) and keeps its
/// `last_error`.
pub async fn fail(pool: &PgPool, id: i64, error: &str, backoff: Duration) -> Result<()> {
    let backoff_secs = backoff.as_secs_f64();

    sqlx::query!(
        r#"
        UPDATE jobs
        SET last_error = $2,
            locked_until = NULL,
            locked_by = NULL,
            run_at = CASE
                WHEN attempts >= max_attempts THEN run_at
                ELSE now() + ($3::double precision * interval '1 second')
            END,
            done_at = CASE
                WHEN attempts >= max_attempts THEN now()
                ELSE NULL
            END
        WHERE id = $1
        "#,
        id,
        error,
        backoff_secs,
    )
    .execute(pool)
    .await?;

    Ok(())
}

/// Delete completed jobs whose `done_at` is older than `older_than`.
///
/// Returns the number of deleted rows.
pub async fn purge_done(pool: &PgPool, older_than: Duration) -> Result<u64> {
    let secs = older_than.as_secs_f64();

    let result = sqlx::query!(
        r#"
        DELETE FROM jobs
        WHERE done_at IS NOT NULL
          AND done_at < now() - ($1::double precision * interval '1 second')
        "#,
        secs,
    )
    .execute(pool)
    .await?;

    Ok(result.rows_affected())
}
