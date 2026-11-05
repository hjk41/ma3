//! Planned v2 row types produced by the v1 migration planner.

use chrono::{DateTime, Utc};
use ma3_core::model::{RecordContent, Verdict};
use pgvector::Vector;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanCounts {
    pub v1_users: usize,
    pub users_imported: usize,
    pub tombstones_created: usize,
    pub orgs_imported: usize,
    pub org_members_imported: usize,
    pub personal_spaces: usize,
    pub org_spaces: usize,
    pub v1_records: usize,
    pub records_migrated: usize,
    pub records_excluded_attestation_only: usize,
    pub records_pending: usize,
    pub records_with_embedding: usize,
    pub v1_vectors: usize,
    pub links_kept: usize,
    pub links_added: usize,
    pub links_dropped: usize,
    pub expected_links: usize,
    pub votes_total: usize,
    pub votes_kept: usize,
    pub votes_dropped: usize,
    pub verify_pairs: usize,
    pub attestation_conflicts: usize,
    pub attestations: usize,
    pub attestation_events: usize,
    pub oversized_records: usize,
    pub v1_unreferenced_verify_refute: usize,
    pub v1_referenced_verify_refute: usize,
}

#[derive(Debug, Clone)]
pub struct PlannedUser {
    pub id: String,
    pub public_id: String,
    pub display_name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct PlannedIdentity {
    pub provider: &'static str,
    pub subject: String,
    pub user_id: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct PlannedPassword {
    pub user_id: String,
    pub password_hash: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct PlannedOrg {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub created_by: String,
    pub trial_ends_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct PlannedMember {
    pub org_id: String,
    pub user_id: String,
    pub role: &'static str,
    pub joined_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct PlannedSpace {
    pub id: String,
    pub kind: &'static str,
    pub owner_user_id: Option<String>,
    pub owner_org_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct PlannedRecord {
    pub id: String,
    pub space_id: String,
    pub author_id: String,
    pub credential_id: Option<String>,
    pub status: &'static str,
    pub publish_at: Option<DateTime<Utc>>,
    pub published_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub content: RecordContent,
    pub extra: Value,
    pub size_bytes: usize,
    pub content_hash: String,
    pub search_text: String,
    pub embedding: Option<Vector>,
    pub embedding_model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PlannedLink {
    pub source_id: String,
    pub target_id: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct PlannedAttestation {
    pub record_id: String,
    pub user_id: String,
    pub verdict: Verdict,
    pub note: Option<String>,
    pub environment: Value,
    pub evidence: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct PlannedEvent {
    pub record_id: String,
    pub user_id: String,
    pub verdict: Verdict,
    pub note: Option<String>,
    pub environment: Value,
    pub evidence: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub users: Vec<PlannedUser>,
    pub identities: Vec<PlannedIdentity>,
    pub passwords: Vec<PlannedPassword>,
    pub orgs: Vec<PlannedOrg>,
    pub members: Vec<PlannedMember>,
    pub spaces: Vec<PlannedSpace>,
    pub records: Vec<PlannedRecord>,
    pub links: Vec<PlannedLink>,
    pub attestations: Vec<PlannedAttestation>,
    pub events: Vec<PlannedEvent>,
    pub active_api_keys: Vec<super::super::source::V1ApiKey>,
    pub counts: PlanCounts,
    pub warnings: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct VerifySource {
    pub record_id: String,
    pub user_id: String,
    pub verdict: Verdict,
    pub note: Option<String>,
    pub environment: Value,
    pub evidence: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone)]
pub(crate) struct VoteSource {
    pub record_id: String,
    pub user_id: String,
    pub verdict: Verdict,
    pub at: DateTime<Utc>,
}

#[derive(Default)]
pub(crate) struct Acc {
    pub verify: Vec<VerifySource>,
    pub vote: Option<VoteSource>,
}
