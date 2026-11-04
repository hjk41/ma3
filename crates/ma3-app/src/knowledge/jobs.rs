//! Background jobs owned by the knowledge core (architecture §11).

use std::time::Duration;

use anyhow::Context;
use ma3_store::repo::{jobs, records, reputation};
use serde_json::Value;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::context::AppCtx;
use crate::jobs::JobRegistry;

/// Kind of the embedding backfill job.
pub const EMBED_RECORD: &str = "embed_record";
/// Kind of the scheduled publication job.
pub const PUBLISH_PENDING: &str = "publish_pending";
/// Kind of the reputation refresh job.
pub const REFRESH_REPUTATION: &str = "refresh_reputation";

/// Compute and store an embedding when it is missing or stale.
pub async fn embed_record(ctx: &AppCtx, record_id: &str) -> anyhow::Result<()> {
    let Some(target) = records::embedding_target(&ctx.pool, record_id).await? else {
        return Ok(());
    };
    if target.embedding_hash.as_deref() == Some(target.content_hash.as_str()) {
        return Ok(());
    }
    let Some(embedder) = &ctx.embedder else {
        return Ok(());
    };
    if target.search_text.trim().is_empty() {
        return Ok(());
    }
    let mut vectors = embedder.embed_documents(&[target.search_text]).await?;
    let vector = vectors
        .pop()
        .context("embedding provider returned no vector")?;
    records::set_embedding(
        &ctx.pool,
        record_id,
        &vector,
        embedder.model(),
        &target.content_hash,
    )
    .await?;
    Ok(())
}

/// Publish a pending record if it is due. Early or already-published jobs are
/// no-ops.
pub async fn publish_pending(ctx: &AppCtx, record_id: &str) -> anyhow::Result<()> {
    let Some(record) = records::get(&ctx.pool, record_id).await? else {
        return Ok(());
    };
    if record.status != "pending" {
        return Ok(());
    }
    let now = ctx.clock.now();
    if let Some(publish_at) = record.publish_at
        && publish_at > now
    {
        return Ok(());
    }
    records::publish(&ctx.pool, record_id, now).await?;
    Ok(())
}

/// Refresh the reputation materialized view.
pub async fn refresh_reputation(ctx: &AppCtx) -> anyhow::Result<()> {
    reputation::refresh(&ctx.pool).await?;
    Ok(())
}

fn payload_record_id(payload: &Value) -> anyhow::Result<String> {
    payload
        .get("record_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .context("job payload is missing record_id")
}

/// Register the knowledge job handlers.
pub fn register(registry: &mut JobRegistry) {
    registry.register(EMBED_RECORD, |job, ctx| async move {
        let record_id = payload_record_id(&job.payload)?;
        embed_record(&ctx, &record_id).await
    });
    registry.register(PUBLISH_PENDING, |job, ctx| async move {
        let record_id = payload_record_id(&job.payload)?;
        publish_pending(&ctx, &record_id).await
    });
    registry.register(REFRESH_REPUTATION, |_job, ctx| async move {
        refresh_reputation(&ctx).await
    });
}

/// Enqueue a reputation refresh every ten minutes.
pub async fn run_scheduler(pool: PgPool, token: CancellationToken) {
    loop {
        if token.is_cancelled() {
            break;
        }
        let now = chrono::Utc::now();
        let key = format!("refresh_reputation:{}", now.timestamp());
        if let Err(error) = jobs::enqueue(
            &pool,
            REFRESH_REPUTATION,
            serde_json::json!({}),
            Some(now),
            Some(&key),
        )
        .await
        {
            tracing::error!(error = %error, "failed to enqueue refresh_reputation");
        }
        tokio::select! {
            _ = token.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(600)) => {}
        }
    }
}
