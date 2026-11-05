//! Space resolution for services: turns store rows into policy `SpaceCtx`.
//!
//! Every service that needs to authorize against a space goes through here, so
//! membership and org-state derivation exist in exactly one place.

use std::str::FromStr;

use chrono::{DateTime, Utc};
use ma3_core::model::{
    BillingMode, OrgId, OrgRole, Plan, SpaceId, SpaceKind, SubscriptionStatus, UserId,
};
use ma3_core::policy::{Action, Actor, SpaceCtx, authorize, can_read_space};
use ma3_core::quota::{SubscriptionView, org_state};
use ma3_store::repo::spaces::{self, SpaceRow};
use ma3_store::repo::users;
use serde::{Deserialize, Serialize};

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

/// Where a resolved default write space came from (L1-18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DefaultSpaceSource {
    Credential,
    User,
    Fallback,
}

/// A default write target plus the level that produced it.
#[derive(Debug, Clone)]
pub struct DefaultWriteTarget {
    pub space: ResolvedSpace,
    pub source: DefaultSpaceSource,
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

async fn spaces_for_actor(ctx: &AppCtx, actor: &Actor) -> AppResult<Vec<ResolvedSpace>> {
    let now = ctx.clock.now();
    let rows = spaces::candidate_spaces_for_user(&ctx.pool, actor.user_id.as_str()).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let resolved = to_resolved(row, now)?;
        if resolved.ctx.kind == SpaceKind::Commons && !ctx.config.commons_enabled {
            continue;
        }
        if can_read_space(actor, &resolved.ctx) {
            out.push(resolved);
        }
    }
    Ok(out)
}

/// Spaces the actor can read right now (policy-filtered; honours API key restrictions).
/// Commons is omitted when disabled by config.
pub async fn readable_spaces(ctx: &AppCtx, who: &RequestActor) -> AppResult<Vec<ResolvedSpace>> {
    spaces_for_actor(ctx, &who.actor).await
}

/// Private spaces the actor may actually write to right now. Read-only
/// credentials, read-only orgs and spaces outside an API key's restriction are
/// excluded, so defaults pointing at them can be skipped.
pub async fn writable_private_spaces(
    ctx: &AppCtx,
    who: &RequestActor,
) -> AppResult<Vec<ResolvedSpace>> {
    // Read-only credentials still have a meaningful default (ma3_whoami shows
    // it; the write itself is then rejected by policy), so ignore only the
    // read_only flag here. Space restrictions and read-only orgs still apply.
    let mut relaxed = who.actor.clone();
    if let Some(restriction) = &mut relaxed.restriction {
        restriction.read_only = false;
    }
    Ok(spaces_for_actor(ctx, &relaxed)
        .await?
        .into_iter()
        .filter(|space| {
            space.ctx.kind != SpaceKind::Commons
                && authorize(&relaxed, Action::Write(&space.ctx)).is_ok()
        })
        .collect())
}

fn session_actor_for(user_id: &str, banned: bool) -> Actor {
    Actor {
        user_id: UserId::new(user_id.to_owned()),
        banned,
        is_platform_admin: false,
        restriction: None,
    }
}

/// Writable private spaces for a user acting through a browser session (used
/// when creating a credential without a `RequestActor`).
pub async fn writable_private_spaces_for_user(
    ctx: &AppCtx,
    user_id: &str,
) -> AppResult<Vec<ResolvedSpace>> {
    let user = users::find_by_id(&ctx.pool, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let actor = session_actor_for(&user.id, user.banned_at.is_some());
    Ok(spaces_for_actor(ctx, &actor)
        .await?
        .into_iter()
        .filter(|space| {
            space.ctx.kind != SpaceKind::Commons
                && authorize(&actor, Action::Write(&space.ctx)).is_ok()
        })
        .collect())
}

/// The default for a newly created credential: the first org when the user
/// belongs to one (and can write it), otherwise the personal space.
pub fn new_credential_default(spaces: &[ResolvedSpace]) -> Option<&ResolvedSpace> {
    spaces
        .iter()
        .find(|space| space.ctx.kind == SpaceKind::Org)
        .or_else(|| {
            spaces
                .iter()
                .find(|space| space.ctx.kind == SpaceKind::Personal)
        })
}

/// Default space id for a newly created key/grant (L1-18).
pub async fn default_credential_space_id(ctx: &AppCtx, user_id: &str) -> AppResult<Option<String>> {
    let spaces = writable_private_spaces_for_user(ctx, user_id).await?;
    Ok(new_credential_default(&spaces).map(|space| space.ctx.id.to_string()))
}

/// Resolve a handle or space id to a private space the user can write.
pub async fn resolve_writable_private_for_user(
    ctx: &AppCtx,
    user_id: &str,
    reference: &str,
) -> AppResult<ResolvedSpace> {
    let reference = reference.trim();
    let spaces = writable_private_spaces_for_user(ctx, user_id).await?;
    spaces
        .iter()
        .find(|space| {
            space.ctx.id.as_str() == reference || space.handle.as_deref() == Some(reference)
        })
        .cloned()
        .ok_or_else(|| {
            AppError::Validation(vec![ma3_core::validate::FieldError::new(
                "default_space",
                unavailable_private_spaces(&spaces),
            )])
        })
}

fn unavailable_private_spaces(spaces: &[ResolvedSpace]) -> String {
    let choices = spaces
        .iter()
        .filter_map(|space| space.handle.clone())
        .collect::<Vec<_>>()
        .join(", ");
    if choices.is_empty() {
        "no writable private space is available".to_owned()
    } else {
        format!("choose one of: {choices}")
    }
}

/// Resolve the default write target for a private write: credential default,
/// then user default, then fallback (L1-18). Invalid defaults are skipped.
pub async fn resolve_default_write_target(
    ctx: &AppCtx,
    who: &RequestActor,
) -> AppResult<DefaultWriteTarget> {
    let spaces = writable_private_spaces(ctx, who).await?;
    if let Some(id) = who.default_space_id.as_deref()
        && let Some(space) = spaces.iter().find(|space| space.ctx.id.as_str() == id)
    {
        return Ok(DefaultWriteTarget {
            space: space.clone(),
            source: DefaultSpaceSource::Credential,
        });
    }
    if let Some(id) = users::default_space_id(&ctx.pool, who.user_id()).await?
        && let Some(space) = spaces.iter().find(|space| space.ctx.id.as_str() == id)
    {
        return Ok(DefaultWriteTarget {
            space: space.clone(),
            source: DefaultSpaceSource::User,
        });
    }
    if spaces.len() == 1 {
        return Ok(DefaultWriteTarget {
            space: spaces.into_iter().next().expect("len checked"),
            source: DefaultSpaceSource::Fallback,
        });
    }
    Err(AppError::Validation(vec![
        ma3_core::validate::FieldError::new(
            "space",
            format!(
                "you belong to several private spaces; pass space = one of: {}",
                spaces
                    .iter()
                    .filter_map(|space| space.handle.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
    ]))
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
/// * `space = "personal"` or an org slug → that space (the policy layer still
///   decides whether it is writable).
/// * no `space` → credential default > user default > fallback (L1-18).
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
    match space {
        Some(handle) => readable
            .into_iter()
            .filter(|s| s.ctx.kind != SpaceKind::Commons)
            .find(|s| s.handle.as_deref() == Some(handle))
            .ok_or(AppError::NotFound),
        None => Ok(resolve_default_write_target(ctx, who).await?.space),
    }
}
