//! Platform-administrator pages (`/admin`).

mod dashboard;
mod feedback;
mod flags;
mod insights;
mod orgs;
mod search_lab;
mod users;

pub use dashboard::{DashboardQuery, dashboard_page, run_scan};
pub use feedback::{page as feedback_page, update as update_feedback};
pub use flags::{dismiss_flag, hide_flag, list_page as flags_page, restore_flag};
pub use insights::page as insights_page;
pub use orgs::{detail_page, list_page, save_manual, save_trial};
pub use search_lab::{
    compare, delete_label, evaluate, experiment, issue, judge, page as search_lab_page, save_case,
    save_label,
};
pub use users::{ban, list_page as users_page, unban};

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;

use crate::middleware::AuthContext;
use crate::pages::base::{is_session, page_base};

/// Admin pages answer 404 — not a login redirect — to anonymous and non-admin
/// callers, so the page's existence is not disclosed.
#[allow(clippy::result_large_err)]
pub(crate) async fn require_admin_page(
    ctx: &AppCtx,
    headers: &HeaderMap,
    lang: Option<&str>,
    auth: AuthContext,
) -> Result<RequestActor, Response> {
    match auth.0 {
        Some(actor) if is_session(&actor) && actor.actor.is_platform_admin => Ok(actor),
        other => {
            let base = page_base(ctx, headers, lang, other.as_ref()).await;
            Err(crate::pages::base::error_page(
                base,
                &AppError::NotFound,
                StatusCode::NOT_FOUND,
            ))
        }
    }
}
