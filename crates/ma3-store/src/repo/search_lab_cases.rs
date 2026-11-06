//! Search-lab evaluation cases and their labels.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};

use crate::Result;

/// One shared evaluation case (Commons query plus fixed filters).
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct CaseRow {
    pub id: String,
    pub query: String,
    pub intent: String,
    pub category: String,
    pub expectation: String,
    pub critical: bool,
    pub tags: Vec<String>,
    pub target_product: String,
    pub result_limit: i32,
    pub note: String,
    pub needs_review: bool,
    pub review_reason: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// One label plus the record metadata that may be shown for it.
///
/// `title` and `status` stay `None` unless the record is currently a published
/// Commons record. Private, pending, hidden and deleted records never leak
/// their metadata through this type.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct LabelRow {
    pub id: String,
    pub case_id: String,
    pub record_id: String,
    pub relevance: i32,
    pub reason: String,
    pub stale: bool,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub title: Option<String>,
    pub status: Option<String>,
}

/// New case values.
#[derive(Debug, Clone)]
pub struct NewCase<'a> {
    pub id: &'a str,
    pub query: &'a str,
    pub intent: &'a str,
    pub category: &'a str,
    pub expectation: &'a str,
    pub critical: bool,
    pub tags: &'a [String],
    pub target_product: &'a str,
    pub result_limit: i32,
    pub note: &'a str,
    pub created_by: &'a str,
    pub now: DateTime<Utc>,
}

/// New or replacement label values.
#[derive(Debug, Clone)]
pub struct NewLabel<'a> {
    pub id: &'a str,
    pub case_id: &'a str,
    pub query: &'a str,
    pub record_id: &'a str,
    pub relevance: i32,
    pub reason: &'a str,
    pub created_by: &'a str,
    pub now: DateTime<Utc>,
}

const CASE_COLUMNS: &str = "id, query, intent, category, expectation, critical, tags, \
     target_product, result_limit, note, needs_review, review_reason, created_by, created_at, \
     updated_at";

const LABEL_COLUMNS: &str = "sj.id, sj.case_id, sj.record_id, sj.relevance, sj.reason, sj.stale, \
     sj.created_by, sj.created_at, sj.updated_at, \
     CASE WHEN r.status = 'published' AND s.kind = 'commons' THEN r.title END AS title, \
     CASE WHEN r.status = 'published' AND s.kind = 'commons' THEN r.status END AS status";

const INSERT_CASE_SQL: &str = r#"
    INSERT INTO search_lab_cases
        (id, query, intent, category, expectation, critical, tags, target_product,
         result_limit, note, created_by, created_at, updated_at)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $12)
    ON CONFLICT ON CONSTRAINT search_lab_cases_input_key DO NOTHING
    RETURNING id, query, intent, category, expectation, critical, tags,
              target_product, result_limit, note, needs_review, review_reason,
              created_by, created_at, updated_at
"#;

const UPSERT_LABEL_SQL: &str = r#"
    INSERT INTO search_judgments
        (id, case_id, query, record_id, relevance, reason, stale, created_by,
         created_at, updated_at)
    VALUES ($1, $2, $3, $4, $5, $6, false, $7, $8, $8)
    ON CONFLICT ON CONSTRAINT search_judgments_case_record_key DO UPDATE
      SET relevance = EXCLUDED.relevance,
          reason = EXCLUDED.reason,
          stale = false,
          updated_at = EXCLUDED.updated_at
    RETURNING id, case_id, record_id, relevance, reason, stale, created_by,
              created_at, updated_at,
              NULL::text AS title, NULL::text AS status
"#;

fn bind_insert_case<'q>(
    query: sqlx::query::QueryAs<'q, sqlx::Postgres, CaseRow, sqlx::postgres::PgArguments>,
    new: &'q NewCase<'q>,
) -> sqlx::query::QueryAs<'q, sqlx::Postgres, CaseRow, sqlx::postgres::PgArguments> {
    query
        .bind(new.id)
        .bind(new.query)
        .bind(new.intent)
        .bind(new.category)
        .bind(new.expectation)
        .bind(new.critical)
        .bind(new.tags)
        .bind(new.target_product)
        .bind(new.result_limit)
        .bind(new.note)
        .bind(new.created_by)
        .bind(new.now)
}

fn bind_upsert_label<'q>(
    query: sqlx::query::QueryAs<'q, sqlx::Postgres, LabelRow, sqlx::postgres::PgArguments>,
    new: &'q NewLabel<'q>,
) -> sqlx::query::QueryAs<'q, sqlx::Postgres, LabelRow, sqlx::postgres::PgArguments> {
    query
        .bind(new.id)
        .bind(new.case_id)
        .bind(new.query)
        .bind(new.record_id)
        .bind(new.relevance)
        .bind(new.reason)
        .bind(new.created_by)
        .bind(new.now)
}

/// Find a case by id.
pub async fn find(pool: &PgPool, id: &str) -> Result<Option<CaseRow>> {
    sqlx::query_as::<_, CaseRow>(&format!(
        "SELECT {CASE_COLUMNS} FROM search_lab_cases WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// Find a case by its exact evaluation input.
pub async fn find_by_input(
    pool: &PgPool,
    query: &str,
    tags: &[String],
    target_product: &str,
    result_limit: i32,
) -> Result<Option<CaseRow>> {
    sqlx::query_as::<_, CaseRow>(&format!(
        "SELECT {CASE_COLUMNS} FROM search_lab_cases \
         WHERE query = $1 AND tags = $2 AND target_product = $3 AND result_limit = $4"
    ))
    .bind(query)
    .bind(tags)
    .bind(target_product)
    .bind(result_limit)
    .fetch_optional(pool)
    .await
}

/// Insert a case or lock the existing row for the same input inside `conn`.
pub async fn insert_or_lock(conn: &mut PgConnection, new: &NewCase<'_>) -> Result<CaseRow> {
    let inserted = bind_insert_case(sqlx::query_as::<_, CaseRow>(INSERT_CASE_SQL), new)
        .fetch_optional(&mut *conn)
        .await?;
    if let Some(row) = inserted {
        return Ok(row);
    }
    find_by_input_for_update(
        conn,
        new.query,
        new.tags,
        new.target_product,
        new.result_limit,
    )
    .await?
    .ok_or(sqlx::Error::RowNotFound)
}

/// Lock a case row for the duration of a transaction.
pub async fn find_for_update(conn: &mut PgConnection, id: &str) -> Result<Option<CaseRow>> {
    sqlx::query_as::<_, CaseRow>(&format!(
        "SELECT {CASE_COLUMNS} FROM search_lab_cases WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

async fn find_by_input_for_update(
    conn: &mut PgConnection,
    query: &str,
    tags: &[String],
    target_product: &str,
    result_limit: i32,
) -> Result<Option<CaseRow>> {
    sqlx::query_as::<_, CaseRow>(&format!(
        "SELECT {CASE_COLUMNS} FROM search_lab_cases \
         WHERE query = $1 AND tags = $2 AND target_product = $3 AND result_limit = $4 \
         FOR UPDATE"
    ))
    .bind(query)
    .bind(tags)
    .bind(target_product)
    .bind(result_limit)
    .fetch_optional(&mut *conn)
    .await
}

/// Transactional metadata update used while the case row is locked.
#[allow(clippy::too_many_arguments)]
pub async fn update_metadata_in_tx(
    conn: &mut PgConnection,
    id: &str,
    intent: &str,
    category: &str,
    expectation: &str,
    critical: bool,
    note: &str,
    now: DateTime<Utc>,
) -> Result<Option<CaseRow>> {
    sqlx::query_as::<_, CaseRow>(&format!(
        r#"
        UPDATE search_lab_cases
        SET intent = $2, category = $3, expectation = $4, critical = $5, note = $6,
            updated_at = $7
        WHERE id = $1
        RETURNING {CASE_COLUMNS}
        "#
    ))
    .bind(id)
    .bind(intent)
    .bind(category)
    .bind(expectation)
    .bind(critical)
    .bind(note)
    .bind(now)
    .fetch_optional(&mut *conn)
    .await
}

/// All cases, needing-review first.
pub async fn all(pool: &PgPool, limit: i64) -> Result<Vec<CaseRow>> {
    sqlx::query_as::<_, CaseRow>(&format!(
        "SELECT {CASE_COLUMNS} FROM search_lab_cases \
         ORDER BY needs_review DESC, updated_at DESC, id LIMIT $1"
    ))
    .bind(limit.max(1))
    .fetch_all(pool)
    .await
}

/// All cases inside a transaction (issue closure validation).
pub async fn all_in_tx(conn: &mut PgConnection, limit: i64) -> Result<Vec<CaseRow>> {
    sqlx::query_as::<_, CaseRow>(&format!(
        "SELECT {CASE_COLUMNS} FROM search_lab_cases \
         ORDER BY needs_review DESC, updated_at DESC, id LIMIT $1"
    ))
    .bind(limit.max(1))
    .fetch_all(&mut *conn)
    .await
}

/// All labels inside a transaction (issue closure validation).
pub async fn all_labels_in_tx(conn: &mut PgConnection) -> Result<Vec<LabelRow>> {
    sqlx::query_as::<_, LabelRow>(&format!(
        r#"
        SELECT {LABEL_COLUMNS}
        FROM search_judgments sj
        LEFT JOIN records r ON r.id = sj.record_id
        LEFT JOIN spaces s ON s.id = r.space_id
        ORDER BY sj.case_id, sj.relevance DESC, sj.record_id
        "#
    ))
    .fetch_all(&mut *conn)
    .await
}

/// Labels for one case.
pub async fn labels(pool: &PgPool, case_id: &str) -> Result<Vec<LabelRow>> {
    sqlx::query_as::<_, LabelRow>(&format!(
        r#"
        SELECT {LABEL_COLUMNS}
        FROM search_judgments sj
        LEFT JOIN records r ON r.id = sj.record_id
        LEFT JOIN spaces s ON s.id = r.space_id
        WHERE sj.case_id = $1
        ORDER BY sj.relevance DESC, sj.record_id
        "#
    ))
    .bind(case_id)
    .fetch_all(pool)
    .await
}

/// Labels for one case inside a transaction (the case row should be locked).
pub async fn labels_in_tx(conn: &mut PgConnection, case_id: &str) -> Result<Vec<LabelRow>> {
    sqlx::query_as::<_, LabelRow>(&format!(
        r#"
        SELECT {LABEL_COLUMNS}
        FROM search_judgments sj
        LEFT JOIN records r ON r.id = sj.record_id
        LEFT JOIN spaces s ON s.id = r.space_id
        WHERE sj.case_id = $1
        ORDER BY sj.relevance DESC, sj.record_id
        "#
    ))
    .bind(case_id)
    .fetch_all(&mut *conn)
    .await
}

/// Every label, grouped by case in the service.
pub async fn all_labels(pool: &PgPool) -> Result<Vec<LabelRow>> {
    sqlx::query_as::<_, LabelRow>(&format!(
        r#"
        SELECT {LABEL_COLUMNS}
        FROM search_judgments sj
        LEFT JOIN records r ON r.id = sj.record_id
        LEFT JOIN spaces s ON s.id = r.space_id
        ORDER BY sj.case_id, sj.relevance DESC, sj.record_id
        "#
    ))
    .fetch_all(pool)
    .await
}

/// Find one label by id.
pub async fn find_label(pool: &PgPool, id: &str) -> Result<Option<LabelRow>> {
    sqlx::query_as::<_, LabelRow>(&format!(
        r#"
        SELECT {LABEL_COLUMNS}
        FROM search_judgments sj
        LEFT JOIN records r ON r.id = sj.record_id
        LEFT JOIN spaces s ON s.id = r.space_id
        WHERE sj.id = $1
        "#
    ))
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// Insert or replace a label inside a transaction (the case row should be locked).
pub async fn upsert_label_in_tx(conn: &mut PgConnection, new: &NewLabel<'_>) -> Result<LabelRow> {
    bind_upsert_label(sqlx::query_as::<_, LabelRow>(UPSERT_LABEL_SQL), new)
        .fetch_one(&mut *conn)
        .await
}

/// Delete one label inside a transaction.
pub async fn delete_label_in_tx(conn: &mut PgConnection, id: &str) -> Result<bool> {
    let result = sqlx::query("DELETE FROM search_judgments WHERE id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Recompute label staleness and case review flags.
///
/// A label is stale when its record is no longer a published Commons record.
/// Stale labels never contribute to evaluation denominators.
pub async fn refresh_staleness(pool: &PgPool) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE search_judgments sj
        SET stale = NOT EXISTS (
            SELECT 1
            FROM records r
            JOIN spaces s ON s.id = r.space_id
            WHERE r.id = sj.record_id
              AND r.status = 'published'
              AND s.kind = 'commons'
        )
        "#,
    )
    .execute(pool)
    .await?;
    sqlx::query(
        r#"
        UPDATE search_lab_cases c
        SET needs_review = EXISTS (
                SELECT 1 FROM search_judgments sj
                WHERE sj.case_id = c.id AND sj.stale
            ),
            review_reason = CASE
                WHEN EXISTS (
                    SELECT 1 FROM search_judgments sj
                    WHERE sj.case_id = c.id AND sj.stale
                ) THEN 'stale_label'
                ELSE ''
            END
        "#,
    )
    .execute(pool)
    .await?;
    Ok(())
}
