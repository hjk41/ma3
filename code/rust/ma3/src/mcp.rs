//! MCP JSON-RPC wire compatibility with the legacy Python server.
//!
//! Tool input schemas are embedded verbatim from the independent acceptance
//! artifact so tools/list and validation cannot drift from the historical
//! contract. Result shapes mirror the existing read/write projections (trust,
//! feedback, relations, case grouping, redaction) rather than a new API.
use crate::auth::{self, Actor};
use crate::billing;
use crate::embedding::content_hash;
use crate::repo::{self, SearchOptions};
use crate::server::{ApiError, AppState};
use axum::{Json, extract::State, http::{HeaderMap, HeaderValue, StatusCode, header}, response::{IntoResponse, Response}};
use chrono::{SecondsFormat, Utc};
use jsonschema::{validator_for};
use jsonschema::error::{TypeKind, ValidationErrorKind};
use secrecy::ExposeSecret;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const TOOLS_JSON: &str = include_str!("mcp_tools.json");
pub const PROTOCOL_VERSION: &str = "2025-03-26";
pub const TOOL_SCHEMA_VERSION: &str = "ma3.mcp.v2";
pub const SERVER_NAME: &str = "ma3-remote-mcp";
const CLIENT_UPDATE_URLS: &[&str] = &[
    "/client/agent-onboarding.md",
    "/client/connect.md",
    "/client/templates/ma3-agent-policy.mdc",
    "/client/templates/ma3-client.env.example",
    "/client/skills/ma3/SKILL.md",
    "/client/mcp-tools.json",
    "/client/scripts/sync_ma3_client.sh",
    "/client/scripts/sync_ma3_client.py",
    "/client/lib/ma3_sync_core.py",
    "/client/manifest.json",
];
const CLIENT_STATE_PATH: &str = ".ma3/ma3-client.json";
const SYNC_COMMAND: &str =
    "bash \"${MA3_BIN_DIR:-$HOME/.ma3/bin}/sync_ma3_client.sh\" sync";
const ACTIVE_REPORT_SUPPORT_MESSAGE: &str =
    "active records require at least one evidence item or action; use visibility=draft otherwise";
const TRUST_FIELDS: &[&str] = &[
    "task_type",
    "goal",
    "target",
    "target_product",
    "target_component",
    "environment",
    "versions",
    "tags",
    "applicable_if",
    "not_applicable_if",
    "based_on_record_ids",
    "relation_type",
    "observations",
];

pub fn tools_document_value() -> Value {
    serde_json::from_str(TOOLS_JSON).expect("embedded mcp_tools.json is valid")
}

fn sorted_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().cloned().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), sorted_value(&map[&key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_value).collect()),
        other => other.clone(),
    }
}

/// Exact bytes served by `/client/mcp-tools.json`. Python's sync client hashes
/// these bytes, so they must match the sorted/pretty serialization contract.
pub fn tools_document_bytes() -> Vec<u8> {
    let mut text = serde_json::to_string_pretty(&sorted_value(&tools_document_value()))
        .unwrap_or_else(|_| "{}".to_owned());
    text.push('\n');
    text.into_bytes()
}

pub async fn tools_json(State(_state): State<AppState>) -> axum::response::Response {
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        tools_document_bytes(),
    )
        .into_response()
}

fn tool_schema(name: &str) -> Option<Value> {
    tools_document_value()
        .get("tools")
        .and_then(Value::as_array)?
        .iter()
        .find(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
        .and_then(|tool| tool.get("inputSchema"))
        .cloned()
}

fn tool_names() -> Vec<String> {
    tools_document_value()
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

// ------------------------------------------------------------ JSON-RPC entry

pub async fn http_get() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({"detail":"SSE stream is not supported; use POST /mcp"})),
    )
        .into_response()
}

pub async fn http_info(State(state): State<AppState>) -> Json<Value> {
    let _ = state;
    Json(json!({
        "status": "ok",
        "endpoint": "/mcp",
        "transport": "streamable-http-jsonrpc",
        "methods": ["initialize", "tools/list", "tools/call", "ping"],
        "tools": tool_names(),
        "connect_url": "/client/connect.md",
        "onboarding_url": "/client/agent-onboarding.md",
    }))
}

pub async fn http_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(jsonrpc_error(
                    &Value::Null,
                    -32700,
                    "Parse error: request body is not valid JSON",
                    None,
                )),
            )
                .into_response();
        }
    };
    if let Value::Array(items) = value {
        let mut responses = Vec::new();
        for item in items {
            if let Some(response) = handle_rpc(&state, &headers, item).await {
                responses.push(response);
            }
        }
        if responses.is_empty() {
            return StatusCode::ACCEPTED.into_response();
        }
        return Json(Value::Array(responses)).into_response();
    }
    match handle_rpc(&state, &headers, value).await {
        Some(response) => response_with_status(&state, &headers, response),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

fn response_with_status(state: &AppState, headers: &HeaderMap, response: Value) -> Response {
    let error = response.get("error");
    let status_code = error
        .and_then(|error| error.get("data"))
        .and_then(|data| data.get("status_code"))
        .and_then(Value::as_i64)
        .unwrap_or(200);
    let code = error
        .and_then(|error| error.get("code"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let status = match status_code {
        401 => StatusCode::UNAUTHORIZED,
        429 => StatusCode::TOO_MANY_REQUESTS,
        _ if code == -32600 => StatusCode::BAD_REQUEST,
        _ => StatusCode::OK,
    };
    let retry_after = error
        .and_then(|error| error.get("data"))
        .and_then(|data| data.get("detail"))
        .and_then(|detail| detail.get("retry_after"))
        .and_then(Value::as_u64);
    let mut response = (status, Json(response)).into_response();
    if status == StatusCode::TOO_MANY_REQUESTS {
        if let Ok(value) = HeaderValue::from_str(&retry_after.unwrap_or(60).to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
    }
    if status == StatusCode::UNAUTHORIZED {
        let base = state
            .config
            .public_base_url
            .as_ref()
            .map(|url| url.as_str().trim_end_matches('/').to_owned())
            .or_else(|| {
                headers
                    .get(axum::http::header::HOST)
                    .and_then(|host| host.to_str().ok())
                    .map(|host| format!("http://{host}"))
            })
            .unwrap_or_else(|| "http://127.0.0.1:8000".to_owned());
        if let Ok(value) = HeaderValue::from_str(&format!(
            "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\""
        )) {
            response.headers_mut().insert(header::WWW_AUTHENTICATE, value);
        }
    }
    response
}

async fn handle_rpc(state: &AppState, headers: &HeaderMap, request: Value) -> Option<Value> {
    let Some(object) = request.as_object() else {
        return Some(jsonrpc_error(
            &Value::Null,
            -32600,
            "Invalid Request: expected a JSON object",
            None,
        ));
    };
    let id = object.get("id").cloned().unwrap_or(Value::Null);
    if !object.contains_key("id") {
        return None;
    }
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Some(jsonrpc_error(
            &id,
            -32600,
            "Invalid Request: missing required field method",
            Some(json!({"detail":"missing required field: method"})),
        ));
    };
    match method {
        "initialize" => Some(jsonrpc_result(&id, initialize_value())),
        "ping" => Some(jsonrpc_result(&id, json!({}))),
        "tools/list" => {
            let tools = tools_document_value()["tools"].clone();
            Some(jsonrpc_result(&id, json!({"tools": tools})))
        }
        "tools/call" => {
            let params = object.get("params").and_then(Value::as_object);
            let name = params
                .and_then(|params| params.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let arguments = params
                .and_then(|params| params.get("arguments"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            if name.is_empty() {
                return Some(jsonrpc_error(
                    &id,
                    -32602,
                    "Invalid params: tools/call requires a string params.name (the tool to call)",
                    Some(json!({"detail":"tools/call requires params.name"})),
                ));
            }
            if !arguments.is_object() {
                return Some(jsonrpc_error(
                    &id,
                    -32602,
                    "Invalid params: params.arguments must be a JSON object mapping field names to values",
                    Some(json!({"detail":"params.arguments must be an object"})),
                ));
            }
            let actor = match auth::resolve_actor(&state.config, &state.db, headers).await {
                Ok(actor) => actor,
                Err(error) => {
                    return Some(jsonrpc_error(
                        &id,
                        -32603,
                        "Internal error resolving credentials",
                        Some(json!({"detail": error.to_string()})),
                    ));
                }
            };
            if !actor.is_authenticated() && auth::extract_credential(headers).is_some() {
                return Some(jsonrpc_error(
                    &id,
                    -32001,
                    "Invalid credentials: the X-API-Key or MCP OAuth token is unknown, revoked, or expired. Check your MCP server API key or complete OAuth login.",
                    Some(json!({"status_code": 401})),
                ));
            }
            if !actor.is_authenticated() && name != "ma3_whoami" {
                return Some(jsonrpc_error(
                    &id,
                    -32001,
                    "authentication required: set X-API-Key (from /ui/keys/ or self-host bootstrap) or complete MCP OAuth to use ma3 tools",
                    Some(json!({"status_code": 401, "tool_name": name})),
                ));
            }
            if actor.is_authenticated() && state.config.rate_limit_enabled {
                if let Err(mut response) = admit_account(state, &actor).await {
                    if let Some(object) = response.as_object_mut() {
                        object.insert("id".to_owned(), id.clone());
                    }
                    return Some(response);
                }
            }
            if tool_schema(name).is_none() {
                return Some(jsonrpc_error(
                    &id,
                    -32601,
                    &format!("unknown tool: {name}"),
                    Some(json!({"detail": format!("unknown tool: {name}")})),
                ));
            }
            let (raw_args, report) = extract_client_report(&arguments);
            let billable = billing::BILLABLE_READ_TOOLS.contains(&name);
            let ba_id = if billable {
                billing::resolve_billing_account(state, &actor).await
            } else {
                None
            };
            if let Some(ba_id) = ba_id.as_deref() {
                if let Err(error) = billing::assert_read_allowed(state, ba_id).await {
                    return Some(http_error_to_jsonrpc(&id, error));
                }
            }
            let key_prefix = credential_prefix(headers);
            match validate_call(name, &raw_args) {
                Ok(payload) => match call_tool(
                    state,
                    &actor,
                    name,
                    &payload,
                    &report,
                    key_prefix.as_deref(),
                )
                .await
                {
                    Ok(mut result) => {
                        if let Some(ba_id) = ba_id.as_deref() {
                            let records = read_records_returned(name, &result);
                            if let Err(error) =
                                billing::record_read_usage(&state.db, ba_id, name, records, 200).await
                            {
                                tracing::warn!(error = ?error, "failed to persist read usage");
                            }
                            if let Some(structured) = result
                                .get_mut("structuredContent")
                                .and_then(Value::as_object_mut)
                            {
                                structured.insert(
                                    "quota".to_owned(),
                                    billing::quota_block(state, ba_id).await,
                                );
                            }
                        }
                        Some(jsonrpc_result(&id, result))
                    }
                    Err(error) => Some(http_error_to_jsonrpc(&id, error)),
                },
                Err(errors) => Some(validation_jsonrpc_error(&id, name, errors)),
            }
        }
        other => Some(jsonrpc_error(
            &id,
            -32601,
            &format!(
                "Method not found: {other:?}. Supported: initialize, tools/list, tools/call, ping"
            ),
            Some(json!({"method": other})),
        )),
    }
}

fn jsonrpc_result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn jsonrpc_error(id: &Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut error = json!({"code": code, "message": message});
    if let Some(data) = data {
        error["data"] = data;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": error})
}

fn initialize_value() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {
            "name": SERVER_NAME,
            "version": env!("CARGO_PKG_VERSION"),
            "skill_bundle_version": "1.6.1",
            "min_client_version": "1.0.0",
            "recommended_client_version": "1.6.1"
        },
        "instructions": "Use ma3_context before non-trivial work; ma3_report after verified outcomes. Pass client_version when known. Use ma3_validate before writes."
    })
}

fn http_error_to_jsonrpc(id: &Value, error: ApiError) -> Value {
    let code = match error.status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => -32001,
        StatusCode::NOT_FOUND => -32601,
        StatusCode::TOO_MANY_REQUESTS => -32029,
        _ => -32000,
    };
    let mut detail = json!({"status_code": error.status.as_u16(), "detail": error.detail});
    if error.status == StatusCode::TOO_MANY_REQUESTS {
        detail["detail"]["retry_after"] = json!(60);
    }
    jsonrpc_error(id, code, &status_message(&error), Some(detail))
}

fn status_message(error: &ApiError) -> String {
    match &error.detail {
        Value::String(text) => text.clone(),
        Value::Object(map) => map
            .get("message")
            .or_else(|| map.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("request failed")
            .to_owned(),
        other => other.to_string(),
    }
}

// --------------------------------------------------------------- validation

#[derive(Clone, Debug)]
struct ValidationIssue {
    kind: String,
    loc: Vec<Value>,
    msg: String,
    input: Value,
}

fn extract_client_report(arguments: &Value) -> (Value, ClientReport) {
    let mut raw = arguments.as_object().cloned().unwrap_or_default();
    let skill = raw
        .remove("client_version")
        .and_then(|value| value.as_str().map(str::to_owned))
        .filter(|value| !value.trim().is_empty());
    let tool = raw
        .remove("tool_schema_version")
        .and_then(|value| value.as_str().map(str::to_owned))
        .filter(|value| !value.trim().is_empty());
    (Value::Object(raw), ClientReport { skill, tool })
}

#[derive(Clone, Debug, Default)]
struct ClientReport {
    skill: Option<String>,
    tool: Option<String>,
}

fn validate_call(name: &str, arguments: &Value) -> Result<Value, Vec<ValidationIssue>> {
    let Some(schema) = tool_schema(name) else {
        return Err(vec![ValidationIssue {
            kind: "value_error".to_owned(),
            loc: vec![],
            msg: format!("unknown tool: {name}"),
            input: arguments.clone(),
        }]);
    };
    let validator = match validator_for(&schema) {
        Ok(validator) => validator,
        Err(error) => {
            return Err(vec![ValidationIssue {
                kind: "schema_error".to_owned(),
                loc: vec![],
                msg: error.to_string(),
                input: arguments.clone(),
            }])
        }
    };
    let mut issues: Vec<ValidationIssue> = validator
        .iter_errors(arguments)
        .map(convert_issue)
        .collect();
    if name == "ma3_report" {
        if let Some(upstream) = active_report_support_issue(arguments) {
            issues.retain(|issue| {
                !(issue.kind == "value_error" && issue.loc.is_empty())
                    && issue.kind != "any_of"
                    && issue.kind != "not"
            });
            issues.push(upstream);
        }
    }
    if issues.is_empty() {
        Ok(arguments.clone())
    } else {
        Err(issues)
    }
}

fn convert_issue(error: jsonschema::ValidationError<'_>) -> ValidationIssue {
    let path = location_to_vec(error.instance_path.as_str());
    match error.kind {
        ValidationErrorKind::Required { property } => {
            let mut loc = path;
            loc.push(property.clone());
            ValidationIssue {
                kind: "missing".to_owned(),
                loc,
                msg: "Field required".to_owned(),
                input: error.instance.into_owned(),
            }
        }
        ValidationErrorKind::AdditionalProperties { unexpected } => {
            let mut loc = path;
            loc.extend(unexpected.iter().cloned().map(Value::String));
            ValidationIssue {
                kind: "extra_forbidden".to_owned(),
                loc,
                msg: "Extra inputs are not permitted".to_owned(),
                input: error.instance.into_owned(),
            }
        }
        ValidationErrorKind::Enum { options } => ValidationIssue {
            kind: "enum".to_owned(),
            loc: path,
            msg: format!("Input should be {}", options),
            input: error.instance.into_owned(),
        },
        ValidationErrorKind::Type { kind } => ValidationIssue {
            kind: type_kind_name(&kind).to_owned(),
            loc: path,
            msg: format!("Input should be {}", type_kind_name(&kind)),
            input: error.instance.into_owned(),
        },
        ValidationErrorKind::MinLength { limit } => ValidationIssue {
            kind: "string_too_short".to_owned(),
            loc: path,
            msg: format!("String should have at least {limit} characters"),
            input: error.instance.into_owned(),
        },
        ValidationErrorKind::MaxLength { limit } => ValidationIssue {
            kind: "string_too_long".to_owned(),
            loc: path,
            msg: format!("String should have at most {limit} characters"),
            input: error.instance.into_owned(),
        },
        ValidationErrorKind::MinItems { limit } => ValidationIssue {
            kind: "too_short".to_owned(),
            loc: path,
            msg: format!("List should have at least {limit} items"),
            input: error.instance.into_owned(),
        },
        ValidationErrorKind::Minimum { limit } => ValidationIssue {
            kind: "greater_than_equal".to_owned(),
            loc: path,
            msg: format!("Input should be greater than or equal to {limit}"),
            input: error.instance.into_owned(),
        },
        ValidationErrorKind::Maximum { limit } => ValidationIssue {
            kind: "less_than_equal".to_owned(),
            loc: path,
            msg: format!("Input should be less than or equal to {limit}"),
            input: error.instance.into_owned(),
        },
        ValidationErrorKind::AnyOf | ValidationErrorKind::OneOfNotValid | ValidationErrorKind::Not { .. } => {
            ValidationIssue {
                kind: "value_error".to_owned(),
                loc: path,
                msg: error.to_string(),
                input: error.instance.into_owned(),
            }
        }
        ValidationErrorKind::Custom { message } => ValidationIssue {
            kind: "value_error".to_owned(),
            loc: path,
            msg: message,
            input: error.instance.into_owned(),
        },
        _ => ValidationIssue {
            kind: "value_error".to_owned(),
            loc: path,
            msg: error.to_string(),
            input: error.instance.into_owned(),
        },
    }
}

fn type_kind_name(kind: &TypeKind) -> String {
    format!("{kind:?}").to_ascii_lowercase()
}

fn location_to_vec(path: &str) -> Vec<Value> {
    path.split('/')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let part = part.replace("~1", "/").replace("~0", "~");
            if let Ok(index) = part.parse::<u64>() {
                Value::Number(index.into())
            } else {
                Value::String(part)
            }
        })
        .collect()
}

fn issue_to_value(issue: &ValidationIssue) -> Value {
    let url = if issue.kind == "missing" {
        json!("https://errors.pydantic.dev/2.13/v/missing")
    } else {
        Value::Null
    };
    let mut value = json!({
        "type": issue.kind,
        "loc": issue.loc,
        "msg": issue.msg,
        "input": issue.input,
    });
    if !url.is_null() {
        value["url"] = url;
    }
    value
}

fn summarize_validation_errors(tool_name: &str, issues: &[ValidationIssue]) -> String {
    let mut missing = Vec::new();
    let mut extra = Vec::new();
    let mut other = Vec::new();
    for issue in issues {
        let loc = issue
            .loc
            .iter()
            .map(|value| match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(".");
        if issue.kind == "missing" {
            missing.push(loc);
        } else if issue.kind == "extra_forbidden" {
            extra.push(loc);
        } else if loc.is_empty() {
            other.push(issue.msg.clone());
        } else {
            other.push(format!("{}: {}", loc, issue.msg));
        }
    }
    let mut parts = Vec::new();
    if !missing.is_empty() {
        parts.push(format!("missing required field(s): {}", missing.join(", ")));
    }
    if !extra.is_empty() {
        parts.push(format!("unexpected field(s): {}", extra.join(", ")));
    }
    if !other.is_empty() {
        parts.push(other.join("; "));
    }
    let prefix = if tool_name.is_empty() {
        "Invalid params".to_owned()
    } else {
        format!("Invalid params for {tool_name}")
    };
    let mut message = format!(
        "{prefix}: {}",
        if parts.is_empty() {
            "payload failed schema validation".to_owned()
        } else {
            parts.join("; ")
        }
    );
    if extra.iter().any(|field| field == "arguments") && tool_name != "ma3_validate" {
        message.push_str(&format!(
            ". Hint: {tool_name} takes a FLAT payload (the fields directly), NOT {{{tool_name}, arguments}} like ma3_validate. Move the inner fields up to the top level and retry."
        ));
    } else {
        message.push_str(". Fix these fields and retry; ma3_validate offers a dry-run check.");
    }
    message
}

fn validation_jsonrpc_error(id: &Value, tool_name: &str, issues: Vec<ValidationIssue>) -> Value {
    let message = summarize_validation_errors(tool_name, &issues);
    let errors: Vec<Value> = issues.iter().map(issue_to_value).collect();
    jsonrpc_error(
        id,
        -32602,
        &message,
        Some(json!({
            "tool_name": tool_name,
            "validation_errors": errors,
            "schema_hint": format!("See tools/list inputSchema for {tool_name}; fix each entry in validation_errors[*].loc and retry. ma3_validate offers a dry-run check.")
        })),
    )
}

fn active_report_support_issue(payload: &Value) -> Option<ValidationIssue> {
    let visibility = payload
        .get("visibility")
        .and_then(Value::as_str)
        .unwrap_or("active");
    if visibility == "draft" {
        return None;
    }
    let evidence = payload
        .get("evidence")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty());
    let actions = payload
        .get("actions")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty());
    if evidence || actions {
        return None;
    }
    Some(ValidationIssue {
        kind: "value_error".to_owned(),
        loc: vec![],
        msg: ACTIVE_REPORT_SUPPORT_MESSAGE.to_owned(),
        input: payload.clone(),
    })
}

// -------------------------------------------------------------------- assets

async fn admit_account(state: &AppState, actor: &Actor) -> Result<(), Value> {
    // Dev break-glass is never rate limited, matching the legacy behavior.
    if actor.via == "dev_api_key" {
        return Ok(());
    }
    let resolved_ba = match &actor.billing_account_id {
        Some(ba) => Some(ba.clone()),
        None => auth::billing_account_for_principal(&state.db, &actor.principal_id)
            .await
            .ok()
            .flatten(),
    };
    let account = resolved_ba
        .clone()
        .unwrap_or_else(|| actor.principal_id.clone());
    let rpm = repo::effective_rpm(
        &state.db,
        &state.config,
        &actor.principal_id,
        resolved_ba.as_deref(),
    )
    .await
    .unwrap_or(state.config.default_account_rpm);
    match state.limiter.admit(&account, rpm).await {
        Ok(admission) if admission.allowed => Ok(()),
        Ok(admission) => Err(jsonrpc_error(
            &Value::Null,
            -32029,
            "rate limit exceeded; retry after the rolling-minute window",
            Some(json!({
                "status_code": 429,
                "detail": {
                    "error": "rate_limited",
                    "message": "rate limit exceeded",
                    "retry_after": (admission.retry_after_ms + 999) / 1000,
                    "limit": admission.limit,
                    "window_ms": admission.window_ms
                }
            })),
        )),
        Err(error) => Err(jsonrpc_error(
            &Value::Null,
            -32603,
            "rate limiter unavailable",
            Some(json!({"detail": error.to_string()})),
        )),
    }
}

fn server_block(state: &AppState, report: &ClientReport) -> Value {
    let mut block = json!({
        "service_version": state.config.service_version,
        "skill_bundle_version": state.config.skill_version,
        "protocol_version": PROTOCOL_VERSION,
        "tool_schema_version": TOOL_SCHEMA_VERSION,
        "api_version": state.config.api_version,
        "min_skill_bundle_version": state.config.min_client_version,
        "min_tool_schema_version": "ma3.mcp.v1",
        "recommended_skill_bundle_version": state.config.recommended_client_version,
        "min_client_version": state.config.min_client_version,
        "recommended_client_version": state.config.recommended_client_version,
        "git_commit": state.config.git_commit,
        "deployed_at": state.started_at,
        "client_update_urls": CLIENT_UPDATE_URLS,
        "client_state_path": CLIENT_STATE_PATH,
        "sync_command": SYNC_COMMAND,
        "client_version_reported": report.skill.is_some() || report.tool.is_some(),
    });
    if let Some(skill) = &report.skill {
        block["client_version"] = json!(skill);
        block["client_skill_bundle_version"] = json!(skill);
    }
    if let Some(tool) = &report.tool {
        block["client_tool_schema_version"] = json!(tool);
    }
    let policy_breaking = report
        .skill
        .as_deref()
        .is_some_and(|skill| version_lt(skill, &state.config.min_client_version));
    let policy_refresh = report
        .skill
        .as_deref()
        .is_some_and(|skill| version_lt(skill, &state.config.skill_version));
    let policy_recommended = report
        .skill
        .as_deref()
        .is_some_and(|skill| version_lt(skill, &state.config.recommended_client_version));
    let mcp_breaking = report
        .tool
        .as_deref()
        .is_some_and(|tool| tool_schema_lt(tool, "ma3.mcp.v1"));
    let mcp_reload = report
        .tool
        .as_deref()
        .is_some_and(|tool| tool != TOOL_SCHEMA_VERSION);
    let mcp_recommended = report
        .tool
        .as_deref()
        .is_some_and(|tool| tool_schema_lt(tool, TOOL_SCHEMA_VERSION));
    let refresh_required = policy_refresh || policy_breaking;
    let reload_required = mcp_reload || mcp_breaking;
    block["policy_refresh_required"] = json!(refresh_required);
    block["mcp_reload_required"] = json!(reload_required);
    block["client_update_required"] = json!(policy_breaking || mcp_breaking);
    block["client_update_recommended"] = json!(!(policy_breaking || mcp_breaking)
        && (policy_recommended || mcp_recommended || refresh_required || reload_required));
    block
}

fn version_lt(left: &str, right: &str) -> bool {
    parse_version(left) < parse_version(right)
}

fn parse_version(value: &str) -> (u64, u64, u64) {
    let mut parts = value.split('.').take(3).map(|part| part.parse::<u64>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn tool_schema_lt(left: &str, right: &str) -> bool {
    fn number(value: &str) -> u64 {
        value.rsplit(".v").next().and_then(|n| n.parse().ok()).unwrap_or(0)
    }
    number(left) < number(right)
}

fn tool_result(structured: Value, summary: &str, state: &AppState, report: &ClientReport) -> Value {
    let body = serde_json::to_string_pretty(&structured).unwrap_or_default();
    let text = if body.is_empty() {
        summary.to_owned()
    } else {
        format!("{summary}\n\n{body}")
    };
    let mut structured = structured;
    structured["server"] = server_block(state, report);
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": structured,
        "isError": false,
    })
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

fn new_id(prefix: &str) -> String {
    repo::new_id(prefix)
}

fn redact_text(text: &str) -> String {
    // The legacy redactor removes common secret shapes before storage/read.
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let rest = &text[index..];
        if let Some(after) = rest.strip_prefix("sk-") {
            let secret_len = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .count();
            if secret_len >= 16 {
                out.push_str("[REDACTED]");
                index += 3 + secret_len;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn redact_payload(value: &mut Value) {
    match value {
        Value::String(text) => *text = redact_text(text),
        Value::Array(items) => items.iter_mut().for_each(redact_payload),
        Value::Object(map) => map.values_mut().for_each(redact_payload),
        _ => {}
    }
}

fn canonical_json(value: &Value) -> String {
    fn sort(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<_> = map.keys().cloned().collect();
                keys.sort();
                let mut out = Map::new();
                for key in keys {
                    out.insert(key.clone(), sort(&map[&key]));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sort).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&sort(value)).unwrap_or_default()
}

fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

// --------------------------------------------------------------- tool calls

fn credential_prefix(headers: &HeaderMap) -> Option<String> {
    let credential = auth::extract_credential(headers)?;
    let raw = credential.value.expose_secret();
    let count = raw.chars().count();
    if count == 0 {
        return None;
    }
    Some(if count <= 8 {
        raw.to_owned()
    } else {
        format!("{}…", raw.chars().take(4).collect::<String>())
    })
}

fn read_records_returned(name: &str, result: &Value) -> i64 {
    let structured = result.get("structuredContent").unwrap_or(&Value::Null);
    let count = match name {
        "ma3_context" => {
            let cases = structured["cases"]
                .as_array()
                .map(|cases| {
                    cases
                        .iter()
                        .map(|case| {
                            case["records"].as_array().map(Vec::len).unwrap_or(0)
                        })
                        .sum::<usize>()
                })
                .unwrap_or(0);
            let ungrouped = structured["ungrouped_records"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0);
            cases + ungrouped
        }
        "ma3_case" => structured["records"].as_array().map(Vec::len).unwrap_or(0),
        _ => 0,
    };
    count as i64
}

async fn call_tool(
    state: &AppState,
    actor: &Actor,
    name: &str,
    payload: &Value,
    report: &ClientReport,
    key_prefix: Option<&str>,
) -> Result<Value, ApiError> {
    match name {
        "ma3_validate" => validate_tool(payload, state, report),
        "ma3_doctor" => doctor(state, actor, report).await,
        "ma3_whoami" => whoami(state, actor, report).await,
        "ma3_context" => context(state, actor, payload, report).await,
        "ma3_case" => case_tool(state, actor, payload, report).await,
        "ma3_locate_by_id" => locate(state, actor, payload, report).await,
        "ma3_feedback" => feedback(state, actor, payload, report).await,
        "ma3_list_drafts" => list_drafts(state, actor, payload, report).await,
        "ma3_review_record" => review(state, actor, payload, report).await,
        "ma3_report" => report_tool(state, actor, payload, report).await,
        "ma3_list_my_writes" => my_writes(state, actor, payload, report, key_prefix).await,
        "ma3_delete_record" => delete_record(state, actor, payload, report).await,
        "ma3_publish_record" => publish_record(state, actor, payload, report).await,
        "ma3_patch_record" => patch_record(state, actor, payload, report).await,
        "ma3_restore_record" => restore_record(state, actor, payload, report).await,
        other => Err(ApiError::not_found(format!("unknown tool: {other}"))),
    }
}

fn validate_tool(payload: &Value, state: &AppState, report: &ClientReport) -> Result<Value, ApiError> {
    let tool_name = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(arguments) = payload.get("arguments") else {
        return Ok(tool_result(
            json!({"ok": false, "error": "missing_arguments"}),
            "missing arguments",
            state,
            report,
        ));
    };
    if arguments.is_null() {
        return Ok(tool_result(
            json!({"ok": false, "error": "missing_arguments"}),
            "missing arguments",
            state,
            report,
        ));
    }
    let raw = arguments.clone();
    match validate_call(tool_name, &raw) {
        Ok(_) => Ok(tool_result(
            json!({"ok": true, "tool_name": tool_name}),
            "ok",
            state,
            report,
        )),
        Err(issues) => {
            let errors: Vec<Value> = issues.iter().map(issue_to_value).collect();
            Ok(tool_result(
                json!({"ok": false, "tool_name": tool_name, "validation_errors": errors}),
                "validation failed",
                state,
                report,
            ))
        }
    }
}

async fn doctor(state: &AppState, actor: &Actor, report: &ClientReport) -> Result<Value, ApiError> {
    let records: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM records")
        .fetch_one(&state.db.pool)
        .await?;
    let active_ids: BTreeSet<String> = readable_ids(state, actor).await?;
    let active: i64 = if active_ids.is_empty() {
        0
    } else {
        let adapted = state.db.sql(&format!(
            "SELECT COUNT(*) FROM records WHERE status='active' AND library_id IN ({})",
            placeholders(active_ids.len())
        ));
        let mut query = sqlx::query_scalar(&adapted);
        for library_id in &active_ids {
            query = query.bind(library_id);
        }
        query.fetch_one(&state.db.pool).await?
    };
    let indexed: i64 = sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM record_embeddings_versioned
         WHERE model=? AND dimensions=? AND input_format=?",
    ))
    .bind(&state.config.embedding_model)
    .bind(state.config.embedding_dimensions as i64)
    .bind(crate::config::EMBEDDING_FORMAT)
    .fetch_one(&state.db.pool)
    .await?;
    let structured = json!({
        "status": "ok",
        "service_version": state.config.service_version,
        "records": records,
        "active_records": active,
        "embeddings_enabled": !state.config.disable_embeddings,
        "embeddings_indexed": indexed,
        "search_mode": if state.config.disable_embeddings { "like" } else if state.config.database_backend() == "postgresql" { "hybrid_fts_vector" } else { "vector_like" },
        "database": state.config.database_backend(),
        "vector_scan_limit": state.config.vector_scan_limit,
        "vector_scan_truncated": active > state.config.vector_scan_limit as i64,
        "pgvector_ready": false,
        "dev_auth_enabled": state.config.dev_auth,
        "tools": tool_names(),
        "billing_schema_ok": true,
    });
    Ok(tool_result(structured, "ma3 doctor: ok", state, report))
}

fn caller_summary(actor: &Actor) -> Value {
    if !actor.is_authenticated() {
        return json!({
            "type": "anonymous",
            "principal_id": "anonymous",
            "kind": "anonymous",
            "via": "anonymous",
        });
    }
    let kind = match actor.via.as_str() {
        "dev_api_key" => "dev",
        "db_api_key" | "mcp_oauth_token" => "api_key",
        "local" => "user",
        other => other,
    };
    let caller_type = match actor.via.as_str() {
        "dev_api_key" => "admin",
        "db_api_key" | "mcp_oauth_token" => "api_key",
        "local" => "user",
        _ => kind,
    };
    let mut caller = json!({
        "type": caller_type,
        "principal_id": actor.principal_id,
        "display_name": actor.display_name,
        "kind": kind,
        "via": actor.via,
        "is_admin": actor.is_admin,
    });
    if let Some(key_id) = &actor.key_id {
        caller["key_id"] = json!(key_id);
    }
    caller
}

async fn whoami(state: &AppState, actor: &Actor, report: &ClientReport) -> Result<Value, ApiError> {
    let readable_ids = readable_ids(state, actor).await?;
    let writable_ids = writable_ids(actor);
    let maintainer_ids = maintainer_ids(actor);
    let writable = library_rows(state, &writable_ids).await?;
    let readable = library_rows(state, &readable_ids).await?;
    let mut structured = json!({
        "caller": caller_summary(actor),
        "readable_library_ids": readable_ids.iter().cloned().collect::<Vec<_>>(),
        "writable_library_ids": writable_ids.iter().cloned().collect::<Vec<_>>(),
        "maintainer_library_ids": maintainer_ids.iter().cloned().collect::<Vec<_>>(),
        "writable_libraries": writable,
        "readable_libraries": readable,
        "library_selection": {
            "default_write_behavior": "new/supplement without library_id defaults to the caller's single owned personal library (DB keys only); pass library_id explicitly for public/community writes"
        },
    });
    if actor.is_authenticated() {
        if let Some(quota) = personal_quota(state, actor).await {
            structured["storage_quota"] = quota;
        }
        if let Some(ba_id) = billing::resolve_billing_account(state, actor).await {
            if let Ok(summary) = billing::billing_summary(state, &ba_id).await {
                structured["plan"] = json!({
                    "plan_code": summary["plan_code"],
                    "status": summary["status"],
                    "seats": {
                        "used": summary["seats"]["used"],
                        "included_seats": summary["seats"]["limit"],
                    },
                    "libraries": summary["libraries"],
                    "storage": summary["storage"],
                    "read_units": summary["read_units"],
                    "keys": summary["keys"],
                });
            }
        }
    }
    let summary = serde_json::to_string(&structured["caller"]).unwrap_or_default();
    Ok(tool_result(structured, &summary, state, report))
}

async fn personal_quota(state: &AppState, actor: &Actor) -> Option<Value> {
    let personal = owned_personal_libraries(state, actor).await.ok()?;
    let library_id = personal.first()?.clone();
    let (tier, limit) = storage_tier_limit(state, actor);
    let used = library_used_bytes(state, &library_id).await.ok()?;
    Some(json!({
        "library_id": library_id,
        "tier": tier,
        "used_bytes": used,
        "limit_bytes": limit,
        "remaining_bytes": (limit - used).max(0),
    }))
}

fn placeholders(count: usize) -> String {
    std::iter::repeat("?").take(count).collect::<Vec<_>>().join(",")
}

async fn readable_ids(state: &AppState, actor: &Actor) -> Result<BTreeSet<String>, ApiError> {
    if !actor.is_authenticated() {
        return Ok(BTreeSet::new());
    }
    if actor.is_admin {
        let rows = sqlx::query("SELECT id FROM libraries").fetch_all(&state.db.pool).await?;
        return Ok(rows
            .into_iter()
            .filter_map(|row| row.try_get::<String, _>("id").ok())
            .collect());
    }
    if actor.via == "db_api_key" {
        return Ok(actor.readable.clone());
    }
    let mut ids = actor.readable.clone();
    ids.extend(auth::entitled_libraries(&state.db, &actor.principal_id).await?);
    Ok(ids)
}

fn writable_ids(actor: &Actor) -> BTreeSet<String> {
    if actor.is_admin && actor.writable.is_empty() {
        BTreeSet::from([crate::schema::DEFAULT_LIBRARY_ID.to_owned()])
    } else {
        actor.writable.clone()
    }
}

fn maintainer_ids(actor: &Actor) -> BTreeSet<String> {
    if actor.is_admin && actor.maintainer.is_empty() {
        BTreeSet::from([crate::schema::DEFAULT_LIBRARY_ID.to_owned()])
    } else {
        actor.maintainer.clone()
    }
}

async fn library_rows(
    state: &AppState,
    ids: &BTreeSet<String>,
) -> Result<Vec<Value>, ApiError> {
    let mut rows = Vec::new();
    for id in ids {
        if let Some(library) = repo::library(&state.db, id).await? {
            let kind = library["kind"].as_str().unwrap_or("custom");
            rows.push(json!({
                "library_id": library["library_id"],
                "org_id": if kind == "community" { Value::Null } else { library["org_id"].clone() },
                "name": library["name"],
                "visibility": library["visibility"],
                "kind": kind,
                "owner_principal_id": library["owner_principal_id"],
                "write_buffer_hours": library["write_buffer_hours"],
                "is_personal": kind == "personal",
                "is_public_default": id == crate::schema::DEFAULT_LIBRARY_ID,
            }));
        }
    }
    Ok(rows)
}

async fn context(
    state: &AppState,
    actor: &Actor,
    payload: &Value,
    report: &ClientReport,
) -> Result<Value, ApiError> {
    let problem = payload
        .get("problem")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let max_cases = payload
        .get("max_cases")
        .and_then(Value::as_u64)
        .unwrap_or(3)
        .clamp(1, 20) as usize;
    let max_records = payload
        .get("max_records_per_case")
        .and_then(Value::as_u64)
        .unwrap_or(3)
        .clamp(1, 10) as usize;
    let include_full = payload
        .get("include_full_json")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let readable = readable_ids(state, actor).await?;
    let mut search_actor = actor.clone();
    search_actor.readable = readable.clone();
    let limit = max_cases * max_records;
    let (hits, _, _warnings) = repo::search_records_with_config(
        &state.db,
        state.embedder.as_ref(),
        &search_actor,
        SearchOptions {
            query: problem,
            limit,
            explain: false,
            vector_threshold: state.config.ranking.rel_min,
        },
        &state.config.ranking,
    )
    .await?;
    let mut hits = attach_feedback(state, hits, &actor.principal_id).await?;
    for hit in &mut hits {
        if let Some(id) = hit["id"].as_str() {
            hit["payload"] = payload_for(state, id).await?;
        }
    }
    let ids: Vec<String> = hits
        .iter()
        .filter_map(|hit| hit["id"].as_str().map(str::to_owned))
        .collect();
    let relations = record_relations(state, &ids).await?;
    let formatted: Vec<Value> = hits
        .iter()
        .map(|hit| format_record(hit, include_full, relations.get(hit["id"].as_str().unwrap_or_default())))
        .collect();
    let mut warnings = if formatted.is_empty() {
        vec!["no matching active records".to_owned()]
    } else {
        Vec::new()
    };
    warnings.extend(lineage_warnings(state, &formatted).await?);
    let mut cases: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut ungrouped = Vec::new();
    for hit in &formatted {
        match hit.get("case_id").and_then(Value::as_str) {
            Some(case_id) if !case_id.is_empty() => {
                cases.entry(case_id.to_owned()).or_default().push(hit.clone())
            }
            _ => ungrouped.push(hit.clone()),
        }
    }
    let grouped: Vec<Value> = cases
        .into_iter()
        .take(max_cases)
        .map(|(case_id, records)| json!({"case_id": case_id, "records": records.into_iter().take(max_records).collect::<Vec<_>>()}))
        .collect();
    ungrouped.truncate(max_records);
    let libraries = library_rows(state, &readable).await?;
    let structured = json!({
        "cases": grouped,
        "ungrouped_records": ungrouped,
        "warnings": warnings,
        "library_ids": readable.iter().cloned().collect::<Vec<_>>(),
        "libraries": libraries,
    });
    Ok(tool_result(
        structured,
        &format!("{} cases", grouped.len()),
        state,
        report,
    ))
}

async fn attach_feedback(
    state: &AppState,
    mut records: Vec<Value>,
    principal_id: &str,
) -> Result<Vec<Value>, ApiError> {
    for record in &mut records {
        if let Some(id) = record["id"].as_str() {
            record["feedback"] = feedback_summary(state, id, principal_id).await?;
        }
    }
    Ok(records)
}

async fn feedback_summary(state: &AppState, record_id: &str, principal_id: &str) -> Result<Value, ApiError> {
    let row = sqlx::query(&state.db.sql(
        "SELECT
           CAST(SUM(CASE WHEN vote=1 THEN 1 ELSE 0 END) AS BIGINT) AS up,
           CAST(SUM(CASE WHEN vote=-1 THEN 1 ELSE 0 END) AS BIGINT) AS down,
           MAX(CASE WHEN principal_id=? THEN vote ELSE NULL END) AS my_vote
         FROM record_feedback WHERE record_id=?",
    ))
    .bind(principal_id)
    .bind(record_id)
    .fetch_one(&state.db.pool)
    .await?;
    let up = row.try_get::<Option<i64>, _>("up").ok().flatten().unwrap_or(0);
    let down = row.try_get::<Option<i64>, _>("down").ok().flatten().unwrap_or(0);
    let my_vote = row.try_get::<Option<i64>, _>("my_vote").ok().flatten();
    let mut value = json!({"up": up, "down": down});
    if let Some(vote) = my_vote {
        value["my_vote"] = json!(if vote > 0 { "up" } else { "down" });
    }
    Ok(value)
}

async fn record_relations(
    state: &AppState,
    record_ids: &[String],
) -> Result<HashMap<String, Vec<Value>>, ApiError> {
    let mut out: HashMap<String, Vec<Value>> = HashMap::new();
    for id in record_ids {
        out.entry(id.clone()).or_default();
    }
    if record_ids.is_empty() {
        return Ok(out);
    }
    let sql = format!(
        "SELECT source_id,target_id,relation_type,created_at FROM record_relations WHERE source_id IN ({}) ORDER BY created_at",
        placeholders(record_ids.len())
    );
    let adapted = state.db.sql(&sql);
    let mut query = sqlx::query(&adapted);
    for id in record_ids {
        query = query.bind(id);
    }
    for row in query.fetch_all(&state.db.pool).await? {
        let source: String = row.try_get("source_id")?;
        out.entry(source).or_default().push(json!({
            "direction": "out",
            "peer_id": row.try_get::<String,_>("target_id").unwrap_or_default(),
            "relation_type": row.try_get::<String,_>("relation_type").unwrap_or_default(),
            "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
        }));
    }
    Ok(out)
}

fn format_record(record: &Value, include_full: bool, relations: Option<&Vec<Value>>) -> Value {
    let mut out = Map::new();
    for key in ["id", "library_id", "case_id", "status", "created_by", "created_at"] {
        if let Some(value) = record.get(key) {
            out.insert(key.to_owned(), value.clone());
        }
    }
    for key in ["problem", "outcome", "result_summary"] {
        if let Some(text) = record.get(key).and_then(Value::as_str) {
            out.insert(key.to_owned(), json!(redact_text(text)));
        }
    }
    if let Some(feedback) = record.get("feedback") {
        out.insert("feedback".to_owned(), feedback.clone());
    }
    let payload = record.get("payload").cloned().unwrap_or_else(|| record_payload_placeholder(record));
    let mut trust = Map::new();
    if let Some(object) = payload.as_object() {
        for key in TRUST_FIELDS {
            if let Some(value) = object.get(*key) {
                if !value.is_null() && value != &json!([]) && value != &json!({}) {
                    trust.insert((*key).to_owned(), value.clone());
                }
            }
        }
    }
    if !trust.is_empty() {
        out.insert("trust".to_owned(), Value::Object(trust));
    }
    if let Some(relations) = relations {
        if !relations.is_empty() {
            out.insert("relations".to_owned(), Value::Array(relations.clone()));
        }
    }
    if include_full {
        out.insert(
            "actions".to_owned(),
            payload.get("actions").cloned().unwrap_or_else(|| json!([])),
        );
        out.insert(
            "evidence".to_owned(),
            payload.get("evidence").cloned().unwrap_or_else(|| json!([])),
        );
        if let Some(observations) = payload.get("observations") {
            if !out.get("trust").and_then(|trust| trust.get("observations")).is_some() {
                out.insert("observations".to_owned(), observations.clone());
            }
        }
    }
    Value::Object(out)
}

fn record_payload_placeholder(record: &Value) -> Value {
    record.get("payload_json").cloned().unwrap_or_else(|| json!({}))
}

async fn payload_for(state: &AppState, record_id: &str) -> Result<Value, ApiError> {
    let column = if state.config.database_backend() == "postgresql" {
        "payload_json::text"
    } else {
        "payload_json"
    };
    let raw: Option<String> = sqlx::query_scalar(&state.db.sql(&format!(
        "SELECT {column} FROM records WHERE id=?"
    )))
    .bind(record_id)
    .fetch_optional(&state.db.pool)
    .await?
    .flatten();
    Ok(raw
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_else(|| json!({})))
}

async fn full_record(state: &AppState, record_id: &str) -> Result<Option<Value>, ApiError> {
    let row = sqlx::query(&state.db.sql(
        "SELECT id,library_id,case_id,status,problem,outcome,result_summary,created_by,created_at,publish_at
         FROM records WHERE id=?",
    ))
    .bind(record_id)
    .fetch_optional(&state.db.pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let payload = payload_for(state, record_id).await?;
    Ok(Some(json!({
        "id": row.try_get::<String,_>("id").unwrap_or_default(),
        "library_id": row.try_get::<String,_>("library_id").unwrap_or_default(),
        "case_id": row.try_get::<Option<String>,_>("case_id").ok().flatten(),
        "status": row.try_get::<String,_>("status").unwrap_or_default(),
        "problem": row.try_get::<String,_>("problem").unwrap_or_default(),
        "outcome": row.try_get::<String,_>("outcome").unwrap_or_default(),
        "result_summary": row.try_get::<String,_>("result_summary").unwrap_or_default(),
        "created_by": row.try_get::<Option<String>,_>("created_by").ok().flatten(),
        "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
        "publish_at": row.try_get::<Option<String>,_>("publish_at").ok().flatten(),
        "payload": payload,
    })))
}

fn record_visible(record: &Value, actor: &Actor, readable: &BTreeSet<String>) -> bool {
    let library_id = record["library_id"].as_str().unwrap_or_default();
    if !readable.contains(library_id) {
        return false;
    }
    match record["status"].as_str().unwrap_or_default() {
        "active" => true,
        "buffered" | "trashed" => {
            actor.is_admin
                || record["created_by"].as_str() == Some(actor.principal_id.as_str())
                || maintainer_ids(actor).contains(library_id)
        }
        _ => {
            actor.is_admin
                || record["created_by"].as_str() == Some(actor.principal_id.as_str())
                || maintainer_ids(actor).contains(library_id)
        }
    }
}

async fn case_payload(state: &AppState, case_id: &str, include_full: bool) -> Result<Option<Value>, ApiError> {
    let row = sqlx::query(&state.db.sql(
        "SELECT id,library_id,title,created_at FROM cases WHERE id=?",
    ))
    .bind(case_id)
    .fetch_optional(&state.db.pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let library_id: String = row.try_get("library_id")?;
    let records = sqlx::query(&state.db.sql(
        "SELECT id FROM records WHERE case_id=? ORDER BY created_at",
    ))
    .bind(case_id)
    .fetch_all(&state.db.pool)
    .await?;
    let mut formatted = Vec::new();
    for record in records {
        let id: String = record.try_get("id")?;
        if let Some(full) = full_record(state, &id).await? {
            formatted.push(full);
        }
    }
    let ids: Vec<String> = formatted
        .iter()
        .filter_map(|record| record["id"].as_str().map(str::to_owned))
        .collect();
    let relations = record_relations(state, &ids).await?;
    let formatted: Vec<Value> = formatted
        .iter()
        .map(|record| format_record(record, include_full, relations.get(record["id"].as_str().unwrap_or_default())))
        .collect();
    Ok(Some(json!({
        "id": row.try_get::<String,_>("id").unwrap_or_default(),
        "library_id": library_id,
        "title": row.try_get::<String,_>("title").unwrap_or_default(),
        "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
        "records": formatted,
    })))
}

async fn case_tool(state: &AppState, actor: &Actor, payload: &Value, report: &ClientReport) -> Result<Value, ApiError> {
    let case_id = payload.get("case_id").and_then(Value::as_str).unwrap_or_default();
    let include_full = payload.get("include_full_json").and_then(Value::as_bool).unwrap_or(false);
    let readable = readable_ids(state, actor).await?;
    let Some(mut case) = case_payload(state, case_id, include_full).await? else {
        return Err(ApiError::not_found("case not found"));
    };
    if !readable.contains(case["library_id"].as_str().unwrap_or_default()) {
        return Err(ApiError::not_found("case not found"));
    }
    if let Some(records) = case.get_mut("records").and_then(Value::as_array_mut) {
        records.retain(|record| record_visible(record, actor, &readable));
        let ids: Vec<String> = records
            .iter()
            .filter_map(|record| record["id"].as_str().map(str::to_owned))
            .collect();
        let with_feedback = attach_feedback(state, records.clone(), &actor.principal_id).await?;
        let relations = record_relations(state, &ids).await?;
        *records = with_feedback
            .iter()
            .map(|record| format_record(record, include_full, relations.get(record["id"].as_str().unwrap_or_default())))
            .collect();
    }
    let records = case["records"].clone();
    Ok(tool_result(json!({"case": case, "records": records}), "case", state, report))
}

async fn locate(state: &AppState, actor: &Actor, payload: &Value, report: &ClientReport) -> Result<Value, ApiError> {
    let id = payload.get("id").and_then(Value::as_str).unwrap_or_default();
    let include_full = payload.get("include_full_json").and_then(Value::as_bool).unwrap_or(false);
    let readable = readable_ids(state, actor).await?;
    if id.starts_with("cs_") {
        if let Some(mut case) = case_payload(state, id, include_full).await? {
            if !readable.contains(case["library_id"].as_str().unwrap_or_default()) {
                return Err(ApiError::not_found("not found"));
            }
            if let Some(records) = case.get_mut("records").and_then(Value::as_array_mut) {
                records.retain(|record| record_visible(record, actor, &readable));
            }
            return Ok(tool_result(json!({"kind": "case", "case": case}), "case", state, report));
        }
        return Err(ApiError::not_found("not found"));
    }
    let Some(record) = full_record(state, id).await? else {
        return Err(ApiError::not_found("not found"));
    };
    if !record_visible(&record, actor, &readable) {
        return Err(ApiError::not_found("not found"));
    }
    let ids = vec![id.to_owned()];
    let relations = record_relations(state, &ids).await?;
    let with_feedback = attach_feedback(state, vec![record], &actor.principal_id).await?;
    let formatted = format_record(&with_feedback[0], include_full, relations.get(id));
    Ok(tool_result(json!({"kind": "record", "record": formatted}), "record", state, report))
}

async fn feedback(state: &AppState, actor: &Actor, payload: &Value, report: &ClientReport) -> Result<Value, ApiError> {
    if !actor.is_authenticated() {
        return Err(ApiError::forbidden("authentication required"));
    }
    let record_id = payload.get("record_id").and_then(Value::as_str).unwrap_or_default();
    let vote = payload.get("vote").and_then(Value::as_str).unwrap_or_default();
    let Some(record) = full_record(state, record_id).await? else {
        return Err(ApiError::not_found("record not found"));
    };
    let readable = readable_ids(state, actor).await?;
    if !readable.contains(record["library_id"].as_str().unwrap_or_default()) {
        return Err(ApiError::forbidden("record not readable"));
    }
    if !matches!(record["status"].as_str(), Some("active") | Some("buffered")) {
        return Err(ApiError::bad_request("feedback only allowed on active records"));
    }
    let stamp = now();
    match vote {
        "clear" => {
            sqlx::query(&state.db.sql(
                "DELETE FROM record_feedback WHERE record_id=? AND principal_id=?",
            ))
            .bind(record_id)
            .bind(&actor.principal_id)
            .execute(&state.db.pool)
            .await?;
        }
        "up" | "down" => {
            let value = if vote == "up" { 1 } else { -1 };
            sqlx::query(&state.db.sql(
                "INSERT INTO record_feedback(record_id,principal_id,vote,created_at,updated_at)
                 VALUES (?,?,?,?,?) ON CONFLICT(record_id,principal_id) DO UPDATE SET
                   vote=excluded.vote, updated_at=excluded.updated_at",
            ))
            .bind(record_id)
            .bind(&actor.principal_id)
            .bind(value)
            .bind(&stamp)
            .bind(&stamp)
            .execute(&state.db.pool)
            .await?;
        }
        _ => return Err(ApiError::bad_request("vote must be up, down or clear")),
    }
    let summary = feedback_summary(state, record_id, &actor.principal_id).await?;
    Ok(tool_result(
        json!({"record_id": record_id, "feedback": summary}),
        &format!("{vote} on {record_id}"),
        state,
        report,
    ))
}

async fn list_drafts(state: &AppState, actor: &Actor, payload: &Value, report: &ClientReport) -> Result<Value, ApiError> {
    let library_id = payload.get("library_id").and_then(Value::as_str).unwrap_or_default();
    if !maintainer_ids(actor).contains(library_id) {
        return Err(ApiError::forbidden("maintainer access required"));
    }
    let limit = payload.get("limit").and_then(Value::as_u64).unwrap_or(20).clamp(1, 100) as i64;
    let offset = payload.get("offset").and_then(Value::as_u64).unwrap_or(0) as i64;
    let include_full = payload.get("include_full_json").and_then(Value::as_bool).unwrap_or(false);
    let rows = sqlx::query(&state.db.sql(
        "SELECT id FROM records WHERE library_id=? AND status='draft' ORDER BY created_at DESC LIMIT ? OFFSET ?",
    ))
    .bind(library_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(&state.db.pool)
    .await?;
    let mut drafts = Vec::new();
    for row in rows {
        let id: String = row.try_get("id")?;
        if let Some(record) = full_record(state, &id).await? {
            drafts.push(format_record(&record, include_full, None));
        }
    }
    let count = drafts.len();
    Ok(tool_result(json!({"drafts": drafts, "count": count}), &format!("{count} drafts"), state, report))
}

async fn review(state: &AppState, actor: &Actor, payload: &Value, report: &ClientReport) -> Result<Value, ApiError> {
    let record_id = payload.get("record_id").and_then(Value::as_str).unwrap_or_default();
    let decision = payload.get("decision").and_then(Value::as_str).unwrap_or_default();
    let note = payload.get("review_note").and_then(Value::as_str).unwrap_or_default();
    let Some(record) = full_record(state, record_id).await? else {
        return Err(ApiError::not_found("record not found"));
    };
    let library_id = record["library_id"].as_str().unwrap_or_default();
    if !maintainer_ids(actor).contains(library_id) {
        return Err(ApiError::forbidden("maintainer access required"));
    }
    let old_status = record["status"].as_str().unwrap_or_default().to_owned();
    let new_status = if decision == "approve" {
        if old_status != "draft" {
            return Err(ApiError::bad_request("only draft records can be approved"));
        }
        let payload_obj = record["payload"].as_object();
        let has_support = payload_obj
            .map(|payload| {
                payload.get("evidence").and_then(Value::as_array).is_some_and(|v| !v.is_empty())
                    || payload.get("actions").and_then(Value::as_array).is_some_and(|v| !v.is_empty())
            })
            .unwrap_or(false);
        if !has_support {
            return Err(ApiError::bad_request("cannot approve draft without evidence or actions"));
        }
        "active"
    } else {
        "invalid"
    };
    sqlx::query(&state.db.sql("UPDATE records SET status=? WHERE id=?"))
        .bind(new_status)
        .bind(record_id)
        .execute(&state.db.pool)
        .await?;
    billing::refresh_library_counters(&state.db, library_id).await.ok();
    if decision == "approve" {
        if let Some(payload_obj) = record["payload"].as_object() {
            if let Some(based_on) = payload_obj.get("based_on_record_ids").and_then(Value::as_array) {
                let relation_type = payload_obj
                    .get("relation_type")
                    .and_then(Value::as_str)
                    .unwrap_or("derived_from");
                for target in based_on.iter().filter_map(Value::as_str) {
                    sqlx::query(&state.db.sql(
                        "INSERT INTO record_relations(source_id,target_id,relation_type,created_at)
                         VALUES (?,?,?,?) ON CONFLICT(source_id,target_id,relation_type) DO NOTHING",
                    ))
                    .bind(record_id)
                    .bind(target)
                    .bind(relation_type)
                    .bind(now())
                    .execute(&state.db.pool)
                    .await?;
                }
            }
        }
    } else {
        sqlx::query(&state.db.sql("DELETE FROM record_relations WHERE source_id=?"))
            .bind(record_id)
            .execute(&state.db.pool)
            .await?;
    }
    sqlx::query(&state.db.sql(
        "UPDATE record_search_index SET status=?,updated_at=? WHERE record_id=?",
    ))
    .bind(new_status)
    .bind(now())
    .bind(record_id)
    .execute(&state.db.pool)
    .await?;
    let updated = full_record(state, record_id).await?.map(|record| format_record(&record, false, None));
    let structured = json!({
        "record_id": record_id,
        "decision": decision,
        "old_status": old_status,
        "new_status": new_status,
        "review_note": note,
        "record": updated,
    });
    Ok(tool_result(structured, &format!("{old_status} -> {new_status}"), state, report))
}

// -------------------------------------------------------------- report write

struct WritePlan {
    library_id: String,
    report_kind: String,
    confirmation: String,
    selection_reason: String,
}

fn uses_legacy_default(actor: &Actor) -> bool {
    actor.via == "dev_api_key" || actor.via == "writer_api_key" || actor.via == "maintainer_api_key"
}

fn library_choices(rows: &[Value]) -> String {
    rows.iter()
        .filter_map(|lib| {
            Some(format!(
                "{} (\"{}\", {})",
                lib["library_id"].as_str()?,
                lib["name"].as_str()?,
                lib["kind"].as_str().unwrap_or("custom")
            ))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

async fn owned_personal_libraries(state: &AppState, actor: &Actor) -> Result<Vec<String>, ApiError> {
    let rows = sqlx::query(&state.db.sql(
        "SELECT id FROM libraries WHERE kind='personal' AND owner_principal_id=? ORDER BY id",
    ))
    .bind(&actor.principal_id)
    .fetch_all(&state.db.pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| row.try_get::<String, _>("id").ok())
        .filter(|id| actor.writable.contains(id) || actor.is_admin)
        .collect())
}

fn storage_tier_limit(state: &AppState, actor: &Actor) -> (String, i64) {
    if let Some(tier) = state.config.principal_storage_tiers.get(&actor.principal_id) {
        let bytes = match tier.as_str() {
            "100mb" => 100 * 1024 * 1024,
            "10gb" => 10 * 1024 * 1024 * 1024,
            "1tb" => 1024i64 * 1024 * 1024 * 1024,
            _ => state.config.personal_library_quota_bytes_free,
        };
        return (tier.clone(), bytes);
    }
    if state.config.paid_principal_ids.iter().any(|id| id == &actor.principal_id) {
        ("paid".to_owned(), state.config.personal_library_quota_bytes_paid)
    } else {
        ("free".to_owned(), state.config.personal_library_quota_bytes_free)
    }
}

async fn library_used_bytes(state: &AppState, library_id: &str) -> Result<i64, ApiError> {
    let postgres = state.config.database_backend() == "postgresql";
    let payload_length = if postgres {
        "octet_length(COALESCE(payload_json::text,''))"
    } else {
        "LENGTH(CAST(COALESCE(payload_json,'') AS BLOB))"
    };
    let (problem_length, outcome_length, result_length) = if postgres {
        (
            "octet_length(problem)",
            "octet_length(outcome)",
            "octet_length(result_summary)",
        )
    } else {
        (
            "LENGTH(CAST(problem AS BLOB))",
            "LENGTH(CAST(outcome AS BLOB))",
            "LENGTH(CAST(result_summary AS BLOB))",
        )
    };
    let used: Option<i64> = sqlx::query_scalar(&state.db.sql(&format!(
        "SELECT CAST(COALESCE(SUM({problem_length}+{outcome_length}+{result_length}+{payload_length}),0) AS BIGINT)
         FROM records WHERE library_id=? AND status IN ('active','buffered','draft')"
    )))
    .bind(library_id)
    .fetch_one(&state.db.pool)
    .await?;
    Ok(used.unwrap_or(0))
}

fn record_bytes(problem: &str, outcome: &str, result_summary: &str, payload: &Value) -> i64 {
    (problem.len() + outcome.len() + result_summary.len() + serde_json::to_string(payload).unwrap_or_default().len()) as i64
}

async fn assert_write_quota(
    state: &AppState,
    actor: &Actor,
    library_id: &str,
    problem: &str,
    outcome: &str,
    result_summary: &str,
    payload: &Value,
) -> Result<(), ApiError> {
    let size = record_bytes(problem, outcome, result_summary, payload);
    if size > state.config.max_record_bytes as i64 {
        return Err(ApiError::bad_request(format!(
            "record is limited to {} bytes; this payload is {} bytes",
            state.config.max_record_bytes, size
        )));
    }
    let is_owned_personal = sqlx::query_scalar::<_, String>(&state.db.sql(
        "SELECT owner_principal_id FROM libraries WHERE id=? AND kind='personal'",
    ))
    .bind(library_id)
    .fetch_optional(&state.db.pool)
    .await?
    .as_deref()
        == Some(actor.principal_id.as_str());
    if is_owned_personal {
        let (_tier, limit) = storage_tier_limit(state, actor);
        let used = library_used_bytes(state, library_id).await?;
        if used + size > limit {
            return Err(ApiError::forbidden(format!(
                "storage quota exceeded for personal library {library_id}: used {used} + {size} > limit {limit}"
            )));
        }
    }
    Ok(())
}

async fn write_plan(state: &AppState, actor: &Actor, payload: &Value) -> Result<WritePlan, ApiError> {
    let report_kind = payload
        .get("report_kind")
        .and_then(Value::as_str)
        .unwrap_or("new")
        .to_owned();
    if !matches!(report_kind.as_str(), "new" | "supplement" | "verify" | "refute") {
        return Err(ApiError::bad_request(format!("unsupported report_kind: {report_kind}")));
    }
    let writable = writable_ids(actor);
    if writable.is_empty() && !actor.is_admin {
        return Err(ApiError::forbidden("writer access required"));
    }
    if matches!(report_kind.as_str(), "verify" | "refute") {
        let target_id = payload
            .get("target_record_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if target_id.is_empty() {
            return Err(ApiError::bad_request("target_record_id required for verify/refute"));
        }
        let Some(target) = full_record(state, target_id).await? else {
            return Err(ApiError::not_found("target record not found"));
        };
        let library_id = target["library_id"].as_str().unwrap_or_default().to_owned();
        let readable = readable_ids(state, actor).await?;
        if !readable.contains(&library_id) {
            // No existence leak for unreadable targets.
            return Err(ApiError::not_found("target record not found"));
        }
        if !actor.is_admin && !writable.contains(&library_id) {
            return Err(ApiError::forbidden("library_not_writable"));
        }
        return Ok(WritePlan {
            library_id,
            report_kind,
            confirmation: "verify_direct".to_owned(),
            selection_reason: "verify_target_library".to_owned(),
        });
    }
    let confirmation = payload
        .get("confirmation")
        .and_then(Value::as_str)
        .unwrap_or("agent_judged")
        .to_owned();
    if !matches!(confirmation.as_str(), "user_confirmed" | "agent_judged") {
        return Err(ApiError::bad_request(format!("invalid confirmation: {confirmation}")));
    }
    if let Some(library_id) = payload.get("library_id").and_then(Value::as_str) {
        if !actor.is_admin && !writable.contains(library_id) {
            let rows = library_rows(state, &writable).await?;
            let choices = library_choices(&rows);
            return Err(ApiError::forbidden(json!({
                "error": "library_not_writable",
                "library_id": library_id,
                "message": format!("library_not_writable: {library_id} is not writable with this key. Writable libraries: {}.", if choices.is_empty() { "(none)" } else { choices.as_str() }),
                "writable_libraries": rows,
            })));
        }
        return Ok(WritePlan {
            library_id: library_id.to_owned(),
            report_kind,
            confirmation,
            selection_reason: "explicit_library_id".to_owned(),
        });
    }
    let library_id = if uses_legacy_default(actor) {
        if writable.contains(crate::schema::DEFAULT_LIBRARY_ID) {
            crate::schema::DEFAULT_LIBRARY_ID.to_owned()
        } else {
            writable.iter().next().cloned().unwrap_or_default()
        }
    } else {
        let personal = owned_personal_libraries(state, actor).await?;
        match personal.as_slice() {
            [only] => only.clone(),
            [] => {
                let choices = library_rows(state, &writable).await?;
                let choice_text = library_choices(&choices);
                return Err(ApiError::bad_request(json!({
                    "error": "library_id_required",
                    "reason": "no writable personal library found; pass library_id explicitly",
                    "message": format!("library_id_required: no writable personal library found; pass library_id explicitly. Writable libraries: {}.", if choice_text.is_empty() { "(none)" } else { choice_text.as_str() }),
                    "writable_libraries": choices,
                })));
            }
            _ => {
                return Err(ApiError::bad_request(json!({
                    "error": "ambiguous_library_id",
                    "reason": "multiple writable personal libraries found; pass library_id explicitly",
                    "message": "ambiguous_library_id: multiple writable personal libraries found; pass library_id explicitly",
                    "writable_libraries": library_rows(state, &writable).await?,
                })));
            }
        }
    };
    Ok(WritePlan {
        library_id,
        report_kind,
        confirmation,
        selection_reason: if uses_legacy_default(actor) { "legacy_default_library" } else { "default_owned_personal_library" }.to_owned(),
    })
}

fn nested_with_defaults(value: Option<&Value>, fields: &[&str]) -> Value {
    let Some(object) = value.and_then(Value::as_object) else {
        return Value::Null;
    };
    let mut out = Map::new();
    for field in fields {
        out.insert(
            (*field).to_owned(),
            object.get(*field).cloned().unwrap_or(Value::Null),
        );
    }
    Value::Object(out)
}

fn nested_list_with_defaults(value: Option<&Value>, fields: &[&str]) -> Value {
    let Some(items) = value.and_then(Value::as_array) else {
        return json!([]);
    };
    Value::Array(
        items
            .iter()
            .map(|item| nested_with_defaults(Some(item), fields))
            .collect(),
    )
}

fn stored_array(payload: &Map<String, Value>, key: &str) -> Value {
    payload.get(key).cloned().unwrap_or_else(|| json!([]))
}

fn stored_nullable(payload: &Map<String, Value>, key: &str) -> Value {
    payload.get(key).cloned().unwrap_or(Value::Null)
}

/// Reproduce ``Ma3ReportPayload.model_dump(mode="json")`` then strip the
/// transport keys. Pydantic includes every declared field with its default
/// (including nested ``ref``/``rationale`` nulls); storage quota accounting is
/// byte-sensitive and must use the same serialized shape.
fn storage_payload(payload: &Value, report_kind: &str, confirmation: &str) -> Value {
    let object = payload.as_object().cloned().unwrap_or_default();
    let mut out = Map::new();
    for key in ["problem", "outcome", "result_summary", "task_type", "goal"] {
        out.insert(key.to_owned(), stored_nullable(&object, key));
    }
    out.insert(
        "target".to_owned(),
        nested_with_defaults(object.get("target"), &["product", "component"]),
    );
    for key in ["target_product", "target_component"] {
        out.insert(key.to_owned(), stored_nullable(&object, key));
    }
    out.insert(
        "environment".to_owned(),
        nested_with_defaults(
            object.get("environment"),
            &[
                "os",
                "shell",
                "runtime",
                "sandbox",
                "workspace_boundary",
                "network_profile",
            ],
        ),
    );
    out.insert(
        "versions".to_owned(),
        nested_with_defaults(object.get("versions"), &["agent", "target"]),
    );
    out.insert("observations".to_owned(), stored_array(&object, "observations"));
    out.insert(
        "actions".to_owned(),
        nested_list_with_defaults(
            object.get("actions"),
            &["action", "rationale", "ref", "note"],
        ),
    );
    out.insert(
        "evidence".to_owned(),
        nested_list_with_defaults(object.get("evidence"), &["kind", "summary", "ref"]),
    );
    for key in [
        "based_on_record_ids",
        "applicable_if",
        "not_applicable_if",
        "tags",
    ] {
        out.insert(key.to_owned(), stored_array(&object, key));
    }
    out.insert("relation_type".to_owned(), stored_nullable(&object, "relation_type"));
    out.insert("case_id".to_owned(), stored_nullable(&object, "case_id"));
    out.insert("report_kind".to_owned(), json!(report_kind));
    out.insert("confirmation".to_owned(), json!(confirmation));
    out.insert(
        "target_record_id".to_owned(),
        stored_nullable(&object, "target_record_id"),
    );
    out.insert("library_id".to_owned(), stored_nullable(&object, "library_id"));
    Value::Object(out)
}

async fn report_tool(
    state: &AppState,
    actor: &Actor,
    payload: &Value,
    report: &ClientReport,
) -> Result<Value, ApiError> {
    if !actor.is_authenticated() {
        return Err(ApiError::forbidden("authentication required"));
    }
    if writable_ids(actor).is_empty() {
        return Err(ApiError::forbidden("writer access required"));
    }
    let plan = write_plan(state, actor, payload).await?;
    billing::assert_library_not_past_due(state, &plan.library_id).await?;
    let visibility = payload.get("visibility").and_then(Value::as_str).unwrap_or("active");
    let is_maintainer = actor.is_admin || maintainer_ids(actor).contains(&plan.library_id);
    let status = if visibility == "draft" {
        "draft"
    } else if is_maintainer || matches!(plan.report_kind.as_str(), "verify" | "refute") {
        "active"
    } else {
        let hours: i64 = sqlx::query_scalar(&state.db.sql(
            "SELECT write_buffer_hours FROM libraries WHERE id=?",
        ))
        .bind(&plan.library_id)
        .fetch_optional(&state.db.pool)
        .await?
        .unwrap_or(24);
        if hours <= 0 { "active" } else { "buffered" }
    };
    let publish_at = if status == "buffered" {
        Some((Utc::now() + chrono::Duration::hours(24)).to_rfc3339_opts(SecondsFormat::Secs, false))
    } else {
        None
    };
    let mut dump = storage_payload(payload, &plan.report_kind, &plan.confirmation);
    if payload.get("redaction_mode").and_then(Value::as_str).unwrap_or("auto") == "auto" {
        redact_payload(&mut dump);
    }
    let dry_run = payload.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
    if dry_run {
        let mut structured = json!({
            "persisted": false,
            "dry_run": true,
            "status": status,
            "publish_at": publish_at,
            "report_kind": plan.report_kind,
            "confirmation": plan.confirmation,
            "library_id": plan.library_id,
            "library_selection_reason": plan.selection_reason,
        });
        if status == "buffered" {
            structured["buffer_hours_remaining"] = json!(24.0);
            structured["readable_by"] = json!(["author"]);
        }
        return Ok(tool_result(structured, "dry run", state, report));
    }
    let relation_type = payload
        .get("relation_type")
        .and_then(Value::as_str)
        .unwrap_or("derived_from");
    if relation_type == "supersedes" && !is_maintainer {
        return Err(ApiError::forbidden("supersedes relations require maintainer access"));
    }
    if payload.get("redaction_mode").and_then(Value::as_str) == Some("none") && !is_maintainer {
        return Err(ApiError::forbidden("redaction_mode=none requires maintainer access"));
    }
    let based_on = payload
        .get("based_on_record_ids")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for ref_id in &based_on {
        let Some(ref_id) = ref_id.as_str() else { continue };
        let Some(reference) = full_record(state, ref_id).await? else {
            return Err(ApiError::bad_request(format!("based_on record not readable: {ref_id}")));
        };
        let readable = readable_ids(state, actor).await?;
        if !readable.contains(reference["library_id"].as_str().unwrap_or_default()) {
            return Err(ApiError::bad_request(format!("based_on record not readable: {ref_id}")));
        }
        if reference["status"].as_str() != Some("active")
            && !(reference["status"].as_str() == Some("buffered")
                && reference["created_by"].as_str() == Some(actor.principal_id.as_str()))
        {
            return Err(ApiError::bad_request(format!(
                "based_on record must be active or your own buffered record: {ref_id}"
            )));
        }
    }
    let mut case_id = payload.get("case_id").and_then(Value::as_str).map(str::to_owned);
    let assignment_mode = payload
        .get("case_assignment_mode")
        .and_then(Value::as_str)
        .unwrap_or("auto");
    match assignment_mode {
        "manual" => case_id = None,
        "force" => {
            let Some(forced) = &case_id else {
                return Err(ApiError::bad_request("case_id required for case_assignment_mode=force"));
            };
            if !case_exists(state, forced, &plan.library_id).await? {
                return Err(ApiError::bad_request(format!("case not found in writable library: {forced}")));
            }
        }
        _ => {
            if let Some(existing) = &case_id {
                if !case_exists(state, existing, &plan.library_id).await? {
                    return Err(ApiError::bad_request(format!("case not found in writable library: {existing}")));
                }
            } else {
                case_id = Some(get_or_create_case(state, &plan.library_id, &redact_text(
                    payload.get("problem").and_then(Value::as_str).unwrap_or_default(),
                )).await?);
            }
        }
    }
    let visibility_value = payload.get("visibility").and_then(Value::as_str).unwrap_or("active");
    let problem_owned = dump.get("problem").and_then(Value::as_str).unwrap_or_default().to_owned();
    let outcome_owned = dump.get("outcome").and_then(Value::as_str).unwrap_or_default().to_owned();
    let result_owned = dump.get("result_summary").and_then(Value::as_str).unwrap_or_default().to_owned();
    let problem = problem_owned.as_str();
    let outcome = outcome_owned.as_str();
    let result_summary = result_owned.as_str();
    let storage_warning =
        billing::org_storage_guard(state, &plan.library_id, problem, outcome, result_summary, &dump)
            .await?;
    assert_write_quota(state, actor, &plan.library_id, problem, outcome, result_summary, &dump).await?;
    let idempotency_key = payload.get("idempotency_key").and_then(Value::as_str);
    let payload_hash = idempotency_key.map(|_| {
        let mut hash_material = dump.clone();
        if let Value::Object(map) = &mut hash_material {
            map.insert("_visibility".to_owned(), json!(visibility_value));
        }
        sha256_hex(&canonical_json(&hash_material))
    });
    if let (Some(key), Some(hash)) = (idempotency_key, payload_hash.as_deref()) {
        let existing = sqlx::query(&state.db.sql(
            "SELECT record_id,payload_hash FROM report_idempotency WHERE idempotency_key=? AND principal_id=?",
        ))
        .bind(key)
        .bind(&actor.principal_id)
        .fetch_optional(&state.db.pool)
        .await?;
        if let Some(existing) = existing {
            if existing.try_get::<String, _>("payload_hash")? != hash {
                return Err(ApiError::conflict("idempotency_key reused with different payload"));
            }
            let record_id: String = existing.try_get("record_id")?;
            let record = full_record(state, &record_id).await?;
            let mut structured = json!({
                "persisted": true,
                "record_id": record_id,
                "status": record.as_ref().and_then(|r| r["status"].as_str()).unwrap_or(status),
                "case_id": record.as_ref().and_then(|r| r["case_id"].as_str()),
                "case_assignment": {"case_id": record.as_ref().and_then(|r| r["case_id"].as_str()), "mode": assignment_mode},
                "relations_written": 0,
                "redaction_mode": payload.get("redaction_mode").and_then(Value::as_str).unwrap_or("auto"),
                "idempotent_replay": true,
                "report_kind": plan.report_kind,
                "confirmation": plan.confirmation,
                "library_id": plan.library_id,
                "library_selection_reason": plan.selection_reason,
            });
            if let Some(record) = record {
                if record["status"].as_str() == Some("buffered") {
                    structured["publish_at"] = record["publish_at"].clone();
                    structured["readable_by"] = json!(["author"]);
                }
            }
            return Ok(tool_result(structured, &format!("record {record_id} replay"), state, report));
        }
    }
    let record_id = new_id("vk");
    let stamp = now();
    let payload_placeholder = if state.config.database_backend() == "postgresql" { "?::jsonb" } else { "?" };
    sqlx::query(&state.db.sql(&format!(
        "INSERT INTO records(id,library_id,case_id,status,problem,outcome,result_summary,payload_json,created_by,created_at,publish_at)
         VALUES (?,?,?,?,?,?,?,{payload_placeholder},?,?,?)"
    )))
    .bind(&record_id)
    .bind(&plan.library_id)
    .bind(&case_id)
    .bind(status)
    .bind(problem)
    .bind(outcome)
    .bind(result_summary)
    .bind(dump.to_string())
    .bind(&actor.principal_id)
    .bind(&stamp)
    .bind(&publish_at)
    .execute(&state.db.pool)
    .await?;
    // Search index uses both columns on PostgreSQL legacy schemas.
    upsert_search_index(state, &record_id, &plan.library_id, status, actor, problem, outcome, result_summary, &dump).await?;
    let text = crate::embedding::document_text(problem, outcome, result_summary, &dump);
    crate::reembedding::ReembeddingService::enqueue_outbox(
        &state.db,
        &record_id,
        &content_hash(&text),
        "upsert",
    )
    .await?;
    if let Some(key) = idempotency_key {
        sqlx::query(&state.db.sql(
            "INSERT INTO report_idempotency(idempotency_key,principal_id,record_id,payload_hash,created_at)
             VALUES (?,?,?,?,?)",
        ))
        .bind(key)
        .bind(&actor.principal_id)
        .bind(&record_id)
        .bind(payload_hash.as_deref().unwrap_or_default())
        .bind(&stamp)
        .execute(&state.db.pool)
        .await?;
    }
    let mut relations_written = 0usize;
    if status == "active" {
        for target in based_on.iter().filter_map(Value::as_str) {
            sqlx::query(&state.db.sql(
                "INSERT INTO record_relations(source_id,target_id,relation_type,created_at)
                 VALUES (?,?,?,?) ON CONFLICT(source_id,target_id,relation_type) DO NOTHING",
            ))
            .bind(&record_id)
            .bind(target)
            .bind(relation_type)
            .bind(&stamp)
            .execute(&state.db.pool)
            .await?;
            relations_written += 1;
        }
    }
    sqlx::query(&state.db.sql(
        "INSERT INTO write_audit_log(id,record_id,library_id,principal_id,api_key_id,report_kind,confirmation,created_at)
         VALUES (?,?,?,?,?,?,?,?)",
    ))
    .bind(new_id("wa"))
    .bind(&record_id)
    .bind(&plan.library_id)
    .bind(&actor.principal_id)
    .bind(actor.key_id.clone().unwrap_or_else(|| actor.principal_id.clone()))
    .bind(&plan.report_kind)
    .bind(&plan.confirmation)
    .bind(&stamp)
    .execute(&state.db.pool)
    .await?;
    billing::refresh_library_counters(&state.db, &plan.library_id)
        .await
        .ok();
    let mut structured = json!({
        "persisted": true,
        "record_id": record_id,
        "status": status,
        "case_id": case_id,
        "case_assignment": {"case_id": case_id, "mode": assignment_mode},
        "relations_written": relations_written,
        "redaction_mode": payload.get("redaction_mode").and_then(Value::as_str).unwrap_or("auto"),
        "idempotent_replay": false,
        "report_kind": plan.report_kind,
        "confirmation": plan.confirmation,
        "library_id": plan.library_id,
        "library_selection_reason": plan.selection_reason,
    });
    if storage_warning {
        structured["quota"] = json!({
            "warnings": ["Organization storage quota is near or above its limit."]
        });
    }
    if status == "buffered" {
        structured["publish_at"] = json!(publish_at);
        structured["readable_by"] = json!(["author"]);
    }
    Ok(tool_result(structured, &format!("record {record_id} {status}"), state, report))
}

async fn upsert_search_index(
    state: &AppState,
    record_id: &str,
    library_id: &str,
    status: &str,
    actor: &Actor,
    problem: &str,
    outcome: &str,
    result_summary: &str,
    payload: &Value,
) -> Result<(), ApiError> {
    let search_text = format!("{problem} {outcome} {result_summary}");
    let tags_text = payload
        .get("tags")
        .and_then(Value::as_array)
        .map(|tags| tags.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    if state.config.database_backend() == "postgresql" {
        sqlx::query(&state.db.sql(
            "INSERT INTO record_search_index(record_id,library_id,status,created_by,search_text,tags_text,search_tsv,tags_tsv,updated_at)
             VALUES (?,?,?,?,?,?,to_tsvector('simple', ?),to_tsvector('simple', ?),?)
             ON CONFLICT(record_id) DO UPDATE SET status=excluded.status, search_text=excluded.search_text,
               tags_text=excluded.tags_text, search_tsv=excluded.search_tsv, tags_tsv=excluded.tags_tsv, updated_at=excluded.updated_at",
        ))
        .bind(record_id)
        .bind(library_id)
        .bind(status)
        .bind(&actor.principal_id)
        .bind(&search_text)
        .bind(&tags_text)
        .bind(&search_text)
        .bind(&tags_text)
        .bind(now())
        .execute(&state.db.pool)
        .await?;
    } else {
        sqlx::query(&state.db.sql(
            "INSERT INTO record_search_index(record_id,library_id,status,created_by,search_text,tags_text,updated_at)
             VALUES (?,?,?,?,?,?,?)
             ON CONFLICT(record_id) DO UPDATE SET status=excluded.status, search_text=excluded.search_text,
               tags_text=excluded.tags_text, updated_at=excluded.updated_at",
        ))
        .bind(record_id)
        .bind(library_id)
        .bind(status)
        .bind(&actor.principal_id)
        .bind(&search_text)
        .bind(&tags_text)
        .bind(now())
        .execute(&state.db.pool)
        .await?;
    }
    Ok(())
}

async fn case_exists(state: &AppState, case_id: &str, library_id: &str) -> Result<bool, ApiError> {
    let row = sqlx::query(&state.db.sql("SELECT 1 FROM cases WHERE id=? AND library_id=?"))
        .bind(case_id)
        .bind(library_id)
        .fetch_optional(&state.db.pool)
        .await?;
    Ok(row.is_some())
}

async fn get_or_create_case(state: &AppState, library_id: &str, title: &str) -> Result<String, ApiError> {
    let title = title.chars().take(500).collect::<String>();
    if let Some(id) = sqlx::query_scalar::<_, String>(&state.db.sql(
        "SELECT id FROM cases WHERE library_id=? AND title=?",
    ))
    .bind(library_id)
    .bind(&title)
    .fetch_optional(&state.db.pool)
    .await?
    {
        return Ok(id);
    }
    let id = new_id("cs");
    sqlx::query(&state.db.sql("INSERT INTO cases(id,library_id,title,created_at) VALUES (?,?,?,?)"))
        .bind(&id)
        .bind(library_id)
        .bind(&title)
        .bind(now())
        .execute(&state.db.pool)
        .await?;
    Ok(id)
}

async fn my_writes(
    state: &AppState,
    actor: &Actor,
    payload: &Value,
    report: &ClientReport,
    credential_prefix: Option<&str>,
) -> Result<Value, ApiError> {
    if !actor.is_authenticated() {
        return Err(ApiError::forbidden("authentication required"));
    }
    let limit = payload.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 200) as i64;
    let offset = payload.get("offset").and_then(Value::as_u64).unwrap_or(0) as i64;
    let rows = sqlx::query(&state.db.sql(
        "SELECT w.record_id,w.library_id,w.report_kind,w.confirmation,w.created_at,w.api_key_id,
                l.name AS library_name, r.status AS record_status, r.publish_at
         FROM write_audit_log w
         LEFT JOIN libraries l ON l.id=w.library_id
         LEFT JOIN records r ON r.id=w.record_id
         WHERE w.principal_id=? ORDER BY w.created_at DESC LIMIT ? OFFSET ?",
    ))
    .bind(&actor.principal_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(&state.db.pool)
    .await?;
    let writes: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let mut entry = json!({
                "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
                "record_id": row.try_get::<String,_>("record_id").unwrap_or_default(),
                "library_id": row.try_get::<String,_>("library_id").unwrap_or_default(),
                "library_name": row.try_get::<Option<String>,_>("library_name").ok().flatten()
                    .unwrap_or_else(|| row.try_get::<String,_>("library_id").unwrap_or_default()),
                "report_kind": row.try_get::<String,_>("report_kind").unwrap_or_default(),
                "confirmation": row.try_get::<String,_>("confirmation").unwrap_or_default(),
                "status": row.try_get::<Option<String>,_>("record_status").ok().flatten().unwrap_or_else(|| "active".to_owned()),
                "publish_at": row.try_get::<Option<String>,_>("publish_at").ok().flatten(),
            });
            if let Some(prefix) = credential_prefix.filter(|value| !value.is_empty()) {
                entry["key_prefix"] = json!(prefix);
            } else if let Some(prefix) = key_prefix(state, &row.try_get::<String,_>("api_key_id").unwrap_or_default()) {
                entry["key_prefix"] = json!(prefix);
            }
            entry
        })
        .collect();
    let count = writes.len();
    Ok(tool_result(json!({"writes": writes, "count": count}), &format!("{count} writes"), state, report))
}

fn key_prefix(state: &AppState, key_id: &str) -> Option<String> {
    if key_id.is_empty() {
        return None;
    }
    // Synchronous helper is used only for the audit row fallback; the caller's
    // live credential prefix is preferred when available.
    let _ = state;
    let _ = key_id;
    None
}

async fn owner_record(state: &AppState, _actor: &Actor, record_id: &str) -> Result<Option<Value>, ApiError> {
    Ok(full_record(state, record_id).await?)
}

async fn delete_record(state: &AppState, actor: &Actor, payload: &Value, report: &ClientReport) -> Result<Value, ApiError> {
    if !actor.is_authenticated() {
        return Err(ApiError::forbidden("authentication required"));
    }
    let record_id = payload.get("record_id").and_then(Value::as_str).unwrap_or_default();
    let Some(record) = owner_record(state, actor, record_id).await? else {
        return Err(ApiError::not_found("record not found"));
    };
    let is_owner = record["created_by"].as_str() == Some(actor.principal_id.as_str());
    let readable = readable_ids(state, actor).await?;
    if !is_owner && !readable.contains(record["library_id"].as_str().unwrap_or_default()) {
        return Err(ApiError::not_found("record not found"));
    }
    if !is_owner {
        return Err(ApiError::forbidden("only the record owner may delete"));
    }
    let library_id = record["library_id"].as_str().unwrap_or_default();
    let protected: i64 = sqlx::query_scalar(&state.db.sql(
        "SELECT deletion_protection FROM libraries WHERE id=?",
    ))
    .bind(library_id)
    .fetch_optional(&state.db.pool)
    .await?
    .unwrap_or(0);
    let mode = if protected != 0 { "soft" } else { "hard" };
    if protected != 0 {
        sqlx::query(&state.db.sql("UPDATE records SET status='trashed',trashed_at=? WHERE id=?"))
            .bind(now())
            .bind(record_id)
            .execute(&state.db.pool)
            .await?;
    } else {
        sqlx::query(&state.db.sql(
            "UPDATE record_relations SET source_deleted=1 WHERE target_id=? OR source_id=?",
        ))
        .bind(record_id)
        .bind(record_id)
        .execute(&state.db.pool)
        .await?;
        sqlx::query(&state.db.sql("DELETE FROM records WHERE id=?"))
            .bind(record_id)
            .execute(&state.db.pool)
            .await?;
        sqlx::query(&state.db.sql("DELETE FROM record_search_index WHERE record_id=?"))
            .bind(record_id)
            .execute(&state.db.pool)
            .await?;
        sqlx::query(&state.db.sql("DELETE FROM record_embeddings WHERE record_id=?"))
            .bind(record_id)
            .execute(&state.db.pool)
            .await.ok();
        sqlx::query(&state.db.sql(
            "INSERT INTO record_deletions(record_id,library_id,deleted_by,deleted_at) VALUES (?,?,?,?)
             ON CONFLICT(record_id) DO UPDATE SET deleted_by=excluded.deleted_by, deleted_at=excluded.deleted_at",
        ))
        .bind(record_id)
        .bind(library_id)
        .bind(&actor.principal_id)
        .bind(now())
        .execute(&state.db.pool)
        .await?;
    }
    billing::refresh_library_counters(&state.db, library_id).await.ok();
    Ok(tool_result(json!({"deleted": true, "mode": mode, "record_id": record_id}), "deleted", state, report))
}

async fn publish_record(state: &AppState, actor: &Actor, payload: &Value, report: &ClientReport) -> Result<Value, ApiError> {
    if !actor.is_authenticated() {
        return Err(ApiError::forbidden("authentication required"));
    }
    let record_id = payload.get("record_id").and_then(Value::as_str).unwrap_or_default();
    let Some(record) = full_record(state, record_id).await? else {
        return Err(ApiError::not_found("record not found"));
    };
    if record["status"].as_str() != Some("buffered") {
        if record["status"].as_str() == Some("active") {
            return Ok(tool_result(json!({"record_id": record_id, "status": "active", "published": false}), "already active", state, report));
        }
        return Err(ApiError::bad_request("record is not buffered"));
    }
    if record["created_by"].as_str() != Some(actor.principal_id.as_str()) {
        let readable = readable_ids(state, actor).await?;
        if !readable.contains(record["library_id"].as_str().unwrap_or_default()) {
            return Err(ApiError::not_found("record not found"));
        }
        return Err(ApiError::forbidden("only the record owner may publish"));
    }
    sqlx::query(&state.db.sql("UPDATE records SET status='active',publish_at=NULL WHERE id=?"))
        .bind(record_id)
        .execute(&state.db.pool)
        .await?;
    sqlx::query(&state.db.sql("UPDATE record_search_index SET status='active',updated_at=? WHERE record_id=?"))
        .bind(now())
        .bind(record_id)
        .execute(&state.db.pool)
        .await?;
    if let Some(payload_obj) = record["payload"].as_object() {
        if let Some(based_on) = payload_obj.get("based_on_record_ids").and_then(Value::as_array) {
            let relation_type = payload_obj.get("relation_type").and_then(Value::as_str).unwrap_or("derived_from");
            for target in based_on.iter().filter_map(Value::as_str) {
                sqlx::query(&state.db.sql(
                    "INSERT INTO record_relations(source_id,target_id,relation_type,created_at) VALUES (?,?,?,?)
                     ON CONFLICT(source_id,target_id,relation_type) DO NOTHING",
                ))
                .bind(record_id)
                .bind(target)
                .bind(relation_type)
                .bind(now())
                .execute(&state.db.pool)
                .await?;
            }
        }
    }
    billing::refresh_library_counters(&state.db, record["library_id"].as_str().unwrap_or_default()).await.ok();
    Ok(tool_result(json!({"record_id": record_id, "status": "active", "published": true}), "published", state, report))
}

async fn patch_record(state: &AppState, actor: &Actor, payload: &Value, report: &ClientReport) -> Result<Value, ApiError> {
    if !actor.is_authenticated() {
        return Err(ApiError::forbidden("authentication required"));
    }
    let record_id = payload.get("record_id").and_then(Value::as_str).unwrap_or_default();
    let Some(record) = full_record(state, record_id).await? else {
        return Err(ApiError::not_found("record not found"));
    };
    if record["status"].as_str() != Some("buffered") {
        return Err(ApiError::bad_request("only buffered records may be patched"));
    }
    if record["created_by"].as_str() != Some(actor.principal_id.as_str()) {
        let readable = readable_ids(state, actor).await?;
        if !readable.contains(record["library_id"].as_str().unwrap_or_default()) {
            return Err(ApiError::not_found("record not found"));
        }
        return Err(ApiError::forbidden("only the record owner may edit"));
    }
    let problem = payload.get("problem").and_then(Value::as_str).unwrap_or_default();
    let outcome = payload.get("outcome").and_then(Value::as_str).unwrap_or_default();
    let result_summary = payload.get("result_summary").and_then(Value::as_str).unwrap_or_default();
    let mut stored = record["payload"].clone();
    if let Value::Object(map) = &mut stored {
        map.insert("problem".to_owned(), json!(problem));
        map.insert("outcome".to_owned(), json!(outcome));
        map.insert("result_summary".to_owned(), json!(result_summary));
    }
    let library_id = record["library_id"].as_str().unwrap_or_default();
    let hours: i64 = sqlx::query_scalar(&state.db.sql("SELECT write_buffer_hours FROM libraries WHERE id=?"))
        .bind(library_id)
        .fetch_optional(&state.db.pool)
        .await?
        .unwrap_or(0);
    let publish_at = if hours > 0 {
        Some((Utc::now() + chrono::Duration::hours(hours)).to_rfc3339_opts(SecondsFormat::Secs, false))
    } else {
        None
    };
    let payload_placeholder = if state.config.database_backend() == "postgresql" {
        "?::jsonb"
    } else {
        "?"
    };
    sqlx::query(&state.db.sql(&format!(
        "UPDATE records SET problem=?,outcome=?,result_summary=?,payload_json={payload_placeholder},publish_at=? WHERE id=?"
    )))
    .bind(problem)
    .bind(outcome)
    .bind(result_summary)
    .bind(stored.to_string())
    .bind(&publish_at)
    .bind(record_id)
    .execute(&state.db.pool)
    .await?;
    let text = crate::embedding::document_text(problem, outcome, result_summary, &stored);
    crate::reembedding::ReembeddingService::enqueue_outbox(&state.db, record_id, &content_hash(&text), "upsert").await?;
    if hours <= 0 {
        sqlx::query(&state.db.sql("UPDATE records SET status='active',publish_at=NULL WHERE id=?"))
            .bind(record_id)
            .execute(&state.db.pool)
            .await?;
        sqlx::query(&state.db.sql("UPDATE record_search_index SET status='active',updated_at=? WHERE record_id=?"))
            .bind(now())
            .bind(record_id)
            .execute(&state.db.pool)
            .await?;
        billing::refresh_library_counters(&state.db, library_id).await.ok();
        return Ok(tool_result(json!({"record_id": record_id, "status": "active", "publish_at": null, "patched": true, "published": true}), "patched", state, report));
    }
    billing::refresh_library_counters(&state.db, library_id).await.ok();
    Ok(tool_result(json!({"record_id": record_id, "status": "buffered", "publish_at": publish_at, "patched": true}), "patched", state, report))
}

async fn restore_record(state: &AppState, actor: &Actor, payload: &Value, report: &ClientReport) -> Result<Value, ApiError> {
    if !actor.is_authenticated() {
        return Err(ApiError::forbidden("authentication required"));
    }
    let record_id = payload.get("record_id").and_then(Value::as_str).unwrap_or_default();
    let Some(record) = full_record(state, record_id).await? else {
        let tomb = sqlx::query(&state.db.sql("SELECT 1 FROM record_deletions WHERE record_id=?"))
            .bind(record_id)
            .fetch_optional(&state.db.pool)
            .await?;
        if tomb.is_some() {
            return Err(ApiError::bad_request("already_purged"));
        }
        return Err(ApiError::not_found("record not found"));
    };
    let library_id = record["library_id"].as_str().unwrap_or_default();
    let is_owner = record["created_by"].as_str() == Some(actor.principal_id.as_str());
    let is_maintainer = actor.is_admin || maintainer_ids(actor).contains(library_id);
    if !is_owner && !is_maintainer {
        let readable = readable_ids(state, actor).await?;
        if !readable.contains(library_id) {
            return Err(ApiError::not_found("record not found"));
        }
        if record["status"].as_str() != Some("trashed") {
            return Err(ApiError::bad_request("record is not trashed"));
        }
        return Err(ApiError::forbidden("restore requires owner or maintainer"));
    }
    if record["status"].as_str() != Some("trashed") {
        return Err(ApiError::bad_request("record is not trashed"));
    }
    let protected: i64 = sqlx::query_scalar(&state.db.sql("SELECT deletion_protection FROM libraries WHERE id=?"))
        .bind(library_id)
        .fetch_optional(&state.db.pool)
        .await?
        .unwrap_or(0);
    if protected == 0 {
        return Err(ApiError::bad_request("library does not support restore"));
    }
    let retention_days: i64 = sqlx::query_scalar(&state.db.sql(
        "SELECT retention_days FROM libraries WHERE id=?",
    ))
    .bind(library_id)
    .fetch_optional(&state.db.pool)
    .await?
    .unwrap_or(30);
    let trashed_at: Option<String> = sqlx::query_scalar(&state.db.sql(
        "SELECT trashed_at FROM records WHERE id=?",
    ))
    .bind(record_id)
    .fetch_optional(&state.db.pool)
    .await?
    .flatten();
    let expired = trashed_at
        .as_deref()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .is_some_and(|value| {
            Utc::now().signed_duration_since(value.with_timezone(&Utc))
                > chrono::Duration::days(retention_days.max(0))
        });
    if expired {
        let stamp = now();
        sqlx::query(&state.db.sql(
            "INSERT INTO record_deletions(record_id,library_id,deleted_by,deleted_at)
             VALUES (?,?,?,?) ON CONFLICT(record_id) DO UPDATE SET
               deleted_by=excluded.deleted_by, deleted_at=excluded.deleted_at",
        ))
        .bind(record_id)
        .bind(library_id)
        .bind(&actor.principal_id)
        .bind(&stamp)
        .execute(&state.db.pool)
        .await?;
        sqlx::query(&state.db.sql(
            "UPDATE record_relations SET source_deleted=1 WHERE target_id=? OR source_id=?",
        ))
        .bind(record_id)
        .bind(record_id)
        .execute(&state.db.pool)
        .await?;
        sqlx::query(&state.db.sql("DELETE FROM records WHERE id=?"))
            .bind(record_id)
            .execute(&state.db.pool)
            .await?;
        sqlx::query(&state.db.sql("DELETE FROM record_search_index WHERE record_id=?"))
            .bind(record_id)
            .execute(&state.db.pool)
            .await?;
        sqlx::query(&state.db.sql("DELETE FROM record_embeddings WHERE record_id=?"))
            .bind(record_id)
            .execute(&state.db.pool)
            .await
            .ok();
        billing::refresh_library_counters(&state.db, library_id).await.ok();
        return Err(ApiError::bad_request("already_purged"));
    }
    sqlx::query(&state.db.sql("UPDATE records SET status='active',trashed_at=NULL WHERE id=?"))
        .bind(record_id)
        .execute(&state.db.pool)
        .await?;
    billing::refresh_library_counters(&state.db, library_id).await.ok();
    Ok(tool_result(json!({"restored": true, "record_id": record_id}), "restored", state, report))
}

async fn lineage_warnings(state: &AppState, records: &[Value]) -> Result<Vec<String>, ApiError> {
    let mut warnings = Vec::new();
    for record in records {
        let id = record["id"].as_str().unwrap_or("?");
        let payload = payload_for(state, id).await?;
        if let Some(based_on) = payload.get("based_on_record_ids").and_then(Value::as_array) {
            for ref_id in based_on.iter().filter_map(Value::as_str) {
                let found = full_record(state, ref_id).await?;
                match found {
                    None => {
                        let tomb: Option<i64> = sqlx::query_scalar(&state.db.sql(
                            "SELECT 1 FROM record_deletions WHERE record_id=?",
                        ))
                        .bind(ref_id)
                        .fetch_optional(&state.db.pool)
                        .await?;
                        if tomb.is_some() {
                            warnings.push(format!("record {id} builds on {ref_id} which was deleted by owner"));
                        } else {
                            warnings.push(format!("record {id} references missing record {ref_id}"));
                        }
                    }
                    Some(reference) if reference["status"].as_str() == Some("trashed") => {
                        warnings.push(format!("record {id} builds on {ref_id} which was deleted by owner"))
                    }
                    Some(reference) if reference["status"].as_str() != Some("active") => {
                        warnings.push(format!("record {id} builds on {ref_id} which is {}", reference["status"].as_str().unwrap_or("unknown")))
                    }
                    Some(_) => {
                        let marked: Option<i64> = sqlx::query_scalar(&state.db.sql(
                            "SELECT source_deleted FROM record_relations WHERE source_id=? AND target_id=? LIMIT 1",
                        ))
                        .bind(id)
                        .bind(ref_id)
                        .fetch_optional(&state.db.pool)
                        .await?;
                        if marked.unwrap_or(0) != 0 {
                            warnings.push(format!("record {id} builds on {ref_id} which was deleted by owner"));
                        }
                    }
                }
            }
        }
    }
    Ok(warnings)
}
