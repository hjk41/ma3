//! Wire types for the knowledge tools (architecture §6.2).
//!
//! Field names and JSON shapes match the MCP contract exactly; M1-C can
//! serialize these structs straight into `structuredContent`.

use chrono::{DateTime, Utc};
use ma3_core::model::{
    Evidence, FlagReason, LinkKind, LinkSpec, OrgState, Outcome, RecordContent, RecordStatus,
    SpaceKind, Step, Target, Verdict,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::SimilarRecord;

/// Search scope argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Deserialize)]
pub struct SearchParams {
    pub query: String,
    #[serde(default)]
    pub scope: Scope,
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub target_product: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: u32,
}

/// Space display reference.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceRef {
    pub kind: SpaceKind,
    pub name: String,
}

/// Attestation summary on a search hit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchAttestations {
    pub confirm: i64,
    pub refute: i64,
    pub author_reviewed: bool,
    pub mine: Option<Verdict>,
}

/// Link summary on a search hit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HitLinks {
    pub superseded_by: Vec<String>,
    pub derived_from: Vec<String>,
}

/// One search result.
#[derive(Debug, Clone, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub results: Vec<SearchHit>,
    pub notice: Option<String>,
}

/// Outgoing link on a full record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkOut {
    pub kind: LinkKind,
    pub target_id: String,
    pub title: Option<String>,
}

/// Incoming link on a full record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkIn {
    pub kind: LinkKind,
    pub source_id: String,
    pub title: String,
}

/// Recent attestation in a full record view.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentAttestationView {
    pub user: String,
    pub verdict: Verdict,
    pub note: Option<String>,
    pub environment: Value,
    pub at: DateTime<Utc>,
}

/// Attestation block of a full record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordAttestations {
    pub confirm: i64,
    pub refute: i64,
    pub recent: Vec<RecentAttestationView>,
}

/// The viewer's own attestation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MineAttestation {
    pub verdict: Verdict,
    pub note: Option<String>,
}

/// `ma3_get` output: the full record plus relations.
#[derive(Debug, Clone, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Deserialize)]
pub struct WriteParams {
    pub title: String,
    pub summary: String,
    pub outcome: Outcome,
    #[serde(default)]
    pub scope: WriteScope,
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
    #[serde(default)]
    pub target: Option<Target>,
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
            target: self.target.clone(),
            environment: self.environment.clone(),
            links: self.links.clone(),
        }
    }
}

/// `ma3_write` output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteResult {
    pub id: Option<String>,
    pub status: Option<RecordStatus>,
    pub publish_at: Option<DateTime<Utc>>,
    pub url: Option<String>,
    pub warnings: Vec<String>,
    pub similar: Vec<SimilarRecord>,
}

/// `ma3_attest` verdict argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttestVerdict {
    Confirm,
    Refute,
    Flag,
    Clear,
}

/// `ma3_attest` input.
#[derive(Debug, Clone, Deserialize)]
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
}

/// Raw counts returned by attest.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct AttestationCounts {
    pub confirm: i64,
    pub refute: i64,
}

/// `ma3_attest` output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttestResult {
    pub record_id: String,
    pub attestations: AttestationCounts,
    pub mine: Option<Verdict>,
    pub flag_id: Option<String>,
}

/// `ma3_manage` action argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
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
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct EditFields {
    pub title: Option<String>,
    pub summary: Option<String>,
    pub outcome: Option<Outcome>,
    pub applicable_if: Option<Vec<String>>,
    pub not_applicable_if: Option<Vec<String>>,
    pub steps: Option<Vec<Step>>,
    pub evidence: Option<Vec<Evidence>>,
    pub tags: Option<Vec<String>>,
    pub target: Option<Target>,
    pub environment: Option<serde_json::Map<String, Value>>,
}

/// `ma3_manage` input.
#[derive(Debug, Clone, Deserialize)]
pub struct ManageParams {
    pub record_id: String,
    pub action: ManageAction,
    #[serde(default)]
    pub fields: Option<EditFields>,
}

/// `ma3_manage` output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManageResult {
    pub record_id: String,
    pub action: String,
    pub status: Option<String>,
    pub new_record_id: Option<String>,
}

/// Used / limit pair.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct UsageCount {
    pub used: i64,
    pub limit: Option<i64>,
}

/// Per-space usage row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSpace {
    pub kind: SpaceKind,
    pub name: String,
    pub slug: Option<String>,
    pub can_write: bool,
    pub org_state: Option<OrgState>,
    pub records: UsageCount,
}

/// `ma3_whoami` usage block (the account service adds identity/server fields).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSummary {
    pub spaces: Vec<UsageSpace>,
    pub commons_reads_today: UsageCount,
    pub rpm: u32,
}
