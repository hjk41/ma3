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
        let text = format!("{}: {}. {}", self.code, self.message, self.hint);
        json!({
            "isError": true,
            "content": [{"type": "text", "text": text}],
            "structuredContent": {"error": error},
        })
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
                    .map(|error| format!("{}: {}", error.field, error.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                format!("Fix these fields and retry: {details}.")
            }
            AppError::DuplicateSuspected(similar) => {
                candidates = similar.clone();
                "Call ma3_attest on one of the candidates, or retry with confirm_new=true if your record is genuinely different."
                    .to_owned()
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
