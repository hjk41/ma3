//! Signup/login, handles and personal-space bootstrap.

use chrono::Duration;
use ma3_core::validate::{normalize_handle, validate_handle};
use ma3_store::repo::users::{self, UserRow};
use rand::Rng;

use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::ids::new_id;
use crate::ports::ExternalIdentity;

use super::{conflict_on_unique, ensure_personal_space};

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
