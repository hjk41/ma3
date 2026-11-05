//! API keys: creation, listing, reveal, restriction and authentication.

use chrono::{DateTime, Utc};
use ma3_core::model::SpaceId;
use ma3_core::policy::Restriction;
use ma3_store::repo::credentials::{self, ApiKeyRow};
use rand::Rng;

use crate::actor::{Credential, RequestActor};
use crate::context::AppCtx;
use crate::crypto::{decrypt_secret, encrypt_secret, sha256_hex};
use crate::error::{AppError, AppResult};
use crate::ids::new_id;
use crate::spaces;

const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const KEY_PREFIX: &str = "ma3k_";
const KEY_RANDOM_CHARS: usize = 32;

/// A newly created key: the row plus the only time the plaintext is returned
/// automatically.
#[derive(Debug, Clone)]
pub struct CreatedKey {
    pub key: ApiKeyRow,
    pub plaintext: String,
}

fn random_token(chars: usize) -> String {
    let mut rng = rand::thread_rng();
    (0..chars)
        .map(|_| BASE62[rng.gen_range(0..BASE62.len())] as char)
        .collect()
}

/// A `ma3k_` + 32 base62-character secret.
pub fn generate_plaintext() -> String {
    format!("{KEY_PREFIX}{}", random_token(KEY_RANDOM_CHARS))
}

fn display_prefix(plaintext: &str) -> String {
    let visible: String = plaintext.chars().take(9).collect();
    format!("{visible}…")
}

fn require_session(who: &RequestActor) -> AppResult<()> {
    match who.credential {
        Credential::Session { .. } => Ok(()),
        _ => Err(AppError::Forbidden),
    }
}

fn secret_key(ctx: &AppCtx) -> AppResult<[u8; 32]> {
    ctx.config
        .secret_key
        .ok_or_else(|| super::unavailable("MA3_SECRET_KEY is not configured"))
}

async fn validate_space_ids(
    ctx: &AppCtx,
    who: &RequestActor,
    space_ids: &[String],
) -> AppResult<()> {
    let readable = spaces::readable_spaces(ctx, who).await?;
    let allowed: Vec<&str> = readable.iter().map(|space| space.ctx.id.as_str()).collect();
    let unknown: Vec<&String> = space_ids
        .iter()
        .filter(|id| !allowed.contains(&id.as_str()))
        .collect();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new(
                "space_ids",
                format!(
                    "not readable spaces: {}",
                    unknown
                        .iter()
                        .map(|id| id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
        ]))
    }
}

/// Create a key for the calling user. Only browser sessions may mint keys.
pub async fn create_key(
    ctx: &AppCtx,
    who: &RequestActor,
    name: &str,
    read_only: bool,
    space_ids: Option<Vec<String>>,
    default_space: Option<String>,
    expires_at: Option<DateTime<Utc>>,
) -> AppResult<CreatedKey> {
    require_session(who)?;
    if name.chars().count() > 200 {
        return Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new("name", "must be at most 200 characters"),
        ]));
    }
    if let Some(ids) = &space_ids {
        validate_space_ids(ctx, who, ids).await?;
    }
    let default_space_id = match default_space
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(reference) => Some(
            spaces::resolve_writable_private_for_user(ctx, who.user_id(), reference)
                .await?
                .ctx
                .id
                .to_string(),
        ),
        None => {
            let writable = spaces::writable_private_spaces(ctx, who).await?;
            spaces::new_credential_default(&writable).map(|space| space.ctx.id.to_string())
        }
    };

    let plaintext = generate_plaintext();
    let secret_hash = sha256_hex(&plaintext);
    let ciphertext =
        encrypt_secret(&secret_key(ctx)?, plaintext.as_bytes()).map_err(AppError::Internal)?;
    let now = ctx.clock.now();
    let key = credentials::insert(
        &ctx.pool,
        &new_id("key_"),
        who.user_id(),
        name.trim(),
        &display_prefix(&plaintext),
        &secret_hash,
        &ciphertext,
        read_only,
        default_space_id.as_deref(),
        space_ids.as_deref(),
        expires_at,
        now,
    )
    .await?;

    Ok(CreatedKey { key, plaintext })
}

/// Expiry of a key, if one is set.
pub async fn key_expires_at(ctx: &AppCtx, key_id: &str) -> AppResult<Option<DateTime<Utc>>> {
    Ok(credentials::find_by_id(&ctx.pool, key_id)
        .await?
        .and_then(|key| key.expires_at))
}

/// All keys belonging to a user.
pub async fn list_keys(ctx: &AppCtx, user_id: &str) -> AppResult<Vec<ApiKeyRow>> {
    Ok(credentials::list(&ctx.pool, user_id).await?)
}

/// Decrypt and return a key's plaintext. Session-only; records the reveal.
pub async fn reveal_key(ctx: &AppCtx, who: &RequestActor, key_id: &str) -> AppResult<String> {
    require_session(who)?;
    let key = credentials::find_by_id(&ctx.pool, key_id)
        .await?
        .filter(|key| key.user_id == who.user_id())
        .ok_or(AppError::NotFound)?;
    let ciphertext = credentials::ciphertext(&ctx.pool, &key.id)
        .await?
        .ok_or(AppError::NotFound)?;
    let plaintext = decrypt_secret(&secret_key(ctx)?, &ciphertext).map_err(AppError::Internal)?;
    let plaintext =
        String::from_utf8(plaintext).map_err(|error| AppError::Internal(error.into()))?;
    credentials::touch_revealed(&ctx.pool, &key.id, ctx.clock.now()).await?;
    Ok(plaintext)
}

/// Update a key's name, restriction and expiry. Session-only.
#[allow(clippy::too_many_arguments)]
pub async fn update_key(
    ctx: &AppCtx,
    who: &RequestActor,
    key_id: &str,
    name: &str,
    read_only: bool,
    space_ids: Option<Vec<String>>,
    default_space: Option<String>,
    expires_at: Option<DateTime<Utc>>,
) -> AppResult<ApiKeyRow> {
    require_session(who)?;
    if let Some(ids) = &space_ids {
        validate_space_ids(ctx, who, ids).await?;
    }
    let default_space_id = match default_space
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(reference) => Some(
            spaces::resolve_writable_private_for_user(ctx, who.user_id(), reference)
                .await?
                .ctx
                .id
                .to_string(),
        ),
        None => None,
    };
    credentials::update(
        &ctx.pool,
        key_id,
        who.user_id(),
        name.trim(),
        read_only,
        default_space_id.as_deref(),
        space_ids.as_deref(),
        expires_at,
    )
    .await?
    .ok_or(AppError::NotFound)
}

/// Hard-delete a key. Session-only.
pub async fn delete_key(ctx: &AppCtx, who: &RequestActor, key_id: &str) -> AppResult<()> {
    require_session(who)?;
    if credentials::delete(&ctx.pool, key_id, who.user_id()).await? {
        Ok(())
    } else {
        Err(AppError::NotFound)
    }
}

/// Authenticate a plaintext `ma3k_…` key.
pub async fn authenticate_key(ctx: &AppCtx, plaintext: &str) -> AppResult<Option<RequestActor>> {
    let now = ctx.clock.now();
    let Some(key) = credentials::find_by_hash(&ctx.pool, &sha256_hex(plaintext)).await? else {
        return Ok(None);
    };
    if key.expires_at.is_some_and(|expires| expires <= now) {
        return Ok(None);
    }
    let Some(user) = ma3_store::repo::users::find_by_id(&ctx.pool, &key.user_id).await? else {
        return Ok(None);
    };

    let restriction = if key.read_only || key.space_ids.is_some() {
        Some(Restriction {
            read_only: key.read_only,
            spaces: key
                .space_ids
                .clone()
                .map(|ids| ids.into_iter().map(SpaceId::new).collect()),
        })
    } else {
        None
    };

    let mut actor = super::build_actor(
        ctx,
        &user,
        Credential::ApiKey {
            key_id: key.id.clone(),
        },
        restriction,
    );
    actor.default_space_id = key.default_space_id.clone();
    credentials::touch_used(&ctx.pool, &key.id, now).await?;
    Ok(Some(actor))
}
