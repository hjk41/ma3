//! ma3 binary: configuration, route assembly, workers and CLI.

use clap::{Parser, Subcommand};
use ma3::config::Config;
use ma3::server;

#[derive(Debug, Parser)]
#[command(name = "ma3", version, about = "ma3 2.0 server")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start the HTTP server and background workers.
    Serve,
    /// Run schema migrations.
    Migrate,
    /// Validate configuration and print it with secrets redacted.
    CheckConfig,
    /// Administrative commands.
    Admin {
        #[command(subcommand)]
        command: AdminCommand,
    },
    /// Evaluate retrieval on `search_judgments` (nDCG@5, hit rate).
    Eval {
        /// Baseline report (JSON produced by `ma3 eval --json`).
        #[arg(long)]
        baseline: Option<std::path::PathBuf>,
        /// Maximum allowed drop of any mean before exiting with code 2.
        #[arg(long, default_value_t = 0.02)]
        max_drop: f64,
        /// Enable the vector channel for this run.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        vector: bool,
        /// Enable the trigram channel for this run.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        trigram: bool,
        /// Enable the identifier channel for this run.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        identifier: bool,
        /// Candidate vector absolute threshold.
        #[arg(long)]
        vector_floor: Option<f64>,
        /// Candidate vector relative threshold.
        #[arg(long)]
        vector_relative: Option<f64>,
        /// Candidate trigram absolute threshold.
        #[arg(long)]
        trigram_floor: Option<f64>,
        /// Candidate trigram relative threshold.
        #[arg(long)]
        trigram_relative: Option<f64>,
        /// Print the report as versioned JSON.
        #[arg(long)]
        json: bool,
    },
    /// Recompute embeddings in bulk.
    Reembed {
        /// Re-embed every record instead of only stale ones.
        #[arg(long, conflicts_with = "stale")]
        all: bool,
        /// Only re-embed stale records (the default).
        #[arg(long)]
        stale: bool,
        /// Number of record ids to load per batch.
        #[arg(long, default_value_t = 50)]
        batch: usize,
    },
    /// One-time v1 to v2 data migration.
    MigrateV1 {
        /// Run the migration in a transaction and roll it back.
        #[arg(long)]
        dry_run: bool,
        /// Only run the verification checks against already-migrated data.
        #[arg(long)]
        verify_only: bool,
        /// Rebuild even if a previous cutover is recorded.
        #[arg(long)]
        force_rebuild: bool,
        /// Environment variable holding the v1 Fernet secret.
        #[arg(long, default_value = "MA3_V1_API_KEY_ENCRYPTION_SECRET")]
        v1_key_secret_env: String,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum AdminCommand {
    /// Backfill organization usage rollups for an inclusive date range.
    Rollup {
        #[arg(long)]
        from: chrono::NaiveDate,
        #[arg(long)]
        to: chrono::NaiveDate,
    },
    /// Create a local account (self-host) and print its user id.
    Create {
        #[arg(long)]
        username: String,
        #[arg(long)]
        password_stdin: bool,
        #[arg(long)]
        display_name: Option<String>,
    },
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

async fn run_migrate_v1(
    dry_run: bool,
    verify_only: bool,
    force_rebuild: bool,
    v1_key_secret_env: String,
    json_output: bool,
) -> anyhow::Result<()> {
    use std::sync::Arc;

    let config = Config::from_env()?;
    config.require_secret_key()?;
    let pool = ma3_store::db::connect(&config.database_url, 4).await?;
    let ctx = ma3_app::context::AppCtx {
        pool,
        clock: Arc::new(ma3_app::ports::SystemClock),
        config: Arc::new(config.app_config()?),
        embedder: ma3::server::build_embedder(&config),
        idp: None,
        payment: ma3::server::build_payment(&config),
        mailer: ma3::server::build_mailer(&config)?,
        cache: Arc::new(ma3_app::context::MemoryCache::default()),
    };
    let opts = ma3_app::migrate_v1::MigrateOptions {
        dry_run,
        force_rebuild,
        v1_key_secret_env,
        v1_key_secret: None,
    };

    if verify_only {
        let report = ma3_app::migrate_v1::verify(&ctx, &opts).await?;
        if json_output {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{}", ma3_app::migrate_v1::render_verify_human(&report));
        }
        if !report.passed() {
            std::process::exit(1);
        }
        return Ok(());
    }

    let report = ma3_app::migrate_v1::run(&ctx, opts).await?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", ma3_app::migrate_v1::render_human(&report));
    }
    if !report.passed() {
        std::process::exit(1);
    }
    Ok(())
}

async fn run() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::CheckConfig => {
            let config = Config::from_env()?;
            if config.secret_key.is_none() {
                eprintln!("warning: MA3_SECRET_KEY is not set (required for serve and migrate-v1)");
            }
            println!("{}", serde_json::to_string_pretty(&config.redacted())?);
            Ok(())
        }
        Command::Migrate => {
            let config = Config::from_env()?;
            let pool = ma3_store::db::connect(&config.database_url, 1).await?;
            ma3_store::migrate(&pool).await?;
            println!("migrations applied");
            Ok(())
        }
        Command::Serve => {
            let config = Config::from_env()?;
            config.require_secret_key()?;
            server::init_tracing(config.log_format_json);
            server::serve(config).await
        }
        Command::Admin { command } => match command {
            AdminCommand::Rollup { from, to } => {
                let config = Config::from_env()?;
                admin_rollup(config, from, to).await
            }
            AdminCommand::Create {
                username,
                password_stdin,
                display_name,
            } => {
                let config = Config::from_env()?;
                admin_create(config, username, password_stdin, display_name).await
            }
        },
        Command::Eval {
            baseline,
            max_drop,
            vector,
            trigram,
            identifier,
            vector_floor,
            vector_relative,
            trigram_floor,
            trigram_relative,
            json,
        } => {
            let config = Config::from_env()?;
            let default = ma3_app::knowledge::RetrievalConfig::default();
            run_eval(
                config,
                baseline,
                max_drop,
                ma3_app::knowledge::RetrievalConfig {
                    vector_enabled: vector,
                    trigram_enabled: trigram,
                    identifier_enabled: identifier,
                    vector_floor: vector_floor.unwrap_or(default.vector_floor),
                    vector_relative: vector_relative.unwrap_or(default.vector_relative),
                    trigram_floor: trigram_floor.unwrap_or(default.trigram_floor),
                    trigram_relative: trigram_relative.unwrap_or(default.trigram_relative),
                },
                json,
            )
            .await
        }
        Command::Reembed { all, stale, batch } => {
            let config = Config::from_env()?;
            reembed(config, all && !stale, batch).await
        }
        Command::MigrateV1 {
            dry_run,
            verify_only,
            force_rebuild,
            v1_key_secret_env,
            json,
        } => run_migrate_v1(dry_run, verify_only, force_rebuild, v1_key_secret_env, json).await,
    }
}

async fn run_eval(
    config: Config,
    baseline: Option<std::path::PathBuf>,
    max_drop: f64,
    retrieval: ma3_app::knowledge::RetrievalConfig,
    json_output: bool,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        max_drop.is_finite() && (0.0..=1.0).contains(&max_drop),
        "--max-drop must be a finite number between 0 and 1"
    );
    retrieval
        .validate()
        .map_err(|fields| anyhow::anyhow!("{}", format_fields(&fields)))?;
    let pool = ma3_store::db::connect(&config.database_url, 2).await?;
    let mut ctx = ma3_app::context::AppCtx::new(pool).with_config(config.app_config()?);
    if let Some(embedder) = ma3::server::build_embedder(&config) {
        ctx = ctx.with_embedder(embedder);
    }
    let run = ma3_app::eval::run_experiment(&ctx, retrieval)
        .await
        .map_err(|error| anyhow::anyhow!("{}", eval_error(&error)))?;
    let report = &run.report;

    let baseline_report = match &baseline {
        Some(path) => {
            let raw = std::fs::read_to_string(path)
                .map_err(|error| anyhow::anyhow!("read {}: {error}", path.display()))?;
            Some(serde_json::from_str::<ma3_app::eval::EvalRunReport>(&raw).map_err(
                |error| {
                    anyhow::anyhow!(
                        "parse {}: {error}; this is not a versioned report, rebuild the baseline with `ma3 eval --json`",
                        path.display()
                    )
                },
            )?)
        }
        None => None,
    };

    let metric = |value: Option<f64>| {
        value
            .map(|value| format!("{value:.4}"))
            .unwrap_or_else(|| "-".to_owned())
    };
    let flag = |value: Option<bool>| match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "-",
    };
    if json_output {
        println!("{}", serde_json::to_string_pretty(&run)?);
    } else {
        println!(
            "format={} generated={} code={} embedder={:?} config={:?}",
            run.format_version, run.generated_at, run.code_version, run.embedder, run.retrieval
        );
        println!(
            "dataset={} corpus={} stable={} complete={} degraded={}",
            run.dataset_fingerprint, run.corpus_fingerprint, run.stable, run.complete, run.degraded
        );
        for row in &report.queries {
            println!(
                "{}\texpectation={}\tnDCG@5={}\thit={}\tcoverage={}\tno_match_failure={}\tjudgments={}",
                row.query,
                row.expectation,
                metric(row.ndcg5),
                flag(row.hit),
                metric(row.coverage),
                flag(row.no_match_false_return),
                row.judgments
            );
        }
        println!(
            "positive cases={}\tmean nDCG@5={}\thit rate={}\ttop-5 coverage={}",
            report.positive_cases,
            metric(report.mean_ndcg5),
            metric(report.hit_rate),
            metric(report.top5_coverage)
        );
        println!(
            "no-match cases={}\tfalse-return rate={}\tpending cases={}\tneeds review={}",
            report.no_match_cases,
            metric(report.no_match_false_return_rate),
            report.pending_cases,
            report.needs_review_cases
        );
        if report.pending_cases > 0 || report.needs_review_cases > 0 {
            eprintln!(
                "warning: {} pending and {} needs-review case(s) were excluded; add labels, explicit expectations, or re-confirm stale records",
                report.pending_cases, report.needs_review_cases
            );
        }
    }

    if let Some(baseline_report) = baseline_report {
        let comparison = ma3_app::eval::compare_runs(
            &run,
            &baseline_report,
            ma3_app::eval::EvalOptions { max_drop },
        );
        for difference in &comparison.expected_differences {
            eprintln!("expected experiment difference: {difference}");
        }
        if !comparison.valid {
            for reason in &comparison.invalid_reasons {
                eprintln!("invalid comparison: {reason}");
            }
            std::process::exit(2);
        }
        for regression in &comparison.regressions {
            let current = regression.current.unwrap_or_default();
            let baseline = regression.baseline.unwrap_or_default();
            if regression.higher_is_better {
                eprintln!(
                    "regression: {} {:.4} < baseline {:.4} (max drop {:.4})",
                    regression.metric, current, baseline, max_drop
                );
            } else {
                eprintln!(
                    "regression: {} {:.4} > baseline {:.4} (max increase {:.4})",
                    regression.metric, current, baseline, max_drop
                );
            }
        }
        if !comparison.regressions.is_empty() {
            std::process::exit(2);
        }
    }
    Ok(())
}

fn format_fields(fields: &[ma3_core::validate::FieldError]) -> String {
    fields
        .iter()
        .map(|field| format!("{}: {}", field.field, field.message))
        .collect::<Vec<_>>()
        .join("; ")
}

fn eval_error(error: &ma3_app::error::AppError) -> String {
    match error {
        ma3_app::error::AppError::Validation(fields) => fields
            .iter()
            .map(|field| format!("{}: {}", field.field, field.message))
            .collect::<Vec<_>>()
            .join("; "),
        other => other.to_string(),
    }
}

async fn reembed(config: Config, all: bool, batch: usize) -> anyhow::Result<()> {
    anyhow::ensure!(
        config.embedding.is_some(),
        "no embedding provider configured; set MA3_EMBEDDING_BASE_URL/_API_KEY/_MODEL/_DIM"
    );
    anyhow::ensure!(batch > 0, "--batch must be greater than zero");

    let pool = ma3_store::db::connect(&config.database_url, 2).await?;
    let mut after: Option<String> = None;
    let mut queued = 0usize;
    let mut already_queued = 0usize;
    let batch = i64::try_from(batch).unwrap_or(i64::MAX);

    loop {
        let ids =
            ma3_store::repo::records::reembed_targets(&pool, all, after.as_deref(), batch).await?;
        if ids.is_empty() {
            break;
        }
        for id in &ids {
            let key = format!("embed:{id}");
            if ma3_store::repo::jobs::enqueue(
                &pool,
                "embed_record",
                serde_json::json!({"record_id": id}),
                None,
                Some(&key),
            )
            .await?
            .is_some()
            {
                queued += 1;
            } else {
                already_queued += 1;
            }
        }
        after = ids.last().cloned();
    }

    println!(
        "reembed: queued {queued} embed_record job(s) ({} scope); {already_queued} already queued",
        if all { "all" } else { "stale" }
    );
    Ok(())
}

async fn admin_rollup(
    config: Config,
    from: chrono::NaiveDate,
    to: chrono::NaiveDate,
) -> anyhow::Result<()> {
    anyhow::ensure!(from <= to, "--from must not be after --to");
    let pool = ma3_store::db::connect(&config.database_url, 2).await?;
    let ctx = ma3_app::context::AppCtx::new(pool).with_config(config.app_config()?);
    let written = ma3_app::usage::rollup_range(&ctx, from, to)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    println!("rollup: wrote {written} organization-day row(s) for {from}..={to}");
    Ok(())
}

async fn admin_create(
    config: Config,
    username: String,
    password_stdin: bool,
    display_name: Option<String>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        password_stdin,
        "pass the password on stdin with --password-stdin"
    );
    let mut password = String::new();
    std::io::BufRead::read_line(&mut std::io::stdin().lock(), &mut password)?;
    let password = password.trim_end_matches(['\r', '\n']);
    anyhow::ensure!(!password.is_empty(), "password must not be empty");

    let pool = ma3_store::db::connect(&config.database_url, 1).await?;
    let ctx = ma3_app::context::AppCtx::new(pool).with_config(config.app_config()?);
    let user_id = ma3_app::account::create_local_user(
        &ctx,
        &username,
        password,
        display_name.as_deref().unwrap_or(&username),
        false,
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?;

    println!("{user_id}");
    println!("Add {user_id} to MA3_ADMIN_USER_IDS to grant platform administrator access.");
    Ok(())
}
