//! Wire types for the knowledge tools (architecture §6.2).
//!
//! Field names and JSON shapes match the MCP contract exactly; M1-C can
//! serialize these structs straight into `structuredContent`.

use chrono::{DateTime, Utc};
use ma3_core::model::{
    Evidence, FlagReason, LinkKind, LinkSpec, OrgState, Outcome, RecordContent, RecordStatus,
    SpaceKind, Step, Target, Verdict,
};
use ma3_core::ranking;
use ma3_core::validate::FieldError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::SimilarRecord;

/// Where a search originated (query-log `source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchSource {
    Mcp,
    Web,
}

impl SearchSource {
    pub fn as_str(self) -> &'static str {
        match self {
            SearchSource::Mcp => "mcp",
            SearchSource::Web => "web",
        }
    }
}

/// Search scope argument.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    #[default]
    All,
    Commons,
    Private,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::All => "all",
            Scope::Commons => "commons",
            Scope::Private => "private",
        }
    }
}

/// Write scope argument.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum WriteScope {
    #[default]
    Private,
    Commons,
}

fn default_limit() -> u32 {
    5
}

/// `ma3_search` input.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchParams {
    #[schemars(length(min = 1, max = 2000))]
    pub query: String,
    #[serde(default)]
    pub scope: Scope,
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Exact (case-insensitive) match on the record's `target.product`.
    #[serde(default)]
    pub target_product: Option<String>,
    /// Exact (case-insensitive) match on the record's `target.component`.
    #[serde(default)]
    pub target_component: Option<String>,
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 20))]
    pub limit: u32,
}

/// Space display reference.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SpaceRef {
    pub kind: SpaceKind,
    pub name: String,
}

/// Attestation summary on a search hit.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SearchAttestations {
    pub confirm: i64,
    pub refute: i64,
    pub author_reviewed: bool,
    pub mine: Option<Verdict>,
}

/// Link summary on a search hit.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct HitLinks {
    pub superseded_by: Vec<String>,
    pub derived_from: Vec<String>,
}

/// One search result.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SearchHit {
    pub id: String,
    pub url: String,
    pub space: SpaceRef,
    pub title: String,
    pub summary: String,
    pub outcome: Outcome,
    pub status: RecordStatus,
    pub attestations: SearchAttestations,
    pub links: HitLinks,
    pub author: String,
    pub published_at: Option<DateTime<Utc>>,
}

/// `ma3_search` output.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SearchResponse {
    pub results: Vec<SearchHit>,
    /// Opaque id for linking follow-up get / attest / write actions (L2-9).
    pub search_id: String,
    pub notice: Option<String>,
}

/// Server-only retrieval settings for one experiment.
///
/// The defaults are deliberately exactly the production pipeline constants in
/// [`ma3_core::ranking`]. MCP never sees this type; only the search lab and
/// `ma3 eval` opt into a non-default value for one run. Nothing here mutates
/// global configuration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RetrievalConfig {
    pub vector_enabled: bool,
    pub trigram_enabled: bool,
    pub identifier_enabled: bool,
    pub vector_floor: f64,
    pub vector_relative: f64,
    pub trigram_floor: f64,
    pub trigram_relative: f64,
}

impl Default for RetrievalConfig {
    fn default() -> Self {
        Self {
            vector_enabled: true,
            trigram_enabled: true,
            identifier_enabled: true,
            vector_floor: ranking::VECTOR_FLOOR,
            vector_relative: ranking::VECTOR_RELATIVE,
            trigram_floor: ranking::TRIGRAM_FLOOR,
            trigram_relative: ranking::TRIGRAM_RELATIVE,
        }
    }
}

impl RetrievalConfig {
    /// Actual vector admission threshold for a query whose best candidate is
    /// `best`.
    pub fn vector_threshold(&self, best: f64) -> f64 {
        self.vector_floor.max(best * self.vector_relative)
    }

    /// Actual trigram admission threshold for a query whose best candidate is
    /// `best`.
    pub fn trigram_threshold(&self, best: f64) -> f64 {
        self.trigram_floor.max(best * self.trigram_relative)
    }

    /// Finite values in `[0, 1]`. Absolute and relative thresholds are
    /// independent: `floor > relative` is a valid fixed-floor-dominant
    /// experiment, and `relative = 0` intentionally disables the relative
    /// multiplier. The only unusable configuration is every channel disabled.
    pub fn validate(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        for (name, value) in [
            ("vector_floor", self.vector_floor),
            ("vector_relative", self.vector_relative),
            ("trigram_floor", self.trigram_floor),
            ("trigram_relative", self.trigram_relative),
        ] {
            if !value.is_finite() {
                errors.push(FieldError::new(name, "must be a finite number"));
            } else if !(0.0..=1.0).contains(&value) {
                errors.push(FieldError::new(name, "must be between 0 and 1"));
            }
        }
        if !(self.vector_enabled || self.trigram_enabled || self.identifier_enabled) {
            errors.push(FieldError::new(
                "channels",
                "at least one retrieval channel must be enabled",
            ));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Server-only switches for the search use case.
///
/// MCP uses [`SearchOptions::default`], so none of these fields appear on the
/// wire.
#[derive(Debug, Clone, Copy)]
pub struct SearchOptions {
    /// Per-run retrieval channels and thresholds (experiments only).
    pub retrieval: RetrievalConfig,
    /// Return per-hit ranking components (only `/admin/search-lab` asks).
    pub explain: bool,
    /// Return the bounded channel/ranking trace (only `/admin/search-lab` asks).
    pub trace: bool,
    /// Write a `search_logs` row.
    pub record_log: bool,
    /// Count returned Commons records against the daily read quota.
    pub consume_quota: bool,
    /// Observe product search-result metrics (`ma3_search_results`).
    pub record_metrics: bool,
    /// Where the query came from (query-log `source`).
    pub source: SearchSource,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            retrieval: RetrievalConfig::default(),
            explain: false,
            trace: false,
            record_log: true,
            consume_quota: true,
            record_metrics: true,
            source: SearchSource::Mcp,
        }
    }
}

/// Retrieval channel shown in a diagnostic trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceChannel {
    Vector,
    Trigram,
    Identifier,
}

/// Availability of one retrieval channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelState {
    Available,
    /// No embedding provider is configured (vector channel only).
    Unconfigured,
    /// The embedding provider did not answer in time.
    Timeout,
    /// The embedding provider returned an error.
    Error,
    /// The channel was not applicable (for example, no identifier tokens).
    Disabled,
}

impl ChannelState {
    pub fn as_str(self) -> &'static str {
        match self {
            ChannelState::Available => "available",
            ChannelState::Unconfigured => "unconfigured",
            ChannelState::Timeout => "timeout",
            ChannelState::Error => "error",
            ChannelState::Disabled => "disabled",
        }
    }
}

/// One raw channel candidate, preserved before admission thresholds.
#[derive(Debug, Clone)]
pub struct ChannelCandidateTrace {
    pub record_id: String,
    pub title: String,
    pub space: String,
    pub status: String,
    pub score: Option<f64>,
    /// Whether the candidate passed the channel threshold and reached fusion.
    pub admitted: bool,
    /// Identifier tokens that matched (identifier channel only).
    pub tokens: Vec<String>,
}

/// Bounded trace for one retrieval channel.
#[derive(Debug, Clone)]
pub struct ChannelTrace {
    pub channel: TraceChannel,
    pub state: ChannelState,
    /// Actual admission threshold used for this run, when the channel has one.
    pub threshold: Option<f64>,
    /// Per-channel row bound requested from the store.
    pub limit: usize,
    /// Number of rows returned by the bounded channel query.
    pub returned: usize,
    /// Number of those rows admitted to fusion.
    pub admitted: usize,
    /// Candidates returned by the channel, before thresholding.
    pub candidates: Vec<ChannelCandidateTrace>,
}

/// Why a fused candidate did not reach the response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalReason {
    /// Removed by the clearly-wrong (superseded / vote) filter.
    ClearlyWrong,
    /// Survived ranking but fell beyond the requested result limit.
    BeyondLimit,
}

/// One fused/ranked candidate and its final disposition.
#[derive(Debug, Clone)]
pub struct RankedCandidateTrace {
    pub record_id: String,
    pub title: String,
    pub space: String,
    pub status: String,
    pub rrf: f64,
    pub final_score: f64,
    /// 1-based final rank, only when the candidate was returned.
    pub rank: Option<usize>,
    pub removal: Option<RemovalReason>,
}

/// Diagnostic trace for `/admin/search-lab`; never part of an MCP response.
#[derive(Debug, Clone)]
pub struct SearchTrace {
    pub channels: Vec<ChannelTrace>,
    pub ranked: Vec<RankedCandidateTrace>,
    pub final_count: usize,
}

/// One hit's ranking breakdown for `/admin/search-lab`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchExplanation {
    pub record_id: String,
    pub vector_score: Option<f64>,
    pub keyword_score: Option<f64>,
    pub identifier_match: bool,
    pub rrf: f64,
    pub label: String,
    pub superseded: bool,
    pub clearly_wrong: bool,
    pub capped: bool,
    pub rel_eff: f64,
    pub weighted_up: f64,
    pub weighted_down: f64,
    pub wilson_l: f64,
    pub wilson_u: f64,
    pub q_vote: f64,
    pub q_author: f64,
    pub q_private: f64,
    pub q: f64,
    pub final_score: f64,
    pub author_reputation: u32,
}

/// Search response plus optional server-only diagnostics.
#[derive(Debug, Clone)]
pub struct SearchOutcome {
    pub response: SearchResponse,
    pub explanations: Vec<SearchExplanation>,
    pub trace: Option<SearchTrace>,
    /// Query embedding actually used by this run. Diagnostic probes must reuse
    /// it instead of calling the embedding provider again.
    pub query_vector: Option<Vec<f32>>,
}

/// Outgoing link on a full record.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct LinkOut {
    pub kind: LinkKind,
    pub target_id: String,
    pub title: Option<String>,
}

/// Incoming link on a full record.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct LinkIn {
    pub kind: LinkKind,
    pub source_id: String,
    pub title: String,
}

/// Recent attestation in a full record view.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RecentAttestationView {
    pub user: String,
    pub verdict: Verdict,
    pub note: Option<String>,
    pub environment: Value,
    pub at: DateTime<Utc>,
}

/// Attestation block of a full record.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RecordAttestations {
    pub confirm: i64,
    pub refute: i64,
    pub recent: Vec<RecentAttestationView>,
}

/// The viewer's own attestation.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MineAttestation {
    pub verdict: Verdict,
    pub note: Option<String>,
}

/// `ma3_get` output: the full record plus relations.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RecordView {
    pub id: String,
    pub space: SpaceRef,
    pub author: String,
    pub url: String,
    pub title: String,
    pub summary: String,
    pub outcome: Outcome,
    pub applicable_if: Vec<String>,
    pub not_applicable_if: Vec<String>,
    pub steps: Vec<Step>,
    pub evidence: Vec<Evidence>,
    pub tags: Vec<String>,
    pub target: Option<Target>,
    pub environment: Value,
    pub extra: Value,
    pub status: RecordStatus,
    /// Moderation reason, present only for readers allowed to see a hidden record.
    pub hidden_reason: Option<String>,
    pub publish_at: Option<DateTime<Utc>>,
    pub published_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub links_out: Vec<LinkOut>,
    pub links_in: Vec<LinkIn>,
    pub attestations: RecordAttestations,
    pub mine: Option<MineAttestation>,
}

/// `ma3_write` input.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteParams {
    #[schemars(length(min = 5, max = 300))]
    pub title: String,
    #[schemars(length(min = 20, max = 4000))]
    pub summary: String,
    pub outcome: Outcome,
    #[serde(default)]
    pub scope: WriteScope,
    /// Optional. Defaults to your credential's default space (see ma3_whoami).
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub applicable_if: Vec<String>,
    #[serde(default)]
    pub not_applicable_if: Vec<String>,
    #[serde(default)]
    pub steps: Vec<Step>,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// The product the record applies to; enables `ma3_search` filtering by
    /// `target_product`.
    #[serde(default)]
    pub target_product: Option<String>,
    /// The component within the product, when the record applies to a
    /// narrower part of it.
    #[serde(default)]
    pub target_component: Option<String>,
    #[serde(default)]
    pub environment: serde_json::Map<String, Value>,
    #[serde(default)]
    pub links: Vec<LinkSpec>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub confirm_new: bool,
    /// Optional `search_id` returned by `ma3_search` when this write follows a search.
    #[serde(default)]
    pub search_id: Option<String>,
}

impl WriteParams {
    /// Convert the wire input into core record content.
    pub fn content(&self) -> RecordContent {
        RecordContent {
            title: self.title.clone(),
            summary: self.summary.clone(),
            outcome: self.outcome,
            applicable_if: self.applicable_if.clone(),
            not_applicable_if: self.not_applicable_if.clone(),
            steps: self.steps.clone(),
            evidence: self.evidence.clone(),
            tags: self.tags.clone(),
            target: flat_target(
                self.target_product.as_deref(),
                self.target_component.as_deref(),
            ),
            environment: self.environment.clone(),
            links: self.links.clone(),
        }
    }
}

/// Build a `Target` from the flat `target_product` / `target_component` wire
/// fields; a blank product means no target at all.
fn flat_target(product: Option<&str>, component: Option<&str>) -> Option<Target> {
    let product = product?.trim();
    if product.is_empty() {
        return None;
    }
    Some(Target {
        product: product.to_owned(),
        component: component
            .map(str::trim)
            .filter(|component| !component.is_empty())
            .map(str::to_owned),
    })
}

/// The space a write landed in (L1-18).
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WriteSpace {
    pub kind: SpaceKind,
    pub name: String,
    pub handle: Option<String>,
}

/// `ma3_write` output.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WriteResult {
    pub id: Option<String>,
    pub status: Option<RecordStatus>,
    pub publish_at: Option<DateTime<Utc>>,
    pub url: Option<String>,
    pub space: WriteSpace,
    pub warnings: Vec<String>,
    pub similar: Vec<SimilarRecord>,
}

/// `ma3_attest` verdict argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttestVerdict {
    Confirm,
    Refute,
    Flag,
    Clear,
}

/// `ma3_attest` input.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttestParams {
    pub record_id: String,
    pub verdict: AttestVerdict,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub reason: Option<FlagReason>,
    #[serde(default)]
    pub environment: serde_json::Map<String, Value>,
    #[serde(default)]
    pub evidence: Vec<Value>,
    /// Optional `search_id` returned by `ma3_search` when this verdict follows a search.
    #[serde(default)]
    pub search_id: Option<String>,
}

/// Raw counts returned by attest.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttestationCounts {
    pub confirm: i64,
    pub refute: i64,
}

/// `ma3_attest` output.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttestResult {
    pub record_id: String,
    pub attestations: AttestationCounts,
    pub mine: Option<Verdict>,
    pub flag_id: Option<String>,
}

/// `ma3_manage` action argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ManageAction {
    Publish,
    Edit,
    Delete,
    Share,
}

impl ManageAction {
    pub fn as_str(self) -> &'static str {
        match self {
            ManageAction::Publish => "publish",
            ManageAction::Edit => "edit",
            ManageAction::Delete => "delete",
            ManageAction::Share => "share",
        }
    }
}

/// Fields accepted by `manage(edit)`. Absent fields keep their old value.
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[serde(default)]
pub struct EditFields {
    #[schemars(length(min = 5, max = 300))]
    pub title: Option<String>,
    #[schemars(length(min = 20, max = 4000))]
    pub summary: Option<String>,
    pub outcome: Option<Outcome>,
    pub applicable_if: Option<Vec<String>>,
    pub not_applicable_if: Option<Vec<String>>,
    pub steps: Option<Vec<Step>>,
    pub evidence: Option<Vec<Evidence>>,
    pub tags: Option<Vec<String>>,
    /// Set the record's product; an empty string clears the whole target.
    pub target_product: Option<String>,
    /// Set the record's component (requires the record to have a product);
    /// an empty string clears the component only.
    pub target_component: Option<String>,
    pub environment: Option<serde_json::Map<String, Value>>,
}

/// `ma3_manage` input.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManageParams {
    pub record_id: String,
    pub action: ManageAction,
    #[serde(default)]
    pub fields: Option<EditFields>,
}

/// `ma3_manage` output.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ManageResult {
    pub record_id: String,
    pub action: String,
    pub status: Option<String>,
    pub new_record_id: Option<String>,
}

/// Used / limit pair.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema)]
pub struct UsageCount {
    pub used: i64,
    pub limit: Option<i64>,
}

/// Per-space usage row.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct UsageSpace {
    pub kind: SpaceKind,
    pub name: String,
    pub slug: Option<String>,
    pub can_write: bool,
    pub org_state: Option<OrgState>,
    pub records: UsageCount,
}

/// `ma3_whoami` usage block (the account service adds identity/server fields).
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct UsageSummary {
    pub spaces: Vec<UsageSpace>,
    pub commons_reads_today: UsageCount,
    pub rpm: u32,
}

/// `ma3_get` input.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetParams {
    /// Record id (`vk_…`).
    pub id: String,
    /// Optional `search_id` returned by `ma3_search` when this read follows a search.
    #[serde(default)]
    pub search_id: Option<String>,
}

/// `ma3_whoami` input (no arguments).
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhoamiParams {}
