//! Query logs, retained for 30 days (architecture §7.4).

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// Record one search made through the MCP endpoint.
#[allow(clippy::too_many_arguments)]
pub async fn insert(
    pool: &PgPool,
    user_id: &str,
    credential_id: Option<&str>,
    query: &str,
    scope: &str,
    result_ids: &[String],
    latency_ms: i32,
    now: DateTime<Utc>,
) -> Result<()> {
    insert_with_source(
        pool,
        user_id,
        credential_id,
        query,
        scope,
        result_ids,
        latency_ms,
        None,
        "mcp",
        now,
    )
    .await
}

/// Record one search and its source (`mcp` or `web`).
#[allow(clippy::too_many_arguments)]
pub async fn insert_with_source(
    pool: &PgPool,
    user_id: &str,
    credential_id: Option<&str>,
    query: &str,
    scope: &str,
    result_ids: &[String],
    latency_ms: i32,
    search_id: Option<&str>,
    source: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO search_logs
            (user_id, credential_id, query, scope, result_ids, latency_ms, search_id, source,
             created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        "#,
    )
    .bind(user_id)
    .bind(credential_id)
    .bind(query)
    .bind(scope)
    .bind(result_ids)
    .bind(latency_ms)
    .bind(search_id)
    .bind(source)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Recent queries that were run with `scope = 'commons'`.
///
/// `/admin/search-lab` uses these for replay and never sees private-space text.
pub async fn recent_commons(pool: &PgPool, limit: i64) -> Result<Vec<String>> {
    sqlx::query_scalar::<_, String>(
        r#"
        SELECT query FROM search_logs
        WHERE scope = 'commons'
        ORDER BY created_at DESC, id DESC
        LIMIT $1
        "#,
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Delete logs older than `older_than`.
pub async fn purge(pool: &PgPool, older_than: chrono::Duration) -> Result<u64> {
    let seconds = older_than.num_seconds();
    let result = sqlx::query!(
        "DELETE FROM search_logs WHERE created_at < now() - ($1::bigint * interval '1 second')",
        seconds,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}
