//! Read one record with its relations (architecture §6.2 `ma3_get`).

use chrono::Duration as ChronoDuration;
use ma3_core::model::{LinkKind, RecordStatus, SpaceKind, Verdict};
use ma3_core::policy::{Action, authorize};
use ma3_core::quota;
use ma3_store::repo::{attestations, flags, links as links_repo, rate, records};

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};

use super::common;
use super::events::{self, FollowupKind};
use super::types::{
    GetParams, LinkIn, LinkOut, MineAttestation, RecentAttestationView, RecordAttestations,
    RecordView,
};

/// Whether an anonymous visitor may see this record's existence.
///
/// Only published Commons records are public; hidden and private records must
/// answer 404 instead of a login redirect.
pub async fn anonymous_visible(ctx: &AppCtx, id: &str) -> AppResult<bool> {
    Ok(records::is_publicly_visible(&ctx.pool, id).await?)
}

/// The moderation reason attached to a hidden record, if the caller may read it.
pub async fn hidden_reason(
    ctx: &AppCtx,
    who: &RequestActor,
    id: &str,
) -> AppResult<Option<String>> {
    let loaded = common::load_record(ctx, who, id).await?;
    let has_open_flag = flags::has_open_flag(&ctx.pool, id).await?;
    let record_ctx = common::record_ctx(&loaded.record, &loaded.space, has_open_flag)?;
    authorize(&who.actor, Action::ReadRecord(&record_ctx))?;
    Ok(loaded.record.hidden_reason.clone())
}

/// Load a record the actor may read.
pub async fn get(ctx: &AppCtx, who: &RequestActor, id: &str) -> AppResult<RecordView> {
    get_with_params(
        ctx,
        who,
        GetParams {
            id: id.to_owned(),
            search_id: None,
        },
    )
    .await
}

/// Load a record and link the read to the caller's search, if any.
///
/// Full Commons reads count toward the daily read quota and fail with
/// `quota_exceeded` when the limit is already reached.
pub async fn get_with_params(
    ctx: &AppCtx,
    who: &RequestActor,
    params: GetParams,
) -> AppResult<RecordView> {
    let id = params.id.as_str();
    who.ensure_active()?;
    let loaded = common::load_record(ctx, who, id).await?;
    let has_open_flag = flags::has_open_flag(&ctx.pool, id).await?;
    let record_ctx = common::record_ctx(&loaded.record, &loaded.space, has_open_flag)?;
    authorize(&who.actor, Action::ReadRecord(&record_ctx))?;

    if loaded.space.ctx.kind == SpaceKind::Commons {
        let (reputation, age_days, _) = common::quota_inputs(ctx, who.user_id()).await?;
        let limit = i64::from(quota::commons_daily_read_limit(reputation, age_days));
        let now = ctx.clock.now();
        let bucket = common::day_bucket("commons_reads", now);
        let used =
            i64::from(rate::get(&ctx.pool, &common::user_subject(who.user_id()), &bucket).await?);
        if used >= limit {
            return Err(AppError::QuotaExceeded(
                "daily Commons read limit reached".into(),
            ));
        }
        rate::incr(
            &ctx.pool,
            &common::user_subject(who.user_id()),
            &bucket,
            1,
            now + ChronoDuration::days(2),
        )
        .await?;
    }

    let record = &loaded.record;
    let content = common::content_from_row(record)?;
    let readable_space_ids = common::readable_space_ids(ctx, who).await?;
    let outgoing =
        links_repo::outgoing_readable(&ctx.pool, id, &readable_space_ids, who.user_id()).await?;
    let incoming = links_repo::incoming(&ctx.pool, id, &readable_space_ids, who.user_id()).await?;
    let counts = attestations::counts(&ctx.pool, id).await?;
    let recent = attestations::recent(&ctx.pool, id, 20).await?;
    let mine = attestations::mine(&ctx.pool, id, who.user_id()).await?;
    let author = records::author_name(&ctx.pool, &record.author_id)
        .await?
        .unwrap_or_else(|| "deleted-user".to_owned());

    let status = record
        .status
        .parse::<RecordStatus>()
        .map_err(|e| AppError::Internal(anyhow::anyhow!("bad status: {e}")))?;

    let links_out = outgoing
        .into_iter()
        .map(|link| {
            Ok(LinkOut {
                kind: link
                    .kind
                    .parse::<LinkKind>()
                    .map_err(|e| AppError::Internal(anyhow::anyhow!("bad link kind: {e}")))?,
                target_id: link.id,
                title: link.title,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    let links_in = incoming
        .into_iter()
        .map(|link| {
            Ok(LinkIn {
                kind: link
                    .kind
                    .parse::<LinkKind>()
                    .map_err(|e| AppError::Internal(anyhow::anyhow!("bad link kind: {e}")))?,
                source_id: link.id,
                title: link.title.unwrap_or_else(|| "deleted record".to_owned()),
            })
        })
        .collect::<AppResult<Vec<_>>>()?;

    let recent = recent
        .into_iter()
        .map(|row| {
            Ok(RecentAttestationView {
                user: row.display_name,
                verdict: row
                    .verdict
                    .parse::<Verdict>()
                    .map_err(|e| AppError::Internal(anyhow::anyhow!("bad verdict: {e}")))?,
                note: row.note,
                environment: row.environment,
                at: row.created_at,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;

    let view = RecordView {
        id: record.id.clone(),
        space: common::space_ref(&loaded.space),
        author,
        url: common::record_url(ctx, id),
        title: content.title,
        summary: content.summary,
        outcome: content.outcome,
        applicable_if: content.applicable_if,
        not_applicable_if: content.not_applicable_if,
        steps: content.steps,
        evidence: content.evidence,
        tags: content.tags,
        target: content.target,
        environment: serde_json::Value::Object(content.environment),
        extra: record.extra.clone(),
        status,
        hidden_reason: record.hidden_reason.clone(),
        publish_at: record.publish_at,
        published_at: record.published_at,
        created_at: record.created_at,
        updated_at: record.updated_at,
        links_out,
        links_in,
        attestations: RecordAttestations {
            confirm: counts.confirm,
            refute: counts.refute,
            recent,
        },
        mine: mine.and_then(|row| {
            row.verdict
                .parse::<Verdict>()
                .ok()
                .map(|verdict| MineAttestation {
                    verdict,
                    note: row.note,
                })
        }),
    };
    events::record_followup(
        ctx,
        who,
        FollowupKind::Get,
        params.search_id.as_deref(),
        Some(&view.id),
    )
    .await;
    Ok(view)
}
