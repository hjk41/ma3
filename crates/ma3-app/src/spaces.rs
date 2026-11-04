//! Space resolution for services: turns store rows into policy `SpaceCtx`.
//!
//! Every service that needs to authorize against a space goes through here, so
//! membership and org-state derivation exist in exactly one place.

use std::str::FromStr;

use chrono::{DateTime, Utc};
use ma3_core::model::{
    BillingMode, OrgId, OrgRole, Plan, SpaceId, SpaceKind, SubscriptionStatus, UserId,
};
use ma3_core::policy::{SpaceCtx, can_read_space};
use ma3_core::quota::{SubscriptionView, org_state};
use ma3_store::repo::spaces::{self, SpaceRow};

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};

/// A space plus display data for responses.
#[derive(Debug, Clone)]
pub struct ResolvedSpace {
    pub ctx: SpaceCtx,
    /// `Commons`, `personal`, or the org name.
    pub display_name: String,
    /// `personal` or the org slug (the value accepted by the MCP `space` argument).
    pub handle: Option<String>,
    pub seats: Option<i32>,
}

fn parse<T: FromStr>(value: Option<&str>) -> Option<T> {
    value.and_then(|v| v.parse().ok())
}

/// Convert a store row into a policy context, deriving org state at `now`.
pub fn to_resolved(row: SpaceRow, now: DateTime<Utc>) -> AppResult<ResolvedSpace> {
    let kind = SpaceKind::from_str(&row.kind)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("bad space kind: {e}")))?;
    let org_state = if kind == SpaceKind::Org {
        let sub = match (
            parse::<Plan>(row.sub_plan.as_deref()),
            parse::<BillingMode>(row.sub_billing_mode.as_deref()),
            parse::<SubscriptionStatus>(row.sub_status.as_deref()),
        ) {
            (Some(plan), Some(billing_mode), Some(status)) => Some(SubscriptionView {
                plan,
                billing_mode,
                status,
                current_period_end: row.sub_current_period_end,
            }),
            _ => None,
        };
        Some(org_state(row.org_trial_ends_at, sub.as_ref(), now))
    } else {
        None
    };
    let (display_name, handle) = match kind {
        SpaceKind::Commons => ("Commons".to_owned(), None),
        SpaceKind::Personal => ("personal".to_owned(), Some("personal".to_owned())),
        SpaceKind::Org => (
            row.org_name
                .clone()
                .unwrap_or_else(|| "organization".to_owned()),
            row.org_slug.clone(),
        ),
    };
    Ok(ResolvedSpace {
        ctx: SpaceCtx {
            id: SpaceId::new(row.id),
            kind,
            owner_user: row.owner_user_id.map(UserId::new),
            owner_org: row.owner_org_id.map(OrgId::new),
            actor_role: parse::<OrgRole>(row.actor_role.as_deref()),
            org_state,
        },
        display_name,
        handle,
        seats: row.sub_seats,
    })
}

/// Spaces the actor can read right now (policy-filtered; honours API key restrictions).
/// Commons is omitted when disabled by config.
pub async fn readable_spaces(ctx: &AppCtx, who: &RequestActor) -> AppResult<Vec<ResolvedSpace>> {
    let now = ctx.clock.now();
    let rows = spaces::candidate_spaces_for_user(&ctx.pool, who.user_id()).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let resolved = to_resolved(row, now)?;
        if resolved.ctx.kind == SpaceKind::Commons && !ctx.config.commons_enabled {
            continue;
        }
        if can_read_space(&who.actor, &resolved.ctx) {
            out.push(resolved);
        }
    }
    Ok(out)
}

/// Load one space as seen by the actor. Returns `NotFound` if it does not exist
/// (callers still run `authorize()`).
pub async fn space(ctx: &AppCtx, who: &RequestActor, space_id: &str) -> AppResult<ResolvedSpace> {
    let row = spaces::space_for_user(&ctx.pool, space_id, who.user_id())
        .await?
        .ok_or(AppError::NotFound)?;
    to_resolved(row, ctx.clock.now())
}

/// Resolve the MCP/web `scope` + `space` arguments to a write target (architecture §5 step 2).
///
/// * `scope = commons` → Commons (must be enabled).
/// * `scope = private`, `space = None` → the personal space if it is the only
///   private space, otherwise `Validation` asking for `space`.
/// * `space = "personal"` or an org slug → that space.
pub async fn resolve_write_target(
    ctx: &AppCtx,
    who: &RequestActor,
    scope_commons: bool,
    space: Option<&str>,
) -> AppResult<ResolvedSpace> {
    let readable = readable_spaces(ctx, who).await?;
    if scope_commons {
        return readable
            .into_iter()
            .find(|s| s.ctx.kind == SpaceKind::Commons)
            .ok_or_else(|| AppError::InvalidState("Commons is not available".into()));
    }
    let private: Vec<ResolvedSpace> = readable
        .into_iter()
        .filter(|s| s.ctx.kind != SpaceKind::Commons)
        .collect();
    match space {
        Some(handle) => private
            .into_iter()
            .find(|s| s.handle.as_deref() == Some(handle))
            .ok_or(AppError::NotFound),
        None if private.len() == 1 => Ok(private.into_iter().next().expect("len checked")),
        None => Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new(
                "space",
                format!(
                    "you belong to several private spaces; pass space = one of: {}",
                    private
                        .iter()
                        .filter_map(|s| s.handle.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
        ])),
    }
}
