//! Account use cases: signup/login, profile, keys, OAuth grants, sessions.

pub mod email;
pub mod grants;
pub mod keys;
pub mod local;
pub mod oauth;
pub mod sessions;
pub mod users;

pub use email::{pending_email, request_verification, verify_email};
pub use grants::{list_grants, revoke_grant};
pub use keys::{
    CreatedKey, authenticate_key, create_key, delete_key, key_expires_at, list_keys, reveal_key,
    update_key,
};
pub use local::{create_local_user, verify_local_login};
pub use oauth::authenticate_oauth;
pub use sessions::{
    CreatedSession, SESSION_COOKIE_NAME, SessionCookie, authenticate_session, create_session,
    revoke_session,
};
pub use users::{
    LoginOutcome, ProfileDetails, current_display_name, default_space_id, details, login_or_signup,
    on_joined_org, pending_default_space_notice, profile, set_default_space, set_display_name,
    set_locale,
};

use ma3_core::model::UserId;
use ma3_core::policy::{Actor, Restriction};
use ma3_store::repo::users::UserRow;

use crate::actor::{Credential, RequestActor};
use crate::context::AppCtx;
use crate::error::AppResult;

/// Build a `RequestActor` from a loaded user row.
pub fn build_actor(
    ctx: &AppCtx,
    user: &UserRow,
    credential: Credential,
    restriction: Option<Restriction>,
) -> RequestActor {
    RequestActor {
        actor: Actor {
            user_id: UserId::new(user.id.clone()),
            banned: user.banned_at.is_some(),
            is_platform_admin: ctx.config.is_platform_admin(&user.id),
            restriction,
        },
        credential,
        client: None,
        default_space_id: None,
    }
}

/// Whether a `sqlx` error is a unique-constraint violation.
pub(crate) fn is_unique_violation(error: &sqlx::Error) -> bool {
    matches!(
        error,
        sqlx::Error::Database(db) if db.code().as_deref() == Some("23505")
    )
}

/// Map an error to `AppResult`, turning unique violations into `Conflict`.
pub(crate) fn conflict_on_unique(error: sqlx::Error, message: &str) -> crate::error::AppError {
    if is_unique_violation(&error) {
        crate::error::AppError::Conflict(message.to_owned())
    } else {
        error.into()
    }
}

pub(crate) fn unavailable(message: &str) -> crate::error::AppError {
    crate::error::AppError::Internal(anyhow::anyhow!(message.to_owned()))
}

/// Ensure the user's personal space exists (idempotent).
pub(crate) async fn ensure_personal_space(
    pool: &sqlx::PgPool,
    user_id: &str,
    new_space_id: &str,
) -> AppResult<String> {
    Ok(ma3_store::repo::spaces::ensure_personal_space(pool, user_id, new_space_id).await?)
}
