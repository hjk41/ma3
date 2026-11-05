//! Crawler policy (architecture §10, L3-10).
//!
//! User agents on the disallowed list are refused on every route. The edge
//! deployment also blocks them in Caddy (`deploy/rust/caddy-bots.caddy`), but
//! the application enforces the same rule so direct instances behave alike.

use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// User-agent substrings always denied. Matching is case-insensitive.
pub const DISALLOWED_CRAWLERS: &[&str] = &[
    "gptbot",
    "claudebot",
    "ccbot",
    "google-extended",
    "applebot-extended",
    "bytespider",
    "meta-externalagent",
];

/// Whether `user_agent` belongs to a disallowed crawler.
pub fn is_disallowed(user_agent: &str) -> bool {
    let lower = user_agent.to_ascii_lowercase();
    DISALLOWED_CRAWLERS
        .iter()
        .any(|crawler| lower.contains(crawler))
}

/// Reject disallowed crawlers before any route handler runs.
pub async fn block_disallowed(req: Request, next: Next) -> Response {
    let blocked = req
        .headers()
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_disallowed);
    if blocked {
        return (StatusCode::FORBIDDEN, "crawler access is not permitted").into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_disallowed_agents_case_insensitively() {
        assert!(is_disallowed("Mozilla/5.0 (compatible; GPTBot/1.0)"));
        assert!(is_disallowed("CCBot/2.0"));
        assert!(is_disallowed("Google-Extended"));
        assert!(!is_disallowed("Mozilla/5.0 (compatible; Googlebot/2.1)"));
        assert!(!is_disallowed("OAI-SearchBot/1.0"));
        assert!(!is_disallowed("Claude-SearchBot/1.0"));
    }
}
