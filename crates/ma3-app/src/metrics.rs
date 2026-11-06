//! Prometheus metrics shared by services, jobs, MCP and the web layer
//! (architecture §13.3).
//!
//! The registry lives here (in `ma3-app`) so that call sites in the service and
//! job layers can record without depending on `ma3-web`. The web layer only
//! renders the registry at `GET /metrics`.

use std::sync::LazyLock;

use prometheus::{
    Encoder, HistogramOpts, HistogramVec, IntCounter, IntCounterVec, IntGaugeVec, Opts, Registry,
    TextEncoder,
};

struct Metrics {
    registry: Registry,
    mcp_calls: IntCounterVec,
    mcp_latency: HistogramVec,
    search_results: HistogramVec,
    embedding_errors: IntCounter,
    jobs_pending: IntGaugeVec,
    jobs_failed: IntCounterVec,
    webhook_events: IntCounterVec,
    rate_limited: IntCounterVec,
    dedupe_blocks: IntCounter,
    secret_rejections: IntCounter,
    usage_events: IntCounterVec,
    feedback: IntCounterVec,
    http_requests: IntCounterVec,
    http_duration: HistogramVec,
}

const LATENCY_BUCKETS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];
const RESULT_COUNT_BUCKETS: &[f64] = &[0.0, 1.0, 2.0, 3.0, 5.0, 10.0, 20.0];

fn histogram_vec(name: &str, help: &str, labels: &[&str], buckets: &[f64]) -> HistogramVec {
    HistogramVec::new(
        HistogramOpts::new(name, help).buckets(buckets.to_vec()),
        labels,
    )
    .expect("histogram options are static")
}

impl Metrics {
    fn new() -> Self {
        let registry = Registry::new();
        let mcp_calls = IntCounterVec::new(
            Opts::new("ma3_mcp_calls_total", "MCP tool calls by tool and result"),
            &["tool", "result"],
        )
        .expect("metric options are static");
        let mcp_latency = histogram_vec(
            "ma3_mcp_latency_seconds",
            "MCP tool call latency by tool",
            &["tool"],
            LATENCY_BUCKETS,
        );
        let search_results = histogram_vec(
            "ma3_search_results",
            "Number of results returned by search, by scope",
            &["scope"],
            RESULT_COUNT_BUCKETS,
        );
        let embedding_errors =
            IntCounter::new("ma3_embedding_errors_total", "Embedding provider errors")
                .expect("metric options are static");
        let jobs_pending = IntGaugeVec::new(
            Opts::new("ma3_jobs_pending", "Outstanding background jobs by kind"),
            &["kind"],
        )
        .expect("metric options are static");
        let jobs_failed = IntCounterVec::new(
            Opts::new(
                "ma3_jobs_failed_total",
                "Failed background job attempts by kind",
            ),
            &["kind"],
        )
        .expect("metric options are static");
        let webhook_events = IntCounterVec::new(
            Opts::new(
                "ma3_webhook_events_total",
                "Payment webhook events by type and result",
            ),
            &["type", "result"],
        )
        .expect("metric options are static");
        let rate_limited = IntCounterVec::new(
            Opts::new(
                "ma3_rate_limited_total",
                "Rate-limited requests by dimension",
            ),
            &["dimension"],
        )
        .expect("metric options are static");
        let dedupe_blocks = IntCounter::new(
            "ma3_dedupe_blocks_total",
            "Writes blocked by duplicate detection",
        )
        .expect("metric options are static");
        let secret_rejections = IntCounter::new(
            "ma3_secret_rejections_total",
            "Writes rejected because they contained secrets",
        )
        .expect("metric options are static");
        let usage_events = IntCounterVec::new(
            Opts::new(
                "ma3_usage_events_total",
                "Usage events recorded by kind and whether the search link was inferred",
            ),
            &["kind", "inferred"],
        )
        .expect("metric options are static");
        let feedback = IntCounterVec::new(
            Opts::new(
                "ma3_feedback_total",
                "Feedback submissions by kind and source",
            ),
            &["kind", "source"],
        )
        .expect("metric options are static");
        let http_requests = IntCounterVec::new(
            Opts::new(
                "ma3_http_requests_total",
                "HTTP requests by matched route and status",
            ),
            &["route", "status"],
        )
        .expect("metric options are static");
        let http_duration = histogram_vec(
            "ma3_http_request_duration_seconds",
            "HTTP request latency by matched route",
            &["route"],
            LATENCY_BUCKETS,
        );

        for collector in [
            Box::new(mcp_calls.clone()) as Box<dyn prometheus::core::Collector>,
            Box::new(mcp_latency.clone()),
            Box::new(search_results.clone()),
            Box::new(embedding_errors.clone()),
            Box::new(jobs_pending.clone()),
            Box::new(jobs_failed.clone()),
            Box::new(webhook_events.clone()),
            Box::new(rate_limited.clone()),
            Box::new(dedupe_blocks.clone()),
            Box::new(secret_rejections.clone()),
            Box::new(usage_events.clone()),
            Box::new(feedback.clone()),
            Box::new(http_requests.clone()),
            Box::new(http_duration.clone()),
        ] {
            registry
                .register(collector)
                .expect("fresh registry accepts unique metric names");
        }

        // Prime one zero-valued child per family so `/metrics` exposes the
        // family even before the first event (useful for scraping and alerts).
        mcp_calls.with_label_values(&["ma3_search", "ok"]).inc_by(0);
        mcp_latency.with_label_values(&["ma3_search"]);
        search_results.with_label_values(&["all"]);
        jobs_pending.with_label_values(&["embed_record"]).set(0);
        jobs_failed.with_label_values(&["embed_record"]).inc_by(0);
        webhook_events
            .with_label_values(&["paddle", "ignored"])
            .inc_by(0);
        rate_limited.with_label_values(&["user"]).inc_by(0);
        usage_events
            .with_label_values(&["search", "false"])
            .inc_by(0);
        feedback.with_label_values(&["other", "mcp"]).inc_by(0);
        http_requests
            .with_label_values(&["unmatched", "200"])
            .inc_by(0);
        http_duration.with_label_values(&["unmatched"]);

        Self {
            registry,
            mcp_calls,
            mcp_latency,
            search_results,
            embedding_errors,
            jobs_pending,
            jobs_failed,
            webhook_events,
            rate_limited,
            dedupe_blocks,
            secret_rejections,
            usage_events,
            feedback,
            http_requests,
            http_duration,
        }
    }
}

static METRICS: LazyLock<Metrics> = LazyLock::new(Metrics::new);

/// Record one MCP tool call.
pub fn mcp_call(tool: &str, result: &str, seconds: f64) {
    METRICS.mcp_calls.with_label_values(&[tool, result]).inc();
    METRICS
        .mcp_latency
        .with_label_values(&[tool])
        .observe(seconds.max(0.0));
}

/// Observe the number of results returned by one search.
pub fn search_result_count(scope: &str, results: usize) {
    METRICS
        .search_results
        .with_label_values(&[scope])
        .observe(results as f64);
}

/// Count one embedding provider failure.
pub fn embedding_error() {
    METRICS.embedding_errors.inc();
}

/// Set the outstanding-job gauge for one kind.
pub fn set_jobs_pending(kind: &str, pending: i64) {
    METRICS
        .jobs_pending
        .with_label_values(&[kind])
        .set(pending.max(0));
}

/// Count one failed job attempt.
pub fn job_failed(kind: &str) {
    METRICS.jobs_failed.with_label_values(&[kind]).inc();
}

/// Count one payment webhook event (registered for M3).
pub fn webhook_event(event_type: &str, result: &str) {
    METRICS
        .webhook_events
        .with_label_values(&[event_type, result])
        .inc();
}

/// Count one rate-limited request.
pub fn rate_limited(dimension: &str) {
    METRICS.rate_limited.with_label_values(&[dimension]).inc();
}

/// Count one write blocked by duplicate detection.
pub fn dedupe_block() {
    METRICS.dedupe_blocks.inc();
}

/// Count one write rejected because it contained secrets.
pub fn secret_rejection() {
    METRICS.secret_rejections.inc();
}

/// Count one recorded usage event.
pub fn usage_event(kind: &str, inferred: bool) {
    METRICS
        .usage_events
        .with_label_values(&[kind, if inferred { "true" } else { "false" }])
        .inc();
}

/// Count one feedback submission.
pub fn feedback_submission(kind: &str, source: &str) {
    METRICS.feedback.with_label_values(&[kind, source]).inc();
}

/// Record one HTTP request against its matched route.
pub fn http_request(route: &str, status: u16, seconds: f64) {
    METRICS
        .http_requests
        .with_label_values(&[route, &status.to_string()])
        .inc();
    METRICS
        .http_duration
        .with_label_values(&[route])
        .observe(seconds.max(0.0));
}

/// Render the registry in Prometheus text exposition format.
pub fn render() -> String {
    let mut buffer = Vec::new();
    let encoder = TextEncoder::new();
    if encoder
        .encode(&METRICS.registry.gather(), &mut buffer)
        .is_err()
    {
        return String::new();
    }
    String::from_utf8(buffer).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_exposes_every_metric_family() {
        let text = render();
        for name in [
            "ma3_mcp_calls_total",
            "ma3_mcp_latency_seconds",
            "ma3_search_results",
            "ma3_embedding_errors_total",
            "ma3_jobs_pending",
            "ma3_jobs_failed_total",
            "ma3_webhook_events_total",
            "ma3_rate_limited_total",
            "ma3_dedupe_blocks_total",
            "ma3_secret_rejections_total",
            "ma3_usage_events_total",
            "ma3_feedback_total",
            "ma3_http_requests_total",
            "ma3_http_request_duration_seconds",
        ] {
            assert!(text.contains(name), "missing metric {name}:\n{text}");
        }
    }

    #[test]
    fn counters_and_histograms_record_samples() {
        mcp_call("ma3_search", "ok", 0.02);
        search_result_count("all", 3);
        rate_limited("user");
        dedupe_block();
        secret_rejection();
        usage_event("get", true);
        feedback_submission("bug", "web");
        embedding_error();
        job_failed("embed_record");
        set_jobs_pending("embed_record", 2);
        http_request("/mcp", 200, 0.01);

        let text = render();
        assert!(text.contains("ma3_mcp_calls_total{result=\"ok\",tool=\"ma3_search\"}"));
        assert!(text.contains("ma3_rate_limited_total{dimension=\"user\"}"));
        assert!(text.contains("ma3_jobs_pending{kind=\"embed_record\"} 2"));
        assert!(text.contains("ma3_usage_events_total{inferred=\"true\",kind=\"get\"}"));
        assert!(text.contains("ma3_feedback_total{kind=\"bug\",source=\"web\"}"));
        assert!(text.contains("ma3_http_requests_total{route=\"/mcp\",status=\"200\"}"));
    }
}
