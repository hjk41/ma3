//! Browser sessions: creation, lookup and revocation.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, Utc};
use ma3_store::repo::sessions::{self, SessionRow};
use rand::RngCore;

use crate::actor::{Credential, RequestActor};
use crate::context::AppCtx;
use crate::crypto::sha256_hex;
use crate::error::AppResult;

/// Name of the browser cookie.
pub const SESSION_COOKIE_NAME: &str = "ma3_session";
/// Session lifetime (decision: 30 days).
pub const SESSION_TTL_DAYS: i64 = 30;

/// Plaintext material returned to the web layer after creating a session.
#[derive(Debug, Clone)]
pub struct CreatedSession {
    pub session_id: String,
    pub csrf_token: String,
    pub expires_at: DateTime<Utc>,
}

/// Opaque wrapper so callers can carry the raw cookie value.
#[derive(Debug, Clone)]
pub struct SessionCookie(pub String);

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Create a session for `user_id` and return the plaintext id.
pub async fn create_session(ctx: &AppCtx, user_id: &str) -> AppResult<CreatedSession> {
    let now = ctx.clock.now();
    let session_id = random_token();
    let csrf_token = random_token();
    let expires_at = now + Duration::days(SESSION_TTL_DAYS);
    sessions::insert(
        &ctx.pool,
        &sha256_hex(&session_id),
        user_id,
        &csrf_token,
        now,
        expires_at,
    )
    .await?;
    Ok(CreatedSession {
        session_id,
        csrf_token,
        expires_at,
    })
}

/// Load the live session row for a raw cookie value.
pub async fn load_session(ctx: &AppCtx, session_id: &str) -> AppResult<Option<SessionRow>> {
    Ok(sessions::find_valid(&ctx.pool, &sha256_hex(session_id), ctx.clock.now()).await?)
}

/// Authenticate a raw session cookie value.
pub async fn authenticate_session(
    ctx: &AppCtx,
    session_id: &str,
) -> AppResult<Option<RequestActor>> {
    let id_hash = sha256_hex(session_id);
    let Some(session) = sessions::find_valid(&ctx.pool, &id_hash, ctx.clock.now()).await? else {
        return Ok(None);
    };
    let Some(user) = ma3_store::repo::users::find_by_id(&ctx.pool, &session.user_id).await? else {
        return Ok(None);
    };
    Ok(Some(super::build_actor(
        ctx,
        &user,
        Credential::Session {
            session_id: id_hash,
        },
        None,
    )))
}

/// Revoke a session by raw cookie value.
pub async fn revoke_session(ctx: &AppCtx, session_id: &str) -> AppResult<bool> {
    Ok(sessions::revoke(&ctx.pool, &sha256_hex(session_id), ctx.clock.now()).await?)
}
