//! Tool execution errors (`result.isError = true`) and their hints.

use ma3_app::error::{AppError, SimilarRecord};
use serde_json::{Value, json};

/// A MCP tool-level error (architecture §6.4).
#[derive(Debug, Clone)]
pub struct ToolError {
    pub code: String,
    pub message: String,
    pub field: Option<String>,
    pub hint: String,
    pub candidates: Vec<SimilarRecord>,
}

impl ToolError {
    /// Render the MCP `result` object for an error.
    pub fn into_result(self) -> Value {
        let mut error = json!({
            "code": self.code,
            "message": self.message,
            "hint": self.hint,
        });
        if let Some(field) = &self.field {
            error["field"] = Value::String(field.clone());
        }
        if !self.candidates.is_empty() {
            error["candidates"] = serde_json::to_value(&self.candidates).unwrap_or(Value::Null);
        }
        json!({
            "isError": true,
            "content": [{"type": "text", "text": self.text()}],
            "structuredContent": {"error": error},
        })
    }

    /// Plain text that must stand on its own: many clients show the model only
    /// `content[].text`, not `structuredContent`. The hint carries the details
    /// (candidate list, per-field validation errors) as well.
    fn text(&self) -> String {
        if self.hint.is_empty() {
            format!("{}: {}", self.code, self.message)
        } else {
            format!("{}: {}\n{}", self.code, self.message, self.hint)
        }
    }
}

impl From<AppError> for ToolError {
    fn from(error: AppError) -> Self {
        let code = error.code().to_owned();
        let message = error.to_string();
        let mut field = None;
        let mut candidates = Vec::new();
        let hint = match &error {
            AppError::Unauthenticated => {
                "Send Authorization: Bearer <API key or OAuth access token>.".to_owned()
            }
            AppError::Forbidden => {
                "You do not have access to this record or space; search for records you can read."
                    .to_owned()
            }
            AppError::AccountSuspended => {
                "This account is suspended; contact support to restore access.".to_owned()
            }
            AppError::NotFound => {
                "Check the id and your access; call ma3_search to find records you can read."
                    .to_owned()
            }
            AppError::ReadOnlyCredential => {
                "This credential is read-only; use a write-capable API key or OAuth.".to_owned()
            }
            AppError::OrgReadOnly => {
                "The organization space is read-only until billing is resolved; reads and exports still work."
                    .to_owned()
            }
            AppError::InvalidState(message) => {
                format!("The record is not in a state that allows this action ({message}).")
            }
            AppError::Validation(errors) => {
                field = errors.first().map(|error| error.field.clone());
                let details = errors
                    .iter()
                    .map(|error| format!("- {}: {}", error.field, error.message))
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("Fix these fields and retry:\n{details}")
            }
            AppError::DuplicateSuspected(similar) => {
                candidates = similar.clone();
                let details = similar
                    .iter()
                    .map(|record| format!("- {} ({:.2}) {}", record.id, record.similarity, record.title))
                    .collect::<Vec<_>>()
                    .join("\n");
                format!(
                    "Candidates:\n{details}\nCall ma3_attest on one of the candidates, or retry with confirm_new=true if your record is genuinely different."
                )
            }
            AppError::SecretDetected(findings) => {
                field = findings.first().map(|finding| finding.field_path.clone());
                let paths = findings
                    .iter()
                    .map(|finding| format!("{} ({})", finding.field_path, finding.category))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("Remove or redact secrets in these fields: {paths}.")
            }
            AppError::QuotaExceeded(message) => {
                format!("{message}; free space or wait for the quota window to reset.")
            }
            AppError::SeatsExhausted(message) => message.clone(),
            AppError::RateLimited {
                retry_after_secs,
            } => format!("Retry after {retry_after_secs} seconds."),
            AppError::InvalidLink(message) => {
                format!("{message}; check the target id with ma3_get or ma3_search.")
            }
            AppError::IdempotencyConflict => {
                "Reuse the same idempotency_key only with identical content, or use a new key."
                    .to_owned()
            }
            AppError::Conflict(message) => {
                format!("{message}; retry with different arguments.")
            }
            AppError::Internal(_) => "Retry later; if it persists, check server status.".to_owned(),
        };
        Self {
            code,
            message,
            field,
            hint,
            candidates,
        }
    }
}

/// Build the migration error for a v1 tool name (architecture §6.4).
pub fn renamed(tool: &str, base_url: &str) -> Option<ToolError> {
    let (mapping, replacement) = match tool {
        "ma3_context" => (Some("ma3_search"), None),
        "ma3_locate_by_id" => (Some("ma3_get"), None),
        "ma3_report" => (Some("ma3_write"), None),
        "ma3_feedback" => (Some("ma3_attest"), None),
        "ma3_publish_record" | "ma3_patch_record" | "ma3_delete_record" => {
            (Some("ma3_manage"), None)
        }
        "ma3_doctor" => (Some("ma3_whoami"), None),
        "ma3_case" => (
            None,
            Some("use record links (derived_from / supersedes) and ma3_attest instead"),
        ),
        "ma3_validate" => (
            None,
            Some("validation happens automatically inside ma3_write; just call ma3_write"),
        ),
        "ma3_list_drafts" => (
            None,
            Some("ma3_search with scope=private lists your pending and published records"),
        ),
        "ma3_review_record" => (
            None,
            Some("there is no review queue; use ma3_attest to confirm or refute"),
        ),
        "ma3_restore_record" => (
            None,
            Some("deleted records cannot be restored; write a new record with supersedes"),
        ),
        "ma3_list_my_writes" => (
            None,
            Some("ma3_search with scope=private finds your records"),
        ),
        _ => return None,
    };
    let base = base_url.trim_end_matches('/');
    let (message, hint) = match mapping {
        Some(new_name) => (
            format!("{tool} has been renamed to {new_name}."),
            format!("Use {new_name} instead. See {base}/connect."),
        ),
        None => (
            format!("{tool} was removed in ma3 2.0."),
            format!(
                "{}; see {base}/connect.",
                replacement.unwrap_or("use the current ma3 tools")
            ),
        ),
    };
    Some(ToolError {
        code: "tool_renamed".to_owned(),
        message,
        field: None,
        hint,
        candidates: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use ma3_core::validate::FieldError;

    use super::*;

    fn text(error: AppError) -> String {
        let result = ToolError::from(error).into_result();
        result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    #[test]
    fn duplicate_text_lists_candidates_before_the_hint() {
        let rendered = text(AppError::DuplicateSuspected(vec![SimilarRecord {
            id: "vk_abc123".to_owned(),
            title: "Reset the shared test database".to_owned(),
            similarity: 0.9123,
        }]));
        assert!(rendered.contains("- vk_abc123 (0.91) Reset the shared test database"));
        assert!(rendered.contains("Call ma3_attest on one of the candidates"));
        assert!(rendered.find("- vk_abc123").unwrap() < rendered.find("Call ma3_attest").unwrap());
    }

    #[test]
    fn validation_text_lists_every_field_error() {
        let rendered = text(AppError::Validation(vec![
            FieldError::new("title", "must be at least 5 characters"),
            FieldError::new("outcome", "unknown variant"),
        ]));
        assert!(rendered.contains("- title: must be at least 5 characters"));
        assert!(rendered.contains("- outcome: unknown variant"));
    }

    #[test]
    fn actionable_errors_carry_their_detail_in_text() {
        assert!(
            text(AppError::RateLimited {
                retry_after_secs: 42
            })
            .contains("42 seconds")
        );
        assert!(
            text(AppError::InvalidLink(
                "target vk_missing not found".to_owned()
            ))
            .contains("target vk_missing not found")
        );
        assert!(
            text(AppError::QuotaExceeded("daily write limit 20".to_owned()))
                .contains("daily write limit 20")
        );
        let renamed = renamed("ma3_report", "https://ma3.test")
            .unwrap()
            .into_result();
        let renamed = renamed["content"][0]["text"].as_str().unwrap();
        assert!(renamed.contains("ma3_write"));
    }
}
