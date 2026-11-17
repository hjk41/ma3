//! §6 verification checks (V1–V12).

use std::collections::HashMap;

use anyhow::Result;
use ma3_core::model::{Evidence, Step};
use ma3_core::policy::Actor;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

use crate::actor::{Credential, RequestActor};
use crate::context::AppCtx;
use crate::crypto::{decrypt_secret, sha256_hex};
use crate::knowledge::{self, Scope, SearchParams};

use super::MigrateOptions;
use super::plan::{Plan, PlannedRecord};
use super::source::V1Data;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub id: String,
    pub name: String,
    pub expected: Value,
    pub actual: Value,
    pub pass: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    pub checks: Vec<CheckResult>,
    pub counts: Value,
}

impl VerifyReport {
    pub fn passed(&self) -> bool {
        self.checks.iter().all(|check| check.pass)
    }
}

fn check(
    id: &str,
    name: &str,
    expected: impl Into<Value>,
    actual: impl Into<Value>,
    pass: bool,
) -> CheckResult {
    CheckResult {
        id: id.to_owned(),
        name: name.to_owned(),
        expected: expected.into(),
        actual: actual.into(),
        pass,
    }
}

pub async fn run_on(
    conn: &mut PgConnection,
    data: &V1Data,
    plan: &Plan,
    ctx: &AppCtx,
    _opts: &MigrateOptions,
    _v1_secret: Option<&str>,
    include_search: bool,
) -> Result<VerifyReport> {
    let mut checks = Vec::new();

    // V1: users.
    let users: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users u WHERE EXISTS ( \
           SELECT 1 FROM public.principals p WHERE p.kind = 'user' AND p.id = u.id)",
    )
    .fetch_one(&mut *conn)
    .await?;
    checks.push(check(
        "V1",
        "users = v1 user principals",
        json!(data.users.len()),
        json!(users),
        users as usize == data.users.len(),
    ));

    // V2: personal spaces / commons / org spaces.
    let personal_missing: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.principals p WHERE p.kind = 'user' AND \
         (SELECT count(*) FROM spaces s WHERE s.kind = 'personal' AND s.owner_user_id = p.id) <> 1",
    )
    .fetch_one(&mut *conn)
    .await?;
    let commons: i64 = sqlx::query_scalar("SELECT count(*) FROM spaces WHERE kind = 'commons'")
        .fetch_one(&mut *conn)
        .await?;
    let org_spaces: i64 = sqlx::query_scalar("SELECT count(*) FROM spaces WHERE kind = 'org'")
        .fetch_one(&mut *conn)
        .await?;
    let v2_pass =
        personal_missing == 0 && commons == 1 && org_spaces as usize == plan.counts.org_spaces;
    checks.push(check(
        "V2",
        "one personal space per user, one commons, org spaces = team orgs",
        json!({
            "users_without_exactly_one_personal_space": 0,
            "commons": 1,
            "org_spaces": plan.counts.org_spaces,
        }),
        json!({
            "users_without_exactly_one_personal_space": personal_missing,
            "commons": commons,
            "org_spaces": org_spaces,
        }),
        v2_pass,
    ));

    // V3: record count.
    let expected_records = plan.counts.v1_records - plan.counts.records_excluded_attestation_only;
    let records: i64 = sqlx::query_scalar("SELECT count(*) FROM records")
        .fetch_one(&mut *conn)
        .await?;
    checks.push(check(
        "V3",
        "records = v1 records - unreferenced verify/refute",
        json!(expected_records),
        json!(records),
        records as usize == expected_records,
    ));

    // V4: status distribution.
    let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM records WHERE status = 'pending'")
        .fetch_one(&mut *conn)
        .await?;
    let published: i64 =
        sqlx::query_scalar("SELECT count(*) FROM records WHERE status = 'published'")
            .fetch_one(&mut *conn)
            .await?;
    let hidden: i64 = sqlx::query_scalar("SELECT count(*) FROM records WHERE status = 'hidden'")
        .fetch_one(&mut *conn)
        .await?;
    let v4_pass = pending as usize == plan.counts.records_pending
        && published as usize == plan.counts.records_migrated - plan.counts.records_pending
        && hidden == 0;
    checks.push(check(
        "V4",
        "status distribution",
        json!({
            "pending": plan.counts.records_pending,
            "published": plan.counts.records_migrated - plan.counts.records_pending,
            "hidden": 0,
        }),
        json!({"pending": pending, "published": published, "hidden": hidden}),
        v4_pass,
    ));

    // V5: v1 vectors were copied.
    let vectors: i64 =
        sqlx::query_scalar("SELECT count(*) FROM records WHERE embedding IS NOT NULL")
            .fetch_one(&mut *conn)
            .await?;
    checks.push(check(
        "V5",
        "all migrated records that had a v1 vector still have an embedding",
        json!({"with_embedding": plan.counts.records_with_embedding, "percent": 100.0}),
        json!({"with_embedding": vectors}),
        vectors as usize == plan.counts.records_with_embedding,
    ));

    // V6: links exist and are not dangling.
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM record_links")
        .fetch_one(&mut *conn)
        .await?;
    let dangling_links: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM record_links l WHERE \
         NOT EXISTS (SELECT 1 FROM records r WHERE r.id = l.source_id) OR \
         NOT EXISTS (SELECT 1 FROM records r WHERE r.id = l.target_id)",
    )
    .fetch_one(&mut *conn)
    .await?;
    let v6_pass = links as usize == plan.counts.expected_links && dangling_links == 0;
    checks.push(check(
        "V6",
        "links = kept derived_from + added verify edges, no dangling endpoints",
        json!({"links": plan.counts.expected_links, "dangling": 0}),
        json!({"links": links, "dangling": dangling_links}),
        v6_pass,
    ));

    // V7: attestations.
    let attestations: i64 = sqlx::query_scalar("SELECT count(*) FROM attestations")
        .fetch_one(&mut *conn)
        .await?;
    let dangling_attestations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM attestations a WHERE \
         NOT EXISTS (SELECT 1 FROM records r WHERE r.id = a.record_id)",
    )
    .fetch_one(&mut *conn)
    .await?;
    let expected_attestations =
        plan.counts.votes_kept + plan.counts.verify_pairs - plan.counts.attestation_conflicts;
    let v7_pass = attestations as usize == expected_attestations && dangling_attestations == 0;
    checks.push(check(
        "V7",
        "attestations = kept votes + verify pairs - conflicts",
        json!({
            "votes_kept": plan.counts.votes_kept,
            "verify_pairs": plan.counts.verify_pairs,
            "conflicts": plan.counts.attestation_conflicts,
            "attestations": expected_attestations,
            "dangling": 0,
        }),
        json!({"attestations": attestations, "dangling": dangling_attestations}),
        v7_pass,
    ));

    // V8: outcome enum and original value.
    let bad_outcomes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM records WHERE \
         outcome NOT IN ('resolved','workaround','dead_end','info') OR \
         extra->>'outcome_v1' IS NULL",
    )
    .fetch_one(&mut *conn)
    .await?;
    checks.push(check(
        "V8",
        "outcomes are enum values and every record keeps extra.outcome_v1",
        json!(0),
        json!(bad_outcomes),
        bad_outcomes == 0,
    ));

    // V9: sample field comparison.
    let plan_by_id: HashMap<&str, &PlannedRecord> = plan
        .records
        .iter()
        .map(|record| (record.id.as_str(), record))
        .collect();
    let ids: Vec<String> = plan
        .records
        .iter()
        .map(|record| record.id.clone())
        .collect();
    let sample: Vec<String> = if ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query_scalar("SELECT id FROM records WHERE id = ANY($1) ORDER BY md5(id) LIMIT 30")
            .bind(ids.as_slice())
            .fetch_all(&mut *conn)
            .await?
    };
    let mut mismatches = Vec::new();
    for id in &sample {
        let Some(expected) = plan_by_id.get(id.as_str()) else {
            mismatches.push(format!("{id}: not in v1 plan"));
            continue;
        };
        let row = sqlx::query(
            "SELECT title, summary, applicable_if, not_applicable_if, tags, steps, \
                    evidence, extra->>'problem_v1' AS problem_v1 \
             FROM records WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut *conn)
        .await?;
        let title: String = row.try_get("title")?;
        let summary: String = row.try_get("summary")?;
        let applicable_if: Vec<String> = row.try_get("applicable_if")?;
        let not_applicable_if: Vec<String> = row.try_get("not_applicable_if")?;
        let tags: Vec<String> = row.try_get("tags")?;
        let steps_value: Value = row.try_get("steps")?;
        let evidence_value: Value = row.try_get("evidence")?;
        let problem_v1: Option<String> = row.try_get("problem_v1")?;
        let steps: Vec<Step> = serde_json::from_value(steps_value).unwrap_or_default();
        let evidence: Vec<Evidence> = serde_json::from_value(evidence_value).unwrap_or_default();
        let mut reasons = Vec::new();
        if title != expected.content.title {
            reasons.push("title");
        }
        if summary != expected.content.summary {
            reasons.push("summary");
        }
        if applicable_if != expected.content.applicable_if {
            reasons.push("applicable_if");
        }
        if not_applicable_if != expected.content.not_applicable_if {
            reasons.push("not_applicable_if");
        }
        if tags != expected.content.tags {
            reasons.push("tags");
        }
        if steps != expected.content.steps {
            reasons.push("steps");
        }
        if evidence != expected.content.evidence {
            reasons.push("evidence");
        }
        if let Some(original) = expected.extra.get("problem_v1").and_then(Value::as_str)
            && problem_v1.as_deref() != Some(original)
        {
            reasons.push("extra.problem_v1");
        }
        if !reasons.is_empty() {
            mismatches.push(format!("{id}: {}", reasons.join(",")));
        }
    }
    checks.push(check(
        "V9",
        "30-record sample matches v1 title/summary/conditions/tags/steps/evidence",
        json!({"mismatches": 0, "sampled": sample.len()}),
        json!({"mismatches": mismatches.len(), "details": mismatches}),
        mismatches.is_empty(),
    ));

    // V10: API keys round-trip.
    let mut valid_keys = 0;
    let mut key_errors = Vec::new();
    for key in &plan.active_api_keys {
        let row: Option<(String, Vec<u8>)> =
            sqlx::query_as("SELECT secret_hash, secret_ciphertext FROM api_keys WHERE id = $1")
                .bind(&key.key_id)
                .fetch_optional(&mut *conn)
                .await?;
        let Some((secret_hash, ciphertext)) = row else {
            key_errors.push(format!("{}: missing", key.key_id));
            continue;
        };
        let decrypted = ctx
            .config
            .secret_key
            .as_ref()
            .and_then(|secret| decrypt_secret(secret, &ciphertext).ok())
            .and_then(|plaintext| String::from_utf8(plaintext).ok());
        let usable = secret_hash == key.key_hash
            && decrypted
                .as_deref()
                .map(|plaintext| sha256_hex(plaintext) == secret_hash)
                .unwrap_or(false);
        if usable {
            valid_keys += 1;
        } else {
            key_errors.push(format!("{}: hash/decrypt mismatch", key.key_id));
        }
    }
    checks.push(check(
        "V10",
        "every v1 API key is usable (hash + decrypt round-trip)",
        json!(plan.active_api_keys.len()),
        json!({"valid": valid_keys, "errors": key_errors}),
        valid_keys == plan.active_api_keys.len(),
    ));

    // V11: lexical or vector search smoke test. It needs committed rows, so
    // `run` evaluates it after commit (and skips it for dry runs).
    checks.push(if include_search {
        search_check(ctx).await?
    } else {
        check(
            "V11",
            "search smoke (20 titles, top-3 >= 90%)",
            json!("enabled after the migration transaction commits"),
            json!("skipped: rows are not committed yet"),
            true,
        )
    });

    // V12: oversized records.
    let oversized: Vec<String> =
        sqlx::query_scalar("SELECT id FROM records WHERE size_bytes > 16384 ORDER BY id")
            .fetch_all(&mut *conn)
            .await?;
    checks.push(check(
        "V12",
        "records with size_bytes > 16384",
        json!([]),
        json!(oversized),
        oversized.is_empty(),
    ));

    let counts = json!({
        "v1_users": data.users.len(),
        "tombstones": plan.counts.tombstones_created,
        "v1_records": plan.counts.v1_records,
        "records_migrated": plan.counts.records_migrated,
        "records_excluded_attestation_only": plan.counts.records_excluded_attestation_only,
        "v1_unreferenced_verify_refute": plan.counts.v1_unreferenced_verify_refute,
        "v1_referenced_verify_refute": plan.counts.v1_referenced_verify_refute,
        "votes_total": plan.counts.votes_total,
        "votes_kept": plan.counts.votes_kept,
        "votes_dropped": plan.counts.votes_dropped,
        "verify_pairs": plan.counts.verify_pairs,
        "attestation_conflicts": plan.counts.attestation_conflicts,
        "attestations_expected": expected_attestations,
        "links_kept": plan.counts.links_kept,
        "links_added": plan.counts.links_added,
        "links_dropped": plan.counts.links_dropped,
        "links_expected": plan.counts.expected_links,
        "records_with_embedding": plan.counts.records_with_embedding,
        "v1_vectors": plan.counts.v1_vectors,
        "oversized_records": plan.counts.oversized_records,
    });

    Ok(VerifyReport { checks, counts })
}

fn verify_actor(user_id: &str) -> RequestActor {
    RequestActor {
        actor: Actor {
            user_id: user_id.to_owned().into(),
            banned: false,
            is_platform_admin: false,
            restriction: None,
        },
        credential: Credential::Session {
            session_id: format!("migrate-v1-verify:{user_id}"),
        },
        client: None,
        default_space_id: None,
    }
}

/// V11: for up to 20 random published records, search with the record title as
/// its author and require the record in the top 3 at least 90% of the time.
///
/// Records whose title is shared with another record are excluded: v1 contains
/// eval batches with up to 72 identical titles, where "find this exact record
/// by its title" is ambiguous by construction rather than a search failure.
pub async fn search_check(ctx: &AppCtx) -> Result<CheckResult> {
    // Only records the author can actually read: search as the author cannot
    // return a record in a personal/org space the author does not belong to.
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT r.id, r.title, r.author_id FROM records r \
         JOIN spaces s ON s.id = r.space_id \
         WHERE r.status = 'published' \
           AND NOT EXISTS (SELECT 1 FROM records d WHERE d.title = r.title AND d.id <> r.id) \
           AND ( \
             s.kind = 'commons' \
             OR (s.kind = 'personal' AND s.owner_user_id = r.author_id) \
             OR (s.kind = 'org' AND EXISTS ( \
                 SELECT 1 FROM org_members m \
                 WHERE m.org_id = s.owner_org_id AND m.user_id = r.author_id)) \
         ) ORDER BY md5(r.id) LIMIT 20",
    )
    .fetch_all(&ctx.pool)
    .await?;

    let mode = if ctx.embedder.is_some() {
        "embedding"
    } else {
        "lexical"
    };
    let mut hits = 0usize;
    let mut misses = Vec::new();
    for (id, title, author_id) in &rows {
        let actor = verify_actor(author_id);
        let response = knowledge::search(
            ctx,
            &actor,
            SearchParams {
                query: title.clone(),
                scope: Scope::All,
                space: None,
                tags: Vec::new(),
                target_product: None,
                target_component: None,
                limit: 3,
            },
        )
        .await?;
        if response.results.iter().any(|hit| hit.id == *id) {
            hits += 1;
        } else {
            misses.push(id.clone());
        }
    }

    let sampled = rows.len();
    let hit_rate = if sampled == 0 {
        1.0
    } else {
        hits as f64 / sampled as f64
    };
    let pass = hit_rate >= 0.90;
    Ok(check(
        "V11",
        "search smoke (20 titles, top-3 >= 90%)",
        json!({"sample": sampled, "top3_hit_rate": ">= 0.90"}),
        json!({
            "mode": mode,
            "sampled": sampled,
            "hits": hits,
            "hit_rate": hit_rate,
            "misses": misses,
        }),
        pass,
    ))
}

/// Replace (or append) one check in a report, keeping the V11 slot in order.
pub fn replace_check(report: &mut VerifyReport, result: CheckResult) {
    if let Some(existing) = report.checks.iter_mut().find(|check| check.id == result.id) {
        *existing = result;
    } else {
        report.checks.push(result);
    }
}
