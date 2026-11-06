//! Confirm / refute / clear / flag (architecture §6.2 `ma3_attest`).

use ma3_core::model::Verdict;
use ma3_core::policy::{Action, authorize};
use ma3_core::validate::FieldError;
use ma3_store::repo::{attestations, flags};
use serde_json::Value;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::ids;

use super::common;
use super::events::{self, FollowupKind};
use super::types::{AttestParams, AttestResult, AttestVerdict, AttestationCounts};

/// Apply an attestation action.
pub async fn attest(
    ctx: &AppCtx,
    who: &RequestActor,
    params: AttestParams,
) -> AppResult<AttestResult> {
    who.ensure_active()?;
    let loaded = common::load_record(ctx, who, &params.record_id).await?;
    let has_open_flag = flags::has_open_flag(&ctx.pool, &params.record_id).await?;
    let record_ctx = common::record_ctx(&loaded.record, &loaded.space, has_open_flag)?;
    let now = ctx.clock.now();
    let mut flag_id = None;
    let followup = match params.verdict {
        AttestVerdict::Confirm => Some(FollowupKind::Confirm),
        AttestVerdict::Refute => Some(FollowupKind::Refute),
        AttestVerdict::Flag | AttestVerdict::Clear => None,
    };

    match params.verdict {
        AttestVerdict::Confirm | AttestVerdict::Refute => {
            authorize(&who.actor, Action::Attest(&record_ctx))?;
            let verdict = match params.verdict {
                AttestVerdict::Confirm => Verdict::Confirm,
                AttestVerdict::Refute => Verdict::Refute,
                _ => unreachable!("matched above"),
            };
            let environment = Value::Object(params.environment.clone());
            let evidence = Value::Array(params.evidence.clone());
            let credential = who.credential.audit_id();
            let mut tx = ctx.pool.begin().await?;
            attestations::upsert(
                &mut tx,
                &params.record_id,
                who.user_id(),
                verdict.as_str(),
                params.note.as_deref(),
                &environment,
                &evidence,
                Some(&credential),
                now,
            )
            .await?;
            attestations::append_event(
                &mut tx,
                &params.record_id,
                who.user_id(),
                verdict.as_str(),
                params.note.as_deref(),
                &environment,
                &evidence,
                now,
            )
            .await?;
            tx.commit().await?;
        }
        AttestVerdict::Clear => {
            authorize(&who.actor, Action::Attest(&record_ctx))?;
            let environment = Value::Object(params.environment.clone());
            let evidence = Value::Array(params.evidence.clone());
            let mut tx = ctx.pool.begin().await?;
            attestations::clear(&mut tx, &params.record_id, who.user_id()).await?;
            attestations::append_event(
                &mut tx,
                &params.record_id,
                who.user_id(),
                "clear",
                params.note.as_deref(),
                &environment,
                &evidence,
                now,
            )
            .await?;
            tx.commit().await?;
        }
        AttestVerdict::Flag => {
            let Some(reason) = params.reason else {
                return Err(AppError::Validation(vec![FieldError::new(
                    "reason",
                    "is required when verdict = flag",
                )]));
            };
            if params
                .note
                .as_deref()
                .map(|note| note.trim().is_empty())
                .unwrap_or(true)
            {
                return Err(AppError::Validation(vec![FieldError::new(
                    "note",
                    "is required when verdict = flag",
                )]));
            }
            authorize(&who.actor, Action::Flag(&record_ctx))?;
            let id = ids::new_id("flag_");
            let (id, _) = flags::insert_or_get(
                &ctx.pool,
                &id,
                &params.record_id,
                who.user_id(),
                reason.as_str(),
                params.note.as_deref(),
                now,
            )
            .await?;
            flag_id = Some(id);
        }
    }

    if let Some(kind) = followup {
        events::record_followup(
            ctx,
            who,
            kind,
            params.search_id.as_deref(),
            Some(&params.record_id),
        )
        .await;
    }

    let counts = attestations::counts(&ctx.pool, &params.record_id).await?;
    let mine = attestations::mine(&ctx.pool, &params.record_id, who.user_id())
        .await?
        .and_then(|row| row.verdict.parse::<Verdict>().ok());

    Ok(AttestResult {
        record_id: params.record_id,
        attestations: AttestationCounts {
            confirm: counts.confirm,
            refute: counts.refute,
        },
        mine,
        flag_id,
    })
}
