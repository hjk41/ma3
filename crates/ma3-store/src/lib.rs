//! Postgres access layer for ma3 2.0.
//!
//! All v2 objects live in schema `ma3v2`; the v1 `public` schema is left
//! untouched (decision L8-2).

pub mod db;
pub mod repo;

/// Result type used by the store layer.
pub type Result<T> = std::result::Result<T, sqlx::Error>;

/// Embedded migrations (compiled from `crates/ma3-store/migrations`).
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Number of embedded migrations.
pub fn migration_count() -> i64 {
    MIGRATOR.iter().count() as i64
}

/// Highest embedded migration version.
pub fn latest_migration_version() -> i64 {
    MIGRATOR.iter().map(|m| m.version).max().unwrap_or(0)
}

/// Create the `ma3v2` schema (if needed) and apply all pending migrations.
///
/// The schema is created and `search_path` set on the same pooled connection
/// that runs the migrator, so the `_sqlx_migrations` bookkeeping table also
/// lives in `ma3v2` even when the caller's URL does not set `search_path`.
pub async fn migrate(pool: &sqlx::PgPool) -> Result<()> {
    let mut conn = pool.acquire().await?;
    sqlx::query("CREATE SCHEMA IF NOT EXISTS ma3v2")
        .execute(&mut *conn)
        .await?;
    sqlx::query("SET search_path TO ma3v2, public")
        .execute(&mut *conn)
        .await?;
    MIGRATOR
        .run(&mut *conn)
        .await
        .map_err(|e| sqlx::Error::Migrate(Box::new(e)))?;
    Ok(())
}
