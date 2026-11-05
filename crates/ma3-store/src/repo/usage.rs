//! Daily organization usage rollups and the 30-day dashboard queries.

use chrono::{DateTime, NaiveDate, Utc};
use sqlx::PgPool;

use crate::Result;

/// One `org_usage_daily` row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OrgUsageRow {
    pub org_id: String,
    pub day: NaiveDate,
    pub searches: i32,
    pub org_hits: i32,
    pub distinct_records: i32,
    pub reuses: i32,
    pub writes: i32,
    pub confirmations: i32,
    pub refutations: i32,
    pub active_users: i32,
}

/// Aggregated dashboard numbers for the last 30 days.
#[derive(Debug, Clone, Default)]
pub struct DashboardTotals {
    pub searches: i64,
    pub org_hits: i64,
    pub distinct_records: i64,
    pub reuses: i64,
    pub writes: i64,
    pub confirmations: i64,
    pub refutations: i64,
    pub active_users: i64,
}

/// A most-reused organization record.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TopRecord {
    pub id: String,
    pub title: String,
    pub reuses: i64,
}

/// A member's contribution count.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Contributor {
    pub public_id: String,
    pub display_name: String,
    pub count: i64,
}

/// Live organization ids.
async fn live_org_ids(pool: &PgPool) -> Result<Vec<String>> {
    sqlx::query_scalar("SELECT id FROM orgs WHERE deleted_at IS NULL ORDER BY id")
        .fetch_all(pool)
        .await
}

/// Roll up one UTC day for every live organization. Returns rows upserted.
pub async fn rollup_day(pool: &PgPool, day: NaiveDate) -> Result<u64> {
    let start = day
        .and_hms_opt(0, 0, 0)
        .map(|naive| DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc))
        .unwrap_or_default();
    let end = start + chrono::Duration::days(1);
    let mut written = 0u64;

    for org_id in live_org_ids(pool).await? {
        let searches: i64 = sqlx::query_scalar(
            r#"
            SELECT count(*)
            FROM search_logs l
            JOIN org_members m ON m.org_id = $1 AND m.user_id = l.user_id
            WHERE l.created_at >= $2 AND l.created_at < $3
            "#,
        )
        .bind(&org_id)
        .bind(start)
        .bind(end)
        .fetch_one(pool)
        .await?;

        let org_hits: i64 = sqlx::query_scalar(
            r#"
            SELECT count(*)
            FROM search_logs l
            JOIN org_members m ON m.org_id = $1 AND m.user_id = l.user_id
            WHERE l.created_at >= $2 AND l.created_at < $3
              AND EXISTS (
                  SELECT 1
                  FROM unnest(l.result_ids) AS rid
                  JOIN records r ON r.id = rid
                  JOIN spaces s ON s.id = r.space_id
                  WHERE s.owner_org_id = $1
              )
            "#,
        )
        .bind(&org_id)
        .bind(start)
        .bind(end)
        .fetch_one(pool)
        .await?;

        let distinct_records: i64 = sqlx::query_scalar(
            r#"
            SELECT count(DISTINCT rid)
            FROM search_logs l
            JOIN org_members m ON m.org_id = $1 AND m.user_id = l.user_id
            CROSS JOIN LATERAL unnest(l.result_ids) AS rid
            JOIN records r ON r.id = rid
            JOIN spaces s ON s.id = r.space_id
            WHERE l.created_at >= $2 AND l.created_at < $3
              AND s.owner_org_id = $1
            "#,
        )
        .bind(&org_id)
        .bind(start)
        .bind(end)
        .fetch_one(pool)
        .await?;

        let writes: i64 = sqlx::query_scalar(
            r#"
            SELECT count(*)
            FROM records r
            JOIN spaces s ON s.id = r.space_id
            WHERE s.owner_org_id = $1
              AND r.created_at >= $2 AND r.created_at < $3
            "#,
        )
        .bind(&org_id)
        .bind(start)
        .bind(end)
        .fetch_one(pool)
        .await?;

        let confirmations: i64 = sqlx::query_scalar(
            r#"
            SELECT count(*)
            FROM attestation_events a
            JOIN records r ON r.id = a.record_id
            JOIN spaces s ON s.id = r.space_id
            WHERE s.owner_org_id = $1 AND a.verdict = 'confirm'
              AND a.created_at >= $2 AND a.created_at < $3
            "#,
        )
        .bind(&org_id)
        .bind(start)
        .bind(end)
        .fetch_one(pool)
        .await?;

        let refutations: i64 = sqlx::query_scalar(
            r#"
            SELECT count(*)
            FROM attestation_events a
            JOIN records r ON r.id = a.record_id
            JOIN spaces s ON s.id = r.space_id
            WHERE s.owner_org_id = $1 AND a.verdict = 'refute'
              AND a.created_at >= $2 AND a.created_at < $3
            "#,
        )
        .bind(&org_id)
        .bind(start)
        .bind(end)
        .fetch_one(pool)
        .await?;

        let derived: i64 = sqlx::query_scalar(
            r#"
            SELECT count(*)
            FROM record_links l
            JOIN records r ON r.id = l.target_id
            JOIN spaces s ON s.id = r.space_id
            WHERE s.owner_org_id = $1 AND l.kind = 'derived_from'
              AND l.created_at >= $2 AND l.created_at < $3
            "#,
        )
        .bind(&org_id)
        .bind(start)
        .bind(end)
        .fetch_one(pool)
        .await?;

        let active_users: i64 = sqlx::query_scalar(
            r#"
            SELECT count(*) FROM (
                SELECT l.user_id
                FROM search_logs l
                JOIN org_members m ON m.org_id = $1 AND m.user_id = l.user_id
                WHERE l.created_at >= $2 AND l.created_at < $3
                UNION
                SELECT r.author_id
                FROM records r
                JOIN spaces s ON s.id = r.space_id
                WHERE s.owner_org_id = $1
                  AND r.created_at >= $2 AND r.created_at < $3
                UNION
                SELECT a.user_id
                FROM attestation_events a
                JOIN records r ON r.id = a.record_id
                JOIN spaces s ON s.id = r.space_id
                WHERE s.owner_org_id = $1
                  AND a.created_at >= $2 AND a.created_at < $3
            ) actors
            "#,
        )
        .bind(&org_id)
        .bind(start)
        .bind(end)
        .fetch_one(pool)
        .await?;

        let reuses = confirmations + derived;
        sqlx::query(
            r#"
            INSERT INTO org_usage_daily
                (org_id, day, searches, org_hits, distinct_records, reuses, writes,
                 confirmations, refutations, active_users)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            ON CONFLICT (org_id, day) DO UPDATE SET
                searches = EXCLUDED.searches,
                org_hits = EXCLUDED.org_hits,
                distinct_records = EXCLUDED.distinct_records,
                reuses = EXCLUDED.reuses,
                writes = EXCLUDED.writes,
                confirmations = EXCLUDED.confirmations,
                refutations = EXCLUDED.refutations,
                active_users = EXCLUDED.active_users
            "#,
        )
        .bind(&org_id)
        .bind(day)
        .bind(i32::try_from(searches).unwrap_or(i32::MAX))
        .bind(i32::try_from(org_hits).unwrap_or(i32::MAX))
        .bind(i32::try_from(distinct_records).unwrap_or(i32::MAX))
        .bind(i32::try_from(reuses).unwrap_or(i32::MAX))
        .bind(i32::try_from(writes).unwrap_or(i32::MAX))
        .bind(i32::try_from(confirmations).unwrap_or(i32::MAX))
        .bind(i32::try_from(refutations).unwrap_or(i32::MAX))
        .bind(i32::try_from(active_users).unwrap_or(i32::MAX))
        .execute(pool)
        .await?;
        written += 1;
    }
    Ok(written)
}

/// Roll up every day in `from..=to`.
pub async fn rollup_range(pool: &PgPool, from: NaiveDate, to: NaiveDate) -> Result<u64> {
    let mut written = 0u64;
    let mut day = from;
    while day <= to {
        written += rollup_day(pool, day).await?;
        let Some(next) = day.succ_opt() else {
            break;
        };
        day = next;
    }
    Ok(written)
}

/// Summed dashboard totals since `since` (inclusive).
pub async fn totals(pool: &PgPool, org_id: &str, since: NaiveDate) -> Result<DashboardTotals> {
    let row = sqlx::query_as::<_, OrgUsageTotals>(
        r#"
        SELECT
            COALESCE(sum(searches), 0)::bigint AS searches,
            COALESCE(sum(org_hits), 0)::bigint AS org_hits,
            COALESCE(sum(distinct_records), 0)::bigint AS distinct_records,
            COALESCE(sum(reuses), 0)::bigint AS reuses,
            COALESCE(sum(writes), 0)::bigint AS writes,
            COALESCE(sum(confirmations), 0)::bigint AS confirmations,
            COALESCE(sum(refutations), 0)::bigint AS refutations,
            COALESCE(sum(active_users), 0)::bigint AS active_users
        FROM org_usage_daily
        WHERE org_id = $1 AND day >= $2
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_one(pool)
    .await?;
    Ok(DashboardTotals {
        searches: row.searches,
        org_hits: row.org_hits,
        distinct_records: row.distinct_records,
        reuses: row.reuses,
        writes: row.writes,
        confirmations: row.confirmations,
        refutations: row.refutations,
        active_users: row.active_users,
    })
}

#[derive(sqlx::FromRow)]
struct OrgUsageTotals {
    searches: i64,
    org_hits: i64,
    distinct_records: i64,
    reuses: i64,
    writes: i64,
    confirmations: i64,
    refutations: i64,
    active_users: i64,
}

/// Organization records with the most confirmations + incoming `derived_from`.
pub async fn top_records(pool: &PgPool, org_id: &str, limit: i64) -> Result<Vec<TopRecord>> {
    sqlx::query_as::<_, TopRecord>(
        r#"
        SELECT r.id, r.title,
               (SELECT count(*) FROM attestations a
                WHERE a.record_id = r.id AND a.verdict = 'confirm')
             + (SELECT count(*) FROM record_links l
                WHERE l.target_id = r.id AND l.kind = 'derived_from') AS reuses
        FROM records r
        JOIN spaces s ON s.id = r.space_id
        WHERE s.owner_org_id = $1 AND r.status <> 'hidden'
        ORDER BY reuses DESC, r.updated_at DESC, r.id
        LIMIT $2
        "#,
    )
    .bind(org_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Members ordered by records written + attestations since `since`.
pub async fn contributors(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<Contributor>> {
    sqlx::query_as::<_, Contributor>(
        r#"
        SELECT u.public_id, u.display_name,
               (SELECT count(*) FROM records r
                JOIN spaces s ON s.id = r.space_id
                WHERE s.owner_org_id = $1 AND r.author_id = u.id
                  AND r.created_at >= $2)
             + (SELECT count(*) FROM attestation_events a
                JOIN records r ON r.id = a.record_id
                JOIN spaces s ON s.id = r.space_id
                WHERE s.owner_org_id = $1 AND a.user_id = u.id
                  AND a.created_at >= $2) AS count
        FROM org_members m
        JOIN users u ON u.id = m.user_id
        WHERE m.org_id = $1
        ORDER BY count DESC, u.public_id
        LIMIT $3
        "#,
    )
    .bind(org_id)
    .bind(since)
    .bind(limit)
    .fetch_all(pool)
    .await
}
