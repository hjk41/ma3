//! Application error model shared by services, MCP and web (architecture §6.4).
//!
//! Every variant maps to a stable wire `code()` that MCP returns in
//! `structuredContent.error.code` and web pages use for messages.

use ma3_core::policy::Denied;
use ma3_core::secrets::FieldFinding;
use ma3_core::validate::FieldError;
use serde::{Deserialize, Serialize};

/// A candidate returned with `duplicate_suspected` or `similar` hints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SimilarRecord {
    pub id: String,
    pub title: String,
    pub similarity: f64,
}

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("authentication required")]
    Unauthenticated,
    #[error("forbidden")]
    Forbidden,
    #[error("account suspended")]
    AccountSuspended,
    #[error("not found")]
    NotFound,
    #[error("credential is read-only")]
    ReadOnlyCredential,
    #[error("organization is read-only")]
    OrgReadOnly,
    #[error("invalid state: {0}")]
    InvalidState(String),
    #[error("validation failed")]
    Validation(Vec<FieldError>),
    #[error("a similar record already exists")]
    DuplicateSuspected(Vec<SimilarRecord>),
    #[error("secret detected")]
    SecretDetected(Vec<FieldFinding>),
    #[error("quota exceeded: {0}")]
    QuotaExceeded(String),
    #[error("seats exhausted: {0}")]
    SeatsExhausted(String),
    #[error("rate limited")]
    RateLimited { retry_after_secs: u64 },
    #[error("invalid link: {0}")]
    InvalidLink(String),
    #[error("idempotency key reused with different content")]
    IdempotencyConflict,
    #[error("conflict: {0}")]
    Conflict(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl AppError {
    /// Stable wire code (architecture §6.4).
    pub fn code(&self) -> &'static str {
        match self {
            AppError::Unauthenticated => "unauthenticated",
            AppError::Forbidden | AppError::AccountSuspended => "forbidden",
            AppError::NotFound => "not_found",
            AppError::ReadOnlyCredential => "read_only_credential",
            AppError::OrgReadOnly => "org_read_only",
            AppError::InvalidState(_) => "invalid_state",
            AppError::Validation(_) => "validation_failed",
            AppError::DuplicateSuspected(_) => "duplicate_suspected",
            AppError::SecretDetected(_) => "secret_detected",
            AppError::QuotaExceeded(_) => "quota_exceeded",
            AppError::SeatsExhausted(_) => "seats_exhausted",
            AppError::RateLimited { .. } => "rate_limited",
            AppError::InvalidLink(_) => "invalid_link",
            AppError::IdempotencyConflict => "idempotency_conflict",
            AppError::Conflict(_) => "conflict",
            AppError::Internal(_) => "internal",
        }
    }
}

impl From<Denied> for AppError {
    fn from(denied: Denied) -> Self {
        match denied {
            Denied::NotFound => AppError::NotFound,
            Denied::Forbidden => AppError::Forbidden,
            Denied::ReadOnlyCredential => AppError::ReadOnlyCredential,
            Denied::OrgReadOnly => AppError::OrgReadOnly,
            Denied::InvalidState => {
                AppError::InvalidState("action not allowed in this state".into())
            }
        }
    }
}

impl From<sqlx::Error> for AppError {
    fn from(error: sqlx::Error) -> Self {
        AppError::Internal(error.into())
    }
}

pub type AppResult<T> = Result<T, AppError>;
