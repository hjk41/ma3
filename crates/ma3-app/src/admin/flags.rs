//! Commons moderation queue (`/admin/flags`).
//!
//! Private-space flags belong to organization owners and never appear here.

use chrono::{DateTime, Utc};
use ma3_store::repo::{flags, records};
use serde_json::json;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};

use super::orgs::require_admin;

/// One Commons flag shown to a platform administrator.
#[derive(Debug, Clone)]
pub struct AdminFlagView {
    pub id: String,
    pub record_id: String,
    pub record_title: String,
    pub record_status: String,
    pub hidden_reason: Option<String>,
    pub reporter: String,
    pub reporter_public_id: String,
    pub reason: String,
    pub note: Option<String>,
    pub flag_status: String,
    pub created_at: DateTime<Utc>,
}

/// The action an administrator takes on one Commons flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminFlagAction {
    /// Hide the record and uphold the report.
    Hide,
    /// Reject the report.
    Dismiss,
    /// Publish a hidden record again.
    Restore,
}

impl AdminFlagAction {
    fn audit_action(self) -> &'static str {
        match self {
            AdminFlagAction::Hide => "flag.hide",
            AdminFlagAction::Dismiss => "flag.dismiss",
            AdminFlagAction::Restore => "flag.restore",
        }
    }
}

/// Commons flags, open first.
pub async fn list_flags(ctx: &AppCtx, actor: &RequestActor) -> AppResult<Vec<AdminFlagView>> {
    require_admin(ctx, actor)?;
    Ok(flags::list_commons(&ctx.pool)
        .await?
        .into_iter()
        .map(|row| AdminFlagView {
            id: row.id,
            record_id: row.record_id,
            record_title: row.record_title,
            record_status: row.record_status,
            hidden_reason: row.hidden_reason,
            reporter: row.reporter,
            reporter_public_id: row.reporter_public_id,
            reason: row.reason,
            note: row.note,
            flag_status: row.flag_status,
            created_at: row.created_at,
        })
        .collect())
}

/// Apply an action to one Commons flag.
///
/// Every outcome is written to `admin_audit` with the before/after state.
pub async fn resolve_flag(
    ctx: &AppCtx,
    actor: &RequestActor,
    flag_id: &str,
    action: AdminFlagAction,
    reason: Option<&str>,
) -> AppResult<()> {
    require_admin(ctx, actor)?;
    let flag = flags::find_commons(&ctx.pool, flag_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let now = ctx.clock.now();
    let before = json!({
        "record_status": flag.record_status,
        "flag_status": flag.flag_status,
    });

    let (record_status, flag_status) = match action {
        AdminFlagAction::Hide => {
            if flag.record_status != "published" {
                return Err(AppError::InvalidState(
                    "record is no longer published".into(),
                ));
            }
            let reason = reason
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .or(flag.note.as_deref())
                .unwrap_or("hidden by platform administrator");
            if !records::hide(&ctx.pool, &flag.record_id, Some(reason), now).await? {
                return Err(AppError::InvalidState(
                    "record is no longer published".into(),
                ));
            }
            let _ =
                flags::resolve_commons(&ctx.pool, flag_id, "upheld", actor.user_id(), now).await?;
            ("hidden", "upheld")
        }
        AdminFlagAction::Dismiss => {
            if flag.flag_status != "open" {
                return Err(AppError::InvalidState("flag is already resolved".into()));
            }
            if !flags::resolve_commons(&ctx.pool, flag_id, "dismissed", actor.user_id(), now)
                .await?
            {
                return Err(AppError::NotFound);
            }
            ("published", "dismissed")
        }
        AdminFlagAction::Restore => {
            if flag.record_status != "hidden" {
                return Err(AppError::InvalidState("record is not hidden".into()));
            }
            if !records::restore(&ctx.pool, &flag.record_id, now).await? {
                return Err(AppError::InvalidState("record is not hidden".into()));
            }
            ("published", flag.flag_status.as_str())
        }
    };

    let after = json!({
        "record_status": record_status,
        "flag_status": flag_status,
        "reason": reason,
    });
    ma3_store::repo::orgs::audit(
        &ctx.pool,
        actor.user_id(),
        action.audit_action(),
        flag_id,
        &json!({"before": before, "after": after}),
        now,
    )
    .await?;
    Ok(())
}
