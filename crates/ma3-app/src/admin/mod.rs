//! Platform-administrator use cases.
//!
//! Access is limited to `ctx.config.admin_user_ids`; everyone else sees a 404.
//! Platform administrators never gain read access to private spaces.

mod abuse;
mod dashboard;
mod flags;
mod orgs;
mod search_lab;
mod search_lab_reports;
mod users;

pub use abuse::{AbuseScanReport, IP_SIGNAL_NOTE, run_for_admin as run_abuse_scan, scan_day};
pub use dashboard::{AdminDashboard, OrgStateCount, dashboard};
pub use flags::{AdminFlagAction, AdminFlagView, list_flags, resolve_flag};
pub use orgs::{
    AdminMember, AdminOrg, AdminOrgDetail, extend_trial, list_orgs, org_detail,
    set_manual_enterprise,
};
pub use search_lab::{
    CASE_CATEGORIES, CASE_EXPECTATIONS, CASE_INTENTS, CaseInput, CaseView, ChannelComparison,
    ExpectedChannel, ExpectedOutcome, ExpectedRecordInspection, LabelView, QueryComparison,
    QueryRankChange, SearchLabHit, SearchLabParams, SearchLabResult, SignalCounts, case_by_id,
    case_for_input, cases, compare_query, delete_label, ensure_commons_scope, evaluation,
    inspect_expected, inspect_expected_with_result, knowledge_gaps, recent_queries,
    run as run_search, run_with_config as run_search_with_config, save_case, save_judgment,
    save_judgment_for_input, save_label,
};
pub use search_lab_reports::{
    ISSUE_CATEGORIES, ISSUE_STATUSES, IssueInput, IssueRow, IssueView, ReportRow, StoredReport,
    compare_stored_reports, create_issue, current_dataset_fingerprint, dedupe_case_ids,
    issue_by_id, persist_report, public_record_ids, recent_issues, recent_reports,
    run_commons_experiment, stored_report, update_issue,
};
pub use users::{AdminUser, ban_user, search_users, unban_user};
