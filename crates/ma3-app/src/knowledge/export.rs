//! Streamed space exports (architecture §3.2 `Export`; decision L3-*).
//!
//! Commons has no export path. Personal exports are limited to the owner and
//! org exports to organization owners. Records, links and attestations are read
//! in keyset batches of 500 so memory stays flat.

use chrono::{SecondsFormat, Timelike};
use futures_util::StreamExt;
use futures_util::stream::{self, Stream};
use ma3_core::model::SpaceKind;
use ma3_core::policy::{Action, authorize};
use ma3_store::repo::export as export_repo;
use ma3_store::repo::orgs;
use serde::Serialize;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::spaces;
use crate::spaces::ResolvedSpace;

/// Rows per database batch.
pub const EXPORT_BATCH: i64 = 500;
/// Exports allowed per user per hour.
pub const EXPORTS_PER_HOUR: i32 = 5;

/// Where an export comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    Personal,
    Org,
}

impl ExportKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Org => "org",
        }
    }
}

/// Authorized export metadata; the stream is produced by [`stream_export`].
#[derive(Debug, Clone)]
pub struct ExportPlan {
    pub space_id: String,
    pub kind: ExportKind,
    pub display_name: String,
    pub handle: String,
    pub filename: String,
}

#[derive(Serialize)]
struct SpaceMeta<'a> {
    id: &'a str,
    kind: &'a str,
    name: &'a str,
    handle: &'a str,
}

fn filename(handle: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    format!("ma3-export-{handle}-{}.json", now.format("%Y-%m-%d"))
}

fn plan_from_space(
    space: &ResolvedSpace,
    kind: ExportKind,
    now: chrono::DateTime<chrono::Utc>,
) -> ExportPlan {
    let handle = space.handle.clone().unwrap_or_else(|| match kind {
        ExportKind::Personal => "personal".to_owned(),
        ExportKind::Org => space.ctx.id.to_string(),
    });
    ExportPlan {
        space_id: space.ctx.id.to_string(),
        kind,
        display_name: space.display_name.clone(),
        filename: filename(&handle, now),
        handle,
    }
}

async fn guard_rate(ctx: &AppCtx, who: &RequestActor) -> AppResult<()> {
    let now = ctx.clock.now();
    let bucket = format!("exports:{}", now.format("%Y%m%d%H"));
    let count = crate::rate::incr(
        ctx,
        &format!("user:{}", who.user_id()),
        &bucket,
        1,
        now + chrono::Duration::hours(2),
    )
    .await?;
    if count > EXPORTS_PER_HOUR {
        let seconds = 3600 - (i64::from(now.minute()) * 60 + i64::from(now.second()));
        return Err(AppError::RateLimited {
            retry_after_secs: u64::try_from(seconds.max(1)).unwrap_or(1),
        });
    }
    Ok(())
}

async fn audit(ctx: &AppCtx, who: &RequestActor, plan: &ExportPlan) -> AppResult<()> {
    orgs::audit(
        &ctx.pool,
        who.user_id(),
        "export",
        &plan.space_id,
        &serde_json::json!({
            "space_id": plan.space_id,
            "kind": plan.kind.as_str(),
            "handle": plan.handle,
        }),
        ctx.clock.now(),
    )
    .await?;
    Ok(())
}

/// Authorize and rate-limit a personal export.
pub async fn plan_personal(ctx: &AppCtx, who: &RequestActor) -> AppResult<ExportPlan> {
    let space_id = ma3_store::repo::spaces::personal_space_id(&ctx.pool, who.user_id())
        .await?
        .ok_or(AppError::NotFound)?;
    let space = spaces::space(ctx, who, &space_id).await?;
    authorize(&who.actor, Action::Export(&space.ctx))?;
    guard_rate(ctx, who).await?;
    let plan = plan_from_space(&space, ExportKind::Personal, ctx.clock.now());
    audit(ctx, who, &plan).await?;
    Ok(plan)
}

/// Authorize and rate-limit an organization export (owners only).
pub async fn plan_org(ctx: &AppCtx, who: &RequestActor, slug: &str) -> AppResult<ExportPlan> {
    let org = orgs::find_by_slug(&ctx.pool, slug.trim())
        .await?
        .ok_or(AppError::NotFound)?;
    let space_id = orgs::space_id(&ctx.pool, &org.id)
        .await?
        .ok_or(AppError::NotFound)?;
    let space = spaces::space(ctx, who, &space_id).await?;
    if space.ctx.kind != SpaceKind::Org || space.ctx.actor_role.is_none() {
        return Err(AppError::NotFound);
    }
    authorize(&who.actor, Action::Export(&space.ctx))?;
    guard_rate(ctx, who).await?;
    let plan = plan_from_space(&space, ExportKind::Org, ctx.clock.now());
    audit(ctx, who, &plan).await?;
    Ok(plan)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Records,
    Links,
    Attestations,
    Finished,
}

struct StreamState {
    ctx: AppCtx,
    plan: ExportPlan,
    header: Vec<u8>,
    phase: Phase,
    started: bool,
    first_record: bool,
    first_link: bool,
    first_attestation: bool,
    after_record: Option<String>,
    after_link: Option<(String, String, String)>,
    after_attestation: Option<(String, String)>,
}

fn rows_json<T: Serialize>(rows: &[T], first: &mut bool) -> AppResult<Vec<u8>> {
    let mut buffer = Vec::new();
    for row in rows {
        if !*first {
            buffer.push(b',');
        }
        *first = false;
        serde_json::to_writer(&mut buffer, row)
            .map_err(|error| AppError::Internal(anyhow::Error::new(error)))?;
    }
    Ok(buffer)
}

fn header_chunk(ctx: &AppCtx, plan: &ExportPlan) -> AppResult<Vec<u8>> {
    let meta = SpaceMeta {
        id: &plan.space_id,
        kind: match plan.kind {
            ExportKind::Personal => "personal",
            ExportKind::Org => "org",
        },
        name: &plan.display_name,
        handle: &plan.handle,
    };
    let header = serde_json::json!({
        "format": "ma3.export.v1",
        "exported_at": ctx.clock.now().to_rfc3339_opts(SecondsFormat::Secs, true),
        "space": meta,
    });
    let mut out = serde_json::to_vec(&header)
        .map_err(|error| AppError::Internal(anyhow::Error::new(error)))?;
    // Replace the closing brace with the start of the records array.
    out.pop();
    out.extend_from_slice(b",\"records\":[");
    Ok(out)
}

/// Stream the export as JSON chunks. Call only after a `plan_*` authorization.
pub fn stream_export(
    ctx: AppCtx,
    plan: ExportPlan,
) -> impl Stream<Item = Result<Vec<u8>, AppError>> {
    let header = match header_chunk(&ctx, &plan) {
        Ok(header) => header,
        Err(error) => {
            return stream::once(async move { Err(error) }).boxed();
        }
    };
    let state = StreamState {
        ctx,
        plan,
        header,
        phase: Phase::Records,
        started: false,
        first_record: true,
        first_link: true,
        first_attestation: true,
        after_record: None,
        after_link: None,
        after_attestation: None,
    };
    stream::unfold(state, |mut state| async move {
        if !state.started {
            state.started = true;
            let chunk = state.header.clone();
            return Some((Ok(chunk), state));
        }
        match state.phase {
            Phase::Records => {
                let rows = match export_repo::records_batch(
                    &state.ctx.pool,
                    &state.plan.space_id,
                    state.after_record.as_deref(),
                    EXPORT_BATCH,
                )
                .await
                {
                    Ok(rows) => rows,
                    Err(error) => {
                        state.phase = Phase::Finished;
                        return Some((Err(error.into()), state));
                    }
                };
                if rows.is_empty() {
                    state.phase = Phase::Links;
                    return Some((Ok(b"],\"links\":[".to_vec()), state));
                }
                state.after_record = rows.last().map(|row| row.id.clone());
                match rows_json(&rows, &mut state.first_record) {
                    Ok(chunk) => Some((Ok(chunk), state)),
                    Err(error) => {
                        state.phase = Phase::Finished;
                        Some((Err(error), state))
                    }
                }
            }
            Phase::Links => {
                let after = state.after_link.as_ref().map(|(source, target, kind)| {
                    (source.as_str(), target.as_str(), kind.as_str())
                });
                let rows = match export_repo::links_batch(
                    &state.ctx.pool,
                    &state.plan.space_id,
                    after,
                    EXPORT_BATCH,
                )
                .await
                {
                    Ok(rows) => rows,
                    Err(error) => {
                        state.phase = Phase::Finished;
                        return Some((Err(error.into()), state));
                    }
                };
                if rows.is_empty() {
                    state.phase = Phase::Attestations;
                    return Some((Ok(b"],\"attestations\":[".to_vec()), state));
                }
                state.after_link = rows.last().map(|row| {
                    (
                        row.source_id.clone(),
                        row.target_id.clone(),
                        row.kind.clone(),
                    )
                });
                match rows_json(&rows, &mut state.first_link) {
                    Ok(chunk) => Some((Ok(chunk), state)),
                    Err(error) => {
                        state.phase = Phase::Finished;
                        Some((Err(error), state))
                    }
                }
            }
            Phase::Attestations => {
                let after = state
                    .after_attestation
                    .as_ref()
                    .map(|(record, user)| (record.as_str(), user.as_str()));
                let rows = match export_repo::attestations_batch(
                    &state.ctx.pool,
                    &state.plan.space_id,
                    after,
                    EXPORT_BATCH,
                )
                .await
                {
                    Ok(rows) => rows,
                    Err(error) => {
                        state.phase = Phase::Finished;
                        return Some((Err(error.into()), state));
                    }
                };
                if rows.is_empty() {
                    state.phase = Phase::Finished;
                    return Some((Ok(b"]}".to_vec()), state));
                }
                state.after_attestation = rows
                    .last()
                    .map(|row| (row.record_id.clone(), row.user_id.clone()));
                match rows_json(&rows, &mut state.first_attestation) {
                    Ok(chunk) => Some((Ok(chunk), state)),
                    Err(error) => {
                        state.phase = Phase::Finished;
                        Some((Err(error), state))
                    }
                }
            }
            Phase::Finished => None,
        }
    })
    .boxed()
}

/// Convenience helper used by tests and non-HTTP callers: collect the stream.
pub async fn collect(stream: impl Stream<Item = Result<Vec<u8>, AppError>>) -> AppResult<Vec<u8>> {
    let mut out = Vec::new();
    let mut stream = std::pin::pin!(stream);
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk?);
    }
    Ok(out)
}
