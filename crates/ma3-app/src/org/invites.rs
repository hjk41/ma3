//! Organization invite use cases.

use chrono::{DateTime, Duration, Utc};
use ma3_core::model::{OrgRole, OrgState};
use ma3_core::policy::{Action, authorize};
use ma3_store::repo::orgs::{self, InviteRow};

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::crypto::sha256_hex;
use crate::error::{AppError, AppResult};
use crate::ids;
use crate::{account, billing};

use super::{OrgView, field, org_space_for, org_view, owner_org, role_from_str};

const MAX_INVITE_USES: i32 = 50;
const DEFAULT_INVITE_DAYS: i64 = 7;
const MAX_INVITE_DAYS: i64 = 30;

/// A freshly created invite: the plaintext token is returned exactly once.
#[derive(Debug, Clone)]
pub struct CreatedInvite {
    pub id: String,
    pub token: String,
    pub url: String,
    pub role: OrgRole,
    pub max_uses: i32,
    pub expires_at: Option<DateTime<Utc>>,
}

/// An invite as listed on the members page (no plaintext token stored).
#[derive(Debug, Clone)]
pub struct InviteView {
    pub id: String,
    pub role: OrgRole,
    pub max_uses: i32,
    pub uses: i32,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// Result of accepting an invite.
#[derive(Debug, Clone)]
pub struct AcceptResult {
    pub org: OrgView,
    /// `false` when the caller was already a member (no-op redirect).
    pub joined: bool,
}

/// Create an invite link. Owners only; rejected when the org is read-only.
pub async fn create_invite(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
    role: OrgRole,
    max_uses: i32,
    expires_in_days: Option<i64>,
) -> AppResult<CreatedInvite> {
    if !(1..=MAX_INVITE_USES).contains(&max_uses) {
        return Err(field("max_uses", "must be between 1 and 50"));
    }
    let days = expires_in_days.unwrap_or(DEFAULT_INVITE_DAYS);
    if !(1..=MAX_INVITE_DAYS).contains(&days) {
        return Err(field("expires_in_days", "must be between 1 and 30"));
    }
    let (org, space) = owner_org(ctx, who, slug).await?;
    authorize(&who.actor, Action::InviteMember(&space.ctx))?;

    let token = ids::random_hex(40);
    let now = ctx.clock.now();
    let expires_at = now + Duration::days(days);
    let invite = orgs::insert_invite(
        &ctx.pool,
        &ids::new_id("inv_"),
        &org.id,
        &sha256_hex(&token),
        role.as_str(),
        max_uses,
        Some(expires_at),
        who.user_id(),
        now,
    )
    .await?;
    let base = ctx.config.public_base_url.as_str().trim_end_matches('/');
    Ok(CreatedInvite {
        id: invite.id,
        url: format!("{base}/invite/{token}"),
        token,
        role,
        max_uses,
        expires_at: Some(expires_at),
    })
}

/// List an org's invites. Owners only.
pub async fn list_invites(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
) -> AppResult<Vec<InviteView>> {
    let (org, _) = owner_org(ctx, who, slug).await?;
    let mut out = Vec::new();
    for invite in orgs::list_invites(&ctx.pool, &org.id).await? {
        out.push(invite_view(invite)?);
    }
    Ok(out)
}

fn invite_view(invite: InviteRow) -> AppResult<InviteView> {
    Ok(InviteView {
        id: invite.id,
        role: role_from_str(&invite.role)?,
        max_uses: invite.max_uses,
        uses: invite.uses,
        expires_at: invite.expires_at,
        revoked_at: invite.revoked_at,
        created_at: invite.created_at,
    })
}

/// Revoke an invite. Owners only.
pub async fn revoke_invite(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
    invite_id: &str,
) -> AppResult<()> {
    let (org, _) = owner_org(ctx, who, slug).await?;
    if !orgs::revoke_invite(&ctx.pool, &org.id, invite_id, ctx.clock.now()).await? {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// Accept an invite. Already being a member is a no-op.
///
/// The use counter is consumed with a single conditional `UPDATE`, so two
/// concurrent accepts on the last remaining use produce exactly one member.
pub async fn accept_invite(
    ctx: &AppCtx,
    who: &RequestActor,
    token: &str,
) -> AppResult<AcceptResult> {
    let token = token.trim();
    if token.is_empty() {
        return Err(AppError::InvalidLink("invite token is empty".into()));
    }
    let Some(invite) = orgs::find_invite_by_hash(&ctx.pool, &sha256_hex(token)).await? else {
        return Err(AppError::InvalidLink(
            "invite is invalid, expired, revoked, or fully used".into(),
        ));
    };
    let now = ctx.clock.now();
    if invite.revoked_at.is_some()
        || invite.expires_at.is_some_and(|end| end <= now)
        || invite.uses >= invite.max_uses
    {
        return Err(AppError::InvalidLink(
            "invite is invalid, expired, revoked, or fully used".into(),
        ));
    }
    let org = orgs::find_by_id(&ctx.pool, &invite.org_id)
        .await?
        .filter(|org| org.deleted_at.is_none())
        .ok_or(AppError::NotFound)?;

    if orgs::member_role(&ctx.pool, &org.id, who.user_id())
        .await?
        .is_some()
    {
        let view = org_view(ctx, who, &org, None).await?;
        return Ok(AcceptResult {
            org: view,
            joined: false,
        });
    }

    let space = org_space_for(ctx, who, &org.id).await?;
    if space.ctx.org_state == Some(OrgState::ReadOnly) {
        return Err(AppError::OrgReadOnly);
    }
    billing::check_can_add_member(ctx, &org.id).await?;

    let Some(consumed) = orgs::consume_invite(&ctx.pool, &invite.id, now).await? else {
        return Err(AppError::InvalidLink(
            "invite is invalid, expired, revoked, or fully used".into(),
        ));
    };
    let role = role_from_str(&consumed.role)?;
    orgs::insert_member(&ctx.pool, &org.id, who.user_id(), role.as_str(), now).await?;
    account::users::on_joined_org(ctx, who.user_id(), space.ctx.id.as_str()).await?;
    billing::on_members_changed(ctx, &org.id).await?;

    let view = org_view(ctx, who, &org, Some(role)).await?;
    Ok(AcceptResult {
        org: view,
        joined: true,
    })
}

/// A public preview of an invite, shown before the visitor signs in / accepts.
#[derive(Debug, Clone)]
pub struct InvitePreview {
    pub org_name: String,
    pub org_slug: String,
    pub role: OrgRole,
}

/// Validate an invite token and return what the invite page needs to show.
pub async fn preview_invite(ctx: &AppCtx, token: &str) -> AppResult<InvitePreview> {
    let token = token.trim();
    let Some(invite) = orgs::find_invite_by_hash(&ctx.pool, &sha256_hex(token)).await? else {
        return Err(AppError::NotFound);
    };
    let now = ctx.clock.now();
    if invite.revoked_at.is_some()
        || invite.expires_at.is_some_and(|end| end <= now)
        || invite.uses >= invite.max_uses
    {
        return Err(AppError::NotFound);
    }
    let org = orgs::find_by_id(&ctx.pool, &invite.org_id)
        .await?
        .filter(|org| org.deleted_at.is_none())
        .ok_or(AppError::NotFound)?;
    Ok(InvitePreview {
        org_name: org.name,
        org_slug: org.slug,
        role: role_from_str(&invite.role)?,
    })
}
