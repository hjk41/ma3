//! Per-account rolling-minute admission shared by every process and credential.
//!
//! The limit is deliberately account-scoped, not key-scoped: API keys, OAuth
//! tokens, browser sessions and blue/green Rust slots for the same account all
//! consume one rolling 60-second window. The first statement in each transaction
//! touches a per-account lock row, so PostgreSQL serializes only that account
//! and SQLite serializes writers. No process-local buckets are used.
use crate::database::{Backend, Database};
use anyhow::{Result, ensure};
use serde::Serialize;
use sqlx::Row;

pub const WINDOW_MS: i64 = 60_000;

#[derive(Clone)]
pub struct AccountRateLimiter {
    db: Database,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Admission {
    pub allowed: bool,
    pub limit: u32,
    pub remaining: u32,
    pub retry_after_ms: u64,
    pub window_ms: u64,
}

impl AccountRateLimiter {
    pub async fn new(db: Database) -> Result<Self> {
        let blob = db.sql(
            "CREATE TABLE IF NOT EXISTS account_rate_locks (
               account_id TEXT PRIMARY KEY,
               touched_at_ms BIGINT NOT NULL
             )",
        );
        sqlx::query(&blob).execute(&db.pool).await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS account_rate_admissions (
               account_id TEXT NOT NULL,
               admitted_at_ms BIGINT NOT NULL
             )",
        )
        .execute(&db.pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_account_rate_admissions
             ON account_rate_admissions(account_id, admitted_at_ms)",
        )
        .execute(&db.pool)
        .await?;
        Ok(Self { db })
    }

    pub async fn admit(&self, account_id: &str, limit: u32) -> Result<Admission> {
        self.admit_at(account_id, limit, None).await
    }

    pub async fn admit_at(
        &self,
        account_id: &str,
        limit: u32,
        test_clock: Option<i64>,
    ) -> Result<Admission> {
        ensure!(
            !account_id.is_empty() && account_id != "anonymous",
            "rate admission requires an authenticated account"
        );
        ensure!(limit >= 1, "per-minute limit must be at least 1");

        let mut transaction = self.db.pool.begin().await?;
        sqlx::query(&self.db.sql(
            "INSERT INTO account_rate_locks(account_id,touched_at_ms) VALUES (?,0)
             ON CONFLICT(account_id) DO UPDATE SET touched_at_ms=account_rate_locks.touched_at_ms",
        ))
        .bind(account_id)
        .execute(&mut *transaction)
        .await?;

        if self.db.backend == Backend::Postgres {
            sqlx::query("SELECT account_id FROM account_rate_locks WHERE account_id=$1 FOR UPDATE")
                .bind(account_id)
                .fetch_one(&mut *transaction)
                .await?;
        }

        let now: i64 = match test_clock {
            Some(now) => now,
            None => sqlx::query_scalar(self.db.clock_ms_sql())
                .fetch_one(&mut *transaction)
                .await?,
        };

        sqlx::query(&self.db.sql(
            "DELETE FROM account_rate_admissions WHERE account_id=? AND admitted_at_ms<=?",
        ))
        .bind(account_id)
        .bind(now - WINDOW_MS)
        .execute(&mut *transaction)
        .await?;

        let row = sqlx::query(&self.db.sql(
            "SELECT COUNT(*) AS n, MIN(admitted_at_ms) AS oldest
             FROM account_rate_admissions WHERE account_id=?",
        ))
        .bind(account_id)
        .fetch_one(&mut *transaction)
        .await?;
        let used: i64 = row.try_get("n")?;
        let decision = if used >= limit as i64 {
            let oldest: i64 = row.try_get("oldest")?;
            Admission {
                allowed: false,
                limit,
                remaining: 0,
                retry_after_ms: (oldest + WINDOW_MS - now).max(1) as u64,
                window_ms: WINDOW_MS as u64,
            }
        } else {
            sqlx::query(&self.db.sql(
                "INSERT INTO account_rate_admissions(account_id,admitted_at_ms) VALUES (?,?)",
            ))
            .bind(account_id)
            .bind(now)
            .execute(&mut *transaction)
            .await?;
            Admission {
                allowed: true,
                limit,
                remaining: limit - used as u32 - 1,
                retry_after_ms: 0,
                window_ms: WINDOW_MS as u64,
            }
        };
        transaction.commit().await?;
        Ok(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::SecretString;
    use std::sync::Arc;

    #[tokio::test]
    async fn per_minute_boundary_uses_a_true_rolling_window() {
        let db = Database::connect(&SecretString::from("sqlite::memory:".to_owned()))
            .await
            .unwrap();
        let limiter = AccountRateLimiter::new(db).await.unwrap();
        for _ in 0..60 {
            assert!(limiter.admit_at("user:a", 60, Some(999)).await.unwrap().allowed);
        }
        // Same minute boundary must not permit a fixed-window double burst.
        assert!(!limiter.admit_at("user:a", 60, Some(60_000)).await.unwrap().allowed);
        assert!(!limiter.admit_at("user:a", 60, Some(60_998)).await.unwrap().allowed);
        assert!(limiter.admit_at("user:a", 60, Some(60_999)).await.unwrap().allowed);
        assert!(limiter.admit_at("user:b", 60, Some(60_000)).await.unwrap().allowed);
    }

    #[tokio::test]
    async fn plan_limits_are_enforced_per_account() {
        let db = Database::connect(&SecretString::from("sqlite::memory:".to_owned()))
            .await
            .unwrap();
        let limiter = AccountRateLimiter::new(db).await.unwrap();
        for _ in 0..300 {
            assert!(limiter.admit_at("org:team", 300, Some(1)).await.unwrap().allowed);
        }
        assert!(!limiter.admit_at("org:team", 300, Some(1)).await.unwrap().allowed);
        for _ in 0..120 {
            assert!(limiter.admit_at("org:team-stub", 120, Some(1)).await.unwrap().allowed);
        }
        assert!(!limiter.admit_at("org:team-stub", 120, Some(1)).await.unwrap().allowed);
    }

    #[test]
    fn plan_defaults_match_the_existing_plans_table() {
        assert_eq!(crate::config::DEFAULT_PLAN_RPM, &[("free", 60), ("pro", 120), ("team", 300), ("team_stub", 120)]);
    }

    #[tokio::test]
    async fn concurrent_instances_share_exactly_the_account_limit() {
        let directory = tempfile::tempdir().unwrap();
        let url = SecretString::from(format!(
            "sqlite:///{}",
            directory.path().join("rate.db").display()
        ));
        let a = Arc::new(
            AccountRateLimiter::new(Database::connect(&url).await.unwrap())
                .await
                .unwrap(),
        );
        let b = Arc::new(
            AccountRateLimiter::new(Database::connect(&url).await.unwrap())
                .await
                .unwrap(),
        );
        let mut tasks = Vec::new();
        for i in 0..128 {
            let limiter = if i % 2 == 0 { a.clone() } else { b.clone() };
            tasks.push(tokio::spawn(async move {
                limiter
                    .admit_at("same-account-across-keys-and-slots", 60, Some(10_000))
                    .await
                    .unwrap()
                    .allowed
            }));
        }
        let mut allowed = 0;
        for task in tasks {
            allowed += usize::from(task.await.unwrap());
        }
        assert_eq!(allowed, 60);
    }
}
