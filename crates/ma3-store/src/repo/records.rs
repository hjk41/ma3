//! Records: persistence, lookups and the small updates used by the knowledge
//! services (architecture §4.1, §5).

use chrono::{DateTime, Utc};
use ma3_core::model::RecordContent;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};

use crate::Result;

/// A record row without its (large) embedding vector.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RecordRow {
    pub id: String,
    pub space_id: String,
    pub author_id: String,
    pub credential_id: Option<String>,
    pub client: Option<String>,
    pub status: String,
    pub title: String,
    pub summary: String,
    pub outcome: String,
    pub applicable_if: Vec<String>,
    pub not_applicable_if: Vec<String>,
    pub steps: Value,
    pub evidence: Value,
    pub tags: Vec<String>,
    pub target_product: Option<String>,
    pub target_component: Option<String>,
    pub environment: Value,
    pub extra: Value,
    pub size_bytes: i32,
    pub content_hash: String,
    pub search_text: String,
    pub embedding_model: Option<String>,
    pub embedding_hash: Option<String>,
    pub publish_at: Option<DateTime<Utc>>,
    pub published_at: Option<DateTime<Utc>>,
    pub hidden_at: Option<DateTime<Utc>>,
    pub hidden_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Everything needed to insert a new record.
#[derive(Debug, Clone)]
pub struct NewRecord {
    pub id: String,
    pub space_id: String,
    pub author_id: String,
    pub credential_id: Option<String>,
    pub client: Option<String>,
    pub status: String,
    pub content: RecordContent,
    pub size_bytes: i32,
    pub content_hash: String,
    pub search_text: String,
    pub embedding: Option<Vec<f32>>,
    pub embedding_model: Option<String>,
    pub embedding_hash: Option<String>,
    pub publish_at: Option<DateTime<Utc>>,
    pub published_at: Option<DateTime<Utc>>,
    pub extra: Value,
}

/// The mutable body of a record (used by `manage(edit)`).
#[derive(Debug, Clone)]
pub struct ContentUpdate {
    pub content: RecordContent,
    pub size_bytes: i32,
    pub content_hash: String,
    pub search_text: String,
    pub embedding: Option<Vec<f32>>,
    pub embedding_model: Option<String>,
    pub embedding_hash: Option<String>,
    pub publish_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

/// Insert a record on the given connection (usually inside a transaction).
pub async fn insert(conn: &mut PgConnection, new: &NewRecord) -> Result<RecordRow> {
    let vector = new
        .embedding
        .as_ref()
        .map(|v| pgvector::Vector::from(v.clone()));
    let steps = Json(&new.content.steps);
    let evidence = Json(&new.content.evidence);
    let environment = Json(&new.content.environment);

    let row = sqlx::query_as::<_, RecordRow>(
        r#"
        INSERT INTO records (
            id, space_id, author_id, credential_id, client, status,
            title, summary, outcome, applicable_if, not_applicable_if,
            steps, evidence, tags, target_product, target_component,
            environment, extra, size_bytes, content_hash, search_text,
            embedding, embedding_model, embedding_hash, publish_at, published_at
        )
        VALUES (
            $1, $2, $3, $4, $5, $6,
            $7, $8, $9, $10, $11,
            $12, $13, $14, $15, $16,
            $17, $18, $19, $20, $21,
            $22, $23, $24, $25, $26
        )
        RETURNING id, space_id, author_id, credential_id, client, status, title, summary,
                  outcome, applicable_if, not_applicable_if, steps, evidence, tags,
                  target_product, target_component, environment, extra, size_bytes,
                  content_hash, search_text, embedding_model, embedding_hash, publish_at,
                  published_at, hidden_at, hidden_reason, created_at, updated_at
        "#,
    )
    .bind(&new.id)
    .bind(&new.space_id)
    .bind(&new.author_id)
    .bind(new.credential_id.as_deref())
    .bind(new.client.as_deref())
    .bind(&new.status)
    .bind(&new.content.title)
    .bind(&new.content.summary)
    .bind(new.content.outcome.as_str())
    .bind(&new.content.applicable_if)
    .bind(&new.content.not_applicable_if)
    .bind(steps)
    .bind(evidence)
    .bind(&new.content.tags)
    .bind(new.content.target.as_ref().map(|t| t.product.clone()))
    .bind(
        new.content
            .target
            .as_ref()
            .and_then(|t| t.component.clone()),
    )
    .bind(environment)
    .bind(&new.extra)
    .bind(new.size_bytes)
    .bind(&new.content_hash)
    .bind(&new.search_text)
    .bind(vector)
    .bind(new.embedding_model.as_deref())
    .bind(new.embedding_hash.as_deref())
    .bind(new.publish_at)
    .bind(new.published_at)
    .fetch_one(conn)
    .await?;

    Ok(row)
}

/// Load a record by id.
pub async fn get(pool: &PgPool, id: &str) -> Result<Option<RecordRow>> {
    let row = sqlx::query_as!(
        RecordRow,
        r#"
        SELECT id, space_id, author_id, credential_id, client, status, title, summary,
               outcome, applicable_if, not_applicable_if, steps, evidence, tags,
               target_product, target_component, environment, extra, size_bytes,
               content_hash, search_text, embedding_model, embedding_hash, publish_at,
               published_at, hidden_at, hidden_reason, created_at, updated_at
        FROM records WHERE id = $1
        "#,
        id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Load a record by id on an existing connection.
pub async fn get_in_tx(conn: &mut PgConnection, id: &str) -> Result<Option<RecordRow>> {
    let row = sqlx::query_as!(
        RecordRow,
        r#"
        SELECT id, space_id, author_id, credential_id, client, status, title, summary,
               outcome, applicable_if, not_applicable_if, steps, evidence, tags,
               target_product, target_component, environment, extra, size_bytes,
               content_hash, search_text, embedding_model, embedding_hash, publish_at,
               published_at, hidden_at, hidden_reason, created_at, updated_at
        FROM records WHERE id = $1
        "#,
        id,
    )
    .fetch_optional(conn)
    .await?;
    Ok(row)
}

/// The author's public display name (used in views).
pub async fn author_name(pool: &PgPool, user_id: &str) -> Result<Option<String>> {
    let name = sqlx::query_scalar!(
        "SELECT display_name AS \"display_name!\" FROM users WHERE id = $1",
        user_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(name)
}

/// Number of records in a space, excluding hidden ones (quota accounting).
pub async fn count_in_space(pool: &PgPool, space_id: &str) -> Result<i64> {
    let count = sqlx::query_scalar!(
        "SELECT count(*) AS \"count!\" FROM records WHERE space_id = $1 AND status <> 'hidden'",
        space_id,
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// The subset of `ids` the actor can read, given the spaces they may read.
pub async fn readable_ids(
    pool: &PgPool,
    ids: &[String],
    viewer_id: &str,
    readable_space_ids: &[String],
) -> Result<Vec<String>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_scalar!(
        r#"
        SELECT id FROM records
        WHERE id = ANY($1)
          AND (
              (status = 'published' AND space_id = ANY($2))
              OR (status IN ('pending', 'hidden') AND author_id = $3)
          )
        "#,
        ids,
        readable_space_ids,
        viewer_id,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// One dedupe candidate with its cosine similarity.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SimilarRow {
    pub id: String,
    pub title: String,
    pub similarity: f64,
}

/// HNSW top-`limit` neighbours within one target space.
///
/// The candidate set is exactly the visibility rule for the author: published
/// records plus their own pending ones.
pub async fn similar_in_space(
    pool: &PgPool,
    space_id: &str,
    author_id: &str,
    query: &[f32],
    limit: i64,
) -> Result<Vec<SimilarRow>> {
    let vector = pgvector::Vector::from(query.to_vec());
    let rows = sqlx::query_as::<_, SimilarRow>(
        r#"
        SELECT id, title, (1 - (embedding <=> $1))::float8 AS similarity
        FROM records
        WHERE space_id = $2
          AND embedding IS NOT NULL
          AND (status = 'published' OR (status = 'pending' AND author_id = $3))
        ORDER BY embedding <=> $1
        LIMIT $4
        "#,
    )
    .bind(vector)
    .bind(space_id)
    .bind(author_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Values needed by the `embed_record` job.
#[derive(Debug, Clone)]
pub struct EmbeddingTarget {
    pub content_hash: String,
    pub search_text: String,
    pub embedding_hash: Option<String>,
}

/// Load the embedding inputs for a record, or `None` when it was deleted.
pub async fn embedding_target(pool: &PgPool, id: &str) -> Result<Option<EmbeddingTarget>> {
    let row = sqlx::query_as!(
        EmbeddingTarget,
        r#"
        SELECT content_hash, search_text, embedding_hash
        FROM records WHERE id = $1
        "#,
        id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Record ids that need an embedding job, in id order.
///
/// When `all` is false only stale records (missing or outdated
/// `embedding_hash`) are returned. `after` implements keyset pagination.
pub async fn reembed_targets(
    pool: &PgPool,
    all: bool,
    after: Option<&str>,
    limit: i64,
) -> Result<Vec<String>> {
    let ids = sqlx::query_scalar!(
        r#"
        SELECT id FROM records
        WHERE ($1::text IS NULL OR id > $1)
          AND ($3::bool OR embedding_hash IS NULL OR embedding_hash <> content_hash)
        ORDER BY id
        LIMIT $2
        "#,
        after,
        limit,
        all,
    )
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

#[derive(sqlx::FromRow)]
struct EmbeddingRow {
    embedding: Option<pgvector::Vector>,
}

/// Whether a record has a stored embedding, without loading the vector.
pub async fn has_embedding(pool: &PgPool, id: &str) -> Result<bool> {
    let has =
        sqlx::query_scalar::<_, bool>("SELECT embedding IS NOT NULL FROM records WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?
            .unwrap_or(false);
    Ok(has)
}

/// The stored embedding vector, if any.
pub async fn embedding_vector(pool: &PgPool, id: &str) -> Result<Option<Vec<f32>>> {
    let row = sqlx::query_as::<_, EmbeddingRow>("SELECT embedding FROM records WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row
        .and_then(|row| row.embedding)
        .map(|vector| vector.to_vec()))
}

/// Store a freshly computed embedding.
pub async fn set_embedding(
    pool: &PgPool,
    id: &str,
    embedding: &[f32],
    model: &str,
    embedding_hash: &str,
) -> Result<()> {
    let vector = pgvector::Vector::from(embedding.to_vec());
    sqlx::query(
        r#"
        UPDATE records
        SET embedding = $2, embedding_model = $3, embedding_hash = $4, updated_at = now()
        WHERE id = $1
        "#,
    )
    .bind(id)
    .bind(vector)
    .bind(model)
    .bind(embedding_hash)
    .execute(pool)
    .await?;
    Ok(())
}

/// Publish a pending record. Returns `false` when it was no longer pending.
pub async fn publish(pool: &PgPool, id: &str, now: DateTime<Utc>) -> Result<bool> {
    let result = sqlx::query!(
        r#"
        UPDATE records
        SET status = 'published', published_at = $2, publish_at = NULL, updated_at = $2
        WHERE id = $1 AND status = 'pending'
        "#,
        id,
        now,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Replace the mutable body of a pending record.
pub async fn update_content(
    conn: &mut PgConnection,
    id: &str,
    update: &ContentUpdate,
) -> Result<RecordRow> {
    let vector = update
        .embedding
        .as_ref()
        .map(|v| pgvector::Vector::from(v.clone()));
    let steps = Json(&update.content.steps);
    let evidence = Json(&update.content.evidence);
    let environment = Json(&update.content.environment);

    let row = sqlx::query_as::<_, RecordRow>(
        r#"
        UPDATE records SET
            title = $2, summary = $3, outcome = $4,
            applicable_if = $5, not_applicable_if = $6,
            steps = $7, evidence = $8, tags = $9,
            target_product = $10, target_component = $11,
            environment = $12, size_bytes = $13, content_hash = $14, search_text = $15,
            embedding = $16, embedding_model = $17, embedding_hash = $18,
            publish_at = $19, updated_at = $20
        WHERE id = $1
        RETURNING id, space_id, author_id, credential_id, client, status, title, summary,
                  outcome, applicable_if, not_applicable_if, steps, evidence, tags,
                  target_product, target_component, environment, extra, size_bytes,
                  content_hash, search_text, embedding_model, embedding_hash, publish_at,
                  published_at, hidden_at, hidden_reason, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(&update.content.title)
    .bind(&update.content.summary)
    .bind(update.content.outcome.as_str())
    .bind(&update.content.applicable_if)
    .bind(&update.content.not_applicable_if)
    .bind(steps)
    .bind(evidence)
    .bind(&update.content.tags)
    .bind(update.content.target.as_ref().map(|t| t.product.clone()))
    .bind(
        update
            .content
            .target
            .as_ref()
            .and_then(|t| t.component.clone()),
    )
    .bind(environment)
    .bind(update.size_bytes)
    .bind(&update.content_hash)
    .bind(&update.search_text)
    .bind(vector)
    .bind(update.embedding_model.as_deref())
    .bind(update.embedding_hash.as_deref())
    .bind(update.publish_at)
    .bind(update.updated_at)
    .fetch_one(conn)
    .await?;

    Ok(row)
}

/// Hard-delete a record. Outgoing links, attestations and flags cascade;
/// incoming links remain as tombstones because `record_links.target_id` has no
/// foreign key.
pub async fn delete(pool: &PgPool, id: &str) -> Result<bool> {
    let result = sqlx::query!("DELETE FROM records WHERE id = $1", id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Insert or look up an idempotency key inside a transaction.
pub async fn idempotency_get(
    conn: &mut PgConnection,
    user_id: &str,
    key: &str,
) -> Result<Option<(String, String)>> {
    let row = sqlx::query!(
        r#"
        SELECT record_id, content_hash FROM write_idempotency
        WHERE user_id = $1 AND key = $2
        "#,
        user_id,
        key,
    )
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|r| (r.record_id, r.content_hash)))
}

/// Claim an idempotency key inside a transaction.
///
/// Returns `None` when this call inserted the key, or `Some((record_id,
/// content_hash))` when another write already claimed it (in which case the
/// caller should roll back its own insert).
pub async fn idempotency_claim(
    conn: &mut PgConnection,
    user_id: &str,
    key: &str,
    record_id: &str,
    content_hash: &str,
    now: DateTime<Utc>,
) -> Result<Option<(String, String)>> {
    let inserted = sqlx::query_scalar!(
        r#"
        INSERT INTO write_idempotency (user_id, key, record_id, content_hash, created_at)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (user_id, key) DO NOTHING
        RETURNING record_id
        "#,
        user_id,
        key,
        record_id,
        content_hash,
        now,
    )
    .fetch_optional(&mut *conn)
    .await?;

    if inserted.is_some() {
        return Ok(None);
    }

    let row = sqlx::query!(
        r#"
        SELECT record_id, content_hash FROM write_idempotency
        WHERE user_id = $1 AND key = $2
        "#,
        user_id,
        key,
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(Some((row.record_id, row.content_hash)))
}

/// Delete idempotency rows older than `older_than` (used by `purge`).
pub async fn purge_idempotency(pool: &PgPool, older_than: chrono::Duration) -> Result<u64> {
    let seconds = older_than.num_seconds();
    let result = sqlx::query!(
        "DELETE FROM write_idempotency WHERE created_at < now() - ($1::bigint * interval '1 second')",
        seconds,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Restore a hidden record to published (platform or organization moderation).
pub async fn restore(pool: &PgPool, id: &str, now: DateTime<Utc>) -> Result<bool> {
    let result = sqlx::query!(
        r#"
        UPDATE records
        SET status = 'published', hidden_at = NULL, hidden_reason = NULL, updated_at = $2
        WHERE id = $1 AND status = 'hidden'
        "#,
        id,
        now,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Whether a record lives in the Commons space.
pub async fn is_commons(pool: &PgPool, id: &str) -> Result<bool> {
    let commons = sqlx::query_scalar!(
        r#"
        SELECT EXISTS(
            SELECT 1
            FROM records r
            JOIN spaces s ON s.id = r.space_id
            WHERE r.id = $1 AND s.kind = 'commons'
        ) AS "commons!"
        "#,
        id,
    )
    .fetch_one(pool)
    .await?;
    Ok(commons)
}

/// Whether a record is visible without authentication (Commons, published).
///
/// Used by the record page to answer 404 instead of a login redirect when an
/// anonymous visitor asks for a hidden or private record.
pub async fn is_publicly_visible(pool: &PgPool, id: &str) -> Result<bool> {
    let visible = sqlx::query_scalar!(
        r#"
        SELECT EXISTS(
            SELECT 1
            FROM records r
            WHERE r.id = $1 AND r.status = 'published'
        ) AS "visible!"
        "#,
        id,
    )
    .fetch_one(pool)
    .await?;
    Ok(visible)
}

/// Hide a published record (organization owner moderation).
pub async fn hide(
    pool: &PgPool,
    id: &str,
    reason: Option<&str>,
    now: DateTime<Utc>,
) -> Result<bool> {
    let result = sqlx::query!(
        r#"
        UPDATE records
        SET status = 'hidden', hidden_at = $2, hidden_reason = $3, updated_at = $2
        WHERE id = $1 AND status = 'published'
        "#,
        id,
        now,
        reason,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// A record shown on the signed-in home page or `/me/records`.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MyRecordRow {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub outcome: String,
    pub space_id: String,
    pub space_kind: String,
    pub space_name: String,
    pub space_handle: Option<String>,
    pub publish_at: Option<DateTime<Utc>>,
    pub published_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// Filters for `/me/records` (all optional) with a page offset.
#[derive(Debug, Clone, Default)]
pub struct MyRecordsFilter {
    pub space_id: Option<String>,
    pub status: Option<String>,
    pub outcome: Option<String>,
    pub title_contains: Option<String>,
    /// Rows to skip (page offset).
    pub offset: i64,
}

const MY_RECORD_COLUMNS: &str = r#"
    r.id, r.title, r.summary, r.status, r.outcome, r.space_id,
    s.kind AS space_kind,
    CASE s.kind
        WHEN 'commons' THEN 'Commons'
        WHEN 'personal' THEN 'personal'
        ELSE COALESCE(o.name, 'organization')
    END AS space_name,
    CASE s.kind
        WHEN 'commons' THEN NULL
        WHEN 'personal' THEN 'personal'
        ELSE o.slug::text
    END AS space_handle,
    r.publish_at, r.published_at, r.created_at
"#;

const MY_RECORDS_FROM_WHERE: &str = r#"
    FROM records r
    JOIN spaces s ON s.id = r.space_id
    LEFT JOIN orgs o ON o.id = s.owner_org_id AND o.deleted_at IS NULL
    WHERE r.author_id = $1
      AND (r.status <> 'published' OR r.space_id = ANY($2))
      AND ($3::text IS NULL OR r.space_id = $3)
      AND ($4::text IS NULL OR r.status = $4)
      AND ($5::text IS NULL OR r.outcome = $5)
      AND ($6::text IS NULL OR r.title ILIKE '%' || $6 || '%')
"#;

/// Records authored by `user_id`, newest first, optionally filtered and paged.
///
/// Published records are restricted to `readable_space_ids`; pending and hidden
/// records remain visible to their author.
pub async fn my_records(
    pool: &PgPool,
    user_id: &str,
    readable_space_ids: &[String],
    filter: &MyRecordsFilter,
    limit: i64,
) -> Result<Vec<MyRecordRow>> {
    let sql = format!(
        "SELECT {MY_RECORD_COLUMNS} {MY_RECORDS_FROM_WHERE} \
         ORDER BY r.created_at DESC, r.id DESC LIMIT $7 OFFSET $8"
    );
    sqlx::query_as::<_, MyRecordRow>(&sql)
        .bind(user_id)
        .bind(readable_space_ids)
        .bind(filter.space_id.as_deref())
        .bind(filter.status.as_deref())
        .bind(filter.outcome.as_deref())
        .bind(filter.title_contains.as_deref())
        .bind(limit)
        .bind(filter.offset.max(0))
        .fetch_all(pool)
        .await
}

/// Number of records matching `filter` (ignores `offset`).
pub async fn count_my_records(
    pool: &PgPool,
    user_id: &str,
    readable_space_ids: &[String],
    filter: &MyRecordsFilter,
) -> Result<i64> {
    let sql = format!("SELECT count(*) {MY_RECORDS_FROM_WHERE}");
    sqlx::query_scalar::<_, i64>(&sql)
        .bind(user_id)
        .bind(readable_space_ids)
        .bind(filter.space_id.as_deref())
        .bind(filter.status.as_deref())
        .bind(filter.outcome.as_deref())
        .bind(filter.title_contains.as_deref())
        .fetch_one(pool)
        .await
}

/// A pending Commons record awaiting its buffer period.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PendingCommonsRow {
    pub id: String,
    pub title: String,
    pub publish_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// The author's pending Commons records, earliest publish time first.
pub async fn pending_commons_by_author(
    pool: &PgPool,
    user_id: &str,
    limit: i64,
) -> Result<Vec<PendingCommonsRow>> {
    sqlx::query_as::<_, PendingCommonsRow>(
        r#"
        SELECT r.id, r.title, r.publish_at, r.created_at
        FROM records r
        JOIN spaces s ON s.id = r.space_id
        WHERE r.author_id = $1 AND s.kind = 'commons' AND r.status = 'pending'
        ORDER BY r.publish_at NULLS LAST, r.created_at
        LIMIT $2
        "#,
    )
    .bind(user_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}
