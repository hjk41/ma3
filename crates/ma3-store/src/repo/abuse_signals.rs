//! Abuse signals produced by the daily `abuse_scan` job (architecture §8.4).
//!
//! Signals are advisory. Nothing here bans or throttles an account.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use sqlx::PgPool;

use crate::Result;

/// Reads and searches observed for one account on one day.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ActivityRow {
    pub user_id: String,
    /// Number of Commons record ids returned (duplicates counted once per read).
    pub commons_reads: i64,
    /// Distinct Commons record ids returned.
    pub distinct_commons: i64,
    /// Number of searches logged.
    pub searches: i64,
}

/// One stored signal.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct AbuseSignalRow {
    pub id: String,
    pub user_id: String,
    pub day: NaiveDate,
    pub kind: String,
    pub metric: i64,
    pub detail: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Per-user Commons reads and searches inside `[start, end)`.
pub async fn activity(
    pool: &PgPool,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<Vec<ActivityRow>> {
    sqlx::query_as::<_, ActivityRow>(
        r#"
        SELECT sl.user_id,
               count(r.id) FILTER (WHERE s.kind = 'commons')::bigint AS commons_reads,
               count(DISTINCT r.id) FILTER (WHERE s.kind = 'commons')::bigint
                 AS distinct_commons,
               count(DISTINCT sl.id)::bigint AS searches
        FROM search_logs sl
        LEFT JOIN LATERAL unnest(sl.result_ids) AS rid(record_id) ON true
        LEFT JOIN records r ON r.id = rid.record_id
        LEFT JOIN spaces s ON s.id = r.space_id
        WHERE sl.created_at >= $1 AND sl.created_at < $2
        GROUP BY sl.user_id
        "#,
    )
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await
}

/// Insert or refresh one signal for a user/day/kind.
///
/// The unique key keeps the scan idempotent: a rerun on the same day updates
/// the metric instead of adding a duplicate row.
#[allow(clippy::too_many_arguments)]
pub async fn upsert(
    pool: &PgPool,
    id: &str,
    user_id: &str,
    day: NaiveDate,
    kind: &str,
    metric: i64,
    detail: &Value,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO abuse_signals
            (id, user_id, day, kind, metric, detail, created_at, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $7)
        ON CONFLICT (user_id, day, kind) DO UPDATE
          SET metric = EXCLUDED.metric,
              detail = EXCLUDED.detail,
              updated_at = EXCLUDED.updated_at
        "#,
    )
    .bind(id)
    .bind(user_id)
    .bind(day)
    .bind(kind)
    .bind(metric)
    .bind(detail)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Every signal on a given day, newest first.
pub async fn for_day(pool: &PgPool, day: NaiveDate) -> Result<Vec<AbuseSignalRow>> {
    sqlx::query_as::<_, AbuseSignalRow>(
        r#"
        SELECT id, user_id, day, kind, metric, detail, created_at, updated_at
        FROM abuse_signals
        WHERE day = $1
        ORDER BY created_at DESC, id
        "#,
    )
    .bind(day)
    .fetch_all(pool)
    .await
}

/// All signals for a user, newest first.
pub async fn for_user(pool: &PgPool, user_id: &str) -> Result<Vec<AbuseSignalRow>> {
    sqlx::query_as::<_, AbuseSignalRow>(
        r#"
        SELECT id, user_id, day, kind, metric, detail, created_at, updated_at
        FROM abuse_signals
        WHERE user_id = $1
        ORDER BY day DESC, kind
        "#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
}

/// Signal counts for a set of users, newest signal day and kinds.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct UserSignalSummary {
    pub user_id: String,
    pub count: i64,
    pub latest_day: Option<NaiveDate>,
    pub kinds: Vec<String>,
}

/// Summaries for many users in one query.
pub async fn summaries(pool: &PgPool, user_ids: &[String]) -> Result<Vec<UserSignalSummary>> {
    if user_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, UserSignalSummary>(
        r#"
        SELECT user_id,
               count(*)::bigint AS count,
               max(day) AS latest_day,
               array_agg(DISTINCT kind ORDER BY kind) AS kinds
        FROM abuse_signals
        WHERE user_id = ANY($1)
        GROUP BY user_id
        "#,
    )
    .bind(user_ids)
    .fetch_all(pool)
    .await
}
