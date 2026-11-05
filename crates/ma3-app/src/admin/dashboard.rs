//! Platform operations dashboard (`/admin`).

use std::str::FromStr;

use chrono::{DateTime, Utc};
use ma3_core::model::{BillingMode, OrgState, Plan, SubscriptionStatus};
use ma3_core::quota::{self, SubscriptionView};
use ma3_store::repo::admin_stats::{self, DayActivity, JobKindCount, SpaceStatusCount};

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::AppResult;

use super::orgs::require_admin;

/// One organization state with its count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrgStateCount {
    pub state: OrgState,
    pub count: i64,
}

/// All numbers rendered on `/admin`.
#[derive(Debug, Clone)]
pub struct AdminDashboard {
    pub users_total: i64,
    pub users_new_7d: i64,
    pub users_active_search_7d: i64,
    pub users_active_write_7d: i64,
    pub daily: Vec<DayActivity>,
    pub records: Vec<SpaceStatusCount>,
    pub jobs: Vec<JobKindCount>,
    pub embedding_pending: i64,
    pub embedding_oldest_age_secs: Option<i64>,
    pub webhook_received: i64,
    pub webhook_errored: i64,
    pub orgs_by_state: Vec<OrgStateCount>,
}

fn subscription_view(input: &admin_stats::OrgStateInput) -> Option<SubscriptionView> {
    Some(SubscriptionView {
        plan: Plan::from_str(input.plan.as_deref()?).ok()?,
        billing_mode: BillingMode::from_str(input.billing_mode.as_deref()?).ok()?,
        status: SubscriptionStatus::from_str(input.status.as_deref()?).ok()?,
        current_period_end: input.current_period_end,
    })
}

fn count_org_states(
    inputs: &[admin_stats::OrgStateInput],
    now: DateTime<Utc>,
) -> Vec<OrgStateCount> {
    let states = [
        OrgState::Trialing,
        OrgState::Active,
        OrgState::PastDue,
        OrgState::ReadOnly,
    ];
    let mut counts = [0i64; 4];
    for input in inputs {
        let state = quota::org_state(input.trial_ends_at, subscription_view(input).as_ref(), now);
        let index = match state {
            OrgState::Trialing => 0,
            OrgState::Active => 1,
            OrgState::PastDue => 2,
            OrgState::ReadOnly => 3,
        };
        counts[index] += 1;
    }
    states
        .into_iter()
        .zip(counts)
        .map(|(state, count)| OrgStateCount { state, count })
        .collect()
}

/// Load every number shown on the operations dashboard.
pub async fn dashboard(ctx: &AppCtx, actor: &RequestActor) -> AppResult<AdminDashboard> {
    require_admin(ctx, actor)?;
    let now = ctx.clock.now();
    let users = admin_stats::user_activity(&ctx.pool, now).await?;
    let daily = admin_stats::daily_activity(&ctx.pool, now, 14).await?;
    let records = admin_stats::records_by_space_and_status(&ctx.pool).await?;
    let jobs = admin_stats::jobs_by_kind(&ctx.pool).await?;
    let queue = admin_stats::embedding_queue(&ctx.pool).await?;
    let webhooks = admin_stats::webhook_counts(&ctx.pool, now).await?;
    let org_inputs = admin_stats::org_state_inputs(&ctx.pool).await?;

    Ok(AdminDashboard {
        users_total: users.total,
        users_new_7d: users.new_7d,
        users_active_search_7d: users.active_search_7d,
        users_active_write_7d: users.active_write_7d,
        daily,
        records,
        jobs,
        embedding_pending: queue.pending,
        embedding_oldest_age_secs: queue
            .oldest_pending_at
            .map(|oldest| (now - oldest).num_seconds().max(0)),
        webhook_received: webhooks.received,
        webhook_errored: webhooks.errored,
        orgs_by_state: count_org_states(&org_inputs, now),
    })
}
