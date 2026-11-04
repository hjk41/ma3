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
    Admin,
    /// Recompute embeddings in bulk.
    Reembed,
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
    let pool = ma3_store::db::connect(&config.database_url, 4).await?;
    let ctx = ma3_app::context::AppCtx {
        pool,
        clock: Arc::new(ma3_app::ports::SystemClock),
        config: Arc::new(config.app_config()?),
        embedder: None,
        idp: None,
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
            server::init_tracing(config.log_format_json);
            server::serve(config).await
        }
        Command::Admin => {
            println!("admin: not implemented yet");
            std::process::exit(2);
        }
        Command::Reembed => {
            println!("reembed: not implemented yet");
            std::process::exit(2);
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
