//! Anonymous Commons summary pages (architecture §10, L3-9).
//!
//! This is a deliberately separate read path from `get`: the struct only
//! carries the fields a search engine may see, so body fields (steps, evidence,
//! conditions, environment, target, links, attestation notes) can never reach
//! the public HTML.

use chrono::{DateTime, Utc};
use ma3_core::model::Outcome;
use ma3_store::repo::{attestations, records, sitemap, spaces};
use serde::Serialize;

use crate::context::AppCtx;
use crate::error::{AppError, AppResult};

/// Number of summary characters shown anonymously.
pub const SUMMARY_EXCERPT_CHARS: usize = 50;

/// The trimmed view rendered for anonymous visitors.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PublicRecordView {
    pub id: String,
    pub title: String,
    /// First [`SUMMARY_EXCERPT_CHARS`] characters of the summary.
    pub summary_excerpt: String,
    pub tags: Vec<String>,
    pub outcome: Outcome,
    pub confirmations: i64,
    pub published_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    pub author: String,
}

/// Trim `summary` to the public excerpt length by Unicode scalar values.
pub fn summary_excerpt(summary: &str) -> String {
    let mut excerpt: String = summary.chars().take(SUMMARY_EXCERPT_CHARS).collect();
    if summary.chars().count() > SUMMARY_EXCERPT_CHARS {
        excerpt.push('…');
    }
    excerpt
}

/// Load the public summary for one record.
///
/// Returns `NotFound` for every record without a public page, including private
/// spaces, pending records, hidden records and missing ids, so anonymous
/// callers cannot distinguish them.
pub async fn public_record(ctx: &AppCtx, id: &str) -> AppResult<PublicRecordView> {
    if !ctx.config.commons_enabled {
        return Err(AppError::NotFound);
    }
    let record = records::get(&ctx.pool, id)
        .await?
        .ok_or(AppError::NotFound)?;
    if record.space_id != spaces::COMMONS_SPACE_ID || record.status != "published" {
        return Err(AppError::NotFound);
    }

    let outcome = record
        .outcome
        .parse::<Outcome>()
        .map_err(|error| AppError::Internal(anyhow::anyhow!("bad outcome: {error}")))?;
    let author = records::author_name(&ctx.pool, &record.author_id)
        .await?
        .unwrap_or_else(|| "deleted-user".to_owned());
    let counts = attestations::counts(&ctx.pool, id).await?;

    Ok(PublicRecordView {
        id: record.id,
        title: record.title,
        summary_excerpt: summary_excerpt(&record.summary),
        tags: record.tags,
        outcome,
        confirmations: counts.confirm,
        published_at: record.published_at,
        updated_at: record.updated_at,
        author,
    })
}

/// Cursor-paginated list of trimmed public Commons records.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PublicRecordPage {
    pub items: Vec<PublicRecordView>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

fn escape_ilike(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len() + 2);
    escaped.push('%');
    for ch in raw.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push('%');
    escaped
}

/// List published Commons summaries using keyset cursor pagination (`cursor` = last `id`).
pub async fn list_public_records(
    ctx: &AppCtx,
    cursor: Option<&str>,
    query: Option<&str>,
    limit: u32,
) -> AppResult<PublicRecordPage> {
    if !ctx.config.commons_enabled {
        return Ok(PublicRecordPage {
            items: Vec::new(),
            next_cursor: None,
            has_more: false,
        });
    }
    let clamped = i64::from(limit.clamp(1, 20));
    let after = cursor.map(str::trim).filter(|s| !s.is_empty());
    let pattern = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(escape_ilike);
    let mut rows =
        sitemap::published_summaries(&ctx.pool, after, pattern.as_deref(), clamped + 1).await?;
    let has_more = rows.len() as i64 > clamped;
    if has_more {
        rows.truncate(clamped as usize);
    }
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let outcome = row
            .outcome
            .parse::<Outcome>()
            .map_err(|error| AppError::Internal(anyhow::anyhow!("bad outcome: {error}")))?;
        items.push(PublicRecordView {
            id: row.id,
            title: row.title,
            summary_excerpt: summary_excerpt(&row.summary),
            tags: row.tags,
            outcome,
            confirmations: row.confirmations,
            published_at: row.published_at,
            updated_at: row.updated_at,
            author: row.author,
        });
    }
    let next_cursor = if has_more {
        items.last().map(|item| item.id.clone())
    } else {
        None
    };
    Ok(PublicRecordPage {
        items,
        next_cursor,
        has_more,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpt_is_unicode_safe_and_marked() {
        let short = "短总结";
        assert_eq!(summary_excerpt(short), short);

        let long = "一".repeat(60);
        let excerpt = summary_excerpt(&long);
        assert_eq!(excerpt.chars().count(), SUMMARY_EXCERPT_CHARS + 1);
        assert!(excerpt.ends_with('…'));
    }
}
