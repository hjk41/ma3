//! Read-only planning: turn a v1 snapshot into the exact v2 rows to insert.
//!
//! Keeping this separate from the writer lets `--dry-run` and `--verify-only`
//! use the same rules without mutating anything.

mod attestations;
mod types;
pub use types::*;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use ma3_core::validate::{MAX_RECORD_BYTES, build_lenient, content_hash, search_text, size_bytes};
use pgvector::Vector;
use serde_json::{Map, Value, json};

use crate::ids::{new_id, random_hex};

use super::mapping::{
    V1_EMBEDDING_MODEL, handle_candidate, map_outcome, record_content, slug_candidate,
    truncate_title,
};
use super::source::V1Data;

pub fn build(data: &V1Data, now: DateTime<Utc>) -> Result<Plan> {
    let mut warnings = Vec::new();
    let known_users: HashSet<&str> = data.users.iter().map(|user| user.id.as_str()).collect();

    let team_orgs: Vec<&super::source::V1Org> =
        data.orgs.iter().filter(|org| org.kind == "team").collect();

    let mut missing_users: BTreeSet<String> = BTreeSet::new();
    let note_missing = |id: Option<&str>, missing: &mut BTreeSet<String>| {
        if let Some(id) = id
            && !known_users.contains(id)
        {
            missing.insert(id.to_owned());
        }
    };

    for record in &data.records {
        if record.is_migratable_status() {
            match record.created_by.as_deref() {
                Some(id) => note_missing(Some(id), &mut missing_users),
                None => {
                    missing_users.insert("user:unknown".to_owned());
                }
            }
        }
    }
    for org in &team_orgs {
        note_missing(org.owner_principal_id.as_deref(), &mut missing_users);
    }
    for member in &data.org_members {
        if member.seat_status == "active" {
            note_missing(Some(&member.principal_id), &mut missing_users);
        }
    }
    for feedback in &data.feedback {
        note_missing(Some(&feedback.principal_id), &mut missing_users);
    }
    for account in &data.local_accounts {
        note_missing(Some(&account.principal_id), &mut missing_users);
    }
    for key in &data.api_keys {
        if key.revoked_at.is_none() {
            note_missing(Some(&key.principal_id), &mut missing_users);
        }
    }

    let mut used_handles = HashSet::new();
    let mut users = Vec::new();
    for user in &data.users {
        let mut handle =
            handle_candidate(&user.display_name).unwrap_or_else(|| format!("u-{}", random_hex(6)));
        while !used_handles.insert(handle.clone()) {
            handle = format!("u-{}", random_hex(6));
        }
        users.push(PlannedUser {
            id: user.id.clone(),
            handle,
            display_name: user.display_name.clone(),
            created_at: user.created_at,
        });
    }
    for id in &missing_users {
        let mut handle = format!("deleted-{}", random_hex(6));
        while !used_handles.insert(handle.clone()) {
            handle = format!("deleted-{}", random_hex(6));
        }
        users.push(PlannedUser {
            id: id.clone(),
            handle,
            display_name: "deleted user".to_owned(),
            created_at: now,
        });
    }
    users.sort_by(|left, right| left.id.cmp(&right.id));

    let mut identities = Vec::new();
    let mut passwords = Vec::new();
    for user in &data.users {
        if let Some(subject) = user.sso_user.as_deref().map(str::trim)
            && !subject.is_empty()
        {
            identities.push(PlannedIdentity {
                provider: "authing",
                subject: subject.to_owned(),
                user_id: user.id.clone(),
                created_at: user.created_at,
            });
        }
    }
    for account in &data.local_accounts {
        identities.push(PlannedIdentity {
            provider: "local",
            subject: account.username.clone(),
            user_id: account.principal_id.clone(),
            created_at: account.created_at,
        });
        passwords.push(PlannedPassword {
            user_id: account.principal_id.clone(),
            password_hash: account.password_hash.clone(),
            updated_at: account.created_at,
        });
    }

    let mut used_slugs = HashSet::new();
    let mut orgs = Vec::new();
    let mut members = Vec::new();
    let mut org_map: HashMap<String, String> = HashMap::new();
    for org in &team_orgs {
        let id = new_id("org_");
        let base = slug_candidate(&org.name).unwrap_or_else(|| format!("org-{}", random_hex(6)));
        let mut slug = base.clone();
        let mut suffix = 2;
        while !used_slugs.insert(slug.clone()) {
            let suffix_text = format!("-{suffix}");
            let keep = 39usize.saturating_sub(suffix_text.len());
            let stem: String = base.chars().take(keep).collect();
            slug = format!("{}{suffix_text}", stem.trim_end_matches('-'));
            suffix += 1;
        }
        let created_by = org
            .owner_principal_id
            .clone()
            .or_else(|| {
                data.org_members
                    .iter()
                    .find(|member| member.org_id == org.id && member.seat_status == "active")
                    .map(|member| member.principal_id.clone())
            })
            .unwrap_or_else(|| "user:unknown".to_owned());
        org_map.insert(org.id.clone(), id.clone());
        orgs.push(PlannedOrg {
            id: id.clone(),
            slug,
            name: org.name.clone(),
            created_by,
            trial_ends_at: now + Duration::days(14),
            created_at: now,
        });
        for member in &data.org_members {
            if member.org_id != org.id || member.seat_status != "active" {
                continue;
            }
            members.push(PlannedMember {
                org_id: id.clone(),
                user_id: member.principal_id.clone(),
                role: if member.role == "admin" {
                    "owner"
                } else {
                    "member"
                },
                joined_at: now,
            });
        }
    }
    members.sort_by(|left, right| {
        (left.org_id.as_str(), left.user_id.as_str())
            .cmp(&(right.org_id.as_str(), right.user_id.as_str()))
    });

    let mut spaces = vec![PlannedSpace {
        id: "commons".to_owned(),
        kind: "commons",
        owner_user_id: None,
        owner_org_id: None,
        created_at: now,
    }];
    let mut library_space: HashMap<String, String> = HashMap::new();
    let mut personal_by_owner: HashMap<String, String> = HashMap::new();
    let mut org_space: HashMap<String, String> = HashMap::new();
    for org_id in org_map.keys() {
        org_space.insert(org_id.clone(), new_id("sp_"));
    }
    for library in &data.libraries {
        if library.kind == "community" || library.id == "lib_default" {
            library_space.insert(library.id.clone(), "commons".to_owned());
            continue;
        }
        if library.kind == "personal" {
            let owner = library
                .owner_principal_id
                .clone()
                .unwrap_or_else(|| "user:unknown".to_owned());
            let space_id = personal_by_owner
                .entry(owner.clone())
                .or_insert_with(|| {
                    let id = new_id("sp_");
                    spaces.push(PlannedSpace {
                        id: id.clone(),
                        kind: "personal",
                        owner_user_id: Some(owner),
                        owner_org_id: None,
                        created_at: now,
                    });
                    id
                })
                .clone();
            library_space.insert(library.id.clone(), space_id);
            continue;
        }
        if library.kind == "custom" {
            if org_map.contains_key(&library.org_id) {
                let space_id = org_space
                    .entry(library.org_id.clone())
                    .or_insert_with(|| new_id("sp_"))
                    .clone();
                library_space.insert(library.id.clone(), space_id);
            } else {
                warnings.push(format!(
                    "library {} is custom but belongs to a non-team organization; dropped",
                    library.id
                ));
            }
            continue;
        }
        warnings.push(format!(
            "library {} has unsupported kind {}; dropped",
            library.id, library.kind
        ));
    }
    for (org_id, space_id) in &org_space {
        if let Some(mapped_id) = org_map.get(org_id) {
            spaces.push(PlannedSpace {
                id: space_id.clone(),
                kind: "org",
                owner_user_id: None,
                owner_org_id: Some(mapped_id.clone()),
                created_at: now,
            });
        }
    }
    for user in &data.users {
        if personal_by_owner.contains_key(&user.id) {
            continue;
        }
        let space_id = new_id("sp_");
        spaces.push(PlannedSpace {
            id: space_id.clone(),
            kind: "personal",
            owner_user_id: Some(user.id.clone()),
            owner_org_id: None,
            created_at: now,
        });
        personal_by_owner.insert(user.id.clone(), space_id);
    }
    let personal_spaces = spaces
        .iter()
        .filter(|space| space.kind == "personal")
        .count();
    let org_spaces = spaces.iter().filter(|space| space.kind == "org").count();

    let base_ids: HashSet<String> = data
        .records
        .iter()
        .filter(|record| {
            record.is_migratable_status() && library_space.contains_key(&record.library_id)
        })
        .map(|record| record.id.clone())
        .collect();

    let mut referenced: HashSet<String> = HashSet::new();
    for record in &data.records {
        for target in record.based_on_ids() {
            referenced.insert(target);
        }
    }

    let mut excluded: HashSet<String> = HashSet::new();
    loop {
        let mut changed = false;
        for record in &data.records {
            if !base_ids.contains(&record.id)
                || excluded.contains(&record.id)
                || !record.is_attestation_record()
                || referenced.contains(&record.id)
            {
                continue;
            }
            if let Some(target) = record.target_record_id()
                && target != record.id
                && base_ids.contains(&target)
                && !excluded.contains(&target)
            {
                excluded.insert(record.id.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let credentials: HashMap<&str, &str> = data
        .credentials
        .iter()
        .map(|(record_id, key_id)| (record_id.as_str(), key_id.as_str()))
        .collect();
    let vector_by_record: HashMap<&str, &Vec<u8>> = data
        .vectors
        .iter()
        .map(|vector| (vector.record_id.as_str(), &vector.embedding))
        .collect();

    let mut records = Vec::new();
    let mut oversized = 0;
    let mut records_with_embedding = 0;
    let mut records_pending = 0;
    for record in &data.records {
        if !base_ids.contains(&record.id) || excluded.contains(&record.id) {
            continue;
        }
        let space_id = library_space
            .get(&record.library_id)
            .cloned()
            .context("planned record has no space")?;
        let author_id = record
            .created_by
            .clone()
            .unwrap_or_else(|| "user:unknown".to_owned());
        let outcome = map_outcome(&record.outcome);
        let (_, title_truncated) = truncate_title(&record.problem);
        let content = record_content(
            &record.problem,
            &record.result_summary,
            outcome,
            &record.payload,
        );
        let validated = build_lenient(&content);
        let content = validated.content.clone();
        let size = size_bytes(&validated);
        if size > MAX_RECORD_BYTES {
            oversized += 1;
        }
        let is_commons = space_id == "commons";
        let pending = record.status == "buffered" && is_commons;
        if pending {
            records_pending += 1;
        }
        let publish_at = if pending {
            Some(record.publish_at.unwrap_or(record.created_at))
        } else {
            None
        };
        let published_at = if pending {
            None
        } else {
            Some(record.created_at)
        };

        let mut extra = Map::new();
        for key in ["goal", "task_type", "observations"] {
            if let Some(value) = record.payload.get(key)
                && !value.is_null()
            {
                extra.insert(key.to_owned(), value.clone());
            }
        }
        extra.insert("outcome_v1".to_owned(), json!(record.outcome));
        if title_truncated {
            extra.insert("problem_v1".to_owned(), json!(record.problem));
        }
        if let Some(case_id) = record.case_id.as_deref().filter(|value| !value.is_empty()) {
            extra.insert("v1_case_id".to_owned(), json!(case_id));
        }
        if let Some(report_kind) = record.report_kind() {
            extra.insert("v1_report_kind".to_owned(), json!(report_kind));
        }

        let embedding = vector_by_record
            .get(record.id.as_str())
            .and_then(|bytes| vector_from_le(bytes));
        let embedding_model = embedding.as_ref().map(|_| V1_EMBEDDING_MODEL.to_owned());
        if embedding.is_some() {
            records_with_embedding += 1;
        }
        if vector_by_record.contains_key(record.id.as_str()) && embedding.is_none() {
            warnings.push(format!(
                "record {} has a v1 vector with an unexpected shape; skipped",
                record.id
            ));
        }

        records.push(PlannedRecord {
            id: record.id.clone(),
            space_id,
            author_id,
            credential_id: credentials
                .get(record.id.as_str())
                .map(|key_id| (*key_id).to_owned()),
            status: if pending { "pending" } else { "published" },
            publish_at,
            published_at,
            created_at: record.created_at,
            content,
            extra: Value::Object(extra),
            size_bytes: size.min(MAX_RECORD_BYTES),
            content_hash: content_hash(&validated),
            search_text: search_text(&validated),
            embedding,
            embedding_model,
        });
    }
    records.sort_by(|left, right| left.id.cmp(&right.id));

    let migrated: HashSet<&str> = records.iter().map(|record| record.id.as_str()).collect();
    let mut links: BTreeMap<(String, String), DateTime<Utc>> = BTreeMap::new();
    let mut links_kept = 0;
    let mut links_dropped = 0;
    for relation in &data.relations {
        if relation.relation_type != "derived_from" {
            links_dropped += 1;
            continue;
        }
        if relation.source_deleted {
            links_dropped += 1;
            continue;
        }
        if !migrated.contains(relation.source_id.as_str())
            || !migrated.contains(relation.target_id.as_str())
        {
            links_dropped += 1;
            continue;
        }
        if links
            .insert(
                (relation.source_id.clone(), relation.target_id.clone()),
                relation.created_at,
            )
            .is_none()
        {
            links_kept += 1;
        }
    }
    let mut links_added = 0;
    for record in &data.records {
        if !base_ids.contains(&record.id)
            || excluded.contains(&record.id)
            || !record.is_attestation_record()
        {
            continue;
        }
        let Some(target) = record.target_record_id() else {
            continue;
        };
        if target == record.id || !migrated.contains(target.as_str()) {
            continue;
        }
        if links
            .insert((record.id.clone(), target), record.created_at)
            .is_none()
        {
            links_added += 1;
        }
    }
    let expected_links = links.len();
    let link_rows: Vec<PlannedLink> = links
        .into_iter()
        .map(|((source_id, target_id), created_at)| PlannedLink {
            source_id,
            target_id,
            created_at,
        })
        .collect();

    let attestation_plan = attestations::build(data, &base_ids, &referenced, &migrated, now);
    let attestations = attestation_plan.attestations;
    let events = attestation_plan.events;
    let unreferenced = attestation_plan.unreferenced;
    let referenced_count = attestation_plan.referenced;
    let votes_dropped = attestation_plan.votes_dropped;
    let verify_pair_count = attestation_plan.verify_pairs;
    let conflicts = attestation_plan.conflicts;

    let active_api_keys: Vec<_> = data
        .api_keys
        .iter()
        .filter(|key| key.revoked_at.is_none())
        .cloned()
        .collect();
    let v1_records = data
        .records
        .iter()
        .filter(|record| record.is_migratable_status())
        .count();
    let counts = PlanCounts {
        v1_users: data.users.len(),
        users_imported: data.users.len(),
        tombstones_created: missing_users.len(),
        orgs_imported: orgs.len(),
        org_members_imported: members.len(),
        personal_spaces,
        org_spaces,
        v1_records,
        records_migrated: records.len(),
        records_excluded_attestation_only: excluded.len(),
        records_pending,
        records_with_embedding,
        v1_vectors: data.vectors.len(),
        links_kept,
        links_added,
        links_dropped,
        expected_links,
        votes_total: data.feedback.len(),
        votes_kept: data
            .feedback
            .iter()
            .filter(|vote| migrated.contains(vote.record_id.as_str()))
            .count(),
        votes_dropped,
        verify_pairs: verify_pair_count,
        attestation_conflicts: conflicts,
        attestations: attestations.len(),
        attestation_events: events.len(),
        oversized_records: oversized,
        v1_unreferenced_verify_refute: unreferenced,
        v1_referenced_verify_refute: referenced_count,
    };

    Ok(Plan {
        users,
        identities,
        passwords,
        orgs,
        members,
        spaces,
        records,
        links: link_rows,
        attestations,
        events,
        active_api_keys,
        counts,
        warnings,
    })
}

fn vector_from_le(bytes: &[u8]) -> Option<Vector> {
    if bytes.len() != super::mapping::V1_EMBEDDING_DIMENSIONS as usize * 4 {
        return None;
    }
    let (chunks, _) = bytes.as_chunks::<4>();
    let values: Vec<f32> = chunks
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect();
    Some(Vector::from(values))
}
