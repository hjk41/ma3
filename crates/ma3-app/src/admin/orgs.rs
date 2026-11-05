//! Platform-administrator organization management (M3-9).
//!
//! Access is limited to `ctx.config.admin_user_ids`; everyone else sees a 404.
//! Manual Enterprise billing writes only the local `subscriptions` projection
//! and never calls the payment provider.

use std::str::FromStr;

use chrono::{DateTime, Utc};
use ma3_core::model::{BillingMode, OrgState, Plan, SubscriptionStatus};
use ma3_core::quota::{self, SubscriptionView};
use ma3_store::repo::billing;
use ma3_store::repo::orgs::{self, AdminOrgRow};
use serde_json::{Value, json};

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};

/// An organization row shown in `/admin/orgs`.
#[derive(Debug, Clone)]
pub struct AdminOrg {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub trial_ends_at: Option<DateTime<Utc>>,
    pub state: OrgState,
    pub plan: Option<String>,
    pub billing_mode: Option<String>,
    pub seats: Option<i32>,
    pub status: Option<String>,
    pub current_period_end: Option<DateTime<Utc>>,
    pub provider: Option<String>,
    pub provider_subscription_id: Option<String>,
    pub provider_customer_id: Option<String>,
    pub members: i64,
}

/// A member shown on the admin detail page.
#[derive(Debug, Clone)]
pub struct AdminMember {
    pub public_id: String,
    pub display_name: String,
    pub role: String,
    pub records: i64,
}

/// One organization's admin detail.
#[derive(Debug, Clone)]
pub struct AdminOrgDetail {
    pub org: AdminOrg,
    pub members: Vec<AdminMember>,
    /// False while a live provider subscription owns the row.
    pub can_edit_manual: bool,
    /// Why manual editing is disabled, if it is.
    pub manual_block_reason: Option<String>,
}

pub(crate) fn require_admin(ctx: &AppCtx, actor: &RequestActor) -> AppResult<()> {
    if ctx.config.is_platform_admin(actor.user_id()) && actor.actor.is_platform_admin {
        Ok(())
    } else {
        Err(AppError::NotFound)
    }
}

fn subscription_view(row: &AdminOrgRow) -> Option<SubscriptionView> {
    Some(SubscriptionView {
        plan: Plan::from_str(row.plan.as_deref()?).ok()?,
        billing_mode: BillingMode::from_str(row.billing_mode.as_deref()?).ok()?,
        status: SubscriptionStatus::from_str(row.status.as_deref()?).ok()?,
        current_period_end: row.current_period_end,
    })
}

fn to_admin(row: AdminOrgRow, now: DateTime<Utc>) -> AdminOrg {
    let state = quota::org_state(row.trial_ends_at, subscription_view(&row).as_ref(), now);
    AdminOrg {
        id: row.id,
        slug: row.slug,
        name: row.name,
        created_at: row.created_at,
        trial_ends_at: row.trial_ends_at,
        state,
        plan: row.plan,
        billing_mode: row.billing_mode,
        seats: row.seats,
        status: row.status,
        current_period_end: row.current_period_end,
        provider: row.provider,
        provider_subscription_id: row.provider_subscription_id,
        provider_customer_id: row.provider_customer_id,
        members: row.members,
    }
}

fn live_provider_subscription(org: &AdminOrg) -> bool {
    org.provider_subscription_id.is_some()
        && matches!(org.status.as_deref(), Some("active" | "past_due"))
}

fn manual_block_reason(org: &AdminOrg) -> Option<String> {
    live_provider_subscription(org).then(|| {
        format!(
            "This organization has a live {} subscription ({}). Manual Enterprise billing is read-only.",
            org.provider.as_deref().unwrap_or("provider"),
            org.provider_subscription_id.as_deref().unwrap_or("unknown")
        )
    })
}

/// List live organizations, optionally filtered by a slug fragment.
pub async fn list_orgs(
    ctx: &AppCtx,
    actor: &RequestActor,
    search: Option<&str>,
) -> AppResult<Vec<AdminOrg>> {
    require_admin(ctx, actor)?;
    let now = ctx.clock.now();
    Ok(orgs::admin_list(&ctx.pool, search)
        .await?
        .into_iter()
        .map(|row| to_admin(row, now))
        .collect())
}

/// Load one organization's admin detail.
pub async fn org_detail(
    ctx: &AppCtx,
    actor: &RequestActor,
    slug: &str,
) -> AppResult<AdminOrgDetail> {
    require_admin(ctx, actor)?;
    let row = orgs::admin_org(&ctx.pool, slug.trim())
        .await?
        .ok_or(AppError::NotFound)?;
    let org = to_admin(row, ctx.clock.now());
    let members = orgs::list_members(&ctx.pool, &org.id)
        .await?
        .into_iter()
        .map(|row| AdminMember {
            public_id: row.public_id,
            display_name: row.display_name,
            role: row.role,
            records: row.records,
        })
        .collect();
    let reason = manual_block_reason(&org);
    Ok(AdminOrgDetail {
        can_edit_manual: reason.is_none(),
        manual_block_reason: reason,
        org,
        members,
    })
}

fn subscription_json(org: &AdminOrg) -> Value {
    json!({
        "plan": org.plan,
        "billing_mode": org.billing_mode,
        "provider": org.provider,
        "provider_subscription_id": org.provider_subscription_id,
        "provider_customer_id": org.provider_customer_id,
        "seats": org.seats,
        "status": org.status,
        "current_period_end": org.current_period_end,
    })
}

/// Set Enterprise manual billing on an organization.
///
/// Refused while a provider subscription is active or past due; `status` must
/// be `active` or `expired`.
pub async fn set_manual_enterprise(
    ctx: &AppCtx,
    actor: &RequestActor,
    slug: &str,
    seats: u32,
    current_period_end: DateTime<Utc>,
    status: &str,
) -> AppResult<()> {
    require_admin(ctx, actor)?;
    if seats == 0 {
        return Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new("seats", "must be at least 1"),
        ]));
    }
    if !matches!(status, "active" | "expired") {
        return Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new("status", "must be active or expired"),
        ]));
    }
    let row = orgs::admin_org(&ctx.pool, slug.trim())
        .await?
        .ok_or(AppError::NotFound)?;
    let before_org = to_admin(row, ctx.clock.now());
    if let Some(reason) = manual_block_reason(&before_org) {
        return Err(AppError::Conflict(reason));
    }
    let before = subscription_json(&before_org);
    billing::upsert_manual(
        &ctx.pool,
        &before_org.id,
        i32::try_from(seats).unwrap_or(i32::MAX),
        status,
        Some(current_period_end),
        ctx.clock.now(),
    )
    .await?;
    let after_row = orgs::admin_org(&ctx.pool, slug.trim())
        .await?
        .ok_or(AppError::NotFound)?;
    let after_org = to_admin(after_row, ctx.clock.now());
    orgs::audit(
        &ctx.pool,
        actor.user_id(),
        "org.manual_billing",
        &after_org.id,
        &json!({"before": before, "after": subscription_json(&after_org)}),
        ctx.clock.now(),
    )
    .await?;
    Ok(())
}

/// Extend (or set) an organization's trial end.
pub async fn extend_trial(
    ctx: &AppCtx,
    actor: &RequestActor,
    slug: &str,
    trial_ends_at: DateTime<Utc>,
) -> AppResult<()> {
    require_admin(ctx, actor)?;
    let row = orgs::admin_org(&ctx.pool, slug.trim())
        .await?
        .ok_or(AppError::NotFound)?;
    let before = row.trial_ends_at;
    if !orgs::set_trial_ends_at(&ctx.pool, &row.id, Some(trial_ends_at)).await? {
        return Err(AppError::NotFound);
    }
    orgs::audit(
        &ctx.pool,
        actor.user_id(),
        "org.extend_trial",
        &row.id,
        &json!({"before": before, "after": trial_ends_at}),
        ctx.clock.now(),
    )
    .await?;
    Ok(())
}
