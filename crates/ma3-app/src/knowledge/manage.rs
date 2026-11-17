//! Record management: publish / edit / delete / share (architecture §6.2).

use std::time::Duration;

use chrono::Duration as ChronoDuration;
use ma3_core::model::{OrgState, RecordContent, RecordStatus, SpaceKind, Target};
use ma3_core::policy::{Action, authorize};
use ma3_core::quota;
use ma3_core::secrets;
use ma3_core::{lifecycle, validate};
use ma3_store::repo::records::{self, ContentUpdate, NewRecord};
use ma3_store::repo::{flags, jobs, links as links_repo, rate};
use serde_json::json;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::ids;
use crate::spaces;

use super::common;
use super::types::{EditFields, ManageAction, ManageParams, ManageResult};

const EMBED_TIMEOUT: Duration = Duration::from_secs(3);

/// Perform a management action on one record.
pub async fn manage(
    ctx: &AppCtx,
    who: &RequestActor,
    params: ManageParams,
) -> AppResult<ManageResult> {
    who.ensure_active()?;
    let loaded = common::load_record(ctx, who, &params.record_id).await?;
    // Read-only orgs keep moderation available: deleting a record (e.g. a leaked
    // secret) must never wait for a payment. Creating/changing content is blocked.
    if loaded.space.ctx.kind == SpaceKind::Org
        && loaded.space.ctx.org_state == Some(OrgState::ReadOnly)
        && !matches!(params.action, ManageAction::Delete)
    {
        return Err(AppError::OrgReadOnly);
    }
    match params.action {
        ManageAction::Publish => publish(ctx, who, &params.record_id).await,
        ManageAction::Edit => edit(ctx, who, &params.record_id, params.fields).await,
        ManageAction::Delete => delete(ctx, who, &params.record_id).await,
        ManageAction::Share => share(ctx, who, &params.record_id).await,
    }
}

async fn publish(ctx: &AppCtx, who: &RequestActor, record_id: &str) -> AppResult<ManageResult> {
    let loaded = common::load_record(ctx, who, record_id).await?;
    let has_open_flag = flags::has_open_flag(&ctx.pool, record_id).await?;
    let record_ctx = common::record_ctx(&loaded.record, &loaded.space, has_open_flag)?;
    authorize(&who.actor, Action::Publish(&record_ctx))?;

    let now = ctx.clock.now();
    if !records::publish(&ctx.pool, record_id, now).await? {
        return Err(AppError::InvalidState(
            "record is no longer pending".to_owned(),
        ));
    }
    jobs::cancel_publish_jobs(&ctx.pool, record_id).await?;

    Ok(ManageResult {
        record_id: record_id.to_owned(),
        action: ManageAction::Publish.as_str().to_owned(),
        status: Some(RecordStatus::Published.as_str().to_owned()),
        new_record_id: None,
    })
}

async fn edit(
    ctx: &AppCtx,
    who: &RequestActor,
    record_id: &str,
    fields: Option<EditFields>,
) -> AppResult<ManageResult> {
    let loaded = common::load_record(ctx, who, record_id).await?;
    let has_open_flag = flags::has_open_flag(&ctx.pool, record_id).await?;
    let record_ctx = common::record_ctx(&loaded.record, &loaded.space, has_open_flag)?;
    authorize(&who.actor, Action::EditPending(&record_ctx))?;

    let mut content = common::content_from_row(&loaded.record)?;
    if let Some(fields) = fields {
        apply_fields(&mut content, &fields);
    }
    let mut validated = validate::validate_content(&content).map_err(AppError::Validation)?;
    let findings = secrets::scan_content(&validated);
    if !findings.is_empty() {
        if loaded.space.ctx.kind == SpaceKind::Commons {
            crate::metrics::secret_rejection();
            return Err(AppError::SecretDetected(findings));
        }
        common::redact_content(&mut content);
        validated = validate::validate_content(&content).map_err(AppError::Validation)?;
    }
    content = validated.content.clone();

    let now = ctx.clock.now();
    let (reputation, _, created_at) = common::quota_inputs(ctx, who.user_id()).await?;
    let publish_at = Some(lifecycle::publish_at(
        now,
        lifecycle::buffer_hours(reputation, created_at, now),
    ));
    let content_hash = validate::content_hash(&validated);
    let search_text = validate::search_text(&validated);

    // Re-embed when possible; otherwise clear the stale vector and enqueue.
    let mut embedding = None;
    let mut embedding_model = None;
    let mut embed_failed = false;
    if let Some(embedder) = &ctx.embedder {
        match tokio::time::timeout(
            EMBED_TIMEOUT,
            embedder.embed_documents(std::slice::from_ref(&search_text)),
        )
        .await
        {
            Ok(Ok(mut vectors)) if !vectors.is_empty() => {
                embedding = Some(vectors.remove(0));
                embedding_model = Some(embedder.model().to_owned());
            }
            _ => embed_failed = true,
        }
    }

    let update = ContentUpdate {
        content,
        size_bytes: validate::size_bytes(&validated) as i32,
        content_hash: content_hash.clone(),
        search_text,
        embedding: embedding.clone(),
        embedding_model,
        embedding_hash: embedding.as_ref().map(|_| content_hash),
        publish_at,
        updated_at: now,
    };

    let mut tx = ctx.pool.begin().await?;
    records::update_content(&mut tx, record_id, &update).await?;
    tx.commit().await?;

    jobs::cancel_publish_jobs(&ctx.pool, record_id).await?;
    if let Some(publish_at) = publish_at {
        jobs::enqueue(
            &ctx.pool,
            "publish_pending",
            json!({"record_id": record_id}),
            Some(publish_at),
            Some(&format!("publish:{record_id}:{}", now.timestamp_millis())),
        )
        .await?;
    }
    if embed_failed && ctx.embedder.is_some() {
        jobs::enqueue(
            &ctx.pool,
            "embed_record",
            json!({"record_id": record_id}),
            None,
            Some(&format!("embed:{record_id}:{}", now.timestamp_millis())),
        )
        .await?;
    }

    Ok(ManageResult {
        record_id: record_id.to_owned(),
        action: ManageAction::Edit.as_str().to_owned(),
        status: Some(RecordStatus::Pending.as_str().to_owned()),
        new_record_id: None,
    })
}

async fn delete(ctx: &AppCtx, who: &RequestActor, record_id: &str) -> AppResult<ManageResult> {
    let loaded = common::load_record(ctx, who, record_id).await?;
    let has_open_flag = flags::has_open_flag(&ctx.pool, record_id).await?;
    let record_ctx = common::record_ctx(&loaded.record, &loaded.space, has_open_flag)?;
    authorize(&who.actor, Action::Delete(&record_ctx))?;

    if !records::delete(&ctx.pool, record_id).await? {
        return Err(AppError::NotFound);
    }
    jobs::cancel_publish_jobs(&ctx.pool, record_id).await?;

    Ok(ManageResult {
        record_id: record_id.to_owned(),
        action: ManageAction::Delete.as_str().to_owned(),
        status: Some("deleted".to_owned()),
        new_record_id: None,
    })
}

async fn share(ctx: &AppCtx, who: &RequestActor, record_id: &str) -> AppResult<ManageResult> {
    let loaded = common::load_record(ctx, who, record_id).await?;
    let has_open_flag = flags::has_open_flag(&ctx.pool, record_id).await?;
    let record_ctx = common::record_ctx(&loaded.record, &loaded.space, has_open_flag)?;
    authorize(&who.actor, Action::Share(&record_ctx))?;

    let mut content = common::content_from_row(&loaded.record)?;
    content.links = Vec::new();
    let validated = validate::validate_content(&content).map_err(AppError::Validation)?;
    let findings = secrets::scan_content(&validated);
    if !findings.is_empty() {
        crate::metrics::secret_rejection();
        return Err(AppError::SecretDetected(findings));
    }

    let target = spaces::resolve_write_target(ctx, who, true, None).await?;
    authorize(&who.actor, Action::Write(&target.ctx))?;

    let now = ctx.clock.now();
    let (reputation, age_days, created_at) = common::quota_inputs(ctx, who.user_id()).await?;
    if let Some(limit) = quota::commons_daily_write_limit(reputation, age_days) {
        let bucket = common::day_bucket("commons_writes", now);
        let used = rate::get(&ctx.pool, &common::user_subject(who.user_id()), &bucket).await?;
        if used >= limit as i32 {
            return Err(AppError::QuotaExceeded(
                "daily Commons write limit reached".into(),
            ));
        }
    }

    let content_hash = validate::content_hash(&validated);
    let search_text = validate::search_text(&validated);

    // Reuse the original vector when it matches the copied content.
    let (embedding, embedding_model, embedding_hash, embed_failed) =
        if loaded.record.embedding_hash.as_deref() == Some(loaded.record.content_hash.as_str()) {
            let vector = records::embedding_vector(&ctx.pool, record_id).await?;
            let model = loaded.record.embedding_model.clone();
            let hash = vector.as_ref().map(|_| content_hash.clone());
            (vector, model, hash, false)
        } else if let Some(embedder) = &ctx.embedder {
            match tokio::time::timeout(
                EMBED_TIMEOUT,
                embedder.embed_documents(std::slice::from_ref(&search_text)),
            )
            .await
            {
                Ok(Ok(mut vectors)) if !vectors.is_empty() => (
                    Some(vectors.remove(0)),
                    Some(embedder.model().to_owned()),
                    Some(content_hash.clone()),
                    false,
                ),
                _ => (None, None, None, true),
            }
        } else {
            (None, None, None, false)
        };

    let publish_at = Some(lifecycle::publish_at(
        now,
        lifecycle::buffer_hours(reputation, created_at, now),
    ));
    let new_id = ids::new_id("vk_");
    let new = NewRecord {
        id: new_id.clone(),
        space_id: target.ctx.id.to_string(),
        author_id: who.user_id().to_owned(),
        credential_id: Some(who.credential.audit_id()),
        client: who.client.clone(),
        status: RecordStatus::Pending.as_str().to_owned(),
        content,
        size_bytes: validate::size_bytes(&validated) as i32,
        content_hash,
        search_text,
        embedding,
        embedding_model,
        embedding_hash,
        publish_at,
        published_at: None,
        extra: serde_json::Value::Object(serde_json::Map::new()),
    };

    let mut tx = ctx.pool.begin().await?;
    records::insert(&mut tx, &new).await?;
    links_repo::insert(&mut tx, &new_id, record_id, "derived_from").await?;
    tx.commit().await?;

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
            json!({"record_id": new_id}),
            Some(publish_at),
            Some(&format!("publish:{new_id}")),
        )
        .await?;
    }
    if embed_failed && ctx.embedder.is_some() {
        jobs::enqueue(
            &ctx.pool,
            "embed_record",
            json!({"record_id": new_id}),
            None,
            Some(&format!("embed:{new_id}")),
        )
        .await?;
    }

    Ok(ManageResult {
        record_id: record_id.to_owned(),
        action: ManageAction::Share.as_str().to_owned(),
        status: Some(RecordStatus::Pending.as_str().to_owned()),
        new_record_id: Some(new_id),
    })
}

fn apply_fields(content: &mut RecordContent, fields: &EditFields) {
    if let Some(title) = &fields.title {
        content.title = title.clone();
    }
    if let Some(summary) = &fields.summary {
        content.summary = summary.clone();
    }
    if let Some(outcome) = fields.outcome {
        content.outcome = outcome;
    }
    if let Some(items) = &fields.applicable_if {
        content.applicable_if = items.clone();
    }
    if let Some(items) = &fields.not_applicable_if {
        content.not_applicable_if = items.clone();
    }
    if let Some(steps) = &fields.steps {
        content.steps = steps.clone();
    }
    if let Some(evidence) = &fields.evidence {
        content.evidence = evidence.clone();
    }
    if let Some(tags) = &fields.tags {
        content.tags = tags.clone();
    }
    if let Some(product) = &fields.target_product {
        let product = product.trim();
        content.target = if product.is_empty() {
            None
        } else {
            Some(Target {
                product: product.to_owned(),
                component: content
                    .target
                    .as_ref()
                    .and_then(|target| target.component.clone()),
            })
        };
    }
    if let Some(component) = &fields.target_component {
        let component = component.trim();
        if let Some(target) = &mut content.target {
            target.component = (!component.is_empty()).then(|| component.to_owned());
        }
    }
    if let Some(environment) = &fields.environment {
        content.environment = environment.clone();
    }
}
