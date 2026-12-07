//! OAuth grants, authorization codes and tokens (`oauth_grants`, `oauth_codes`,
//! `oauth_tokens`).

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// A grant = one user's authorization of one client.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct GrantRow {
    pub id: String,
    pub user_id: String,
    pub client_id: String,
    pub client_name: Option<String>,
    pub scope: String,
    pub default_space_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

const GRANT_COLUMNS: &str = r#"
    id, user_id, client_id, client_name, scope, default_space_id, created_at,
    last_used_at, revoked_at
"#;

/// An authorization code row.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct CodeRow {
    pub grant_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub resource: String,
    pub expires_at: DateTime<Utc>,
    pub consumed_at: Option<DateTime<Utc>>,
}

/// A token row joined with its grant.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct TokenWithGrant {
    pub token_hash: String,
    pub grant_id: String,
    pub kind: String,
    pub resource: String,
    pub expires_at: DateTime<Utc>,
    pub rotated_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub user_id: String,
    pub client_id: String,
    pub grant_scope: String,
    pub grant_default_space_id: Option<String>,
    pub grant_revoked_at: Option<DateTime<Utc>>,
}

/// Insert a grant.
#[allow(clippy::too_many_arguments)]
pub async fn insert_grant(
    pool: &PgPool,
    id: &str,
    user_id: &str,
    client_id: &str,
    client_name: Option<&str>,
    scope: &str,
    default_space_id: Option<&str>,
    now: DateTime<Utc>,
) -> Result<GrantRow> {
    let sql = format!(
        "INSERT INTO oauth_grants \
         (id, user_id, client_id, client_name, scope, default_space_id, created_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7) RETURNING {GRANT_COLUMNS}"
    );
    sqlx::query_as::<_, GrantRow>(&sql)
        .bind(id)
        .bind(user_id)
        .bind(client_id)
        .bind(client_name)
        .bind(scope)
        .bind(default_space_id)
        .bind(now)
        .fetch_one(pool)
        .await
}

/// Update the granted scope when a user re-authorizes a client.
pub async fn set_grant_scope(pool: &PgPool, grant_id: &str, scope: &str) -> Result<()> {
    sqlx::query("UPDATE oauth_grants SET scope = $2 WHERE id = $1")
        .bind(grant_id)
        .bind(scope)
        .execute(pool)
        .await?;
    Ok(())
}

/// Set the grant's default write space.
pub async fn set_default_space(pool: &PgPool, grant_id: &str, space_id: &str) -> Result<()> {
    sqlx::query("UPDATE oauth_grants SET default_space_id = $2 WHERE id = $1")
        .bind(grant_id)
        .bind(space_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Find an existing grant for a user + client pair.
pub async fn find_grant_for_user_client(
    pool: &PgPool,
    user_id: &str,
    client_id: &str,
) -> Result<Option<GrantRow>> {
    let sql = format!(
        "SELECT {GRANT_COLUMNS} FROM oauth_grants \
         WHERE user_id = $1 AND client_id = $2 ORDER BY created_at DESC LIMIT 1"
    );
    sqlx::query_as::<_, GrantRow>(&sql)
        .bind(user_id)
        .bind(client_id)
        .fetch_optional(pool)
        .await
}

/// Find a grant by id.
pub async fn find_grant(pool: &PgPool, id: &str) -> Result<Option<GrantRow>> {
    let sql = format!("SELECT {GRANT_COLUMNS} FROM oauth_grants WHERE id = $1");
    sqlx::query_as::<_, GrantRow>(&sql)
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// All grants for a user's "authorized applications" page.
pub async fn list_grants(pool: &PgPool, user_id: &str) -> Result<Vec<GrantRow>> {
    let sql = format!(
        "SELECT {GRANT_COLUMNS} FROM oauth_grants WHERE user_id = $1 \
         ORDER BY created_at DESC, id"
    );
    sqlx::query_as::<_, GrantRow>(&sql)
        .bind(user_id)
        .fetch_all(pool)
        .await
}

/// Revoke a grant owned by `user_id`.
pub async fn revoke_grant(
    pool: &PgPool,
    grant_id: &str,
    user_id: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE oauth_grants SET revoked_at = $3 \
         WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
    )
    .bind(grant_id)
    .bind(user_id)
    .bind(now)
    .execute(pool)
    .await?;
    if result.rows_affected() == 1 {
        delete_tokens_for_grant(pool, grant_id).await?;
        return Ok(true);
    }
    Ok(false)
}

/// Revoke a grant without checking ownership (refresh-token reuse detection).
pub async fn revoke_grant_by_id(pool: &PgPool, grant_id: &str, now: DateTime<Utc>) -> Result<()> {
    sqlx::query("UPDATE oauth_grants SET revoked_at = $2 WHERE id = $1 AND revoked_at IS NULL")
        .bind(grant_id)
        .bind(now)
        .execute(pool)
        .await?;
    delete_tokens_for_grant(pool, grant_id).await?;
    Ok(())
}

/// Record grant usage, throttled to at most once per minute per credential.
pub async fn touch_grant(pool: &PgPool, grant_id: &str, now: DateTime<Utc>) -> Result<()> {
    sqlx::query(
        "UPDATE oauth_grants SET last_used_at = $2 \
         WHERE id = $1 AND (last_used_at IS NULL OR last_used_at <= $3)",
    )
    .bind(grant_id)
    .bind(now)
    .bind(now - chrono::Duration::minutes(1))
    .execute(pool)
    .await?;
    Ok(())
}

/// Insert an authorization code.
#[allow(clippy::too_many_arguments)]
pub async fn insert_code(
    pool: &PgPool,
    code_hash: &str,
    grant_id: &str,
    redirect_uri: &str,
    code_challenge: &str,
    resource: &str,
    expires_at: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO oauth_codes
            (code_hash, grant_id, redirect_uri, code_challenge, resource, expires_at)
        VALUES ($1, $2, $3, $4, $5, $6)
        "#,
    )
    .bind(code_hash)
    .bind(grant_id)
    .bind(redirect_uri)
    .bind(code_challenge)
    .bind(resource)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(())
}

/// Atomically consume a matching authorization code.
pub async fn consume_code(
    pool: &PgPool,
    code_hash: &str,
    redirect_uri: &str,
    code_challenge: &str,
    resource: &str,
    now: DateTime<Utc>,
) -> Result<Option<CodeRow>> {
    sqlx::query_as::<_, CodeRow>(
        r#"
        UPDATE oauth_codes SET consumed_at = $5
        WHERE code_hash = $1 AND consumed_at IS NULL
          AND redirect_uri = $2 AND code_challenge = $3 AND resource = $4
          AND expires_at > $5
        RETURNING grant_id, redirect_uri, code_challenge, resource, expires_at, consumed_at
        "#,
    )
    .bind(code_hash)
    .bind(redirect_uri)
    .bind(code_challenge)
    .bind(resource)
    .bind(now)
    .fetch_optional(pool)
    .await
}

/// Insert an access or refresh token.
pub async fn insert_token(
    pool: &PgPool,
    token_hash: &str,
    grant_id: &str,
    kind: &str,
    resource: &str,
    expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO oauth_tokens (token_hash, grant_id, kind, resource, expires_at, created_at)
        VALUES ($1, $2, $3, $4, $5, $6)
        "#,
    )
    .bind(token_hash)
    .bind(grant_id)
    .bind(kind)
    .bind(resource)
    .bind(expires_at)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Look up a token together with its grant.
pub async fn find_token_with_grant(
    pool: &PgPool,
    token_hash: &str,
) -> Result<Option<TokenWithGrant>> {
    sqlx::query_as::<_, TokenWithGrant>(
        r#"
        SELECT t.token_hash, t.grant_id, t.kind, t.resource, t.expires_at, t.rotated_at,
               t.created_at, g.user_id, g.client_id,
               g.scope AS grant_scope,
               g.default_space_id AS grant_default_space_id,
               g.revoked_at AS grant_revoked_at
        FROM oauth_tokens t
        JOIN oauth_grants g ON g.id = t.grant_id
        WHERE t.token_hash = $1
        "#,
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
}

/// Mark a refresh token rotated. Returns `false` when it was already rotated.
pub async fn rotate_refresh(pool: &PgPool, token_hash: &str, now: DateTime<Utc>) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE oauth_tokens SET rotated_at = $2 WHERE token_hash = $1 AND rotated_at IS NULL",
    )
    .bind(token_hash)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Delete one token by hash.
pub async fn delete_token(pool: &PgPool, token_hash: &str) -> Result<bool> {
    let result = sqlx::query("DELETE FROM oauth_tokens WHERE token_hash = $1")
        .bind(token_hash)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Delete every token of a grant.
pub async fn delete_tokens_for_grant(pool: &PgPool, grant_id: &str) -> Result<u64> {
    let result = sqlx::query("DELETE FROM oauth_tokens WHERE grant_id = $1")
        .bind(grant_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

/// Remove stale authorization codes and tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Purged {
    pub codes: u64,
    pub tokens: u64,
}

/// Delete codes older than one day and expired/rotated tokens older than 30 days.
pub async fn purge_expired(pool: &PgPool, now: DateTime<Utc>) -> Result<Purged> {
    let codes = sqlx::query("DELETE FROM oauth_codes WHERE expires_at < $1 - interval '1 day'")
        .bind(now)
        .execute(pool)
        .await?
        .rows_affected();

    let tokens = sqlx::query(
        r#"
        DELETE FROM oauth_tokens
        WHERE expires_at < $1 - interval '30 days'
           OR rotated_at < $1 - interval '30 days'
        "#,
    )
    .bind(now)
    .execute(pool)
    .await?
    .rows_affected();

    Ok(Purged { codes, tokens })
}
