//! Read-only queries for the public sitemap (architecture §10).
//!
//! Only Commons records that are currently published are exposed. Records in
//! private spaces, pending records and hidden records must never appear.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// One public record entry in a sitemap shard.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PublishedEntry {
    pub id: String,
    /// Publication time, falling back to the last update.
    pub lastmod: DateTime<Utc>,
}

/// One published Commons record row for public summary listing (architecture §10, L3-9).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PublicSummaryRow {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub outcome: String,
    pub confirmations: i64,
    pub published_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    pub author: String,
}

/// Cursor-paginated published Commons summaries, matching only public fields
/// (`title`, `tags`, and the first 50 characters of `summary`).
pub async fn published_summaries(
    pool: &PgPool,
    after_id: Option<&str>,
    pattern: Option<&str>,
    limit: i64,
) -> Result<Vec<PublicSummaryRow>> {
    sqlx::query_as::<_, PublicSummaryRow>(
        r#"
        SELECT r.id,
               r.title,
               r.summary,
               r.tags,
               r.outcome,
               (SELECT count(*) FROM attestations a
                WHERE a.record_id = r.id AND a.verdict = 'confirm') AS confirmations,
               r.published_at,
               r.updated_at,
               COALESCE(u.display_name, 'deleted-user') AS author
        FROM records r
        LEFT JOIN users u ON u.id = r.author_id
        WHERE r.space_id = 'commons'
          AND r.status = 'published'
          AND ($1::text IS NULL OR r.id > $1)
          AND (
              $2::text IS NULL
              OR r.title ILIKE $2
              OR LEFT(r.summary, 50) ILIKE $2
              OR EXISTS (SELECT 1 FROM unnest(r.tags) t WHERE t ILIKE $2)
          )
        ORDER BY r.id ASC
        LIMIT $3
        "#,
    )
    .bind(after_id)
    .bind(pattern)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Number of Commons records that currently have a public page.
pub async fn published_count(pool: &PgPool) -> Result<i64> {
    let count = sqlx::query_scalar!(
        r#"
        SELECT count(*) AS "count!"
        FROM records
        WHERE space_id = 'commons' AND status = 'published'
        "#,
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// A page of public records, ordered by id (keyset-friendly `OFFSET` form).
pub async fn published_page(pool: &PgPool, offset: i64, limit: i64) -> Result<Vec<PublishedEntry>> {
    let rows = sqlx::query_as!(
        PublishedEntry,
        r#"
        SELECT id, COALESCE(published_at, updated_at) AS "lastmod!"
        FROM records
        WHERE space_id = 'commons' AND status = 'published'
        ORDER BY id
        OFFSET $1
        LIMIT $2
        "#,
        offset,
        limit,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Most recent publication/update among public records, if any.
pub async fn latest_lastmod(pool: &PgPool) -> Result<Option<DateTime<Utc>>> {
    let lastmod = sqlx::query_scalar!(
        r#"
        SELECT max(COALESCE(published_at, updated_at))
        FROM records
        WHERE space_id = 'commons' AND status = 'published'
        "#,
    )
    .fetch_one(pool)
    .await?;
    Ok(lastmod)
}
