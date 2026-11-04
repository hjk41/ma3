//! User reputation (materialized view) and account age inputs.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// Refresh the materialized view without blocking readers.
pub async fn refresh(pool: &PgPool) -> Result<()> {
    sqlx::query("REFRESH MATERIALIZED VIEW CONCURRENTLY user_reputation")
        .execute(pool)
        .await?;
    Ok(())
}

/// One user's reputation (0 when absent).
pub async fn score(pool: &PgPool, user_id: &str) -> Result<u32> {
    let score = sqlx::query_scalar!(
        "SELECT score FROM user_reputation WHERE user_id = $1",
        user_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(score.flatten().unwrap_or(0).max(0) as u32)
}

/// Reputation for many users, defaulting to zero.
pub async fn scores(pool: &PgPool, user_ids: &[String]) -> Result<HashMap<String, u32>> {
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query!(
        r#"
        SELECT user_id, score FROM user_reputation WHERE user_id = ANY($1)
        "#,
        user_ids,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| Some((row.user_id?, row.score.unwrap_or(0).max(0) as u32)))
        .collect())
}

/// When the account was created (quota/age calculations).
pub async fn account_created_at(pool: &PgPool, user_id: &str) -> Result<Option<DateTime<Utc>>> {
    let created = sqlx::query_scalar!("SELECT created_at FROM users WHERE id = $1", user_id,)
        .fetch_optional(pool)
        .await?;
    Ok(created)
}
