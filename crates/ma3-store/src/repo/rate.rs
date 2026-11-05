//! Shared window counters for rate limits and daily quotas (architecture §8.4).
//!
//! Counters live in Postgres so blue/green instances share them.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// Atomically increment `subject`/`bucket` by `by` and return the new count.
///
/// `expires_at` is set on first insert; expired rows are removed by [`purge_expired`].
/// Bucket naming convention: `rpm:<yyyymmddhhmi>`, `commons_reads:<yyyymmdd>`,
/// `commons_writes:<yyyymmdd>`.
pub async fn incr(
    pool: &PgPool,
    subject: &str,
    bucket: &str,
    by: i32,
    expires_at: DateTime<Utc>,
) -> Result<i32> {
    let count = sqlx::query_scalar!(
        r#"
        INSERT INTO rate_counters (subject, bucket, count, expires_at)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (subject, bucket)
        DO UPDATE SET count = rate_counters.count + EXCLUDED.count
        RETURNING count
        "#,
        subject,
        bucket,
        by,
        expires_at,
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// Current value without incrementing (0 when absent).
pub async fn get(pool: &PgPool, subject: &str, bucket: &str) -> Result<i32> {
    let count = sqlx::query_scalar!(
        "SELECT count FROM rate_counters WHERE subject = $1 AND bucket = $2",
        subject,
        bucket,
    )
    .fetch_optional(pool)
    .await?;
    Ok(count.unwrap_or(0))
}

/// The counter's expiry when the row still exists and has not expired.
///
/// Used for lockouts, where the count alone is not enough (an expired row is
/// ignored by callers until [`purge_expired`] removes it).
pub async fn active_until(
    pool: &PgPool,
    subject: &str,
    bucket: &str,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>> {
    let until = sqlx::query_scalar!(
        r#"
        SELECT expires_at FROM rate_counters
        WHERE subject = $1 AND bucket = $2 AND count > 0 AND expires_at > $3
        "#,
        subject,
        bucket,
        now,
    )
    .fetch_optional(pool)
    .await?;
    Ok(until)
}

/// Set a counter to an exact value and expiry (used to lock an IP out).
pub async fn set(
    pool: &PgPool,
    subject: &str,
    bucket: &str,
    count: i32,
    expires_at: DateTime<Utc>,
) -> Result<()> {
    sqlx::query!(
        r#"
        INSERT INTO rate_counters (subject, bucket, count, expires_at)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (subject, bucket)
        DO UPDATE SET count = EXCLUDED.count, expires_at = EXCLUDED.expires_at
        "#,
        subject,
        bucket,
        count,
        expires_at,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Delete counters whose window has passed.
pub async fn purge_expired(pool: &PgPool) -> Result<u64> {
    let result = sqlx::query!("DELETE FROM rate_counters WHERE expires_at < now()")
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}
