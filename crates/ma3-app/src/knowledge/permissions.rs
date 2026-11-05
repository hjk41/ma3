//! Per-record capabilities for the web record page.
//!
//! The web layer must not re-derive permission rules, so every button it shows
//! is backed by the same `authorize()` calls the action handlers use.

use ma3_core::policy::{Action, authorize};
use ma3_store::repo::flags;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::AppResult;

use super::common;

/// What the current viewer may do with one record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecordPermissions {
    pub is_author: bool,
    pub can_read: bool,
    pub can_attest: bool,
    pub can_flag: bool,
    pub can_delete: bool,
    pub can_hide: bool,
    pub can_publish: bool,
    pub can_edit: bool,
    pub can_share: bool,
    pub can_manage_org: bool,
}

/// Capabilities for `who` on `record_id`.
pub async fn permissions(
    ctx: &AppCtx,
    who: &RequestActor,
    record_id: &str,
) -> AppResult<RecordPermissions> {
    let loaded = common::load_record(ctx, who, record_id).await?;
    let has_open_flag = flags::has_open_flag(&ctx.pool, record_id).await?;
    let record = common::record_ctx(&loaded.record, &loaded.space, has_open_flag)?;
    let is_author = record.author.as_str() == who.user_id();
    let allowed = |action: Action<'_>| authorize(&who.actor, action).is_ok();

    Ok(RecordPermissions {
        is_author,
        can_read: allowed(Action::ReadRecord(&record)),
        can_attest: allowed(Action::Attest(&record)),
        can_flag: allowed(Action::Flag(&record)),
        can_delete: allowed(Action::Delete(&record)),
        can_hide: allowed(Action::Hide(&record)),
        can_publish: allowed(Action::Publish(&record)),
        can_edit: allowed(Action::EditPending(&record)),
        can_share: allowed(Action::Share(&record)),
        can_manage_org: allowed(Action::ManageOrg(&record.space)),
    })
}
