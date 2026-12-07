//! OAuth authorization-server use cases used by `ma3-web::oauth`.
//!
//! Protocol parsing stays in the web layer; this module owns grants, codes,
//! tokens and authentication.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Duration;
use ma3_store::repo::oauth::{self, GrantRow};
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::actor::{Credential, RequestActor};
use crate::context::AppCtx;
use crate::crypto::sha256_hex;
use crate::error::{AppError, AppResult};
use crate::ids::new_id;
use crate::spaces;

/// Access token lifetime.
pub const ACCESS_TOKEN_TTL_SECS: i64 = 3_600;
/// Refresh token lifetime.
pub const REFRESH_TOKEN_TTL_DAYS: i64 = 30;
/// Authorization code lifetime.
pub const CODE_TTL_MINUTES: i64 = 10;

/// The RFC 8707 resource identifier for this server's MCP endpoint.
pub fn mcp_resource(ctx: &AppCtx) -> String {
    format!(
        "{}/mcp",
        ctx.config.public_base_url.as_str().trim_end_matches('/')
    )
}

/// A freshly issued token pair.
#[derive(Debug, Clone)]
pub struct TokenSet {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub scope: String,
    pub resource: String,
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// PKCE S256 challenge for a verifier.
pub fn s256_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn invalid_grant(message: &str) -> AppError {
    AppError::InvalidState(format!("invalid_grant: {message}"))
}

fn invalid_target(message: &str) -> AppError {
    AppError::InvalidState(format!("invalid_target: {message}"))
}

/// Find a live grant for this user/client pair or create one.
pub async fn find_or_create_grant(
    ctx: &AppCtx,
    user_id: &str,
    client_id: &str,
    client_name: Option<&str>,
    scope: &str,
) -> AppResult<GrantRow> {
    if let Some(mut grant) =
        oauth::find_grant_for_user_client(&ctx.pool, user_id, client_id).await?
        && grant.revoked_at.is_none()
    {
        if grant.scope != scope {
            oauth::set_grant_scope(&ctx.pool, &grant.id, scope).await?;
            grant.scope = scope.to_owned();
        }
        return Ok(grant);
    }
    let default_space_id = spaces::default_credential_space_id(ctx, user_id).await?;
    Ok(oauth::insert_grant(
        &ctx.pool,
        &new_id("grant_"),
        user_id,
        client_id,
        client_name,
        scope,
        default_space_id.as_deref(),
        ctx.clock.now(),
    )
    .await?)
}

/// The default space already stored on a user's grant for this client, if any.
pub async fn grant_default_space(
    ctx: &AppCtx,
    user_id: &str,
    client_id: &str,
) -> AppResult<Option<String>> {
    Ok(
        oauth::find_grant_for_user_client(&ctx.pool, user_id, client_id)
            .await?
            .and_then(|grant| grant.default_space_id),
    )
}

/// Persist the default write space chosen on the consent page. When no choice
/// is supplied, keep the grant's current default or pick the org/personal
/// default for a new credential.
pub async fn set_grant_default_space(
    ctx: &AppCtx,
    user_id: &str,
    grant_id: &str,
    reference: Option<&str>,
) -> AppResult<()> {
    let space_id = match reference.map(str::trim).filter(|value| !value.is_empty()) {
        Some(reference) => spaces::resolve_writable_private_for_user(ctx, user_id, reference)
            .await?
            .ctx
            .id
            .to_string(),
        None => {
            let grant = oauth::find_grant(&ctx.pool, grant_id)
                .await?
                .ok_or(AppError::NotFound)?;
            match grant.default_space_id {
                Some(id) => id,
                None => spaces::default_credential_space_id(ctx, user_id)
                    .await?
                    .ok_or_else(|| {
                        AppError::Validation(vec![ma3_core::validate::FieldError::new(
                            "default_space",
                            "no writable private space is available",
                        )])
                    })?,
            }
        }
    };
    oauth::set_default_space(&ctx.pool, grant_id, &space_id).await?;
    Ok(())
}

/// Create a single-use authorization code, returning its plaintext.
pub async fn issue_code(
    ctx: &AppCtx,
    grant_id: &str,
    redirect_uri: &str,
    code_challenge: &str,
    resource: &str,
) -> AppResult<String> {
    let code = random_token();
    let now = ctx.clock.now();
    oauth::insert_code(
        &ctx.pool,
        &sha256_hex(&code),
        grant_id,
        redirect_uri,
        code_challenge,
        resource,
        now + Duration::minutes(CODE_TTL_MINUTES),
    )
    .await?;
    Ok(code)
}

async fn issue_tokens(
    ctx: &AppCtx,
    grant: &GrantRow,
    scope: &str,
    resource: &str,
) -> AppResult<TokenSet> {
    let now = ctx.clock.now();
    let access_token = random_token();
    let refresh_token = random_token();
    oauth::insert_token(
        &ctx.pool,
        &sha256_hex(&access_token),
        &grant.id,
        "access",
        resource,
        now + Duration::seconds(ACCESS_TOKEN_TTL_SECS),
        now,
    )
    .await?;
    oauth::insert_token(
        &ctx.pool,
        &sha256_hex(&refresh_token),
        &grant.id,
        "refresh",
        resource,
        now + Duration::days(REFRESH_TOKEN_TTL_DAYS),
        now,
    )
    .await?;
    oauth::touch_grant(&ctx.pool, &grant.id, now).await?;
    Ok(TokenSet {
        access_token,
        refresh_token,
        expires_in: ACCESS_TOKEN_TTL_SECS,
        scope: scope.to_owned(),
        resource: resource.to_owned(),
    })
}

/// Exchange an authorization code (PKCE verified, single use).
pub async fn exchange_authorization_code(
    ctx: &AppCtx,
    code: &str,
    redirect_uri: &str,
    client_id: &str,
    code_verifier: &str,
    resource: &str,
) -> AppResult<TokenSet> {
    let expected = mcp_resource(ctx);
    if resource != expected {
        return Err(invalid_target("resource does not match this server"));
    }
    let now = ctx.clock.now();
    let challenge = s256_challenge(code_verifier);
    let Some(code_row) = oauth::consume_code(
        &ctx.pool,
        &sha256_hex(code),
        redirect_uri,
        &challenge,
        resource,
        now,
    )
    .await?
    else {
        return Err(invalid_grant("invalid or already used authorization code"));
    };
    let Some(grant) = oauth::find_grant(&ctx.pool, &code_row.grant_id).await? else {
        return Err(invalid_grant("unknown grant"));
    };
    if grant.revoked_at.is_some() {
        return Err(invalid_grant("grant was revoked"));
    }
    if grant.client_id != client_id {
        return Err(invalid_grant(
            "client_id does not match the authorization code",
        ));
    }
    issue_tokens(ctx, &grant, &grant.scope, resource).await
}

/// Rotate a refresh token, detecting reuse.
pub async fn exchange_refresh_token(
    ctx: &AppCtx,
    refresh_token: &str,
    client_id: &str,
    resource: &str,
) -> AppResult<TokenSet> {
    let expected = mcp_resource(ctx);
    if resource != expected {
        return Err(invalid_target("resource does not match this server"));
    }
    let now = ctx.clock.now();
    let token_hash = sha256_hex(refresh_token);
    let Some(token) = oauth::find_token_with_grant(&ctx.pool, &token_hash).await? else {
        return Err(invalid_grant("unknown refresh token"));
    };
    if token.kind != "refresh" {
        return Err(invalid_grant("token is not a refresh token"));
    }
    if token.expires_at <= now {
        return Err(invalid_grant("refresh token expired"));
    }
    if token.rotated_at.is_some() {
        oauth::revoke_grant_by_id(&ctx.pool, &token.grant_id, now).await?;
        return Err(invalid_grant("refresh token reuse detected; grant revoked"));
    }
    if token.grant_revoked_at.is_some() {
        return Err(invalid_grant("grant was revoked"));
    }
    if token.client_id != client_id {
        return Err(invalid_grant("client_id does not match the refresh token"));
    }
    if !oauth::rotate_refresh(&ctx.pool, &token_hash, now).await? {
        oauth::revoke_grant_by_id(&ctx.pool, &token.grant_id, now).await?;
        return Err(invalid_grant("refresh token reuse detected; grant revoked"));
    }
    let Some(grant) = oauth::find_grant(&ctx.pool, &token.grant_id).await? else {
        return Err(invalid_grant("unknown grant"));
    };
    issue_tokens(ctx, &grant, &grant.scope, resource).await
}

/// Revoke one token (access or refresh).
pub async fn revoke_token(ctx: &AppCtx, token: &str) -> AppResult<()> {
    oauth::delete_token(&ctx.pool, &sha256_hex(token)).await?;
    Ok(())
}

/// Authenticate an OAuth access token.
pub async fn authenticate_oauth(ctx: &AppCtx, token: &str) -> AppResult<Option<RequestActor>> {
    let now = ctx.clock.now();
    let Some(row) = oauth::find_token_with_grant(&ctx.pool, &sha256_hex(token)).await? else {
        return Ok(None);
    };
    if row.kind != "access"
        || row.expires_at <= now
        || row.grant_revoked_at.is_some()
        || row.resource != mcp_resource(ctx)
    {
        return Ok(None);
    }
    let Some(user) = ma3_store::repo::users::find_by_id(&ctx.pool, &row.user_id).await? else {
        return Ok(None);
    };
    oauth::touch_grant(&ctx.pool, &row.grant_id, now).await?;
    let has_write = row
        .grant_scope
        .split_whitespace()
        .any(|token| matches!(token, "ma3" | "ma3:write"));
    let restriction = (!has_write).then_some(ma3_core::policy::Restriction {
        read_only: true,
        spaces: None,
    });
    let mut actor = super::build_actor(
        ctx,
        &user,
        Credential::OAuth {
            grant_id: row.grant_id,
        },
        restriction,
    );
    actor.default_space_id = row.grant_default_space_id;
    Ok(Some(actor))
}

/// Delete expired sessions, codes, tokens and rate counters.
pub async fn purge_auth_data(ctx: &AppCtx) -> anyhow::Result<()> {
    let now = ctx.clock.now();
    let sessions = ma3_store::repo::sessions::purge(&ctx.pool, now).await?;
    let oauth = oauth::purge_expired(&ctx.pool, now).await?;
    let rate = ma3_store::repo::rate::purge_expired(&ctx.pool).await?;
    tracing::info!(
        sessions,
        codes = oauth.codes,
        tokens = oauth.tokens,
        rate,
        "purged expired auth data"
    );
    Ok(())
}
