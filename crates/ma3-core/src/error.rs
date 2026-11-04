//! Core error types.

use crate::model::ParseError;
use crate::policy::Denied;
use crate::validate::FieldError;

/// Error type shared by the pure domain layer.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// Authorization failed.
    #[error(transparent)]
    Denied(#[from] Denied),

    /// Content failed validation. The individual failures are available here.
    #[error("validation failed")]
    Validation(Vec<FieldError>),

    /// A configuration value or combination is invalid.
    #[error("invalid configuration: {0}")]
    Config(String),

    /// A wire enum value could not be parsed.
    #[error(transparent)]
    Parse(#[from] ParseError),
}

impl CoreError {
    pub fn config(message: impl Into<String>) -> Self {
        Self::Config(message.into())
    }

    pub fn validation(errors: Vec<FieldError>) -> Self {
        Self::Validation(errors)
    }
}

impl From<Vec<FieldError>> for CoreError {
    fn from(errors: Vec<FieldError>) -> Self {
        Self::Validation(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_converts_transparently() {
        let error: CoreError = Denied::NotFound.into();
        assert_eq!(error.to_string(), "not found");
    }

    #[test]
    fn validation_keeps_field_errors() {
        let error = CoreError::validation(vec![FieldError::new("title", "bad")]);
        match error {
            CoreError::Validation(errors) => assert_eq!(errors.len(), 1),
            other => panic!("unexpected variant: {other:?}"),
        }
    }
}
