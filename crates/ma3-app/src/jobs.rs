//! Background job registry, worker loop and lightweight scheduler.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Datelike, Timelike, Utc};
use futures_util::future::BoxFuture;
use ma3_store::repo::jobs::{self, Job};
use ma3_store::repo::{rate, records, search_logs, usage_events};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub use crate::context::AppCtx;

/// Boxed async handler.
pub type JobHandler =
    Arc<dyn Fn(Job, AppCtx) -> BoxFuture<'static, anyhow::Result<()>> + Send + Sync>;

/// Maps a job `kind` to its async handler.
#[derive(Clone, Default)]
pub struct JobRegistry {
    handlers: HashMap<&'static str, JobHandler>,
}

impl JobRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a handler for `kind`.
    pub fn register<F, Fut>(&mut self, kind: &'static str, handler: F)
    where
        F: Fn(Job, AppCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        let boxed: JobHandler = Arc::new(move |job, ctx| Box::pin(handler(job, ctx)));
        self.handlers.insert(kind, boxed);
    }

    /// Look up a handler by kind.
    pub fn handler(&self, kind: &str) -> Option<JobHandler> {
        self.handlers.get(kind).cloned()
    }

    /// Registered kinds.
    pub fn kinds(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.handlers.keys().copied()
    }
}

/// Worker tuning knobs.
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub worker_id: String,
    pub batch_size: i64,
    pub concurrency: usize,
    pub lease: Duration,
    pub poll_interval: Duration,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            worker_id: format!("ma3-{}", std::process::id()),
            batch_size: 10,
            concurrency: 4,
            lease: Duration::from_secs(60),
            poll_interval: Duration::from_secs(1),
        }
    }
}

/// Claims and executes jobs until the cancellation token fires.
pub struct Worker {
    ctx: AppCtx,
    registry: Arc<JobRegistry>,
    config: WorkerConfig,
}

impl Worker {
    /// Build a worker.
    pub fn new(ctx: AppCtx, registry: Arc<JobRegistry>, config: WorkerConfig) -> Self {
        Self {
            ctx,
            registry,
            config,
        }
    }

    /// Run until cancelled. In-flight jobs are allowed to finish.
    pub async fn run(self, token: CancellationToken) {
        let permits = Arc::new(Semaphore::new(self.config.concurrency.max(1)));

        let kinds: Vec<String> = self.registry.kinds().map(str::to_owned).collect();
        loop {
            if token.is_cancelled() {
                break;
            }

            let jobs = match jobs::claim_kinds(
                &self.ctx.pool,
                &self.config.worker_id,
                self.config.batch_size,
                self.config.lease,
                Some(&kinds),
            )
            .await
            {
                Ok(jobs) => jobs,
                Err(err) => {
                    tracing::error!(error = %err, "failed to claim jobs");
                    sleep_or_cancel(&token, self.config.poll_interval).await;
                    continue;
                }
            };

            if jobs.is_empty() {
                sleep_or_cancel(&token, self.config.poll_interval).await;
                continue;
            }

            let mut set = JoinSet::new();
            for job in jobs {
                let permit = match permits.clone().acquire_owned().await {
                    Ok(permit) => permit,
                    Err(_) => break,
                };
                let ctx = self.ctx.clone();
                let registry = self.registry.clone();
                set.spawn(async move {
                    let _permit = permit;
                    execute_job(ctx, registry, job).await;
                });
            }

            while let Some(result) = set.join_next().await {
                if let Err(err) = result {
                    tracing::error!(error = %err, "job task panicked");
                }
            }
        }
    }
}

async fn execute_job(ctx: AppCtx, registry: Arc<JobRegistry>, job: Job) {
    let Some(handler) = registry.handler(&job.kind) else {
        let message = format!("unknown job kind: {}", job.kind);
        crate::metrics::job_failed(&job.kind);
        tracing::error!(job_id = job.id, kind = %job.kind, "{message}");
        if let Err(err) = jobs::fail(
            &ctx.pool,
            job.id,
            &message,
            backoff_for_attempts(job.attempts),
        )
        .await
        {
            tracing::error!(job_id = job.id, error = %err, "failed to mark job dead");
        }
        return;
    };

    match handler(job.clone(), ctx.clone()).await {
        Ok(()) => {
            if let Err(err) = jobs::complete(&ctx.pool, job.id).await {
                tracing::error!(job_id = job.id, error = %err, "failed to complete job");
            }
        }
        Err(err) => {
            crate::metrics::job_failed(&job.kind);
            let backoff = backoff_for_attempts(job.attempts);
            tracing::warn!(
                job_id = job.id,
                kind = %job.kind,
                attempts = job.attempts,
                backoff_secs = backoff.as_secs(),
                error = %err,
                "job failed"
            );
            if let Err(fail_err) = jobs::fail(&ctx.pool, job.id, &err.to_string(), backoff).await {
                tracing::error!(job_id = job.id, error = %fail_err, "failed to record job failure");
            }
        }
    }
}

async fn sleep_or_cancel(token: &CancellationToken, duration: Duration) {
    tokio::select! {
        _ = token.cancelled() => {}
        _ = tokio::time::sleep(duration) => {}
    }
}

/// Exponential backoff: 30s * 2^attempts, capped at one hour.
pub fn backoff_for_attempts(attempts: i32) -> Duration {
    let exponent = attempts.clamp(0, 20) as u32;
    let seconds = (30u64 << exponent).min(3600);
    Duration::from_secs(seconds)
}

/// Build the daily purge dedupe key (`purge:<yyyy-mm-dd>`).
pub fn purge_dedupe_key(at: DateTime<Utc>) -> String {
    format!("purge:{}", at.format("%Y-%m-%d"))
}

/// Enqueue today's purge job (idempotent thanks to the dedupe key).
pub async fn enqueue_purge(pool: &PgPool, at: DateTime<Utc>) -> anyhow::Result<Option<i64>> {
    let key = purge_dedupe_key(at);
    Ok(jobs::enqueue(pool, "purge", json!({}), Some(at), Some(&key)).await?)
}

/// Daily dedupe key for the authentication purge (`purge_auth:<yyyy-mm-dd>`).
pub fn purge_auth_dedupe_key(at: DateTime<Utc>) -> String {
    format!("purge_auth:{}", at.format("%Y-%m-%d"))
}

/// Enqueue today's authentication purge (sessions, OAuth codes/tokens, rate counters).
pub async fn enqueue_purge_auth(pool: &PgPool, at: DateTime<Utc>) -> anyhow::Result<Option<i64>> {
    let key = purge_auth_dedupe_key(at);
    Ok(jobs::enqueue(pool, "purge_auth", json!({}), Some(at), Some(&key)).await?)
}

/// Daily dedupe key for the fallback billing reconciliation.
pub fn reconcile_all_dedupe_key(at: DateTime<Utc>) -> String {
    format!("reconcile_all:{}", at.format("%Y-%m-%d"))
}

/// Enqueue the daily fallback reconciliation.
pub async fn enqueue_reconcile_all(
    pool: &PgPool,
    at: DateTime<Utc>,
) -> anyhow::Result<Option<i64>> {
    let key = reconcile_all_dedupe_key(at);
    Ok(jobs::enqueue(pool, "reconcile_all", json!({}), Some(at), Some(&key)).await?)
}

/// Daily dedupe key for the prepaid/trial expiry notifications.
pub fn prepaid_expiry_dedupe_key(at: DateTime<Utc>) -> String {
    format!("prepaid_expiry_check:{}", at.format("%Y-%m-%d"))
}

/// Enqueue the daily prepaid/trial expiry check.
pub async fn enqueue_prepaid_expiry_check(
    pool: &PgPool,
    at: DateTime<Utc>,
) -> anyhow::Result<Option<i64>> {
    let key = prepaid_expiry_dedupe_key(at);
    Ok(jobs::enqueue(
        pool,
        "prepaid_expiry_check",
        json!({}),
        Some(at),
        Some(&key),
    )
    .await?)
}

/// Daily dedupe key for trial/read-only reminders.
pub fn trial_reminders_dedupe_key(at: DateTime<Utc>) -> String {
    format!("trial_reminders:{}", at.format("%Y-%m-%d"))
}

/// Enqueue the daily trial/read-only reminder check.
pub async fn enqueue_trial_reminders(
    pool: &PgPool,
    at: DateTime<Utc>,
) -> anyhow::Result<Option<i64>> {
    let key = trial_reminders_dedupe_key(at);
    Ok(jobs::enqueue(pool, "trial_reminders", json!({}), Some(at), Some(&key)).await?)
}

/// Daily dedupe key for the usage rollup (one run per UTC day).
pub fn rollup_dedupe_key(day: chrono::NaiveDate) -> String {
    format!("rollup_org_usage:{day}")
}

/// Enqueue the daily rollup for yesterday.
pub async fn enqueue_rollup(pool: &PgPool, now: DateTime<Utc>) -> anyhow::Result<Option<i64>> {
    let day = crate::usage::default_rollup_day(now);
    let key = rollup_dedupe_key(day);
    Ok(jobs::enqueue(
        pool,
        "rollup_org_usage",
        json!({"day": day.format("%Y-%m-%d").to_string()}),
        None,
        Some(&key),
    )
    .await?)
}

/// Daily dedupe key for the abuse scan (`abuse_scan:<yyyy-mm-dd>`).
pub fn abuse_scan_dedupe_key(at: DateTime<Utc>) -> String {
    format!("abuse_scan:{}", at.format("%Y-%m-%d"))
}

/// Enqueue today's abuse scan.
pub async fn enqueue_abuse_scan(pool: &PgPool, at: DateTime<Utc>) -> anyhow::Result<Option<i64>> {
    let key = abuse_scan_dedupe_key(at);
    // The scheduler runs just after midnight; scan the day that just ended.
    let day = at.date_naive() - chrono::Duration::days(1);
    Ok(jobs::enqueue(
        pool,
        "abuse_scan",
        json!({"day": day.format("%Y-%m-%d").to_string()}),
        Some(at),
        Some(&key),
    )
    .await?)
}

/// Daily dedupe key for the product metrics rollup.
pub fn rollup_metrics_dedupe_key(day: chrono::NaiveDate) -> String {
    format!("rollup_metrics:{day}")
}

/// Enqueue the previous day's metrics rollup for 00:30 UTC.
pub async fn enqueue_rollup_metrics(
    pool: &PgPool,
    at: DateTime<Utc>,
) -> anyhow::Result<Option<i64>> {
    let day = at.date_naive() - chrono::Duration::days(1);
    let run_at = at
        .date_naive()
        .and_hms_opt(0, 30, 0)
        .map(|naive| DateTime::from_naive_utc_and_offset(naive, Utc));
    let key = rollup_metrics_dedupe_key(day);
    Ok(jobs::enqueue(
        pool,
        "rollup_metrics",
        json!({"day": day.format("%Y-%m-%d").to_string()}),
        run_at,
        Some(&key),
    )
    .await?)
}

/// ISO-week dedupe key for the weekly operations digest.
pub fn weekly_digest_dedupe_key(at: DateTime<Utc>) -> String {
    let week = at.iso_week();
    format!("weekly_digest:{}-W{:02}", week.year(), week.week())
}

/// Enqueue Monday's digest at 01:00 UTC. Other weekdays do nothing.
pub async fn enqueue_weekly_digest(
    pool: &PgPool,
    at: DateTime<Utc>,
) -> anyhow::Result<Option<i64>> {
    if at.weekday() != chrono::Weekday::Mon {
        return Ok(None);
    }
    let run_at = at
        .date_naive()
        .and_hms_opt(1, 0, 0)
        .map(|naive| DateTime::from_naive_utc_and_offset(naive, Utc));
    let key = weekly_digest_dedupe_key(at);
    Ok(jobs::enqueue(pool, "weekly_digest", json!({}), run_at, Some(&key)).await?)
}

/// Dedupe key for one feedback resolution notification.
pub fn feedback_notify_dedupe_key(feedback_id: &str, status: &str) -> String {
    format!("notify_feedback:{feedback_id}:{status}")
}

/// Enqueue the resolution e-mail for one feedback item and status.
pub async fn enqueue_feedback_notify(
    pool: &PgPool,
    feedback_id: &str,
    status: &str,
    at: DateTime<Utc>,
) -> anyhow::Result<Option<i64>> {
    let key = feedback_notify_dedupe_key(feedback_id, status);
    Ok(jobs::enqueue(
        pool,
        "notify_feedback",
        json!({"feedback_id": feedback_id, "status": status}),
        Some(at),
        Some(&key),
    )
    .await?)
}

/// Enqueue the purge job once per UTC day until cancelled.
pub async fn run_scheduler(pool: PgPool, token: CancellationToken) {
    loop {
        if token.is_cancelled() {
            break;
        }

        let now = Utc::now();
        if let Err(err) = enqueue_purge(&pool, now).await {
            tracing::error!(error = %err, "failed to enqueue purge job");
        }
        if let Err(err) = enqueue_purge_auth(&pool, now).await {
            tracing::error!(error = %err, "failed to enqueue purge_auth job");
        }
        if let Err(err) = enqueue_reconcile_all(&pool, now).await {
            tracing::error!(error = %err, "failed to enqueue reconcile_all job");
        }
        if let Err(err) = enqueue_prepaid_expiry_check(&pool, now).await {
            tracing::error!(error = %err, "failed to enqueue prepaid_expiry_check job");
        }
        if let Err(err) = enqueue_trial_reminders(&pool, now).await {
            tracing::error!(error = %err, "failed to enqueue trial_reminders job");
        }
        if let Err(err) = enqueue_rollup(&pool, now).await {
            tracing::error!(error = %err, "failed to enqueue rollup_org_usage job");
        }
        if let Err(err) = enqueue_abuse_scan(&pool, now).await {
            tracing::error!(error = %err, "failed to enqueue abuse_scan job");
        }
        if let Err(err) = enqueue_rollup_metrics(&pool, now).await {
            tracing::error!(error = %err, "failed to enqueue rollup_metrics job");
        }
        if let Err(err) = enqueue_weekly_digest(&pool, now).await {
            tracing::error!(error = %err, "failed to enqueue weekly_digest job");
        }

        let next = next_midnight(now);
        let delay = (next - now)
            .to_std()
            .unwrap_or_else(|_| Duration::from_secs(60));
        sleep_or_cancel(&token, delay).await;
    }
}

fn next_midnight(now: DateTime<Utc>) -> DateTime<Utc> {
    let tomorrow = now
        .date_naive()
        .succ_opt()
        .unwrap_or_else(|| now.date_naive());
    let naive = tomorrow
        .and_hms_opt(0, 0, 0)
        .unwrap_or_else(|| now.naive_utc())
        .with_nanosecond(0)
        .unwrap_or_else(|| now.naive_utc());
    DateTime::from_naive_utc_and_offset(naive, Utc)
}

/// Register the handlers implemented so far.
pub fn register_builtins(registry: &mut JobRegistry) {
    crate::knowledge::jobs::register(registry);

    registry.register("purge", |_job, ctx| async move {
        let jobs_deleted =
            jobs::purge_done(&ctx.pool, Duration::from_secs(7 * 24 * 60 * 60)).await?;
        let logs_deleted = search_logs::purge(&ctx.pool, chrono::Duration::days(30)).await?;
        let events_deleted = usage_events::purge(&ctx.pool, chrono::Duration::days(400)).await?;
        let details_cleared =
            usage_events::purge_details(&ctx.pool, chrono::Duration::days(30)).await?;
        let idempotency_deleted =
            records::purge_idempotency(&ctx.pool, chrono::Duration::days(7)).await?;
        let counters_deleted = rate::purge_expired(&ctx.pool).await?;
        tracing::info!(
            jobs_deleted,
            logs_deleted,
            events_deleted,
            details_cleared,
            idempotency_deleted,
            counters_deleted,
            "purge complete"
        );
        Ok(())
    });
    registry.register("purge_auth", |_job, ctx| async move {
        crate::account::oauth::purge_auth_data(&ctx).await
    });

    registry.register("reconcile_payment", |job, ctx| async move {
        let result = crate::billing::reconcile_payment(&ctx, &job.payload).await;
        if result.is_ok() {
            jobs::release_dedupe_key(&ctx.pool, job.id).await?;
        }
        result
    });
    registry.register("reconcile_all", |_job, ctx| async move {
        crate::billing::reconcile_all(&ctx)
            .await
            .map(|_| ())
            .map_err(anyhow::Error::from)
    });
    registry.register("seat_sync", |job, ctx| async move {
        let org_id = job
            .payload
            .get("org_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("seat_sync job has no org_id"))?;
        let result = crate::billing::seat_sync(&ctx, org_id).await;
        if result.is_ok() {
            jobs::release_dedupe_key(&ctx.pool, job.id).await?;
        }
        result.map_err(anyhow::Error::from)
    });
    registry.register("prepaid_expiry_check", |_job, ctx| async move {
        crate::billing::prepaid_expiry_check(&ctx)
            .await
            .map_err(anyhow::Error::from)
    });
    registry.register("trial_reminders", |_job, ctx| async move {
        crate::billing::trial_reminders(&ctx)
            .await
            .map_err(anyhow::Error::from)
    });
    registry.register("notify", |job, ctx| async move {
        crate::mail::notify(&ctx, &job).await
    });
    registry.register("rollup_org_usage", |job, ctx| async move {
        let day = match job.payload.get("day").and_then(serde_json::Value::as_str) {
            Some(raw) => chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d")?,
            None => crate::usage::default_rollup_day(ctx.clock.now()),
        };
        let written = crate::usage::rollup_day(&ctx, day)
            .await
            .map_err(anyhow::Error::from)?;
        tracing::info!(%day, written, "org usage rollup complete");
        Ok(())
    });
    registry.register("abuse_scan", |job, ctx| async move {
        let day = match job.payload.get("day").and_then(serde_json::Value::as_str) {
            Some(raw) => chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d")?,
            None => ctx.clock.now().date_naive(),
        };
        let report = crate::admin::scan_day(&ctx, day)
            .await
            .map_err(anyhow::Error::from)?;
        tracing::info!(
            %day,
            accounts = report.accounts,
            record_read_signals = report.record_read_signals,
            enumeration_signals = report.enumeration_signals,
            "abuse scan complete"
        );
        Ok(())
    });
    registry.register("rollup_metrics", |job, ctx| async move {
        let day = match job.payload.get("day").and_then(serde_json::Value::as_str) {
            Some(raw) => chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d")?,
            None => ctx.clock.now().date_naive() - chrono::Duration::days(1),
        };
        let written = crate::insights::rollup_day(&ctx, day)
            .await
            .map_err(anyhow::Error::from)?;
        tracing::info!(%day, written, "metrics rollup complete");
        Ok(())
    });
    registry.register("weekly_digest", |_job, ctx| async move {
        crate::insights::weekly_digest(&ctx).await
    });
    registry.register("notify_feedback", |job, ctx| async move {
        crate::mail::notify_feedback(&ctx, &job).await
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff_for_attempts(0), Duration::from_secs(30));
        assert_eq!(backoff_for_attempts(1), Duration::from_secs(60));
        assert_eq!(backoff_for_attempts(2), Duration::from_secs(120));
        assert_eq!(backoff_for_attempts(10), Duration::from_secs(3600));
        assert_eq!(backoff_for_attempts(100), Duration::from_secs(3600));
    }

    #[test]
    fn unknown_kind_is_not_registered() {
        let registry = JobRegistry::new();
        assert!(registry.handler("nope").is_none());
    }

    #[test]
    fn purge_key_uses_utc_date() {
        let at = DateTime::parse_from_rfc3339("2026-11-04T23:59:59Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(purge_dedupe_key(at), "purge:2026-11-04");
    }
}
