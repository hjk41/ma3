//! OAuth grants shown on the "authorized applications" page.

use ma3_store::repo::oauth::{self, GrantRow};

use crate::context::AppCtx;
use crate::error::AppResult;

/// All grants for a user.
pub async fn list_grants(ctx: &AppCtx, user_id: &str) -> AppResult<Vec<GrantRow>> {
    Ok(oauth::list_grants(&ctx.pool, user_id).await?)
}

/// Revoke a grant and every token issued under it.
pub async fn revoke_grant(ctx: &AppCtx, user_id: &str, grant_id: &str) -> AppResult<bool> {
    Ok(oauth::revoke_grant(&ctx.pool, grant_id, user_id, ctx.clock.now()).await?)
}
