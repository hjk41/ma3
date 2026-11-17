//! Retrieval channels (architecture §7.2).
//!
//! Each channel returns raw candidates; admission thresholds and fusion live in
//! `ma3-app::knowledge::search`.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// A candidate id with its channel score.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ScoredId {
    pub id: String,
    pub score: f64,
}

/// Fields needed to build a search hit.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SummaryRow {
    pub id: String,
    pub space_id: String,
    pub space_kind: String,
    pub space_name: String,
    pub author_id: String,
    pub author_name: String,
    pub status: String,
    pub title: String,
    pub summary: String,
    pub outcome: String,
    pub tags: Vec<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// Vector channel: HNSW top-`limit` by cosine distance.
///
/// `hnsw.iterative_scan = relaxed_order` is set inside a transaction so the
/// filter on spaces/status does not silently drop neighbours.
#[allow(clippy::too_many_arguments)]
pub async fn vector_channel(
    pool: &PgPool,
    query: &[f32],
    space_ids: &[String],
    viewer_id: &str,
    tags: Option<&[String]>,
    target_product: Option<&str>,
    target_component: Option<&str>,
    limit: i64,
) -> Result<Vec<ScoredId>> {
    let vector = pgvector::Vector::from(query.to_vec());
    let tags = tags.map(<[String]>::to_vec);
    let mut tx = pool.begin().await?;
    // Touch the extension so its GUCs exist on this connection before SET.
    sqlx::query("SELECT '[0]'::vector")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL hnsw.iterative_scan = relaxed_order")
        .execute(&mut *tx)
        .await?;

    let mut rows = sqlx::query_as::<_, ScoredId>(
        r#"
        SELECT id, (1 - (embedding <=> $1))::float8 AS score
        FROM records
        WHERE space_id = ANY($2)
          AND embedding IS NOT NULL
          AND (status = 'published' OR (status = 'pending' AND author_id = $3))
          AND ($4::text[] IS NULL OR tags @> $4)
          AND ($5::text IS NULL OR lower(target_product) = lower($5))
          AND ($6::text IS NULL OR lower(target_component) = lower($6))
        ORDER BY embedding <=> $1
        LIMIT $7
        "#,
    )
    .bind(vector)
    .bind(space_ids)
    .bind(viewer_id)
    .bind(tags)
    .bind(target_product)
    .bind(target_component)
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;

    tx.commit().await?;
    // HNSW only guarantees distance order; make ties deterministic in Rust.
    rows.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(rows)
}

/// Trigram channel using the `<%` word-similarity operator.
///
/// `sql_floor` is the absolute threshold used by the `<%` prefilter. The caller
/// must set it to the experiment's absolute trigram floor; otherwise a lower
/// application threshold would be tested against a silently higher SQL floor.
#[allow(clippy::too_many_arguments)]
pub async fn trigram_channel(
    pool: &PgPool,
    query: &str,
    space_ids: &[String],
    viewer_id: &str,
    tags: Option<&[String]>,
    target_product: Option<&str>,
    target_component: Option<&str>,
    sql_floor: f64,
    limit: i64,
) -> Result<Vec<ScoredId>> {
    let mut tx = pool.begin().await?;
    // Load pg_trgm so the threshold GUC exists, then align it with the
    // admission threshold used by the application (architecture §7.2).
    sqlx::query("SELECT word_similarity('a', 'a')")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT set_config('pg_trgm.word_similarity_threshold', $1, true)")
        .bind(format!("{sql_floor}"))
        .execute(&mut *tx)
        .await?;

    let rows = sqlx::query_as!(
        ScoredId,
        r#"
        SELECT id, word_similarity($1, search_text)::float8 AS "score!"
        FROM records
        WHERE space_id = ANY($2)
          AND (status = 'published' OR (status = 'pending' AND author_id = $3))
          AND ($4::text[] IS NULL OR tags @> $4)
          AND ($5::text IS NULL OR lower(target_product) = lower($5))
          AND ($6::text IS NULL OR lower(target_component) = lower($6))
          AND $1 <% search_text
        ORDER BY word_similarity($1, search_text) DESC, id
        LIMIT $7
        "#,
        query,
        space_ids,
        viewer_id,
        tags,
        target_product,
        target_component,
        limit,
    )
    .fetch_all(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(rows)
}

/// Exact vector cosine score for one already-authorized record.
///
/// The search lab calls this with the query embedding that the run actually
/// used; it never asks the provider for a second embedding.
pub async fn record_vector_score(
    pool: &PgPool,
    record_id: &str,
    query: &[f32],
) -> Result<Option<f64>> {
    let vector = pgvector::Vector::from(query.to_vec());
    sqlx::query_scalar::<_, f64>(
        "SELECT (1 - (embedding <=> $1))::float8 FROM records \
         WHERE id = $2 AND embedding IS NOT NULL",
    )
    .bind(vector)
    .bind(record_id)
    .fetch_optional(pool)
    .await
}

/// Exact trigram word similarity for one already-authorized record.
///
/// This ignores the SQL threshold so the diagnostic can distinguish "below the
/// floor" from "not returned by the bounded channel query".
pub async fn record_trigram_score(
    pool: &PgPool,
    record_id: &str,
    query: &str,
) -> Result<Option<f64>> {
    sqlx::query_scalar::<_, f64>(
        "SELECT word_similarity($1, search_text)::float8 FROM records WHERE id = $2",
    )
    .bind(query)
    .bind(record_id)
    .fetch_optional(pool)
    .await
}

/// Identifier tokens that matched each of `ids`, for diagnostic traces.
///
/// Callers pass the already-bounded identifier candidates, so this does not
/// change which records normal search admits.
pub async fn identifier_tokens_for(
    pool: &PgPool,
    ids: &[String],
    tokens: &[String],
) -> Result<std::collections::HashMap<String, Vec<String>>> {
    if ids.is_empty() || tokens.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let rows = sqlx::query_as::<_, (String, String)>(
        r#"
        SELECT r.id, tok
        FROM records r
        CROSS JOIN LATERAL unnest($2::text[]) AS tok
        WHERE r.id = ANY($1)
          AND r.search_text ILIKE '%' || tok || '%'
        ORDER BY r.id, tok
        "#,
    )
    .bind(ids)
    .bind(tokens)
    .fetch_all(pool)
    .await?;
    let mut matches: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for (id, token) in rows {
        matches.entry(id).or_default().push(token);
    }
    Ok(matches)
}

/// Identifier channel: case-insensitive substring match on any token.
#[allow(clippy::too_many_arguments)]
pub async fn identifier_channel(
    pool: &PgPool,
    tokens: &[String],
    space_ids: &[String],
    viewer_id: &str,
    tags: Option<&[String]>,
    target_product: Option<&str>,
    target_component: Option<&str>,
    limit: i64,
) -> Result<Vec<String>> {
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_scalar!(
        r#"
        SELECT id FROM records
        WHERE space_id = ANY($1)
          AND (status = 'published' OR (status = 'pending' AND author_id = $2))
          AND ($3::text[] IS NULL OR tags @> $3)
          AND ($4::text IS NULL OR lower(target_product) = lower($4))
          AND ($5::text IS NULL OR lower(target_component) = lower($5))
          AND EXISTS (
              SELECT 1 FROM unnest($6::text[]) AS tok
              WHERE search_text ILIKE '%' || tok || '%'
          )
        ORDER BY id
        LIMIT $7
        "#,
        space_ids,
        viewer_id,
        tags,
        target_product,
        target_component,
        tokens,
        limit,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Load summary rows that are still visible to the viewer at metadata load time.
///
/// Diagnostic traces use this instead of [`summaries`] so a record whose status
/// changed after its channel query cannot become visible only in trace output.
pub async fn summaries_visible(
    pool: &PgPool,
    ids: &[String],
    readable_space_ids: &[String],
    viewer_id: &str,
) -> Result<Vec<SummaryRow>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_as::<_, SummaryRow>(
        r#"
        SELECT r.id AS id, r.space_id AS space_id, s.kind AS space_kind,
               COALESCE(CASE s.kind
                   WHEN 'commons' THEN 'Commons'
                   WHEN 'personal' THEN 'personal'
                   ELSE o.name
               END, 'organization') AS space_name,
               r.author_id AS author_id, u.display_name AS author_name,
               r.status AS status, r.title AS title, r.summary AS summary,
               r.outcome AS outcome, r.tags AS tags,
               r.published_at, r.created_at
        FROM records r
        JOIN spaces s ON s.id = r.space_id
        LEFT JOIN orgs o ON o.id = s.owner_org_id
        JOIN users u ON u.id = r.author_id
        WHERE r.id = ANY($1) AND r.space_id = ANY($2)
          AND (r.status = 'published' OR (r.status = 'pending' AND r.author_id = $3))
        "#,
    )
    .bind(ids)
    .bind(readable_space_ids)
    .bind(viewer_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Load summary rows for a set of ids, restricted to readable spaces.
pub async fn summaries(
    pool: &PgPool,
    ids: &[String],
    readable_space_ids: &[String],
) -> Result<Vec<SummaryRow>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_as!(
        SummaryRow,
        r#"
        SELECT r.id AS "id!", r.space_id AS "space_id!", s.kind AS "space_kind!",
               COALESCE(CASE s.kind
                   WHEN 'commons' THEN 'Commons'
                   WHEN 'personal' THEN 'personal'
                   ELSE o.name
               END, 'organization') AS "space_name!",
               r.author_id AS "author_id!", u.display_name AS "author_name!",
               r.status AS "status!", r.title AS "title!", r.summary AS "summary!",
               r.outcome AS "outcome!", r.tags AS "tags!",
               r.published_at, r.created_at AS "created_at!"
        FROM records r
        JOIN spaces s ON s.id = r.space_id
        LEFT JOIN orgs o ON o.id = s.owner_org_id
        JOIN users u ON u.id = r.author_id
        WHERE r.id = ANY($1) AND r.space_id = ANY($2)
        "#,
        ids,
        readable_space_ids,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
