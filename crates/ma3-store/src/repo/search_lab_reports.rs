//! Immutable evaluation reports and the diagnostic issue queue (phase 3).

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};

use crate::Result;

/// One immutable report row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ReportRow {
    pub id: String,
    pub format_version: i32,
    pub created_at: DateTime<Utc>,
    pub created_by: String,
    pub code_version: String,
    pub embedder_model: Option<String>,
    pub embedder_dimensions: Option<i32>,
    pub retrieval_config: Value,
    pub dataset_fingerprint: String,
    pub corpus_fingerprint: String,
    pub input_fingerprints: Value,
    pub stable: bool,
    pub complete: bool,
    pub degraded: bool,
    pub metrics: Value,
    pub report: Value,
    pub baseline_report_id: Option<String>,
    pub role: String,
}

/// Values for a new report. Reports are never updated.
#[derive(Debug, Clone)]
pub struct NewReport<'a> {
    pub id: &'a str,
    pub format_version: i32,
    pub created_at: DateTime<Utc>,
    pub created_by: &'a str,
    pub code_version: &'a str,
    pub embedder_model: Option<&'a str>,
    pub embedder_dimensions: Option<i32>,
    pub retrieval_config: &'a Value,
    pub dataset_fingerprint: &'a str,
    pub corpus_fingerprint: &'a str,
    pub input_fingerprints: &'a Value,
    pub stable: bool,
    pub complete: bool,
    pub degraded: bool,
    pub metrics: &'a Value,
    pub report: &'a Value,
    pub baseline_report_id: Option<&'a str>,
    pub role: &'a str,
}

/// One diagnostic issue.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct IssueRow {
    pub id: String,
    pub category: String,
    pub status: String,
    pub title: String,
    pub diagnosis: String,
    pub change_reference: String,
    pub verification_report_id: Option<String>,
    pub replacement_record_id: Option<String>,
    pub verification_evidence: String,
    pub feedback_id: Option<String>,
    pub source: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

/// The mutable portion of an issue.
#[derive(Debug, Clone)]
pub struct IssueUpdate<'a> {
    pub category: &'a str,
    pub status: &'a str,
    pub title: &'a str,
    pub diagnosis: &'a str,
    pub change_reference: &'a str,
    pub verification_report_id: Option<&'a str>,
    pub replacement_record_id: Option<&'a str>,
    pub verification_evidence: &'a str,
    pub now: DateTime<Utc>,
}

/// Insert an immutable report.
pub async fn insert(pool: &PgPool, new: &NewReport<'_>) -> Result<ReportRow> {
    sqlx::query_as::<_, ReportRow>(
        r#"
        INSERT INTO search_lab_reports
            (id, format_version, created_at, created_by, code_version, embedder_model,
             embedder_dimensions, retrieval_config, dataset_fingerprint, corpus_fingerprint,
             input_fingerprints, stable, complete, degraded, metrics, report,
             baseline_report_id, role)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
        RETURNING id, format_version, created_at, created_by, code_version, embedder_model,
                  embedder_dimensions, retrieval_config, dataset_fingerprint, corpus_fingerprint,
                  input_fingerprints, stable, complete, degraded, metrics, report,
                  baseline_report_id, role
        "#,
    )
    .bind(new.id)
    .bind(new.format_version)
    .bind(new.created_at)
    .bind(new.created_by)
    .bind(new.code_version)
    .bind(new.embedder_model)
    .bind(new.embedder_dimensions)
    .bind(new.retrieval_config)
    .bind(new.dataset_fingerprint)
    .bind(new.corpus_fingerprint)
    .bind(new.input_fingerprints)
    .bind(new.stable)
    .bind(new.complete)
    .bind(new.degraded)
    .bind(new.metrics)
    .bind(new.report)
    .bind(new.baseline_report_id)
    .bind(new.role)
    .fetch_one(pool)
    .await
}

/// Find one report by id.
pub async fn find(pool: &PgPool, id: &str) -> Result<Option<ReportRow>> {
    sqlx::query_as::<_, ReportRow>("SELECT * FROM search_lab_reports WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Find one report inside a transaction for consistent issue closure.
pub async fn find_in_tx(conn: &mut PgConnection, id: &str) -> Result<Option<ReportRow>> {
    sqlx::query_as::<_, ReportRow>("SELECT * FROM search_lab_reports WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

/// Recent reports, newest first.
pub async fn recent(pool: &PgPool, limit: i64) -> Result<Vec<ReportRow>> {
    sqlx::query_as::<_, ReportRow>(
        "SELECT * FROM search_lab_reports ORDER BY created_at DESC, id LIMIT $1",
    )
    .bind(limit.max(1))
    .fetch_all(pool)
    .await
}

/// Which of these ids are currently published Commons records?
///
/// Report views use this to hide ids that became private, pending, hidden or
/// deleted after the run. Reports themselves never store record bodies.
pub async fn public_commons_ids(pool: &PgPool, ids: &[String]) -> Result<Vec<String>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_scalar::<_, String>(
        r#"
        SELECT r.id
        FROM records r
        JOIN spaces s ON s.id = r.space_id
        WHERE r.id = ANY($1) AND s.kind = 'commons' AND r.status = 'published'
        "#,
    )
    .bind(ids)
    .fetch_all(pool)
    .await
}

const CORPUS_FINGERPRINT_SQL: &str = r#"
    SELECT md5(COALESCE(string_agg(line, '|' ORDER BY line), ''))
    FROM (
      SELECT concat_ws(':',
               'record', r.id, r.status, r.author_id, r.content_hash,
               COALESCE(r.embedding_model, ''),
               COALESCE(r.embedding_hash, ''),
               COALESCE(md5(r.embedding::text), ''),
               COALESCE(to_char(r.updated_at, 'YYYYMMDDHH24MISSUS'), ''),
               COALESCE(to_char(r.published_at, 'YYYYMMDDHH24MISSUS'), ''),
               COALESCE(r.target_product, ''),
               COALESCE(array_to_string(r.tags, ','), ''),
               md5(r.search_text)) AS line
      FROM records r
      JOIN spaces s ON s.id = r.space_id
      WHERE s.kind = 'commons' AND r.status = 'published'
      UNION ALL
      SELECT concat_ws(':',
               'attestation', a.record_id, a.user_id, a.verdict,
               COALESCE(to_char(a.updated_at, 'YYYYMMDDHH24MISSUS'), ''))
      FROM attestations a
      JOIN records r ON r.id = a.record_id
      JOIN spaces s ON s.id = r.space_id
      WHERE s.kind = 'commons' AND r.status = 'published'
      UNION ALL
      SELECT concat_ws(':',
               'link', l.source_id, l.target_id, l.kind,
               COALESCE(to_char(l.created_at, 'YYYYMMDDHH24MISSUS'), ''))
      FROM record_links l
      JOIN records r ON r.id = l.source_id
      JOIN spaces s ON s.id = r.space_id
      WHERE s.kind = 'commons' AND r.status = 'published'
      UNION ALL
      SELECT concat_ws(':', 'reputation', ur.user_id, ur.score)
      FROM user_reputation ur
      WHERE ur.user_id IN (
          SELECT r.author_id
          FROM records r
          JOIN spaces s ON s.id = r.space_id
          WHERE s.kind = 'commons' AND r.status = 'published'
          UNION
          SELECT a.user_id
          FROM attestations a
          JOIN records r ON r.id = a.record_id
          JOIN spaces s ON s.id = r.space_id
          WHERE s.kind = 'commons' AND r.status = 'published'
      )
    ) lines
"#;

/// Deterministic fingerprint of public Commons records plus the ranking
/// dependencies that can change scores (vectors, attestations, relevant
/// reputation, links). It is an identifier, not a restorable snapshot.
pub async fn corpus_fingerprint(pool: &PgPool) -> Result<String> {
    sqlx::query_scalar::<_, String>(CORPUS_FINGERPRINT_SQL)
        .fetch_one(pool)
        .await
}

/// The same fingerprint read through an open transaction, so issue closure can
/// validate a consistent snapshot while holding linked-case locks.
pub async fn corpus_fingerprint_in_tx(conn: &mut PgConnection) -> Result<String> {
    sqlx::query_scalar::<_, String>(CORPUS_FINGERPRINT_SQL)
        .fetch_one(&mut *conn)
        .await
}

/// Insert an issue and its linked cases inside a transaction.
pub async fn insert_issue_in_tx(
    conn: &mut PgConnection,
    id: &str,
    update: &IssueUpdate<'_>,
    feedback_id: Option<&str>,
    source: &str,
    created_by: &str,
) -> Result<IssueRow> {
    let row = sqlx::query_as::<_, IssueRow>(
        r#"
        INSERT INTO search_lab_issues
            (id, category, status, title, diagnosis, change_reference,
             verification_report_id, replacement_record_id, verification_evidence,
             feedback_id, source, created_by, created_at, updated_at,
             resolved_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13, $14)
        RETURNING *
        "#,
    )
    .bind(id)
    .bind(update.category)
    .bind(update.status)
    .bind(update.title)
    .bind(update.diagnosis)
    .bind(update.change_reference)
    .bind(update.verification_report_id)
    .bind(update.replacement_record_id)
    .bind(update.verification_evidence)
    .bind(feedback_id)
    .bind(source)
    .bind(created_by)
    .bind(update.now)
    .bind((update.status == "resolved").then_some(update.now))
    .fetch_one(&mut *conn)
    .await?;
    Ok(row)
}

/// Lock an issue for a transactional state change.
pub async fn find_issue_for_update(conn: &mut PgConnection, id: &str) -> Result<Option<IssueRow>> {
    sqlx::query_as::<_, IssueRow>("SELECT * FROM search_lab_issues WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

/// Update an issue inside a transaction.
pub async fn update_issue_in_tx(
    conn: &mut PgConnection,
    id: &str,
    update: &IssueUpdate<'_>,
) -> Result<Option<IssueRow>> {
    sqlx::query_as::<_, IssueRow>(
        r#"
        UPDATE search_lab_issues
        SET category = $2, status = $3, title = $4, diagnosis = $5,
            change_reference = $6, verification_report_id = $7,
            replacement_record_id = $8, verification_evidence = $9,
            updated_at = $10,
            resolved_at = CASE WHEN $3 = 'resolved' THEN COALESCE(resolved_at, $10) ELSE NULL END
        WHERE id = $1
        RETURNING *
        "#,
    )
    .bind(id)
    .bind(update.category)
    .bind(update.status)
    .bind(update.title)
    .bind(update.diagnosis)
    .bind(update.change_reference)
    .bind(update.verification_report_id)
    .bind(update.replacement_record_id)
    .bind(update.verification_evidence)
    .bind(update.now)
    .fetch_optional(&mut *conn)
    .await
}

/// Replace the linked case set for an issue.
pub async fn replace_issue_cases_in_tx(
    conn: &mut PgConnection,
    issue_id: &str,
    case_ids: &[String],
) -> Result<()> {
    sqlx::query("DELETE FROM search_lab_issue_cases WHERE issue_id = $1")
        .bind(issue_id)
        .execute(&mut *conn)
        .await?;
    for case_id in case_ids {
        sqlx::query(
            "INSERT INTO search_lab_issue_cases (issue_id, case_id) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(issue_id)
        .bind(case_id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Find one issue.
pub async fn find_issue(pool: &PgPool, id: &str) -> Result<Option<IssueRow>> {
    sqlx::query_as::<_, IssueRow>("SELECT * FROM search_lab_issues WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Recent issues, newest first.
pub async fn recent_issues(pool: &PgPool, limit: i64) -> Result<Vec<IssueRow>> {
    sqlx::query_as::<_, IssueRow>(
        "SELECT * FROM search_lab_issues ORDER BY updated_at DESC, id LIMIT $1",
    )
    .bind(limit.max(1))
    .fetch_all(pool)
    .await
}

/// Case ids linked to an issue.
pub async fn issue_case_ids(pool: &PgPool, issue_id: &str) -> Result<Vec<String>> {
    sqlx::query_scalar::<_, String>(
        "SELECT case_id FROM search_lab_issue_cases WHERE issue_id = $1 ORDER BY case_id",
    )
    .bind(issue_id)
    .fetch_all(pool)
    .await
}

/// Linked cases with their current definitions for display.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct IssueCaseRow {
    pub id: String,
    pub query: String,
    pub expectation: String,
    pub critical: bool,
    pub needs_review: bool,
}

/// Linked cases with current definitions.
pub async fn issue_cases(pool: &PgPool, issue_id: &str) -> Result<Vec<IssueCaseRow>> {
    sqlx::query_as::<_, IssueCaseRow>(
        r#"
        SELECT c.id, c.query, c.expectation, c.critical, c.needs_review
        FROM search_lab_issue_cases ic
        JOIN search_lab_cases c ON c.id = ic.case_id
        WHERE ic.issue_id = $1
        ORDER BY c.id
        "#,
    )
    .bind(issue_id)
    .fetch_all(pool)
    .await
}
