//! Search-lab relevance labels (`search_judgments`).

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// One graded relevance label.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct JudgmentRow {
    pub id: String,
    pub query: String,
    pub record_id: String,
    pub relevance: i32,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Insert or update the label for one (query, record) pair.
#[allow(clippy::too_many_arguments)]
pub async fn upsert(
    pool: &PgPool,
    id: &str,
    query: &str,
    record_id: &str,
    relevance: i32,
    created_by: &str,
    now: DateTime<Utc>,
) -> Result<JudgmentRow> {
    sqlx::query_as::<_, JudgmentRow>(
        r#"
        INSERT INTO search_judgments
            (id, query, record_id, relevance, created_by, created_at, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $6)
        ON CONFLICT (query, record_id) DO UPDATE
          SET relevance = EXCLUDED.relevance,
              updated_at = EXCLUDED.updated_at
        RETURNING id, query, record_id, relevance, created_by, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(query)
    .bind(record_id)
    .bind(relevance)
    .bind(created_by)
    .bind(now)
    .fetch_one(pool)
    .await
}

/// Find one label by query and record.
pub async fn find(pool: &PgPool, query: &str, record_id: &str) -> Result<Option<JudgmentRow>> {
    sqlx::query_as::<_, JudgmentRow>(
        r#"
        SELECT id, query, record_id, relevance, created_by, created_at, updated_at
        FROM search_judgments
        WHERE query = $1 AND record_id = $2
        "#,
    )
    .bind(query)
    .bind(record_id)
    .fetch_optional(pool)
    .await
}

/// Labels for one query, highest relevance first.
pub async fn for_query(pool: &PgPool, query: &str) -> Result<Vec<JudgmentRow>> {
    sqlx::query_as::<_, JudgmentRow>(
        r#"
        SELECT id, query, record_id, relevance, created_by, created_at, updated_at
        FROM search_judgments
        WHERE query = $1
        ORDER BY relevance DESC, record_id
        "#,
    )
    .bind(query)
    .fetch_all(pool)
    .await
}

/// All labels, grouped by query in the service.
pub async fn all(pool: &PgPool) -> Result<Vec<JudgmentRow>> {
    sqlx::query_as::<_, JudgmentRow>(
        r#"
        SELECT id, query, record_id, relevance, created_by, created_at, updated_at
        FROM search_judgments
        ORDER BY query, record_id
        "#,
    )
    .fetch_all(pool)
    .await
}

/// Distinct queries that have at least one label.
pub async fn judged_queries(pool: &PgPool) -> Result<Vec<String>> {
    sqlx::query_scalar::<_, String>("SELECT DISTINCT query FROM search_judgments ORDER BY query")
        .fetch_all(pool)
        .await
}
