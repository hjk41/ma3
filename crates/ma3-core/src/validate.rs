//! Input validation, size limits, canonical JSON and search text.
//!
//! All limits are measured in Unicode scalar values (`chars`), except the
//! record size limit which counts UTF-8 bytes of the canonical JSON.

use std::collections::HashSet;
use std::fmt;
use std::ops::Deref;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::model::{LinkKind, RecordContent, RecordId};

/// Hard upper bound on the canonical record body, excluding links.
pub const MAX_RECORD_BYTES: usize = 16_384;

/// Maximum number of entries in `applicable_if` / `not_applicable_if`.
pub const MAX_CONDITIONS: usize = 20;
/// Maximum length of one condition.
pub const MAX_CONDITION_CHARS: usize = 500;
/// Maximum number of tags.
pub const MAX_TAGS: usize = 20;
/// Maximum length of one normalized tag.
pub const MAX_TAG_CHARS: usize = 50;
/// Maximum number of steps.
pub const MAX_STEPS: usize = 50;
/// Maximum length of one step action.
pub const MAX_STEP_ACTION_CHARS: usize = 500;
/// Maximum length of one step detail.
pub const MAX_STEP_DETAIL_CHARS: usize = 2_000;
/// Maximum number of evidence entries.
pub const MAX_EVIDENCE: usize = 30;
/// Maximum length of one evidence summary.
pub const MAX_EVIDENCE_SUMMARY_CHARS: usize = 2_000;
/// Maximum number of links.
pub const MAX_LINKS: usize = 20;
/// Maximum length of a target product name.
pub const MAX_TARGET_PRODUCT_CHARS: usize = 100;

static USERNAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9_-]{1,38}$").expect("valid username regex"));
static ORG_SLUG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{1,38}$").expect("valid slug regex"));

/// One validation failure.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct FieldError {
    pub field: String,
    pub message: String,
}

impl FieldError {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

impl std::error::Error for FieldError {}

/// A record that passed validation.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedContent {
    pub content: RecordContent,
}

impl ValidatedContent {
    /// Canonical JSON of the record body (links excluded), keys sorted.
    pub fn canonical_json(&self) -> String {
        canonical_content_json(&self.content)
    }
}

impl Deref for ValidatedContent {
    type Target = RecordContent;

    fn deref(&self) -> &Self::Target {
        &self.content
    }
}

impl AsRef<RecordContent> for ValidatedContent {
    fn as_ref(&self) -> &RecordContent {
        &self.content
    }
}

/// Validate and normalize user-supplied content.
///
/// Every rule is checked and all failures are returned, not just the first.
pub fn validate_content(content: &RecordContent) -> Result<ValidatedContent, Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut normalized = content.clone();

    let title_len = char_count(&content.title);
    if !(5..=300).contains(&title_len) {
        errors.push(FieldError::new("title", "must be 5..=300 characters"));
    }

    let summary_len = char_count(&content.summary);
    if !(20..=4_000).contains(&summary_len) {
        errors.push(FieldError::new("summary", "must be 20..=4000 characters"));
    }

    check_conditions("applicable_if", &content.applicable_if, &mut errors);
    check_conditions("not_applicable_if", &content.not_applicable_if, &mut errors);

    if content.tags.len() > MAX_TAGS {
        errors.push(FieldError::new(
            "tags",
            format!("must contain at most {MAX_TAGS} items"),
        ));
    }
    let mut seen_tags = HashSet::new();
    let mut tags = Vec::with_capacity(content.tags.len());
    for (index, tag) in content.tags.iter().enumerate() {
        let normalized_tag = tag.trim().to_lowercase();
        if normalized_tag.is_empty() {
            errors.push(FieldError::new(
                format!("tags[{index}]"),
                "must not be empty",
            ));
            continue;
        }
        if char_count(&normalized_tag) > MAX_TAG_CHARS {
            errors.push(FieldError::new(
                format!("tags[{index}]"),
                format!("must be at most {MAX_TAG_CHARS} characters"),
            ));
        }
        if seen_tags.insert(normalized_tag.clone()) {
            tags.push(normalized_tag);
        }
    }
    normalized.tags = tags;

    if content.steps.len() > MAX_STEPS {
        errors.push(FieldError::new(
            "steps",
            format!("must contain at most {MAX_STEPS} items"),
        ));
    }
    for (index, step) in content.steps.iter().enumerate() {
        let action_len = char_count(&step.action);
        if !(1..=MAX_STEP_ACTION_CHARS).contains(&action_len) {
            errors.push(FieldError::new(
                format!("steps[{index}].action"),
                format!("must be 1..={MAX_STEP_ACTION_CHARS} characters"),
            ));
        }
        if let Some(detail) = &step.detail
            && char_count(detail) > MAX_STEP_DETAIL_CHARS
        {
            errors.push(FieldError::new(
                format!("steps[{index}].detail"),
                format!("must be at most {MAX_STEP_DETAIL_CHARS} characters"),
            ));
        }
    }

    if content.evidence.len() > MAX_EVIDENCE {
        errors.push(FieldError::new(
            "evidence",
            format!("must contain at most {MAX_EVIDENCE} items"),
        ));
    }
    for (index, evidence) in content.evidence.iter().enumerate() {
        let summary_len = char_count(&evidence.summary);
        if !(1..=MAX_EVIDENCE_SUMMARY_CHARS).contains(&summary_len) {
            errors.push(FieldError::new(
                format!("evidence[{index}].summary"),
                format!("must be 1..={MAX_EVIDENCE_SUMMARY_CHARS} characters"),
            ));
        }
    }

    if content.links.len() > MAX_LINKS {
        errors.push(FieldError::new(
            "links",
            format!("must contain at most {MAX_LINKS} items"),
        ));
    }
    let mut seen_links: HashSet<(LinkKind, RecordId)> = HashSet::new();
    for (index, link) in content.links.iter().enumerate() {
        if !seen_links.insert((link.kind, link.target_id.clone())) {
            errors.push(FieldError::new(format!("links[{index}]"), "duplicate link"));
        }
    }

    if let Some(target) = &content.target {
        let product_len = char_count(&target.product);
        if !(1..=MAX_TARGET_PRODUCT_CHARS).contains(&product_len) {
            errors.push(FieldError::new(
                "target.product",
                format!("must be 1..={MAX_TARGET_PRODUCT_CHARS} characters"),
            ));
        }
    }

    let canonical = canonical_content_json(&normalized);
    if canonical.len() > MAX_RECORD_BYTES {
        errors.push(FieldError::new(
            "record",
            format!("canonical body must be at most {MAX_RECORD_BYTES} bytes"),
        ));
    }

    if errors.is_empty() {
        Ok(ValidatedContent {
            content: normalized,
        })
    } else {
        Err(errors)
    }
}

/// Normalize content the same way [`validate_content`] does, but without any
/// length or count limits.
///
/// Used by one-time importers (v1 migration) where the source data predates
/// the v2 limits. Tags are still trimmed, lowercased and de-duplicated so the
/// stored representation matches what a normal write would produce.
pub fn build_lenient(content: &RecordContent) -> ValidatedContent {
    let mut normalized = content.clone();
    let mut seen_tags = HashSet::new();
    let mut tags = Vec::with_capacity(content.tags.len());
    for tag in &content.tags {
        let normalized_tag = tag.trim().to_lowercase();
        if normalized_tag.is_empty() {
            continue;
        }
        if seen_tags.insert(normalized_tag.clone()) {
            tags.push(normalized_tag);
        }
    }
    normalized.tags = tags;
    ValidatedContent {
        content: normalized,
    }
}

/// Size of the canonical record body in bytes (links excluded).
pub fn size_bytes(content: &ValidatedContent) -> usize {
    content.canonical_json().len()
}

/// Hex SHA-256 of the canonical record body.
///
/// Links are excluded: this hash tracks the text that embeddings are built
/// from, so adding or removing links must not mark an embedding stale.
pub fn content_hash(content: &ValidatedContent) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.canonical_json().as_bytes());
    hex::encode(hasher.finalize())
}

/// The document text used for both trigram search and embeddings.
pub fn search_text(content: &ValidatedContent) -> String {
    let content = &content.content;
    let mut lines = vec![content.title.clone(), content.summary.clone()];

    if !content.applicable_if.is_empty() {
        lines.push(format!("Applies if: {}", content.applicable_if.join(" | ")));
    }
    if !content.not_applicable_if.is_empty() {
        lines.push(format!("Not if: {}", content.not_applicable_if.join(" | ")));
    }
    if !content.tags.is_empty() {
        lines.push(format!("Tags: {}", content.tags.join(", ")));
    }
    if let Some(target) = &content.target
        && !target.product.is_empty()
    {
        let rendered = match target.component.as_deref() {
            Some(component) if !component.is_empty() => {
                format!("{}/{}", target.product, component)
            }
            _ => target.product.clone(),
        };
        lines.push(format!("Target: {rendered}"));
    }

    let environment = flatten_environment(&content.environment);
    if !environment.is_empty() {
        let rendered = environment
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        lines.push(format!("Env: {rendered}"));
    }

    lines.join("\n")
}

/// Trim surrounding whitespace and lowercase a local login username.
pub fn normalize_username(username: &str) -> String {
    username.trim().to_lowercase()
}

/// Validate a local login username (`^[a-z0-9][a-z0-9_-]{1,38}$`).
pub fn validate_username(username: &str) -> Result<(), FieldError> {
    if USERNAME_RE.is_match(username) {
        Ok(())
    } else {
        Err(FieldError::new(
            "username",
            "must match ^[a-z0-9][a-z0-9_-]{1,38}$",
        ))
    }
}

/// Validate an organization slug (`^[a-z0-9][a-z0-9-]{1,38}$`).
pub fn validate_org_slug(slug: &str) -> Result<(), FieldError> {
    if ORG_SLUG_RE.is_match(slug) {
        Ok(())
    } else {
        Err(FieldError::new(
            "slug",
            "must match ^[a-z0-9][a-z0-9-]{1,38}$",
        ))
    }
}

fn check_conditions(field: &str, items: &[String], errors: &mut Vec<FieldError>) {
    if items.len() > MAX_CONDITIONS {
        errors.push(FieldError::new(
            field,
            format!("must contain at most {MAX_CONDITIONS} items"),
        ));
    }
    for (index, item) in items.iter().enumerate() {
        if char_count(item) > MAX_CONDITION_CHARS {
            errors.push(FieldError::new(
                format!("{field}[{index}]"),
                format!("must be at most {MAX_CONDITION_CHARS} characters"),
            ));
        }
    }
}

fn char_count(value: &str) -> usize {
    value.chars().count()
}

fn canonical_content_json(content: &RecordContent) -> String {
    let mut value = serde_json::to_value(content).unwrap_or(Value::Null);
    if let Some(object) = value.as_object_mut() {
        object.remove("links");
    }
    let mut out = String::new();
    write_canonical(&value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(boolean) => out.push_str(if *boolean { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(string) => {
            out.push_str(&serde_json::to_string(string).unwrap_or_default());
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                if let Some(value) = map.get(key) {
                    write_canonical(value, out);
                }
            }
            out.push('}');
        }
    }
}

fn flatten_environment(map: &Map<String, Value>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (key, value) in map {
        flatten_environment_value(key, value, &mut out);
    }
    out.sort_by(|left, right| left.0.cmp(&right.0));
    out
}

fn flatten_environment_value(prefix: &str, value: &Value, out: &mut Vec<(String, String)>) {
    match value {
        Value::Object(map) => {
            for (key, nested) in map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_environment_value(&path, nested, out);
            }
        }
        Value::Null => {}
        Value::String(string) => out.push((prefix.to_owned(), string.clone())),
        Value::Array(_) | Value::Bool(_) | Value::Number(_) => {
            out.push((
                prefix.to_owned(),
                serde_json::to_string(value).unwrap_or_default(),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Evidence, EvidenceKind, Outcome, Step, Target};

    fn base() -> RecordContent {
        RecordContent {
            title: "A useful title".to_owned(),
            summary: "This summary is long enough to pass validation.".to_owned(),
            outcome: Outcome::Resolved,
            ..RecordContent::default()
        }
    }

    #[test]
    fn valid_content_passes_and_normalizes_tags() {
        let mut content = base();
        content.tags = vec![" Node ".to_owned(), "node".to_owned(), "NPM".to_owned()];
        let valid = validate_content(&content).expect("valid");
        assert_eq!(valid.tags, vec!["node", "npm"]);
    }

    #[test]
    fn title_and_summary_boundaries() {
        let mut content = base();
        content.title = "1234".to_owned();
        content.summary = "1234567890123456789".to_owned();
        let errors = validate_content(&content).expect_err("invalid");
        assert!(errors.iter().any(|error| error.field == "title"));
        assert!(errors.iter().any(|error| error.field == "summary"));

        content.title = "12345".to_owned();
        content.summary = "12345678901234567890".to_owned();
        assert!(validate_content(&content).is_ok());

        content.title = "x".repeat(300);
        content.summary = "x".repeat(4_000);
        assert!(validate_content(&content).is_ok());

        content.title = "x".repeat(301);
        content.summary = "x".repeat(4_001);
        assert!(validate_content(&content).is_err());
    }

    #[test]
    fn collects_all_errors() {
        let content = RecordContent {
            title: "x".to_owned(),
            summary: "short".to_owned(),
            outcome: Outcome::Info,
            applicable_if: vec!["x".repeat(501)],
            tags: vec!["".to_owned()],
            steps: vec![Step {
                action: String::new(),
                detail: Some("d".repeat(2_001)),
            }],
            evidence: vec![Evidence {
                kind: EvidenceKind::Log,
                summary: String::new(),
                reference: None,
            }],
            target: Some(Target {
                product: String::new(),
                component: None,
            }),
            ..RecordContent::default()
        };
        let errors = validate_content(&content).expect_err("invalid");
        for field in [
            "title",
            "summary",
            "applicable_if[0]",
            "tags[0]",
            "steps[0].action",
            "steps[0].detail",
            "evidence[0].summary",
            "target.product",
        ] {
            assert!(
                errors.iter().any(|error| error.field == field),
                "missing error for {field}: {errors:?}"
            );
        }
    }

    #[test]
    fn count_limits() {
        let mut content = base();
        content.applicable_if = vec!["ok".to_owned(); MAX_CONDITIONS + 1];
        assert!(validate_content(&content).is_err());

        let mut content = base();
        content.tags = (0..=MAX_TAGS).map(|index| format!("t{index}")).collect();
        assert!(validate_content(&content).is_err());

        let mut content = base();
        content.steps = (0..=MAX_STEPS)
            .map(|_| Step {
                action: "do it".to_owned(),
                detail: None,
            })
            .collect();
        assert!(validate_content(&content).is_err());

        let mut content = base();
        content.evidence = (0..=MAX_EVIDENCE)
            .map(|_| Evidence {
                kind: EvidenceKind::Test,
                summary: "ok".to_owned(),
                reference: None,
            })
            .collect();
        assert!(validate_content(&content).is_err());
    }

    #[test]
    fn duplicate_links_are_rejected() {
        let mut content = base();
        let link = crate::model::LinkSpec {
            kind: LinkKind::DerivedFrom,
            target_id: RecordId::new("vk_one"),
        };
        content.links = vec![link.clone(), link];
        let errors = validate_content(&content).expect_err("duplicate");
        assert!(errors.iter().any(|error| error.field == "links[1]"));
    }

    #[test]
    fn size_limit_is_enforced_and_links_are_excluded() {
        let mut content = base();
        content.summary = "x".repeat(4_000);
        let valid = validate_content(&content).expect("valid");
        assert!(size_bytes(&valid) <= MAX_RECORD_BYTES);

        let mut content = base();
        content.environment.insert(
            "big".to_owned(),
            Value::String("x".repeat(MAX_RECORD_BYTES)),
        );
        let errors = validate_content(&content).expect_err("too big");
        assert!(errors.iter().any(|error| error.field == "record"));

        let mut content = base();
        content.links = (0..MAX_LINKS)
            .map(|index| crate::model::LinkSpec {
                kind: LinkKind::DerivedFrom,
                target_id: RecordId::new(format!("vk_{index}_{}", "x".repeat(1_000))),
            })
            .collect();
        assert!(validate_content(&content).is_ok());
    }

    #[test]
    fn canonical_json_sorts_keys() {
        let mut content = base();
        content
            .environment
            .insert("z_key".to_owned(), Value::String("z".to_owned()));
        content
            .environment
            .insert("a_key".to_owned(), Value::String("a".to_owned()));
        let valid = validate_content(&content).expect("valid");
        let json = valid.canonical_json();
        assert!(json.find("\"a_key\"").unwrap() < json.find("\"z_key\"").unwrap());
        assert!(!json.contains("\"links\""));
    }

    #[test]
    fn content_hash_is_stable_and_hex() {
        let content = base();
        let valid = validate_content(&content).expect("valid");
        let hash = content_hash(&valid);
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_eq!(
            hash,
            content_hash(&validate_content(&content).expect("valid"))
        );
    }

    #[test]
    fn search_text_format() {
        let mut content = base();
        content.applicable_if = vec!["on linux".to_owned(), "with node".to_owned()];
        content.not_applicable_if = vec!["on windows".to_owned()];
        content.tags = vec!["node".to_owned(), "npm".to_owned()];
        content.target = Some(Target {
            product: "node".to_owned(),
            component: Some("npm".to_owned()),
        });
        content
            .environment
            .insert("os".to_owned(), Value::String("linux".to_owned()));
        content
            .environment
            .insert("versions".to_owned(), serde_json::json!({"node": "20"}));
        let text = search_text(&validate_content(&content).expect("valid"));
        assert_eq!(
            text,
            "A useful title\nThis summary is long enough to pass validation.\n\
             Applies if: on linux | with node\nNot if: on windows\n\
             Tags: node, npm\nTarget: node/npm\nEnv: os=linux; versions.node=20"
        );
    }

    #[test]
    fn search_text_omits_empty_sections() {
        let text = search_text(&validate_content(&base()).expect("valid"));
        assert_eq!(
            text,
            "A useful title\nThis summary is long enough to pass validation."
        );
    }

    #[test]
    fn build_lenient_normalizes_tags_without_limits() {
        let mut content = base();
        content.title = "x".repeat(10_000);
        content.summary = "y".repeat(50_000);
        content.applicable_if = vec!["z".repeat(10_000); 100];
        content.tags = vec![
            " Node ".to_owned(),
            "node".to_owned(),
            "".to_owned(),
            "NPM".to_owned(),
        ];
        let lenient = build_lenient(&content);
        assert_eq!(lenient.tags, vec!["node", "npm"]);
        assert_eq!(lenient.title.len(), 10_000);
        assert_eq!(lenient.summary.len(), 50_000);
        assert_eq!(lenient.applicable_if.len(), 100);
    }

    #[test]
    fn username_and_slug_rules() {
        assert_eq!(normalize_username("  Alice_01 "), "alice_01");
        assert!(validate_username("alice_01").is_ok());
        assert!(validate_username("a1").is_ok());
        assert!(validate_username("a").is_err());
        assert!(validate_username("Alice").is_err());
        assert!(validate_username("1alice").is_ok());
        assert!(validate_username(&"x".repeat(39)).is_ok());
        assert!(validate_username(&"x".repeat(40)).is_err());
        assert!(validate_org_slug("acme-team").is_ok());
        assert!(validate_org_slug("acme_team").is_err());
        assert!(validate_org_slug("Acme").is_err());
    }
}
