//! API keys (`api_keys`).

use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;

use crate::Result;

/// A key row without the encrypted plaintext.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct ApiKeyRow {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub prefix: String,
    pub secret_hash: String,
    pub read_only: bool,
    pub default_space_id: Option<String>,
    pub space_ids: Option<Vec<String>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub last_revealed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

const COLUMNS: &str = r#"
    id, user_id, name, prefix, secret_hash, read_only, default_space_id, space_ids,
    expires_at, last_used_at, last_revealed_at, created_at
"#;

/// Insert a new key.
#[allow(clippy::too_many_arguments)]
pub async fn insert(
    pool: &PgPool,
    id: &str,
    user_id: &str,
    name: &str,
    prefix: &str,
    secret_hash: &str,
    secret_ciphertext: &[u8],
    read_only: bool,
    default_space_id: Option<&str>,
    space_ids: Option<&[String]>,
    expires_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<ApiKeyRow> {
    let sql = format!(
        "INSERT INTO api_keys \
         (id, user_id, name, prefix, secret_hash, secret_ciphertext, read_only, \
          default_space_id, space_ids, expires_at, created_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING {COLUMNS}"
    );
    sqlx::query_as::<_, ApiKeyRow>(&sql)
        .bind(id)
        .bind(user_id)
        .bind(name)
        .bind(prefix)
        .bind(secret_hash)
        .bind(secret_ciphertext)
        .bind(read_only)
        .bind(default_space_id)
        .bind(space_ids)
        .bind(expires_at)
        .bind(now)
        .fetch_one(pool)
        .await
}

/// All keys belonging to a user, newest first.
pub async fn list(pool: &PgPool, user_id: &str) -> Result<Vec<ApiKeyRow>> {
    let sql =
        format!("SELECT {COLUMNS} FROM api_keys WHERE user_id = $1 ORDER BY created_at DESC, id");
    sqlx::query_as::<_, ApiKeyRow>(&sql)
        .bind(user_id)
        .fetch_all(pool)
        .await
}

/// Find a key by its public id.
pub async fn find_by_id(pool: &PgPool, id: &str) -> Result<Option<ApiKeyRow>> {
    let sql = format!("SELECT {COLUMNS} FROM api_keys WHERE id = $1");
    sqlx::query_as::<_, ApiKeyRow>(&sql)
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Find a key by its SHA-256 hex hash.
pub async fn find_by_hash(pool: &PgPool, secret_hash: &str) -> Result<Option<ApiKeyRow>> {
    let sql = format!("SELECT {COLUMNS} FROM api_keys WHERE secret_hash = $1");
    sqlx::query_as::<_, ApiKeyRow>(&sql)
        .bind(secret_hash)
        .fetch_optional(pool)
        .await
}

/// The encrypted plaintext used by the reveal view.
pub async fn ciphertext(pool: &PgPool, id: &str) -> Result<Option<Vec<u8>>> {
    sqlx::query_scalar("SELECT secret_ciphertext FROM api_keys WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Update usage time, at most once per minute.
pub async fn touch_used(pool: &PgPool, id: &str, now: DateTime<Utc>) -> Result<()> {
    sqlx::query(
        "UPDATE api_keys SET last_used_at = $2 \
         WHERE id = $1 AND (last_used_at IS NULL OR last_used_at <= $3)",
    )
    .bind(id)
    .bind(now)
    .bind(now - Duration::minutes(1))
    .execute(pool)
    .await?;
    Ok(())
}

/// Record that the plaintext was revealed in a browser session.
pub async fn touch_revealed(pool: &PgPool, id: &str, now: DateTime<Utc>) -> Result<()> {
    sqlx::query("UPDATE api_keys SET last_revealed_at = $2 WHERE id = $1")
        .bind(id)
        .bind(now)
        .execute(pool)
        .await?;
    Ok(())
}

/// Update the mutable fields of a key owned by `user_id`.
#[allow(clippy::too_many_arguments)]
pub async fn update(
    pool: &PgPool,
    id: &str,
    user_id: &str,
    name: &str,
    read_only: bool,
    default_space_id: Option<&str>,
    space_ids: Option<&[String]>,
    expires_at: Option<DateTime<Utc>>,
) -> Result<Option<ApiKeyRow>> {
    let sql = format!(
        "UPDATE api_keys SET name = $3, read_only = $4, default_space_id = $5, \
         space_ids = $6, expires_at = $7 \
         WHERE id = $1 AND user_id = $2 RETURNING {COLUMNS}"
    );
    sqlx::query_as::<_, ApiKeyRow>(&sql)
        .bind(id)
        .bind(user_id)
        .bind(name)
        .bind(read_only)
        .bind(default_space_id)
        .bind(space_ids)
        .bind(expires_at)
        .fetch_optional(pool)
        .await
}

/// Hard-delete a key owned by `user_id`.
pub async fn delete(pool: &PgPool, id: &str, user_id: &str) -> Result<bool> {
    let result = sqlx::query("DELETE FROM api_keys WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}
