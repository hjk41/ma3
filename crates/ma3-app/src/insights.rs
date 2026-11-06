//! Product metrics, rollout snapshots and the weekly digest (product §13).
//!
//! Search-derived values rely on the 30-day query log; activity and retention
//! use `usage_events` (400 days). Ratios with a zero denominator are `None`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use ma3_core::secrets;
use ma3_store::repo::insights as repo;
use ma3_store::repo::{metrics_daily, users};

use crate::context::AppCtx;
use crate::error::AppResult;
use crate::mail::MailLocale;
use crate::ports::Email;

/// Product §13.1 values for one window, plus trailing activity values ending at `to`.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub searches: i64,
    pub searches_mcp: i64,
    pub searches_web: i64,
    pub search_hit_rate: Option<f64>,
    pub zero_result_rate: Option<f64>,
    pub useful_hit_rate: Option<f64>,
    pub reuse_rate: Option<f64>,
    pub writeback_per_100: Option<f64>,
    pub refute_rate: Option<f64>,
    pub commons_external_confirms: i64,
    pub tool_errors: i64,
    pub tool_errors_per_100_searches: Option<f64>,
    pub wau_users: i64,
    pub wau_credentials: i64,
    pub team_wau_share: Option<f64>,
    pub activation_rate: Option<f64>,
    pub trial_conversion: Option<f64>,
    pub feedback_new: i64,
    pub feedback_open: i64,
}

fn ratio(numerator: i64, denominator: i64) -> Option<f64> {
    (denominator > 0).then(|| numerator as f64 / denominator as f64)
}

fn per_100(numerator: i64, denominator: i64) -> Option<f64> {
    (denominator > 0).then(|| numerator as f64 * 100.0 / denominator as f64)
}

/// Load all product metrics for `[from, to)`.
pub async fn snapshot(ctx: &AppCtx, from: DateTime<Utc>, to: DateTime<Utc>) -> AppResult<Snapshot> {
    let counts = repo::window_counts(&ctx.pool, from, to).await?;
    let activity = repo::activity_counts(&ctx.pool, to).await?;

    Ok(Snapshot {
        searches: counts.searches,
        searches_mcp: counts.searches_mcp,
        searches_web: counts.searches_web,
        search_hit_rate: ratio(counts.searches_with_results, counts.searches),
        zero_result_rate: ratio(
            counts.searches - counts.searches_with_results,
            counts.searches,
        ),
        useful_hit_rate: ratio(counts.useful_searches, counts.searches_with_results),
        reuse_rate: ratio(counts.reuse_searches, counts.searches_with_results),
        writeback_per_100: per_100(counts.records_created + counts.confirms, counts.searches),
        refute_rate: ratio(counts.refutes, counts.confirms + counts.refutes),
        commons_external_confirms: counts.commons_external_confirms,
        tool_errors: counts.tool_errors,
        tool_errors_per_100_searches: per_100(counts.tool_errors, counts.searches),
        wau_users: activity.wau_users,
        wau_credentials: activity.wau_credentials,
        team_wau_share: ratio(activity.active_org_members, activity.org_members),
        activation_rate: ratio(activity.activation_active, activity.activation_cohort),
        trial_conversion: ratio(activity.trial_converted, activity.trial_ended),
        feedback_new: counts.feedback_new,
        feedback_open: counts.feedback_open,
    })
}

/// A normalized knowledge-gap query after secret redaction.
#[derive(Debug, Clone)]
pub struct Gap {
    pub query: String,
    pub count: i64,
    pub zero_result_count: i64,
    pub last_seen: DateTime<Utc>,
}

/// Top knowledge gaps in `[since, to)`.
pub async fn knowledge_gaps(
    ctx: &AppCtx,
    since: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
) -> AppResult<Vec<Gap>> {
    Ok(gaps_to_view(
        repo::knowledge_gaps(&ctx.pool, since, to, limit).await?,
    ))
}

/// Commons-only knowledge gaps safe for the shared labeling queue.
pub async fn knowledge_gaps_commons(
    ctx: &AppCtx,
    since: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
) -> AppResult<Vec<Gap>> {
    Ok(gaps_to_view(
        repo::knowledge_gaps_commons(&ctx.pool, since, to, limit).await?,
    ))
}

fn gaps_to_view(rows: Vec<ma3_store::repo::insights::GapRow>) -> Vec<Gap> {
    rows.into_iter()
        .map(|row| {
            let (query, _) = secrets::redact(&row.query);
            Gap {
                query,
                count: row.count,
                zero_result_count: row.zero_result_count,
                last_seen: row.last_seen,
            }
        })
        .collect()
}

/// A most-refuted Commons record.
#[derive(Debug, Clone)]
pub struct RefutedRecord {
    pub id: String,
    pub title: String,
    pub refutes: i64,
}

/// Most-refuted Commons records in `[since, to)`.
pub async fn most_refuted_commons(
    ctx: &AppCtx,
    since: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
) -> AppResult<Vec<RefutedRecord>> {
    Ok(repo::most_refuted_commons(&ctx.pool, since, to, limit)
        .await?
        .into_iter()
        .map(|row| RefutedRecord {
            id: row.id,
            title: row.title,
            refutes: row.refutes,
        })
        .collect())
}

/// One tool/error-code count.
#[derive(Debug, Clone)]
pub struct ToolError {
    pub tool: String,
    pub error_code: String,
    pub count: i64,
}

/// Tool errors in `[since, to)`.
pub async fn tool_errors(
    ctx: &AppCtx,
    since: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
) -> AppResult<Vec<ToolError>> {
    Ok(repo::tool_errors(&ctx.pool, since, to, limit)
        .await?
        .into_iter()
        .map(|row| ToolError {
            tool: row.tool,
            error_code: row.error_code,
            count: row.count,
        })
        .collect())
}

/// Feedback counts by status and kind.
#[derive(Debug, Clone)]
pub struct FeedbackCount {
    pub status: String,
    pub kind: String,
    pub count: i64,
}

/// Feedback summary over all time.
pub async fn feedback_summary(ctx: &AppCtx) -> AppResult<Vec<FeedbackCount>> {
    Ok(repo::feedback_summary(&ctx.pool)
        .await?
        .into_iter()
        .map(|row| FeedbackCount {
            status: row.status,
            kind: row.kind,
            count: row.count,
        })
        .collect())
}

/// One signup-week retention cohort.
#[derive(Debug, Clone)]
pub struct RetentionCohort {
    pub cohort: NaiveDate,
    pub users: i64,
    pub week1: Option<f64>,
    pub week2: Option<f64>,
    pub week4: Option<f64>,
}

/// Retention cohorts for the last `weeks` signup weeks ending at `to`.
pub async fn retention(
    ctx: &AppCtx,
    to: DateTime<Utc>,
    weeks: i64,
) -> AppResult<Vec<RetentionCohort>> {
    let from = week_start(to) - Duration::weeks((weeks - 1).max(0));
    Ok(repo::retention_cohorts(&ctx.pool, from, to)
        .await?
        .into_iter()
        .map(|row| RetentionCohort {
            cohort: row.cohort,
            users: row.users,
            week1: ratio(row.week1, row.users),
            week2: ratio(row.week2, row.users),
            week4: ratio(row.week4, row.users),
        })
        .collect())
}

fn week_start(at: DateTime<Utc>) -> DateTime<Utc> {
    let date = at.date_naive();
    let days = i64::from(date.weekday().num_days_from_monday());
    let monday = date - Duration::days(days);
    monday
        .and_hms_opt(0, 0, 0)
        .map(|naive| DateTime::from_naive_utc_and_offset(naive, Utc))
        .unwrap_or(at)
}

/// One day of stored metric values.
#[derive(Debug, Clone)]
pub struct TrendPoint {
    pub day: NaiveDate,
    pub values: BTreeMap<String, f64>,
}

/// Stored daily metric values for `[from, to]` (inclusive days).
pub async fn trend(ctx: &AppCtx, from: NaiveDate, to: NaiveDate) -> AppResult<Vec<TrendPoint>> {
    let rows = metrics_daily::range(&ctx.pool, from, to).await?;
    let mut points: BTreeMap<NaiveDate, BTreeMap<String, f64>> = BTreeMap::new();
    for row in rows {
        points
            .entry(row.day)
            .or_default()
            .insert(row.metric, row.value);
    }
    Ok(points
        .into_iter()
        .map(|(day, values)| TrendPoint { day, values })
        .collect())
}

/// One snapshot metric key and value.
struct MetricValue {
    key: &'static str,
    value: Option<f64>,
}

fn metric_values(snapshot: &Snapshot) -> Vec<MetricValue> {
    vec![
        MetricValue {
            key: "searches",
            value: Some(snapshot.searches as f64),
        },
        MetricValue {
            key: "searches_mcp",
            value: Some(snapshot.searches_mcp as f64),
        },
        MetricValue {
            key: "searches_web",
            value: Some(snapshot.searches_web as f64),
        },
        MetricValue {
            key: "search_hit_rate",
            value: snapshot.search_hit_rate,
        },
        MetricValue {
            key: "zero_result_rate",
            value: snapshot.zero_result_rate,
        },
        MetricValue {
            key: "useful_hit_rate",
            value: snapshot.useful_hit_rate,
        },
        MetricValue {
            key: "reuse_rate",
            value: snapshot.reuse_rate,
        },
        MetricValue {
            key: "writeback_per_100",
            value: snapshot.writeback_per_100,
        },
        MetricValue {
            key: "refute_rate",
            value: snapshot.refute_rate,
        },
        MetricValue {
            key: "commons_external_confirms",
            value: Some(snapshot.commons_external_confirms as f64),
        },
        MetricValue {
            key: "tool_errors",
            value: Some(snapshot.tool_errors as f64),
        },
        MetricValue {
            key: "tool_errors_per_100_searches",
            value: snapshot.tool_errors_per_100_searches,
        },
        MetricValue {
            key: "wau_users",
            value: Some(snapshot.wau_users as f64),
        },
        MetricValue {
            key: "wau_credentials",
            value: Some(snapshot.wau_credentials as f64),
        },
        MetricValue {
            key: "team_wau_share",
            value: snapshot.team_wau_share,
        },
        MetricValue {
            key: "activation_rate",
            value: snapshot.activation_rate,
        },
        MetricValue {
            key: "trial_conversion",
            value: snapshot.trial_conversion,
        },
        MetricValue {
            key: "feedback_new",
            value: Some(snapshot.feedback_new as f64),
        },
        MetricValue {
            key: "feedback_open",
            value: Some(snapshot.feedback_open as f64),
        },
    ]
}

/// Compute and upsert the previous day's snapshot. Idempotent.
pub async fn rollup_day(ctx: &AppCtx, day: NaiveDate) -> AppResult<u64> {
    let start = day
        .and_hms_opt(0, 0, 0)
        .map(|naive| DateTime::from_naive_utc_and_offset(naive, Utc))
        .unwrap_or_default();
    let end = start + Duration::days(1);
    let snapshot = snapshot(ctx, start, end).await?;
    let mut written = 0;
    for metric in metric_values(&snapshot) {
        if let Some(value) = metric.value {
            metrics_daily::upsert(&ctx.pool, day, metric.key, value).await?;
            written += 1;
        }
    }
    Ok(written)
}

fn excerpt(text: &str, max: usize) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= max {
        return normalized;
    }
    let mut out: String = normalized.chars().take(max).collect();
    out.push('…');
    out
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn pct(value: Option<f64>) -> String {
    value
        .map(|value| format!("{:.1}%", value * 100.0))
        .unwrap_or_else(|| "—".to_owned())
}

fn num(value: Option<f64>) -> String {
    value
        .map(|value| {
            if value.fract() == 0.0 {
                format!("{value:.0}")
            } else {
                format!("{value:.2}")
            }
        })
        .unwrap_or_else(|| "—".to_owned())
}

fn label(locale: MailLocale, zh: &'static str, en: &'static str) -> &'static str {
    match locale {
        MailLocale::ZhCn => zh,
        MailLocale::EnUs => en,
    }
}

/// Send the weekly operations digest to every platform admin with a verified
/// e-mail. No-op when no real mailer is configured.
pub async fn weekly_digest(ctx: &AppCtx) -> anyhow::Result<()> {
    if !ctx.mailer.is_configured() {
        tracing::info!("weekly_digest: mailer is not configured; skipping");
        return Ok(());
    }
    let now = ctx.clock.now();
    let current = snapshot(ctx, now - Duration::days(7), now)
        .await
        .map_err(anyhow::Error::from)?;
    let previous = snapshot(ctx, now - Duration::days(14), now - Duration::days(7))
        .await
        .map_err(anyhow::Error::from)?;
    let gaps = knowledge_gaps(ctx, now - Duration::days(30), now, 10)
        .await
        .map_err(anyhow::Error::from)?;
    let refuted = most_refuted_commons(ctx, now - Duration::days(30), now, 5)
        .await
        .map_err(anyhow::Error::from)?;
    let tools = tool_errors(ctx, now - Duration::days(7), now, 5)
        .await
        .map_err(anyhow::Error::from)?;
    let feedback = repo::recent_feedback(&ctx.pool, now - Duration::days(7), now, 5).await?;
    let feedback_new = current.feedback_new;
    let link = format!(
        "{}/admin/insights",
        ctx.config.public_base_url.as_str().trim_end_matches('/')
    );

    for admin_id in &ctx.config.admin_user_ids {
        let Some(user) = users::find_by_id(&ctx.pool, admin_id).await? else {
            continue;
        };
        let Some(email) = user.email.filter(|email| !email.trim().is_empty()) else {
            continue;
        };
        let locale = MailLocale::parse(Some(&user.locale));
        let (subject, text) = digest_text(
            locale,
            &current,
            &previous,
            &gaps,
            &refuted,
            &tools,
            &feedback,
            feedback_new,
            &link,
        );
        let html = format!(
            "<!doctype html><html><body><h2>{}</h2><pre>{}</pre><p><a href=\"{}\">{}</a></p></body></html>",
            escape_html(&subject),
            escape_html(&text),
            escape_html(&link),
            escape_html(label(locale, "查看运营洞察", "Open insights"))
        );
        ctx.mailer
            .send(Email {
                to: vec![email],
                subject,
                text,
                html: Some(html),
            })
            .await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn digest_text(
    locale: MailLocale,
    current: &Snapshot,
    previous: &Snapshot,
    gaps: &[Gap],
    refuted: &[RefutedRecord],
    tools: &[ToolError],
    feedback: &[repo::RecentFeedbackRow],
    feedback_new: i64,
    link: &str,
) -> (String, String) {
    let subject = match locale {
        MailLocale::ZhCn => "ma3 每周运营摘要".to_owned(),
        MailLocale::EnUs => "ma3 weekly operations digest".to_owned(),
    };
    let mut text = String::new();
    let _ = writeln!(
        text,
        "{}: {} / {}\n",
        label(
            locale,
            "指标（近 7 天 vs 前 7 天）",
            "Metrics (last 7 vs previous 7 days)"
        ),
        label(locale, "本周", "current"),
        label(locale, "上周", "previous")
    );
    let metrics = [
        (
            label(locale, "检索", "Searches"),
            current.searches.to_string(),
            previous.searches.to_string(),
        ),
        (
            label(locale, "检索命中率", "Search hit rate"),
            pct(current.search_hit_rate),
            pct(previous.search_hit_rate),
        ),
        (
            label(locale, "有效命中率", "Useful hit rate"),
            pct(current.useful_hit_rate),
            pct(previous.useful_hit_rate),
        ),
        (
            label(locale, "复用率", "Reuse rate"),
            pct(current.reuse_rate),
            pct(previous.reuse_rate),
        ),
        (
            label(locale, "每 100 次检索写回", "Writebacks / 100 searches"),
            num(current.writeback_per_100),
            num(previous.writeback_per_100),
        ),
        (
            label(locale, "反驳率", "Refute rate"),
            pct(current.refute_rate),
            pct(previous.refute_rate),
        ),
        (
            label(locale, "周活用户", "Weekly active users"),
            current.wau_users.to_string(),
            previous.wau_users.to_string(),
        ),
        (
            label(locale, "工具报错", "Tool errors"),
            current.tool_errors.to_string(),
            previous.tool_errors.to_string(),
        ),
    ];
    for (name, now, before) in metrics {
        let _ = writeln!(text, "- {name}: {now} (prev {before})");
    }

    let _ = writeln!(
        text,
        "\n{}:",
        label(locale, "知识缺口 Top 10", "Top 10 knowledge gaps")
    );
    if gaps.is_empty() {
        let _ = writeln!(text, "- {}", label(locale, "暂无", "none"));
    }
    for gap in gaps {
        let _ = writeln!(
            text,
            "- {} ×{} ({}: {})",
            excerpt(&gap.query, 120),
            gap.count,
            label(locale, "空结果", "zero"),
            gap.zero_result_count
        );
    }

    let _ = writeln!(
        text,
        "\n{}: {}",
        label(locale, "新增反馈", "New feedback"),
        feedback_new
    );
    for item in feedback {
        let _ = writeln!(text, "- [{}] {}", item.kind, excerpt(&item.message, 120));
    }

    let _ = writeln!(
        text,
        "\n{}:",
        label(
            locale,
            "被反驳最多的 Commons 记录",
            "Most refuted Commons records"
        )
    );
    if refuted.is_empty() {
        let _ = writeln!(text, "- {}", label(locale, "暂无", "none"));
    }
    for record in refuted {
        let _ = writeln!(text, "- {} ({} ×)", record.title, record.refutes);
    }

    let _ = writeln!(
        text,
        "\n{}:",
        label(locale, "工具报错排行", "Top tool errors")
    );
    if tools.is_empty() {
        let _ = writeln!(text, "- {}", label(locale, "暂无", "none"));
    }
    for error in tools {
        let _ = writeln!(
            text,
            "- {} / {} ×{}",
            error.tool, error.error_code, error.count
        );
    }
    let _ = writeln!(text, "\n{link}");
    (subject, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratios_are_absent_with_zero_denominator() {
        assert_eq!(ratio(0, 0), None);
        assert_eq!(ratio(1, 2), Some(0.5));
        assert_eq!(per_100(2, 4), Some(50.0));
    }

    #[test]
    fn weekly_digest_text_contains_sections() {
        let snapshot = Snapshot {
            searches: 10,
            search_hit_rate: Some(0.5),
            ..Snapshot::default()
        };
        let (subject, text) = digest_text(
            MailLocale::EnUs,
            &snapshot,
            &Snapshot::default(),
            &[],
            &[],
            &[],
            &[],
            3,
            "https://ma3.io/admin/insights",
        );
        assert!(subject.contains("weekly"));
        assert!(text.contains("Searches: 10"));
        assert!(text.contains("New feedback: 3"));
        assert!(text.contains("/admin/insights"));
    }
}
