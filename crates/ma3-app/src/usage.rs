//! Team value dashboard and the `rollup_org_usage` job (architecture §11).
//!
//! Query text is never read here: only counts, record ids and titles.

use chrono::{DateTime, NaiveDate, Utc};
use ma3_store::repo::usage as usage_repo;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::AppResult;
use crate::org;

/// Number of days shown on the dashboard.
pub const DASHBOARD_DAYS: i64 = 30;

/// A most-reused record shown on the dashboard.
#[derive(Debug, Clone)]
pub struct ReusedRecord {
    pub id: String,
    pub title: String,
    pub reuses: i64,
}

/// A member and their contribution count.
#[derive(Debug, Clone)]
pub struct Contributor {
    pub public_id: String,
    pub display_name: String,
    pub count: i64,
}

/// The 30-day team value card for one organization.
#[derive(Debug, Clone)]
pub struct TeamValue {
    pub searches: i64,
    pub org_hits: i64,
    pub reuse_rate: f64,
    pub distinct_records: i64,
    pub writes: i64,
    pub confirmations: i64,
    pub refutations: i64,
    pub active_users: i64,
    pub top_records: Vec<ReusedRecord>,
    pub contributors: Vec<Contributor>,
}

impl TeamValue {
    /// Whether the card has anything to show.
    pub fn has_data(&self) -> bool {
        self.searches > 0
            || self.writes > 0
            || self.confirmations > 0
            || self.refutations > 0
            || self.active_users > 0
    }
}

/// The team value card. Any member of the organization may read it.
pub async fn team_value(ctx: &AppCtx, who: &RequestActor, slug: &str) -> AppResult<TeamValue> {
    let org = org::get_org(ctx, who, slug).await?;
    let now = ctx.clock.now();
    let since_day = now.date_naive() - chrono::Duration::days(DASHBOARD_DAYS - 1);
    let since_ts = day_start(since_day);
    let totals = usage_repo::totals(&ctx.pool, &org.id, since_day).await?;
    let top_records = usage_repo::top_records(&ctx.pool, &org.id, 5)
        .await?
        .into_iter()
        .filter(|row| row.reuses > 0)
        .map(|row| ReusedRecord {
            id: row.id,
            title: row.title,
            reuses: row.reuses,
        })
        .collect();
    let contributors = usage_repo::contributors(&ctx.pool, &org.id, since_ts, 10)
        .await?
        .into_iter()
        .filter(|row| row.count > 0)
        .map(|row| Contributor {
            public_id: row.public_id,
            display_name: row.display_name,
            count: row.count,
        })
        .collect();
    let reuse_rate = if totals.searches > 0 {
        totals.org_hits as f64 / totals.searches as f64
    } else {
        0.0
    };
    Ok(TeamValue {
        searches: totals.searches,
        org_hits: totals.org_hits,
        reuse_rate,
        distinct_records: totals.distinct_records,
        writes: totals.writes,
        confirmations: totals.confirmations,
        refutations: totals.refutations,
        active_users: totals.active_users,
        top_records,
        contributors,
    })
}

fn day_start(day: NaiveDate) -> DateTime<Utc> {
    day.and_hms_opt(0, 0, 0)
        .map(|naive| DateTime::from_naive_utc_and_offset(naive, Utc))
        .unwrap_or_else(|| DateTime::<Utc>::from_timestamp(0, 0).expect("epoch"))
}

/// Roll up one UTC day. Returns the number of organizations upserted.
pub async fn rollup_day(ctx: &AppCtx, day: NaiveDate) -> AppResult<u64> {
    Ok(usage_repo::rollup_day(&ctx.pool, day).await?)
}

/// Roll up an inclusive date range (CLI backfill).
pub async fn rollup_range(ctx: &AppCtx, from: NaiveDate, to: NaiveDate) -> AppResult<u64> {
    Ok(usage_repo::rollup_range(&ctx.pool, from, to).await?)
}

/// Default day for the scheduled job: yesterday in UTC.
pub fn default_rollup_day(now: DateTime<Utc>) -> NaiveDate {
    now.date_naive()
        .pred_opt()
        .unwrap_or_else(|| now.date_naive())
}
