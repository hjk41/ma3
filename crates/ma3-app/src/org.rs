//! Organization use cases: orgs, members, invites, moderation and flags.
//!
//! All authorization goes through `ma3_core::policy`; the store layer only
//! persists rows.

mod invites;

pub use invites::{
    AcceptResult, CreatedInvite, InvitePreview, InviteView, accept_invite, create_invite,
    list_invites, preview_invite, revoke_invite,
};

use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use ma3_core::model::{OrgRole, OrgState, RecordId, RecordStatus, UserId};
use ma3_core::policy::{Action, RecordCtx, authorize};
use ma3_core::quota;
use ma3_core::validate::FieldError;
use ma3_store::repo::orgs::{self, MemberRow, OrgRow};
use ma3_store::repo::{flags, records, spaces as spaces_repo};
use regex::Regex;

use crate::actor::{Credential, RequestActor};
use crate::context::{AppCtx, Mode};
use crate::error::{AppError, AppResult};
use crate::ids;
use crate::spaces::{self, ResolvedSpace};
use crate::{account, billing};

const RESERVED_SLUGS: &[&str] = &[
    "new", "admin", "settings", "api", "mcp", "www", "ma3", "commons", "personal",
];

static SLUG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{1,38}$").expect("valid slug regex"));

/// An organization plus the caller's live view of it.
#[derive(Debug, Clone)]
pub struct OrgView {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub state: OrgState,
    pub role: Option<OrgRole>,
    pub space_id: String,
    pub trial_ends_at: Option<DateTime<Utc>>,
    pub seats: Option<i32>,
    pub records: i64,
}

/// An org shown in navigation.
#[derive(Debug, Clone)]
pub struct OrgNav {
    pub slug: String,
    pub name: String,
}

/// A member row for the members page.
#[derive(Debug, Clone)]
pub struct MemberView {
    pub user_id: String,
    pub public_id: String,
    pub display_name: String,
    pub role: OrgRole,
    pub joined_at: DateTime<Utc>,
    pub records: i64,
}

/// An open flag routed to the organization owner.
#[derive(Debug, Clone)]
pub struct OrgFlagView {
    pub id: String,
    pub record_id: String,
    pub record_title: String,
    pub record_status: String,
    pub reporter: String,
    pub reporter_public_id: String,
    pub reason: String,
    pub note: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// A record on the org overview page.
#[derive(Debug, Clone)]
pub struct OrgRecordItem {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub author: String,
    pub created_at: DateTime<Utc>,
}

/// How an owner resolves an org-space flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagResolution {
    Hide,
    Dismiss,
}

impl FlagResolution {
    fn flag_status(self) -> &'static str {
        match self {
            FlagResolution::Hide => "upheld",
            FlagResolution::Dismiss => "dismissed",
        }
    }
}

fn field(field: &'static str, message: impl Into<String>) -> AppError {
    AppError::Validation(vec![FieldError::new(field, message)])
}

fn require_session(who: &RequestActor) -> AppResult<()> {
    match who.credential {
        Credential::Session { .. } => Ok(()),
        _ => Err(AppError::Forbidden),
    }
}

fn validate_name(name: &str) -> AppResult<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(field("name", "must not be empty"));
    }
    if name.chars().count() > 200 {
        return Err(field("name", "must be at most 200 characters"));
    }
    Ok(name.to_owned())
}

fn validate_slug(slug: &str) -> AppResult<String> {
    let slug = slug.trim().to_ascii_lowercase();
    if !SLUG_RE.is_match(&slug) {
        return Err(field(
            "slug",
            "must be 2–39 lowercase letters, digits or hyphens and start with a letter or digit",
        ));
    }
    if RESERVED_SLUGS.contains(&slug.as_str()) {
        return Err(field("slug", "is reserved"));
    }
    Ok(slug)
}

fn role_from_str(role: &str) -> AppResult<OrgRole> {
    role.parse::<OrgRole>()
        .map_err(|_| field("role", "must be owner or member"))
}

async fn live_org(ctx: &AppCtx, slug: &str) -> AppResult<OrgRow> {
    orgs::find_by_slug(&ctx.pool, slug.trim())
        .await?
        .ok_or(AppError::NotFound)
}

fn resolved_org_space(
    row: ma3_store::repo::spaces::SpaceRow,
    now: DateTime<Utc>,
) -> AppResult<ResolvedSpace> {
    spaces::to_resolved(row, now)
}

async fn org_space_for(ctx: &AppCtx, who: &RequestActor, org_id: &str) -> AppResult<ResolvedSpace> {
    let space_id = orgs::space_id(&ctx.pool, org_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let row = spaces_repo::space_for_user(&ctx.pool, &space_id, who.user_id())
        .await?
        .ok_or(AppError::NotFound)?;
    resolved_org_space(row, ctx.clock.now())
}

async fn org_view(
    ctx: &AppCtx,
    who: &RequestActor,
    org: &OrgRow,
    role: Option<OrgRole>,
) -> AppResult<OrgView> {
    let space = org_space_for(ctx, who, &org.id).await?;
    let records = records::count_in_space(&ctx.pool, space.ctx.id.as_str()).await?;
    Ok(OrgView {
        id: org.id.clone(),
        slug: org.slug.clone(),
        name: org.name.clone(),
        state: space.ctx.org_state.unwrap_or(OrgState::ReadOnly),
        role: role.or(space.ctx.actor_role),
        space_id: space.ctx.id.to_string(),
        trial_ends_at: org.trial_ends_at,
        seats: space.seats,
        records,
    })
}

/// Create an organization. Browser sessions only.
///
/// Creates the org, its space, the owner membership and the audit row in one
/// transaction, then points the creator's default write space at the org.
pub async fn create_org(
    ctx: &AppCtx,
    who: &RequestActor,
    name: &str,
    slug: &str,
) -> AppResult<OrgView> {
    require_session(who)?;
    let name = validate_name(name)?;
    let slug = validate_slug(slug)?;
    if ctx.config.mode == Mode::SelfHost && orgs::count_live(&ctx.pool).await? > 0 {
        return Err(AppError::Conflict(
            "self-hosted mode supports a single organization".into(),
        ));
    }

    let now = ctx.clock.now();
    let org_id = ids::new_id("org_");
    let space_id = ids::new_id("sp_");
    let org = orgs::create(
        &ctx.pool,
        &orgs::NewOrg {
            id: &org_id,
            space_id: &space_id,
            slug: &slug,
            name: &name,
            created_by: who.user_id(),
            trial_ends_at: quota::trial_ends_at(now),
            now,
        },
    )
    .await
    .map_err(|error| {
        if matches!(&error, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505")) {
            AppError::Conflict("slug is already taken".into())
        } else {
            error.into()
        }
    })?;

    account::users::on_joined_org(ctx, who.user_id(), &space_id).await?;
    org_view(ctx, who, &org, Some(OrgRole::Owner)).await
}

/// Orgs shown in the navigation, in creation order.
pub async fn nav_orgs(ctx: &AppCtx, user_id: &str) -> AppResult<Vec<OrgNav>> {
    Ok(orgs::list_for_user(&ctx.pool, user_id)
        .await?
        .into_iter()
        .map(|org| OrgNav {
            slug: org.slug,
            name: org.name,
        })
        .collect())
}

/// Load an org the caller is a member of. Non-members get `NotFound`.
pub async fn get_org(ctx: &AppCtx, who: &RequestActor, slug: &str) -> AppResult<OrgView> {
    let org = live_org(ctx, slug).await?;
    let Some(role) = orgs::member_role(&ctx.pool, &org.id, who.user_id()).await? else {
        return Err(AppError::NotFound);
    };
    org_view(ctx, who, &org, Some(role_from_str(&role)?)).await
}

/// Recent records in the org space, visible to the caller.
pub async fn recent_records(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
) -> AppResult<Vec<OrgRecordItem>> {
    let org_view = get_org(ctx, who, slug).await?;
    Ok(
        orgs::recent_records(&ctx.pool, &org_view.space_id, who.user_id(), 20)
            .await?
            .into_iter()
            .map(|row| OrgRecordItem {
                id: row.id,
                title: row.title,
                summary: row.summary,
                status: row.status,
                author: row.author,
                created_at: row.created_at,
            })
            .collect(),
    )
}

async fn owner_org(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
) -> AppResult<(OrgRow, ResolvedSpace)> {
    let org = live_org(ctx, slug).await?;
    let space = org_space_for(ctx, who, &org.id).await?;
    authorize(&who.actor, Action::ManageOrg(&space.ctx))?;
    Ok((org, space))
}

async fn member_org(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
) -> AppResult<(OrgRow, ResolvedSpace)> {
    let org = live_org(ctx, slug).await?;
    let space = org_space_for(ctx, who, &org.id).await?;
    if space.ctx.actor_role.is_none() {
        return Err(AppError::NotFound);
    }
    Ok((org, space))
}

/// Members of the org. Any member may view the list.
pub async fn list_members(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
) -> AppResult<Vec<MemberView>> {
    let (org, _) = member_org(ctx, who, slug).await?;
    let mut out = Vec::new();
    for MemberRow {
        user_id,
        public_id,
        display_name,
        role,
        joined_at,
        records,
    } in orgs::list_members(&ctx.pool, &org.id).await?
    {
        out.push(MemberView {
            user_id,
            public_id,
            display_name,
            role: role_from_str(&role)?,
            joined_at,
            records,
        });
    }
    Ok(out)
}

/// Change a member's role. The last owner cannot be demoted.
pub async fn change_role(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
    user_id: &str,
    role: OrgRole,
) -> AppResult<()> {
    let (org, _) = owner_org(ctx, who, slug).await?;
    let Some(current) = orgs::member_role(&ctx.pool, &org.id, user_id).await? else {
        return Err(AppError::NotFound);
    };
    if current == OrgRole::Owner.as_str()
        && role != OrgRole::Owner
        && orgs::owner_count(&ctx.pool, &org.id).await? <= 1
    {
        return Err(AppError::Conflict(
            "an organization must keep at least one owner; promote another member first".into(),
        ));
    }
    if !orgs::set_role(&ctx.pool, &org.id, user_id, role.as_str()).await? {
        return Err(AppError::NotFound);
    }
    billing::on_members_changed(ctx, &org.id).await?;
    Ok(())
}

/// Remove a member. The last owner cannot be removed.
pub async fn remove_member(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
    user_id: &str,
) -> AppResult<()> {
    let (org, _) = owner_org(ctx, who, slug).await?;
    let Some(current) = orgs::member_role(&ctx.pool, &org.id, user_id).await? else {
        return Err(AppError::NotFound);
    };
    if current == OrgRole::Owner.as_str() && orgs::owner_count(&ctx.pool, &org.id).await? <= 1 {
        return Err(AppError::Conflict(
            "an organization must keep at least one owner; promote another member first".into(),
        ));
    }
    if !orgs::remove_member(&ctx.pool, &org.id, user_id).await? {
        return Err(AppError::NotFound);
    }
    billing::on_members_changed(ctx, &org.id).await?;
    Ok(())
}

/// Leave an org. The last owner cannot leave.
pub async fn leave_org(ctx: &AppCtx, who: &RequestActor, slug: &str) -> AppResult<()> {
    let (org, space) = member_org(ctx, who, slug).await?;
    if space.ctx.actor_role == Some(OrgRole::Owner)
        && orgs::owner_count(&ctx.pool, &org.id).await? <= 1
    {
        return Err(AppError::Conflict(
            "an organization must keep at least one owner; promote another member first".into(),
        ));
    }
    if !orgs::remove_member(&ctx.pool, &org.id, who.user_id()).await? {
        return Err(AppError::NotFound);
    }
    billing::on_members_changed(ctx, &org.id).await?;
    Ok(())
}

/// Rename an org. The slug is immutable in 2.0.
pub async fn rename_org(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
    name: &str,
) -> AppResult<OrgView> {
    let (org, _) = owner_org(ctx, who, slug).await?;
    let name = validate_name(name)?;
    if !orgs::rename(&ctx.pool, &org.id, &name).await? {
        return Err(AppError::NotFound);
    }
    let role = orgs::member_role(&ctx.pool, &org.id, who.user_id()).await?;
    org_view(
        ctx,
        who,
        &org,
        role.as_deref().map(role_from_str).transpose()?,
    )
    .await
}

/// Open flags on records in this org's space. Owners only.
pub async fn list_org_flags(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
) -> AppResult<Vec<OrgFlagView>> {
    let (org, _) = owner_org(ctx, who, slug).await?;
    Ok(flags::list_open_for_org(&ctx.pool, &org.id)
        .await?
        .into_iter()
        .map(|row| OrgFlagView {
            id: row.id,
            record_id: row.record_id,
            record_title: row.record_title,
            record_status: row.record_status,
            reporter: row.reporter,
            reporter_public_id: row.reporter_public_id,
            reason: row.reason,
            note: row.note,
            created_at: row.created_at,
        })
        .collect())
}

/// Resolve an org-space flag by hiding the record or dismissing the report.
pub async fn resolve_flag(
    ctx: &AppCtx,
    who: &RequestActor,
    slug: &str,
    flag_id: &str,
    resolution: FlagResolution,
) -> AppResult<()> {
    let (org, _) = owner_org(ctx, who, slug).await?;
    let Some(flag) = flags::find_open_for_org(&ctx.pool, &org.id, flag_id).await? else {
        return Err(AppError::NotFound);
    };
    if resolution == FlagResolution::Hide {
        hide_record(ctx, who, &flag.record_id, flag.note.as_deref()).await?;
    }
    if !flags::resolve_for_org(
        &ctx.pool,
        &org.id,
        flag_id,
        resolution.flag_status(),
        who.user_id(),
        ctx.clock.now(),
    )
    .await?
    {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// Hide a record in an org space (organization owner moderation).
pub async fn hide_record(
    ctx: &AppCtx,
    who: &RequestActor,
    record_id: &str,
    reason: Option<&str>,
) -> AppResult<()> {
    let record = records::get(&ctx.pool, record_id)
        .await?
        .ok_or(AppError::NotFound)?;
    // Hiding stays available in read-only orgs (moderation never waits for payment).
    let space = spaces::space(ctx, who, &record.space_id).await?;
    let status = record
        .status
        .parse::<RecordStatus>()
        .map_err(|error| AppError::Internal(anyhow::anyhow!("bad record status: {error}")))?;
    let record_ctx = RecordCtx {
        id: RecordId::new(record.id.clone()),
        space: space.ctx.clone(),
        author: UserId::new(record.author_id.clone()),
        status,
        has_open_flag: true,
    };
    authorize(&who.actor, Action::Hide(&record_ctx))?;
    let reason = reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .unwrap_or("hidden by organization owner");
    if !records::hide(&ctx.pool, record_id, Some(reason), ctx.clock.now()).await? {
        return Err(AppError::InvalidState(
            "record is no longer published".into(),
        ));
    }
    Ok(())
}
