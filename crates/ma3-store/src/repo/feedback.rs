//! User feedback and the administrator processing queue (architecture §4.1).

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;

use crate::Result;

/// A stored feedback row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FeedbackRow {
    pub id: String,
    pub user_id: String,
    pub source: String,
    pub kind: String,
    pub message: String,
    pub query: Option<String>,
    pub expected: Option<String>,
    pub search_id: Option<String>,
    pub context: Value,
    pub status: String,
    pub admin_note: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

/// An admin-queue row with the submitter's public identity.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AdminFeedbackRow {
    pub id: String,
    pub user_id: String,
    pub source: String,
    pub kind: String,
    pub message: String,
    pub query: Option<String>,
    pub expected: Option<String>,
    pub search_id: Option<String>,
    pub context: Value,
    pub status: String,
    pub admin_note: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub submitter_display_name: String,
    pub submitter_public_id: String,
}

const COLUMNS: &str = r#"
    id, user_id, source, kind, message, query, expected, search_id, context,
    status, admin_note, created_at, updated_at, resolved_at
"#;

/// One feedback row to insert.
#[derive(Debug, Clone)]
pub struct NewFeedback<'a> {
    pub id: &'a str,
    pub user_id: &'a str,
    pub source: &'a str,
    pub kind: &'a str,
    pub message: &'a str,
    pub query: Option<&'a str>,
    pub expected: Option<&'a str>,
    pub search_id: Option<&'a str>,
    pub context: &'a Value,
    pub created_at: DateTime<Utc>,
}

/// Insert a new feedback row with status `new`.
pub async fn insert(pool: &PgPool, feedback: &NewFeedback<'_>) -> Result<FeedbackRow> {
    sqlx::query_as::<_, FeedbackRow>(&format!(
        r#"
        INSERT INTO feedback
            (id, user_id, source, kind, message, query, expected, search_id, context,
             status, created_at, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'new', $10, $10)
        RETURNING {COLUMNS}
        "#
    ))
    .bind(feedback.id)
    .bind(feedback.user_id)
    .bind(feedback.source)
    .bind(feedback.kind)
    .bind(feedback.message)
    .bind(feedback.query)
    .bind(feedback.expected)
    .bind(feedback.search_id)
    .bind(feedback.context)
    .bind(feedback.created_at)
    .fetch_one(pool)
    .await
}

/// The user's own feedback, newest first.
pub async fn list_by_user(pool: &PgPool, user_id: &str, limit: i64) -> Result<Vec<FeedbackRow>> {
    sqlx::query_as::<_, FeedbackRow>(&format!(
        r#"
        SELECT {COLUMNS}
        FROM feedback
        WHERE user_id = $1
        ORDER BY created_at DESC, id DESC
        LIMIT $2
        "#
    ))
    .bind(user_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Every user's feedback for `/admin/feedback`, newest first.
pub async fn admin_list(
    pool: &PgPool,
    status: Option<&str>,
    kind: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<Vec<AdminFeedbackRow>> {
    sqlx::query_as::<_, AdminFeedbackRow>(
        r#"
        SELECT f.id, f.user_id, f.source, f.kind, f.message, f.query, f.expected,
               f.search_id, f.context, f.status, f.admin_note, f.created_at,
               f.updated_at, f.resolved_at, u.display_name AS submitter_display_name,
               u.public_id AS submitter_public_id
        FROM feedback f
        JOIN users u ON u.id = f.user_id
        WHERE ($1::text IS NULL OR f.status = $1)
          AND ($2::text IS NULL OR f.kind = $2)
        ORDER BY f.created_at DESC, f.id DESC
        LIMIT $3 OFFSET $4
        "#,
    )
    .bind(status)
    .bind(kind)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
}

/// Load one feedback row.
pub async fn get(pool: &PgPool, id: &str) -> Result<Option<FeedbackRow>> {
    sqlx::query_as::<_, FeedbackRow>(&format!(
        r#"
        SELECT {COLUMNS}
        FROM feedback
        WHERE id = $1
        "#
    ))
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// Update status, reply and resolution time.
pub async fn update(
    pool: &PgPool,
    id: &str,
    status: &str,
    admin_note: Option<&str>,
    resolved_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<Option<FeedbackRow>> {
    sqlx::query_as::<_, FeedbackRow>(&format!(
        r#"
        UPDATE feedback
        SET status = $2, admin_note = $3, resolved_at = $4, updated_at = $5
        WHERE id = $1
        RETURNING {COLUMNS}
        "#
    ))
    .bind(id)
    .bind(status)
    .bind(admin_note)
    .bind(resolved_at)
    .bind(now)
    .fetch_optional(pool)
    .await
}
