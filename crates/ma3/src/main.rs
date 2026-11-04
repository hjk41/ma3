//! ma3 binary: configuration, route assembly, workers and CLI.

use clap::{Parser, Subcommand};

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

fn main() {
    let cli = Cli::parse();
    let name = match cli.command {
        Command::Serve => "serve",
        Command::Migrate => "migrate",
        Command::CheckConfig => "check-config",
        Command::Admin => "admin",
        Command::Reembed => "reembed",
        Command::MigrateV1 => "migrate-v1",
    };
    println!("{name}: not implemented yet");
    std::process::exit(2);
}
