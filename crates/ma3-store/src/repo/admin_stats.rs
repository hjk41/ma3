//! Read-only queries behind the platform operations dashboard (`/admin`).

use chrono::{DateTime, NaiveDate, Utc};
use sqlx::PgPool;

use crate::Result;

/// User totals and 7-day activity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UserActivity {
    pub total: i64,
    pub new_7d: i64,
    pub active_search_7d: i64,
    pub active_write_7d: i64,
}

/// One day of write/search counts.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct DayActivity {
    pub day: NaiveDate,
    pub writes: i64,
    pub searches: i64,
}

/// Record count grouped by space kind and status.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SpaceStatusCount {
    pub kind: String,
    pub status: String,
    pub count: i64,
}

/// Job counts grouped by kind.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct JobKindCount {
    pub kind: String,
    pub pending: i64,
    pub dead: i64,
}

/// Embedding queue depth and age of the oldest outstanding job.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct EmbeddingQueue {
    pub pending: i64,
    pub oldest_pending_at: Option<DateTime<Utc>>,
}

/// Payment webhook events in the last 24 hours.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct WebhookCounts {
    pub received: i64,
    pub errored: i64,
}

/// The inputs needed to derive one organization's state.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct OrgStateInput {
    pub trial_ends_at: Option<DateTime<Utc>>,
    pub plan: Option<String>,
    pub billing_mode: Option<String>,
    pub status: Option<String>,
    pub current_period_end: Option<DateTime<Utc>>,
}

/// Totals for users and their recent activity.
pub async fn user_activity(pool: &PgPool, now: DateTime<Utc>) -> Result<UserActivity> {
    let since = now - chrono::Duration::days(7);
    let row = sqlx::query_as::<_, (i64, i64, i64, i64)>(
        r#"
        SELECT
          (SELECT count(*)::bigint FROM users) AS total,
          (SELECT count(*)::bigint FROM users WHERE created_at >= $1) AS new_7d,
          (SELECT count(DISTINCT user_id)::bigint FROM search_logs
           WHERE created_at >= $1) AS active_search_7d,
          (SELECT count(DISTINCT author_id)::bigint FROM records
           WHERE created_at >= $1) AS active_write_7d
        "#,
    )
    .bind(since)
    .fetch_one(pool)
    .await?;
    Ok(UserActivity {
        total: row.0,
        new_7d: row.1,
        active_search_7d: row.2,
        active_write_7d: row.3,
    })
}

/// Writes and searches for each of the last `days` days, including empty days.
pub async fn daily_activity(
    pool: &PgPool,
    now: DateTime<Utc>,
    days: i32,
) -> Result<Vec<DayActivity>> {
    let end = now.date_naive();
    let start = end - chrono::Duration::days(i64::from(days.max(1)) - 1);
    sqlx::query_as::<_, DayActivity>(
        r#"
        WITH days AS (
            SELECT generate_series($1::date, $2::date, interval '1 day')::date AS day
        ),
        writes AS (
            SELECT created_at::date AS day, count(*)::bigint AS count
            FROM records WHERE created_at::date >= $1::date
            GROUP BY 1
        ),
        searches AS (
            SELECT created_at::date AS day, count(*)::bigint AS count
            FROM search_logs WHERE created_at::date >= $1::date
            GROUP BY 1
        )
        SELECT d.day, COALESCE(w.count, 0) AS writes, COALESCE(s.count, 0) AS searches
        FROM days d
        LEFT JOIN writes w ON w.day = d.day
        LEFT JOIN searches s ON s.day = d.day
        ORDER BY d.day
        "#,
    )
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await
}

/// Record counts grouped by space kind and lifecycle status.
pub async fn records_by_space_and_status(pool: &PgPool) -> Result<Vec<SpaceStatusCount>> {
    sqlx::query_as::<_, SpaceStatusCount>(
        r#"
        SELECT s.kind, r.status, count(*)::bigint AS count
        FROM records r
        JOIN spaces s ON s.id = r.space_id
        GROUP BY s.kind, r.status
        ORDER BY s.kind, r.status
        "#,
    )
    .fetch_all(pool)
    .await
}

/// Outstanding and dead jobs grouped by kind.
pub async fn jobs_by_kind(pool: &PgPool) -> Result<Vec<JobKindCount>> {
    sqlx::query_as::<_, JobKindCount>(
        r#"
        SELECT kind,
               count(*) FILTER (WHERE done_at IS NULL)::bigint AS pending,
               count(*) FILTER (WHERE done_at IS NOT NULL AND last_error IS NOT NULL)::bigint
                 AS dead
        FROM jobs
        GROUP BY kind
        ORDER BY kind
        "#,
    )
    .fetch_all(pool)
    .await
}

/// Embedding queue depth and the age of its oldest pending job.
pub async fn embedding_queue(pool: &PgPool) -> Result<EmbeddingQueue> {
    sqlx::query_as::<_, EmbeddingQueue>(
        r#"
        SELECT count(*)::bigint AS pending,
               min(created_at) AS oldest_pending_at
        FROM jobs
        WHERE kind = 'embed_record' AND done_at IS NULL
        "#,
    )
    .fetch_one(pool)
    .await
}

/// Payment webhook events received in the last 24 hours.
pub async fn webhook_counts(pool: &PgPool, now: DateTime<Utc>) -> Result<WebhookCounts> {
    let since = now - chrono::Duration::hours(24);
    sqlx::query_as::<_, WebhookCounts>(
        r#"
        SELECT count(*)::bigint AS received,
               count(*) FILTER (WHERE error IS NOT NULL)::bigint AS errored
        FROM payment_events
        WHERE received_at >= $1
        "#,
    )
    .bind(since)
    .fetch_one(pool)
    .await
}

/// Trial and subscription inputs for every live organization.
pub async fn org_state_inputs(pool: &PgPool) -> Result<Vec<OrgStateInput>> {
    sqlx::query_as::<_, OrgStateInput>(
        r#"
        SELECT o.trial_ends_at,
               s.plan, s.billing_mode, s.status, s.current_period_end
        FROM orgs o
        LEFT JOIN subscriptions s ON s.org_id = o.id
        WHERE o.deleted_at IS NULL
        "#,
    )
    .fetch_all(pool)
    .await
}
