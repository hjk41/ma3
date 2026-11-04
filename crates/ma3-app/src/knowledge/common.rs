//! Shared helpers for the knowledge services.

use chrono::{DateTime, Datelike, Utc};
use ma3_core::model::{Evidence, OrgState, RecordContent, RecordId, RecordStatus, SpaceKind, Step};
use ma3_core::policy::RecordCtx;
use ma3_core::quota;
use ma3_core::secrets;
use ma3_store::repo::records::{self, RecordRow};
use ma3_store::repo::reputation;
use serde_json::Value;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::spaces::{self, ResolvedSpace};

use super::types::SpaceRef;

/// A record plus the resolved space it lives in.
pub struct LoadedRecord {
    pub record: RecordRow,
    pub space: ResolvedSpace,
}

/// Load a record and its space, mapping a missing record to `NotFound`.
pub async fn load_record(ctx: &AppCtx, who: &RequestActor, id: &str) -> AppResult<LoadedRecord> {
    let record = records::get(&ctx.pool, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let space = spaces::space(ctx, who, &record.space_id).await?;
    Ok(LoadedRecord { record, space })
}

/// Build the policy context for a record.
pub fn record_ctx(
    record: &RecordRow,
    space: &ResolvedSpace,
    has_open_flag: bool,
) -> AppResult<RecordCtx> {
    let status = record
        .status
        .parse::<RecordStatus>()
        .map_err(|e| AppError::Internal(anyhow::anyhow!("bad record status: {e}")))?;
    Ok(RecordCtx {
        id: RecordId::new(record.id.clone()),
        space: space.ctx.clone(),
        author: ma3_core::model::UserId::new(record.author_id.clone()),
        status,
        has_open_flag,
    })
}

/// Space display reference.
pub fn space_ref(space: &ResolvedSpace) -> SpaceRef {
    SpaceRef {
        kind: space.ctx.kind,
        name: space.display_name.clone(),
    }
}

/// Public record URL.
pub fn record_url(ctx: &AppCtx, id: &str) -> String {
    let base = ctx.config.public_base_url.as_str().trim_end_matches('/');
    format!("{base}/r/{id}")
}

/// Space ids the actor may read.
pub async fn readable_space_ids(ctx: &AppCtx, who: &RequestActor) -> AppResult<Vec<String>> {
    Ok(spaces::readable_spaces(ctx, who)
        .await?
        .into_iter()
        .map(|space| space.ctx.id.to_string())
        .collect())
}

/// Reputation, account age in days, and creation time for quota decisions.
pub async fn quota_inputs(ctx: &AppCtx, user_id: &str) -> AppResult<(u32, u32, DateTime<Utc>)> {
    let now = ctx.clock.now();
    let reputation = reputation::score(&ctx.pool, user_id).await?;
    let created_at = reputation::account_created_at(&ctx.pool, user_id)
        .await?
        .unwrap_or(now);
    let age_days = now.signed_duration_since(created_at).num_days().max(0) as u32;
    Ok((reputation, age_days, created_at))
}

/// `commons_reads:<yyyymmdd>` / `commons_writes:<yyyymmdd>` bucket.
pub fn day_bucket(prefix: &str, now: DateTime<Utc>) -> String {
    format!(
        "{prefix}:{:04}{:02}{:02}",
        now.year(),
        now.month(),
        now.day()
    )
}

/// Rate-counter subject for a user.
pub fn user_subject(user_id: &str) -> String {
    format!("user:{user_id}")
}

/// Turn a stored row back into editable content.
pub fn content_from_row(record: &RecordRow) -> AppResult<RecordContent> {
    let outcome = record
        .outcome
        .parse()
        .map_err(|e| AppError::Internal(anyhow::anyhow!("bad outcome: {e}")))?;
    let steps: Vec<Step> = serde_json::from_value(record.steps.clone())
        .map_err(|e| AppError::Internal(anyhow::anyhow!("bad steps: {e}")))?;
    let evidence: Vec<Evidence> = serde_json::from_value(record.evidence.clone())
        .map_err(|e| AppError::Internal(anyhow::anyhow!("bad evidence: {e}")))?;
    let target = record
        .target_product
        .clone()
        .map(|product| ma3_core::model::Target {
            product,
            component: record.target_component.clone(),
        });
    Ok(RecordContent {
        title: record.title.clone(),
        summary: record.summary.clone(),
        outcome,
        applicable_if: record.applicable_if.clone(),
        not_applicable_if: record.not_applicable_if.clone(),
        steps,
        evidence,
        tags: record.tags.clone(),
        target,
        environment: record.environment.as_object().cloned().unwrap_or_default(),
        links: Vec::new(),
    })
}

/// Redact secrets in every string field, returning the number of findings.
pub fn redact_content(content: &mut RecordContent) -> usize {
    let mut count = 0;
    redact_string(&mut content.title, &mut count);
    redact_string(&mut content.summary, &mut count);
    for item in &mut content.applicable_if {
        redact_string(item, &mut count);
    }
    for item in &mut content.not_applicable_if {
        redact_string(item, &mut count);
    }
    for tag in &mut content.tags {
        redact_string(tag, &mut count);
    }
    for step in &mut content.steps {
        redact_string(&mut step.action, &mut count);
        if let Some(detail) = &mut step.detail {
            redact_string(detail, &mut count);
        }
    }
    for evidence in &mut content.evidence {
        redact_string(&mut evidence.summary, &mut count);
        if let Some(reference) = &mut evidence.reference {
            redact_string(reference, &mut count);
        }
    }
    if let Some(target) = &mut content.target {
        redact_string(&mut target.product, &mut count);
        if let Some(component) = &mut target.component {
            redact_string(component, &mut count);
        }
    }
    for value in content.environment.values_mut() {
        redact_value(value, &mut count);
    }
    count
}

fn redact_string(text: &mut String, count: &mut usize) {
    let (redacted, findings) = secrets::redact(text);
    if !findings.is_empty() {
        *count += findings.len();
        *text = redacted;
    }
}

fn redact_value(value: &mut Value, count: &mut usize) {
    match value {
        Value::String(text) => redact_string(text, count),
        Value::Array(items) => {
            for item in items {
                redact_value(item, count);
            }
        }
        Value::Object(map) => {
            for nested in map.values_mut() {
                redact_value(nested, count);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Record capacity for a space.
pub fn space_record_limit(space: &ResolvedSpace) -> Option<i64> {
    match space.ctx.kind {
        SpaceKind::Commons => None,
        SpaceKind::Personal => Some(quota::personal_record_limit() as i64),
        SpaceKind::Org => {
            let seats = space
                .seats
                .and_then(|seats| u32::try_from(seats).ok())
                .unwrap_or(quota::TEAM_MIN_SEATS);
            Some(quota::org_record_limit(seats) as i64)
        }
    }
}

/// Organization state for display.
pub fn org_state(space: &ResolvedSpace) -> Option<OrgState> {
    space.ctx.org_state
}
