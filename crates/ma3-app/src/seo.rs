//! Public sitemap data (architecture §10).
//!
//! The interface layer owns XML rendering and caching; this module only turns
//! the store queries into stable application types.

use chrono::{DateTime, Utc};
use ma3_store::repo::sitemap;

use crate::context::AppCtx;
use crate::error::AppResult;

/// Public records per sitemap shard.
pub const SITEMAP_SHARD_SIZE: i64 = 10_000;

/// One public record exposed in a sitemap shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitemapEntry {
    pub id: String,
    pub lastmod: DateTime<Utc>,
}

/// Number of Commons records that currently have a public page.
pub async fn record_count(ctx: &AppCtx) -> AppResult<i64> {
    Ok(sitemap::published_count(&ctx.pool).await?)
}

/// A page of public records ordered by id.
pub async fn record_page(ctx: &AppCtx, offset: i64, limit: i64) -> AppResult<Vec<SitemapEntry>> {
    let rows = sitemap::published_page(&ctx.pool, offset, limit).await?;
    Ok(rows
        .into_iter()
        .map(|row| SitemapEntry {
            id: row.id,
            lastmod: row.lastmod,
        })
        .collect())
}

/// Most recent publication/update among public records.
pub async fn latest_lastmod(ctx: &AppCtx) -> AppResult<Option<DateTime<Utc>>> {
    Ok(sitemap::latest_lastmod(&ctx.pool).await?)
}
