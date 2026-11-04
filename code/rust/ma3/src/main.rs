use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use ma3::config::Config;
use ma3::database::Database;
use ma3::reembedding::ReembeddingService;

#[derive(Parser)]
#[command(version, about = "ma3 Rust server and operations")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Validate public configuration without disclosing credentials.
    CheckConfig,
    /// Initialize/upgrade the database schema.
    Migrate,
    /// Run the HTTP server, MCP endpoint and background workers.
    Serve,
    /// Fetch and apply the ma3 client bundle using the Rust runtime.
    Sync {
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        install_dir: Option<String>,
        #[arg(long)]
        state_path: Option<String>,
        #[arg(long)]
        force: bool,
    },
    /// Validate a local client state against the server manifest.
    ClientCheck {
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        install_dir: Option<String>,
        #[arg(long)]
        state_path: Option<String>,
    },
    /// Agent hook gate runtime (reads Cursor hook JSON from stdin).
    Gate,
    /// Durable Batch re-embedding operations.
    Reembed {
        #[command(subcommand)]
        command: ReembedCommand,
    },
}

#[derive(Subcommand)]
enum ReembedCommand {
    /// Create a migration for the configured Flash vector space.
    Start,
    /// Plan deterministic resumable chunks for a migration.
    Plan { migration_id: String },
    /// Submit up to N planned provider batches.
    Submit {
        migration_id: String,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Poll submitted provider batches and ingest completed output.
    Poll { migration_id: String },
    /// Report coverage and job state.
    Status { migration_id: String },
    /// Process the durable incremental outbox.
    Outbox {
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "ma3=info".into()),
        )
        .init();
    let cli = Cli::parse();
    match cli.command {
        Command::Gate => {
            std::process::exit(ma3::sync_client::run_gate());
        }
        Command::Sync {
            base_url,
            install_dir,
            state_path,
            force,
        } => {
            let report = ma3::sync_client::sync_from_env(
                base_url.as_deref(),
                install_dir.as_deref(),
                state_path.as_deref(),
                force,
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Command::ClientCheck {
            base_url,
            install_dir,
            state_path,
        } => {
            let report = ma3::sync_client::check_from_env(
                base_url.as_deref(),
                install_dir.as_deref(),
                state_path.as_deref(),
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if report["update_required"].as_bool().unwrap_or(false) {
                std::process::exit(2);
            }
        }
        Command::CheckConfig => {
            let config = Config::from_env()?;
            println!("{}", serde_json::to_string_pretty(&config.public())?);
        }
        Command::Migrate => {
            let config = Config::from_env()?;
            let db = Database::connect(&config.database_url).await?;
            ma3::schema::initialize(&db).await?;
            println!("database schema initialized");
        }
        Command::Serve => {
            let config = Config::from_env()?;
            ma3::server::serve(config).await?;
        }
        Command::Reembed { command } => {
            let config = Config::from_env()?;
            let db = Database::connect(&config.database_url).await?;
            ma3::schema::initialize(&db).await?;
            let service = ReembeddingService::new(&config, db)?;
            match command {
                ReembedCommand::Start => {
                    let migration = service.create_migration().await?;
                    println!("{}", serde_json::to_string_pretty(&migration)?);
                }
                ReembedCommand::Plan { migration_id } => {
                    let created = service.plan_jobs(&migration_id).await?;
                    println!("planned {created} batch job(s)");
                }
                ReembedCommand::Submit { migration_id, limit } => {
                    let jobs = service.list_jobs(&migration_id).await?;
                    let mut submitted = 0usize;
                    for job in jobs.iter().filter(|job| job["status"] == "planned") {
                        if submitted >= limit {
                            break;
                        }
                        let id = job["id"].as_str().context("job id missing")?;
                        service.submit_job(id).await?;
                        submitted += 1;
                    }
                    println!("submitted {submitted} batch job(s)");
                }
                ReembedCommand::Poll { migration_id } => {
                    for job in service.list_jobs(&migration_id).await? {
                        let id = job["id"].as_str().context("job id missing")?;
                        if job["status"] == "batch_submitting" {
                            let _ = service.submit_job(id).await;
                            if let Some(batch) = service.reconcile_ambiguous(id).await? {
                                println!("adopted stale submitting job {id} as {batch}");
                            }
                        } else if job["status"] == "ambiguous" {
                            if let Some(batch) = service.reconcile_ambiguous(id).await? {
                                println!("adopted ambiguous job {id} as {batch}");
                            }
                        } else {
                            service.poll_job(id).await?;
                        }
                    }
                    let coverage = service.coverage(&migration_id).await?;
                    println!("{}", serde_json::to_string_pretty(&coverage)?);
                }
                ReembedCommand::Status { migration_id } => {
                    let coverage = service.coverage(&migration_id).await?;
                    let jobs = service.list_jobs(&migration_id).await?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "coverage": coverage,
                            "jobs": jobs
                        }))?
                    );
                }
                ReembedCommand::Outbox { limit } => {
                    let processed = service.process_outbox(limit).await?;
                    println!("processed {processed} outbox row(s)");
                }
            }
        }
    }
    Ok(())
}
