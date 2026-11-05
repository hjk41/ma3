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
