//! Secret detection rules.
//!
//! Detection is deliberately conservative: broad patterns are only applied in
//! contexts where they are meaningful, and overlapping matches are resolved in
//! favour of the earliest, longest, most specific rule.

use std::collections::HashMap;
use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::validate::ValidatedContent;

/// A kind of secret recognized by the scanner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum SecretCategory {
    PrivateKey,
    AwsKey,
    AliyunKey,
    GoogleKey,
    GithubToken,
    SlackToken,
    OpenAiKey,
    AnthropicKey,
    Ma3Key,
    UrlCredential,
    HighEntropyAssignment,
}

impl SecretCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrivateKey => "PrivateKey",
            Self::AwsKey => "AwsKey",
            Self::AliyunKey => "AliyunKey",
            Self::GoogleKey => "GoogleKey",
            Self::GithubToken => "GithubToken",
            Self::SlackToken => "SlackToken",
            Self::OpenAiKey => "OpenAiKey",
            Self::AnthropicKey => "AnthropicKey",
            Self::Ma3Key => "Ma3Key",
            Self::UrlCredential => "UrlCredential",
            Self::HighEntropyAssignment => "HighEntropyAssignment",
        }
    }

    const fn priority(self) -> u8 {
        match self {
            Self::PrivateKey => 0,
            Self::AwsKey => 1,
            Self::AliyunKey => 1,
            Self::GoogleKey => 1,
            Self::GithubToken => 1,
            Self::SlackToken => 1,
            Self::AnthropicKey => 1,
            Self::OpenAiKey => 2,
            Self::Ma3Key => 1,
            Self::UrlCredential => 3,
            Self::HighEntropyAssignment => 4,
        }
    }
}

impl fmt::Display for SecretCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A secret found in a piece of text. Offsets are UTF-8 byte offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Finding {
    pub category: SecretCategory,
    pub start: usize,
    pub end: usize,
}

/// A secret found in a specific field of validated record content.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FieldFinding {
    pub field_path: String,
    pub category: SecretCategory,
}

static RULES: LazyLock<Vec<(SecretCategory, Regex)>> = LazyLock::new(|| {
    let mut rules = vec![
        (
            SecretCategory::PrivateKey,
            Regex::new(r"-----BEGIN (?:RSA|EC|OPENSSH|PGP)?\s*PRIVATE KEY-----")
                .expect("valid private key regex"),
        ),
        (
            SecretCategory::AwsKey,
            Regex::new(r"AKIA[0-9A-Z]{16}").expect("valid aws key regex"),
        ),
        (
            SecretCategory::AliyunKey,
            Regex::new(r"LTAI[0-9A-Za-z]{12,20}").expect("valid aliyun key regex"),
        ),
        (
            SecretCategory::GoogleKey,
            Regex::new(r"AIza[0-9A-Za-z_-]{35}").expect("valid google key regex"),
        ),
        (
            SecretCategory::GithubToken,
            Regex::new(r"gh[pousr]_[0-9A-Za-z]{36,}").expect("valid github token regex"),
        ),
        (
            SecretCategory::SlackToken,
            Regex::new(r"xox[baprs]-[0-9A-Za-z-]{10,}").expect("valid slack token regex"),
        ),
        (
            SecretCategory::AnthropicKey,
            Regex::new(r"sk-ant-[A-Za-z0-9_-]{16,}").expect("valid anthropic key regex"),
        ),
        (
            SecretCategory::OpenAiKey,
            Regex::new(r"sk-[A-Za-z0-9_-]{16,}").expect("valid openai key regex"),
        ),
        (
            SecretCategory::Ma3Key,
            Regex::new(r"ma3k_[0-9A-Za-z]{20,}").expect("valid ma3 key regex"),
        ),
        (
            SecretCategory::UrlCredential,
            Regex::new(r"\w+://[^:\s]+:[^@\s]{6,}@").expect("valid url credential regex"),
        ),
    ];
    rules.sort_by_key(|(category, _)| category.priority());
    rules
});

static ASSIGNMENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:password|passwd|secret|token|api_key|apikey|access_key)\s*[=:]\s*["']?([A-Za-z0-9+/=_.:@-]{20,})"#,
    )
    .expect("valid high entropy assignment regex")
});

/// Scan `text` for secrets.
pub fn scan(text: &str) -> Vec<Finding> {
    let mut raw: Vec<(Finding, u8)> = Vec::new();

    for (category, regex) in RULES.iter() {
        for matched in regex.find_iter(text) {
            raw.push((
                Finding {
                    category: *category,
                    start: matched.start(),
                    end: matched.end(),
                },
                category.priority(),
            ));
        }
    }

    for captures in ASSIGNMENT_RE.captures_iter(text) {
        let Some(value) = captures.get(1) else {
            continue;
        };
        if value.as_str().chars().count() < 20 {
            continue;
        }
        if shannon_entropy(value.as_str()) < 3.5 {
            continue;
        }
        raw.push((
            Finding {
                category: SecretCategory::HighEntropyAssignment,
                start: value.start(),
                end: value.end(),
            },
            SecretCategory::HighEntropyAssignment.priority(),
        ));
    }

    raw.sort_by(|left, right| {
        left.0
            .start
            .cmp(&right.0.start)
            .then_with(|| right.0.end.cmp(&left.0.end))
            .then_with(|| left.1.cmp(&right.1))
    });

    let mut selected = Vec::new();
    let mut last_end = 0usize;
    for (finding, _) in raw {
        if finding.start >= last_end {
            last_end = finding.end;
            selected.push(finding);
        }
    }
    selected
}

/// Redact every detected secret, returning the new text and the findings.
pub fn redact(text: &str) -> (String, Vec<Finding>) {
    let findings = scan(text);
    if findings.is_empty() {
        return (text.to_owned(), findings);
    }

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for finding in &findings {
        out.push_str(&text[cursor..finding.start]);
        out.push_str("[REDACTED:");
        out.push_str(finding.category.as_str());
        out.push(']');
        cursor = finding.end;
    }
    out.push_str(&text[cursor..]);
    (out, findings)
}

/// Scan every string field of validated content.
pub fn scan_content(content: &ValidatedContent) -> Vec<FieldFinding> {
    let mut out = Vec::new();
    let value = &content.content;

    scan_field(&mut out, "title", &value.title);
    scan_field(&mut out, "summary", &value.summary);

    for (index, item) in value.applicable_if.iter().enumerate() {
        scan_field(&mut out, &format!("applicable_if[{index}]"), item);
    }
    for (index, item) in value.not_applicable_if.iter().enumerate() {
        scan_field(&mut out, &format!("not_applicable_if[{index}]"), item);
    }
    for (index, tag) in value.tags.iter().enumerate() {
        scan_field(&mut out, &format!("tags[{index}]"), tag);
    }
    for (index, step) in value.steps.iter().enumerate() {
        scan_field(&mut out, &format!("steps[{index}].action"), &step.action);
        if let Some(detail) = &step.detail {
            scan_field(&mut out, &format!("steps[{index}].detail"), detail);
        }
    }
    for (index, evidence) in value.evidence.iter().enumerate() {
        scan_field(
            &mut out,
            &format!("evidence[{index}].summary"),
            &evidence.summary,
        );
        if let Some(reference) = &evidence.reference {
            scan_field(&mut out, &format!("evidence[{index}].reference"), reference);
        }
    }
    if let Some(target) = &value.target {
        scan_field(&mut out, "target.product", &target.product);
        if let Some(component) = &target.component {
            scan_field(&mut out, "target.component", component);
        }
    }
    scan_environment(
        &mut out,
        "environment",
        &Value::Object(value.environment.clone()),
    );

    out
}

fn scan_field(out: &mut Vec<FieldFinding>, field_path: &str, text: &str) {
    for finding in scan(text) {
        out.push(FieldFinding {
            field_path: field_path.to_owned(),
            category: finding.category,
        });
    }
}

fn scan_environment(out: &mut Vec<FieldFinding>, prefix: &str, value: &Value) {
    match value {
        Value::String(string) => scan_field(out, prefix, string),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                scan_environment(out, &format!("{prefix}[{index}]"), item);
            }
        }
        Value::Object(map) => {
            for (key, nested) in map {
                scan_environment(out, &format!("{prefix}.{key}"), nested);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn shannon_entropy(value: &str) -> f64 {
    let mut counts: HashMap<char, usize> = HashMap::new();
    let mut total = 0usize;
    for ch in value.chars() {
        *counts.entry(ch).or_insert(0) += 1;
        total += 1;
    }
    if total == 0 {
        return 0.0;
    }
    let total = total as f64;
    counts
        .values()
        .map(|&count| {
            let probability = count as f64 / total;
            -probability * probability.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Outcome, RecordContent, Step};
    use crate::validate::validate_content;

    fn categories(text: &str) -> Vec<SecretCategory> {
        scan(text)
            .into_iter()
            .map(|finding| finding.category)
            .collect()
    }

    #[test]
    fn detects_private_keys() {
        let text = "-----BEGIN RSA PRIVATE KEY-----\nMIIE...";
        assert_eq!(categories(text), vec![SecretCategory::PrivateKey]);
        assert_eq!(
            scan("-----BEGIN PRIVATE KEY-----")
                .first()
                .map(|finding| finding.category),
            Some(SecretCategory::PrivateKey)
        );
    }

    #[test]
    fn detects_cloud_and_platform_tokens() {
        let cases = [
            ("AKIAIOSFODNN7EXAMPLE", SecretCategory::AwsKey),
            ("LTAI5tAbCdEfGhIjKlMn", SecretCategory::AliyunKey),
            (
                "AIzaSyA1234567890abcdefghijklmnopqrstuv",
                SecretCategory::GoogleKey,
            ),
            (
                "ghp_1234567890abcdefghijklmnopqrstuvwxyz",
                SecretCategory::GithubToken,
            ),
            ("xoxb-1234567890-abcdefghij", SecretCategory::SlackToken),
            ("sk-1234567890abcdefghijklmnop", SecretCategory::OpenAiKey),
            (
                "sk-ant-api03-1234567890abcdefghijklmnop",
                SecretCategory::AnthropicKey,
            ),
            (
                "ma3k_1234567890abcdefghijklmnopqrst",
                SecretCategory::Ma3Key,
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(categories(text), vec![expected], "sample: {text}");
        }
    }

    #[test]
    fn detects_url_credentials() {
        let text = "postgres://admin:hunter2pass@db.internal:5432/ma3";
        assert_eq!(categories(text), vec![SecretCategory::UrlCredential]);
    }

    #[test]
    fn detects_high_entropy_assignments() {
        let text = "api_key = \"aB3dE5gH7jK9mN1pQ3sT5v\"";
        assert_eq!(
            categories(text),
            vec![SecretCategory::HighEntropyAssignment]
        );
        let text = "DB_PASSWORD='Zx9Yw8Vu7Ts6Rq5Po4Nm3Lk2'";
        assert_eq!(
            categories(text),
            vec![SecretCategory::HighEntropyAssignment]
        );
    }

    #[test]
    fn low_entropy_assignments_are_not_flagged() {
        assert!(scan("password=aaaaaaaaaaaaaaaaaaaaaaaa").is_empty());
    }

    #[test]
    fn false_positive_samples_do_not_match() {
        let samples = [
            "0123456789abcdef0123456789abcdef01234567",
            "550e8400-e29b-41d4-a716-446655440000",
            "sk-short",
            "the word password without a value",
            "https://example.com/path",
            "token: ${TOKEN}",
            "QWxhZGRpbjpvcGVuIHNlc2FtZQ==",
        ];
        for sample in samples {
            assert!(
                scan(sample).is_empty(),
                "unexpected finding in {sample:?}: {:?}",
                scan(sample)
            );
        }
    }

    #[test]
    fn redaction_replaces_with_category_tag() {
        let text = "token=AKIAIOSFODNN7EXAMPLE and done";
        let (redacted, findings) = redact(text);
        assert_eq!(findings.len(), 1);
        assert_eq!(redacted, "token=[REDACTED:AwsKey] and done");
    }

    #[test]
    fn redaction_handles_multiple_and_utf8() {
        let text = "前缀 AKIAIOSFODNN7EXAMPLE 中间 ma3k_1234567890abcdefghijklmnop 后缀";
        let (redacted, findings) = redact(text);
        assert_eq!(findings.len(), 2);
        assert!(redacted.contains("[REDACTED:AwsKey]"));
        assert!(redacted.contains("[REDACTED:Ma3Key]"));
        assert!(redacted.starts_with("前缀 "));
        assert!(redacted.ends_with(" 后缀"));
    }

    #[test]
    fn scan_content_reports_field_paths() {
        let content = RecordContent {
            title: "Leaked AKIAIOSFODNN7EXAMPLE here".to_owned(),
            summary: "This summary is long enough to pass validation.".to_owned(),
            outcome: Outcome::Info,
            applicable_if: vec![
                "fine".to_owned(),
                "also fine".to_owned(),
                "ma3k_1234567890abcdefghijklmnop".to_owned(),
            ],
            steps: vec![Step {
                action: "run sk-1234567890abcdefghijklmnop".to_owned(),
                detail: Some("xoxb-1234567890-abcdefghij".to_owned()),
            }],
            environment: serde_json::json!({
                "token": "LTAI5tAbCdEfGhIjKlMn",
                "nested": {"password": "AKIAIOSFODNN7EXAMPLE"}
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
            ..RecordContent::default()
        };
        let valid = validate_content(&content).expect("valid");
        let findings = scan_content(&valid);
        let fields: Vec<_> = findings
            .iter()
            .map(|finding| finding.field_path.as_str())
            .collect();
        assert!(fields.contains(&"title"));
        assert!(fields.contains(&"applicable_if[2]"));
        assert!(fields.contains(&"steps[0].action"));
        assert!(fields.contains(&"steps[0].detail"));
        assert!(fields.contains(&"environment.token"));
        assert!(fields.contains(&"environment.nested.password"));
    }
}
