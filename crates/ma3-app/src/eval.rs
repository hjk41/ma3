//! Shared retrieval-quality evaluation for the web lab and `ma3 eval`.
//!
//! Cases and labels live in `search_lab_cases` / `search_judgments`. Every case
//! runs through the production pipeline with Commons as the only readable space
//! and a synthetic system actor, so a lab admin's own pending records can never
//! enter the evaluation. Search options disable query logs, usage events, read
//! quota and product metrics.
//!
//! Metrics are intentionally explicit:
//! * positive cases: nDCG@5 and hit@5 (top five contains relevance >= 2);
//! * top-5 judgment coverage: labelled results / displayed top-five results;
//! * explicit no-match cases: any returned record is a failure;
//! * unreviewed all-zero cases are pending, never confirmed negatives;
//! * stale labels, contradictory expectations, empty datasets and configured
//!   embedding failures return an error instead of silently weakening a gate.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use ma3_core::model::UserId;
use ma3_core::policy::Actor;
use ma3_core::validate::FieldError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::actor::{Credential, RequestActor};
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::knowledge::{
    self, ChannelState, RetrievalConfig, Scope, SearchOptions, SearchParams, TraceChannel,
};
use ma3_store::repo::search_lab_cases;

fn default_eval_limit() -> u32 {
    20
}

/// Version of the persisted/CLI report envelope. A baseline with a missing or
/// different version must be rebuilt instead of being compared loosely.
pub const REPORT_FORMAT_VERSION: u32 = 1;

/// One returned result and its human label, if any.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalResultRow {
    pub record_id: String,
    pub rank: usize,
    /// `None` means unjudged (unknown), not a human 0.
    pub relevance: Option<i32>,
}

/// One case's score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalQueryScore {
    #[serde(default)]
    pub case_id: String,
    pub query: String,
    #[serde(default)]
    pub expectation: String,
    #[serde(default)]
    pub critical: bool,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub target_product: Option<String>,
    #[serde(default = "default_eval_limit")]
    pub limit: u32,
    pub judgments: usize,
    /// `None` for explicit no-match cases or cases excluded from positive metrics.
    #[serde(default)]
    pub ndcg5: Option<f64>,
    #[serde(default)]
    pub hit: Option<bool>,
    #[serde(default)]
    pub known_top5: usize,
    #[serde(default)]
    pub displayed_top5: usize,
    #[serde(default)]
    pub coverage: Option<f64>,
    #[serde(default)]
    pub no_match_false_return: Option<bool>,
    #[serde(default)]
    pub results: Vec<EvalResultRow>,
}

/// Aggregate evaluation report (also the `--json` and baseline format).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct EvalReport {
    #[serde(default)]
    pub mean_ndcg5: Option<f64>,
    #[serde(default)]
    pub hit_rate: Option<f64>,
    #[serde(default)]
    pub top5_coverage: Option<f64>,
    #[serde(default)]
    pub no_match_false_return_rate: Option<f64>,
    #[serde(default)]
    pub positive_cases: usize,
    #[serde(default)]
    pub no_match_cases: usize,
    #[serde(default)]
    pub pending_cases: usize,
    #[serde(default)]
    pub needs_review_cases: usize,
    #[serde(default)]
    pub queries: Vec<EvalQueryScore>,
}

/// Baseline comparison options.
#[derive(Debug, Clone, Copy)]
pub struct EvalOptions {
    pub max_drop: f64,
}

/// A metric that moved in the wrong direction by more than the allowed drop.
#[derive(Debug, Clone, PartialEq)]
pub struct Regression {
    pub metric: &'static str,
    pub current: Option<f64>,
    pub baseline: Option<f64>,
    /// Whether a higher value is better (coverage) or worse (false returns).
    pub higher_is_better: bool,
}

/// Embedding provider identity recorded with a report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct EmbedderMetadata {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub dimensions: Option<usize>,
}

/// One pair of task fingerprints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FingerprintSet {
    pub dataset: String,
    pub corpus: String,
}

/// Fingerprints before and after a run. Differences mean the run is unstable
/// and must not be used as an automatic gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputFingerprints {
    pub before: FingerprintSet,
    pub after: FingerprintSet,
}

/// A complete evaluation run with comparability metadata.
///
/// Fingerprints identify differences; they are deliberately not restorable
/// snapshots of records, labels or embeddings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalRunReport {
    pub format_version: u32,
    pub generated_at: DateTime<Utc>,
    pub code_version: String,
    pub embedder: EmbedderMetadata,
    pub retrieval: RetrievalConfig,
    pub dataset_fingerprint: String,
    pub corpus_fingerprint: String,
    pub input_fingerprints: InputFingerprints,
    /// Total frozen cases in the run, including pending/needs-review cases.
    #[serde(default)]
    pub case_count: usize,
    pub stable: bool,
    pub complete: bool,
    pub degraded: bool,
    pub report: EvalReport,
}

/// Metric movement between two runs.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricDelta {
    pub metric: &'static str,
    pub current: Option<f64>,
    pub baseline: Option<f64>,
    pub higher_is_better: bool,
}

/// One case's before/after result and rank movement.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryChange {
    pub case_id: String,
    pub query: String,
    pub before_ndcg5: Option<f64>,
    pub after_ndcg5: Option<f64>,
    pub ndcg5_delta: Option<f64>,
    pub before_hit: Option<bool>,
    pub after_hit: Option<bool>,
    pub before_no_match_false_return: Option<bool>,
    pub after_no_match_false_return: Option<bool>,
    /// Record ids that entered, exited, or moved in the top results.
    pub entered: Vec<(String, usize)>,
    pub exited: Vec<(String, usize)>,
    pub moved: Vec<(String, i32)>,
    pub improved: bool,
    pub regressed: bool,
}

/// Full comparison plus explicit validity reasons.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalComparison {
    pub valid: bool,
    pub invalid_reasons: Vec<String>,
    pub expected_differences: Vec<String>,
    pub regressions: Vec<Regression>,
    pub metrics: Vec<MetricDelta>,
    pub queries: Vec<QueryChange>,
}

fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes.as_ref()))
}

#[derive(Serialize)]
struct FingerprintCase<'a> {
    id: &'a str,
    query: &'a str,
    intent: &'a str,
    category: &'a str,
    expectation: &'a str,
    critical: bool,
    tags: &'a [String],
    target_product: &'a str,
    result_limit: i32,
    labels: Vec<FingerprintLabel<'a>>,
}

#[derive(Serialize)]
struct FingerprintLabel<'a> {
    record_id: &'a str,
    relevance: i32,
    stale: bool,
}

/// Deterministic dataset fingerprint over case definitions and labels.
pub fn dataset_fingerprint(
    cases: &[search_lab_cases::CaseRow],
    labels: &[search_lab_cases::LabelRow],
) -> String {
    let mut labels_by_case: HashMap<&str, Vec<&search_lab_cases::LabelRow>> = HashMap::new();
    for label in labels {
        labels_by_case
            .entry(label.case_id.as_str())
            .or_default()
            .push(label);
    }
    let mut sorted_cases: Vec<&search_lab_cases::CaseRow> = cases.iter().collect();
    sorted_cases.sort_by(|left, right| left.id.cmp(&right.id));
    let fingerprinted: Vec<FingerprintCase<'_>> = sorted_cases
        .into_iter()
        .map(|case| {
            let mut case_labels: Vec<FingerprintLabel<'_>> = labels_by_case
                .remove(case.id.as_str())
                .unwrap_or_default()
                .into_iter()
                .map(|label| FingerprintLabel {
                    record_id: &label.record_id,
                    relevance: label.relevance,
                    stale: label.stale,
                })
                .collect();
            case_labels.sort_by(|left, right| left.record_id.cmp(right.record_id));
            FingerprintCase {
                id: &case.id,
                query: &case.query,
                intent: &case.intent,
                category: &case.category,
                expectation: &case.expectation,
                critical: case.critical,
                tags: &case.tags,
                target_product: &case.target_product,
                result_limit: case.result_limit,
                labels: case_labels,
            }
        })
        .collect();
    let bytes = serde_json::to_vec(&fingerprinted).unwrap_or_default();
    sha256_hex(bytes)
}

struct Snapshot {
    cases: Vec<search_lab_cases::CaseRow>,
    labels: Vec<search_lab_cases::LabelRow>,
    dataset: String,
    corpus: String,
}

async fn snapshot(ctx: &AppCtx) -> AppResult<Snapshot> {
    search_lab_cases::refresh_staleness(&ctx.pool).await?;
    let cases = search_lab_cases::all(&ctx.pool, i64::MAX).await?;
    let labels = search_lab_cases::all_labels(&ctx.pool).await?;
    let dataset = dataset_fingerprint(&cases, &labels);
    let corpus = ma3_store::repo::search_lab_reports::corpus_fingerprint(&ctx.pool).await?;
    Ok(Snapshot {
        cases,
        labels,
        dataset,
        corpus,
    })
}

fn dcg(relevances: impl IntoIterator<Item = i32>) -> f64 {
    relevances
        .into_iter()
        .enumerate()
        .map(|(index, relevance)| {
            let gain = (2f64.powi(relevance) - 1.0).max(0.0);
            gain / ((index as f64 + 2.0).log2())
        })
        .sum()
}

/// nDCG@5 with gains 0–3 and unjudged results counted as 0.
pub fn ndcg_at_5(ranked_relevances: &[i32], all_judged: &[i32]) -> f64 {
    let mut ideal: Vec<i32> = all_judged.to_vec();
    ideal.sort_unstable_by(|left, right| right.cmp(left));
    let ideal = dcg(ideal.into_iter().take(5));
    if ideal <= 0.0 {
        return 0.0;
    }
    let actual = dcg(ranked_relevances.iter().take(5).copied());
    (actual / ideal).clamp(0.0, 1.0)
}

/// Hit rate: at least one of the top 5 results has relevance >= 2.
pub fn hit_at_5(ranked_relevances: &[i32]) -> bool {
    ranked_relevances.iter().take(5).any(|value| *value >= 2)
}

fn system_actor() -> RequestActor {
    RequestActor {
        actor: Actor {
            user_id: UserId::new("system:eval".to_owned()),
            banned: false,
            is_platform_admin: false,
            restriction: None,
        },
        credential: Credential::Session {
            session_id: "system-eval".to_owned(),
        },
        client: None,
        default_space_id: None,
    }
}

fn dataset_error(message: impl Into<String>) -> AppError {
    AppError::Validation(vec![FieldError::new("dataset", message.into())])
}

fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

fn target_product(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

fn check_vector_channel(
    ctx: &AppCtx,
    retrieval: RetrievalConfig,
    case: &search_lab_cases::CaseRow,
    outcome: &knowledge::SearchOutcome,
) -> AppResult<()> {
    let state = outcome
        .trace
        .as_ref()
        .and_then(|trace| {
            trace
                .channels
                .iter()
                .find(|channel| channel.channel == TraceChannel::Vector)
        })
        .map(|channel| channel.state);
    if !retrieval.vector_enabled {
        if state != Some(ChannelState::Disabled) {
            return Err(dataset_error(format!(
                "case {} ({}): vector channel was disabled for this experiment but reported {}",
                case.id,
                case.query,
                state.map(ChannelState::as_str).unwrap_or("missing")
            )));
        }
    } else if ctx.embedder.is_some() {
        if state != Some(ChannelState::Available) {
            return Err(dataset_error(format!(
                "case {} ({}): vector channel was configured but not available ({})",
                case.id,
                case.query,
                state.map(ChannelState::as_str).unwrap_or("missing")
            )));
        }
    } else if state != Some(ChannelState::Unconfigured) {
        return Err(dataset_error(format!(
            "case {} ({}): no embedding provider is configured but the vector channel reported {}",
            case.id,
            case.query,
            state.map(ChannelState::as_str).unwrap_or("missing")
        )));
    }
    Ok(())
}

/// Run the whole evaluation set with the production pipeline. This is explicit:
/// callers must not invoke it on every page render.
pub async fn run(ctx: &AppCtx) -> AppResult<EvalReport> {
    Ok(run_experiment(ctx, RetrievalConfig::default())
        .await?
        .report)
}

/// Run the whole evaluation set with a candidate retrieval configuration and
/// capture comparability metadata and before/after fingerprints.
pub fn embedder_metadata(ctx: &AppCtx) -> EmbedderMetadata {
    EmbedderMetadata {
        model: ctx
            .embedder
            .as_ref()
            .map(|embedder| embedder.model().to_owned()),
        dimensions: ctx.embedder.as_ref().map(|embedder| embedder.dimensions()),
    }
}

pub fn current_code_version(ctx: &AppCtx) -> String {
    ctx.config
        .service_version
        .clone()
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

fn build_run(
    ctx: &AppCtx,
    retrieval: RetrievalConfig,
    report: EvalReport,
    case_count: usize,
    before: &Snapshot,
    after: &Snapshot,
) -> EvalRunReport {
    let stable = before.dataset == after.dataset && before.corpus == after.corpus;
    let complete = report_is_complete(&report, case_count);
    EvalRunReport {
        format_version: REPORT_FORMAT_VERSION,
        generated_at: ctx.clock.now(),
        code_version: current_code_version(ctx),
        embedder: embedder_metadata(ctx),
        retrieval,
        dataset_fingerprint: before.dataset.clone(),
        corpus_fingerprint: before.corpus.clone(),
        input_fingerprints: InputFingerprints {
            before: FingerprintSet {
                dataset: before.dataset.clone(),
                corpus: before.corpus.clone(),
            },
            after: FingerprintSet {
                dataset: after.dataset.clone(),
                corpus: after.corpus.clone(),
            },
        },
        case_count,
        stable,
        complete,
        degraded: false,
        report,
    }
}

pub async fn run_experiment(ctx: &AppCtx, retrieval: RetrievalConfig) -> AppResult<EvalRunReport> {
    retrieval.validate().map_err(AppError::Validation)?;
    let before = snapshot(ctx).await?;
    if before.cases.is_empty() {
        return Err(dataset_error(
            "the evaluation set is empty; save a Commons case and add labels or an explicit no-match",
        ));
    }
    let (report, _) = evaluate_snapshot(
        ctx,
        retrieval,
        before.cases.clone(),
        before.labels.clone(),
        None,
    )
    .await?;
    let after = snapshot(ctx).await?;
    Ok(build_run(
        ctx,
        retrieval,
        report,
        before.cases.len(),
        &before,
        &after,
    ))
}

/// Run the current and candidate settings on one frozen snapshot and reuse the
/// baseline query embeddings for the candidate. This avoids provider
/// nondeterminism when only retrieval parameters differ.
pub async fn run_pair_experiment(
    ctx: &AppCtx,
    candidate: RetrievalConfig,
) -> AppResult<(EvalRunReport, EvalRunReport)> {
    candidate.validate().map_err(AppError::Validation)?;
    let before = snapshot(ctx).await?;
    if before.cases.is_empty() {
        return Err(dataset_error(
            "the evaluation set is empty; save a Commons case and add labels or an explicit no-match",
        ));
    }
    let (baseline_report, embeddings) = evaluate_snapshot(
        ctx,
        RetrievalConfig::default(),
        before.cases.clone(),
        before.labels.clone(),
        None,
    )
    .await?;
    let (candidate_report, _) = evaluate_snapshot(
        ctx,
        candidate,
        before.cases.clone(),
        before.labels.clone(),
        Some(&embeddings),
    )
    .await?;
    let after = snapshot(ctx).await?;
    let case_count = before.cases.len();
    let baseline = build_run(
        ctx,
        RetrievalConfig::default(),
        baseline_report,
        case_count,
        &before,
        &after,
    );
    let candidate = build_run(
        ctx,
        candidate,
        candidate_report,
        case_count,
        &before,
        &after,
    );
    Ok((baseline, candidate))
}

fn report_is_complete(report: &EvalReport, case_count: usize) -> bool {
    report.pending_cases == 0
        && report.needs_review_cases == 0
        && report.queries.len() == case_count
        && (report.positive_cases > 0 || report.no_match_cases > 0)
        && report.queries.iter().all(|score| {
            score.ndcg5.is_none()
                || score.displayed_top5 == 0
                || score
                    .coverage
                    .is_some_and(|coverage| coverage >= 1.0 - 1e-9)
        })
}

async fn evaluate_snapshot(
    ctx: &AppCtx,
    retrieval: RetrievalConfig,
    cases: Vec<search_lab_cases::CaseRow>,
    labels: Vec<search_lab_cases::LabelRow>,
    provided_embeddings: Option<&HashMap<String, Vec<f32>>>,
) -> AppResult<(EvalReport, HashMap<String, Vec<f32>>)> {
    if cases.is_empty() {
        return Err(dataset_error(
            "the evaluation set is empty; save a Commons case and add labels or an explicit no-match",
        ));
    }
    let mut labels_by_case: HashMap<String, Vec<search_lab_cases::LabelRow>> = HashMap::new();
    for label in labels {
        labels_by_case
            .entry(label.case_id.clone())
            .or_default()
            .push(label);
    }

    let who = system_actor();
    let mut captured_embeddings: HashMap<String, Vec<f32>> = HashMap::new();
    let mut scores = Vec::new();
    let mut pending_cases = 0usize;
    let mut needs_review_cases = 0usize;

    for case in cases {
        let case_labels = labels_by_case.remove(&case.id).unwrap_or_default();
        let stale = case_labels.iter().any(|label| label.stale);
        let positive_labels = case_labels.iter().any(|label| label.relevance >= 1);
        let hit_labels = case_labels.iter().any(|label| label.relevance >= 2);
        let expectation = case.expectation.as_str();

        if stale {
            needs_review_cases += 1;
            if case.critical {
                return Err(dataset_error(format!(
                    "critical case {} ({}) has stale labels; re-confirm the records before evaluating",
                    case.id, case.query
                )));
            }
            continue;
        }

        let is_positive = match expectation {
            "match" => {
                if !positive_labels {
                    needs_review_cases += 1;
                    if case.critical {
                        return Err(dataset_error(format!(
                            "critical case {} ({}) expects a match but has no positive label",
                            case.id, case.query
                        )));
                    }
                    continue;
                }
                if !hit_labels {
                    needs_review_cases += 1;
                    if case.critical {
                        return Err(dataset_error(format!(
                            "critical case {} ({}) has no relevance>=2 label, so hit@5 is impossible",
                            case.id, case.query
                        )));
                    }
                    continue;
                }
                true
            }
            "no_match" => {
                if positive_labels {
                    needs_review_cases += 1;
                    if case.critical {
                        return Err(dataset_error(format!(
                            "critical no-match case {} ({}) also has positive labels",
                            case.id, case.query
                        )));
                    }
                    continue;
                }
                false
            }
            // Conservative legacy handling: positive labels are still useful,
            // but an unreviewed all-zero case stays pending.
            _ => {
                if case.critical {
                    return Err(dataset_error(format!(
                        "critical case {} ({}) has no explicit expectation",
                        case.id, case.query
                    )));
                }
                if !positive_labels {
                    pending_cases += 1;
                    continue;
                }
                true
            }
        };

        let params = SearchParams {
            query: case.query.clone(),
            scope: Scope::Commons,
            space: None,
            tags: case.tags.clone(),
            target_product: target_product(&case.target_product),
            target_component: None,
            limit: case.result_limit.clamp(1, 20) as u32,
        };
        let query_embedding = match provided_embeddings {
            Some(map) => {
                let vector = map.get(&case.id).cloned();
                let state = if vector.is_some() {
                    ChannelState::Available
                } else if ctx.embedder.is_none() {
                    ChannelState::Unconfigured
                } else {
                    ChannelState::Error
                };
                knowledge::QueryEmbedding::Reuse { vector, state }
            }
            None => knowledge::QueryEmbedding::Fresh,
        };
        let outcome = knowledge::search_with_embedding(
            ctx,
            &who,
            params,
            SearchOptions {
                retrieval,
                record_log: false,
                consume_quota: false,
                record_metrics: false,
                explain: false,
                trace: true,
                ..SearchOptions::default()
            },
            query_embedding,
        )
        .await
        .map_err(|error| dataset_error(format!("case {} ({}): {error}", case.id, case.query)))?;
        if let Some(vector) = outcome.query_vector.clone() {
            captured_embeddings.insert(case.id.clone(), vector);
        }
        check_vector_channel(ctx, retrieval, &case, &outcome)?;

        let by_record: HashMap<&str, i32> = case_labels
            .iter()
            .map(|label| (label.record_id.as_str(), label.relevance))
            .collect();
        let results: Vec<EvalResultRow> = outcome
            .response
            .results
            .iter()
            .enumerate()
            .map(|(index, hit)| EvalResultRow {
                record_id: hit.id.clone(),
                rank: index + 1,
                relevance: by_record.get(hit.id.as_str()).copied(),
            })
            .collect();

        let mut score = EvalQueryScore {
            case_id: case.id.clone(),
            query: case.query.clone(),
            expectation: case.expectation.clone(),
            critical: case.critical,
            tags: case.tags.clone(),
            target_product: target_product(&case.target_product),
            limit: case.result_limit.clamp(1, 20) as u32,
            judgments: case_labels.len(),
            ndcg5: None,
            hit: None,
            known_top5: results
                .iter()
                .take(5)
                .filter(|row| row.relevance.is_some())
                .count(),
            displayed_top5: results.len().min(5),
            coverage: None,
            no_match_false_return: None,
            results,
        };

        if is_positive {
            let ranked_relevances: Vec<i32> = score
                .results
                .iter()
                .map(|row| row.relevance.unwrap_or(0))
                .collect();
            let all_judged: Vec<i32> = case_labels.iter().map(|label| label.relevance).collect();
            score.ndcg5 = Some(ndcg_at_5(&ranked_relevances, &all_judged));
            score.hit = Some(hit_at_5(&ranked_relevances));
            score.coverage = (score.displayed_top5 > 0)
                .then(|| score.known_top5 as f64 / score.displayed_top5 as f64);
            if case.critical && !score.hit.unwrap_or(false) {
                return Err(dataset_error(format!(
                    "critical case {} ({}) did not hit@5",
                    case.id, case.query
                )));
            }
        } else {
            let false_return = !score.results.is_empty();
            score.no_match_false_return = Some(false_return);
            if case.critical && false_return {
                return Err(dataset_error(format!(
                    "critical no-match case {} ({}) returned {} record(s)",
                    case.id,
                    case.query,
                    score.results.len()
                )));
            }
        }
        scores.push(score);
    }

    let positive: Vec<&EvalQueryScore> = scores
        .iter()
        .filter(|score| score.expected_positive())
        .collect();
    let no_match: Vec<&EvalQueryScore> = scores
        .iter()
        .filter(|score| score.no_match_false_return.is_some())
        .collect();

    if positive.is_empty() && no_match.is_empty() {
        return Err(dataset_error(
            "the evaluation set has no evaluable cases; add positive labels or an explicit no-match case",
        ));
    }

    let mean_ndcg5 = mean(
        &positive
            .iter()
            .filter_map(|score| score.ndcg5)
            .collect::<Vec<_>>(),
    );
    let hit_rate = mean(
        &positive
            .iter()
            .map(|score| score.hit.unwrap_or(false) as i32 as f64)
            .collect::<Vec<_>>(),
    );
    let top5_coverage = mean(
        &positive
            .iter()
            .filter_map(|score| score.coverage)
            .collect::<Vec<_>>(),
    );
    let no_match_false_return_rate = mean(
        &no_match
            .iter()
            .map(|score| score.no_match_false_return.unwrap_or(false) as i32 as f64)
            .collect::<Vec<_>>(),
    );
    let positive_cases = positive.len();
    let no_match_cases = no_match.len();
    drop(positive);
    drop(no_match);

    scores.sort_by(|left, right| {
        left.query
            .cmp(&right.query)
            .then_with(|| left.case_id.cmp(&right.case_id))
    });

    Ok((
        EvalReport {
            mean_ndcg5,
            hit_rate,
            top5_coverage,
            no_match_false_return_rate,
            positive_cases,
            no_match_cases,
            pending_cases,
            needs_review_cases,
            queries: scores,
        },
        captured_embeddings,
    ))
}

impl EvalQueryScore {
    fn expected_positive(&self) -> bool {
        self.ndcg5.is_some()
    }
}

/// Compare two reports and return every metric that moved too far.
pub fn regressions(
    current: &EvalReport,
    baseline: &EvalReport,
    options: EvalOptions,
) -> Vec<Regression> {
    let mut out = Vec::new();
    for (metric, current_value, baseline_value, higher_is_better) in [
        ("mean_ndcg5", current.mean_ndcg5, baseline.mean_ndcg5, true),
        ("hit_rate", current.hit_rate, baseline.hit_rate, true),
        (
            "top5_coverage",
            current.top5_coverage,
            baseline.top5_coverage,
            true,
        ),
        (
            "no_match_false_return_rate",
            current.no_match_false_return_rate,
            baseline.no_match_false_return_rate,
            false,
        ),
    ] {
        let (Some(current_value), Some(baseline_value)) = (current_value, baseline_value) else {
            continue;
        };
        let regressed = if higher_is_better {
            current_value + options.max_drop < baseline_value
        } else {
            current_value > baseline_value + options.max_drop
        };
        if regressed {
            out.push(Regression {
                metric,
                current: Some(current_value),
                baseline: Some(baseline_value),
                higher_is_better,
            });
        }
    }
    out
}

fn metric_deltas(current: &EvalReport, baseline: &EvalReport) -> Vec<MetricDelta> {
    [
        ("mean_ndcg5", current.mean_ndcg5, baseline.mean_ndcg5, true),
        ("hit_rate", current.hit_rate, baseline.hit_rate, true),
        (
            "top5_coverage",
            current.top5_coverage,
            baseline.top5_coverage,
            true,
        ),
        (
            "no_match_false_return_rate",
            current.no_match_false_return_rate,
            baseline.no_match_false_return_rate,
            false,
        ),
    ]
    .into_iter()
    .map(
        |(metric, current, baseline, higher_is_better)| MetricDelta {
            metric,
            current,
            baseline,
            higher_is_better,
        },
    )
    .collect()
}

/// Reasons a run may not be used as an automatic gate.
pub fn run_invalid_reasons(run: &EvalRunReport) -> Vec<String> {
    let mut reasons = Vec::new();
    if run.format_version != REPORT_FORMAT_VERSION {
        reasons.push(format!(
            "unsupported report format {} (expected {}); rebuild the baseline",
            run.format_version, REPORT_FORMAT_VERSION
        ));
    }
    if run.dataset_fingerprint.is_empty()
        || run.corpus_fingerprint.is_empty()
        || run.input_fingerprints.before.dataset.is_empty()
        || run.input_fingerprints.before.corpus.is_empty()
        || run.input_fingerprints.after.dataset.is_empty()
        || run.input_fingerprints.after.corpus.is_empty()
    {
        reasons.push("one or more input fingerprints are empty".to_owned());
    }
    if run.dataset_fingerprint != run.input_fingerprints.before.dataset
        || run.corpus_fingerprint != run.input_fingerprints.before.corpus
    {
        reasons.push("top-level fingerprints do not match the before snapshot".to_owned());
    }
    let computed_stable = run.input_fingerprints.before == run.input_fingerprints.after;
    if run.stable != computed_stable {
        reasons.push("the stable flag contradicts the before/after fingerprints".to_owned());
    }
    if !run.stable {
        reasons.push("input fingerprints changed during the run".to_owned());
    }
    if !run.complete {
        reasons.push("the run is incomplete or has inadequate top-5 judgment coverage".to_owned());
    }
    if run.degraded {
        reasons.push("a retrieval dependency was degraded during the run".to_owned());
    }

    let report = &run.report;
    if run.case_count == 0 {
        reasons.push("the report does not declare a positive case count".to_owned());
    }
    if report.queries.len() > run.case_count {
        reasons.push("the report contains more scored cases than the declared set".to_owned());
    }
    let accounted = report
        .queries
        .len()
        .saturating_add(report.pending_cases)
        .saturating_add(report.needs_review_cases);
    if run.case_count > 0 && accounted != run.case_count {
        reasons.push(format!(
            "case counts are inconsistent: {} scored + {} pending + {} needs-review != {} declared",
            report.queries.len(),
            report.pending_cases,
            report.needs_review_cases,
            run.case_count
        ));
    }
    if run.complete && (report.pending_cases > 0 || report.needs_review_cases > 0) {
        reasons.push("a complete run cannot contain pending or needs-review cases".to_owned());
    }
    let scored_positive = report
        .queries
        .iter()
        .filter(|score| score.ndcg5.is_some())
        .count();
    let scored_no_match = report
        .queries
        .iter()
        .filter(|score| score.no_match_false_return.is_some())
        .count();
    if scored_positive != report.positive_cases {
        reasons.push("positive case count does not match the scored cases".to_owned());
    }
    if scored_no_match != report.no_match_cases {
        reasons.push("no-match case count does not match the scored cases".to_owned());
    }
    if scored_positive + scored_no_match != report.queries.len() {
        reasons.push("scored cases are not exactly positive or explicit no-match cases".to_owned());
    }
    if report.positive_cases == 0 && report.no_match_cases == 0 {
        reasons.push("the run has no evaluable cases".to_owned());
    }
    for (name, value) in [
        ("mean_ndcg5", report.mean_ndcg5),
        ("hit_rate", report.hit_rate),
        ("top5_coverage", report.top5_coverage),
        (
            "no_match_false_return_rate",
            report.no_match_false_return_rate,
        ),
    ] {
        if let Some(value) = value
            && (!value.is_finite() || !(0.0..=1.0).contains(&value))
        {
            reasons.push(format!("{name} is not a finite value in [0, 1]"));
        }
    }
    if report.positive_cases > 0 && report.mean_ndcg5.is_none() {
        reasons.push("positive-case nDCG@5 is undefined".to_owned());
    }
    if report.positive_cases > 0 && report.hit_rate.is_none() {
        reasons.push("positive-case hit rate is undefined".to_owned());
    }
    if report.no_match_cases > 0 && report.no_match_false_return_rate.is_none() {
        reasons.push("no-match false-return rate is undefined".to_owned());
    }

    let mut seen_cases = std::collections::HashSet::new();
    for score in &report.queries {
        if score.case_id.is_empty() || !seen_cases.insert(score.case_id.as_str()) {
            reasons.push("case ids must be nonempty and unique".to_owned());
        }
        let is_positive = score.ndcg5.is_some();
        let is_no_match = score.no_match_false_return.is_some();
        if is_positive == is_no_match {
            reasons.push(format!(
                "case {} is neither exactly one of positive/no-match",
                score.case_id
            ));
        }
        if is_positive && score.hit.is_none() {
            reasons.push(format!("case {} has no hit@5 value", score.case_id));
        }
        if let Some(value) = score.ndcg5
            && (!value.is_finite() || !(0.0..=1.0).contains(&value))
        {
            reasons.push(format!(
                "case {} nDCG@5 is not a finite value in [0, 1]",
                score.case_id
            ));
        }
        if let Some(value) = score.coverage
            && (!value.is_finite() || !(0.0..=1.0).contains(&value))
        {
            reasons.push(format!(
                "case {} coverage is not a finite value in [0, 1]",
                score.case_id
            ));
        }
        let mut ranks = std::collections::HashSet::new();
        for result in &score.results {
            if result.record_id.is_empty() || result.rank == 0 || !ranks.insert(result.rank) {
                reasons.push(format!(
                    "case {} has invalid or duplicate result ranks/ids",
                    score.case_id
                ));
            }
        }
        if score.critical {
            let passed = if score.expectation == "no_match" {
                score.no_match_false_return == Some(false)
            } else {
                score.hit == Some(true)
            };
            if !passed {
                reasons.push(format!(
                    "critical case {} ({}) did not meet its expectation",
                    score.case_id, score.query
                ));
            }
        }
        if score.ndcg5.is_some()
            && score.displayed_top5 > 0
            && !score
                .coverage
                .is_some_and(|coverage| coverage >= 1.0 - 1e-9)
        {
            reasons.push(format!(
                "case {} ({}) has inadequate top-5 judgment coverage",
                score.case_id, score.query
            ));
        }
    }
    reasons
}

fn rank_map(score: &EvalQueryScore) -> HashMap<&str, usize> {
    score
        .results
        .iter()
        .map(|row| (row.record_id.as_str(), row.rank))
        .collect()
}

fn query_change(before: Option<&EvalQueryScore>, after: Option<&EvalQueryScore>) -> QueryChange {
    let case_id = after
        .map(|score| score.case_id.clone())
        .or_else(|| before.map(|score| score.case_id.clone()))
        .unwrap_or_default();
    let query = after
        .map(|score| score.query.clone())
        .or_else(|| before.map(|score| score.query.clone()))
        .unwrap_or_default();
    let before_ranks = before.map(rank_map).unwrap_or_default();
    let after_ranks = after.map(rank_map).unwrap_or_default();
    let mut entered: Vec<(String, usize)> = after_ranks
        .iter()
        .filter(|(id, _)| !before_ranks.contains_key(*id))
        .map(|(id, rank)| ((*id).to_owned(), *rank))
        .collect();
    let mut exited: Vec<(String, usize)> = before_ranks
        .iter()
        .filter(|(id, _)| !after_ranks.contains_key(*id))
        .map(|(id, rank)| ((*id).to_owned(), *rank))
        .collect();
    let mut moved: Vec<(String, i32)> = after_ranks
        .iter()
        .filter_map(|(id, rank)| {
            let before_rank = *before_ranks.get(id)?;
            (*rank != before_rank).then(|| ((*id).to_owned(), *rank as i32 - before_rank as i32))
        })
        .collect();
    entered.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0)));
    exited.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0)));
    moved.sort_by(|left, right| left.0.cmp(&right.0));

    let before_ndcg5 = before.and_then(|score| score.ndcg5);
    let after_ndcg5 = after.and_then(|score| score.ndcg5);
    let before_hit = before.and_then(|score| score.hit);
    let after_hit = after.and_then(|score| score.hit);
    let before_no_match = before.and_then(|score| score.no_match_false_return);
    let after_no_match = after.and_then(|score| score.no_match_false_return);
    let ndcg5_delta = match (before_ndcg5, after_ndcg5) {
        (Some(before), Some(after)) => Some(after - before),
        _ => None,
    };
    let improved = ndcg5_delta.is_some_and(|delta| delta > 1e-12)
        || matches!((before_hit, after_hit), (Some(false), Some(true)))
        || matches!((before_no_match, after_no_match), (Some(true), Some(false)));
    let regressed = ndcg5_delta.is_some_and(|delta| delta < -1e-12)
        || matches!((before_hit, after_hit), (Some(true), Some(false)))
        || matches!((before_no_match, after_no_match), (Some(false), Some(true)));
    QueryChange {
        case_id,
        query,
        before_ndcg5,
        after_ndcg5,
        ndcg5_delta,
        before_hit,
        after_hit,
        before_no_match_false_return: before_no_match,
        after_no_match_false_return: after_no_match,
        entered,
        exited,
        moved,
        improved,
        regressed,
    }
}

/// Compare a candidate run against a baseline run.
///
/// Dataset and corpus fingerprints must match; code, model and retrieval
/// settings are expected to differ for an experiment and are reported
/// separately. Invalid runs produce explicit reasons instead of a pass.
fn same_case_definition(left: &EvalQueryScore, right: &EvalQueryScore) -> bool {
    left.query == right.query
        && left.expectation == right.expectation
        && left.critical == right.critical
        && left.tags == right.tags
        && left.target_product == right.target_product
        && left.limit == right.limit
        && left.judgments == right.judgments
}

pub fn compare_runs(
    current: &EvalRunReport,
    baseline: &EvalRunReport,
    options: EvalOptions,
) -> EvalComparison {
    let mut invalid_reasons = Vec::new();
    let mut expected_differences = Vec::new();
    if !options.max_drop.is_finite() || !(0.0..=1.0).contains(&options.max_drop) {
        invalid_reasons.push("max_drop must be a finite value between 0 and 1".to_owned());
    }
    if current.dataset_fingerprint != baseline.dataset_fingerprint {
        invalid_reasons.push(
            "dataset or labels changed between the baseline and candidate run; rebuild the baseline"
                .to_owned(),
        );
    }
    if current.corpus_fingerprint != baseline.corpus_fingerprint {
        invalid_reasons.push(
            "corpus or ranking dependencies changed between the baseline and candidate run; rebuild the baseline"
                .to_owned(),
        );
    }
    for (label, run) in [("candidate", current), ("baseline", baseline)] {
        invalid_reasons.extend(
            run_invalid_reasons(run)
                .into_iter()
                .map(|reason| format!("{label}: {reason}")),
        );
    }
    if current.code_version != baseline.code_version {
        expected_differences.push(format!(
            "code version: {} -> {}",
            baseline.code_version, current.code_version
        ));
    }
    if current.embedder != baseline.embedder {
        expected_differences.push(format!(
            "embedder: {:?} -> {:?}",
            baseline.embedder, current.embedder
        ));
    }
    if current.retrieval != baseline.retrieval {
        expected_differences.push(format!(
            "retrieval settings: {:?} -> {:?}",
            baseline.retrieval, current.retrieval
        ));
    }

    let baseline_by_case: HashMap<&str, &EvalQueryScore> = baseline
        .report
        .queries
        .iter()
        .map(|score| (score.case_id.as_str(), score))
        .collect();
    let current_by_case: HashMap<&str, &EvalQueryScore> = current
        .report
        .queries
        .iter()
        .map(|score| (score.case_id.as_str(), score))
        .collect();
    if current_by_case.len() != baseline_by_case.len()
        || current_by_case
            .keys()
            .any(|case_id| !baseline_by_case.contains_key(case_id))
    {
        invalid_reasons.push(
            "candidate and baseline report different case sets; rebuild the baseline".to_owned(),
        );
    } else {
        for (case_id, current_score) in &current_by_case {
            if let Some(baseline_score) = baseline_by_case.get(case_id)
                && !same_case_definition(current_score, baseline_score)
            {
                invalid_reasons.push(format!(
                    "case {case_id} has a different sample definition in the baseline"
                ));
            }
        }
    }
    let mut case_ids: Vec<&str> = current_by_case.keys().copied().collect();
    case_ids.extend(
        baseline_by_case
            .keys()
            .filter(|case_id| !current_by_case.contains_key(*case_id))
            .copied(),
    );
    case_ids.sort_unstable();
    let queries: Vec<QueryChange> = case_ids
        .into_iter()
        .map(|case_id| {
            query_change(
                baseline_by_case.get(case_id).copied(),
                current_by_case.get(case_id).copied(),
            )
        })
        .collect();

    let regressions = regressions(&current.report, &baseline.report, options);
    let valid = invalid_reasons.is_empty();
    EvalComparison {
        valid,
        invalid_reasons,
        expected_differences,
        regressions,
        metrics: metric_deltas(&current.report, &baseline.report),
        queries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ndcg_matches_a_known_value() {
        // DCG = 7/1 + 3/log2(3) + 1/log2(4) = 7 + 1.892789 + 0.5 = 9.392789
        // Ideal (3,2,1): 7 + 3/1.584963 + 1/2 = 10.892789
        let value = ndcg_at_5(&[3, 2, 1], &[3, 2, 1]);
        assert!((value - 1.0).abs() < 1e-12);
        let swapped = ndcg_at_5(&[1, 2, 3], &[3, 2, 1]);
        assert!(swapped > 0.0 && swapped < 1.0);
        assert_eq!(ndcg_at_5(&[0, 0], &[0, 0]), 0.0);
        assert_eq!(ndcg_at_5(&[0], &[3]), 0.0);
    }

    #[test]
    fn hit_at_five_requires_relevance_two() {
        assert!(hit_at_5(&[0, 0, 2, 0, 0]));
        assert!(!hit_at_5(&[1, 1, 1, 1, 1]));
        assert!(!hit_at_5(&[0, 0, 0, 0, 0, 3]));
    }

    #[test]
    fn baseline_drop_marks_a_regression() {
        let current = EvalReport {
            mean_ndcg5: Some(0.70),
            hit_rate: Some(0.80),
            ..EvalReport::default()
        };
        let baseline = EvalReport {
            mean_ndcg5: Some(0.73),
            hit_rate: Some(0.81),
            ..EvalReport::default()
        };
        let regressed = regressions(&current, &baseline, EvalOptions { max_drop: 0.02 });
        assert_eq!(regressed.len(), 1);
        assert_eq!(regressed[0].metric, "mean_ndcg5");

        let allowed = regressions(&current, &baseline, EvalOptions { max_drop: 0.05 });
        assert!(allowed.is_empty());
    }

    #[test]
    fn higher_is_worse_metrics_regress_on_increase() {
        let current = EvalReport {
            no_match_false_return_rate: Some(0.30),
            ..EvalReport::default()
        };
        let baseline = EvalReport {
            no_match_false_return_rate: Some(0.20),
            ..EvalReport::default()
        };
        let regressed = regressions(&current, &baseline, EvalOptions { max_drop: 0.02 });
        assert_eq!(regressed.len(), 1);
        assert_eq!(regressed[0].metric, "no_match_false_return_rate");
        assert!(!regressed[0].higher_is_better);
    }
}
