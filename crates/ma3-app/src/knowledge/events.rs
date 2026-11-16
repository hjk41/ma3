//! Usage-event recording for the feedback loop (architecture §6.2, §7.4).
//!
//! Recording is best-effort: failures are logged and never fail or slow the
//! operation that produced the event.

use chrono::Duration as ChronoDuration;
use ma3_core::secrets;
use ma3_store::repo::usage_events::{self, NewUsageEvent};
use serde_json::{Value, json};

use crate::actor::{Credential, RequestActor};
use crate::context::AppCtx;

/// A follow-up action that can be linked to a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowupKind {
    Get,
    Confirm,
    Refute,
    Write,
}

impl FollowupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FollowupKind::Get => "get",
            FollowupKind::Confirm => "confirm",
            FollowupKind::Refute => "refute",
            FollowupKind::Write => "write",
        }
    }

    /// Whether inference requires the record to be in the search results.
    fn requires_record(self) -> bool {
        !matches!(self, FollowupKind::Write)
    }
}

/// Browser sessions come from pages; everything else is an MCP credential.
fn source_for(who: &RequestActor) -> &'static str {
    match &who.credential {
        Credential::Session { .. } => "web",
        Credential::OAuth { .. } | Credential::ApiKey { .. } => "mcp",
    }
}

/// Link and record a get / confirm / refute / write event.
///
/// An explicit `search_id` is used only when it belongs to the caller; otherwise
/// the service falls back to the latest matching search inside ten minutes.
pub async fn record_followup(
    ctx: &AppCtx,
    who: &RequestActor,
    kind: FollowupKind,
    search_id: Option<&str>,
    record_id: Option<&str>,
) {
    if let Err(error) = try_record_followup(ctx, who, kind, search_id, record_id).await {
        tracing::warn!(
            error = %error,
            kind = kind.as_str(),
            "failed to record usage event; continuing"
        );
    }
}

async fn try_record_followup(
    ctx: &AppCtx,
    who: &RequestActor,
    kind: FollowupKind,
    search_id: Option<&str>,
    record_id: Option<&str>,
) -> ma3_store::Result<()> {
    let now = ctx.clock.now();
    let credential = who.credential.audit_id();
    let mut linked = None;
    let mut inferred = false;

    if let Some(explicit) = search_id.filter(|id| !id.trim().is_empty()) {
        linked = usage_events::link_explicit(&ctx.pool, explicit.trim(), who.user_id(), record_id)
            .await?;
    }

    if linked.is_none() {
        let record_filter = if kind.requires_record() {
            record_id
        } else {
            None
        };
        linked = usage_events::latest_search(
            &ctx.pool,
            who.user_id(),
            Some(&credential),
            now - ChronoDuration::minutes(10),
            record_filter,
        )
        .await?;
        inferred = linked.is_some();
    }

    let (linked_search_id, rank) = match linked {
        Some(found) => (Some(found.search_id), found.rank),
        None => (None, None),
    };

    usage_events::insert(
        &ctx.pool,
        &NewUsageEvent {
            user_id: who.user_id(),
            credential_id: Some(&credential),
            source: source_for(who),
            kind: kind.as_str(),
            search_id: linked_search_id.as_deref(),
            inferred,
            record_id,
            rank,
            tool: None,
            error_code: None,
            detail: None,
            client: who.client.as_deref(),
            created_at: now,
        },
    )
    .await?;
    crate::metrics::usage_event(kind.as_str(), inferred);
    Ok(())
}

/// Record one search usage event (the query log row is written separately).
pub async fn record_search(ctx: &AppCtx, who: &RequestActor, search_id: &str, source: &str) {
    let credential = who.credential.audit_id();
    let result = usage_events::insert(
        &ctx.pool,
        &NewUsageEvent {
            user_id: who.user_id(),
            credential_id: Some(&credential),
            source,
            kind: "search",
            search_id: Some(search_id),
            inferred: false,
            record_id: None,
            rank: None,
            tool: None,
            error_code: None,
            detail: None,
            client: who.client.as_deref(),
            created_at: ctx.clock.now(),
        },
    )
    .await;
    match result {
        Ok(()) => crate::metrics::usage_event("search", false),
        Err(error) => tracing::warn!(error = %error, "failed to record search usage event"),
    }
}

/// Record an MCP tool error for an authenticated caller.
///
/// `detail` is built with [`failure_detail`] so the rejected call can be
/// replayed later; pass `None` when no arguments reached the tool.
pub async fn record_tool_error(
    ctx: &AppCtx,
    who: &RequestActor,
    tool: &str,
    error_code: &str,
    detail: Option<&Value>,
) {
    let credential = who.credential.audit_id();
    let tool: String = tool.chars().take(64).collect();
    let result = usage_events::insert(
        &ctx.pool,
        &NewUsageEvent {
            user_id: who.user_id(),
            credential_id: Some(&credential),
            source: source_for(who),
            kind: "tool_error",
            search_id: None,
            inferred: false,
            record_id: None,
            rank: None,
            tool: Some(tool.as_str()),
            error_code: Some(error_code),
            detail,
            client: who.client.as_deref(),
            created_at: ctx.clock.now(),
        },
    )
    .await;
    match result {
        Ok(()) => crate::metrics::usage_event("tool_error", false),
        Err(error) => tracing::warn!(error = %error, "failed to record tool error event"),
    }
}

/// Longest single string kept inside a stored `detail` blob.
const DETAIL_STRING_CAP: usize = 4000;
/// Largest serialized `arguments` kept inside a stored `detail` blob.
const DETAIL_BYTES_CAP: usize = 64 * 1024;

/// Build the `detail` blob stored on a `tool_error` event.
///
/// `arguments` are the rejected call's raw arguments, `errors` the field-level
/// validation problems when known. Secret-looking strings are redacted and
/// oversized payloads are truncated so the blob stays small and safe to keep.
/// The calling client is stored in the event's `client` column, not here.
pub fn failure_detail(arguments: &Value, errors: Option<Value>) -> Value {
    let mut arguments = arguments.clone();
    sanitize_value(&mut arguments);
    let arguments = match serde_json::to_vec(&arguments) {
        Ok(bytes) if bytes.len() > DETAIL_BYTES_CAP => json!({
            "_omitted": "arguments exceed 64 KiB",
            "bytes": bytes.len(),
        }),
        _ => arguments,
    };
    let mut detail = json!({"arguments": arguments});
    if let Some(errors) = errors {
        detail["errors"] = errors;
    }
    detail
}

fn sanitize_value(value: &mut Value) {
    match value {
        Value::String(text) => {
            let (redacted, _) = secrets::redact(text);
            *text = redacted.chars().take(DETAIL_STRING_CAP).collect();
        }
        Value::Array(items) => items.iter_mut().for_each(sanitize_value),
        Value::Object(map) => map.values_mut().for_each(sanitize_value),
        _ => {}
    }
}
