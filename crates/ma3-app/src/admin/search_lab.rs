//! Ranking inspection and evaluation labels (`/admin/search-lab`).
//!
//! Searches run through the same service as normal search and use only the
//! actor's readable spaces. Platform admins get no access to private spaces,
//! and diagnostic traces never contain records the caller may not read.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use ma3_core::model::{RecordId, RecordStatus, SpaceKind, UserId};
use ma3_core::policy::{Action, RecordCtx, authorize};
use ma3_core::secrets;
use ma3_core::validate::{FieldError, MAX_TAG_CHARS, MAX_TAGS, MAX_TARGET_PRODUCT_CHARS};
use ma3_store::repo::{
    flags, insights, records, search as search_repo, search_lab_cases, search_logs,
};
use serde_json::json;
use url::Url;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::ids;
use crate::knowledge::{
    self, ChannelState, RemovalReason, RetrievalConfig, Scope, SearchExplanation, SearchOptions,
    SearchParams, SearchTrace, TraceChannel,
};

use super::orgs::require_admin;

const MAX_QUERY_CHARS: usize = 2_000;
const MAX_EXPECTED_INPUT_CHARS: usize = 512;
const MAX_RECORD_ID_CHARS: usize = 64;
const MAX_SPACE_HANDLE_CHARS: usize = 64;
const MAX_REASON_CHARS: usize = 2_000;

/// Allowed query intents for a shared case.
pub const CASE_INTENTS: &[&str] = &[
    "unknown",
    "find_record",
    "answer_question",
    "troubleshoot",
    "other",
];

/// Allowed problem categories for a shared case.
pub const CASE_CATEGORIES: &[&str] = &[
    "unknown",
    "scope",
    "knowledge_gap",
    "missed_recall",
    "false_recall",
    "ranking",
    "service",
    "other",
];

/// Allowed explicit expectations.
pub const CASE_EXPECTATIONS: &[&str] = &["unreviewed", "match", "no_match"];

/// Implicit feedback signals for one record in the last 30 days.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SignalCounts {
    pub get: i64,
    pub confirm: i64,
    pub refute: i64,
}

/// Scope, filters and result limit for one diagnostic search.
#[derive(Debug, Clone)]
pub struct SearchLabParams {
    pub query: String,
    pub scope: Scope,
    pub space: Option<String>,
    pub tags: Vec<String>,
    pub target_product: Option<String>,
    pub limit: u32,
}

impl SearchLabParams {
    /// Commons-only parameters used by evaluation.
    pub fn commons(query: impl Into<String>, limit: u32) -> Self {
        Self {
            query: query.into(),
            scope: Scope::Commons,
            space: None,
            tags: Vec::new(),
            target_product: None,
            limit,
        }
    }
}

/// A search-lab hit with its ranking breakdown.
#[derive(Debug, Clone)]
pub struct SearchLabHit {
    pub id: String,
    pub title: String,
    pub author: String,
    pub space: String,
    pub space_kind: String,
    pub status: String,
    pub published_at: Option<DateTime<Utc>>,
    pub explanation: SearchExplanation,
    pub signals: SignalCounts,
}

/// One explained search with its bounded trace.
#[derive(Debug, Clone)]
pub struct SearchLabResult {
    pub query: String,
    pub params: SearchLabParams,
    pub notice: Option<String>,
    pub hits: Vec<SearchLabHit>,
    pub trace: Option<SearchTrace>,
    /// Retrieval settings actually used for this run.
    pub retrieval: RetrievalConfig,
    /// The exact query embedding used for this run (never sent to a browser).
    pub query_vector: Option<Vec<f32>>,
}

/// One shared evaluation case and its labels.
#[derive(Debug, Clone)]
pub struct CaseView {
    pub id: String,
    pub query: String,
    pub intent: String,
    pub category: String,
    pub expectation: String,
    pub critical: bool,
    pub tags: Vec<String>,
    pub target_product: Option<String>,
    pub limit: u32,
    pub note: String,
    pub needs_review: bool,
    pub review_reason: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub labels: Vec<LabelView>,
}

/// One case label. Record metadata is only present while it is a published
/// Commons record; stale labels expose no title, status or record id.
#[derive(Debug, Clone)]
pub struct LabelView {
    pub id: String,
    pub record_id: Option<String>,
    pub relevance: i32,
    pub reason: String,
    pub stale: bool,
    pub title: Option<String>,
    pub status: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// Explicit input for saving a shared case.
#[derive(Debug, Clone)]
pub struct CaseInput {
    pub query: String,
    pub scope: Scope,
    pub tags: Vec<String>,
    pub target_product: Option<String>,
    pub limit: u32,
    pub intent: String,
    pub category: String,
    pub expectation: String,
    pub critical: bool,
    pub note: String,
}

/// How one channel treated the expected record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectedChannel {
    Unconfigured,
    Disabled,
    Timeout,
    Error,
    NotReturned,
    BelowThreshold,
    /// Eligible (or possibly eligible), but absent from the bounded channel
    /// result. The cause is either the top-N limit or an ANN miss.
    CandidateLimit,
    /// The identifier channel ran, but no query token matches this record.
    NoTokenMatch,
    Admitted,
}

/// Primary reason the expected record was or was not returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectedOutcome {
    Included,
    OutsideScope,
    TagMismatch,
    ProductMismatch,
    StatusExcluded,
    MissingEmbedding,
    ThresholdMiss,
    /// Eligible, but absent from a bounded channel result (top-N limit or ANN).
    CandidateLimitMiss,
    /// No query token matches the record's identifier text.
    NoTokenMatch,
    /// Exact channel membership cannot be established without broadening search.
    Uncertain,
    TopNMiss,
    Degraded,
    ClearlyWrong,
    BeyondLimit,
}

/// Diagnostics for one explicitly named expected record.
#[derive(Debug, Clone)]
pub struct ExpectedRecordInspection {
    pub record_id: String,
    pub title: String,
    pub space: String,
    pub status: String,
    pub in_scope: bool,
    pub tag_match: bool,
    pub target_match: bool,
    pub status_searchable: bool,
    pub has_embedding: bool,
    pub vector: ExpectedChannel,
    pub trigram: ExpectedChannel,
    pub identifier: ExpectedChannel,
    pub identifier_tokens: Vec<String>,
    pub outcome: ExpectedOutcome,
    pub rank: Option<usize>,
}

/// Recent Commons-only queries available for replay.
pub async fn recent_queries(ctx: &AppCtx, actor: &RequestActor) -> AppResult<Vec<String>> {
    require_admin(ctx, actor)?;
    Ok(search_logs::recent_commons(&ctx.pool, 20).await?)
}

/// Run one explained search with the actor's readable spaces.
pub async fn run(
    ctx: &AppCtx,
    actor: &RequestActor,
    params: SearchLabParams,
) -> AppResult<SearchLabResult> {
    run_with_config(ctx, actor, params, RetrievalConfig::default()).await
}

/// Run one diagnostic search with a candidate retrieval configuration.
pub async fn run_with_config(
    ctx: &AppCtx,
    actor: &RequestActor,
    params: SearchLabParams,
    retrieval: RetrievalConfig,
) -> AppResult<SearchLabResult> {
    run_with_config_and_embedding(
        ctx,
        actor,
        params,
        retrieval,
        knowledge::QueryEmbedding::Fresh,
    )
    .await
}

async fn run_with_config_and_embedding(
    ctx: &AppCtx,
    actor: &RequestActor,
    params: SearchLabParams,
    retrieval: RetrievalConfig,
    query_embedding: knowledge::QueryEmbedding,
) -> AppResult<SearchLabResult> {
    require_admin(ctx, actor)?;
    retrieval.validate().map_err(AppError::Validation)?;
    let query = params.query.trim().to_owned();
    validate_query(&query)?;
    validate_lab_params(&params)?;
    let search_params = SearchParams {
        query: query.clone(),
        scope: params.scope,
        space: params.space.clone(),
        tags: params.tags.clone(),
        target_product: params.target_product.clone(),
        target_component: None,
        limit: params.limit.clamp(1, 20),
    };
    let outcome = knowledge::search_with_embedding(
        ctx,
        actor,
        search_params,
        SearchOptions {
            retrieval,
            explain: true,
            trace: true,
            record_log: false,
            consume_quota: false,
            record_metrics: false,
            ..SearchOptions::default()
        },
        query_embedding,
    )
    .await?;
    let explanations: HashMap<String, SearchExplanation> = outcome
        .explanations
        .into_iter()
        .map(|explanation| (explanation.record_id.clone(), explanation))
        .collect();
    let mut hits: Vec<SearchLabHit> = outcome
        .response
        .results
        .into_iter()
        .filter_map(|hit| {
            let explanation = explanations.get(&hit.id)?.clone();
            Some(SearchLabHit {
                id: hit.id,
                title: hit.title,
                author: hit.author,
                space: hit.space.name,
                space_kind: hit.space.kind.as_str().to_owned(),
                status: hit.status.as_str().to_owned(),
                published_at: hit.published_at,
                explanation,
                signals: SignalCounts::default(),
            })
        })
        .collect();
    let ids: Vec<String> = hits.iter().map(|hit| hit.id.clone()).collect();
    let now = ctx.clock.now();
    let rows =
        insights::record_signals(&ctx.pool, &ids, now - chrono::Duration::days(30), now).await?;
    let mut by_record: HashMap<String, SignalCounts> = HashMap::new();
    for row in rows {
        let signals = by_record.entry(row.record_id).or_default();
        match row.kind.as_str() {
            "get" => signals.get = row.count,
            "confirm" => signals.confirm = row.count,
            "refute" => signals.refute = row.count,
            _ => {}
        }
    }
    for hit in &mut hits {
        if let Some(signals) = by_record.get(&hit.id) {
            hit.signals = *signals;
        }
    }
    Ok(SearchLabResult {
        query,
        params,
        notice: outcome.response.notice,
        hits,
        trace: outcome.trace,
        retrieval,
        query_vector: outcome.query_vector,
    })
}

/// Rank movement for one record between the current and candidate run.
#[derive(Debug, Clone)]
pub struct QueryRankChange {
    pub record_id: String,
    pub title: String,
    pub before_rank: Option<usize>,
    pub after_rank: Option<usize>,
}

/// One channel's before/after admission state for a single-query comparison.
#[derive(Debug, Clone)]
pub struct ChannelComparison {
    pub channel: TraceChannel,
    pub before_state: ChannelState,
    pub after_state: ChannelState,
    pub before_threshold: Option<f64>,
    pub after_threshold: Option<f64>,
    pub before_returned: usize,
    pub after_returned: usize,
    pub before_admitted: usize,
    pub after_admitted: usize,
    pub newly_admitted: Vec<String>,
    pub no_longer_admitted: Vec<String>,
}

/// Transient comparison of one query under current vs candidate settings.
///
/// This type is never serialized to the database. Private-space comparisons
/// exist only in the response to the administrator who requested them.
#[derive(Debug, Clone)]
pub struct QueryComparison {
    pub baseline: SearchLabResult,
    pub candidate: SearchLabResult,
    pub before: RetrievalConfig,
    pub after: RetrievalConfig,
    pub entered: Vec<QueryRankChange>,
    pub exited: Vec<QueryRankChange>,
    pub moved: Vec<QueryRankChange>,
    pub channels: Vec<ChannelComparison>,
}

/// Compare one query under the current pipeline and candidate settings.
///
/// Both runs use the same actor, scope, filters and result bound. No report or
/// private query detail is persisted.
pub async fn compare_query(
    ctx: &AppCtx,
    actor: &RequestActor,
    params: SearchLabParams,
    candidate: RetrievalConfig,
) -> AppResult<QueryComparison> {
    require_admin(ctx, actor)?;
    candidate.validate().map_err(AppError::Validation)?;
    let before_config = RetrievalConfig::default();
    let baseline = run_with_config(ctx, actor, params.clone(), before_config).await?;
    let candidate_embedding = if candidate.vector_enabled {
        knowledge::QueryEmbedding::Reuse {
            vector: baseline.query_vector.clone(),
            state: baseline
                .trace
                .as_ref()
                .and_then(|trace| {
                    trace
                        .channels
                        .iter()
                        .find(|row| row.channel == TraceChannel::Vector)
                })
                .map(|row| row.state)
                .unwrap_or(ChannelState::Error),
        }
    } else {
        knowledge::QueryEmbedding::Fresh
    };
    let after =
        run_with_config_and_embedding(ctx, actor, params, candidate, candidate_embedding).await?;

    let before_ranks: HashMap<String, (String, usize)> = baseline
        .hits
        .iter()
        .enumerate()
        .map(|(index, hit)| (hit.id.clone(), (hit.title.clone(), index + 1)))
        .collect();
    let after_ranks: HashMap<String, (String, usize)> = after
        .hits
        .iter()
        .enumerate()
        .map(|(index, hit)| (hit.id.clone(), (hit.title.clone(), index + 1)))
        .collect();

    let mut entered = Vec::new();
    let mut exited = Vec::new();
    let mut moved = Vec::new();
    for (id, (title, rank)) in &after_ranks {
        match before_ranks.get(id) {
            None => entered.push(QueryRankChange {
                record_id: id.clone(),
                title: title.clone(),
                before_rank: None,
                after_rank: Some(*rank),
            }),
            Some((_, before_rank)) if before_rank != rank => moved.push(QueryRankChange {
                record_id: id.clone(),
                title: title.clone(),
                before_rank: Some(*before_rank),
                after_rank: Some(*rank),
            }),
            Some(_) => {}
        }
    }
    for (id, (title, rank)) in &before_ranks {
        if !after_ranks.contains_key(id) {
            exited.push(QueryRankChange {
                record_id: id.clone(),
                title: title.clone(),
                before_rank: Some(*rank),
                after_rank: None,
            });
        }
    }
    for rows in [&mut entered, &mut exited, &mut moved] {
        rows.sort_by(|left, right| {
            left.after_rank
                .or(left.before_rank)
                .cmp(&right.after_rank.or(right.before_rank))
                .then_with(|| left.record_id.cmp(&right.record_id))
        });
    }

    let channels = [
        TraceChannel::Vector,
        TraceChannel::Trigram,
        TraceChannel::Identifier,
    ]
    .into_iter()
    .filter_map(|channel| {
        let before_channel = channel_trace(baseline.trace.as_ref(), channel)?;
        let after_channel = channel_trace(after.trace.as_ref(), channel)?;
        let before_admitted: HashSet<&str> = before_channel
            .candidates
            .iter()
            .filter(|candidate| candidate.admitted)
            .map(|candidate| candidate.record_id.as_str())
            .collect();
        let after_admitted: HashSet<&str> = after_channel
            .candidates
            .iter()
            .filter(|candidate| candidate.admitted)
            .map(|candidate| candidate.record_id.as_str())
            .collect();
        let mut newly_admitted: Vec<String> = after_admitted
            .difference(&before_admitted)
            .map(|id| (*id).to_owned())
            .collect();
        let mut no_longer_admitted: Vec<String> = before_admitted
            .difference(&after_admitted)
            .map(|id| (*id).to_owned())
            .collect();
        newly_admitted.sort();
        no_longer_admitted.sort();
        Some(ChannelComparison {
            channel,
            before_state: before_channel.state,
            after_state: after_channel.state,
            before_threshold: before_channel.threshold,
            after_threshold: after_channel.threshold,
            before_returned: before_channel.returned,
            after_returned: after_channel.returned,
            before_admitted: before_channel.admitted,
            after_admitted: after_channel.admitted,
            newly_admitted,
            no_longer_admitted,
        })
    })
    .collect();

    Ok(QueryComparison {
        baseline,
        candidate: after,
        before: before_config,
        after: candidate,
        entered,
        exited,
        moved,
        channels,
    })
}

/// Check one expected record against a search result without side effects.
pub async fn inspect_expected(
    ctx: &AppCtx,
    actor: &RequestActor,
    expected: &str,
    params: SearchLabParams,
) -> AppResult<ExpectedRecordInspection> {
    require_admin(ctx, actor)?;
    let result = run(ctx, actor, params.clone()).await?;
    inspect_expected_with_result(ctx, actor, expected, &params, &result).await
}

/// Check one expected record using an already-run diagnostic search.
pub async fn inspect_expected_with_result(
    ctx: &AppCtx,
    actor: &RequestActor,
    expected: &str,
    params: &SearchLabParams,
    result: &SearchLabResult,
) -> AppResult<ExpectedRecordInspection> {
    require_admin(ctx, actor)?;
    validate_query(params.query.trim())?;
    validate_lab_params(params)?;
    let record_id = expected_record_id(ctx, expected)?;
    let (record, space) = authorized_record(ctx, actor, &record_id).await?;
    let selected =
        knowledge::selected_spaces(ctx, actor, params.scope, params.space.as_deref()).await?;
    let in_scope = selected
        .iter()
        .any(|selected| selected.ctx.id == space.ctx.id);

    let record_tags: HashSet<String> = record
        .tags
        .iter()
        .map(|tag| tag.trim().to_lowercase())
        .collect();
    let wanted_tags = knowledge::normalize_tags(&params.tags);
    let tag_match = wanted_tags.iter().all(|tag| record_tags.contains(tag));
    let target_match = match params.target_product.as_deref() {
        None => true,
        Some(wanted) => record
            .target_product
            .as_deref()
            .is_some_and(|product| product.to_lowercase() == wanted.trim().to_lowercase()),
    };

    let status = record
        .status
        .parse::<RecordStatus>()
        .map_err(|error| AppError::Internal(anyhow::anyhow!("bad record status: {error}")))?;
    let status_searchable = status == RecordStatus::Published
        || (status == RecordStatus::Pending && record.author_id == actor.user_id());
    let has_embedding = records::has_embedding(&ctx.pool, &record.id).await?;

    let retrieval = result.retrieval;
    let trace = result.trace.as_ref();
    let eligible = in_scope && tag_match && target_match && status_searchable;
    let vector_threshold = channel_threshold(trace, TraceChannel::Vector);
    let trigram_threshold = channel_threshold(trace, TraceChannel::Trigram);
    let vector_candidate = channel_candidate(trace, TraceChannel::Vector, &record.id);
    let trigram_candidate = channel_candidate(trace, TraceChannel::Trigram, &record.id);
    let identifier_candidate = channel_candidate(trace, TraceChannel::Identifier, &record.id);

    // Exact probes use the same query embedding as the run. They deliberately
    // apply no extra status/space filter: the record was authorized above.
    let exact_vector = match (&result.query_vector, retrieval.vector_enabled) {
        (Some(query_vector), true) if eligible && has_embedding => {
            search_repo::record_vector_score(&ctx.pool, &record.id, query_vector).await?
        }
        _ => None,
    };
    let exact_trigram = if retrieval.trigram_enabled && eligible {
        search_repo::record_trigram_score(&ctx.pool, &record.id, params.query.trim()).await?
    } else {
        None
    };
    let query_tokens = knowledge::identifier_tokens(params.query.trim());
    let matched_identifier_tokens =
        if retrieval.identifier_enabled && eligible && !query_tokens.is_empty() {
            search_repo::identifier_tokens_for(
                &ctx.pool,
                std::slice::from_ref(&record.id),
                &query_tokens,
            )
            .await?
            .remove(&record.id)
            .unwrap_or_default()
        } else {
            Vec::new()
        };

    let vector = classify_scored_channel(
        channel_state(trace, TraceChannel::Vector),
        retrieval.vector_enabled,
        eligible && has_embedding,
        exact_vector,
        vector_threshold,
        vector_candidate,
    );
    let trigram = classify_scored_channel(
        channel_state(trace, TraceChannel::Trigram),
        retrieval.trigram_enabled,
        eligible,
        exact_trigram,
        trigram_threshold,
        trigram_candidate,
    );
    let identifier = if !retrieval.identifier_enabled || query_tokens.is_empty() {
        ExpectedChannel::Disabled
    } else if !eligible {
        ExpectedChannel::NotReturned
    } else if matched_identifier_tokens.is_empty() {
        ExpectedChannel::NoTokenMatch
    } else if identifier_candidate.is_some() {
        ExpectedChannel::Admitted
    } else {
        ExpectedChannel::CandidateLimit
    };
    let identifier_tokens = if matched_identifier_tokens.is_empty() {
        identifier_candidate
            .map(|candidate| candidate.tokens.clone())
            .unwrap_or_default()
    } else {
        matched_identifier_tokens
    };

    let ranked = trace.and_then(|trace| {
        trace
            .ranked
            .iter()
            .find(|candidate| candidate.record_id == record.id)
    });
    let rank = ranked.and_then(|candidate| candidate.rank);
    let any_channel_failed = [vector, trigram, identifier]
        .iter()
        .any(|channel| matches!(channel, ExpectedChannel::Timeout | ExpectedChannel::Error));

    let outcome = if !in_scope {
        ExpectedOutcome::OutsideScope
    } else if !tag_match {
        ExpectedOutcome::TagMismatch
    } else if !target_match {
        ExpectedOutcome::ProductMismatch
    } else if !status_searchable {
        ExpectedOutcome::StatusExcluded
    } else if rank.is_some() {
        ExpectedOutcome::Included
    } else if let Some(removal) = ranked.and_then(|candidate| candidate.removal) {
        match removal {
            RemovalReason::ClearlyWrong => ExpectedOutcome::ClearlyWrong,
            RemovalReason::BeyondLimit => ExpectedOutcome::BeyondLimit,
        }
    } else if any_channel_failed {
        ExpectedOutcome::Degraded
    } else if retrieval.vector_enabled
        && !has_embedding
        && !matches!(
            vector,
            ExpectedChannel::Disabled | ExpectedChannel::Unconfigured
        )
    {
        ExpectedOutcome::MissingEmbedding
    } else if vector == ExpectedChannel::BelowThreshold
        || trigram == ExpectedChannel::BelowThreshold
    {
        ExpectedOutcome::ThresholdMiss
    } else if [vector, trigram].contains(&ExpectedChannel::CandidateLimit) {
        ExpectedOutcome::CandidateLimitMiss
    } else if identifier == ExpectedChannel::NoTokenMatch
        && !matches!(
            vector,
            ExpectedChannel::Admitted | ExpectedChannel::BelowThreshold
        )
        && !matches!(
            trigram,
            ExpectedChannel::Admitted | ExpectedChannel::BelowThreshold
        )
    {
        ExpectedOutcome::NoTokenMatch
    } else if [vector, trigram, identifier].contains(&ExpectedChannel::NotReturned) {
        ExpectedOutcome::Uncertain
    } else {
        ExpectedOutcome::TopNMiss
    };

    Ok(ExpectedRecordInspection {
        record_id: record.id,
        title: record.title,
        space: space.display_name,
        status: status.as_str().to_owned(),
        in_scope,
        tag_match,
        target_match,
        status_searchable,
        has_embedding,
        vector,
        trigram,
        identifier,
        identifier_tokens,
        outcome,
        rank,
    })
}

fn channel_trace(
    trace: Option<&SearchTrace>,
    channel: TraceChannel,
) -> Option<&knowledge::ChannelTrace> {
    trace.and_then(|trace| {
        trace
            .channels
            .iter()
            .find(|candidate| candidate.channel == channel)
    })
}

fn channel_state(trace: Option<&SearchTrace>, channel: TraceChannel) -> Option<ChannelState> {
    channel_trace(trace, channel).map(|channel| channel.state)
}

fn channel_threshold(trace: Option<&SearchTrace>, channel: TraceChannel) -> Option<f64> {
    channel_trace(trace, channel).and_then(|channel| channel.threshold)
}

fn channel_candidate<'a>(
    trace: Option<&'a SearchTrace>,
    channel: TraceChannel,
    record_id: &str,
) -> Option<&'a knowledge::ChannelCandidateTrace> {
    channel_trace(trace, channel).and_then(|channel| {
        channel
            .candidates
            .iter()
            .find(|candidate| candidate.record_id == record_id)
    })
}

#[allow(clippy::too_many_arguments)]
fn classify_scored_channel(
    state: Option<ChannelState>,
    enabled: bool,
    eligible: bool,
    exact_score: Option<f64>,
    threshold: Option<f64>,
    candidate: Option<&knowledge::ChannelCandidateTrace>,
) -> ExpectedChannel {
    if !enabled {
        return ExpectedChannel::Disabled;
    }
    match state {
        Some(ChannelState::Unconfigured) => return ExpectedChannel::Unconfigured,
        Some(ChannelState::Timeout) => return ExpectedChannel::Timeout,
        Some(ChannelState::Error) => return ExpectedChannel::Error,
        Some(ChannelState::Disabled) => return ExpectedChannel::Disabled,
        Some(ChannelState::Available) | None => {}
    }
    if !eligible {
        return candidate
            .map(|candidate| {
                if candidate.admitted {
                    ExpectedChannel::Admitted
                } else {
                    ExpectedChannel::BelowThreshold
                }
            })
            .unwrap_or(ExpectedChannel::NotReturned);
    }
    if let Some(score) = exact_score {
        if threshold.is_some_and(|threshold| score + 1e-12 < threshold) {
            return ExpectedChannel::BelowThreshold;
        }
        if candidate.is_some_and(|candidate| candidate.admitted) {
            ExpectedChannel::Admitted
        } else if candidate.is_some() {
            ExpectedChannel::BelowThreshold
        } else {
            ExpectedChannel::CandidateLimit
        }
    } else if let Some(candidate) = candidate {
        if candidate.admitted {
            ExpectedChannel::Admitted
        } else {
            ExpectedChannel::BelowThreshold
        }
    } else {
        ExpectedChannel::NotReturned
    }
}

#[cfg(test)]
fn channel_admission(
    trace: Option<&SearchTrace>,
    channel: TraceChannel,
    record_id: &str,
) -> ExpectedChannel {
    let Some(channel) = trace.and_then(|trace| {
        trace
            .channels
            .iter()
            .find(|candidate| candidate.channel == channel)
    }) else {
        return ExpectedChannel::NotReturned;
    };
    match channel.state {
        ChannelState::Unconfigured => ExpectedChannel::Unconfigured,
        ChannelState::Disabled => ExpectedChannel::Disabled,
        ChannelState::Timeout => ExpectedChannel::Timeout,
        ChannelState::Error => ExpectedChannel::Error,
        ChannelState::Available => channel
            .candidates
            .iter()
            .find(|candidate| candidate.record_id == record_id)
            .map(|candidate| {
                if candidate.admitted {
                    ExpectedChannel::Admitted
                } else {
                    ExpectedChannel::BelowThreshold
                }
            })
            .unwrap_or(ExpectedChannel::NotReturned),
    }
}

async fn authorized_record(
    ctx: &AppCtx,
    actor: &RequestActor,
    record_id: &str,
) -> AppResult<(records::RecordRow, crate::spaces::ResolvedSpace)> {
    let record = records::get(&ctx.pool, record_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let space = crate::spaces::space(ctx, actor, &record.space_id)
        .await
        .map_err(|_| AppError::NotFound)?;
    let status = record
        .status
        .parse::<RecordStatus>()
        .map_err(|error| AppError::Internal(anyhow::anyhow!("bad record status: {error}")))?;
    let has_open_flag = flags::has_open_flag(&ctx.pool, &record.id).await?;
    let record_ctx = RecordCtx {
        id: RecordId::new(record.id.clone()),
        space: space.ctx.clone(),
        author: UserId::new(record.author_id.clone()),
        status,
        has_open_flag,
    };
    authorize(&actor.actor, Action::ReadRecord(&record_ctx)).map_err(|_| AppError::NotFound)?;
    Ok((record, space))
}

fn validate_lab_params(params: &SearchLabParams) -> AppResult<()> {
    let mut errors = Vec::new();
    if params.tags.len() > MAX_TAGS {
        errors.push(FieldError::new(
            "tags",
            format!("must contain at most {MAX_TAGS} items"),
        ));
    }
    for (index, tag) in params.tags.iter().enumerate() {
        let tag = tag.trim();
        if tag.is_empty() {
            errors.push(FieldError::new(
                format!("tags[{index}]"),
                "must not be empty",
            ));
        } else if tag.chars().count() > MAX_TAG_CHARS {
            errors.push(FieldError::new(
                format!("tags[{index}]"),
                format!("must be at most {MAX_TAG_CHARS} characters"),
            ));
        }
    }
    if let Some(product) = params.target_product.as_deref() {
        let product = product.trim();
        if product.is_empty() {
            errors.push(FieldError::new("target_product", "must not be empty"));
        } else if product.chars().count() > MAX_TARGET_PRODUCT_CHARS {
            errors.push(FieldError::new(
                "target_product",
                format!("must be at most {MAX_TARGET_PRODUCT_CHARS} characters"),
            ));
        }
    }
    if let Some(space) = params.space.as_deref() {
        let space = space.trim();
        if space.is_empty() {
            errors.push(FieldError::new("space", "must not be empty"));
        } else if space.chars().count() > MAX_SPACE_HANDLE_CHARS {
            errors.push(FieldError::new(
                "space",
                format!("must be at most {MAX_SPACE_HANDLE_CHARS} characters"),
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(AppError::Validation(errors))
    }
}

fn valid_record_id(id: &str) -> bool {
    id.len() > 3
        && id.len() <= MAX_RECORD_ID_CHARS
        && id.starts_with("vk_")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn same_origin(candidate: &Url, base: &Url) -> bool {
    candidate.scheme() == base.scheme()
        && candidate.host_str() == base.host_str()
        && candidate.port_or_known_default() == base.port_or_known_default()
}

fn expected_record_id(ctx: &AppCtx, raw: &str) -> AppResult<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().count() > MAX_EXPECTED_INPUT_CHARS {
        return Err(AppError::NotFound);
    }
    if !raw.contains('/') && !raw.contains(':') {
        return valid_record_id(raw)
            .then(|| raw.to_owned())
            .ok_or(AppError::NotFound);
    }

    let base = &ctx.config.public_base_url;
    let url = if raw.starts_with('/') {
        base.join(raw).map_err(|_| AppError::NotFound)?
    } else {
        Url::parse(raw).map_err(|_| AppError::NotFound)?
    };
    if !same_origin(&url, base) || !url.username().is_empty() || url.password().is_some() {
        return Err(AppError::NotFound);
    }

    let segments: Vec<&str> = url
        .path_segments()
        .map(|segments| segments.collect())
        .unwrap_or_default();
    match segments.as_slice() {
        ["r", id] if valid_record_id(id) => Ok((*id).to_owned()),
        _ => Err(AppError::NotFound),
    }
}

/// Knowledge-gap queries to label next, newest search first.
pub async fn knowledge_gaps(
    ctx: &AppCtx,
    actor: &RequestActor,
    limit: i64,
) -> AppResult<Vec<crate::insights::Gap>> {
    require_admin(ctx, actor)?;
    let now = ctx.clock.now();
    crate::insights::knowledge_gaps(ctx, now - chrono::Duration::days(30), now, limit).await
}

/// Shared cases and their labels are Commons-only. Check the explicit scope
/// before any case, label or audit write.
pub fn ensure_commons_scope(scope: Scope) -> AppResult<()> {
    if scope != Scope::Commons {
        return Err(AppError::Validation(vec![FieldError::new(
            "scope",
            "shared cases and labels must use the Commons scope",
        )]));
    }
    Ok(())
}

fn canonical_tags(tags: &[String]) -> Vec<String> {
    let mut tags = knowledge::normalize_tags(tags);
    tags.sort();
    tags.dedup();
    tags
}

fn canonical_target_product(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_lowercase())
}

fn validate_optional_text(field: &str, value: &str, max_chars: usize) -> AppResult<String> {
    let value = value.trim().to_owned();
    if value.chars().count() > max_chars {
        return Err(AppError::Validation(vec![FieldError::new(
            field,
            format!("must be at most {max_chars} characters"),
        )]));
    }
    let mut findings = Vec::new();
    scan_field(&mut findings, field, &value);
    if !findings.is_empty() {
        return Err(AppError::SecretDetected(findings));
    }
    Ok(value)
}

/// Validate every text field in a shared case and canonicalize its filters.
fn validate_case_input(mut input: CaseInput) -> AppResult<CaseInput> {
    ensure_commons_scope(input.scope)?;
    input.query = input.query.trim().to_owned();
    validate_query(&input.query)?;
    if input.tags.len() > MAX_TAGS {
        return Err(AppError::Validation(vec![FieldError::new(
            "tags",
            format!("must contain at most {MAX_TAGS} items"),
        )]));
    }
    let mut findings = Vec::new();
    for (index, tag) in input.tags.iter().enumerate() {
        let tag = tag.trim();
        if tag.is_empty() {
            return Err(AppError::Validation(vec![FieldError::new(
                format!("tags[{index}]"),
                "must not be empty",
            )]));
        }
        if tag.chars().count() > MAX_TAG_CHARS {
            return Err(AppError::Validation(vec![FieldError::new(
                format!("tags[{index}]"),
                format!("must be at most {MAX_TAG_CHARS} characters"),
            )]));
        }
        scan_field(&mut findings, &format!("tags[{index}]"), tag);
    }
    if let Some(product) = input
        .target_product
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        scan_field(&mut findings, "target_product", product);
    }
    input.tags = canonical_tags(&input.tags);
    input.target_product = canonical_target_product(input.target_product.as_deref());
    if let Some(product) = input.target_product.as_deref()
        && product.chars().count() > MAX_TARGET_PRODUCT_CHARS
    {
        return Err(AppError::Validation(vec![FieldError::new(
            "target_product",
            format!("must be at most {MAX_TARGET_PRODUCT_CHARS} characters"),
        )]));
    }
    if !(1..=20).contains(&input.limit) {
        return Err(AppError::Validation(vec![FieldError::new(
            "limit",
            "must be between 1 and 20",
        )]));
    }
    input.intent = input.intent.trim().to_owned();
    input.category = input.category.trim().to_owned();
    input.expectation = input.expectation.trim().to_owned();
    for (field, value, allowed) in [
        ("intent", input.intent.as_str(), CASE_INTENTS),
        ("category", input.category.as_str(), CASE_CATEGORIES),
        ("expectation", input.expectation.as_str(), CASE_EXPECTATIONS),
    ] {
        if !allowed.contains(&value) {
            return Err(AppError::Validation(vec![FieldError::new(
                field,
                "is not an allowed value",
            )]));
        }
    }
    input.note = validate_optional_text("note", &input.note, MAX_REASON_CHARS)?;
    for (field, value) in [
        ("query", input.query.as_str()),
        ("intent", input.intent.as_str()),
        ("category", input.category.as_str()),
        ("expectation", input.expectation.as_str()),
    ] {
        scan_field(&mut findings, field, value);
    }
    if !findings.is_empty() {
        return Err(AppError::SecretDetected(findings));
    }
    Ok(input)
}

fn validate_reason(reason: &str) -> AppResult<String> {
    validate_optional_text("reason", reason, MAX_REASON_CHARS)
}

fn scan_field(out: &mut Vec<ma3_core::secrets::FieldFinding>, field: &str, value: &str) {
    for finding in secrets::scan(value) {
        out.push(ma3_core::secrets::FieldFinding {
            field_path: field.to_owned(),
            category: finding.category,
        });
    }
}

fn case_view(row: search_lab_cases::CaseRow, labels: Vec<search_lab_cases::LabelRow>) -> CaseView {
    let stale = labels.iter().any(|label| label.stale);
    let positive = labels.iter().any(|label| label.relevance >= 1);
    let hit_label = labels.iter().any(|label| label.relevance >= 2);
    let mut needs_review = row.needs_review || stale;
    let mut review_reason = row.review_reason.clone();
    if stale {
        needs_review = true;
        review_reason = "stale_label".to_owned();
    } else if row.expectation == "no_match" && positive {
        needs_review = true;
        review_reason = "contradictory_no_match".to_owned();
    } else if row.expectation == "match" && !positive {
        needs_review = true;
        review_reason = "no_usable_labels".to_owned();
    } else if row.expectation == "match" && !hit_label {
        needs_review = true;
        review_reason = "no_hit_label".to_owned();
    }
    CaseView {
        id: row.id,
        query: row.query,
        intent: row.intent,
        category: row.category,
        expectation: row.expectation,
        critical: row.critical,
        tags: row.tags,
        target_product: (!row.target_product.is_empty()).then_some(row.target_product),
        limit: row.result_limit.clamp(1, 20) as u32,
        note: row.note,
        needs_review,
        review_reason,
        created_by: row.created_by,
        created_at: row.created_at,
        updated_at: row.updated_at,
        labels: labels.into_iter().map(label_view).collect(),
    }
}

fn label_view(row: search_lab_cases::LabelRow) -> LabelView {
    let available = row.title.is_some();
    LabelView {
        id: row.id,
        record_id: available.then_some(row.record_id),
        relevance: row.relevance,
        reason: row.reason,
        stale: row.stale,
        title: row.title,
        status: row.status,
        updated_at: row.updated_at,
    }
}

async fn labels_for_case(
    ctx: &AppCtx,
    case_id: &str,
) -> AppResult<Vec<search_lab_cases::LabelRow>> {
    Ok(search_lab_cases::labels(&ctx.pool, case_id).await?)
}

/// Save or update a shared case. Query and filters identify the evaluation
/// input; changing them creates a different case rather than moving labels.
/// The case row is locked while a no-match expectation is checked against its
/// labels, so a concurrent positive label cannot slip through.
pub async fn save_case(
    ctx: &AppCtx,
    actor: &RequestActor,
    input: CaseInput,
) -> AppResult<CaseView> {
    require_admin(ctx, actor)?;
    let input = validate_case_input(input)?;
    let now = ctx.clock.now();
    let target_product = input.target_product.clone().unwrap_or_default();
    let id = ids::new_id("case_");
    let mut tx = ctx.pool.begin().await?;
    let row = search_lab_cases::insert_or_lock(
        &mut tx,
        &search_lab_cases::NewCase {
            id: &id,
            query: &input.query,
            intent: &input.intent,
            category: &input.category,
            expectation: &input.expectation,
            critical: input.critical,
            tags: &input.tags,
            target_product: &target_product,
            result_limit: input.limit as i32,
            note: &input.note,
            created_by: actor.user_id(),
            now,
        },
    )
    .await?;
    let labels = search_lab_cases::labels_in_tx(&mut tx, &row.id).await?;
    if input.expectation == "no_match" && labels.iter().any(|label| label.relevance >= 1) {
        return Err(AppError::Validation(vec![FieldError::new(
            "expectation",
            "delete positive labels before marking this case as no-match",
        )]));
    }
    let row = search_lab_cases::update_metadata_in_tx(
        &mut tx,
        &row.id,
        &input.intent,
        &input.category,
        &input.expectation,
        input.critical,
        &input.note,
        now,
    )
    .await?
    .ok_or(AppError::NotFound)?;
    ma3_store::repo::orgs::audit_in_tx(
        &mut tx,
        actor.user_id(),
        "search_lab.case_save",
        &row.id,
        &json!({
            "query": row.query,
            "intent": row.intent,
            "category": row.category,
            "expectation": row.expectation,
            "critical": row.critical,
            "tags": row.tags,
            "target_product": row.target_product,
            "limit": row.result_limit,
            "note": row.note,
        }),
        now,
    )
    .await?;
    tx.commit().await?;
    search_lab_cases::refresh_staleness(&ctx.pool).await?;
    let labels = labels_for_case(ctx, &row.id).await?;
    Ok(case_view(row, labels))
}

#[allow(clippy::too_many_arguments)]
async fn ensure_case(
    ctx: &AppCtx,
    actor: &RequestActor,
    scope: Scope,
    query: &str,
    tags: &[String],
    target_product: Option<&str>,
    limit: u32,
) -> AppResult<search_lab_cases::CaseRow> {
    ensure_commons_scope(scope)?;
    let input = validate_case_input(CaseInput {
        query: query.to_owned(),
        scope,
        tags: tags.to_vec(),
        target_product: target_product.map(ToOwned::to_owned),
        limit,
        intent: "unknown".to_owned(),
        category: "unknown".to_owned(),
        expectation: "unreviewed".to_owned(),
        critical: false,
        note: String::new(),
    })?;
    let target_product = input.target_product.clone().unwrap_or_default();
    let id = ids::new_id("case_");
    let mut tx = ctx.pool.begin().await?;
    let row = search_lab_cases::insert_or_lock(
        &mut tx,
        &search_lab_cases::NewCase {
            id: &id,
            query: &input.query,
            intent: &input.intent,
            category: &input.category,
            expectation: &input.expectation,
            critical: input.critical,
            tags: &input.tags,
            target_product: &target_product,
            result_limit: input.limit as i32,
            note: &input.note,
            created_by: actor.user_id(),
            now: ctx.clock.now(),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(row)
}

fn record_matches_case_filters(
    record: &records::RecordRow,
    case: &search_lab_cases::CaseRow,
) -> bool {
    let record_tags: HashSet<String> = record
        .tags
        .iter()
        .map(|tag| tag.trim().to_lowercase())
        .collect();
    let tags_match = case.tags.iter().all(|tag| record_tags.contains(tag));
    let product_match = case.target_product.is_empty()
        || record
            .target_product
            .as_deref()
            .is_some_and(|product| product.trim().to_lowercase() == case.target_product);
    tags_match && product_match
}

/// Save or update one graded relevance label for a case.
#[allow(clippy::too_many_arguments)]
pub async fn save_label(
    ctx: &AppCtx,
    actor: &RequestActor,
    scope: Scope,
    case_id: &str,
    expected: &str,
    relevance: i32,
    reason: &str,
) -> AppResult<LabelView> {
    require_admin(ctx, actor)?;
    ensure_commons_scope(scope)?;
    if !(0..=3).contains(&relevance) {
        return Err(AppError::Validation(vec![FieldError::new(
            "relevance",
            "must be between 0 and 3",
        )]));
    }
    let reason = validate_reason(reason)?;
    let record_id = expected_record_id(ctx, expected)?;
    let (record, resolved) = authorized_record(ctx, actor, &record_id).await?;
    if record.status != "published" || resolved.ctx.kind != SpaceKind::Commons {
        return Err(AppError::NotFound);
    }
    let now = ctx.clock.now();
    let mut tx = ctx.pool.begin().await?;
    let case = search_lab_cases::find_for_update(&mut tx, case_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if case.expectation == "no_match" && relevance >= 1 {
        return Err(AppError::Validation(vec![FieldError::new(
            "relevance",
            "a no-match case cannot have a positive label; change the expectation first",
        )]));
    }
    if relevance >= 1 && !record_matches_case_filters(&record, &case) {
        return Err(AppError::Validation(vec![FieldError::new(
            "record_id",
            "a positive label must satisfy the case's tag and product filters",
        )]));
    }
    let before = search_lab_cases::labels_in_tx(&mut tx, &case.id)
        .await?
        .into_iter()
        .find(|label| label.record_id == record.id)
        .map(|label| label.relevance);
    let inserted = search_lab_cases::upsert_label_in_tx(
        &mut tx,
        &search_lab_cases::NewLabel {
            id: &ids::new_id("judg_"),
            case_id: &case.id,
            query: &case.query,
            record_id: &record.id,
            relevance,
            reason: &reason,
            created_by: actor.user_id(),
            now,
        },
    )
    .await?;
    ma3_store::repo::orgs::audit_in_tx(
        &mut tx,
        actor.user_id(),
        "search_lab.label_save",
        &case.id,
        &json!({
            "record_id": record.id,
            "relevance": {"before": before, "after": relevance},
            "reason": reason,
        }),
        now,
    )
    .await?;
    tx.commit().await?;
    search_lab_cases::refresh_staleness(&ctx.pool).await?;
    let row = search_lab_cases::find_label(&ctx.pool, &inserted.id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(label_view(row))
}

/// Delete one label. The case row is locked so it cannot race a no-match
/// expectation change.
pub async fn delete_label(
    ctx: &AppCtx,
    actor: &RequestActor,
    scope: Scope,
    label_id: &str,
) -> AppResult<()> {
    require_admin(ctx, actor)?;
    ensure_commons_scope(scope)?;
    let label = search_lab_cases::find_label(&ctx.pool, label_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let now = ctx.clock.now();
    let mut tx = ctx.pool.begin().await?;
    search_lab_cases::find_for_update(&mut tx, &label.case_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if !search_lab_cases::delete_label_in_tx(&mut tx, label_id).await? {
        return Err(AppError::NotFound);
    }
    ma3_store::repo::orgs::audit_in_tx(
        &mut tx,
        actor.user_id(),
        "search_lab.label_delete",
        &label.case_id,
        &json!({"label_id": label.id, "relevance": label.relevance}),
        now,
    )
    .await?;
    tx.commit().await?;
    search_lab_cases::refresh_staleness(&ctx.pool).await?;
    Ok(())
}

/// Compatibility helper for the quick per-hit form: find or create the default
/// Commons case for the query, then save the label.
pub async fn save_judgment(
    ctx: &AppCtx,
    actor: &RequestActor,
    scope: Scope,
    query: &str,
    record_id: &str,
    relevance: i32,
) -> AppResult<String> {
    require_admin(ctx, actor)?;
    ensure_commons_scope(scope)?;
    let case = ensure_case(ctx, actor, scope, query, &[], None, 20).await?;
    save_label(ctx, actor, scope, &case.id, record_id, relevance, "").await?;
    Ok(case.id)
}

/// Save a quick per-hit label against the exact query and filters on screen.
#[allow(clippy::too_many_arguments)]
pub async fn save_judgment_for_input(
    ctx: &AppCtx,
    actor: &RequestActor,
    scope: Scope,
    query: &str,
    tags: &[String],
    target_product: Option<&str>,
    limit: u32,
    record_id: &str,
    relevance: i32,
    reason: &str,
) -> AppResult<String> {
    require_admin(ctx, actor)?;
    ensure_commons_scope(scope)?;
    if !(0..=3).contains(&relevance) {
        return Err(AppError::Validation(vec![FieldError::new(
            "relevance",
            "must be between 0 and 3",
        )]));
    }
    validate_reason(reason)?;
    let case = ensure_case(ctx, actor, scope, query, tags, target_product, limit).await?;
    save_label(ctx, actor, scope, &case.id, record_id, relevance, reason).await?;
    Ok(case.id)
}

/// All shared cases with their labels.
pub async fn cases(ctx: &AppCtx, actor: &RequestActor) -> AppResult<Vec<CaseView>> {
    require_admin(ctx, actor)?;
    search_lab_cases::refresh_staleness(&ctx.pool).await?;
    let rows = search_lab_cases::all(&ctx.pool, 500).await?;
    let labels = search_lab_cases::all_labels(&ctx.pool).await?;
    let mut by_case: HashMap<String, Vec<search_lab_cases::LabelRow>> = HashMap::new();
    for label in labels {
        by_case
            .entry(label.case_id.clone())
            .or_default()
            .push(label);
    }
    Ok(rows
        .into_iter()
        .map(|row| {
            let labels = by_case.remove(&row.id).unwrap_or_default();
            case_view(row, labels)
        })
        .collect())
}

/// Load one case by id, with the same review/redaction rules as the list.
pub async fn case_by_id(
    ctx: &AppCtx,
    actor: &RequestActor,
    case_id: &str,
) -> AppResult<Option<CaseView>> {
    require_admin(ctx, actor)?;
    search_lab_cases::refresh_staleness(&ctx.pool).await?;
    let Some(row) = search_lab_cases::find(&ctx.pool, case_id).await? else {
        return Ok(None);
    };
    let labels = labels_for_case(ctx, &row.id).await?;
    Ok(Some(case_view(row, labels)))
}

/// Find the case matching one exact input, if any.
pub async fn case_for_input(
    ctx: &AppCtx,
    actor: &RequestActor,
    query: &str,
    tags: &[String],
    target_product: Option<&str>,
    limit: u32,
) -> AppResult<Option<CaseView>> {
    require_admin(ctx, actor)?;
    search_lab_cases::refresh_staleness(&ctx.pool).await?;
    let query = query.trim();
    let tags = canonical_tags(tags);
    let target_product = canonical_target_product(target_product).unwrap_or_default();
    let Some(row) = search_lab_cases::find_by_input(
        &ctx.pool,
        query,
        &tags,
        &target_product,
        limit.clamp(1, 20) as i32,
    )
    .await?
    else {
        return Ok(None);
    };
    let labels = labels_for_case(ctx, &row.id).await?;
    Ok(Some(case_view(row, labels)))
}

/// Explicit whole-dataset evaluation shared with `ma3 eval`.
pub async fn evaluation(ctx: &AppCtx, actor: &RequestActor) -> AppResult<crate::eval::EvalReport> {
    require_admin(ctx, actor)?;
    crate::eval::run(ctx).await
}

fn validate_query(query: &str) -> AppResult<()> {
    let length = query.chars().count();
    if !(1..=MAX_QUERY_CHARS).contains(&length) {
        return Err(AppError::Validation(vec![FieldError::new(
            "query",
            "must be 1..=2000 characters",
        )]));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_and_error_channels_are_not_top_n_misses() {
        for (state, expected) in [
            (ChannelState::Timeout, ExpectedChannel::Timeout),
            (ChannelState::Error, ExpectedChannel::Error),
        ] {
            let trace = SearchTrace {
                channels: vec![crate::knowledge::ChannelTrace {
                    channel: TraceChannel::Vector,
                    state,
                    threshold: None,
                    limit: 100,
                    returned: 0,
                    admitted: 0,
                    candidates: Vec::new(),
                }],
                ranked: Vec::new(),
                final_count: 0,
            };
            assert_eq!(
                channel_admission(Some(&trace), TraceChannel::Vector, "vk_record"),
                expected
            );
        }
    }
}
