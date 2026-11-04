//! Attestation and vote merging (v1-migration.md §3.6, §3.7).

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use ma3_core::model::Verdict;
use serde_json::{Value, json};

use super::super::mapping::{attestation_note, environment_from_payload, evidence_json};
use super::super::source::{V1Data, V1Record};
use super::types::{Acc, PlannedAttestation, PlannedEvent, VerifySource, VoteSource};

pub struct AttestationPlan {
    pub attestations: Vec<PlannedAttestation>,
    pub events: Vec<PlannedEvent>,
    pub unreferenced: usize,
    pub referenced: usize,
    pub votes_dropped: usize,
    pub verify_pairs: usize,
    pub conflicts: usize,
}

pub fn build(
    data: &V1Data,
    base_ids: &HashSet<String>,
    referenced: &HashSet<String>,
    migrated: &HashSet<&str>,
    now: DateTime<Utc>,
) -> AttestationPlan {
    let record_map: HashMap<&str, &V1Record> = data
        .records
        .iter()
        .map(|record| (record.id.as_str(), record))
        .collect();
    let mut verify_sources = Vec::new();
    let mut unreferenced = 0;
    let mut referenced_count = 0;
    for record in &data.records {
        if !base_ids.contains(&record.id) || !record.is_attestation_record() {
            continue;
        }
        if referenced.contains(&record.id) {
            referenced_count += 1;
        } else {
            unreferenced += 1;
        }
        let Some(target_id) = record.target_record_id() else {
            continue;
        };
        if target_id == record.id || !migrated.contains(target_id.as_str()) {
            continue;
        }
        let target = record_map.get(target_id.as_str());
        let user_id = record
            .created_by
            .clone()
            .unwrap_or_else(|| "user:unknown".to_owned());
        let verdict = if record.report_kind().as_deref() == Some("refute") {
            Verdict::Refute
        } else {
            Verdict::Confirm
        };
        let note = attestation_note(
            &record.problem,
            target.map(|target| target.problem.as_str()).unwrap_or(""),
            &record.result_summary,
        );
        verify_sources.push(VerifySource {
            record_id: target_id,
            user_id,
            verdict,
            note,
            environment: Value::Object(environment_from_payload(&record.payload)),
            evidence: evidence_json(&record.payload),
            created_at: record.created_at,
        });
    }

    let mut vote_sources = Vec::new();
    let mut votes_dropped = 0;
    for feedback in &data.feedback {
        if !migrated.contains(feedback.record_id.as_str()) {
            votes_dropped += 1;
            continue;
        }
        vote_sources.push(VoteSource {
            record_id: feedback.record_id.clone(),
            user_id: feedback.principal_id.clone(),
            verdict: if feedback.vote > 0 {
                Verdict::Confirm
            } else {
                Verdict::Refute
            },
            at: feedback.updated_at,
        });
    }

    let mut accumulators: BTreeMap<(String, String), Acc> = BTreeMap::new();
    let mut verify_pairs: HashSet<(String, String)> = HashSet::new();
    for source in &verify_sources {
        let key = (source.record_id.clone(), source.user_id.clone());
        verify_pairs.insert(key.clone());
        accumulators
            .entry(key)
            .or_default()
            .verify
            .push(source.clone());
    }
    let mut conflicts = 0;
    let mut events = Vec::new();
    for source in &verify_sources {
        events.push(PlannedEvent {
            record_id: source.record_id.clone(),
            user_id: source.user_id.clone(),
            verdict: source.verdict,
            note: source.note.clone(),
            environment: source.environment.clone(),
            evidence: source.evidence.clone(),
            created_at: source.created_at,
        });
    }
    for source in vote_sources {
        let key = (source.record_id.clone(), source.user_id.clone());
        let acc = accumulators.entry(key).or_default();
        if acc.vote.is_none() && !acc.verify.is_empty() {
            conflicts += 1;
        }
        events.push(PlannedEvent {
            record_id: source.record_id.clone(),
            user_id: source.user_id.clone(),
            verdict: source.verdict,
            note: None,
            environment: json!({}),
            evidence: json!([]),
            created_at: source.at,
        });
        acc.vote = Some(source);
    }

    let mut attestations = Vec::new();
    for ((record_id, user_id), acc) in &accumulators {
        let latest_verify = acc
            .verify
            .iter()
            .max_by(|left, right| left.created_at.cmp(&right.created_at));
        let (verdict, note, environment, evidence) = match (latest_verify, &acc.vote) {
            (Some(verify), Some(vote)) => {
                let verdict = if vote.at > verify.created_at {
                    vote.verdict
                } else {
                    verify.verdict
                };
                (
                    verdict,
                    verify.note.clone(),
                    verify.environment.clone(),
                    verify.evidence.clone(),
                )
            }
            (Some(verify), None) => (
                verify.verdict,
                verify.note.clone(),
                verify.environment.clone(),
                verify.evidence.clone(),
            ),
            (None, Some(vote)) => (vote.verdict, None, json!({}), json!([])),
            (None, None) => continue,
        };
        let created_at = acc
            .verify
            .iter()
            .map(|source| source.created_at)
            .chain(acc.vote.iter().map(|vote| vote.at))
            .min()
            .unwrap_or(now);
        let updated_at = acc
            .verify
            .iter()
            .map(|source| source.created_at)
            .chain(acc.vote.iter().map(|vote| vote.at))
            .max()
            .unwrap_or(now);
        attestations.push(PlannedAttestation {
            record_id: record_id.clone(),
            user_id: user_id.clone(),
            verdict,
            note,
            environment,
            evidence,
            created_at,
            updated_at,
        });
    }

    AttestationPlan {
        attestations,
        events,
        unreferenced,
        referenced: referenced_count,
        votes_dropped,
        verify_pairs: verify_pairs.len(),
        conflicts,
    }
}
