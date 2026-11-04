//! Connection pool setup and health checks.

use std::time::Duration;

use serde::Serialize;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::Result;

/// Health snapshot used by `/readyz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Readiness {
    /// The database accepted a query.
    pub db_ok: bool,
    /// Number of successfully applied migrations visible in `ma3v2`.
    pub migrations_applied: i64,
    /// Highest successfully applied migration version.
    pub latest_version: i64,
}

/// Build a pool that always runs with `search_path=ma3v2,public`, regardless
/// of whether the supplied URL already carries that option.
pub async fn connect(url: &str, max_conns: u32) -> Result<PgPool> {
    let options: PgConnectOptions = url.parse()?;
    let options = options
        .application_name("ma3")
        .options([("search_path", "ma3v2,public")]);

    PgPoolOptions::new()
        .max_connections(max_conns.max(1))
        .acquire_timeout(Duration::from_secs(10))
        .idle_timeout(Some(Duration::from_secs(600)))
        .max_lifetime(Some(Duration::from_secs(1800)))
        .connect_with(options)
        .await
}

/// Check database connectivity and migration progress.
///
/// A reachable database with no `ma3v2._sqlx_migrations` table is reported as
/// healthy-but-unmigrated rather than as an error, so `/readyz` can answer 503.
pub async fn readiness(pool: &PgPool) -> Result<Readiness> {
    let migrations_table_exists = sqlx::query_scalar!(
        r#"SELECT to_regclass('ma3v2._sqlx_migrations') IS NOT NULL AS "exists!""#
    )
    .fetch_one(pool)
    .await?;

    if !migrations_table_exists {
        return Ok(Readiness {
            db_ok: true,
            migrations_applied: 0,
            latest_version: 0,
        });
    }

    let row = sqlx::query!(
        r#"
        SELECT
            count(*) FILTER (WHERE success) AS "migrations_applied!",
            COALESCE(max(version) FILTER (WHERE success), 0) AS "latest_version!"
        FROM ma3v2._sqlx_migrations
        "#
    )
    .fetch_one(pool)
    .await?;

    Ok(Readiness {
        db_ok: true,
        migrations_applied: row.migrations_applied,
        latest_version: row.latest_version,
    })
}
