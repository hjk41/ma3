//! Billing use cases: checkout, portal, webhook reconciliation, seats, entitlement.
//!
//! Contract used by the organization use cases (`crate::org`). M3-C fills in
//! the bodies; callers must not depend on anything else in this module.

use crate::context::AppCtx;
use crate::error::AppResult;

/// Gate called before a user is added to an organization (invite acceptance).
///
/// Returns an error when the organization cannot take another member: it is
/// read-only, or it is on prepaid billing and every purchased seat is in use
/// (the caller shows the error and points the owner at a seat top-up).
pub async fn check_can_add_member(_ctx: &AppCtx, _org_id: &str) -> AppResult<()> {
    Ok(())
}

/// Hook called after membership changed (join, leave, removal).
///
/// For auto-renewing subscriptions this enqueues a `seat_sync` job so the
/// provider quantity follows the active member count (architecture §9.6).
pub async fn on_members_changed(_ctx: &AppCtx, _org_id: &str) -> AppResult<()> {
    Ok(())
}
