//! `/admin` operations dashboard.

use askama::Template;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use ma3_app::admin;
use ma3_app::context::AppCtx;

use serde::Deserialize;

use crate::middleware::AuthContext;
use crate::pages::base::PageBase;

use super::require_admin_page;

#[derive(Debug, Deserialize, Default)]
pub struct DashboardQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub scan: Option<String>,
}

#[derive(Debug, Clone)]
struct DayView {
    day: String,
    writes: i64,
    searches: i64,
}

#[derive(Debug, Clone)]
struct RecordCountView {
    kind: String,
    status: String,
    count: i64,
}

#[derive(Debug, Clone)]
struct JobView {
    kind: String,
    pending: i64,
    dead: i64,
}

#[derive(Debug, Clone)]
struct StateCountView {
    label: String,
    count: i64,
}

#[derive(Template)]
#[template(path = "admin_dashboard.html")]
struct DashboardPage {
    base: PageBase,
    users_total: i64,
    users_new_7d: i64,
    users_active_search_7d: i64,
    users_active_write_7d: i64,
    daily: Vec<DayView>,
    records: Vec<RecordCountView>,
    jobs: Vec<JobView>,
    embedding_pending: i64,
    embedding_oldest: String,
    webhook_received: i64,
    webhook_errored: i64,
    states: Vec<StateCountView>,
    scan_note: String,
    scanned: bool,
}

fn age_label(seconds: Option<i64>) -> String {
    match seconds {
        None => "—".to_owned(),
        Some(seconds) => {
            let hours = seconds / 3_600;
            let minutes = (seconds % 3_600) / 60;
            if hours > 0 {
                format!("{hours}h {minutes}m")
            } else if minutes > 0 {
                format!("{minutes}m")
            } else {
                format!("{seconds}s")
            }
        }
    }
}

/// `GET /admin`.
pub async fn dashboard_page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<DashboardQuery>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, query.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let dashboard = match admin::dashboard(&ctx, &actor).await {
        Ok(dashboard) => dashboard,
        Err(error) => {
            let base =
                crate::pages::base::page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor))
                    .await;
            return crate::pages::base::error_page(
                base,
                &error,
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            );
        }
    };
    let base =
        crate::pages::base::page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await;
    let states = dashboard
        .orgs_by_state
        .iter()
        .map(|row| StateCountView {
            label: base
                .t
                .t(&format!("orgs.state.{}", row.state.as_str()))
                .to_owned(),
            count: row.count,
        })
        .collect();
    let daily = dashboard
        .daily
        .iter()
        .map(|row| DayView {
            day: row.day.format("%m-%d").to_string(),
            writes: row.writes,
            searches: row.searches,
        })
        .collect();
    let records = dashboard
        .records
        .iter()
        .map(|row| RecordCountView {
            kind: base.t.t(&format!("admin.kind.{}", row.kind)).to_owned(),
            status: base
                .t
                .t(&format!("record.status.{}", row.status))
                .to_owned(),
            count: row.count,
        })
        .collect();
    let jobs = dashboard
        .jobs
        .iter()
        .map(|row| JobView {
            kind: row.kind.clone(),
            pending: row.pending,
            dead: row.dead,
        })
        .collect();
    crate::pages::render(&DashboardPage {
        base,
        users_total: dashboard.users_total,
        users_new_7d: dashboard.users_new_7d,
        users_active_search_7d: dashboard.users_active_search_7d,
        users_active_write_7d: dashboard.users_active_write_7d,
        daily,
        records,
        jobs,
        embedding_pending: dashboard.embedding_pending,
        embedding_oldest: age_label(dashboard.embedding_oldest_age_secs),
        webhook_received: dashboard.webhook_received,
        webhook_errored: dashboard.webhook_errored,
        states,
        scan_note: admin::IP_SIGNAL_NOTE.to_owned(),
        scanned: query.scan.as_deref() == Some("done"),
    })
}

/// `POST /admin/abuse-scan` — run today's scan on demand.
pub async fn run_scan(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, None, auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match admin::run_abuse_scan(&ctx, &actor).await {
        Ok(_) => Redirect::to("/admin?scan=done").into_response(),
        Err(error) => {
            let base = crate::pages::base::page_base(&ctx, &headers, None, Some(&actor)).await;
            crate::pages::base::error_page(
                base,
                &error,
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            )
        }
    }
}
