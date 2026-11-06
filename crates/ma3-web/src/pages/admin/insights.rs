//! `/admin/insights`: product metrics, gaps, feedback and retention (M5-6).

use askama::Template;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::Duration;
use ma3_app::context::AppCtx;
use ma3_app::insights::{self, Snapshot};
use serde::Deserialize;

use crate::middleware::AuthContext;
use crate::pages::base::{PageBase, format_time};

use super::require_admin_page;

#[derive(Debug, Deserialize, Default)]
pub struct InsightsQuery {
    #[serde(default)]
    pub lang: Option<String>,
}

#[derive(Debug, Clone)]
struct MetricView {
    label: String,
    current: String,
    previous: String,
    delta: String,
}

#[derive(Debug, Clone)]
struct TrendView {
    day: String,
    searches: String,
    hit: String,
    useful: String,
    reuse: String,
    writeback: String,
    refute: String,
    tool_errors: String,
    wau: String,
}

#[derive(Debug, Clone)]
struct GapView {
    query: String,
    count: i64,
    zero: i64,
    last_seen: String,
    href: String,
    issue_href: String,
}

#[derive(Debug, Clone)]
struct RefutedView {
    id: String,
    title: String,
    refutes: i64,
}

#[derive(Debug, Clone)]
struct ToolErrorView {
    tool: String,
    code: String,
    count: i64,
}

#[derive(Debug, Clone)]
struct FeedbackSummaryView {
    status_label: String,
    kind_label: String,
    count: i64,
}

#[derive(Debug, Clone)]
struct RetentionView {
    cohort: String,
    users: i64,
    week1: String,
    week2: String,
    week4: String,
}

#[derive(Template)]
#[template(path = "admin_insights.html")]
struct InsightsPage {
    base: PageBase,
    metrics: Vec<MetricView>,
    trend: Vec<TrendView>,
    gaps: Vec<GapView>,
    refuted: Vec<RefutedView>,
    tool_errors: Vec<ToolErrorView>,
    feedback: Vec<FeedbackSummaryView>,
    retention: Vec<RetentionView>,
}

fn pct(value: Option<f64>) -> String {
    value
        .map(|value| format!("{:.1}%", value * 100.0))
        .unwrap_or_else(|| "—".to_owned())
}

fn num(value: Option<f64>) -> String {
    value.map(plain).unwrap_or_else(|| "—".to_owned())
}

/// Whole numbers (counts) without decimals; other values with two decimals.
fn plain(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

fn integer(value: i64) -> String {
    value.to_string()
}

fn delta(current: Option<f64>, previous: Option<f64>, percent: bool) -> String {
    match (current, previous) {
        (Some(current), Some(previous)) => {
            let diff = current - previous;
            if percent {
                format!("{:+0.1}pp", diff * 100.0)
            } else {
                if diff.fract() == 0.0 {
                    format!("{diff:+.0}")
                } else {
                    format!("{diff:+.2}")
                }
            }
        }
        _ => "—".to_owned(),
    }
}

fn metric(
    label: String,
    current: String,
    previous: String,
    delta_current: Option<f64>,
    delta_previous: Option<f64>,
    percent: bool,
) -> MetricView {
    MetricView {
        label,
        current,
        previous,
        delta: delta(delta_current, delta_previous, percent),
    }
}

fn encode_query(query: &str) -> String {
    url::form_urlencoded::byte_serialize(query.as_bytes()).collect()
}

fn snapshot_metrics(base: &PageBase, current: &Snapshot, previous: &Snapshot) -> Vec<MetricView> {
    vec![
        metric(
            base.t.t("admin.metric.searches"),
            integer(current.searches),
            integer(previous.searches),
            Some(current.searches as f64),
            Some(previous.searches as f64),
            false,
        ),
        metric(
            base.t.t("admin.metric.search_hit_rate"),
            pct(current.search_hit_rate),
            pct(previous.search_hit_rate),
            current.search_hit_rate,
            previous.search_hit_rate,
            true,
        ),
        metric(
            base.t.t("admin.metric.zero_result_rate"),
            pct(current.zero_result_rate),
            pct(previous.zero_result_rate),
            current.zero_result_rate,
            previous.zero_result_rate,
            true,
        ),
        metric(
            base.t.t("admin.metric.useful_hit_rate"),
            pct(current.useful_hit_rate),
            pct(previous.useful_hit_rate),
            current.useful_hit_rate,
            previous.useful_hit_rate,
            true,
        ),
        metric(
            base.t.t("admin.metric.reuse_rate"),
            pct(current.reuse_rate),
            pct(previous.reuse_rate),
            current.reuse_rate,
            previous.reuse_rate,
            true,
        ),
        metric(
            base.t.t("admin.metric.writeback_per_100"),
            num(current.writeback_per_100),
            num(previous.writeback_per_100),
            current.writeback_per_100,
            previous.writeback_per_100,
            false,
        ),
        metric(
            base.t.t("admin.metric.refute_rate"),
            pct(current.refute_rate),
            pct(previous.refute_rate),
            current.refute_rate,
            previous.refute_rate,
            true,
        ),
        metric(
            base.t.t("admin.metric.tool_errors"),
            integer(current.tool_errors),
            integer(previous.tool_errors),
            Some(current.tool_errors as f64),
            Some(previous.tool_errors as f64),
            false,
        ),
        metric(
            base.t.t("admin.metric.wau_users"),
            integer(current.wau_users),
            integer(previous.wau_users),
            Some(current.wau_users as f64),
            Some(previous.wau_users as f64),
            false,
        ),
        metric(
            base.t.t("admin.metric.team_wau_share"),
            pct(current.team_wau_share),
            pct(previous.team_wau_share),
            current.team_wau_share,
            previous.team_wau_share,
            true,
        ),
        metric(
            base.t.t("admin.metric.activation_rate"),
            pct(current.activation_rate),
            pct(previous.activation_rate),
            current.activation_rate,
            previous.activation_rate,
            true,
        ),
        metric(
            base.t.t("admin.metric.trial_conversion"),
            pct(current.trial_conversion),
            pct(previous.trial_conversion),
            current.trial_conversion,
            previous.trial_conversion,
            true,
        ),
        metric(
            base.t.t("admin.metric.feedback_new"),
            integer(current.feedback_new),
            integer(previous.feedback_new),
            Some(current.feedback_new as f64),
            Some(previous.feedback_new as f64),
            false,
        ),
        metric(
            base.t.t("admin.metric.feedback_open"),
            integer(current.feedback_open),
            integer(previous.feedback_open),
            Some(current.feedback_open as f64),
            Some(previous.feedback_open as f64),
            false,
        ),
    ]
}

fn trend_value(
    values: &std::collections::BTreeMap<String, f64>,
    key: &str,
    percent: bool,
) -> String {
    let value = values.get(key).copied();
    if percent { pct(value) } else { num(value) }
}

/// `GET /admin/insights`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<InsightsQuery>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, query.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let now = ctx.clock.now();
    let current = match insights::snapshot(&ctx, now - Duration::days(7), now).await {
        Ok(snapshot) => snapshot,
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
    let previous = insights::snapshot(&ctx, now - Duration::days(14), now - Duration::days(7))
        .await
        .unwrap_or_default();
    let base =
        crate::pages::base::page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await;

    let metrics = snapshot_metrics(&base, &current, &previous);

    let day_end = now.date_naive();
    let trend = insights::trend(&ctx, day_end - Duration::days(29), day_end)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|point| TrendView {
            day: point.day.format("%m-%d").to_string(),
            searches: trend_value(&point.values, "searches", false),
            hit: trend_value(&point.values, "search_hit_rate", true),
            useful: trend_value(&point.values, "useful_hit_rate", true),
            reuse: trend_value(&point.values, "reuse_rate", true),
            writeback: trend_value(&point.values, "writeback_per_100", false),
            refute: trend_value(&point.values, "refute_rate", true),
            tool_errors: trend_value(&point.values, "tool_errors", false),
            wau: trend_value(&point.values, "wau_users", false),
        })
        .collect();

    let gaps = ma3_app::admin::knowledge_gaps(&ctx, &actor, 20)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|gap| GapView {
            href: format!("/admin/search-lab?q={}", encode_query(&gap.query)),
            issue_href: format!(
                "/admin/search-lab?q={}&scope=commons#issues",
                encode_query(&gap.query)
            ),
            query: gap.query,
            count: gap.count,
            zero: gap.zero_result_count,
            last_seen: format_time(Some(gap.last_seen), ""),
        })
        .collect();

    let refuted = insights::most_refuted_commons(&ctx, now - Duration::days(30), now, 10)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|record| RefutedView {
            id: record.id,
            title: record.title,
            refutes: record.refutes,
        })
        .collect();

    let tool_errors = insights::tool_errors(&ctx, now - Duration::days(7), now, 20)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|error| ToolErrorView {
            tool: error.tool,
            code: error.error_code,
            count: error.count,
        })
        .collect();

    let feedback = insights::feedback_summary(&ctx)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|row| FeedbackSummaryView {
            status_label: base.t.t(&format!("feedback.status.{}", row.status)),
            kind_label: base.t.t(&format!("feedback.kind.{}", row.kind)),
            count: row.count,
        })
        .collect();

    let retention = insights::retention(&ctx, now, 8)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|row| RetentionView {
            cohort: row.cohort.format("%Y-%m-%d").to_string(),
            users: row.users,
            week1: pct(row.week1),
            week2: pct(row.week2),
            week4: pct(row.week4),
        })
        .collect();

    crate::pages::render(&InsightsPage {
        base,
        metrics,
        trend,
        gaps,
        refuted,
        tool_errors,
        feedback,
        retention,
    })
}
