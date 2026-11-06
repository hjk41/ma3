//! `/admin/search-lab`: explained searches, shared cases and explicit evaluation.

use std::collections::{HashMap, HashSet};

use askama::Template;
use axum::Form;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use ma3_app::admin::{
    self, CaseInput, CaseView, ChannelComparison, ExpectedChannel, ExpectedOutcome, IssueInput,
    IssueView, QueryComparison, QueryRankChange, SearchLabParams,
};
use ma3_app::context::AppCtx;
use ma3_app::error::{AppError, AppResult};
use ma3_app::eval::{
    EvalComparison, EvalQueryScore, EvalReport, EvalRunReport, MetricDelta, QueryChange, Regression,
};
use ma3_app::knowledge::{
    ChannelState, RemovalReason, RetrievalConfig, Scope, SearchTrace, TraceChannel,
};
use ma3_core::model::SpaceKind;
use serde::Deserialize;

use crate::middleware::AuthContext;
use crate::pages::base::{PageBase, format_time};

use super::require_admin_page;

#[derive(Debug, Deserialize, Default)]
pub struct LabQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub case: Option<String>,
    #[serde(default)]
    pub replay: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub tags: Option<String>,
    #[serde(default)]
    pub target_product: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub expected: Option<String>,
    #[serde(default)]
    pub report: Option<String>,
    #[serde(default)]
    pub baseline: Option<String>,
    #[serde(default)]
    pub issue: Option<String>,
    #[serde(default)]
    pub feedback: Option<String>,
}

#[derive(Debug, Clone)]
struct SpaceOption {
    value: String,
    label: String,
}

#[derive(Debug, Clone)]
struct OptionView {
    value: String,
    label: String,
}

#[derive(Debug, Clone)]
struct ExplanationView {
    vector: String,
    keyword: String,
    identifier: bool,
    rrf: String,
    label: String,
    weighted_up: String,
    weighted_down: String,
    q_vote: String,
    q_author: String,
    q_private: String,
    final_score: String,
    superseded: bool,
}

#[derive(Debug, Clone)]
struct HitView {
    id: String,
    title: String,
    author: String,
    space: String,
    status: String,
    published: String,
    explanation: ExplanationView,
    get_hint: i64,
    confirm_hint: i64,
    refute_hint: i64,
    labelable: bool,
    saved_relevance: String,
}

#[derive(Debug, Clone)]
struct ChannelCandidateView {
    id: String,
    title: String,
    space: String,
    status: String,
    score: String,
    decision_key: &'static str,
    tokens: String,
}

#[derive(Debug, Clone)]
struct ChannelView {
    title_key: &'static str,
    state_key: &'static str,
    threshold: String,
    returned: usize,
    admitted: usize,
    limit: usize,
    candidates: Vec<ChannelCandidateView>,
}

#[derive(Debug, Clone)]
struct RankedView {
    id: String,
    title: String,
    space: String,
    status: String,
    rrf: String,
    final_score: String,
    decision_key: &'static str,
}

#[derive(Debug, Clone, Default)]
struct ExpectedCheckView {
    label_key: &'static str,
    value_key: &'static str,
    ok: bool,
}

#[derive(Debug, Clone, Default)]
struct ExpectedView {
    record_id: String,
    title: String,
    space: String,
    status: String,
    outcome_key: &'static str,
    rank: String,
    checks: Vec<ExpectedCheckView>,
    channel_checks: Vec<ExpectedCheckView>,
    identifier_tokens: String,
}

#[derive(Debug, Clone)]
struct PendingView {
    query: String,
    count: i64,
    zero: i64,
    href: String,
}

#[derive(Debug, Clone)]
struct RecentView {
    query: String,
    href: String,
}

#[derive(Debug, Clone)]
struct LabelPageView {
    id: String,
    record_id: String,
    title: String,
    relevance: i32,
    reason: String,
    stale: bool,
    available: bool,
    updated: String,
}

#[derive(Debug, Clone)]
struct CasePageView {
    id: String,
    query: String,
    intent: String,
    intent_label: String,
    category: String,
    category_label: String,
    expectation: String,
    expectation_label: String,
    critical: bool,
    tags: String,
    target_product: String,
    limit: u32,
    note: String,
    needs_review: bool,
    review_reason_key: String,
    created_by: String,
    updated: String,
    labels: Vec<LabelPageView>,
}

impl CasePageView {
    fn empty() -> Self {
        Self {
            id: String::new(),
            query: String::new(),
            intent: "unknown".to_owned(),
            intent_label: String::new(),
            category: "unknown".to_owned(),
            category_label: String::new(),
            expectation: "unreviewed".to_owned(),
            expectation_label: String::new(),
            critical: false,
            tags: String::new(),
            target_product: String::new(),
            limit: 20,
            note: String::new(),
            needs_review: false,
            review_reason_key: String::new(),
            created_by: String::new(),
            updated: String::new(),
            labels: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct LabelDraft {
    case_id: String,
    record: String,
    relevance: String,
    reason: String,
}

#[derive(Debug, Clone, Default)]
struct RetrievalView {
    vector_enabled: bool,
    trigram_enabled: bool,
    identifier_enabled: bool,
    vector_floor: String,
    vector_relative: String,
    trigram_floor: String,
    trigram_relative: String,
}

fn retrieval_view(config: RetrievalConfig) -> RetrievalView {
    RetrievalView {
        vector_enabled: config.vector_enabled,
        trigram_enabled: config.trigram_enabled,
        identifier_enabled: config.identifier_enabled,
        vector_floor: number(config.vector_floor),
        vector_relative: number(config.vector_relative),
        trigram_floor: number(config.trigram_floor),
        trigram_relative: number(config.trigram_relative),
    }
}

#[derive(Debug, Clone)]
struct RankChangeView {
    record_id: String,
    title: String,
    before: String,
    after: String,
}

#[derive(Debug, Clone)]
struct ChannelCompareView {
    title_key: &'static str,
    before_state: &'static str,
    after_state: &'static str,
    before_threshold: String,
    after_threshold: String,
    before_returned: usize,
    after_returned: usize,
    before_admitted: usize,
    after_admitted: usize,
    newly_admitted: String,
    no_longer_admitted: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
struct SingleComparisonView {
    before: RetrievalView,
    after: RetrievalView,
    entered: Vec<RankChangeView>,
    exited: Vec<RankChangeView>,
    moved: Vec<RankChangeView>,
    channels: Vec<ChannelCompareView>,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct MetricDeltaView {
    metric: &'static str,
    before: String,
    after: String,
    delta: String,
    higher_is_better: bool,
}

#[derive(Debug, Clone)]
struct QueryChangeView {
    case_id: String,
    query: String,
    ndcg: String,
    hit: String,
    no_match: String,
    entered: String,
    exited: String,
    moved: String,
    status_key: &'static str,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct RegressionView {
    metric: &'static str,
    before: String,
    after: String,
    higher_is_better: bool,
}

#[derive(Debug, Clone, Default)]
struct ReportComparisonView {
    valid: bool,
    invalid_reasons: Vec<String>,
    expected_differences: Vec<String>,
    metrics: Vec<MetricDeltaView>,
    queries: Vec<QueryChangeView>,
    regressions: Vec<RegressionView>,
    current_id: String,
    baseline_id: String,
}

#[derive(Debug, Clone)]
struct ReportHistoryView {
    id: String,
    created: String,
    role: String,
    code: String,
    stable: bool,
    complete: bool,
    degraded: bool,
    ndcg: String,
    hit: String,
    detail_href: String,
    compare_href: String,
}

#[derive(Debug, Clone)]
struct ReportCaseView {
    case_id: String,
    query: String,
    expectation_label: String,
    critical: bool,
    ndcg: String,
    hit: String,
    coverage: String,
    no_match: String,
    results: String,
}

#[derive(Debug, Clone, Default)]
struct ReportDetailView {
    id: String,
    created: String,
    role: String,
    code: String,
    embedder: String,
    retrieval: RetrievalView,
    dataset_fingerprint: String,
    corpus_fingerprint: String,
    stable: bool,
    complete: bool,
    degraded: bool,
    ndcg: String,
    hit: String,
    coverage: String,
    no_match_false_rate: String,
    positive_cases: usize,
    no_match_cases: usize,
    pending_cases: usize,
    needs_review_cases: usize,
    cases: Vec<ReportCaseView>,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct IssueCaseView {
    id: String,
    query: String,
    expectation_label: String,
    critical: bool,
    needs_review: bool,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct IssuePageView {
    id: String,
    category: String,
    category_label: String,
    status: String,
    status_label: String,
    title: String,
    diagnosis: String,
    change_reference: String,
    verification_report_id: String,
    replacement_record_id: String,
    verification_evidence: String,
    feedback_id: String,
    source: String,
    created: String,
    updated: String,
    cases: Vec<IssueCaseView>,
    edit_href: String,
}

#[derive(Debug, Clone, Default)]
struct IssueDraft {
    id: String,
    source: String,
    category: String,
    status: String,
    title: String,
    diagnosis: String,
    case_ids: String,
    change_reference: String,
    verification_report_id: String,
    replacement_record_id: String,
    verification_evidence: String,
    feedback_id: String,
}

impl IssueDraft {
    fn edit(issue: &IssueView) -> Self {
        Self {
            id: issue.row.id.clone(),
            source: issue.row.source.clone(),
            category: issue.row.category.clone(),
            status: issue.row.status.clone(),
            title: issue.row.title.clone(),
            diagnosis: issue.row.diagnosis.clone(),
            case_ids: issue
                .cases
                .iter()
                .map(|case| case.id.clone())
                .collect::<Vec<_>>()
                .join(", "),
            change_reference: issue.row.change_reference.clone(),
            verification_report_id: issue.row.verification_report_id.clone().unwrap_or_default(),
            replacement_record_id: issue.row.replacement_record_id.clone().unwrap_or_default(),
            verification_evidence: issue.row.verification_evidence.clone(),
            feedback_id: issue.row.feedback_id.clone().unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct RenderOptions {
    report: Option<String>,
    baseline: Option<String>,
    issue: Option<String>,
    feedback: Option<String>,
    candidate: Option<RetrievalConfig>,
    single_comparison: Option<QueryComparison>,
    issue_draft: Option<IssueDraft>,
    notice: String,
}

#[derive(Debug, Clone, Default)]
struct EvalSummaryView {
    positive_cases: usize,
    no_match_cases: usize,
    pending_cases: usize,
    needs_review_cases: usize,
    mean_ndcg: String,
    hit_rate: String,
    coverage: String,
    no_match_false_rate: String,
}

#[derive(Debug, Clone)]
struct EvalCaseView {
    query: String,
    case_id: String,
    expectation_label: String,
    critical: bool,
    ndcg: String,
    hit: String,
    coverage: String,
    no_match_failure: String,
    results: String,
}

#[derive(Template)]
#[template(path = "admin_search_lab.html")]
struct SearchLabPage {
    base: PageBase,
    query: String,
    scope: String,
    scope_label: String,
    spaces: Vec<SpaceOption>,
    tags: String,
    target_product: String,
    limit: u32,
    expected: String,
    hits: Vec<HitView>,
    has_result: bool,
    has_trace: bool,
    trace_final_count: usize,
    channels: Vec<ChannelView>,
    excluded: Vec<RankedView>,
    has_expected: bool,
    expected_view: ExpectedView,
    labeling_enabled: bool,
    embedding_notice_key: &'static str,
    empty_key: &'static str,
    has_current_case: bool,
    current_case: CasePageView,
    cases: Vec<CasePageView>,
    recent: Vec<RecentView>,
    has_evaluation: bool,
    evaluation: EvalSummaryView,
    evaluation_cases: Vec<EvalCaseView>,
    pending: Vec<PendingView>,
    intents: Vec<OptionView>,
    categories: Vec<OptionView>,
    expectations: Vec<OptionView>,
    relevances: Vec<OptionView>,
    draft_label: LabelDraft,
    current_retrieval: RetrievalView,
    candidate_retrieval: RetrievalView,
    has_single_comparison: bool,
    single_comparison: SingleComparisonView,
    experiment_notice: String,
    reports: Vec<ReportHistoryView>,
    has_report_detail: bool,
    report_detail: ReportDetailView,
    has_report_comparison: bool,
    report_comparison: ReportComparisonView,
    issues: Vec<IssuePageView>,
    issue_draft: IssueDraft,
    issue_categories: Vec<OptionView>,
    issue_statuses: Vec<OptionView>,
    error: String,
}

fn number(value: f64) -> String {
    format!("{value:.4}")
}

fn optional_number(value: Option<f64>) -> String {
    value.map(number).unwrap_or_default()
}

fn optional_metric(value: Option<f64>) -> String {
    value
        .map(|value| format!("{:.3}", value))
        .unwrap_or_else(|| "—".to_owned())
}

fn optional_bool(value: Option<bool>, yes: &str, no: &str) -> String {
    match value {
        Some(true) => yes.to_owned(),
        Some(false) => no.to_owned(),
        None => "—".to_owned(),
    }
}

fn encode_query(query: &str) -> String {
    url::form_urlencoded::byte_serialize(query.as_bytes()).collect()
}

fn scope_value(raw: Option<&str>) -> String {
    match raw.unwrap_or("commons") {
        "commons" => "commons".to_owned(),
        "private" => "private".to_owned(),
        "all" => "all".to_owned(),
        other if other.starts_with("space:") => other.to_owned(),
        _ => "commons".to_owned(),
    }
}

fn parse_tags(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn parse_scope(raw: Option<&str>) -> Scope {
    match raw {
        Some("commons") => Scope::Commons,
        Some("private") => Scope::Private,
        // Missing or unknown scope is never treated as Commons: a write route
        // must carry explicit Commons context or be rejected.
        _ => Scope::All,
    }
}

fn lab_params(
    query: &str,
    scope: &str,
    tags: &[String],
    target_product: Option<&str>,
    limit: u32,
) -> SearchLabParams {
    let (scope, space) = if let Some(handle) = scope.strip_prefix("space:") {
        (Scope::All, Some(handle.to_owned()))
    } else {
        let scope = match scope {
            "commons" => Scope::Commons,
            "private" => Scope::Private,
            _ => Scope::All,
        };
        (scope, None)
    };
    SearchLabParams {
        query: query.to_owned(),
        scope,
        space,
        tags: tags.to_vec(),
        target_product: target_product
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
        limit: limit.clamp(1, 20),
    }
}

fn scope_label(base: &PageBase, scope: &str, spaces: &[SpaceOption]) -> String {
    if let Some(handle) = scope.strip_prefix("space:") {
        return spaces
            .iter()
            .find(|space| space.value == format!("space:{handle}"))
            .map(|space| space.label.clone())
            .unwrap_or_else(|| handle.to_owned());
    }
    match scope {
        "commons" => base.t.t("admin.lab_scope_commons"),
        "private" => base.t.t("admin.lab_scope_private"),
        _ => base.t.t("admin.lab_scope_all"),
    }
}

fn empty_key(scope: &str) -> &'static str {
    match scope {
        "commons" => "admin.lab_empty_commons",
        "private" => "admin.lab_empty_private",
        other if other.starts_with("space:") => "admin.lab_empty_private",
        _ => "admin.lab_empty_all",
    }
}

fn channel_title_key(channel: TraceChannel) -> &'static str {
    match channel {
        TraceChannel::Vector => "admin.lab_channel_vector",
        TraceChannel::Trigram => "admin.lab_channel_trigram",
        TraceChannel::Identifier => "admin.lab_channel_identifier",
    }
}

fn channel_state_key(state: ChannelState) -> &'static str {
    match state {
        ChannelState::Available => "admin.lab_state_available",
        ChannelState::Unconfigured => "admin.lab_state_unconfigured",
        ChannelState::Timeout => "admin.lab_state_timeout",
        ChannelState::Error => "admin.lab_state_error",
        ChannelState::Disabled => "admin.lab_state_disabled",
    }
}

fn embedding_notice_key(trace: Option<&SearchTrace>) -> &'static str {
    let Some(channel) = trace.and_then(|trace| {
        trace
            .channels
            .iter()
            .find(|channel| channel.channel == TraceChannel::Vector)
    }) else {
        return "admin.lab_embedding_unconfigured";
    };
    match channel.state {
        ChannelState::Unconfigured => "admin.lab_embedding_unconfigured",
        ChannelState::Timeout => "admin.lab_embedding_timeout",
        ChannelState::Error => "admin.lab_embedding_error",
        ChannelState::Available | ChannelState::Disabled => "",
    }
}

fn channel_views(trace: Option<&SearchTrace>) -> Vec<ChannelView> {
    let Some(trace) = trace else {
        return Vec::new();
    };
    trace
        .channels
        .iter()
        .map(|channel| ChannelView {
            title_key: channel_title_key(channel.channel),
            state_key: channel_state_key(channel.state),
            threshold: optional_number(channel.threshold),
            returned: channel.returned,
            admitted: channel.admitted,
            limit: channel.limit,
            candidates: channel
                .candidates
                .iter()
                .map(|candidate| ChannelCandidateView {
                    id: candidate.record_id.clone(),
                    title: candidate.title.clone(),
                    space: candidate.space.clone(),
                    status: candidate.status.clone(),
                    score: optional_number(candidate.score),
                    decision_key: if candidate.admitted {
                        "admin.lab_decision_admitted"
                    } else {
                        "admin.lab_decision_below_threshold"
                    },
                    tokens: candidate.tokens.join(", "),
                })
                .collect(),
        })
        .collect()
}

fn excluded_views(trace: Option<&SearchTrace>) -> Vec<RankedView> {
    let Some(trace) = trace else {
        return Vec::new();
    };
    trace
        .ranked
        .iter()
        .filter(|candidate| candidate.removal.is_some())
        .map(|candidate| RankedView {
            id: candidate.record_id.clone(),
            title: candidate.title.clone(),
            space: candidate.space.clone(),
            status: candidate.status.clone(),
            rrf: number(candidate.rrf),
            final_score: number(candidate.final_score),
            decision_key: match candidate.removal {
                Some(RemovalReason::ClearlyWrong) => "admin.lab_decision_clearly_wrong",
                Some(RemovalReason::BeyondLimit) => "admin.lab_decision_beyond_limit",
                None => "admin.lab_decision_included",
            },
        })
        .collect()
}

fn channel_check(label: &'static str, value: ExpectedChannel) -> ExpectedCheckView {
    let value_key = match value {
        ExpectedChannel::Unconfigured => "admin.lab_expected_channel_unconfigured",
        ExpectedChannel::Disabled => "admin.lab_expected_channel_disabled",
        ExpectedChannel::Timeout => "admin.lab_expected_channel_timeout",
        ExpectedChannel::Error => "admin.lab_expected_channel_error",
        ExpectedChannel::NotReturned => "admin.lab_expected_channel_not_returned",
        ExpectedChannel::BelowThreshold => "admin.lab_expected_channel_below_threshold",
        ExpectedChannel::CandidateLimit => "admin.lab_expected_channel_candidate_limit",
        ExpectedChannel::NoTokenMatch => "admin.lab_expected_channel_no_token",
        ExpectedChannel::Admitted => "admin.lab_expected_channel_admitted",
    };
    ExpectedCheckView {
        label_key: label,
        value_key,
        ok: value == ExpectedChannel::Admitted,
    }
}

fn expected_view(inspection: admin::ExpectedRecordInspection) -> ExpectedView {
    let outcome_key = match inspection.outcome {
        ExpectedOutcome::Included => "admin.lab_expected_outcome_included",
        ExpectedOutcome::OutsideScope => "admin.lab_expected_outcome_outside_scope",
        ExpectedOutcome::TagMismatch => "admin.lab_expected_outcome_tag",
        ExpectedOutcome::ProductMismatch => "admin.lab_expected_outcome_product",
        ExpectedOutcome::StatusExcluded => "admin.lab_expected_outcome_status",
        ExpectedOutcome::MissingEmbedding => "admin.lab_expected_outcome_missing_embedding",
        ExpectedOutcome::ThresholdMiss => "admin.lab_expected_outcome_threshold",
        ExpectedOutcome::CandidateLimitMiss => "admin.lab_expected_outcome_candidate_limit",
        ExpectedOutcome::NoTokenMatch => "admin.lab_expected_outcome_no_token",
        ExpectedOutcome::Uncertain => "admin.lab_expected_outcome_uncertain",
        ExpectedOutcome::TopNMiss => "admin.lab_expected_outcome_top_n",
        ExpectedOutcome::Degraded => "admin.lab_expected_outcome_degraded",
        ExpectedOutcome::ClearlyWrong => "admin.lab_expected_outcome_clearly_wrong",
        ExpectedOutcome::BeyondLimit => "admin.lab_expected_outcome_beyond_limit",
    };
    let checks = vec![
        ExpectedCheckView {
            label_key: "admin.lab_expected_scope",
            value_key: if inspection.in_scope {
                "admin.lab_expected_in_scope"
            } else {
                "admin.lab_expected_out_scope"
            },
            ok: inspection.in_scope,
        },
        ExpectedCheckView {
            label_key: "admin.lab_expected_tags",
            value_key: if inspection.tag_match {
                "admin.lab_expected_tags_ok"
            } else {
                "admin.lab_expected_tags_mismatch"
            },
            ok: inspection.tag_match,
        },
        ExpectedCheckView {
            label_key: "admin.lab_expected_product",
            value_key: if inspection.target_match {
                "admin.lab_expected_product_ok"
            } else {
                "admin.lab_expected_product_mismatch"
            },
            ok: inspection.target_match,
        },
        ExpectedCheckView {
            label_key: "admin.lab_expected_status",
            value_key: if inspection.status_searchable {
                "admin.lab_expected_status_ok"
            } else {
                "admin.lab_expected_status_excluded"
            },
            ok: inspection.status_searchable,
        },
        ExpectedCheckView {
            label_key: "admin.lab_expected_embedding",
            value_key: if inspection.has_embedding {
                "admin.lab_expected_embedding_ok"
            } else {
                "admin.lab_expected_embedding_missing"
            },
            ok: inspection.has_embedding,
        },
    ];
    let channel_checks = vec![
        channel_check("admin.lab_channel_vector", inspection.vector),
        channel_check("admin.lab_channel_trigram", inspection.trigram),
        channel_check("admin.lab_channel_identifier", inspection.identifier),
    ];
    ExpectedView {
        record_id: inspection.record_id,
        title: inspection.title,
        space: inspection.space,
        status: inspection.status,
        outcome_key,
        rank: inspection
            .rank
            .map(|rank| rank.to_string())
            .unwrap_or_default(),
        checks,
        channel_checks,
        identifier_tokens: inspection.identifier_tokens.join(", "),
    }
}

fn hit_view(
    item: admin::SearchLabHit,
    labeling_enabled: bool,
    saved: &HashMap<String, i32>,
) -> HitView {
    let ranking = item.explanation;
    let labelable = labeling_enabled && item.space_kind == "commons" && item.status == "published";
    let saved_relevance = saved
        .get(&item.id)
        .map(|value| value.to_string())
        .unwrap_or_default();
    HitView {
        id: item.id,
        title: item.title,
        author: item.author,
        space: item.space,
        status: item.status,
        published: format_time(item.published_at, ""),
        get_hint: item.signals.get,
        confirm_hint: item.signals.confirm,
        refute_hint: item.signals.refute,
        labelable,
        saved_relevance,
        explanation: ExplanationView {
            vector: optional_number(ranking.vector_score),
            keyword: optional_number(ranking.keyword_score),
            identifier: ranking.identifier_match,
            rrf: number(ranking.rrf),
            label: ranking.label,
            weighted_up: number(ranking.weighted_up),
            weighted_down: number(ranking.weighted_down),
            q_vote: number(ranking.q_vote),
            q_author: number(ranking.q_author),
            q_private: number(ranking.q_private),
            final_score: number(ranking.final_score),
            superseded: ranking.superseded,
        },
    }
}

fn case_page(base: &PageBase, case: CaseView) -> CasePageView {
    let labels = case
        .labels
        .into_iter()
        .map(|label| {
            let available = label.record_id.is_some();
            LabelPageView {
                id: label.id,
                record_id: label.record_id.unwrap_or_default(),
                title: label
                    .title
                    .unwrap_or_else(|| base.t.t("admin.lab_unavailable_record")),
                relevance: label.relevance,
                reason: label.reason,
                stale: label.stale,
                available,
                updated: format_time(Some(label.updated_at), ""),
            }
        })
        .collect();
    CasePageView {
        id: case.id,
        query: case.query,
        intent_label: base.t.t(&format!("admin.lab_intent_{}", case.intent)),
        intent: case.intent,
        category_label: base.t.t(&format!("admin.lab_category_{}", case.category)),
        category: case.category,
        expectation_label: base
            .t
            .t(&format!("admin.lab_expectation_{}", case.expectation)),
        expectation: case.expectation,
        critical: case.critical,
        tags: case.tags.join(", "),
        target_product: case.target_product.unwrap_or_default(),
        limit: case.limit,
        note: case.note,
        needs_review: case.needs_review,
        review_reason_key: if case.review_reason.is_empty() {
            String::new()
        } else {
            format!("admin.lab_review_{}", case.review_reason)
        },
        created_by: case.created_by,
        updated: format_time(Some(case.updated_at), ""),
        labels,
    }
}

fn options(base: &PageBase, prefix: &str, values: &[&str]) -> Vec<OptionView> {
    values
        .iter()
        .map(|value| OptionView {
            value: (*value).to_owned(),
            label: base.t.t(&format!("{prefix}_{value}")),
        })
        .collect()
}

fn evaluation_views(report: &EvalReport, base: &PageBase) -> (EvalSummaryView, Vec<EvalCaseView>) {
    let evaluation = EvalSummaryView {
        positive_cases: report.positive_cases,
        no_match_cases: report.no_match_cases,
        pending_cases: report.pending_cases,
        needs_review_cases: report.needs_review_cases,
        mean_ndcg: optional_metric(report.mean_ndcg5),
        hit_rate: optional_metric(report.hit_rate),
        coverage: optional_metric(report.top5_coverage),
        no_match_false_rate: optional_metric(report.no_match_false_return_rate),
    };
    let cases = report
        .queries
        .iter()
        .map(|row| EvalCaseView {
            query: row.query.clone(),
            case_id: row.case_id.clone(),
            expectation_label: base
                .t
                .t(&format!("admin.lab_expectation_{}", row.expectation)),
            critical: row.critical,
            ndcg: optional_metric(row.ndcg5),
            hit: optional_bool(
                row.hit,
                &base.t.t("admin.lab_eval_yes"),
                &base.t.t("admin.lab_eval_no"),
            ),
            coverage: optional_metric(row.coverage),
            no_match_failure: optional_bool(
                row.no_match_false_return,
                &base.t.t("admin.lab_eval_failed"),
                &base.t.t("admin.lab_eval_passed"),
            ),
            results: row
                .results
                .iter()
                .map(|result| {
                    format!(
                        "#{} {}{}",
                        result.rank,
                        result.record_id,
                        result
                            .relevance
                            .map(|value| format!("={value}"))
                            .unwrap_or_else(|| "=?".to_owned())
                    )
                })
                .collect::<Vec<_>>()
                .join(", "),
        })
        .collect();
    (evaluation, cases)
}

fn rank_change_view(change: QueryRankChange) -> RankChangeView {
    RankChangeView {
        record_id: change.record_id,
        title: change.title,
        before: change
            .before_rank
            .map(|rank| rank.to_string())
            .unwrap_or_else(|| "—".to_owned()),
        after: change
            .after_rank
            .map(|rank| rank.to_string())
            .unwrap_or_else(|| "—".to_owned()),
    }
}

fn channel_compare_view(channel: ChannelComparison) -> ChannelCompareView {
    ChannelCompareView {
        title_key: channel_title_key(channel.channel),
        before_state: channel_state_key(channel.before_state),
        after_state: channel_state_key(channel.after_state),
        before_threshold: optional_number(channel.before_threshold),
        after_threshold: optional_number(channel.after_threshold),
        before_returned: channel.before_returned,
        after_returned: channel.after_returned,
        before_admitted: channel.before_admitted,
        after_admitted: channel.after_admitted,
        newly_admitted: channel.newly_admitted.join(", "),
        no_longer_admitted: channel.no_longer_admitted.join(", "),
    }
}

fn single_comparison_view(comparison: QueryComparison) -> SingleComparisonView {
    SingleComparisonView {
        before: retrieval_view(comparison.before),
        after: retrieval_view(comparison.after),
        entered: comparison
            .entered
            .into_iter()
            .map(rank_change_view)
            .collect(),
        exited: comparison
            .exited
            .into_iter()
            .map(rank_change_view)
            .collect(),
        moved: comparison.moved.into_iter().map(rank_change_view).collect(),
        channels: comparison
            .channels
            .into_iter()
            .map(channel_compare_view)
            .collect(),
    }
}

fn metric_delta_view(metric: MetricDelta) -> MetricDeltaView {
    let delta = match (metric.current, metric.baseline) {
        (Some(current), Some(baseline)) => format!("{:+.4}", current - baseline),
        _ => "—".to_owned(),
    };
    MetricDeltaView {
        metric: metric.metric,
        before: optional_metric(metric.baseline),
        after: optional_metric(metric.current),
        delta,
        higher_is_better: metric.higher_is_better,
    }
}

fn comparison_record(id: &str, public_ids: &HashSet<String>) -> String {
    if public_ids.contains(id) {
        id.to_owned()
    } else {
        "unavailable".to_owned()
    }
}

fn query_change_view(change: QueryChange, public_ids: &HashSet<String>) -> QueryChangeView {
    let status_key = if change.regressed {
        "admin.lab_compare_regressed"
    } else if change.improved {
        "admin.lab_compare_improved"
    } else {
        "admin.lab_compare_unchanged"
    };
    QueryChangeView {
        case_id: change.case_id,
        query: change.query,
        ndcg: match change.ndcg5_delta {
            Some(delta) => format!("{:+.4}", delta),
            None => "—".to_owned(),
        },
        hit: optional_bool(change.after_hit, "yes", "no"),
        no_match: optional_bool(change.after_no_match_false_return, "false-return", "clean"),
        entered: change
            .entered
            .iter()
            .map(|(id, rank)| format!("#{rank} {}", comparison_record(id, public_ids)))
            .collect::<Vec<_>>()
            .join(", "),
        exited: change
            .exited
            .iter()
            .map(|(id, rank)| format!("#{rank} {}", comparison_record(id, public_ids)))
            .collect::<Vec<_>>()
            .join(", "),
        moved: change
            .moved
            .iter()
            .map(|(id, delta)| format!("{} {delta:+}", comparison_record(id, public_ids)))
            .collect::<Vec<_>>()
            .join(", "),
        status_key,
    }
}

fn regression_view(regression: Regression) -> RegressionView {
    RegressionView {
        metric: regression.metric,
        before: optional_metric(regression.baseline),
        after: optional_metric(regression.current),
        higher_is_better: regression.higher_is_better,
    }
}

fn report_comparison_view(
    comparison: EvalComparison,
    current_id: &str,
    baseline_id: &str,
    public_ids: &HashSet<String>,
) -> ReportComparisonView {
    ReportComparisonView {
        valid: comparison.valid,
        invalid_reasons: comparison.invalid_reasons,
        expected_differences: comparison.expected_differences,
        metrics: comparison
            .metrics
            .into_iter()
            .map(metric_delta_view)
            .collect(),
        queries: comparison
            .queries
            .into_iter()
            .map(|change| query_change_view(change, public_ids))
            .collect(),
        regressions: comparison
            .regressions
            .into_iter()
            .map(regression_view)
            .collect(),
        current_id: current_id.to_owned(),
        baseline_id: baseline_id.to_owned(),
    }
}

fn report_case_view(
    base: &PageBase,
    score: &EvalQueryScore,
    public_ids: &HashSet<String>,
) -> ReportCaseView {
    ReportCaseView {
        case_id: score.case_id.clone(),
        query: score.query.clone(),
        expectation_label: base
            .t
            .t(&format!("admin.lab_expectation_{}", score.expectation)),
        critical: score.critical,
        ndcg: optional_metric(score.ndcg5),
        hit: optional_bool(
            score.hit,
            &base.t.t("admin.lab_eval_yes"),
            &base.t.t("admin.lab_eval_no"),
        ),
        coverage: optional_metric(score.coverage),
        no_match: optional_bool(
            score.no_match_false_return,
            &base.t.t("admin.lab_eval_failed"),
            &base.t.t("admin.lab_eval_passed"),
        ),
        results: score
            .results
            .iter()
            .map(|result| {
                let record = if public_ids.contains(&result.record_id) {
                    result.record_id.clone()
                } else {
                    base.t.t("admin.lab_unavailable_record")
                };
                format!(
                    "#{} {}{}",
                    result.rank,
                    record,
                    result
                        .relevance
                        .map(|value| format!("={value}"))
                        .unwrap_or_else(|| "=?".to_owned())
                )
            })
            .collect::<Vec<_>>()
            .join(", "),
    }
}

fn report_detail_view(
    base: &PageBase,
    row: &admin::ReportRow,
    run: &EvalRunReport,
    public_ids: &HashSet<String>,
) -> ReportDetailView {
    ReportDetailView {
        id: row.id.clone(),
        created: format_time(Some(row.created_at), ""),
        role: base.t.t(&format!("admin.lab_role_{}", row.role)),
        code: run.code_version.clone(),
        embedder: match (&run.embedder.model, run.embedder.dimensions) {
            (Some(model), Some(dimensions)) => format!("{model} ({dimensions})"),
            (Some(model), None) => model.clone(),
            _ => "—".to_owned(),
        },
        retrieval: retrieval_view(run.retrieval),
        dataset_fingerprint: run.dataset_fingerprint.clone(),
        corpus_fingerprint: run.corpus_fingerprint.clone(),
        stable: run.stable,
        complete: run.complete,
        degraded: run.degraded,
        ndcg: optional_metric(run.report.mean_ndcg5),
        hit: optional_metric(run.report.hit_rate),
        coverage: optional_metric(run.report.top5_coverage),
        no_match_false_rate: optional_metric(run.report.no_match_false_return_rate),
        positive_cases: run.report.positive_cases,
        no_match_cases: run.report.no_match_cases,
        pending_cases: run.report.pending_cases,
        needs_review_cases: run.report.needs_review_cases,
        cases: run
            .report
            .queries
            .iter()
            .map(|score| report_case_view(base, score, public_ids))
            .collect(),
    }
}

fn report_history_view(base: &PageBase, row: &admin::ReportRow) -> ReportHistoryView {
    let metric = |name: &str| {
        row.metrics
            .get(name)
            .and_then(serde_json::Value::as_f64)
            .map(|value| format!("{value:.3}"))
            .unwrap_or_else(|| "—".to_owned())
    };
    ReportHistoryView {
        id: row.id.clone(),
        created: format_time(Some(row.created_at), ""),
        role: base.t.t(&format!("admin.lab_role_{}", row.role)),
        code: row.code_version.clone(),
        stable: row.stable,
        complete: row.complete,
        degraded: row.degraded,
        ndcg: metric("mean_ndcg5"),
        hit: metric("hit_rate"),
        detail_href: format!(
            "/admin/search-lab?report={}#report-detail",
            encode_query(&row.id)
        ),
        compare_href: row
            .baseline_report_id
            .as_ref()
            .map(|baseline| {
                format!(
                    "/admin/search-lab?report={}&baseline={}#report-comparison",
                    encode_query(&row.id),
                    encode_query(baseline)
                )
            })
            .unwrap_or_default(),
    }
}

fn issue_page_view(base: &PageBase, issue: IssueView) -> IssuePageView {
    IssuePageView {
        id: issue.row.id.clone(),
        category_label: base
            .t
            .t(&format!("admin.lab_issue_category_{}", issue.row.category)),
        category: issue.row.category.clone(),
        status_label: base
            .t
            .t(&format!("admin.lab_issue_status_{}", issue.row.status)),
        status: issue.row.status.clone(),
        title: issue.row.title.clone(),
        diagnosis: issue.row.diagnosis.clone(),
        change_reference: issue.row.change_reference.clone(),
        verification_report_id: issue.row.verification_report_id.clone().unwrap_or_default(),
        replacement_record_id: issue.row.replacement_record_id.clone().unwrap_or_default(),
        verification_evidence: issue.row.verification_evidence.clone(),
        feedback_id: issue.row.feedback_id.clone().unwrap_or_default(),
        source: base.t.t(match issue.row.source.as_str() {
            "feedback" => "admin.lab_issue_source_feedback",
            "knowledge_gap" => "admin.lab_issue_source_gap",
            _ => "admin.lab_issue_source_manual",
        }),
        created: format_time(Some(issue.row.created_at), ""),
        updated: format_time(Some(issue.row.updated_at), ""),
        edit_href: format!(
            "/admin/search-lab?issue={}#issues",
            encode_query(&issue.row.id)
        ),
        cases: issue
            .cases
            .into_iter()
            .map(|case| IssueCaseView {
                id: case.id,
                query: case.query,
                expectation_label: base
                    .t
                    .t(&format!("admin.lab_expectation_{}", case.expectation)),
                critical: case.critical,
                needs_review: case.needs_review,
            })
            .collect(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn render_page(
    ctx: &AppCtx,
    actor: &ma3_app::actor::RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    query: Option<String>,
    replay: bool,
    case_param: Option<String>,
    scope: String,
    tags_raw: Option<String>,
    target_product_raw: Option<String>,
    limit: u32,
    expected_raw: Option<String>,
    run_evaluation: bool,
    draft: LabelDraft,
    mut error: String,
    render_options: RenderOptions,
) -> Response {
    let base = crate::pages::base::page_base(ctx, headers, lang, Some(actor)).await;
    let recent_queries = admin::recent_queries(ctx, actor).await.unwrap_or_default();
    let recent: Vec<RecentView> = recent_queries
        .iter()
        .map(|query| RecentView {
            href: format!(
                "/admin/search-lab?q={}&scope=commons",
                encode_query(query.as_str())
            ),
            query: query.clone(),
        })
        .collect();

    let current_retrieval = retrieval_view(RetrievalConfig::default());
    let candidate_config = render_options.candidate.unwrap_or_default();
    let candidate_retrieval = retrieval_view(candidate_config);
    let single_comparison = render_options.single_comparison.map(single_comparison_view);

    let reports: Vec<ReportHistoryView> = admin::recent_reports(ctx, actor)
        .await
        .unwrap_or_default()
        .iter()
        .map(|row| report_history_view(&base, row))
        .collect();
    let mut report_detail = None;
    let mut report_comparison = None;
    if let Some(report_id) = render_options.report.as_deref() {
        match admin::stored_report(ctx, actor, report_id).await {
            Ok(stored) => {
                let mut record_ids = Vec::new();
                for score in &stored.run.report.queries {
                    record_ids.extend(score.results.iter().map(|row| row.record_id.clone()));
                }
                let mut public_ids = admin::public_record_ids(ctx, actor, &record_ids)
                    .await
                    .unwrap_or_default();
                report_detail = Some(report_detail_view(
                    &base,
                    &stored.row,
                    &stored.run,
                    &public_ids,
                ));
                if let Some(baseline_id) = render_options.baseline.as_deref() {
                    match admin::compare_stored_reports(ctx, actor, report_id, baseline_id, 0.02)
                        .await
                    {
                        Ok(comparison) => {
                            let mut changed_ids = Vec::new();
                            for change in &comparison.queries {
                                changed_ids.extend(change.entered.iter().map(|(id, _)| id.clone()));
                                changed_ids.extend(change.exited.iter().map(|(id, _)| id.clone()));
                                changed_ids.extend(change.moved.iter().map(|(id, _)| id.clone()));
                            }
                            changed_ids.sort();
                            changed_ids.dedup();
                            let visible = admin::public_record_ids(ctx, actor, &changed_ids)
                                .await
                                .unwrap_or_default();
                            public_ids.extend(visible);
                            report_comparison = Some(report_comparison_view(
                                comparison,
                                report_id,
                                baseline_id,
                                &public_ids,
                            ));
                        }
                        Err(failure) => {
                            error = crate::pages::base::error_message(&base, &failure);
                        }
                    }
                }
            }
            Err(failure) => {
                error = crate::pages::base::error_message(&base, &failure);
            }
        }
    }
    let issues: Vec<IssuePageView> = admin::recent_issues(ctx, actor)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|issue| issue_page_view(&base, issue))
        .collect();
    let issue_draft = if let Some(draft) = render_options.issue_draft.clone() {
        draft
    } else {
        match render_options.issue.as_deref() {
            Some(issue_id) => match admin::issue_by_id(ctx, actor, issue_id).await {
                Ok(Some(issue)) => IssueDraft::edit(&issue),
                Ok(None) => {
                    error = crate::pages::base::error_message(
                        &base,
                        &ma3_app::error::AppError::NotFound,
                    );
                    IssueDraft::default()
                }
                Err(failure) => {
                    error = crate::pages::base::error_message(&base, &failure);
                    IssueDraft::default()
                }
            },
            None => IssueDraft {
                category: "scope".to_owned(),
                status: "open".to_owned(),
                source: if render_options.feedback.is_some() {
                    "feedback".to_owned()
                } else {
                    "manual".to_owned()
                },
                feedback_id: render_options.feedback.clone().unwrap_or_default(),
                ..IssueDraft::default()
            },
        }
    };

    let requested_case = if let Some(case_id) = case_param.as_deref() {
        admin::case_by_id(ctx, actor, case_id).await.unwrap_or(None)
    } else {
        None
    };
    let query = if let Some(case) = &requested_case {
        case.query.clone()
    } else if replay {
        recent
            .first()
            .map(|row| row.query.clone())
            .or(query)
            .unwrap_or_default()
    } else {
        query.unwrap_or_default()
    };

    let readable = ma3_app::spaces::readable_spaces(ctx, actor)
        .await
        .unwrap_or_default();
    let spaces: Vec<SpaceOption> = readable
        .iter()
        .filter(|space| space.ctx.kind != SpaceKind::Commons)
        .filter_map(|space| {
            let handle = space.handle.clone()?;
            let label = if space.ctx.kind == SpaceKind::Personal {
                base.t.t("admin.lab_scope_personal")
            } else {
                space.display_name.clone()
            };
            Some(SpaceOption {
                value: format!("space:{handle}"),
                label,
            })
        })
        .collect();
    let scope = if requested_case.is_some() {
        "commons".to_owned()
    } else {
        scope_value(Some(&scope))
    };
    let scope_label = scope_label(&base, &scope, &spaces);
    let tags = requested_case
        .as_ref()
        .map(|case| case.tags.clone())
        .unwrap_or_else(|| parse_tags(tags_raw.as_deref()));
    let target_product = requested_case
        .as_ref()
        .map(|case| case.target_product.clone().unwrap_or_default())
        .unwrap_or_else(|| {
            target_product_raw
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or_default()
                .to_owned()
        });
    let limit = requested_case
        .as_ref()
        .map(|case| case.limit)
        .unwrap_or_else(|| limit.clamp(1, 20));
    let expected = expected_raw.unwrap_or_default().trim().to_owned();
    let labeling_enabled = scope == "commons";

    let current_case = if requested_case.is_some() {
        requested_case
    } else if labeling_enabled && !query.trim().is_empty() {
        admin::case_for_input(
            ctx,
            actor,
            &query,
            &tags,
            (!target_product.is_empty()).then_some(target_product.as_str()),
            limit,
        )
        .await
        .unwrap_or(None)
    } else {
        None
    };
    let draft_label = if current_case
        .as_ref()
        .is_some_and(|case| case.id == draft.case_id)
    {
        draft
    } else {
        LabelDraft::default()
    };
    let saved_relevances: HashMap<String, i32> = current_case
        .as_ref()
        .map(|case| {
            case.labels
                .iter()
                .filter_map(|label| {
                    label
                        .record_id
                        .as_ref()
                        .map(|record_id| (record_id.clone(), label.relevance))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut all_cases: Vec<CasePageView> = admin::cases(ctx, actor)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|case| case_page(&base, case))
        .collect();
    if let Some(current) = &current_case {
        all_cases.retain(|case| case.id != current.id);
    }
    let current_case_view = current_case
        .as_ref()
        .map(|case| case_page(&base, case.clone()))
        .unwrap_or_else(CasePageView::empty);

    let mut hits = Vec::new();
    let mut has_result = false;
    let mut trace = None;
    let mut expected_inspection = None;
    if !query.trim().is_empty() {
        let params = lab_params(&query, &scope, &tags, Some(&target_product), limit);
        match admin::run_search(ctx, actor, params.clone()).await {
            Ok(result) => {
                has_result = true;
                trace = result.trace.clone();
                if !expected.is_empty() {
                    match admin::inspect_expected_with_result(
                        ctx, actor, &expected, &params, &result,
                    )
                    .await
                    {
                        Ok(inspection) => expected_inspection = Some(inspection),
                        Err(failure) => {
                            error = crate::pages::base::error_message(&base, &failure);
                        }
                    }
                }
                hits = result
                    .hits
                    .into_iter()
                    .map(|hit| hit_view(hit, labeling_enabled, &saved_relevances))
                    .collect();
            }
            Err(failure) => {
                error = crate::pages::base::error_message(&base, &failure);
            }
        }
    }

    let mut evaluation = EvalSummaryView::default();
    let mut evaluation_cases = Vec::new();
    let mut has_evaluation = false;
    if run_evaluation {
        match admin::evaluation(ctx, actor).await {
            Ok(report) => {
                let (summary, rows) = evaluation_views(&report, &base);
                evaluation = summary;
                evaluation_cases = rows;
                has_evaluation = true;
            }
            Err(failure) => {
                error = crate::pages::base::error_message(&base, &failure);
            }
        }
    }

    let pending = admin::knowledge_gaps(ctx, actor, 20)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|gap| PendingView {
            href: format!(
                "/admin/search-lab?q={}&scope=commons",
                encode_query(&gap.query)
            ),
            query: gap.query,
            count: gap.count,
            zero: gap.zero_result_count,
        })
        .collect();
    let channels = channel_views(trace.as_ref());
    let excluded = excluded_views(trace.as_ref());
    let has_trace = trace.is_some();
    let trace_final_count = trace.as_ref().map(|trace| trace.final_count).unwrap_or(0);
    let intents = options(&base, "admin.lab_intent", admin::CASE_INTENTS);
    let categories = options(&base, "admin.lab_category", admin::CASE_CATEGORIES);
    let expectations = options(&base, "admin.lab_expectation", admin::CASE_EXPECTATIONS);
    let issue_categories = options(&base, "admin.lab_issue_category", admin::ISSUE_CATEGORIES);
    let issue_statuses = options(&base, "admin.lab_issue_status", admin::ISSUE_STATUSES);
    let relevances = ["0", "1", "2", "3"]
        .iter()
        .map(|value| OptionView {
            value: (*value).to_owned(),
            label: format!(
                "{value} · {}",
                base.t.t(&format!("admin.lab_relevance_{value}"))
            ),
        })
        .collect();
    crate::pages::render(&SearchLabPage {
        base,
        query,
        scope: scope.clone(),
        scope_label,
        spaces,
        tags: tags.join(", "),
        target_product,
        limit,
        expected,
        hits,
        has_result,
        has_trace,
        trace_final_count,
        channels,
        excluded,
        has_expected: expected_inspection.is_some(),
        expected_view: expected_inspection.map(expected_view).unwrap_or_default(),
        labeling_enabled,
        embedding_notice_key: embedding_notice_key(trace.as_ref()),
        empty_key: empty_key(&scope),
        has_current_case: current_case.is_some(),
        current_case: current_case_view,
        cases: all_cases,
        recent,
        has_evaluation,
        evaluation,
        evaluation_cases,
        pending,
        intents,
        categories,
        expectations,
        relevances,
        draft_label,
        current_retrieval,
        candidate_retrieval,
        has_single_comparison: single_comparison.is_some(),
        single_comparison: single_comparison.unwrap_or_default(),
        experiment_notice: render_options.notice,
        reports,
        has_report_detail: report_detail.is_some(),
        report_detail: report_detail.unwrap_or_default(),
        has_report_comparison: report_comparison.is_some(),
        report_comparison: report_comparison.unwrap_or_default(),
        issues,
        issue_draft,
        issue_categories,
        issue_statuses,
        error,
    })
}

/// `GET /admin/search-lab`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LabQuery>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, query.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    render_page(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        query.q,
        query.replay.as_deref() == Some("1"),
        query.case,
        query.scope.unwrap_or_else(|| "commons".to_owned()),
        query.tags,
        query.target_product,
        query.limit.unwrap_or(10),
        query.expected,
        false,
        LabelDraft::default(),
        String::new(),
        RenderOptions {
            report: query.report,
            baseline: query.baseline,
            issue: query.issue,
            feedback: query.feedback,
            ..RenderOptions::default()
        },
    )
    .await
}

fn parse_threshold(field: &str, raw: Option<&str>, default: f64) -> AppResult<f64> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => Ok(default),
        Some(value) => value.parse::<f64>().map_err(|_| {
            AppError::Validation(vec![ma3_core::validate::FieldError::new(
                field,
                "must be a number",
            )])
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn retrieval_from_form(
    vector_enabled: bool,
    trigram_enabled: bool,
    identifier_enabled: bool,
    vector_floor: Option<&str>,
    vector_relative: Option<&str>,
    trigram_floor: Option<&str>,
    trigram_relative: Option<&str>,
) -> AppResult<RetrievalConfig> {
    let default = RetrievalConfig::default();
    let config = RetrievalConfig {
        vector_enabled,
        trigram_enabled,
        identifier_enabled,
        vector_floor: parse_threshold("vector_floor", vector_floor, default.vector_floor)?,
        vector_relative: parse_threshold(
            "vector_relative",
            vector_relative,
            default.vector_relative,
        )?,
        trigram_floor: parse_threshold("trigram_floor", trigram_floor, default.trigram_floor)?,
        trigram_relative: parse_threshold(
            "trigram_relative",
            trigram_relative,
            default.trigram_relative,
        )?,
    };
    config.validate().map_err(AppError::Validation)?;
    Ok(config)
}

#[derive(Debug, Deserialize)]
pub struct CompareForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub tags: Option<String>,
    #[serde(default)]
    pub target_product: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub vector_enabled: Option<String>,
    #[serde(default)]
    pub trigram_enabled: Option<String>,
    #[serde(default)]
    pub identifier_enabled: Option<String>,
    #[serde(default)]
    pub vector_floor: Option<String>,
    #[serde(default)]
    pub vector_relative: Option<String>,
    #[serde(default)]
    pub trigram_floor: Option<String>,
    #[serde(default)]
    pub trigram_relative: Option<String>,
}

/// `POST /admin/search-lab/compare` (transient single-query comparison).
pub async fn compare(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<CompareForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let scope = form.scope.clone().unwrap_or_else(|| "commons".to_owned());
    let tags = parse_tags(form.tags.as_deref());
    let config = retrieval_from_form(
        form.vector_enabled.as_deref() == Some("1"),
        form.trigram_enabled.as_deref() == Some("1"),
        form.identifier_enabled.as_deref() == Some("1"),
        form.vector_floor.as_deref(),
        form.vector_relative.as_deref(),
        form.trigram_floor.as_deref(),
        form.trigram_relative.as_deref(),
    );
    let params = lab_params(
        form.q.trim(),
        &scope,
        &tags,
        form.target_product.as_deref(),
        form.limit.unwrap_or(10),
    );
    let mut error = String::new();
    let mut comparison = None;
    let candidate = match config {
        Ok(config) => {
            match admin::compare_query(&ctx, &actor, params, config).await {
                Ok(result) => comparison = Some(result),
                Err(failure) => {
                    let base = crate::pages::base::page_base(
                        &ctx,
                        &headers,
                        form.lang.as_deref(),
                        Some(&actor),
                    )
                    .await;
                    error = crate::pages::base::error_message(&base, &failure);
                }
            }
            Some(config)
        }
        Err(failure) => {
            let base =
                crate::pages::base::page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor))
                    .await;
            error = crate::pages::base::error_message(&base, &failure);
            None
        }
    };
    render_page(
        &ctx,
        &actor,
        &headers,
        form.lang.as_deref(),
        Some(form.q),
        false,
        None,
        scope,
        form.tags,
        form.target_product,
        form.limit.unwrap_or(10),
        None,
        false,
        LabelDraft::default(),
        error,
        RenderOptions {
            candidate,
            single_comparison: comparison,
            ..RenderOptions::default()
        },
    )
    .await
}

#[derive(Debug, Deserialize)]
pub struct ExperimentForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub tags: Option<String>,
    #[serde(default)]
    pub target_product: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub vector_enabled: Option<String>,
    #[serde(default)]
    pub trigram_enabled: Option<String>,
    #[serde(default)]
    pub identifier_enabled: Option<String>,
    #[serde(default)]
    pub vector_floor: Option<String>,
    #[serde(default)]
    pub vector_relative: Option<String>,
    #[serde(default)]
    pub trigram_floor: Option<String>,
    #[serde(default)]
    pub trigram_relative: Option<String>,
}

/// `POST /admin/search-lab/experiment` (whole Commons comparison).
pub async fn experiment(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<ExperimentForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let config = retrieval_from_form(
        form.vector_enabled.as_deref() == Some("1"),
        form.trigram_enabled.as_deref() == Some("1"),
        form.identifier_enabled.as_deref() == Some("1"),
        form.vector_floor.as_deref(),
        form.vector_relative.as_deref(),
        form.trigram_floor.as_deref(),
        form.trigram_relative.as_deref(),
    );
    let candidate = match config {
        Ok(config) => config,
        Err(failure) => {
            let base =
                crate::pages::base::page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor))
                    .await;
            let message = crate::pages::base::error_message(&base, &failure);
            return render_page(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                form.q,
                false,
                None,
                form.scope.unwrap_or_else(|| "commons".to_owned()),
                form.tags,
                form.target_product,
                form.limit.unwrap_or(10),
                None,
                false,
                LabelDraft::default(),
                message,
                RenderOptions {
                    candidate: None,
                    ..RenderOptions::default()
                },
            )
            .await;
        }
    };
    match admin::run_commons_experiment(&ctx, &actor, candidate).await {
        Ok((baseline_id, candidate_id)) => Redirect::to(&format!(
            "/admin/search-lab?report={}&baseline={}#report-comparison",
            encode_query(&candidate_id),
            encode_query(&baseline_id)
        ))
        .into_response(),
        Err(failure) => {
            let base =
                crate::pages::base::page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor))
                    .await;
            let message = crate::pages::base::error_message(&base, &failure);
            render_page(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                form.q,
                false,
                None,
                form.scope.unwrap_or_else(|| "commons".to_owned()),
                form.tags,
                form.target_product,
                form.limit.unwrap_or(10),
                None,
                false,
                LabelDraft::default(),
                message,
                RenderOptions {
                    candidate: Some(candidate),
                    ..RenderOptions::default()
                },
            )
            .await
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct IssueForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub issue_id: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub diagnosis: Option<String>,
    #[serde(default)]
    pub case_ids: Option<String>,
    #[serde(default)]
    pub change_reference: Option<String>,
    #[serde(default)]
    pub verification_report_id: Option<String>,
    #[serde(default)]
    pub replacement_record_id: Option<String>,
    #[serde(default)]
    pub verification_evidence: Option<String>,
    #[serde(default)]
    pub feedback_id: Option<String>,
}

/// `POST /admin/search-lab/issue` (create or update a diagnostic issue).
pub async fn issue(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<IssueForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let case_ids: Vec<String> = form
        .case_ids
        .as_deref()
        .unwrap_or_default()
        .split([',', '\n'])
        .map(ToOwned::to_owned)
        .collect();
    let input = IssueInput {
        category: form.category.clone(),
        status: form.status.clone(),
        title: form.title.clone(),
        diagnosis: form.diagnosis.clone().unwrap_or_default(),
        case_ids: admin::dedupe_case_ids(&case_ids),
        change_reference: form.change_reference.clone().unwrap_or_default(),
        verification_report_id: form
            .verification_report_id
            .clone()
            .filter(|value| !value.trim().is_empty()),
        replacement_record_id: form
            .replacement_record_id
            .clone()
            .filter(|value| !value.trim().is_empty()),
        verification_evidence: form.verification_evidence.clone().unwrap_or_default(),
        feedback_id: form
            .feedback_id
            .clone()
            .filter(|value| !value.trim().is_empty()),
        source: form.source.clone().unwrap_or_else(|| "manual".to_owned()),
    };
    let issue_id = form.issue_id.clone().filter(|value| !value.is_empty());
    let result = match issue_id.as_deref() {
        Some(issue_id) => admin::update_issue(&ctx, &actor, issue_id, input).await,
        None => admin::create_issue(&ctx, &actor, input).await,
    };
    match result {
        Ok(issue) => Redirect::to(&format!(
            "/admin/search-lab?issue={}#issues",
            encode_query(&issue.row.id)
        ))
        .into_response(),
        Err(failure) => {
            let base =
                crate::pages::base::page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor))
                    .await;
            let message = crate::pages::base::error_message(&base, &failure);
            let draft = IssueDraft {
                id: issue_id.unwrap_or_default(),
                source: form.source.unwrap_or_else(|| "manual".to_owned()),
                category: form.category,
                status: form.status,
                title: form.title,
                diagnosis: form.diagnosis.unwrap_or_default(),
                case_ids: form.case_ids.unwrap_or_default(),
                change_reference: form.change_reference.unwrap_or_default(),
                verification_report_id: form.verification_report_id.unwrap_or_default(),
                replacement_record_id: form.replacement_record_id.unwrap_or_default(),
                verification_evidence: form.verification_evidence.unwrap_or_default(),
                feedback_id: form.feedback_id.unwrap_or_default(),
            };
            render_page(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                None,
                false,
                None,
                "commons".to_owned(),
                None,
                None,
                10,
                None,
                false,
                LabelDraft::default(),
                message,
                RenderOptions {
                    issue_draft: Some(draft),
                    ..RenderOptions::default()
                },
            )
            .await
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct JudgeForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub tags: Option<String>,
    #[serde(default)]
    pub target_product: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub case_id: Option<String>,
    #[serde(default)]
    pub record_id: String,
    #[serde(default)]
    pub relevance: Option<i32>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// `POST /admin/search-lab/judge` (quick per-result label).
pub async fn judge(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<JudgeForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let scope = parse_scope(form.scope.as_deref());
    let draft = LabelDraft {
        case_id: form.case_id.clone().unwrap_or_default(),
        record: form.record_id.clone(),
        relevance: form
            .relevance
            .map(|value| value.to_string())
            .unwrap_or_default(),
        reason: form.reason.clone().unwrap_or_default(),
    };
    let result = match (
        form.relevance,
        form.case_id.as_deref().filter(|id| !id.is_empty()),
    ) {
        (None, _) => Err(ma3_app::error::AppError::Validation(vec![
            ma3_core::validate::FieldError::new("relevance", "pick a grade before saving"),
        ])),
        (Some(relevance), Some(case_id)) => admin::save_label(
            &ctx,
            &actor,
            scope,
            case_id,
            &form.record_id,
            relevance,
            form.reason.as_deref().unwrap_or(""),
        )
        .await
        .map(|_| case_id.to_owned()),
        (Some(relevance), None) => {
            let tags = parse_tags(form.tags.as_deref());
            admin::save_judgment_for_input(
                &ctx,
                &actor,
                scope,
                &form.query,
                &tags,
                form.target_product.as_deref(),
                form.limit.unwrap_or(20),
                &form.record_id,
                relevance,
                form.reason.as_deref().unwrap_or(""),
            )
            .await
        }
    };
    match result {
        Ok(case_id) => Redirect::to(&format!(
            "/admin/search-lab?case={}",
            encode_query(&case_id)
        ))
        .into_response(),
        Err(error) => {
            let message = crate::pages::base::error_message(
                &crate::pages::base::page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor))
                    .await,
                &error,
            );
            render_page(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                Some(form.query),
                false,
                form.case_id.clone(),
                form.scope.unwrap_or_else(|| "commons".to_owned()),
                form.tags,
                form.target_product,
                form.limit.unwrap_or(10),
                None,
                false,
                draft,
                message,
                RenderOptions::default(),
            )
            .await
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct CaseForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub tags: Option<String>,
    #[serde(default)]
    pub target_product: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub intent: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub expectation: String,
    #[serde(default)]
    pub critical: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST /admin/search-lab/case` (explicit save/update from a Commons query).
pub async fn save_case(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<CaseForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let scope = parse_scope(form.scope.as_deref());
    let tags = parse_tags(form.tags.as_deref());
    let result = admin::save_case(
        &ctx,
        &actor,
        CaseInput {
            query: form.query.clone(),
            scope,
            tags: tags.clone(),
            target_product: form.target_product.clone(),
            limit: form.limit.unwrap_or(20),
            intent: form.intent.clone(),
            category: form.category.clone(),
            expectation: form.expectation.clone(),
            critical: form.critical.is_some(),
            note: form.note.clone().unwrap_or_default(),
        },
    )
    .await;
    match result {
        Ok(case) => Redirect::to(&format!(
            "/admin/search-lab?case={}",
            encode_query(&case.id)
        ))
        .into_response(),
        Err(error) => {
            let message = crate::pages::base::error_message(
                &crate::pages::base::page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor))
                    .await,
                &error,
            );
            render_page(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                Some(form.query),
                false,
                None,
                form.scope.unwrap_or_else(|| "commons".to_owned()),
                form.tags,
                form.target_product,
                form.limit.unwrap_or(10),
                None,
                false,
                LabelDraft::default(),
                message,
                RenderOptions::default(),
            )
            .await
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct LabelForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub case_id: String,
    #[serde(default)]
    pub record: String,
    #[serde(default)]
    pub relevance: Option<i32>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// `POST /admin/search-lab/label` (manual expected record).
pub async fn save_label(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<LabelForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let scope = parse_scope(form.scope.as_deref());
    let planned_relevance = form.relevance;
    let result = match planned_relevance {
        None => Err(ma3_app::error::AppError::Validation(vec![
            ma3_core::validate::FieldError::new("relevance", "pick a grade before saving"),
        ])),
        Some(relevance) => admin::save_label(
            &ctx,
            &actor,
            scope,
            &form.case_id,
            &form.record,
            relevance,
            form.reason.as_deref().unwrap_or(""),
        )
        .await
        .map(|_| ()),
    };
    match result {
        Ok(()) => Redirect::to(&format!(
            "/admin/search-lab?case={}",
            encode_query(&form.case_id)
        ))
        .into_response(),
        Err(error) => {
            let message = crate::pages::base::error_message(
                &crate::pages::base::page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor))
                    .await,
                &error,
            );
            render_page(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                form.q,
                false,
                (!form.case_id.is_empty()).then(|| form.case_id.clone()),
                form.scope.unwrap_or_else(|| "commons".to_owned()),
                None,
                None,
                20,
                None,
                false,
                LabelDraft {
                    case_id: form.case_id.clone(),
                    record: form.record.clone(),
                    relevance: planned_relevance
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                    reason: form.reason.clone().unwrap_or_default(),
                },
                message,
                RenderOptions::default(),
            )
            .await
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct DeleteLabelForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub case_id: Option<String>,
    #[serde(default)]
    pub label_id: String,
}

/// `POST /admin/search-lab/label/delete`.
pub async fn delete_label(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<DeleteLabelForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let scope = parse_scope(form.scope.as_deref());
    match admin::delete_label(&ctx, &actor, scope, &form.label_id).await {
        Ok(()) => {
            let target = form
                .case_id
                .as_deref()
                .filter(|id| !id.is_empty())
                .map(|id| format!("/admin/search-lab?case={}", encode_query(id)))
                .unwrap_or_else(|| {
                    format!(
                        "/admin/search-lab?q={}&scope=commons",
                        encode_query(form.q.as_deref().unwrap_or(""))
                    )
                });
            Redirect::to(&target).into_response()
        }
        Err(error) => {
            let message = crate::pages::base::error_message(
                &crate::pages::base::page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor))
                    .await,
                &error,
            );
            render_page(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                form.q,
                false,
                form.case_id.clone(),
                form.scope.unwrap_or_else(|| "commons".to_owned()),
                None,
                None,
                20,
                None,
                false,
                LabelDraft::default(),
                message,
                RenderOptions::default(),
            )
            .await
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct EvaluateForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub tags: Option<String>,
    #[serde(default)]
    pub target_product: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// `POST /admin/search-lab/evaluate` (explicit whole-dataset run).
pub async fn evaluate(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<EvaluateForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    render_page(
        &ctx,
        &actor,
        &headers,
        form.lang.as_deref(),
        form.q,
        false,
        None,
        form.scope.unwrap_or_else(|| "commons".to_owned()),
        form.tags,
        form.target_product,
        form.limit.unwrap_or(10),
        None,
        true,
        LabelDraft::default(),
        String::new(),
        RenderOptions::default(),
    )
    .await
}
