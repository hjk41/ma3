//! The authenticated caller of a request (MCP or web).
//!
//! Produced by `ma3-web` middleware from a session cookie, OAuth access token
//! or API key (architecture §8), consumed by every service in `ma3-app`.

use ma3_core::policy::Actor;

/// Which credential authenticated the request (stored as `credential_id` for audit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credential {
    /// Browser session (`sessions.id_hash` is never exposed; `session_id` is an opaque audit id).
    Session { session_id: String },
    /// MCP OAuth access token belonging to an `oauth_grants` row.
    OAuth { grant_id: String },
    /// API key (`api_keys.id`).
    ApiKey { key_id: String },
}

impl Credential {
    /// Value written to `records.credential_id` / `attestations.credential_id`.
    pub fn audit_id(&self) -> String {
        match self {
            Credential::Session { session_id } => format!("session:{session_id}"),
            Credential::OAuth { grant_id } => format!("oauth:{grant_id}"),
            Credential::ApiKey { key_id } => format!("key:{key_id}"),
        }
    }
}

/// Authenticated request context.
#[derive(Debug, Clone)]
pub struct RequestActor {
    /// Policy-level actor (user id, banned, platform admin, API key restriction).
    pub actor: Actor,
    pub credential: Credential,
    /// MCP `clientInfo.name@version` when known (stored as `records.client`).
    pub client: Option<String>,
    /// Credential-level default write space (API key / OAuth grant). `None`
    /// for browser sessions (L1-18).
    pub default_space_id: Option<String>,
}

impl RequestActor {
    pub fn user_id(&self) -> &str {
        self.actor.user_id.as_str()
    }

    /// Refuse work for suspended accounts with a stable `forbidden` code and a
    /// message the client can show to the user.
    pub fn ensure_active(&self) -> crate::error::AppResult<()> {
        if self.actor.banned {
            Err(crate::error::AppError::AccountSuspended)
        } else {
            Ok(())
        }
    }
}
