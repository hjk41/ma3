//! Platform user administration (`/admin/users`).

use chrono::{DateTime, NaiveDate, Utc};
use ma3_core::validate::FieldError;
use ma3_store::repo::{abuse_signals, users};
use serde_json::json;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};

use super::orgs::require_admin;

/// One user row with the columns required by `/admin/users`.
#[derive(Debug, Clone)]
pub struct AdminUser {
    pub id: String,
    pub public_id: String,
    pub display_name: String,
    pub email: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_active_at: DateTime<Utc>,
    pub records: i64,
    pub reputation: i64,
    pub banned_at: Option<DateTime<Utc>>,
    pub signal_count: i64,
    pub signal_kinds: Vec<String>,
    pub latest_signal_day: Option<NaiveDate>,
}

fn to_user(row: users::AdminUserRow) -> AdminUser {
    AdminUser {
        id: row.id,
        public_id: row.public_id,
        display_name: row.display_name,
        email: row.email,
        created_at: row.created_at,
        last_active_at: row.last_active_at,
        records: row.records,
        reputation: row.reputation,
        banned_at: row.banned_at,
        signal_count: 0,
        signal_kinds: Vec::new(),
        latest_signal_day: None,
    }
}

/// Search users by display name, email, internal id or public id, with their
/// abuse-signal badges.
pub async fn search_users(
    ctx: &AppCtx,
    actor: &RequestActor,
    query: &str,
) -> AppResult<Vec<AdminUser>> {
    require_admin(ctx, actor)?;
    let rows = users::admin_search(&ctx.pool, query).await?;
    let ids: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
    let summaries = abuse_signals::summaries(&ctx.pool, &ids).await?;
    let mut by_user: std::collections::HashMap<String, abuse_signals::UserSignalSummary> =
        summaries
            .into_iter()
            .map(|summary| (summary.user_id.clone(), summary))
            .collect();
    Ok(rows
        .into_iter()
        .map(|row| {
            let summary = by_user.remove(&row.id);
            let mut user = to_user(row);
            if let Some(summary) = summary {
                user.signal_count = summary.count;
                user.signal_kinds = summary.kinds;
                user.latest_signal_day = summary.latest_day;
            }
            user
        })
        .collect())
}

/// Ban a user. Browser authentication still succeeds so they can see the
/// suspension notice; policy denies every MCP call and write.
pub async fn ban_user(
    ctx: &AppCtx,
    actor: &RequestActor,
    user_id: &str,
    reason: &str,
) -> AppResult<()> {
    require_admin(ctx, actor)?;
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(AppError::Validation(vec![FieldError::new(
            "reason",
            "must not be empty",
        )]));
    }
    let before = users::admin_find(&ctx.pool, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let now = ctx.clock.now();
    if !users::set_banned(&ctx.pool, user_id, Some(now)).await? {
        return Err(AppError::NotFound);
    }
    ma3_store::repo::orgs::audit(
        &ctx.pool,
        actor.user_id(),
        "user.ban",
        user_id,
        &json!({
            "before": {"banned_at": before.banned_at},
            "after": {"banned_at": now, "reason": reason},
        }),
        now,
    )
    .await?;
    Ok(())
}

/// Lift a ban.
pub async fn unban_user(ctx: &AppCtx, actor: &RequestActor, user_id: &str) -> AppResult<()> {
    require_admin(ctx, actor)?;
    let before = users::admin_find(&ctx.pool, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let now = ctx.clock.now();
    if !users::set_banned(&ctx.pool, user_id, None).await? {
        return Err(AppError::NotFound);
    }
    ma3_store::repo::orgs::audit(
        &ctx.pool,
        actor.user_id(),
        "user.unban",
        user_id,
        &json!({
            "before": {"banned_at": before.banned_at},
            "after": {"banned_at": null},
        }),
        now,
    )
    .await?;
    Ok(())
}
