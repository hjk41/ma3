//! Content flags (architecture §4.1, §4.5).

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// Insert a flag unless the reporter already flagged this record.
///
/// Returns the flag id and whether it was newly inserted.
pub async fn insert_or_get(
    pool: &PgPool,
    id: &str,
    record_id: &str,
    reporter_id: &str,
    reason: &str,
    note: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(String, bool)> {
    let inserted = sqlx::query_scalar!(
        r#"
        INSERT INTO flags (id, record_id, reporter_id, reason, note, created_at)
        VALUES ($1, $2, $3, $4, $5, $6)
        ON CONFLICT (record_id, reporter_id) DO NOTHING
        RETURNING id
        "#,
        id,
        record_id,
        reporter_id,
        reason,
        note,
        now,
    )
    .fetch_optional(pool)
    .await?;

    if let Some(id) = inserted {
        return Ok((id, true));
    }

    let existing = sqlx::query_scalar!(
        "SELECT id FROM flags WHERE record_id = $1 AND reporter_id = $2",
        record_id,
        reporter_id,
    )
    .fetch_one(pool)
    .await?;
    Ok((existing, false))
}

/// Whether the record has at least one open flag.
pub async fn has_open_flag(pool: &PgPool, record_id: &str) -> Result<bool> {
    let exists = sqlx::query_scalar!(
        r#"
        SELECT EXISTS(
            SELECT 1 FROM flags WHERE record_id = $1 AND status = 'open'
        ) AS "exists!"
        "#,
        record_id,
    )
    .fetch_one(pool)
    .await?;
    Ok(exists)
}
