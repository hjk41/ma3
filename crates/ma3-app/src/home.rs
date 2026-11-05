//! Signed-in home page data (M2-A).
//!
//! Views are assembled from the same repositories the MCP services use so the
//! page never grows its own authorization or ranking logic.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::AppResult;
use crate::spaces;
use ma3_store::repo::{attestations, credentials, oauth, records, reputation};

/// A record card on the home page.
#[derive(Debug, Clone)]
pub struct HomeRecord {
    pub id: String,
    pub title: String,
    pub status: String,
    pub outcome: String,
    pub space_name: String,
    pub created_at: DateTime<Utc>,
}

/// A pending Commons record with its scheduled publication time.
#[derive(Debug, Clone)]
pub struct PendingRecord {
    pub id: String,
    pub title: String,
    pub publish_at: Option<DateTime<Utc>>,
}

/// An attestation received on one of the user's records.
#[derive(Debug, Clone)]
pub struct ReceivedAttestation {
    pub record_id: String,
    pub record_title: String,
    pub verdict: String,
    pub attester: String,
    pub at: DateTime<Utc>,
}

/// An API key or OAuth grant shown on the home page.
#[derive(Debug, Clone)]
pub struct CredentialView {
    pub kind: CredentialKind,
    pub name: String,
    pub default_space: String,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked: bool,
}

/// Which credential produced a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    ApiKey,
    OAuth,
}

/// Everything the `/home` page renders.
#[derive(Debug, Clone)]
pub struct HomeSummary {
    pub records: Vec<HomeRecord>,
    pub pending: Vec<PendingRecord>,
    pub attestations: Vec<ReceivedAttestation>,
    pub reputation: u32,
    pub credentials: Vec<CredentialView>,
}

fn space_labels(spaces: &[spaces::ResolvedSpace]) -> HashMap<String, String> {
    spaces
        .iter()
        .map(|space| (space.ctx.id.to_string(), space.display_name.clone()))
        .collect()
}

/// Build the home summary for `who`.
pub async fn summary(ctx: &AppCtx, who: &RequestActor) -> AppResult<HomeSummary> {
    let readable = spaces::readable_spaces(ctx, who).await?;
    let labels = space_labels(&readable);
    let readable_ids: Vec<String> = readable
        .iter()
        .map(|space| space.ctx.id.to_string())
        .collect();

    let filter = records::MyRecordsFilter::default();
    let recent = records::my_records(&ctx.pool, who.user_id(), &readable_ids, &filter, 10).await?;
    let records = recent
        .into_iter()
        .map(|row| HomeRecord {
            id: row.id,
            title: row.title,
            status: row.status,
            outcome: row.outcome,
            space_name: row.space_name,
            created_at: row.created_at,
        })
        .collect();

    let pending = records::pending_commons_by_author(&ctx.pool, who.user_id(), 10)
        .await?
        .into_iter()
        .map(|row| PendingRecord {
            id: row.id,
            title: row.title,
            publish_at: row.publish_at,
        })
        .collect();

    let since = ctx.clock.now() - Duration::days(30);
    let attestations = attestations::received_by_author(&ctx.pool, who.user_id(), since, 20)
        .await?
        .into_iter()
        .map(|row| ReceivedAttestation {
            record_id: row.record_id,
            record_title: row.record_title,
            verdict: row.verdict,
            attester: row.attester,
            at: row.created_at,
        })
        .collect();

    let reputation = reputation::score(&ctx.pool, who.user_id()).await?;

    let mut credentials = Vec::new();
    for key in credentials::list(&ctx.pool, who.user_id()).await? {
        credentials.push(CredentialView {
            kind: CredentialKind::ApiKey,
            name: key.name,
            default_space: key
                .default_space_id
                .as_deref()
                .and_then(|id| labels.get(id).cloned())
                .unwrap_or_default(),
            last_used_at: key.last_used_at,
            revoked: false,
        });
    }
    for grant in oauth::list_grants(&ctx.pool, who.user_id()).await? {
        credentials.push(CredentialView {
            kind: CredentialKind::OAuth,
            name: grant
                .client_name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(grant.client_id),
            default_space: grant
                .default_space_id
                .as_deref()
                .and_then(|id| labels.get(id).cloned())
                .unwrap_or_default(),
            last_used_at: grant.last_used_at,
            revoked: grant.revoked_at.is_some(),
        });
    }
    credentials.sort_by_key(|item| (item.revoked, std::cmp::Reverse(item.last_used_at)));

    Ok(HomeSummary {
        records,
        pending,
        attestations,
        reputation,
        credentials,
    })
}

/// Filters for `/me/records`.
#[derive(Debug, Clone, Default)]
pub struct MyRecordsFilter {
    /// Space id or handle (personal / org slug), as supplied by the page.
    pub space: Option<String>,
    pub status: Option<String>,
    pub outcome: Option<String>,
    pub title_contains: Option<String>,
}

/// One row on `/me/records`.
#[derive(Debug, Clone)]
pub struct MyRecordItem {
    pub id: String,
    pub title: String,
    pub status: String,
    pub outcome: String,
    pub space_id: String,
    pub space_name: String,
    pub space_handle: Option<String>,
    pub publish_at: Option<DateTime<Utc>>,
    pub published_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// One page of the caller's records plus paging facts.
#[derive(Debug, Clone)]
pub struct MyRecordsPage {
    pub items: Vec<MyRecordItem>,
    /// Records matching the filter across all pages.
    pub total: i64,
    /// 1-based page actually returned (clamped to the last page).
    pub page: i64,
    pub page_size: i64,
}

impl MyRecordsPage {
    /// Number of pages (at least 1).
    pub fn page_count(&self) -> i64 {
        ((self.total + self.page_size - 1) / self.page_size).max(1)
    }
}

/// Load one page of the caller's records across readable spaces.
pub async fn my_records(
    ctx: &AppCtx,
    who: &RequestActor,
    filter: &MyRecordsFilter,
    page: i64,
    page_size: i64,
) -> AppResult<MyRecordsPage> {
    let readable = spaces::readable_spaces(ctx, who).await?;
    let space_id = filter.space.as_deref().map(|reference| {
        readable
            .iter()
            .find(|space| {
                space.ctx.id.as_str() == reference || space.handle.as_deref() == Some(reference)
            })
            .map(|space| space.ctx.id.to_string())
            .unwrap_or_else(|| reference.to_owned())
    });
    let mut store_filter = records::MyRecordsFilter {
        space_id,
        status: filter.status.clone(),
        outcome: filter.outcome.clone(),
        title_contains: filter.title_contains.clone(),
        offset: 0,
    };
    let readable_ids: Vec<String> = readable
        .iter()
        .map(|space| space.ctx.id.to_string())
        .collect();
    let page_size = page_size.max(1);
    let total =
        records::count_my_records(&ctx.pool, who.user_id(), &readable_ids, &store_filter).await?;
    let last_page = ((total + page_size - 1) / page_size).max(1);
    let page = page.clamp(1, last_page);
    store_filter.offset = (page - 1) * page_size;
    let items = records::my_records(
        &ctx.pool,
        who.user_id(),
        &readable_ids,
        &store_filter,
        page_size,
    )
    .await?
    .into_iter()
    .map(|row| MyRecordItem {
        id: row.id,
        title: row.title,
        status: row.status,
        outcome: row.outcome,
        space_id: row.space_id,
        space_name: row.space_name,
        space_handle: row.space_handle,
        publish_at: row.publish_at,
        published_at: row.published_at,
        created_at: row.created_at,
    })
    .collect();
    Ok(MyRecordsPage {
        items,
        total,
        page,
        page_size,
    })
}
