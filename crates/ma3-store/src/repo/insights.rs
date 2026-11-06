//! Read-only queries behind the product metrics (product design §13.1).
//!
//! Search-related values use `search_logs`, which is retained for 30 days.
//! Activity, retention and implicit-search links use `usage_events`, which is
//! retained for 400 days.

use chrono::{DateTime, NaiveDate, Utc};
use sqlx::PgPool;

use crate::Result;

/// Counts for one `[from, to)` metrics window.
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct WindowCounts {
    pub searches: i64,
    pub searches_mcp: i64,
    pub searches_web: i64,
    pub searches_with_results: i64,
    pub useful_searches: i64,
    pub reuse_searches: i64,
    pub records_created: i64,
    pub confirms: i64,
    pub refutes: i64,
    pub commons_external_confirms: i64,
    pub tool_errors: i64,
    pub feedback_new: i64,
    pub feedback_open: i64,
}

/// Activity, activation and conversion values ending at `to`.
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct ActivityCounts {
    pub wau_users: i64,
    pub wau_credentials: i64,
    pub org_members: i64,
    pub active_org_members: i64,
    pub activation_cohort: i64,
    pub activation_active: i64,
    pub trial_ended: i64,
    pub trial_converted: i64,
}

/// One normalized knowledge-gap query.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct GapRow {
    pub query: String,
    pub count: i64,
    pub zero_result_count: i64,
    pub last_seen: DateTime<Utc>,
}

/// A Commons record with refutations in the window.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RefutedRow {
    pub id: String,
    pub title: String,
    pub refutes: i64,
}

/// One tool/error-code pair.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ToolErrorRow {
    pub tool: String,
    pub error_code: String,
    pub count: i64,
}

/// Feedback counts for one status/kind pair.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FeedbackSummaryRow {
    pub status: String,
    pub kind: String,
    pub count: i64,
}

/// One signup-week retention cohort.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RetentionRow {
    pub cohort: NaiveDate,
    pub users: i64,
    pub week1: i64,
    pub week2: i64,
    pub week4: i64,
}

/// One recent feedback item for digests and admin summaries.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RecentFeedbackRow {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub message: String,
    pub created_at: DateTime<Utc>,
}

/// Counts for a metrics window.
pub async fn window_counts(
    pool: &PgPool,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<WindowCounts> {
    sqlx::query_as::<_, WindowCounts>(
        r#"
        SELECT
          (SELECT count(*)::bigint FROM search_logs
             WHERE created_at >= $1 AND created_at < $2) AS searches,
          (SELECT count(*)::bigint FROM search_logs
             WHERE created_at >= $1 AND created_at < $2 AND source = 'mcp') AS searches_mcp,
          (SELECT count(*)::bigint FROM search_logs
             WHERE created_at >= $1 AND created_at < $2 AND source = 'web') AS searches_web,
          (SELECT count(*)::bigint FROM search_logs
             WHERE created_at >= $1 AND created_at < $2
               AND cardinality(result_ids) > 0) AS searches_with_results,
          (SELECT count(*)::bigint FROM search_logs l
             WHERE l.created_at >= $1 AND l.created_at < $2
               AND cardinality(l.result_ids) > 0
               AND EXISTS (
                   SELECT 1 FROM usage_events u
                   WHERE u.search_id = l.search_id AND u.kind IN ('get', 'confirm')
               )) AS useful_searches,
          (SELECT count(*)::bigint FROM search_logs l
             WHERE l.created_at >= $1 AND l.created_at < $2
               AND cardinality(l.result_ids) > 0
               AND EXISTS (
                   SELECT 1 FROM usage_events u
                   WHERE u.search_id = l.search_id
                     AND (
                       u.kind = 'confirm'
                       OR (
                         u.kind = 'write'
                         AND u.record_id IS NOT NULL
                         AND EXISTS (
                           SELECT 1 FROM record_links rl
                           WHERE rl.source_id = u.record_id
                             AND rl.kind = 'derived_from'
                             AND rl.target_id = ANY(l.result_ids)
                         )
                       )
                     )
               )) AS reuse_searches,
          (SELECT count(*)::bigint FROM records
             WHERE created_at >= $1 AND created_at < $2) AS records_created,
          (SELECT count(*)::bigint FROM attestation_events
             WHERE created_at >= $1 AND created_at < $2
               AND verdict = 'confirm') AS confirms,
          (SELECT count(*)::bigint FROM attestation_events
             WHERE created_at >= $1 AND created_at < $2
               AND verdict = 'refute') AS refutes,
          (SELECT count(*)::bigint FROM attestation_events e
             JOIN records r ON r.id = e.record_id
             JOIN spaces s ON s.id = r.space_id
             WHERE e.created_at >= $1 AND e.created_at < $2
               AND e.verdict = 'confirm'
               AND s.kind = 'commons'
               AND e.user_id <> r.author_id) AS commons_external_confirms,
          (SELECT count(*)::bigint FROM usage_events
             WHERE created_at >= $1 AND created_at < $2
               AND kind = 'tool_error') AS tool_errors,
          (SELECT count(*)::bigint FROM feedback
             WHERE created_at >= $1 AND created_at < $2) AS feedback_new,
          (SELECT count(*)::bigint FROM feedback
             WHERE created_at < $2 AND status IN ('new', 'planned')) AS feedback_open
        "#,
    )
    .bind(from)
    .bind(to)
    .fetch_one(pool)
    .await
}

/// Weekly activity, activation and trial conversion ending at `to`.
pub async fn activity_counts(pool: &PgPool, to: DateTime<Utc>) -> Result<ActivityCounts> {
    let week_start = to - chrono::Duration::days(7);
    let cohort_start = to - chrono::Duration::days(14);
    let cohort_end = to - chrono::Duration::days(7);
    let trial_start = to - chrono::Duration::days(30);
    sqlx::query_as::<_, ActivityCounts>(
        r#"
        SELECT
          (SELECT count(DISTINCT user_id)::bigint FROM usage_events
             WHERE source = 'mcp' AND created_at >= $1 AND created_at < $2) AS wau_users,
          (SELECT count(DISTINCT credential_id)::bigint FROM usage_events
             WHERE source = 'mcp' AND credential_id IS NOT NULL
               AND created_at >= $1 AND created_at < $2) AS wau_credentials,
          (SELECT count(*)::bigint FROM org_members m
             JOIN orgs o ON o.id = m.org_id
             WHERE o.deleted_at IS NULL) AS org_members,
          (SELECT count(*)::bigint FROM org_members m
             JOIN orgs o ON o.id = m.org_id
             WHERE o.deleted_at IS NULL
               AND EXISTS (
                   SELECT 1 FROM usage_events u
                   WHERE u.user_id = m.user_id AND u.source = 'mcp'
                     AND u.created_at >= $1 AND u.created_at < $2
               )) AS active_org_members,
          (SELECT count(*)::bigint FROM users u
             WHERE u.created_at >= $3 AND u.created_at < $4) AS activation_cohort,
          (SELECT count(*)::bigint FROM users u
             WHERE u.created_at >= $3 AND u.created_at < $4
               AND EXISTS (
                   SELECT 1 FROM usage_events e
                   WHERE e.user_id = u.id AND e.source = 'mcp'
                     AND e.created_at >= u.created_at
                     AND e.created_at < u.created_at + interval '7 days'
               )) AS activation_active,
          (SELECT count(*)::bigint FROM orgs o
             WHERE o.deleted_at IS NULL
               AND o.trial_ends_at >= $5 AND o.trial_ends_at < $2) AS trial_ended,
          (SELECT count(*)::bigint FROM orgs o
             JOIN subscriptions s ON s.org_id = o.id
             WHERE o.deleted_at IS NULL
               AND o.trial_ends_at >= $5 AND o.trial_ends_at < $2
               AND s.status IN ('active', 'past_due')) AS trial_converted
        "#,
    )
    .bind(week_start)
    .bind(to)
    .bind(cohort_start)
    .bind(cohort_end)
    .bind(trial_start)
    .fetch_one(pool)
    .await
}

/// Top normalized Commons queries with empty or ineffective results.
///
/// Raw query text is shared with operator insights, the weekly digest and the
/// search-lab queue, so every path is Commons-only (L5-11).
pub async fn knowledge_gaps(
    pool: &PgPool,
    since: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<GapRow>> {
    knowledge_gaps_filter(pool, since, to, limit).await
}

/// Alias kept for callers that explicitly request the shared Commons queue.
pub async fn knowledge_gaps_commons(
    pool: &PgPool,
    since: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<GapRow>> {
    knowledge_gaps_filter(pool, since, to, limit).await
}

async fn knowledge_gaps_filter(
    pool: &PgPool,
    since: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<GapRow>> {
    sqlx::query_as::<_, GapRow>(
        r#"
        SELECT lower(trim(l.query)) AS query,
               count(*)::bigint AS count,
               count(*) FILTER (WHERE cardinality(l.result_ids) = 0)::bigint
                 AS zero_result_count,
               max(l.created_at) AS last_seen
        FROM search_logs l
        WHERE l.created_at >= $1 AND l.created_at < $2
          AND l.scope = 'commons'
          AND lower(trim(l.query)) <> ''
          AND (
              cardinality(l.result_ids) = 0
              -- Searches logged before search ids existed cannot be linked, so they
              -- only count as gaps when they returned nothing.
              OR (
                  l.search_id IS NOT NULL
                  AND NOT EXISTS (
                      SELECT 1 FROM usage_events u
                      WHERE u.search_id = l.search_id AND u.kind IN ('get', 'confirm')
                  )
              )
          )
        GROUP BY lower(trim(l.query))
        ORDER BY count DESC, query
        LIMIT $3
        "#,
    )
    .bind(since)
    .bind(to)
    .bind(limit.clamp(1, 200))
    .fetch_all(pool)
    .await
}

/// Commons records with the most refutations in the window.
pub async fn most_refuted_commons(
    pool: &PgPool,
    since: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<RefutedRow>> {
    sqlx::query_as::<_, RefutedRow>(
        r#"
        SELECT r.id, r.title, count(*)::bigint AS refutes
        FROM attestation_events e
        JOIN records r ON r.id = e.record_id
        JOIN spaces s ON s.id = r.space_id
        WHERE e.created_at >= $1 AND e.created_at < $2
          AND e.verdict = 'refute'
          AND s.kind = 'commons'
        GROUP BY r.id, r.title
        ORDER BY refutes DESC, r.id
        LIMIT $3
        "#,
    )
    .bind(since)
    .bind(to)
    .bind(limit.clamp(1, 200))
    .fetch_all(pool)
    .await
}

/// Tool errors by tool and error code.
pub async fn tool_errors(
    pool: &PgPool,
    since: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<ToolErrorRow>> {
    sqlx::query_as::<_, ToolErrorRow>(
        r#"
        SELECT COALESCE(tool, 'unknown') AS tool,
               COALESCE(error_code, 'unknown') AS error_code,
               count(*)::bigint AS count
        FROM usage_events
        WHERE kind = 'tool_error' AND created_at >= $1 AND created_at < $2
        GROUP BY tool, error_code
        ORDER BY count DESC, tool, error_code
        LIMIT $3
        "#,
    )
    .bind(since)
    .bind(to)
    .bind(limit.clamp(1, 200))
    .fetch_all(pool)
    .await
}

/// Feedback counts grouped by status and kind.
pub async fn feedback_summary(pool: &PgPool) -> Result<Vec<FeedbackSummaryRow>> {
    sqlx::query_as::<_, FeedbackSummaryRow>(
        r#"
        SELECT status, kind, count(*)::bigint AS count
        FROM feedback
        GROUP BY status, kind
        ORDER BY status, kind
        "#,
    )
    .fetch_all(pool)
    .await
}

/// Recent feedback items, newest first.
pub async fn recent_feedback(
    pool: &PgPool,
    since: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<RecentFeedbackRow>> {
    sqlx::query_as::<_, RecentFeedbackRow>(
        r#"
        SELECT id, kind, status, message, created_at
        FROM feedback
        WHERE created_at >= $1 AND created_at < $2
        ORDER BY created_at DESC, id DESC
        LIMIT $3
        "#,
    )
    .bind(since)
    .bind(to)
    .bind(limit.clamp(1, 200))
    .fetch_all(pool)
    .await
}

/// Signup-week cohorts with activity in their 1st, 2nd and 4th weeks.
pub async fn retention_cohorts(
    pool: &PgPool,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<RetentionRow>> {
    sqlx::query_as::<_, RetentionRow>(
        r#"
        WITH cohorts AS (
            SELECT id, date_trunc('week', created_at)::date AS cohort, created_at
            FROM users
            WHERE created_at >= $1 AND created_at < $2
        )
        SELECT c.cohort,
               count(*)::bigint AS users,
               count(*) FILTER (WHERE EXISTS (
                   SELECT 1 FROM usage_events u
                   WHERE u.user_id = c.id AND u.source = 'mcp'
                     AND u.created_at >= c.created_at
                     AND u.created_at < c.created_at + interval '7 days'
               ))::bigint AS week1,
               count(*) FILTER (WHERE EXISTS (
                   SELECT 1 FROM usage_events u
                   WHERE u.user_id = c.id AND u.source = 'mcp'
                     AND u.created_at >= c.created_at + interval '7 days'
                     AND u.created_at < c.created_at + interval '14 days'
               ))::bigint AS week2,
               count(*) FILTER (WHERE EXISTS (
                   SELECT 1 FROM usage_events u
                   WHERE u.user_id = c.id AND u.source = 'mcp'
                     AND u.created_at >= c.created_at + interval '21 days'
                     AND u.created_at < c.created_at + interval '28 days'
               ))::bigint AS week4
        FROM cohorts c
        GROUP BY c.cohort
        ORDER BY c.cohort
        "#,
    )
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
}

/// Usage-event counts per record for the implicit feedback hints.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RecordSignalRow {
    pub record_id: String,
    pub kind: String,
    pub count: i64,
}

/// Linked get / confirm / refute events for a set of records in the window.
pub async fn record_signals(
    pool: &PgPool,
    record_ids: &[String],
    since: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<RecordSignalRow>> {
    if record_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, RecordSignalRow>(
        r#"
        SELECT record_id, kind, count(*)::bigint AS count
        FROM usage_events
        WHERE record_id = ANY($1)
          AND kind IN ('get', 'confirm', 'refute')
          AND created_at >= $2 AND created_at < $3
        GROUP BY record_id, kind
        "#,
    )
    .bind(record_ids)
    .bind(since)
    .bind(to)
    .fetch_all(pool)
    .await
}
