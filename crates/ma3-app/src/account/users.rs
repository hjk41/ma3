//! Signup/login, handles and personal-space bootstrap.

use chrono::Duration;
use ma3_core::validate::{normalize_handle, validate_handle};
use ma3_store::repo::users::{self, UserRow};
use rand::Rng;

use crate::actor::Credential;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::ids::new_id;
use crate::ports::ExternalIdentity;
use crate::spaces;

use super::{build_actor, conflict_on_unique, ensure_personal_space};

/// Result of a successful login or signup.
#[derive(Debug, Clone)]
pub struct LoginOutcome {
    pub user: UserRow,
    /// True while the user still has the generated `u-…` handle.
    pub needs_handle: bool,
}

fn temp_handle() -> String {
    let mut rng = rand::thread_rng();
    format!("u-{:06x}", rng.gen_range(0..=0xff_ffff))
}

fn user_id_for(provider: &str, subject: &str) -> String {
    match provider {
        "authing" => format!("user:{subject}"),
        "local" => format!("user:local:{subject}"),
        _ => format!("user:oidc:{subject}"),
    }
}

/// Find or create the user behind an externally verified identity.
///
/// The first login creates `users` + `identities` and the personal space;
/// subsequent logins are idempotent.
pub async fn login_or_signup(ctx: &AppCtx, identity: ExternalIdentity) -> AppResult<LoginOutcome> {
    let provider = identity.provider.trim().to_ascii_lowercase();
    if !matches!(provider.as_str(), "authing" | "oidc" | "local") {
        return Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new("provider", "must be authing, oidc or local"),
        ]));
    }
    let subject = identity.subject.trim();
    if subject.is_empty() {
        return Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new("subject", "must not be empty"),
        ]));
    }
    let now = ctx.clock.now();

    if let Some(user) = users::find_by_identity(&ctx.pool, &provider, subject).await? {
        ensure_personal_space(&ctx.pool, &user.id, &new_id("sp_")).await?;
        return Ok(LoginOutcome {
            needs_handle: user.handle.starts_with("u-"),
            user,
        });
    }

    let user_id = user_id_for(&provider, subject);
    let display_name = identity
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| identity.email.clone())
        .unwrap_or_else(|| subject.to_owned());

    let mut last_error: Option<sqlx::Error> = None;
    for _ in 0..8 {
        let handle = temp_handle();
        match users::insert(
            &ctx.pool,
            &user_id,
            &handle,
            &display_name,
            identity.email.as_deref(),
            now,
        )
        .await
        {
            Ok(user) => {
                users::insert_identity(&ctx.pool, &provider, subject, &user.id, now).await?;
                ensure_personal_space(&ctx.pool, &user.id, &new_id("sp_")).await?;
                return Ok(LoginOutcome {
                    needs_handle: user.handle.starts_with("u-"),
                    user,
                });
            }
            Err(error) if super::is_unique_violation(&error) => {
                // Either another request created the same user id (fine), or the
                // random temporary handle collided (retry).
                if let Some(user) = users::find_by_id(&ctx.pool, &user_id).await? {
                    users::insert_identity(&ctx.pool, &provider, subject, &user.id, now).await?;
                    ensure_personal_space(&ctx.pool, &user.id, &new_id("sp_")).await?;
                    return Ok(LoginOutcome {
                        needs_handle: user.handle.starts_with("u-"),
                        user,
                    });
                }
                last_error = Some(error);
            }
            Err(error) => return Err(error.into()),
        }
    }

    Err(last_error
        .map(Into::into)
        .unwrap_or_else(|| super::unavailable("could not allocate a temporary handle")))
}

/// The user's current handle.
pub async fn current_handle(ctx: &AppCtx, user_id: &str) -> AppResult<String> {
    Ok(users::find_by_id(&ctx.pool, user_id)
        .await?
        .ok_or(AppError::NotFound)?
        .handle)
}

/// The user's public profile: handle and display name.
pub async fn profile(ctx: &AppCtx, user_id: &str) -> AppResult<(String, String)> {
    let user = users::find_by_id(&ctx.pool, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((user.handle, user.display_name))
}

/// The user's preferred locale (`users.locale`).
pub async fn current_locale(ctx: &AppCtx, user_id: &str) -> AppResult<String> {
    Ok(users::find_by_id(&ctx.pool, user_id)
        .await?
        .ok_or(AppError::NotFound)?
        .locale)
}

/// Change a user's handle.
///
/// Handles are unique case-insensitively. A user may change their handle at
/// most once every 30 days unless the current one is still temporary.
pub async fn set_handle(ctx: &AppCtx, user_id: &str, handle: &str) -> AppResult<()> {
    let now = ctx.clock.now();
    let user = users::find_by_id(&ctx.pool, user_id)
        .await?
        .ok_or(AppError::NotFound)?;

    let normalized = normalize_handle(handle);
    validate_handle(&normalized).map_err(|error| AppError::Validation(vec![error]))?;

    if normalized == user.handle {
        return Ok(());
    }

    let temporary = user.handle.starts_with("u-");
    if !temporary && let Some(changed_at) = user.handle_changed_at {
        let next_allowed = changed_at + Duration::days(30);
        if next_allowed > now {
            return Err(AppError::RateLimited {
                retry_after_secs: (next_allowed - now).num_seconds().max(1) as u64,
            });
        }
    }

    if let Some(existing) = users::find_by_handle(&ctx.pool, &normalized).await?
        && existing.id != user.id
    {
        return Err(AppError::Conflict("handle is already taken".into()));
    }

    users::set_handle(&ctx.pool, &user.id, &normalized, now)
        .await
        .map_err(|error| conflict_on_unique(error, "handle is already taken"))?;
    Ok(())
}

/// The user's default write space id (L1-18).
pub async fn default_space_id(ctx: &AppCtx, user_id: &str) -> AppResult<Option<String>> {
    Ok(users::default_space_id(&ctx.pool, user_id).await?)
}

/// Set the user's default write space. The target must be a private space the
/// user can write to; setting it clears any pending one-time notice.
pub async fn set_default_space(
    ctx: &AppCtx,
    user_id: &str,
    reference: &str,
) -> AppResult<spaces::ResolvedSpace> {
    let space = spaces::resolve_writable_private_for_user(ctx, user_id, reference).await?;
    users::set_default_space(&ctx.pool, user_id, Some(space.ctx.id.as_str()), false).await?;
    Ok(space)
}

/// Called when a user joins an organization (M3): point default writes at the
/// org space and queue the one-time notice.
pub async fn on_joined_org(ctx: &AppCtx, user_id: &str, org_space_id: &str) -> AppResult<()> {
    let user = users::find_by_id(&ctx.pool, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let who = build_actor(
        ctx,
        &user,
        Credential::Session {
            session_id: "org-join".to_owned(),
        },
        None,
    );
    let space = spaces::space(ctx, &who, org_space_id).await?;
    if space.ctx.kind != ma3_core::model::SpaceKind::Org || space.ctx.actor_role.is_none() {
        return Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new(
                "org_space_id",
                "must be an organization space the user belongs to",
            ),
        ]));
    }
    users::set_default_space(&ctx.pool, user_id, Some(org_space_id), true).await?;
    Ok(())
}

/// Consume the one-time "default writes changed" notice, returning the display
/// name of the new default space when it is pending.
pub async fn pending_default_space_notice(
    ctx: &AppCtx,
    user_id: &str,
) -> AppResult<Option<String>> {
    let Some(user) = users::find_by_id(&ctx.pool, user_id).await? else {
        return Ok(None);
    };
    if !user.default_space_notice_pending {
        return Ok(None);
    }
    let name = match user.default_space_id.as_deref() {
        Some(space_id) => ma3_store::repo::spaces::space_for_user(&ctx.pool, space_id, user_id)
            .await?
            .map(|row| spaces::to_resolved(row, ctx.clock.now()).map(|space| space.display_name))
            .transpose()?
            .unwrap_or_else(|| "your default space".to_owned()),
        None => "your default space".to_owned(),
    };
    users::clear_default_space_notice(&ctx.pool, user_id).await?;
    Ok(Some(name))
}

/// Profile fields shown on `/settings/profile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileDetails {
    pub handle: String,
    pub display_name: String,
    pub email: Option<String>,
    pub locale: String,
}

/// Load the profile fields for a user.
pub async fn details(ctx: &AppCtx, user_id: &str) -> AppResult<ProfileDetails> {
    let user = users::find_by_id(&ctx.pool, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(ProfileDetails {
        handle: user.handle,
        display_name: user.display_name,
        email: user.email,
        locale: user.locale,
    })
}

/// Change a user's display name.
pub async fn set_display_name(ctx: &AppCtx, user_id: &str, raw: &str) -> AppResult<String> {
    let display_name = raw.trim();
    if display_name.is_empty() {
        return Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new("display_name", "must not be empty"),
        ]));
    }
    if display_name.chars().count() > 100 {
        return Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new("display_name", "must be at most 100 characters"),
        ]));
    }
    if !users::set_display_name(&ctx.pool, user_id, display_name).await? {
        return Err(AppError::NotFound);
    }
    Ok(display_name.to_owned())
}

/// Change a user's interface language (`zh-CN` / `en-US`).
pub async fn set_locale(ctx: &AppCtx, user_id: &str, raw: &str) -> AppResult<()> {
    let locale = match raw.trim() {
        "zh-CN" | "zh" => "zh-CN",
        "en-US" | "en" => "en-US",
        _ => {
            return Err(AppError::Validation(vec![
                ma3_core::validate::FieldError::new("locale", "must be zh-CN or en-US"),
            ]));
        }
    };
    if !users::set_locale(&ctx.pool, user_id, locale).await? {
        return Err(AppError::NotFound);
    }
    Ok(())
}
