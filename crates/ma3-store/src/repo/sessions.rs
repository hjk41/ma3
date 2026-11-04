//! Browser sessions (`sessions`).

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// A valid session row (the raw session id is never stored).
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct SessionRow {
    pub user_id: String,
    pub csrf_token: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Insert a session keyed by `sha256(id)`.
pub async fn insert(
    pool: &PgPool,
    id_hash: &str,
    user_id: &str,
    csrf_token: &str,
    now: DateTime<Utc>,
    expires_at: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO sessions (id_hash, user_id, csrf_token, created_at, expires_at)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(id_hash)
    .bind(user_id)
    .bind(csrf_token)
    .bind(now)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(())
}

/// Load a non-revoked, non-expired session.
pub async fn find_valid(
    pool: &PgPool,
    id_hash: &str,
    now: DateTime<Utc>,
) -> Result<Option<SessionRow>> {
    sqlx::query_as::<_, SessionRow>(
        r#"
        SELECT user_id, csrf_token, created_at, expires_at
        FROM sessions
        WHERE id_hash = $1 AND revoked_at IS NULL AND expires_at > $2
        "#,
    )
    .bind(id_hash)
    .bind(now)
    .fetch_optional(pool)
    .await
}

/// Revoke one session. Returns whether a live row was changed.
pub async fn revoke(pool: &PgPool, id_hash: &str, now: DateTime<Utc>) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE sessions SET revoked_at = $2 WHERE id_hash = $1 AND revoked_at IS NULL",
    )
    .bind(id_hash)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Revoke all sessions for a user (e.g. password change).
pub async fn revoke_all_for_user(pool: &PgPool, user_id: &str, now: DateTime<Utc>) -> Result<u64> {
    let result = sqlx::query(
        "UPDATE sessions SET revoked_at = $2 WHERE user_id = $1 AND revoked_at IS NULL",
    )
    .bind(user_id)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Delete sessions that expired or were revoked before `before`.
pub async fn purge(pool: &PgPool, before: DateTime<Utc>) -> Result<u64> {
    let result = sqlx::query(
        "DELETE FROM sessions \
         WHERE expires_at < $1 OR (revoked_at IS NOT NULL AND revoked_at < $1)",
    )
    .bind(before)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}
