//! Content flags (architecture §4.1, §4.5).

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// Insert a flag unless the reporter already flagged this record.
///
/// Returns the flag id and whether it was newly inserted.
pub async fn insert_or_get(
    pool: &PgPool,
    id: &str,
    record_id: &str,
    reporter_id: &str,
    reason: &str,
    note: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(String, bool)> {
    let inserted = sqlx::query_scalar!(
        r#"
        INSERT INTO flags (id, record_id, reporter_id, reason, note, created_at)
        VALUES ($1, $2, $3, $4, $5, $6)
        ON CONFLICT (record_id, reporter_id) DO NOTHING
        RETURNING id
        "#,
        id,
        record_id,
        reporter_id,
        reason,
        note,
        now,
    )
    .fetch_optional(pool)
    .await?;

    if let Some(id) = inserted {
        return Ok((id, true));
    }

    let existing = sqlx::query_scalar!(
        "SELECT id FROM flags WHERE record_id = $1 AND reporter_id = $2",
        record_id,
        reporter_id,
    )
    .fetch_one(pool)
    .await?;
    Ok((existing, false))
}

/// Whether the record has at least one open flag.
pub async fn has_open_flag(pool: &PgPool, record_id: &str) -> Result<bool> {
    let exists = sqlx::query_scalar!(
        r#"
        SELECT EXISTS(
            SELECT 1 FROM flags WHERE record_id = $1 AND status = 'open'
        ) AS "exists!"
        "#,
        record_id,
    )
    .fetch_one(pool)
    .await?;
    Ok(exists)
}

/// An open flag on a record in one organization space.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct OrgFlagRow {
    pub id: String,
    pub record_id: String,
    pub record_title: String,
    pub record_status: String,
    pub reporter: String,
    pub reporter_public_id: String,
    pub reason: String,
    pub note: Option<String>,
    pub created_at: DateTime<Utc>,
}

const ORG_FLAG_COLUMNS: &str = r#"
    f.id, f.record_id, r.title AS record_title, r.status AS record_status,
    u.display_name AS reporter, u.public_id AS reporter_public_id, f.reason, f.note, f.created_at
"#;

/// Open flags on records in the org's space, oldest first.
pub async fn list_open_for_org(pool: &PgPool, org_id: &str) -> Result<Vec<OrgFlagRow>> {
    sqlx::query_as::<_, OrgFlagRow>(&format!(
        r#"
        SELECT {ORG_FLAG_COLUMNS}
        FROM flags f
        JOIN records r ON r.id = f.record_id
        JOIN spaces s ON s.id = r.space_id
        JOIN users u ON u.id = f.reporter_id
        WHERE s.owner_org_id = $1 AND f.status = 'open'
        ORDER BY f.created_at, f.id
        "#
    ))
    .bind(org_id)
    .fetch_all(pool)
    .await
}

/// Find one open flag in the org's space.
pub async fn find_open_for_org(
    pool: &PgPool,
    org_id: &str,
    flag_id: &str,
) -> Result<Option<OrgFlagRow>> {
    sqlx::query_as::<_, OrgFlagRow>(&format!(
        r#"
        SELECT {ORG_FLAG_COLUMNS}
        FROM flags f
        JOIN records r ON r.id = f.record_id
        JOIN spaces s ON s.id = r.space_id
        JOIN users u ON u.id = f.reporter_id
        WHERE s.owner_org_id = $1 AND f.id = $2 AND f.status = 'open'
        "#
    ))
    .bind(org_id)
    .bind(flag_id)
    .fetch_optional(pool)
    .await
}

/// A Commons flag shown in the platform queue.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct CommonsFlagRow {
    pub id: String,
    pub record_id: String,
    pub record_title: String,
    pub record_status: String,
    pub hidden_reason: Option<String>,
    pub reporter: String,
    pub reporter_public_id: String,
    pub reason: String,
    pub note: Option<String>,
    pub flag_status: String,
    pub handled_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

const COMMONS_FLAG_COLUMNS: &str = r#"
    f.id, f.record_id, r.title AS record_title, r.status AS record_status,
    r.hidden_reason, u.display_name AS reporter, u.public_id AS reporter_public_id, f.reason, f.note,
    f.status AS flag_status, f.handled_at, f.created_at
"#;

/// Commons flags, open ones first and then newest resolved ones.
pub async fn list_commons(pool: &PgPool) -> Result<Vec<CommonsFlagRow>> {
    sqlx::query_as::<_, CommonsFlagRow>(&format!(
        r#"
        SELECT {COMMONS_FLAG_COLUMNS}
        FROM flags f
        JOIN records r ON r.id = f.record_id
        JOIN spaces s ON s.id = r.space_id
        JOIN users u ON u.id = f.reporter_id
        WHERE s.kind = 'commons'
        ORDER BY (f.status = 'open') DESC, f.created_at DESC, f.id
        "#
    ))
    .fetch_all(pool)
    .await
}

/// Find one Commons flag by id.
pub async fn find_commons(pool: &PgPool, flag_id: &str) -> Result<Option<CommonsFlagRow>> {
    sqlx::query_as::<_, CommonsFlagRow>(&format!(
        r#"
        SELECT {COMMONS_FLAG_COLUMNS}
        FROM flags f
        JOIN records r ON r.id = f.record_id
        JOIN spaces s ON s.id = r.space_id
        JOIN users u ON u.id = f.reporter_id
        WHERE s.kind = 'commons' AND f.id = $1
        "#
    ))
    .bind(flag_id)
    .fetch_optional(pool)
    .await
}

/// Set a Commons flag's status. Returns `false` when the flag does not belong
/// to a Commons record.
pub async fn resolve_commons(
    pool: &PgPool,
    flag_id: &str,
    status: &str,
    handled_by: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let result = sqlx::query(
        r#"
        UPDATE flags f
        SET status = $2, handled_by = $3, handled_at = $4
        FROM records r, spaces s
        WHERE f.id = $1
          AND r.id = f.record_id AND s.id = r.space_id AND s.kind = 'commons'
        "#,
    )
    .bind(flag_id)
    .bind(status)
    .bind(handled_by)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Resolve an open org-space flag as `upheld` or `dismissed`.
pub async fn resolve_for_org(
    pool: &PgPool,
    org_id: &str,
    flag_id: &str,
    status: &str,
    handled_by: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let result = sqlx::query(
        r#"
        UPDATE flags f
        SET status = $3, handled_by = $4, handled_at = $5
        FROM records r, spaces s
        WHERE f.id = $1 AND f.status = 'open'
          AND r.id = f.record_id AND s.id = r.space_id AND s.owner_org_id = $2
        "#,
    )
    .bind(flag_id)
    .bind(org_id)
    .bind(status)
    .bind(handled_by)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}
