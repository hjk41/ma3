//! Daily metric snapshots that outlive query-log retention (architecture §7.4).

use chrono::NaiveDate;
use sqlx::PgPool;

use crate::Result;

/// One daily metric value.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct DailyMetric {
    pub day: NaiveDate,
    pub metric: String,
    pub value: f64,
}

/// Insert or replace one metric for a day.
pub async fn upsert(pool: &PgPool, day: NaiveDate, metric: &str, value: f64) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO metrics_daily (day, metric, value)
        VALUES ($1, $2, $3)
        ON CONFLICT (day, metric) DO UPDATE SET value = EXCLUDED.value
        "#,
    )
    .bind(day)
    .bind(metric)
    .bind(value)
    .execute(pool)
    .await?;
    Ok(())
}

/// Metrics for an inclusive day range, ordered by day and name.
pub async fn range(pool: &PgPool, from: NaiveDate, to: NaiveDate) -> Result<Vec<DailyMetric>> {
    sqlx::query_as::<_, DailyMetric>(
        r#"
        SELECT day, metric, value
        FROM metrics_daily
        WHERE day >= $1 AND day <= $2
        ORDER BY day, metric
        "#,
    )
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
}
