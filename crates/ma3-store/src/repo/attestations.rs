//! Attestations and their append-only event log (architecture §4.1, §6.2).

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};

use crate::Result;

/// A current attestation row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AttestationRow {
    pub record_id: String,
    pub user_id: String,
    pub verdict: String,
    pub note: Option<String>,
    pub environment: Value,
    pub evidence: Value,
    pub credential_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// A recent attestation with the attester's handle.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RecentAttestation {
    pub user_id: String,
    pub handle: String,
    pub verdict: String,
    pub note: Option<String>,
    pub environment: Value,
    pub created_at: DateTime<Utc>,
}

/// Raw confirm/refute counts.
#[derive(Debug, Clone, Copy, sqlx::FromRow)]
pub struct Counts {
    pub confirm: i64,
    pub refute: i64,
}

/// Upsert the user's current verdict for a record.
#[allow(clippy::too_many_arguments)]
pub async fn upsert(
    conn: &mut PgConnection,
    record_id: &str,
    user_id: &str,
    verdict: &str,
    note: Option<&str>,
    environment: &Value,
    evidence: &Value,
    credential_id: Option<&str>,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query!(
        r#"
        INSERT INTO attestations
            (record_id, user_id, verdict, note, environment, evidence, credential_id,
             created_at, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)
        ON CONFLICT (record_id, user_id) DO UPDATE SET
            verdict = EXCLUDED.verdict,
            note = EXCLUDED.note,
            environment = EXCLUDED.environment,
            evidence = EXCLUDED.evidence,
            credential_id = EXCLUDED.credential_id,
            updated_at = EXCLUDED.updated_at
        "#,
        record_id,
        user_id,
        verdict,
        note,
        environment,
        evidence,
        credential_id,
        now,
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Append an immutable event.
#[allow(clippy::too_many_arguments)]
pub async fn append_event(
    conn: &mut PgConnection,
    record_id: &str,
    user_id: &str,
    verdict: &str,
    note: Option<&str>,
    environment: &Value,
    evidence: &Value,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query!(
        r#"
        INSERT INTO attestation_events
            (record_id, user_id, verdict, note, environment, evidence, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        "#,
        record_id,
        user_id,
        verdict,
        note,
        environment,
        evidence,
        now,
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Remove the user's current verdict (the `clear` action).
pub async fn clear(conn: &mut PgConnection, record_id: &str, user_id: &str) -> Result<bool> {
    let result = sqlx::query!(
        "DELETE FROM attestations WHERE record_id = $1 AND user_id = $2",
        record_id,
        user_id,
    )
    .execute(conn)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Raw counts for one record.
pub async fn counts(pool: &PgPool, record_id: &str) -> Result<Counts> {
    let row = sqlx::query_as!(
        Counts,
        r#"
        SELECT
            count(*) FILTER (WHERE verdict = 'confirm') AS "confirm!",
            count(*) FILTER (WHERE verdict = 'refute') AS "refute!"
        FROM attestations
        WHERE record_id = $1
        "#,
        record_id,
    )
    .fetch_one(pool)
    .await?;
    Ok(row)
}

/// The viewer's current verdict, if any.
pub async fn mine(pool: &PgPool, record_id: &str, user_id: &str) -> Result<Option<AttestationRow>> {
    let row = sqlx::query_as!(
        AttestationRow,
        r#"
        SELECT record_id, user_id, verdict, note, environment, evidence, credential_id,
               created_at, updated_at
        FROM attestations
        WHERE record_id = $1 AND user_id = $2
        "#,
        record_id,
        user_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// The most recent attestations for a record, newest first.
pub async fn recent(pool: &PgPool, record_id: &str, limit: i64) -> Result<Vec<RecentAttestation>> {
    let rows = sqlx::query_as!(
        RecentAttestation,
        r#"
        SELECT a.user_id AS "user_id!", u.handle::text AS "handle!", a.verdict AS "verdict!", a.note, a.environment, a.created_at AS "created_at!"
        FROM attestations a
        JOIN users u ON u.id = a.user_id
        WHERE a.record_id = $1
        ORDER BY a.updated_at DESC, a.user_id
        LIMIT $2
        "#,
        record_id,
        limit,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// All current attestations for a set of records (ranking inputs).
pub async fn for_records(pool: &PgPool, record_ids: &[String]) -> Result<Vec<AttestationRow>> {
    if record_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_as!(
        AttestationRow,
        r#"
        SELECT record_id, user_id, verdict, note, environment, evidence, credential_id,
               created_at, updated_at
        FROM attestations
        WHERE record_id = ANY($1)
        "#,
        record_ids,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
