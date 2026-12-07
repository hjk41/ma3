//! MCP JSON-RPC transport, tool registry, instructions and error mapping.
//!
//! The endpoint is a single Streamable HTTP `POST /mcp`; responses are plain
//! JSON (no SSE). Authentication follows architecture §6.1: `initialize`,
//! `notifications/*`, `ping` and `tools/list` are open, everything else needs
//! a Bearer API key or OAuth access token.

pub(crate) mod errors;
mod format;
mod sessions;
mod tools;
pub(crate) mod whoami;

use std::time::Instant;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::header::{ALLOW, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::ids;
use serde_json::{Value, json};

use crate::middleware;

/// Latest protocol version this server implements.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
/// Supported protocol versions, newest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
/// Header carrying the MCP session id.
pub const SESSION_HEADER: &str = "mcp-session-id";
/// Server name reported in `initialize`.
pub const SERVER_NAME: &str = "ma3";

static INSTRUCTIONS: &str = include_str!("instructions.md");

/// Mount the MCP endpoint.
pub fn router() -> Router<AppCtx> {
    Router::new().route("/mcp", get(http_get).post(http_post))
}

async fn http_get() -> Response {
    let mut response = (
        StatusCode::METHOD_NOT_ALLOWED,
        "SSE is not supported; use POST /mcp",
    )
        .into_response();
    response
        .headers_mut()
        .insert(ALLOW, HeaderValue::from_static("POST"));
    response
}

fn json_response(status: StatusCode, value: Value) -> Response {
    (status, Json(value)).into_response()
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message},
    })
}

fn invalid_params(id: Value, tool: Option<&str>, errors: Vec<tools::ArgumentError>) -> Value {
    let mut data = json!({"errors": errors});
    let message = match tool {
        Some(name) => {
            if let Some((required, valid)) = tools::params_info(name) {
                data["tool"] = json!(name);
                data["required"] = json!(required);
                data["valid_params"] = json!(valid);
                data["hint"] = json!(format!(
                    "{name} accepts only the fields in valid_params; fix the listed paths and retry."
                ));
            }
            format!("Invalid arguments for {name}")
        }
        None => "Invalid params".to_owned(),
    };
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32602,
            "message": message,
            "data": data,
        },
    })
}

/// Record rejected MCP calls so operators can see clients still on v1 settings
/// (e.g. the removed `X-API-Key` header). Never logs credential values.
fn log_unauthenticated(headers: &HeaderMap, method: &str) {
    let has_bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("Bearer "));
    let legacy_api_key_header = headers.contains_key("x-api-key");
    let user_agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(80)
        .collect::<String>();
    tracing::info!(
        method,
        has_bearer,
        legacy_api_key_header,
        user_agent = %user_agent,
        "mcp call rejected: authentication required"
    );
}

fn unauthenticated_response(ctx: &AppCtx) -> Response {
    let base = ctx.config.public_base_url.as_str().trim_end_matches('/');
    let header =
        format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\"");
    let mut response = json_response(
        StatusCode::UNAUTHORIZED,
        json!({
            "jsonrpc": "2.0",
            "id": null,
            "error": {"code": -32001, "message": "authentication required"}
        }),
    );
    if let Ok(value) = HeaderValue::from_str(&header) {
        response.headers_mut().insert(WWW_AUTHENTICATE, value);
    }
    response
}

fn open_method(method: &str) -> bool {
    matches!(method, "initialize" | "ping" | "tools/list") || method.starts_with("notifications/")
}

fn negotiated_version(params: Option<&Value>) -> &'static str {
    let requested = params
        .and_then(|params| params.get("protocolVersion"))
        .and_then(Value::as_str);
    match requested {
        Some(version) if SUPPORTED_PROTOCOL_VERSIONS.contains(&version) => {
            // Echo the requested version; the match guarantees a static lifetime.
            SUPPORTED_PROTOCOL_VERSIONS
                .iter()
                .copied()
                .find(|candidate| *candidate == version)
                .unwrap_or(LATEST_PROTOCOL_VERSION)
        }
        _ => LATEST_PROTOCOL_VERSION,
    }
}

fn client_info(params: Option<&Value>) -> Option<String> {
    let info = params?.get("clientInfo")?;
    let name = info.get("name").and_then(Value::as_str)?;
    let version = info.get("version").and_then(Value::as_str).unwrap_or("");
    if version.is_empty() {
        Some(name.to_owned())
    } else {
        Some(format!("{name}@{version}"))
    }
}

fn session_client(headers: &HeaderMap) -> Option<String> {
    let session_id = headers.get(SESSION_HEADER)?.to_str().ok()?;
    sessions::client_for(session_id)
}

async fn resolve_actor(ctx: &AppCtx, headers: &HeaderMap) -> Option<RequestActor> {
    let mut actor = middleware::resolve_actor(ctx, headers, "/mcp")
        .await
        .ok()
        .flatten();
    if let Some((actor, client)) = actor.as_mut().zip(session_client(headers)) {
        actor.client = Some(client);
    }
    actor
}

async fn http_post(State(ctx): State<AppCtx>, headers: HeaderMap, body: Bytes) -> Response {
    let request: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                rpc_error(
                    &Value::Null,
                    -32700,
                    &format!("Parse error: request body is not valid JSON ({error})"),
                ),
            );
        }
    };

    if request.is_array() {
        return json_response(
            StatusCode::OK,
            rpc_error(
                &Value::Null,
                -32600,
                "Invalid Request: JSON-RPC batches are not supported",
            ),
        );
    }

    let Some(object) = request.as_object() else {
        return json_response(
            StatusCode::OK,
            rpc_error(
                &Value::Null,
                -32600,
                "Invalid Request: expected a JSON object",
            ),
        );
    };

    let id = object.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return json_response(
            StatusCode::OK,
            rpc_error(&id, -32600, "Invalid Request: missing method"),
        );
    };
    let is_notification = !object.contains_key("id");

    if is_notification {
        // `notifications/initialized` and other client notifications need no body.
        return StatusCode::ACCEPTED.into_response();
    }

    let actor = resolve_actor(&ctx, &headers).await;
    if actor.is_none() && !open_method(method) {
        log_unauthenticated(&headers, method);
        return unauthenticated_response(&ctx);
    }

    let params = object.get("params");

    match method {
        "initialize" => {
            let version = negotiated_version(params);
            let client = client_info(params);
            let session_id = ids::new_id("sess_");
            sessions::remember(&session_id, client);
            let result = json!({
                "protocolVersion": version,
                "serverInfo": {
                    "name": SERVER_NAME,
                    "title": SERVER_NAME,
                    "version": ctx
                        .config
                        .service_version
                        .clone()
                        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned()),
                },
                "capabilities": {"tools": {"listChanged": false}},
                "instructions": INSTRUCTIONS,
            });
            let mut response = json_response(StatusCode::OK, rpc_result(id, result));
            if let Ok(value) = HeaderValue::from_str(&session_id) {
                response.headers_mut().insert(SESSION_HEADER, value);
            }
            response
        }
        "ping" => json_response(StatusCode::OK, rpc_result(id, json!({}))),
        "tools/list" => json_response(StatusCode::OK, rpc_result(id, tools::list())),
        "tools/call" => {
            let Some(actor) = actor else {
                log_unauthenticated(&headers, method);
                return unauthenticated_response(&ctx);
            };
            let Some(params) = params.and_then(Value::as_object) else {
                return json_response(
                    StatusCode::OK,
                    invalid_params(
                        id,
                        None,
                        vec![tools::ArgumentError {
                            path: "params".to_owned(),
                            message: "must be an object with name and arguments".to_owned(),
                        }],
                    ),
                );
            };
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return json_response(
                    StatusCode::OK,
                    invalid_params(
                        id,
                        None,
                        vec![tools::ArgumentError {
                            path: "params.name".to_owned(),
                            message: "is required and must be a string".to_owned(),
                        }],
                    ),
                );
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                let detail = ma3_app::knowledge::events::failure_detail(
                    &arguments,
                    Some(json!([{
                        "path": "params.arguments",
                        "message": "must be an object",
                    }])),
                );
                ma3_app::knowledge::events::record_tool_error(
                    &ctx,
                    &actor,
                    name,
                    "invalid_params",
                    Some(&detail),
                )
                .await;
                return json_response(
                    StatusCode::OK,
                    invalid_params(
                        id,
                        Some(name),
                        vec![tools::ArgumentError {
                            path: "params.arguments".to_owned(),
                            message: "must be an object".to_owned(),
                        }],
                    ),
                );
            }
            let started = Instant::now();
            let outcome = tools::call(&ctx, &actor, name, &arguments).await;
            let call_result = match &outcome {
                Ok(value)
                    if !value
                        .get("isError")
                        .and_then(Value::as_bool)
                        .unwrap_or(false) =>
                {
                    "ok"
                }
                _ => "error",
            };
            ma3_app::metrics::mcp_call(name, call_result, started.elapsed().as_secs_f64());
            match outcome {
                Ok(result) => json_response(StatusCode::OK, rpc_result(id, result)),
                Err(tools::CallFailure::InvalidParams(errors)) => {
                    json_response(StatusCode::OK, invalid_params(id, Some(name), errors))
                }
                Err(tools::CallFailure::Tool(error)) => {
                    json_response(StatusCode::OK, rpc_result(id, error.into_result()))
                }
                Err(tools::CallFailure::UnknownTool(name)) => {
                    let names = tools::names();
                    json_response(
                        StatusCode::OK,
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {
                                "code": -32602,
                                "message": format!("Unknown tool: {name}"),
                                "data": {
                                    "hint": format!("Valid tools: {}", names.join(", ")),
                                    "valid_tools": names,
                                },
                            },
                        }),
                    )
                }
            }
        }
        other => json_response(
            StatusCode::OK,
            rpc_error(&id, -32601, &format!("Method not found: {other}")),
        ),
    }
}
