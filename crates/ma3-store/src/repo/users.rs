//! Users, external identities and local passwords.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// A row from `users`.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct UserRow {
    pub id: String,
    pub public_id: String,
    pub display_name: String,
    pub email: Option<String>,
    pub locale: String,
    pub default_space_id: Option<String>,
    pub default_space_notice_pending: bool,
    pub banned_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

const USER_COLUMNS: &str = r#"
    id, public_id, display_name, email, locale, default_space_id,
    default_space_notice_pending, banned_at, created_at
"#;

/// Find a user by id.
pub async fn find_by_id(pool: &PgPool, id: &str) -> Result<Option<UserRow>> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE id = $1");
    sqlx::query_as::<_, UserRow>(&sql)
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Find a user through an external identity.
pub async fn find_by_identity(
    pool: &PgPool,
    provider: &str,
    subject: &str,
) -> Result<Option<UserRow>> {
    let sql = "SELECT u.id, u.public_id, u.display_name, u.email, u.locale, \
               u.default_space_id, u.default_space_notice_pending, \
               u.banned_at, u.created_at \
               FROM users u JOIN identities i ON i.user_id = u.id \
               WHERE i.provider = $1 AND i.subject = $2";
    sqlx::query_as::<_, UserRow>(sql)
        .bind(provider)
        .bind(subject)
        .fetch_optional(pool)
        .await
}

/// Find a single unambiguous user matching a verified email (case-insensitive).
///
/// Returns `None` if zero or more than one user shares that email.
pub async fn find_unique_by_email(pool: &PgPool, email: &str) -> Result<Option<UserRow>> {
    let sql = format!(
        "SELECT {USER_COLUMNS} FROM users \
         WHERE email IS NOT NULL AND LOWER(BTRIM(email)) = LOWER(BTRIM($1)) \
         LIMIT 2"
    );
    let mut rows = sqlx::query_as::<_, UserRow>(&sql)
        .bind(email)
        .fetch_all(pool)
        .await?;
    if rows.len() == 1 {
        Ok(rows.pop())
    } else {
        Ok(None)
    }
}

/// Populate `users.email` only when the user currently has no email set.
pub async fn backfill_email_if_empty(pool: &PgPool, user_id: &str, email: &str) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE users SET email = $2 \
         WHERE id = $1 AND (email IS NULL OR BTRIM(email) = '')",
    )
    .bind(user_id)
    .bind(email)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Insert a user. Fails on a duplicate id or public id.
pub async fn insert(
    pool: &PgPool,
    id: &str,
    public_id: &str,
    display_name: &str,
    email: Option<&str>,
    now: DateTime<Utc>,
) -> Result<UserRow> {
    sqlx::query_as::<_, UserRow>(
        r#"
        INSERT INTO users (id, public_id, display_name, email, created_at)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING id, public_id, display_name, email, locale,
                  default_space_id, default_space_notice_pending,
                  banned_at, created_at
        "#,
    )
    .bind(id)
    .bind(public_id)
    .bind(display_name)
    .bind(email)
    .bind(now)
    .fetch_one(pool)
    .await
}

/// Link an external identity to a user. Returns `false` if it already exists.
pub async fn insert_identity(
    pool: &PgPool,
    provider: &str,
    subject: &str,
    user_id: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let result = sqlx::query(
        r#"
        INSERT INTO identities (provider, subject, user_id, created_at)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (provider, subject) DO NOTHING
        "#,
    )
    .bind(provider)
    .bind(subject)
    .bind(user_id)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Set the user's default write space (and optionally queue the one-time notice).
pub async fn set_default_space(
    pool: &PgPool,
    user_id: &str,
    space_id: Option<&str>,
    notice_pending: bool,
) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE users SET default_space_id = $2, default_space_notice_pending = $3 \
         WHERE id = $1",
    )
    .bind(user_id)
    .bind(space_id)
    .bind(notice_pending)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Mark the "default writes changed" notice as shown.
pub async fn clear_default_space_notice(pool: &PgPool, user_id: &str) -> Result<()> {
    sqlx::query("UPDATE users SET default_space_notice_pending = false WHERE id = $1")
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// The user's default write space id, if any.
pub async fn default_space_id(pool: &PgPool, user_id: &str) -> Result<Option<String>> {
    sqlx::query_scalar("SELECT default_space_id FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .map(Option::flatten)
}

/// Change a user's display name.
pub async fn set_display_name(pool: &PgPool, user_id: &str, display_name: &str) -> Result<bool> {
    let result = sqlx::query("UPDATE users SET display_name = $2 WHERE id = $1")
        .bind(user_id)
        .bind(display_name)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Change a user's interface locale (`zh-CN` / `en-US`).
pub async fn set_locale(pool: &PgPool, user_id: &str, locale: &str) -> Result<bool> {
    let result = sqlx::query("UPDATE users SET locale = $2 WHERE id = $1")
        .bind(user_id)
        .bind(locale)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Set the verified notification email.
pub async fn set_email(pool: &PgPool, user_id: &str, email: &str) -> Result<bool> {
    let result = sqlx::query("UPDATE users SET email = $2 WHERE id = $1")
        .bind(user_id)
        .bind(email)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Set the verified notification email on an existing connection.
pub async fn set_email_in_tx(
    conn: &mut sqlx::PgConnection,
    user_id: &str,
    email: &str,
) -> Result<bool> {
    let result = sqlx::query("UPDATE users SET email = $2 WHERE id = $1")
        .bind(user_id)
        .bind(email)
        .execute(conn)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Set or clear the ban timestamp.
pub async fn set_banned(
    pool: &PgPool,
    user_id: &str,
    banned_at: Option<DateTime<Utc>>,
) -> Result<bool> {
    let result = sqlx::query("UPDATE users SET banned_at = $2 WHERE id = $1")
        .bind(user_id)
        .bind(banned_at)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// A user row shown in `/admin/users`.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct AdminUserRow {
    pub id: String,
    pub public_id: String,
    pub display_name: String,
    pub email: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_active_at: DateTime<Utc>,
    pub records: i64,
    pub reputation: i64,
    pub banned_at: Option<DateTime<Utc>>,
}

const ADMIN_USER_COLUMNS: &str = r#"
    u.id, u.public_id, u.display_name, u.email, u.created_at,
    GREATEST(
        u.created_at,
        COALESCE((SELECT max(k.last_used_at) FROM api_keys k WHERE k.user_id = u.id), u.created_at),
        COALESCE((SELECT max(sl.created_at) FROM search_logs sl WHERE sl.user_id = u.id), u.created_at),
        COALESCE((SELECT max(r.created_at) FROM records r WHERE r.author_id = u.id), u.created_at),
        COALESCE((SELECT max(a.created_at) FROM attestations a WHERE a.user_id = u.id), u.created_at)
    ) AS last_active_at,
    (SELECT count(*)::bigint FROM records r WHERE r.author_id = u.id) AS records,
    COALESCE((SELECT score::bigint FROM user_reputation ur WHERE ur.user_id = u.id), 0)
      AS reputation,
    u.banned_at
"#;

/// Search users by display name, email, internal id or public id. An empty
/// query lists the newest users.
pub async fn admin_search(pool: &PgPool, query: &str) -> Result<Vec<AdminUserRow>> {
    let pattern = format!("%{}%", query.trim());
    sqlx::query_as::<_, AdminUserRow>(&format!(
        r#"
        SELECT {ADMIN_USER_COLUMNS}
        FROM users u
        WHERE $1 = '%%'
           OR u.display_name ILIKE $1
           OR COALESCE(u.email, '') ILIKE $1
           OR u.id = $2
           OR u.public_id ILIKE $1
        ORDER BY u.created_at DESC, u.id
        LIMIT 100
        "#
    ))
    .bind(&pattern)
    .bind(query.trim())
    .fetch_all(pool)
    .await
}

/// Load one user in the admin list shape.
pub async fn admin_find(pool: &PgPool, user_id: &str) -> Result<Option<AdminUserRow>> {
    sqlx::query_as::<_, AdminUserRow>(&format!(
        "SELECT {ADMIN_USER_COLUMNS} FROM users u WHERE u.id = $1"
    ))
    .bind(user_id)
    .fetch_optional(pool)
    .await
}

/// The argon2id hash for a local account, if one exists.
pub async fn local_password_hash(pool: &PgPool, user_id: &str) -> Result<Option<String>> {
    sqlx::query_scalar("SELECT password_hash FROM local_passwords WHERE user_id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await
}

/// Insert or replace a local password hash.
pub async fn set_local_password(
    pool: &PgPool,
    user_id: &str,
    password_hash: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO local_passwords (user_id, password_hash, updated_at)
        VALUES ($1, $2, $3)
        ON CONFLICT (user_id) DO UPDATE
          SET password_hash = EXCLUDED.password_hash, updated_at = EXCLUDED.updated_at
        "#,
    )
    .bind(user_id)
    .bind(password_hash)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// An organization owner's contact details for notifications.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct OrgOwnerContact {
    pub user_id: String,
    pub email: Option<String>,
    pub locale: Option<String>,
}

/// Owners of `org_id`, including those without an email address.
pub async fn org_owner_contacts(pool: &PgPool, org_id: &str) -> Result<Vec<OrgOwnerContact>> {
    sqlx::query_as::<_, OrgOwnerContact>(
        r#"
        SELECT u.id AS user_id, u.email, u.locale
        FROM org_members m
        JOIN users u ON u.id = m.user_id
        WHERE m.org_id = $1 AND m.role = 'owner'
        ORDER BY m.joined_at, u.id
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}
