//! Pending notification-email changes (`email_verifications`).

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};

use crate::Result;

/// A pending email verification row.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct EmailVerificationRow {
    pub id: String,
    pub user_id: String,
    pub email: String,
    pub token_hash: String,
    pub expires_at: DateTime<Utc>,
    pub used_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

const COLUMNS: &str = r#"
    id, user_id, email, token_hash, expires_at, used_at, created_at
"#;

/// Insert a pending verification.
pub async fn insert(
    pool: &PgPool,
    id: &str,
    user_id: &str,
    email: &str,
    token_hash: &str,
    expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<EmailVerificationRow> {
    let sql = format!(
        "INSERT INTO email_verifications \
         (id, user_id, email, token_hash, expires_at, created_at) \
         VALUES ($1,$2,$3,$4,$5,$6) RETURNING {COLUMNS}"
    );
    sqlx::query_as::<_, EmailVerificationRow>(&sql)
        .bind(id)
        .bind(user_id)
        .bind(email)
        .bind(token_hash)
        .bind(expires_at)
        .bind(now)
        .fetch_one(pool)
        .await
}

/// Number of verification emails created for `user_id` since `since`.
pub async fn count_since(pool: &PgPool, user_id: &str, since: DateTime<Utc>) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM email_verifications WHERE user_id = $1 AND created_at >= $2",
    )
    .bind(user_id)
    .bind(since)
    .fetch_one(pool)
    .await
}

/// Find a verification by token hash.
pub async fn find_by_hash(pool: &PgPool, token_hash: &str) -> Result<Option<EmailVerificationRow>> {
    let sql = format!("SELECT {COLUMNS} FROM email_verifications WHERE token_hash = $1");
    sqlx::query_as::<_, EmailVerificationRow>(&sql)
        .bind(token_hash)
        .fetch_optional(pool)
        .await
}

/// Atomically consume a token for `user_id`, returning the pending row when it
/// was unused and unexpired.
pub async fn consume(
    conn: &mut PgConnection,
    token_hash: &str,
    user_id: &str,
    now: DateTime<Utc>,
) -> Result<Option<EmailVerificationRow>> {
    let sql = format!(
        r#"
        UPDATE email_verifications
        SET used_at = $3
        WHERE token_hash = $1 AND user_id = $2 AND used_at IS NULL AND expires_at > $3
        RETURNING {COLUMNS}
        "#
    );
    sqlx::query_as::<_, EmailVerificationRow>(&sql)
        .bind(token_hash)
        .bind(user_id)
        .bind(now)
        .fetch_optional(conn)
        .await
}

/// Latest pending (unused, unexpired) change for a user.
pub async fn pending_for_user(
    pool: &PgPool,
    user_id: &str,
    now: DateTime<Utc>,
) -> Result<Option<EmailVerificationRow>> {
    let sql = format!(
        r#"
        SELECT {COLUMNS} FROM email_verifications
        WHERE user_id = $1 AND used_at IS NULL AND expires_at > $2
        ORDER BY created_at DESC
        LIMIT 1
        "#
    );
    sqlx::query_as::<_, EmailVerificationRow>(&sql)
        .bind(user_id)
        .bind(now)
        .fetch_optional(pool)
        .await
}
