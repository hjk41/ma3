//! Retrieval and ranking (architecture §7).

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use ma3_core::model::{RecordId, RecordStatus, SpaceKind, Verdict};
use ma3_core::quota;
use ma3_core::ranking::{self, RankInput, RankingConfig};
use ma3_core::validate::FieldError;
use ma3_store::repo::{
    attestations, links as links_repo, rate, reputation, search as search_repo, search_logs,
};
use regex::Regex;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::spaces::{self, ResolvedSpace};

use super::common;
use super::types::{
    HitLinks, Scope, SearchAttestations, SearchHit, SearchParams, SearchResponse, SearchSource,
    SpaceRef,
};

const VECTOR_MIN: f64 = 0.35;
const TRIGRAM_MIN: f64 = 0.30;
const CHANNEL_LIMIT: i64 = 100;
const MAX_LIMIT: u32 = 20;
const EMBED_TIMEOUT: Duration = Duration::from_secs(3);

static IDENTIFIER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9_.-]{4,}").expect("valid identifier regex"));

/// Search readable spaces (MCP origin).
pub async fn search(
    ctx: &AppCtx,
    who: &RequestActor,
    params: SearchParams,
) -> AppResult<SearchResponse> {
    search_with_source(ctx, who, params, SearchSource::Mcp).await
}

/// Search readable spaces, recording where the query came from.
pub async fn search_with_source(
    ctx: &AppCtx,
    who: &RequestActor,
    params: SearchParams,
    source: SearchSource,
) -> AppResult<SearchResponse> {
    let started = Instant::now();
    validate_query(&params.query)?;
    let limit = params.limit.clamp(1, MAX_LIMIT) as usize;

    let mut readable = spaces::readable_spaces(ctx, who).await?;
    readable = filter_spaces(readable, params.scope, params.space.as_deref())?;
    let space_ids: Vec<String> = readable
        .iter()
        .map(|space| space.ctx.id.to_string())
        .collect();

    let tags = normalize_tags(&params.tags);
    let tags_opt = if tags.is_empty() {
        None
    } else {
        Some(tags.as_slice())
    };
    let target = params.target_product.as_deref();

    let mut notice: Option<String> = None;

    // Query embedding; failure degrades to lexical + identifiers.
    let mut query_vector = None;
    match &ctx.embedder {
        Some(embedder) => {
            match tokio::time::timeout(EMBED_TIMEOUT, embedder.embed_query(&params.query)).await {
                Ok(Ok(vector)) => query_vector = Some(vector),
                _ => {
                    notice = Some(
                        "embedding unavailable; results use keyword and identifier matching only"
                            .to_owned(),
                    );
                }
            }
        }
        None => {
            notice = Some(
                "embedding not configured; results use keyword and identifier matching only"
                    .to_owned(),
            );
        }
    }

    let mut vector_ids = Vec::new();
    if let Some(vector) = &query_vector {
        let rows = search_repo::vector_channel(
            &ctx.pool,
            vector,
            &space_ids,
            who.user_id(),
            tags_opt,
            target,
            CHANNEL_LIMIT,
        )
        .await?;
        vector_ids = rows
            .into_iter()
            .filter(|row| row.score >= VECTOR_MIN)
            .map(|row| row.id)
            .collect();
    }

    let trigram_rows = search_repo::trigram_channel(
        &ctx.pool,
        &params.query,
        &space_ids,
        who.user_id(),
        tags_opt,
        target,
        CHANNEL_LIMIT,
    )
    .await?;
    let trigram_ids: Vec<String> = trigram_rows
        .into_iter()
        .filter(|row| row.score >= TRIGRAM_MIN)
        .map(|row| row.id)
        .collect();

    let tokens = identifier_tokens(&params.query);
    let identifier_rows = search_repo::identifier_channel(
        &ctx.pool,
        &tokens,
        &space_ids,
        who.user_id(),
        tags_opt,
        target,
        CHANNEL_LIMIT,
    )
    .await?;
    let identifier_hits: HashSet<RecordId> =
        identifier_rows.into_iter().map(RecordId::new).collect();

    let channels = vec![
        vector_ids
            .into_iter()
            .map(RecordId::new)
            .collect::<Vec<_>>(),
        trigram_ids
            .into_iter()
            .map(RecordId::new)
            .collect::<Vec<_>>(),
    ];
    let fused = ranking::rrf_fuse(&channels, &identifier_hits);
    if fused.is_empty() {
        log_search(
            ctx,
            who,
            &params,
            &[],
            started.elapsed().as_millis() as i32,
            source,
        )
        .await?;
        crate::metrics::search_result_count(params.scope.as_str(), 0);
        return Ok(SearchResponse {
            results: Vec::new(),
            notice,
        });
    }

    let fused_ids: Vec<String> = fused.iter().map(|(id, _)| id.to_string()).collect();
    let summaries = search_repo::summaries(&ctx.pool, &fused_ids, &space_ids).await?;
    let summary_by_id: HashMap<String, search_repo::SummaryRow> = summaries
        .into_iter()
        .map(|row| (row.id.clone(), row))
        .collect();

    let attestation_rows = attestations::for_records(&ctx.pool, &fused_ids).await?;
    let mut attester_ids: Vec<String> = attestation_rows
        .iter()
        .map(|row| row.user_id.clone())
        .collect();
    let author_ids: Vec<String> = summary_by_id
        .values()
        .map(|row| row.author_id.clone())
        .collect();
    attester_ids.extend(author_ids.iter().cloned());
    attester_ids.sort();
    attester_ids.dedup();
    let reputation_by_user = reputation::scores(&ctx.pool, &attester_ids).await?;
    let superseded: HashSet<String> = links_repo::superseded_ids(&ctx.pool, &fused_ids, &space_ids)
        .await?
        .into_iter()
        .collect();

    let fused_by_id: HashMap<String, f64> = fused
        .into_iter()
        .map(|(id, score)| (id.to_string(), score))
        .collect();
    let mut inputs = Vec::with_capacity(summary_by_id.len());
    for (id, summary) in &summary_by_id {
        let kind = summary
            .space_kind
            .parse::<SpaceKind>()
            .map_err(|e| AppError::Internal(anyhow::anyhow!("bad space kind: {e}")))?;
        let mut weighted_up = 0.0;
        let mut weighted_down = 0.0;
        for attestation in attestation_rows.iter().filter(|row| row.record_id == *id) {
            let is_author_in_commons =
                kind == SpaceKind::Commons && attestation.user_id == summary.author_id;
            let weight = ranking::attester_weight(
                is_author_in_commons,
                reputation_by_user
                    .get(&attestation.user_id)
                    .copied()
                    .unwrap_or(0),
            );
            if attestation.verdict == "confirm" {
                weighted_up += weight;
            } else {
                weighted_down += weight;
            }
        }
        inputs.push(RankInput {
            record_id: RecordId::new(id.clone()),
            relevance: fused_by_id.get(id).copied().unwrap_or(0.0),
            weighted_up,
            weighted_down,
            superseded: superseded.contains(id),
            author_reputation: reputation_by_user
                .get(&summary.author_id)
                .copied()
                .unwrap_or(0),
            in_private_space: kind != SpaceKind::Commons,
            published_at: summary.published_at,
        });
    }

    let ranked = ranking::rank(&inputs, &RankingConfig::default());
    let mut ranked: Vec<_> = ranked
        .into_iter()
        .filter(|result| !result.clearly_wrong)
        .collect();

    // Commons daily read quota: truncate instead of failing.
    let (reputation, age_days, _) = common::quota_inputs(ctx, who.user_id()).await?;
    let read_limit = i64::from(quota::commons_daily_read_limit(reputation, age_days));
    let now = ctx.clock.now();
    let bucket = common::day_bucket("commons_reads", now);
    let used =
        i64::from(rate::get(&ctx.pool, &common::user_subject(who.user_id()), &bucket).await?);
    let allowed = (read_limit - used).max(0);
    let mut commons_kept = 0i64;
    let mut truncated = false;
    ranked.retain(|result| {
        let is_commons = summary_by_id
            .get(result.record_id.as_str())
            .is_some_and(|summary| summary.space_kind == "commons");
        if is_commons {
            if commons_kept >= allowed {
                truncated = true;
                return false;
            }
            commons_kept += 1;
        }
        true
    });
    if truncated {
        let message = if used >= read_limit {
            "daily Commons read limit reached; showing private results only"
        } else {
            "daily Commons read limit reached; results truncated"
        };
        notice = Some(match notice {
            Some(existing) => format!("{existing}; {message}"),
            None => message.to_owned(),
        });
    }
    ranked.truncate(limit);

    if commons_kept > 0 {
        rate::incr(
            &ctx.pool,
            &common::user_subject(who.user_id()),
            &bucket,
            commons_kept as i32,
            now + chrono::Duration::days(2),
        )
        .await?;
    }

    let final_ids: Vec<String> = ranked
        .iter()
        .map(|result| result.record_id.to_string())
        .collect();
    log_search(
        ctx,
        who,
        &params,
        &final_ids,
        started.elapsed().as_millis() as i32,
        source,
    )
    .await?;

    let mut results = Vec::with_capacity(ranked.len());
    for result in &ranked {
        let id = result.record_id.as_str();
        let Some(summary) = summary_by_id.get(id) else {
            continue;
        };
        let kind = summary
            .space_kind
            .parse::<SpaceKind>()
            .map_err(|e| AppError::Internal(anyhow::anyhow!("bad space kind: {e}")))?;
        let outcome = summary
            .outcome
            .parse()
            .map_err(|e| AppError::Internal(anyhow::anyhow!("bad outcome: {e}")))?;
        let status = summary
            .status
            .parse::<RecordStatus>()
            .map_err(|e| AppError::Internal(anyhow::anyhow!("bad status: {e}")))?;

        let outgoing =
            links_repo::outgoing_readable(&ctx.pool, id, &space_ids, who.user_id()).await?;
        let incoming = links_repo::incoming(&ctx.pool, id, &space_ids, who.user_id()).await?;
        let derived_from = outgoing
            .iter()
            .filter(|link| link.kind == "derived_from")
            .map(|link| link.id.clone())
            .collect();
        let superseded_by = incoming
            .iter()
            .filter(|link| link.kind == "supersedes")
            .map(|link| link.id.clone())
            .collect();

        let counts = attestations::counts(&ctx.pool, id).await?;
        let mine = attestation_rows
            .iter()
            .find(|row| row.record_id == *id && row.user_id == who.user_id())
            .and_then(|row| row.verdict.parse::<Verdict>().ok());
        let author_reviewed = attestation_rows.iter().any(|row| {
            row.record_id == *id && row.user_id == summary.author_id && row.verdict == "confirm"
        });

        results.push(SearchHit {
            id: id.to_owned(),
            url: common::record_url(ctx, id),
            space: SpaceRef {
                kind,
                name: summary.space_name.clone(),
            },
            title: summary.title.clone(),
            summary: summary.summary.clone(),
            outcome,
            status,
            attestations: SearchAttestations {
                confirm: counts.confirm,
                refute: counts.refute,
                author_reviewed,
                mine,
            },
            links: HitLinks {
                superseded_by,
                derived_from,
            },
            author: summary.author_handle.clone(),
            published_at: summary.published_at,
        });
    }

    crate::metrics::search_result_count(params.scope.as_str(), results.len());
    Ok(SearchResponse { results, notice })
}

fn validate_query(query: &str) -> AppResult<()> {
    let length = query.chars().count();
    if !(1..=2_000).contains(&length) {
        return Err(AppError::Validation(vec![FieldError::new(
            "query",
            "must be 1..=2000 characters",
        )]));
    }
    Ok(())
}

fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(tags.len());
    for tag in tags {
        let normalized = tag.trim().to_lowercase();
        if !normalized.is_empty() {
            out.push(normalized);
        }
    }
    out
}

fn filter_spaces(
    spaces: Vec<ResolvedSpace>,
    scope: Scope,
    handle: Option<&str>,
) -> AppResult<Vec<ResolvedSpace>> {
    let mut filtered: Vec<ResolvedSpace> = match scope {
        Scope::All => spaces,
        Scope::Commons => spaces
            .into_iter()
            .filter(|space| space.ctx.kind == SpaceKind::Commons)
            .collect(),
        Scope::Private => spaces
            .into_iter()
            .filter(|space| space.ctx.kind != SpaceKind::Commons)
            .collect(),
    };
    if let Some(handle) = handle {
        filtered.retain(|space| space.handle.as_deref() == Some(handle));
        if filtered.is_empty() {
            return Err(AppError::NotFound);
        }
    }
    Ok(filtered)
}

fn identifier_tokens(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    for matched in IDENTIFIER_RE.find_iter(query) {
        let token = matched.as_str();
        let has_digit = token.chars().any(|ch| ch.is_ascii_digit());
        let has_underscore = token.contains('_');
        let has_dot = token.contains('.');
        let inner_upper = token.chars().skip(1).any(|ch| ch.is_ascii_uppercase());
        if (has_digit || has_underscore || has_dot || inner_upper)
            && !out.iter().any(|existing| existing == token)
        {
            out.push(token.to_owned());
        }
    }
    out
}

async fn log_search(
    ctx: &AppCtx,
    who: &RequestActor,
    params: &SearchParams,
    result_ids: &[String],
    latency_ms: i32,
    source: SearchSource,
) -> AppResult<()> {
    search_logs::insert_with_source(
        &ctx.pool,
        who.user_id(),
        Some(&who.credential.audit_id()),
        &params.query,
        params.scope.as_str(),
        result_ids,
        latency_ms,
        source.as_str(),
        ctx.clock.now(),
    )
    .await?;
    Ok(())
}
