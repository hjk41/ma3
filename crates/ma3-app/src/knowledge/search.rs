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
use crate::ids;
use crate::spaces::{self, ResolvedSpace};

use super::common;
use super::events;
use super::types::{
    ChannelCandidateTrace, ChannelState, ChannelTrace, HitLinks, RankedCandidateTrace,
    RemovalReason, Scope, SearchAttestations, SearchExplanation, SearchHit, SearchOptions,
    SearchOutcome, SearchParams, SearchResponse, SearchSource, SearchTrace, SpaceRef, TraceChannel,
};

const CHANNEL_LIMIT: i64 = 100;
const MAX_LIMIT: u32 = 20;
const EMBED_TIMEOUT: Duration = Duration::from_secs(3);

static IDENTIFIER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9_.-]{4,}").expect("valid identifier regex"));

/// How a diagnostic run should obtain its query embedding.
#[derive(Debug, Clone)]
pub(crate) enum QueryEmbedding {
    /// Ask the configured provider (ordinary search behavior).
    Fresh,
    /// Reuse both the vector and its availability state, including the original
    /// timeout/error distinction. A missing vector must never trigger a retry.
    Reuse {
        vector: Option<Vec<f32>>,
        state: ChannelState,
    },
}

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
    let options = SearchOptions {
        source,
        ..SearchOptions::default()
    };
    Ok(run_search(ctx, who, params, options, QueryEmbedding::Fresh)
        .await?
        .response)
}

/// Search and return the ranking breakdown used by `/admin/search-lab`.
///
/// The default options also record the query and count Commons reads; the
/// admin page opts out of both.
pub async fn search_with_options(
    ctx: &AppCtx,
    who: &RequestActor,
    params: SearchParams,
    options: SearchOptions,
) -> AppResult<SearchOutcome> {
    run_search(ctx, who, params, options, QueryEmbedding::Fresh).await
}

/// Like [`search_with_options`], but controls whether the query embedding is
/// computed or reused from a baseline run.
pub(crate) async fn search_with_embedding(
    ctx: &AppCtx,
    who: &RequestActor,
    params: SearchParams,
    options: SearchOptions,
    query_embedding: QueryEmbedding,
) -> AppResult<SearchOutcome> {
    run_search(ctx, who, params, options, query_embedding).await
}

async fn run_search(
    ctx: &AppCtx,
    who: &RequestActor,
    params: SearchParams,
    options: SearchOptions,
    query_embedding: QueryEmbedding,
) -> AppResult<SearchOutcome> {
    who.ensure_active()?;
    let started = Instant::now();
    let search_id = ids::new_id("srch_");
    validate_query(&params.query)?;
    options.retrieval.validate().map_err(AppError::Validation)?;
    let retrieval = options.retrieval;
    let limit = params.limit.clamp(1, MAX_LIMIT) as usize;

    let readable = selected_spaces(ctx, who, params.scope, params.space.as_deref()).await?;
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
    let target_component = params.target_component.as_deref();

    let mut notice: Option<String> = None;

    // Query embedding; failure degrades to lexical + identifiers. A caller that
    // supplies a baseline result never re-queries the provider, even when the
    // baseline was degraded, so comparisons cannot silently diverge.
    let reused_state = match &query_embedding {
        QueryEmbedding::Fresh => None,
        QueryEmbedding::Reuse { state, .. } => Some(*state),
    };
    let mut query_vector = match query_embedding {
        QueryEmbedding::Reuse { vector, .. } if retrieval.vector_enabled => vector,
        _ => None,
    };
    let mut vector_state = if !retrieval.vector_enabled {
        ChannelState::Disabled
    } else if let Some(state) = reused_state {
        if matches!(state, ChannelState::Error | ChannelState::Timeout) {
            notice = Some(
                "embedding unavailable; results use keyword and identifier matching only"
                    .to_owned(),
            );
        } else if state == ChannelState::Unconfigured {
            notice = Some(
                "embedding not configured; results use keyword and identifier matching only"
                    .to_owned(),
            );
        }
        state
    } else if ctx.embedder.is_some() {
        ChannelState::Available
    } else {
        ChannelState::Unconfigured
    };
    if retrieval.vector_enabled && reused_state.is_none() {
        match &ctx.embedder {
            Some(embedder) => {
                match tokio::time::timeout(EMBED_TIMEOUT, embedder.embed_query(&params.query)).await
                {
                    Ok(Ok(vector)) => query_vector = Some(vector),
                    Ok(Err(_)) => {
                        vector_state = ChannelState::Error;
                        notice = Some(
                            "embedding unavailable; results use keyword and identifier matching only"
                                .to_owned(),
                        );
                    }
                    Err(_) => {
                        vector_state = ChannelState::Timeout;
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
    }

    let mut vector_ids = Vec::new();
    let mut vector_scores: HashMap<String, f64> = HashMap::new();
    let mut vector_rows = Vec::new();
    let mut vector_threshold = None;
    if let Some(vector) = &query_vector {
        vector_rows = search_repo::vector_channel(
            &ctx.pool,
            vector,
            &space_ids,
            who.user_id(),
            tags_opt,
            target,
            target_component,
            CHANNEL_LIMIT,
        )
        .await?;
        // Absolute + relative gate: an unrelated corpus scores ~0.4 against any
        // query, so a fixed low floor let noise fill every result list.
        let best = vector_rows
            .iter()
            .map(|row| row.score)
            .fold(0.0_f64, f64::max);
        let threshold = retrieval.vector_threshold(best);
        vector_threshold = Some(threshold);
        for row in vector_rows.iter().filter(|row| row.score >= threshold) {
            vector_scores.insert(row.id.clone(), row.score);
            vector_ids.push(row.id.clone());
        }
    }

    let (trigram_rows, trigram_state, trigram_min) = if retrieval.trigram_enabled {
        let rows = search_repo::trigram_channel(
            &ctx.pool,
            &params.query,
            &space_ids,
            who.user_id(),
            tags_opt,
            target,
            target_component,
            retrieval.trigram_floor,
            CHANNEL_LIMIT,
        )
        .await?;
        let best_trigram = rows.iter().map(|row| row.score).fold(0.0_f64, f64::max);
        (
            rows,
            ChannelState::Available,
            Some(retrieval.trigram_threshold(best_trigram)),
        )
    } else {
        (Vec::new(), ChannelState::Disabled, None)
    };
    let mut keyword_scores: HashMap<String, f64> = HashMap::new();
    let mut trigram_ids: Vec<String> = Vec::new();
    for row in trigram_rows
        .iter()
        .filter(|row| trigram_min.is_some_and(|threshold| row.score >= threshold))
    {
        keyword_scores.insert(row.id.clone(), row.score);
        trigram_ids.push(row.id.clone());
    }

    let tokens = identifier_tokens(&params.query);
    let identifier_state = if !retrieval.identifier_enabled || tokens.is_empty() {
        ChannelState::Disabled
    } else {
        ChannelState::Available
    };
    let identifier_rows = if retrieval.identifier_enabled {
        search_repo::identifier_channel(
            &ctx.pool,
            &tokens,
            &space_ids,
            who.user_id(),
            tags_opt,
            target,
            target_component,
            CHANNEL_LIMIT,
        )
        .await?
    } else {
        Vec::new()
    };
    let identifier_hits: HashSet<RecordId> = identifier_rows.iter().map(RecordId::new).collect();

    let identifier_tokens = if options.trace && !identifier_rows.is_empty() && !tokens.is_empty() {
        search_repo::identifier_tokens_for(&ctx.pool, &identifier_rows, &tokens).await?
    } else {
        HashMap::new()
    };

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

    // Trace mode resolves metadata for every raw candidate (including
    // below-threshold rows), restricted to the same readable spaces as search.
    let trace_summaries = if options.trace {
        let mut candidate_ids: Vec<String> = vector_rows
            .iter()
            .map(|row| row.id.clone())
            .chain(trigram_rows.iter().map(|row| row.id.clone()))
            .chain(identifier_rows.iter().cloned())
            .collect();
        candidate_ids.sort();
        candidate_ids.dedup();
        let rows =
            search_repo::summaries_visible(&ctx.pool, &candidate_ids, &space_ids, who.user_id())
                .await?;
        rows.into_iter()
            .map(|row| (row.id.clone(), row))
            .collect::<HashMap<_, _>>()
    } else {
        HashMap::new()
    };

    if fused.is_empty() {
        if options.record_log {
            log_search(
                ctx,
                who,
                &params,
                &[],
                started.elapsed().as_millis() as i32,
                &search_id,
                options.source,
            )
            .await?;
            events::record_search(ctx, who, &search_id, options.source.as_str()).await;
        }
        if options.record_metrics {
            crate::metrics::search_result_count(params.scope.as_str(), 0);
        }
        let trace = options.trace.then(|| SearchTrace {
            channels: build_channel_traces(
                vector_state,
                &vector_rows,
                vector_threshold,
                trigram_state,
                &trigram_rows,
                trigram_min,
                identifier_state,
                &identifier_rows,
                &identifier_tokens,
                &trace_summaries,
            ),
            ranked: Vec::new(),
            final_count: 0,
        });
        let notice = notice.or_else(|| {
            Some(
                "no sufficiently relevant records; try other keywords, or solve it and record the \
                 verified outcome with ma3_write"
                    .to_owned(),
            )
        });
        return Ok(SearchOutcome {
            response: SearchResponse {
                results: Vec::new(),
                search_id: search_id.clone(),
                notice,
            },
            explanations: Vec::new(),
            trace,
            query_vector,
        });
    }

    let fused_ids: Vec<String> = fused.iter().map(|(id, _)| id.to_string()).collect();
    let summary_by_id: HashMap<String, search_repo::SummaryRow> = if options.trace {
        trace_summaries
    } else {
        search_repo::summaries(&ctx.pool, &fused_ids, &space_ids)
            .await?
            .into_iter()
            .map(|row| (row.id.clone(), row))
            .collect()
    };

    let fused_by_id: HashMap<String, f64> = fused
        .into_iter()
        .map(|(id, score)| (id.to_string(), score))
        .collect();
    let attestation_rows = attestations::for_records(&ctx.pool, &fused_ids).await?;
    let mut attester_ids: Vec<String> = attestation_rows
        .iter()
        .map(|row| row.user_id.clone())
        .collect();
    let author_ids: Vec<String> = fused_by_id
        .keys()
        .filter_map(|id| summary_by_id.get(id))
        .map(|summary| summary.author_id.clone())
        .collect();
    attester_ids.extend(author_ids.iter().cloned());
    attester_ids.sort();
    attester_ids.dedup();
    let reputation_by_user = reputation::scores(&ctx.pool, &attester_ids).await?;
    let superseded: HashSet<String> = links_repo::superseded_ids(&ctx.pool, &fused_ids, &space_ids)
        .await?
        .into_iter()
        .collect();

    let mut inputs = Vec::with_capacity(fused_by_id.len());
    for (id, relevance) in &fused_by_id {
        let Some(summary) = summary_by_id.get(id) else {
            continue;
        };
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
            relevance: *relevance,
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

    let ranked_all = ranking::rank(&inputs, &RankingConfig::default());
    let mut ranked: Vec<_> = ranked_all
        .iter()
        .filter(|result| !result.clearly_wrong)
        .cloned()
        .collect();

    let mut commons_kept = 0i64;
    if options.consume_quota {
        // Commons daily read quota: truncate instead of failing.
        let (reputation, age_days, _) = common::quota_inputs(ctx, who.user_id()).await?;
        let read_limit = i64::from(quota::commons_daily_read_limit(reputation, age_days));
        let now = ctx.clock.now();
        let bucket = common::day_bucket("commons_reads", now);
        let used =
            i64::from(rate::get(&ctx.pool, &common::user_subject(who.user_id()), &bucket).await?);
        let allowed = (read_limit - used).max(0);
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
    }
    ranked.truncate(limit);

    let final_ids: Vec<String> = ranked
        .iter()
        .map(|result| result.record_id.to_string())
        .collect();
    let trace = options.trace.then(|| {
        let final_ranks: HashMap<&str, usize> = ranked
            .iter()
            .enumerate()
            .map(|(index, result)| (result.record_id.as_str(), index + 1))
            .collect();
        let ranked_trace = ranked_all
            .iter()
            .filter_map(|result| {
                let id = result.record_id.as_str();
                let summary = summary_by_id.get(id)?;
                let rank = final_ranks.get(id).copied();
                let removal = if result.clearly_wrong {
                    Some(RemovalReason::ClearlyWrong)
                } else if rank.is_none() {
                    Some(RemovalReason::BeyondLimit)
                } else {
                    None
                };
                Some(RankedCandidateTrace {
                    record_id: id.to_owned(),
                    title: summary.title.clone(),
                    space: summary.space_name.clone(),
                    status: summary.status.clone(),
                    rrf: result.relevance,
                    final_score: result.final_score,
                    rank,
                    removal,
                })
            })
            .collect();
        SearchTrace {
            channels: build_channel_traces(
                vector_state,
                &vector_rows,
                vector_threshold,
                trigram_state,
                &trigram_rows,
                trigram_min,
                identifier_state,
                &identifier_rows,
                &identifier_tokens,
                &summary_by_id,
            ),
            ranked: ranked_trace,
            final_count: ranked.len(),
        }
    });
    if options.record_log {
        log_search(
            ctx,
            who,
            &params,
            &final_ids,
            started.elapsed().as_millis() as i32,
            &search_id,
            options.source,
        )
        .await?;
        events::record_search(ctx, who, &search_id, options.source.as_str()).await;
    }

    let explanations = if options.explain {
        ranked
            .iter()
            .map(|result| SearchExplanation {
                record_id: result.record_id.to_string(),
                vector_score: vector_scores.get(result.record_id.as_str()).copied(),
                keyword_score: keyword_scores.get(result.record_id.as_str()).copied(),
                identifier_match: identifier_hits.contains(&result.record_id),
                rrf: result.relevance,
                label: result.label.clone(),
                superseded: result.label == ranking::LABEL_CLEARLY_WRONG
                    && superseded.contains(result.record_id.as_str()),
                clearly_wrong: result.clearly_wrong,
                capped: result.capped,
                rel_eff: result.rel_eff,
                weighted_up: result.weighted_up,
                weighted_down: result.weighted_down,
                wilson_l: result.wilson_l,
                wilson_u: result.wilson_u,
                q_vote: result.q_vote,
                q_author: result.q_author,
                q_private: result.q_private,
                q: result.q,
                final_score: result.final_score,
                author_reputation: result.author_reputation,
            })
            .collect()
    } else {
        Vec::new()
    };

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
            author: summary.author_name.clone(),
            published_at: summary.published_at,
        });
    }

    if options.record_metrics {
        crate::metrics::search_result_count(params.scope.as_str(), results.len());
    }
    Ok(SearchOutcome {
        response: SearchResponse {
            results,
            search_id,
            notice,
        },
        explanations,
        trace,
        query_vector,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_channel_traces(
    vector_state: ChannelState,
    vector_rows: &[search_repo::ScoredId],
    vector_threshold: Option<f64>,
    trigram_state: ChannelState,
    trigram_rows: &[search_repo::ScoredId],
    trigram_threshold: Option<f64>,
    identifier_state: ChannelState,
    identifier_rows: &[String],
    identifier_tokens: &HashMap<String, Vec<String>>,
    summaries: &HashMap<String, search_repo::SummaryRow>,
) -> Vec<ChannelTrace> {
    let scored_candidates = |rows: &[search_repo::ScoredId], threshold: Option<f64>| {
        rows.iter()
            .filter_map(|row| {
                let summary = summaries.get(&row.id)?;
                Some(ChannelCandidateTrace {
                    record_id: row.id.clone(),
                    title: summary.title.clone(),
                    space: summary.space_name.clone(),
                    status: summary.status.clone(),
                    score: Some(row.score),
                    admitted: threshold.is_some_and(|value| row.score >= value),
                    tokens: Vec::new(),
                })
            })
            .collect::<Vec<_>>()
    };

    let vector_candidates = scored_candidates(vector_rows, vector_threshold);
    let trigram_candidates = scored_candidates(trigram_rows, trigram_threshold);
    let identifier_candidates = identifier_rows
        .iter()
        .filter_map(|id| {
            let summary = summaries.get(id)?;
            Some(ChannelCandidateTrace {
                record_id: id.clone(),
                title: summary.title.clone(),
                space: summary.space_name.clone(),
                status: summary.status.clone(),
                score: None,
                admitted: true,
                tokens: identifier_tokens.get(id).cloned().unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();

    let channel = |channel: TraceChannel,
                   state: ChannelState,
                   threshold: Option<f64>,
                   candidates: Vec<ChannelCandidateTrace>| {
        let admitted = candidates.iter().filter(|row| row.admitted).count();
        ChannelTrace {
            channel,
            state,
            threshold,
            limit: CHANNEL_LIMIT as usize,
            returned: candidates.len(),
            admitted,
            candidates,
        }
    };

    vec![
        channel(
            TraceChannel::Vector,
            vector_state,
            vector_threshold,
            vector_candidates,
        ),
        channel(
            TraceChannel::Trigram,
            trigram_state,
            trigram_threshold,
            trigram_candidates,
        ),
        channel(
            TraceChannel::Identifier,
            identifier_state,
            None,
            identifier_candidates,
        ),
    ]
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

pub(crate) fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(tags.len());
    for tag in tags {
        let normalized = tag.trim().to_lowercase();
        if !normalized.is_empty() {
            out.push(normalized);
        }
    }
    out
}

/// Spaces selected by a search scope, derived from the actor's readable spaces.
///
/// `/admin/search-lab` uses the same helper so its scope choices and record
/// inspection cannot drift from normal search.
pub(crate) async fn selected_spaces(
    ctx: &AppCtx,
    who: &RequestActor,
    scope: Scope,
    handle: Option<&str>,
) -> AppResult<Vec<ResolvedSpace>> {
    let readable = spaces::readable_spaces(ctx, who).await?;
    filter_spaces(readable, scope, handle)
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

pub(crate) fn identifier_tokens(query: &str) -> Vec<String> {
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
    search_id: &str,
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
        Some(search_id),
        source.as_str(),
        ctx.clock.now(),
    )
    .await?;
    Ok(())
}
