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
    /// Recompute embeddings in bulk.
    Reembed,
    /// One-time v1 to v2 data migration.
    MigrateV1,
}

#[derive(Debug, Subcommand)]
enum AdminCommand {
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
        Command::Admin { command } => match command {
            AdminCommand::Create {
                username,
                password_stdin,
                display_name,
            } => {
                let config = Config::from_env()?;
                admin_create(config, username, password_stdin, display_name).await
            }
        },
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
