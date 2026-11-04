//! Local accounts for self-hosted deployments (argon2id).

use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use ma3_core::validate::{normalize_handle, validate_handle};
use ma3_store::repo::users;

use crate::context::{AppCtx, Mode};
use crate::error::{AppError, AppResult};
use crate::ids::new_id;

use super::{LoginOutcome, conflict_on_unique, ensure_personal_space, unavailable};

/// Hash a password with argon2id.
pub fn hash_password(password: &str) -> AppResult<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| unavailable(&format!("password hashing failed: {error}")))
}

/// Verify a password against a stored argon2id hash.
pub fn verify_password(password: &str, hash: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

/// Create a self-host local account. Returns the new user id.
///
/// Platform-admin status is not stored here: the binary prints the id so the
/// operator can add it to `MA3_ADMIN_USER_IDS`.
pub async fn create_local_user(
    ctx: &AppCtx,
    username: &str,
    password: &str,
    display_name: &str,
    is_admin: bool,
) -> AppResult<String> {
    if ctx.config.mode != Mode::SelfHost {
        return Err(AppError::Forbidden);
    }
    let _ = is_admin;

    let username = normalize_handle(username);
    validate_handle(&username).map_err(|error| AppError::Validation(vec![error]))?;
    if password.is_empty() {
        return Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new("password", "must not be empty"),
        ]));
    }
    if users::find_by_identity(&ctx.pool, "local", &username)
        .await?
        .is_some()
    {
        return Err(AppError::Conflict("username is already taken".into()));
    }

    let now = ctx.clock.now();
    let user_id = format!("user:local:{username}");
    let display_name = match display_name.trim() {
        "" => username.clone(),
        value => value.to_owned(),
    };

    users::insert(&ctx.pool, &user_id, &username, &display_name, None, now)
        .await
        .map_err(|error| conflict_on_unique(error, "username or handle is already taken"))?;
    users::insert_identity(&ctx.pool, "local", &username, &user_id, now).await?;
    let hash = hash_password(password)?;
    users::set_local_password(&ctx.pool, &user_id, &hash, now).await?;
    ensure_personal_space(&ctx.pool, &user_id, &new_id("sp_")).await?;

    Ok(user_id)
}

/// Verify a username/password pair and return the login outcome.
pub async fn verify_local_login(
    ctx: &AppCtx,
    username: &str,
    password: &str,
) -> AppResult<Option<LoginOutcome>> {
    let username = normalize_handle(username);
    let Some(user) = users::find_by_identity(&ctx.pool, "local", &username).await? else {
        return Ok(None);
    };
    let Some(hash) = users::local_password_hash(&ctx.pool, &user.id).await? else {
        return Ok(None);
    };
    if !verify_password(password, &hash) {
        return Ok(None);
    }
    ensure_personal_space(&ctx.pool, &user.id, &new_id("sp_")).await?;
    Ok(Some(LoginOutcome {
        needs_handle: user.handle.starts_with("u-"),
        user,
    }))
}
