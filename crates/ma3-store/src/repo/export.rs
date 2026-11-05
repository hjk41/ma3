//! Batched reads for space exports (architecture: streamed owner export).
//!
//! Every query is keyset-paginated so the caller keeps one batch of ~500 rows
//! in memory regardless of the space size.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;

use crate::Result;

/// One full record row for export.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct RecordExportRow {
    pub id: String,
    pub space_id: String,
    pub author_id: String,
    pub author: String,
    pub credential_id: Option<String>,
    pub client: Option<String>,
    pub status: String,
    pub hidden: bool,
    pub title: String,
    pub summary: String,
    pub outcome: String,
    pub applicable_if: Vec<String>,
    pub not_applicable_if: Vec<String>,
    pub steps: Value,
    pub evidence: Value,
    pub tags: Vec<String>,
    pub target_product: Option<String>,
    pub target_component: Option<String>,
    pub environment: Value,
    pub extra: Value,
    pub size_bytes: i32,
    pub content_hash: String,
    pub publish_at: Option<DateTime<Utc>>,
    pub published_at: Option<DateTime<Utc>>,
    pub hidden_at: Option<DateTime<Utc>>,
    pub hidden_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// One link between two records in the exported space.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct LinkExportRow {
    pub source_id: String,
    pub target_id: String,
    pub kind: String,
    pub created_at: DateTime<Utc>,
}

/// One attestation on a record in the exported space.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct AttestationExportRow {
    pub record_id: String,
    pub user_id: String,
    pub author: String,
    pub verdict: String,
    pub note: Option<String>,
    pub environment: Value,
    pub evidence: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Next record batch (`id > after`), ordered by id.
pub async fn records_batch(
    pool: &PgPool,
    space_id: &str,
    after: Option<&str>,
    limit: i64,
) -> Result<Vec<RecordExportRow>> {
    sqlx::query_as::<_, RecordExportRow>(
        r#"
        SELECT r.id, r.space_id, r.author_id, u.display_name AS author,
               r.credential_id, r.client, r.status, (r.status = 'hidden') AS hidden,
               r.title, r.summary, r.outcome, r.applicable_if, r.not_applicable_if,
               r.steps, r.evidence, r.tags, r.target_product, r.target_component,
               r.environment, r.extra, r.size_bytes, r.content_hash,
               r.publish_at, r.published_at, r.hidden_at, r.hidden_reason,
               r.created_at, r.updated_at
        FROM records r
        JOIN users u ON u.id = r.author_id
        WHERE r.space_id = $1 AND ($2::text IS NULL OR r.id > $2)
        ORDER BY r.id
        LIMIT $3
        "#,
    )
    .bind(space_id)
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Next link batch where both ends are in the space.
pub async fn links_batch(
    pool: &PgPool,
    space_id: &str,
    after: Option<(&str, &str, &str)>,
    limit: i64,
) -> Result<Vec<LinkExportRow>> {
    let (after_source, after_target, after_kind) = match after {
        Some((source, target, kind)) => (Some(source), Some(target), Some(kind)),
        None => (None, None, None),
    };
    sqlx::query_as::<_, LinkExportRow>(
        r#"
        SELECT l.source_id, l.target_id, l.kind, l.created_at
        FROM record_links l
        JOIN records source ON source.id = l.source_id
        JOIN records target ON target.id = l.target_id
        WHERE source.space_id = $1 AND target.space_id = $1
          AND (
              $2::text IS NULL
              OR (l.source_id, l.target_id, l.kind) > ($2, $3, $4)
          )
        ORDER BY l.source_id, l.target_id, l.kind
        LIMIT $5
        "#,
    )
    .bind(space_id)
    .bind(after_source)
    .bind(after_target)
    .bind(after_kind)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Next attestation batch on records in the space.
pub async fn attestations_batch(
    pool: &PgPool,
    space_id: &str,
    after: Option<(&str, &str)>,
    limit: i64,
) -> Result<Vec<AttestationExportRow>> {
    let (after_record, after_user) = match after {
        Some((record, user)) => (Some(record), Some(user)),
        None => (None, None),
    };
    sqlx::query_as::<_, AttestationExportRow>(
        r#"
        SELECT a.record_id, a.user_id, u.display_name AS author, a.verdict, a.note,
               a.environment, a.evidence, a.created_at, a.updated_at
        FROM attestations a
        JOIN records r ON r.id = a.record_id
        JOIN users u ON u.id = a.user_id
        WHERE r.space_id = $1
          AND (
              $2::text IS NULL
              OR (a.record_id, a.user_id) > ($2, $3)
          )
        ORDER BY a.record_id, a.user_id
        LIMIT $4
        "#,
    )
    .bind(space_id)
    .bind(after_record)
    .bind(after_user)
    .bind(limit)
    .fetch_all(pool)
    .await
}
