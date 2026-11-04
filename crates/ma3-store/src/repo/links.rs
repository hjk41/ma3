//! `record_links`: outgoing/incoming edges with tombstone-aware titles.

use sqlx::{PgConnection, PgPool};

use crate::Result;

/// One edge as shown in a record view.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct LinkView {
    pub kind: String,
    /// Target id for outgoing links, source id for incoming links.
    pub id: String,
    /// `None` when the referenced record was deleted (outgoing tombstone).
    pub title: Option<String>,
}

/// Insert an edge on an existing connection.
pub async fn insert(
    conn: &mut PgConnection,
    source_id: &str,
    target_id: &str,
    kind: &str,
) -> Result<()> {
    sqlx::query!(
        r#"
        INSERT INTO record_links (source_id, target_id, kind)
        VALUES ($1, $2, $3)
        ON CONFLICT DO NOTHING
        "#,
        source_id,
        target_id,
        kind,
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Outgoing links whose targets are readable by the viewer.
///
/// Targets that were deleted are kept as tombstones (`title = NULL`); existing
/// but unreadable targets are omitted so a shared record never leaks the id of
/// a private record it was derived from.
pub async fn outgoing_readable(
    pool: &PgPool,
    source_id: &str,
    readable_space_ids: &[String],
    viewer_id: &str,
) -> Result<Vec<LinkView>> {
    let rows = sqlx::query_as::<_, LinkView>(
        r#"
        SELECT l.kind, l.target_id AS id, r.title
        FROM record_links l
        LEFT JOIN records r ON r.id = l.target_id
        WHERE l.source_id = $1
          AND (
              r.id IS NULL
              OR (r.status = 'published' AND r.space_id = ANY($2))
              OR (r.status IN ('pending', 'hidden') AND r.author_id = $3)
          )
        ORDER BY l.kind, l.target_id
        "#,
    )
    .bind(source_id)
    .bind(readable_space_ids)
    .bind(viewer_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Incoming links, restricted to records the viewer can read.
pub async fn incoming(
    pool: &PgPool,
    target_id: &str,
    readable_space_ids: &[String],
    viewer_id: &str,
) -> Result<Vec<LinkView>> {
    let rows = sqlx::query_as::<_, LinkView>(
        r#"
        SELECT l.kind, l.source_id AS id, r.title
        FROM record_links l
        JOIN records r ON r.id = l.source_id
        WHERE l.target_id = $1
          AND (
              (r.status = 'published' AND r.space_id = ANY($2))
              OR (r.status IN ('pending', 'hidden') AND r.author_id = $3)
          )
        ORDER BY l.kind, l.source_id
        "#,
    )
    .bind(target_id)
    .bind(readable_space_ids)
    .bind(viewer_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Ids among `target_ids` that have been superseded by a readable published
/// record.
pub async fn superseded_ids(
    pool: &PgPool,
    target_ids: &[String],
    readable_space_ids: &[String],
) -> Result<Vec<String>> {
    if target_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_scalar!(
        r#"
        SELECT DISTINCT l.target_id
        FROM record_links l
        JOIN records r ON r.id = l.source_id
        WHERE l.kind = 'supersedes'
          AND l.target_id = ANY($1)
          AND r.status = 'published'
          AND r.space_id = ANY($2)
        "#,
        target_ids,
        readable_space_ids,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Outgoing `derived_from` target ids.
pub async fn derived_from(pool: &PgPool, source_id: &str) -> Result<Vec<String>> {
    let rows = sqlx::query_scalar!(
        r#"
        SELECT target_id FROM record_links
        WHERE source_id = $1 AND kind = 'derived_from'
        ORDER BY target_id
        "#,
        source_id,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
