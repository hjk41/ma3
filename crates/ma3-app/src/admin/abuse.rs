//! `abuse_scan` (architecture §8.4).
//!
//! The scan writes advisory signals only; it never bans an account. IP
//! addresses are not stored by ma3 2.0, so the "many accounts from one IP"
//! signal is intentionally not produced.

use chrono::{DateTime, NaiveDate, Utc};
use ma3_store::repo::abuse_signals;
use serde_json::json;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::AppResult;
use crate::ids;

use super::orgs::require_admin;

/// Accounts reading more than this many Commons records in a day are flagged.
pub const RECORD_READ_LIMIT: i64 = 2_000;
/// Minimum distinct Commons records for the enumeration signal.
pub const ENUMERATION_MIN_DISTINCT: i64 = 200;
/// Distinct records per search that makes the access pattern look exhaustive.
pub const ENUMERATION_RATIO: i64 = 10;

/// What one scan produced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AbuseScanReport {
    pub accounts: i64,
    pub record_read_signals: i64,
    pub enumeration_signals: i64,
}

/// Note rendered on `/admin` about the signal that cannot be computed.
pub const IP_SIGNAL_NOTE: &str =
    "Shared-IP detection is skipped: ma3 2.0 does not store client IP addresses.";

fn day_bounds(day: NaiveDate) -> (DateTime<Utc>, DateTime<Utc>) {
    let start = day
        .and_hms_opt(0, 0, 0)
        .map(|naive| DateTime::from_naive_utc_and_offset(naive, Utc))
        .unwrap_or_else(|| DateTime::from_timestamp(0, 0).unwrap_or_default());
    (start, start + chrono::Duration::days(1))
}

/// Run the scan for one UTC day. Safe to rerun: signals are upserted.
pub async fn scan_day(ctx: &AppCtx, day: NaiveDate) -> AppResult<AbuseScanReport> {
    let (start, end) = day_bounds(day);
    let now = ctx.clock.now();
    let rows = abuse_signals::activity(&ctx.pool, start, end).await?;
    let mut report = AbuseScanReport {
        accounts: rows.len() as i64,
        ..AbuseScanReport::default()
    };

    for row in rows {
        if row.commons_reads > RECORD_READ_LIMIT {
            abuse_signals::upsert(
                &ctx.pool,
                &ids::new_id("sig_"),
                &row.user_id,
                day,
                "record_reads",
                row.commons_reads,
                &json!({
                    "commons_reads": row.commons_reads,
                    "searches": row.searches,
                    "threshold": RECORD_READ_LIMIT,
                }),
                now,
            )
            .await?;
            report.record_read_signals += 1;
        }

        if row.distinct_commons >= ENUMERATION_MIN_DISTINCT
            && row.searches > 0
            && row.distinct_commons >= row.searches.saturating_mul(ENUMERATION_RATIO)
        {
            abuse_signals::upsert(
                &ctx.pool,
                &ids::new_id("sig_"),
                &row.user_id,
                day,
                "enumeration",
                row.distinct_commons,
                &json!({
                    "distinct_commons": row.distinct_commons,
                    "searches": row.searches,
                    "min_distinct": ENUMERATION_MIN_DISTINCT,
                    "ratio": ENUMERATION_RATIO,
                }),
                now,
            )
            .await?;
            report.enumeration_signals += 1;
        }
    }

    Ok(report)
}

/// On-demand scan triggered from `/admin`.
pub async fn run_for_admin(ctx: &AppCtx, actor: &RequestActor) -> AppResult<AbuseScanReport> {
    require_admin(ctx, actor)?;
    let day = ctx.clock.now().date_naive();
    let report = scan_day(ctx, day).await?;
    ma3_store::repo::orgs::audit(
        &ctx.pool,
        actor.user_id(),
        "abuse.scan",
        &day.to_string(),
        &json!({
            "accounts": report.accounts,
            "record_read_signals": report.record_read_signals,
            "enumeration_signals": report.enumeration_signals,
        }),
        ctx.clock.now(),
    )
    .await?;
    Ok(report)
}
