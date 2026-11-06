//! Write pipeline (architecture §5).

use std::time::Duration;

use chrono::Duration as ChronoDuration;
use ma3_core::model::{LinkSpec, RecordStatus, SpaceKind};
use ma3_core::policy::{Action, authorize};
use ma3_core::quota;
use ma3_core::secrets;
use ma3_core::{lifecycle, validate};
use ma3_store::repo::records::{self, NewRecord};
use ma3_store::repo::{jobs, links as links_repo, rate};
use serde_json::json;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult, SimilarRecord};
use crate::ids;
use crate::spaces;

use super::common;
use super::events::{self, FollowupKind};
use super::types::{WriteParams, WriteResult, WriteScope, WriteSpace};

const EMBED_TIMEOUT: Duration = Duration::from_secs(3);

/// Create a record.
///
/// Steps 1–8 of architecture §5: validation, space resolution, idempotency,
/// secret handling, quotas, duplicate detection, persistence and lifecycle.
pub async fn write(
    ctx: &AppCtx,
    who: &RequestActor,
    params: WriteParams,
) -> AppResult<WriteResult> {
    who.ensure_active()?;
    // 1. validation
    let content = params.content();
    let mut validated = validate::validate_content(&content).map_err(AppError::Validation)?;
    let mut content = validated.content.clone();

    let readable_spaces = common::readable_space_ids(ctx, who).await?;
    validate_links(ctx, who, &content.links, &readable_spaces).await?;

    // 2. target space + authorization
    let scope_commons = params.scope == WriteScope::Commons;
    let target =
        spaces::resolve_write_target(ctx, who, scope_commons, params.space.as_deref()).await?;
    authorize(&who.actor, Action::Write(&target.ctx))?;
    let is_commons = target.ctx.kind == SpaceKind::Commons;
    let write_space = WriteSpace {
        kind: target.ctx.kind,
        name: target.display_name.clone(),
        handle: target.handle.clone(),
    };

    let now = ctx.clock.now();
    let input_hash = validate::content_hash(&validated);

    // 3. idempotency (skipped for dry runs)
    if !params.dry_run
        && let Some(key) = params.idempotency_key.as_deref()
    {
        let mut conn = ctx.pool.acquire().await?;
        if let Some((record_id, stored_hash)) =
            records::idempotency_get(&mut conn, who.user_id(), key).await?
        {
            drop(conn);
            if stored_hash != input_hash {
                return Err(AppError::IdempotencyConflict);
            }
            return replay(ctx, who, &record_id, params.search_id.as_deref()).await;
        }
    }

    // 4. secrets
    let mut warnings = Vec::new();
    let findings = secrets::scan_content(&validated);
    if !findings.is_empty() {
        if is_commons {
            crate::metrics::secret_rejection();
            return Err(AppError::SecretDetected(findings));
        }
        let redacted = common::redact_content(&mut content);
        warnings.push(format!("redacted {redacted} secret(s)"));
        validated = validate::validate_content(&content).map_err(AppError::Validation)?;
        content = validated.content.clone();
    }

    // 5. quotas
    let (reputation, age_days, created_at) = common::quota_inputs(ctx, who.user_id()).await?;
    check_quotas(ctx, who, &target, reputation, age_days).await?;

    // 6. duplicate detection
    let mut embedding = None;
    let mut embedding_model = None;
    let mut similar = Vec::new();
    let mut embed_failed = false;
    if let Some(embedder) = &ctx.embedder {
        let text = validate::search_text(&validated);
        match tokio::time::timeout(EMBED_TIMEOUT, embedder.embed_documents(&[text])).await {
            Ok(Ok(mut vectors)) if !vectors.is_empty() => {
                let vector = vectors.remove(0);
                let candidates = records::similar_in_space(
                    &ctx.pool,
                    target.ctx.id.as_str(),
                    who.user_id(),
                    &vector,
                    5,
                )
                .await?;
                let max = candidates
                    .iter()
                    .map(|candidate| candidate.similarity)
                    .fold(0.0, f64::max);
                if max >= ctx.config.dedupe_block && !params.confirm_new {
                    crate::metrics::dedupe_block();
                    return Err(AppError::DuplicateSuspected(
                        candidates
                            .into_iter()
                            .filter(|candidate| candidate.similarity >= ctx.config.dedupe_warn)
                            .map(similar_record)
                            .collect(),
                    ));
                }
                similar = candidates
                    .into_iter()
                    .filter(|candidate| {
                        candidate.similarity >= ctx.config.dedupe_warn
                            && candidate.similarity < ctx.config.dedupe_block
                    })
                    .map(similar_record)
                    .collect();
                embedding_model = Some(embedder.model().to_owned());
                embedding = Some(vector);
            }
            _ => {
                embed_failed = true;
                warnings.push("embedding unavailable; duplicate check skipped".to_owned());
            }
        }
    }

    // 7/8. lifecycle and persistence
    let status = lifecycle::initial_status(target.ctx.kind);
    let publish_at = if is_commons {
        Some(lifecycle::publish_at(
            now,
            lifecycle::buffer_hours(reputation, created_at, now),
        ))
    } else {
        None
    };
    let published_at = if is_commons { None } else { Some(now) };

    if params.dry_run {
        return Ok(WriteResult {
            id: None,
            status: Some(status),
            publish_at,
            url: None,
            space: write_space,
            warnings,
            similar,
        });
    }

    let content_hash = validate::content_hash(&validated);
    let search_text = validate::search_text(&validated);
    let size_bytes = validate::size_bytes(&validated) as i32;
    let id = ids::new_id("vk_");

    let new = NewRecord {
        id: id.clone(),
        space_id: target.ctx.id.to_string(),
        author_id: who.user_id().to_owned(),
        credential_id: Some(who.credential.audit_id()),
        client: who.client.clone(),
        status: status.as_str().to_owned(),
        content: content.clone(),
        size_bytes,
        content_hash: content_hash.clone(),
        search_text,
        embedding: embedding.clone(),
        embedding_model: embedding_model.clone(),
        embedding_hash: embedding.as_ref().map(|_| content_hash.clone()),
        publish_at,
        published_at,
        extra: serde_json::Value::Object(serde_json::Map::new()),
    };

    let mut tx = ctx.pool.begin().await?;
    records::insert(&mut tx, &new).await?;
    for link in &content.links {
        links_repo::insert(&mut tx, &id, link.target_id.as_str(), link.kind.as_str()).await?;
    }
    if let Some(key) = params.idempotency_key.as_deref()
        && let Some((existing_id, existing_hash)) =
            records::idempotency_claim(&mut tx, who.user_id(), key, &id, &input_hash, now).await?
    {
        tx.rollback().await.ok();
        if existing_hash != input_hash {
            return Err(AppError::IdempotencyConflict);
        }
        return replay(ctx, who, &existing_id, params.search_id.as_deref()).await;
    }
    tx.commit().await?;

    // Counters and follow-up jobs happen after the row is durable.
    if is_commons {
        let bucket = common::day_bucket("commons_writes", now);
        rate::incr(
            &ctx.pool,
            &common::user_subject(who.user_id()),
            &bucket,
            1,
            now + ChronoDuration::days(2),
        )
        .await?;
        if let Some(publish_at) = publish_at {
            jobs::enqueue(
                &ctx.pool,
                "publish_pending",
                json!({"record_id": id}),
                Some(publish_at),
                Some(&format!("publish:{id}")),
            )
            .await?;
        }
    }
    if embed_failed && ctx.embedder.is_some() {
        jobs::enqueue(
            &ctx.pool,
            "embed_record",
            json!({"record_id": id}),
            None,
            Some(&format!("embed:{id}")),
        )
        .await?;
    }

    events::record_followup(
        ctx,
        who,
        FollowupKind::Write,
        params.search_id.as_deref(),
        Some(&id),
    )
    .await;

    Ok(WriteResult {
        id: Some(id.clone()),
        status: Some(status),
        publish_at,
        url: Some(common::record_url(ctx, &id)),
        space: write_space,
        warnings,
        similar,
    })
}

fn similar_record(candidate: records::SimilarRow) -> SimilarRecord {
    SimilarRecord {
        id: candidate.id,
        title: candidate.title,
        similarity: candidate.similarity,
    }
}

async fn replay(
    ctx: &AppCtx,
    who: &RequestActor,
    record_id: &str,
    search_id: Option<&str>,
) -> AppResult<WriteResult> {
    let record = records::get(&ctx.pool, record_id)
        .await?
        .ok_or_else(|| AppError::Conflict("idempotent record was deleted".into()))?;
    let status = record
        .status
        .parse::<RecordStatus>()
        .map_err(|e| AppError::Internal(anyhow::anyhow!("bad status: {e}")))?;
    let target = spaces::space(ctx, who, &record.space_id).await?;
    events::record_followup(ctx, who, FollowupKind::Write, search_id, Some(&record.id)).await;
    Ok(WriteResult {
        id: Some(record.id.clone()),
        status: Some(status),
        publish_at: record.publish_at,
        url: Some(common::record_url(ctx, &record.id)),
        space: WriteSpace {
            kind: target.ctx.kind,
            name: target.display_name,
            handle: target.handle,
        },
        warnings: Vec::new(),
        similar: Vec::new(),
    })
}

async fn validate_links(
    ctx: &AppCtx,
    who: &RequestActor,
    links: &[LinkSpec],
    readable_space_ids: &[String],
) -> AppResult<()> {
    if links.is_empty() {
        return Ok(());
    }
    let target_ids: Vec<String> = links
        .iter()
        .map(|link| link.target_id.to_string())
        .collect();
    let readable =
        records::readable_ids(&ctx.pool, &target_ids, who.user_id(), readable_space_ids).await?;
    for link in links {
        if !readable.iter().any(|id| id == link.target_id.as_str()) {
            return Err(AppError::InvalidLink(format!(
                "{}: target {} is missing or not readable",
                link.kind.as_str(),
                link.target_id
            )));
        }
    }
    Ok(())
}

async fn check_quotas(
    ctx: &AppCtx,
    who: &RequestActor,
    target: &crate::spaces::ResolvedSpace,
    reputation: u32,
    age_days: u32,
) -> AppResult<()> {
    match target.ctx.kind {
        SpaceKind::Personal => {
            let used = records::count_in_space(&ctx.pool, target.ctx.id.as_str()).await?;
            let limit = quota::personal_record_limit() as i64;
            if used >= limit {
                return Err(AppError::QuotaExceeded(format!(
                    "personal space record limit reached ({used}/{limit})"
                )));
            }
        }
        SpaceKind::Org => {
            let used = records::count_in_space(&ctx.pool, target.ctx.id.as_str()).await?;
            let seats = target
                .seats
                .and_then(|seats| u32::try_from(seats).ok())
                .unwrap_or(quota::TEAM_MIN_SEATS);
            let limit = quota::org_record_limit(seats) as i64;
            if used >= limit {
                return Err(AppError::QuotaExceeded(format!(
                    "organization record limit reached ({used}/{limit} for {seats} seats)"
                )));
            }
        }
        SpaceKind::Commons => {
            if let Some(limit) = quota::commons_daily_write_limit(reputation, age_days) {
                let bucket = common::day_bucket("commons_writes", ctx.clock.now());
                let used =
                    rate::get(&ctx.pool, &common::user_subject(who.user_id()), &bucket).await?;
                if used >= limit as i32 {
                    return Err(AppError::QuotaExceeded(
                        "daily Commons write limit reached".into(),
                    ));
                }
            }
        }
    }
    Ok(())
}
