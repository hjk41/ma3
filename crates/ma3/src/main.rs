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
    MigrateV1,
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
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
        Command::MigrateV1 => {
            println!("migrate-v1: not implemented yet");
            std::process::exit(2);
        }
    }
}
