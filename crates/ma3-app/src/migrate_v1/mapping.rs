//! Pure v1 → v2 field mapping rules (v1-migration.md §3.1, §3.3, §3.4).

use std::str::FromStr;

use chrono::{DateTime, NaiveDateTime, Utc};
use ma3_core::model::{Evidence, EvidenceKind, Outcome, RecordContent, Step, Target};
use serde_json::{Map, Value};

/// Model whose vectors are migrated (v1-migration.md §3.3, §5).
pub const V1_EMBEDDING_MODEL: &str = "qwen3.7-text-embedding-flash";
/// Dimensions of the migrated vectors.
pub const V1_EMBEDDING_DIMENSIONS: i32 = 1024;

const SENTENCE_ENDINGS: &[char] = &['。', '．', '.', '!', '?', '！', '？'];
const TITLE_LIMIT: usize = 300;

/// Parse a v1 TEXT timestamp. v1 writes RFC 3339, but older rows may use the
/// SQLite-style `YYYY-MM-DD HH:MM:SS` form.
pub fn parse_ts(raw: &str) -> Option<DateTime<Utc>> {
    let raw = raw.trim();
    if let Ok(parsed) = DateTime::parse_from_rfc3339(raw) {
        return Some(parsed.with_timezone(&Utc));
    }
    for format in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(raw, format) {
            return Some(DateTime::from_naive_utc_and_offset(naive, Utc));
        }
    }
    None
}

/// Map a free-text v1 outcome to a v2 enum, first match wins (§3.4).
pub fn map_outcome(raw: &str) -> Outcome {
    let value = raw.to_lowercase();
    let groups: &[(&[&str], Outcome)] = &[
        (
            &[
                "fail",
                "block",
                "not_impl",
                "dead",
                "abandon",
                "reject",
                "unsupported",
                "cannot",
                "impossible",
            ],
            Outcome::DeadEnd,
        ),
        (
            &[
                "partial",
                "workaround",
                "mitigat",
                "limit",
                "pending",
                "caveat",
            ],
            Outcome::Workaround,
        ),
        (
            &[
                "resolv", "success", "fix", "verif", "repair", "configur", "complet", "deploy",
                "restor", "migrat", "install", "working", "done", "pass",
            ],
            Outcome::Resolved,
        ),
    ];
    for (needles, outcome) in groups {
        if needles.iter().any(|needle| value.contains(needle)) {
            return *outcome;
        }
    }
    Outcome::Info
}

/// Truncate a v1 problem to the v2 title limit (§3.3).
///
/// Returns the title and whether it was truncated. The last sentence-ending
/// punctuation inside the limit is preferred; otherwise the text is hard-cut
/// to `limit - 1` characters and an ellipsis is appended so the result still
/// fits in 300 characters.
pub fn truncate_title(problem: &str) -> (String, bool) {
    let chars: Vec<char> = problem.chars().collect();
    if chars.len() <= TITLE_LIMIT {
        return (problem.to_owned(), false);
    }
    let cut = chars
        .iter()
        .take(TITLE_LIMIT)
        .enumerate()
        .filter(|(_, ch)| SENTENCE_ENDINGS.contains(ch))
        .map(|(index, _)| index + 1)
        .next_back();
    if let Some(end) = cut {
        (chars[..end].iter().collect(), true)
    } else {
        let mut title: String = chars[..TITLE_LIMIT - 1].iter().collect();
        title.push('…');
        (title, true)
    }
}

/// Read an optional string field from a JSON object.
pub fn string_field(payload: &Value, key: &str) -> Option<String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// Read an array of strings from a JSON object.
pub fn string_array(payload: &Value, key: &str) -> Vec<String> {
    payload
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| match item {
                    Value::String(value) => Some(value.clone()),
                    Value::Null => None,
                    other => Some(other.to_string()),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Read a JSON object field (or an empty map).
pub fn object_field(payload: &Value, key: &str) -> Map<String, Value> {
    payload
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// Map v1 `actions[]` to v2 steps.
pub fn steps_from_payload(payload: &Value) -> Vec<Step> {
    payload
        .get("actions")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    let action = string_field(item, "action").unwrap_or_default();
                    let detail =
                        string_field(item, "rationale").or_else(|| string_field(item, "note"));
                    Step { action, detail }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Map v1 `evidence[]` to v2 evidence entries.
pub fn evidence_from_payload(payload: &Value) -> Vec<Evidence> {
    payload
        .get("evidence")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(evidence_item).collect())
        .unwrap_or_default()
}

fn evidence_item(item: &Value) -> Evidence {
    let kind = string_field(item, "kind")
        .and_then(|raw| EvidenceKind::from_str(&raw).ok())
        .unwrap_or(EvidenceKind::Observation);
    let summary = string_field(item, "summary")
        .or_else(|| string_field(item, "note"))
        .or_else(|| string_field(item, "text"))
        .unwrap_or_default();
    let reference = string_field(item, "ref").or_else(|| string_field(item, "reference"));
    Evidence {
        kind,
        summary,
        reference,
    }
}

/// Evidence as stored on an attestation (same shape as `records.evidence`).
pub fn evidence_json(payload: &Value) -> Value {
    serde_json::to_value(evidence_from_payload(payload)).unwrap_or_else(|_| Value::Array(vec![]))
}

/// Build the v2 environment object, folding v1 `versions` in.
pub fn environment_from_payload(payload: &Value) -> Map<String, Value> {
    let mut environment = object_field(payload, "environment");
    if let Some(versions) = payload.get("versions").filter(|value| !value.is_null()) {
        environment.insert("versions".to_owned(), versions.clone());
    }
    environment
}

/// Target product/component, preferring the nested `target` object.
pub fn target_from_payload(payload: &Value) -> Option<Target> {
    let nested = payload.get("target").and_then(Value::as_object);
    let product = nested
        .and_then(|target| target.get("product"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| string_field(payload, "target_product"));
    let component = nested
        .and_then(|target| target.get("component"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| string_field(payload, "target_component"));
    product.map(|product| Target { product, component })
}

/// Build the normalized v2 record content for one v1 record.
pub fn record_content(
    problem: &str,
    result_summary: &str,
    outcome: Outcome,
    payload: &Value,
) -> RecordContent {
    let (title, _) = truncate_title(problem);
    RecordContent {
        title,
        summary: result_summary.to_owned(),
        outcome,
        applicable_if: string_array(payload, "applicable_if"),
        not_applicable_if: string_array(payload, "not_applicable_if"),
        steps: steps_from_payload(payload),
        evidence: evidence_from_payload(payload),
        tags: string_array(payload, "tags"),
        target: target_from_payload(payload),
        environment: environment_from_payload(payload),
        links: Vec::new(),
    }
}

/// Note used by an attestation generated from a verify/refute record.
pub fn attestation_note(
    verify_problem: &str,
    target_problem: &str,
    summary: &str,
) -> Option<String> {
    let prefix = verify_problem.trim() != target_problem.trim();
    match (prefix, summary.trim().is_empty()) {
        (true, true) => Some(verify_problem.to_owned()),
        (true, false) => Some(format!("{verify_problem}\n{summary}")),
        (false, true) => None,
        (false, false) => Some(summary.to_owned()),
    }
}

/// Normalize a v1 display name into a v2 handle candidate.
pub fn handle_candidate(display_name: &str) -> Option<String> {
    let normalized = display_name.trim().to_lowercase();
    ma3_core::validate::validate_handle(&normalized)
        .ok()
        .map(|()| normalized)
}

/// Slugify a v1 organization name.
pub fn slug_candidate(name: &str) -> Option<String> {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in name.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.len() > 39 {
        slug.truncate(39);
        while slug.ends_with('-') {
            slug.pop();
        }
    }
    ma3_core::validate::validate_org_slug(&slug)
        .ok()
        .map(|()| slug)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_groups_are_checked_in_order() {
        assert_eq!(map_outcome("Failed to start"), Outcome::DeadEnd);
        assert_eq!(map_outcome("PARTIAL fix"), Outcome::Workaround);
        assert_eq!(map_outcome("Resolved after restart"), Outcome::Resolved);
        assert_eq!(map_outcome("just notes"), Outcome::Info);
        assert_eq!(
            map_outcome("cannot resolve; blocked"),
            Outcome::DeadEnd,
            "first group wins even when a later word matches"
        );
    }

    #[test]
    fn title_truncates_at_sentence_punctuation() {
        let mut problem = "a".repeat(280);
        problem.push('。');
        problem.push_str(&"b".repeat(40));
        let (title, truncated) = truncate_title(&problem);
        assert!(truncated);
        assert_eq!(title.chars().count(), 281);
        assert!(title.ends_with('。'));
    }

    #[test]
    fn title_hard_cut_stays_within_limit() {
        let problem = "c".repeat(350);
        let (title, truncated) = truncate_title(&problem);
        assert!(truncated);
        assert_eq!(title.chars().count(), 300);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn short_title_is_unchanged() {
        let (title, truncated) = truncate_title("short");
        assert!(!truncated);
        assert_eq!(title, "short");
    }

    #[test]
    fn payload_mapping_handles_nested_and_flat_fields() {
        let payload = serde_json::json!({
            "target": {"product": "node", "component": "npm"},
            "target_product": "ignored",
            "versions": {"node": "20"},
            "environment": {"os": "linux"},
            "actions": [{"action": "run", "rationale": "why", "ref": "ref-1"}],
            "evidence": [{"kind": "log", "summary": "log", "ref": "r"}],
            "tags": [" Node ", "node", "NPM"],
        });
        let target = target_from_payload(&payload).expect("target");
        assert_eq!(target.product, "node");
        assert_eq!(target.component.as_deref(), Some("npm"));
        let environment = environment_from_payload(&payload);
        assert_eq!(environment.get("os"), Some(&Value::String("linux".into())));
        assert!(environment.contains_key("versions"));
        let steps = steps_from_payload(&payload);
        assert_eq!(steps[0].action, "run");
        assert_eq!(steps[0].detail.as_deref(), Some("why"));
        let evidence = evidence_from_payload(&payload);
        assert_eq!(evidence[0].kind, EvidenceKind::Log);
        assert_eq!(evidence[0].reference.as_deref(), Some("r"));
        assert_eq!(string_array(&payload, "tags"), [" Node ", "node", "NPM"]);
    }

    #[test]
    fn attestation_note_prefixes_different_problem() {
        assert_eq!(
            attestation_note("new problem", "old problem", "summary").as_deref(),
            Some("new problem\nsummary")
        );
        assert_eq!(
            attestation_note("same", "same", "summary").as_deref(),
            Some("summary")
        );
    }

    #[test]
    fn handles_and_slugs() {
        assert_eq!(handle_candidate("Alice_01").as_deref(), Some("alice_01"));
        assert_eq!(handle_candidate("张三"), None);
        assert_eq!(slug_candidate("Houdu Team").as_deref(), Some("houdu-team"));
        assert_eq!(slug_candidate("张三"), None);
    }
}
