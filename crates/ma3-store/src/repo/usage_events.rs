//! Usage events for the feedback loop (architecture §4.1, §7.4).
//!
//! Rows carry only ids, kinds, ranks and error codes; never record bodies or
//! query text. `tool_error` rows may additionally carry the rejected call's
//! detail (secret-redacted arguments and error fields) so failures can be
//! replayed; the daily purge clears `detail` after 30 days and removes whole
//! events older than 400 days.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;

use crate::Result;

/// One event to insert.
#[derive(Debug, Clone)]
pub struct NewUsageEvent<'a> {
    pub user_id: &'a str,
    pub credential_id: Option<&'a str>,
    pub source: &'a str,
    pub kind: &'a str,
    pub search_id: Option<&'a str>,
    pub inferred: bool,
    pub record_id: Option<&'a str>,
    pub rank: Option<i32>,
    pub tool: Option<&'a str>,
    pub error_code: Option<&'a str>,
    /// `tool_error`: rejected call detail (arguments, error fields).
    pub detail: Option<&'a Value>,
    /// MCP `clientInfo.name@version` when the caller presented a session id.
    pub client: Option<&'a str>,
    pub created_at: DateTime<Utc>,
}

/// A search the event was linked to, with the record's rank when applicable.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct LinkedSearch {
    pub search_id: String,
    pub rank: Option<i32>,
}

/// Insert one usage event.
pub async fn insert(pool: &PgPool, event: &NewUsageEvent<'_>) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO usage_events
            (user_id, credential_id, source, kind, search_id, inferred, record_id, rank,
             tool, error_code, detail, client, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
        "#,
    )
    .bind(event.user_id)
    .bind(event.credential_id)
    .bind(event.source)
    .bind(event.kind)
    .bind(event.search_id)
    .bind(event.inferred)
    .bind(event.record_id)
    .bind(event.rank)
    .bind(event.tool)
    .bind(event.error_code)
    .bind(event.detail)
    .bind(event.client)
    .bind(event.created_at)
    .execute(pool)
    .await?;
    Ok(())
}

/// Look up a search by id, but only when it belongs to `user_id`.
pub async fn link_explicit(
    pool: &PgPool,
    search_id: &str,
    user_id: &str,
    record_id: Option<&str>,
) -> Result<Option<LinkedSearch>> {
    sqlx::query_as::<_, LinkedSearch>(
        r#"
        SELECT search_id, array_position(result_ids, $3::text)::int AS rank
        FROM search_logs
        WHERE search_id = $1 AND user_id = $2
        "#,
    )
    .bind(search_id)
    .bind(user_id)
    .bind(record_id)
    .fetch_optional(pool)
    .await
}

/// The most recent search by the same user and credential inside the window.
///
/// When `record_id` is set the search must have returned that record.
pub async fn latest_search(
    pool: &PgPool,
    user_id: &str,
    credential_id: Option<&str>,
    since: DateTime<Utc>,
    record_id: Option<&str>,
) -> Result<Option<LinkedSearch>> {
    sqlx::query_as::<_, LinkedSearch>(
        r#"
        SELECT search_id, array_position(result_ids, $4::text)::int AS rank
        FROM search_logs
        WHERE user_id = $1
          AND credential_id IS NOT DISTINCT FROM $2::text
          AND search_id IS NOT NULL
          AND created_at >= $3
          AND ($4::text IS NULL OR $4 = ANY(result_ids))
        ORDER BY created_at DESC, id DESC
        LIMIT 1
        "#,
    )
    .bind(user_id)
    .bind(credential_id)
    .bind(since)
    .bind(record_id)
    .fetch_optional(pool)
    .await
}

/// Delete events older than `older_than`.
pub async fn purge(pool: &PgPool, older_than: chrono::Duration) -> Result<u64> {
    let seconds = older_than.num_seconds();
    let result = sqlx::query(
        "DELETE FROM usage_events WHERE created_at < now() - ($1::bigint * interval '1 second')",
    )
    .bind(seconds)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Clear stored `detail` blobs on events older than `older_than`.
///
/// Detail carries redacted call arguments, which are only useful for replaying
/// recent failures; the event rows themselves live for the full retention.
pub async fn purge_details(pool: &PgPool, older_than: chrono::Duration) -> Result<u64> {
    let seconds = older_than.num_seconds();
    let result = sqlx::query(
        "UPDATE usage_events SET detail = NULL \
         WHERE detail IS NOT NULL \
           AND created_at < now() - ($1::bigint * interval '1 second')",
    )
    .bind(seconds)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}
