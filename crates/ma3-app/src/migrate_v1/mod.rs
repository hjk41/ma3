//! One-time v1 → v2 data migration (`ma3 migrate-v1`).
//!
//! Implements `docs/v2/v1-migration.md` §3 (mapping), §4 (order), §5 (vectors)
//! and §6 (verification). v1 tables are read-only; a rebuild first removes the
//! v2 business rows in FK-safe order.

mod apply;
mod mapping;
mod plan;
mod source;
mod verify;

use std::env;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::context::AppCtx;
use ma3_store::repo::jobs as job_store;

pub use apply::SkippedApiKey;
pub use plan::PlanCounts;
pub use verify::{CheckResult, VerifyReport};

/// Options shared by `run` and `verify`.
#[derive(Debug, Clone)]
pub struct MigrateOptions {
    /// Run steps 1–8 and verification, then roll back.
    pub dry_run: bool,
    /// Allow rebuilding after `cutover_completed`.
    pub force_rebuild: bool,
    /// Environment variable holding the v1 Fernet secret.
    pub v1_key_secret_env: String,
    /// Explicit v1 secret (tests/tools); takes precedence over the env var.
    pub v1_key_secret: Option<String>,
}

impl Default for MigrateOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            force_rebuild: false,
            v1_key_secret_env: "MA3_V1_API_KEY_ENCRYPTION_SECRET".to_owned(),
            v1_key_secret: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationReport {
    pub dry_run: bool,
    pub counts: PlanCounts,
    pub api_keys: apply::ApiKeyResult,
    pub warnings: Vec<String>,
    pub verify: VerifyReport,
}

impl MigrationReport {
    /// True when every verification check passed.
    pub fn passed(&self) -> bool {
        self.verify.passed()
    }
}

fn v1_secret(opts: &MigrateOptions) -> Option<String> {
    opts.v1_key_secret
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            env::var(&opts.v1_key_secret_env)
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
}

/// Run the one-time migration.
///
/// Steps 1–8 run in one transaction. A dry run performs the same work and
/// verification, then rolls back before enqueueing jobs or refreshing views.
pub async fn run(ctx: &AppCtx, opts: MigrateOptions) -> Result<MigrationReport> {
    let mut tx = ctx.pool.begin().await?;

    let cutover: i64 =
        sqlx::query_scalar("SELECT count(*) FROM admin_audit WHERE action = 'cutover_completed'")
            .fetch_one(&mut *tx)
            .await?;
    if cutover > 0 && !opts.force_rebuild {
        anyhow::bail!("v2 has already been cut over; pass --force-rebuild to rebuild from v1");
    }

    let data = source::load(&mut tx).await?;
    let now = ctx.clock.now();
    let plan = plan::build(&data, now)?;

    apply::clear(&mut tx).await?;
    let secret = v1_secret(&opts);
    let api_keys = apply::import(
        &mut tx,
        &plan,
        secret.as_deref(),
        ctx.config.secret_key.as_ref(),
    )
    .await?;

    let mut verified =
        verify::run_on(&mut tx, &data, &plan, ctx, &opts, secret.as_deref(), false).await?;

    if opts.dry_run {
        tx.rollback().await?;
        return Ok(MigrationReport {
            dry_run: true,
            counts: plan.counts,
            api_keys,
            warnings: plan.warnings,
            verify: verified,
        });
    }

    tx.commit().await?;

    // V11 needs committed rows and reads through the pool, so it runs now.
    let v11 = verify::search_check(ctx).await?;
    verify::replace_check(&mut verified, v11);

    let mut publish_jobs = 0;
    let mut embed_jobs = 0;
    for record in &plan.records {
        let key = format!("embed:{}", record.id);
        if job_store::enqueue(
            &ctx.pool,
            "embed_record",
            json!({"record_id": record.id}),
            None,
            Some(&key),
        )
        .await?
        .is_some()
        {
            embed_jobs += 1;
        }
        if record.status == "pending"
            && let Some(run_at) = record.publish_at
        {
            let key = format!("publish:{}", record.id);
            if job_store::enqueue(
                &ctx.pool,
                "publish_pending",
                json!({"record_id": record.id}),
                Some(run_at),
                Some(&key),
            )
            .await?
            .is_some()
            {
                publish_jobs += 1;
            }
        }
    }
    sqlx::query("REFRESH MATERIALIZED VIEW user_reputation")
        .execute(&ctx.pool)
        .await
        .context("cannot refresh user_reputation")?;

    let detail = json!({
        "counts": plan.counts,
        "api_keys_migrated": api_keys.migrated,
        "api_keys_skipped": api_keys.skipped.len(),
        "jobs": {"publish_pending": publish_jobs, "embed_record": embed_jobs},
        "verification_passed": verified.passed(),
    });
    sqlx::query(
        "INSERT INTO admin_audit (actor_id, action, target, detail) \
         VALUES ('system', 'migrate_v1_completed', 'ma3v2', $1)",
    )
    .bind(detail)
    .execute(&ctx.pool)
    .await?;

    Ok(MigrationReport {
        dry_run: false,
        counts: plan.counts,
        api_keys,
        warnings: plan.warnings,
        verify: verified,
    })
}

/// Run the §6 verification checks against already-migrated data.
pub async fn verify(ctx: &AppCtx, opts: &MigrateOptions) -> Result<VerifyReport> {
    let mut conn = ctx.pool.acquire().await?;
    let data = source::load(&mut conn).await?;
    let plan = plan::build(&data, ctx.clock.now())?;
    let secret = v1_secret(opts);
    verify::run_on(&mut conn, &data, &plan, ctx, opts, secret.as_deref(), true).await
}

/// Human-readable report used by the CLI.
pub fn render_human(report: &MigrationReport) -> String {
    let mut out = String::new();
    out.push_str(if report.dry_run {
        "v1 → v2 migration (DRY RUN, rolled back)\n"
    } else {
        "v1 → v2 migration\n"
    });
    out.push_str(&format!(
        "  users: {} (tombstones: {})\n  orgs: {}\n  spaces: {} personal / {} org\n  records: {} migrated, {} pending, {} attestation-only excluded\n  links: {} kept, {} added, {} dropped\n  attestations: {} (votes kept {}, verify pairs {}, conflicts {})\n  api keys: {} migrated, {} skipped\n  vectors: {} copied\n",
        report.counts.users_imported,
        report.counts.tombstones_created,
        report.counts.orgs_imported,
        report.counts.personal_spaces,
        report.counts.org_spaces,
        report.counts.records_migrated,
        report.counts.records_pending,
        report.counts.records_excluded_attestation_only,
        report.counts.links_kept,
        report.counts.links_added,
        report.counts.links_dropped,
        report.counts.attestations,
        report.counts.votes_kept,
        report.counts.verify_pairs,
        report.counts.attestation_conflicts,
        report.api_keys.migrated,
        report.api_keys.skipped.len(),
        report.counts.records_with_embedding,
    ));
    if !report.warnings.is_empty() {
        out.push_str("warnings:\n");
        for warning in &report.warnings {
            out.push_str(&format!("  - {warning}\n"));
        }
    }
    out.push_str(&render_checks(&report.verify));
    out
}

pub fn render_verify_human(report: &VerifyReport) -> String {
    let mut out = String::from("v1 → v2 verification\n");
    out.push_str(&render_checks(report));
    out
}

fn render_checks(report: &VerifyReport) -> String {
    let mut out = String::new();
    out.push_str("checks:\n");
    for check in &report.checks {
        out.push_str(&format!(
            "  [{}] {} — expected: {}, actual: {}\n",
            if check.pass { "PASS" } else { "FAIL" },
            check.id,
            display(&check.expected),
            display(&check.actual),
        ));
    }
    out.push_str(&format!(
        "counts: {}\n",
        serde_json::to_string_pretty(&report.counts).unwrap_or_default()
    ));
    out
}

fn display(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
