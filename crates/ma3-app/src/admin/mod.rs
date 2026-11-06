//! Platform-administrator use cases.
//!
//! Access is limited to `ctx.config.admin_user_ids`; everyone else sees a 404.
//! Platform administrators never gain read access to private spaces.

mod abuse;
mod dashboard;
mod flags;
mod orgs;
mod search_lab;
mod users;

pub use abuse::{AbuseScanReport, IP_SIGNAL_NOTE, run_for_admin as run_abuse_scan, scan_day};
pub use dashboard::{AdminDashboard, OrgStateCount, dashboard};
pub use flags::{AdminFlagAction, AdminFlagView, list_flags, resolve_flag};
pub use orgs::{
    AdminMember, AdminOrg, AdminOrgDetail, extend_trial, list_orgs, org_detail,
    set_manual_enterprise,
};
pub use search_lab::{
    JudgedQueryScore, JudgmentView, SearchEvaluation, SearchLabHit, SearchLabResult, SignalCounts,
    evaluation, judgments, knowledge_gaps, recent_queries, run as run_search, save_judgment,
};
pub use users::{AdminUser, ban_user, search_users, unban_user};
