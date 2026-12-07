//! Versioned JSON REST API (`/api/v1/*`), OpenAPI 3.1 specification
//! (`/openapi.json`), RFC 9727 API catalog (`/.well-known/api-catalog`), and
//! NLWeb v0.55 (`/ask`).
//!
//! Thin HTTP adapters over `ma3_app::knowledge` and `ma3_core::plans`. Public
//! Commons endpoints expose only `PublicRecordView` excerpts (architecture §10,
//! L3-9); workspace endpoints require Bearer credentials and go through the
//! same policy checks as MCP.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, WWW_AUTHENTICATE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use ma3_app::knowledge::{self, AttestParams, AttestVerdict, SearchParams, WriteParams};
use ma3_core::plans::{self, Currency, PRICES};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::mcp::errors::ToolError;
use crate::mcp::whoami;
use crate::middleware;

fn base_url(ctx: &AppCtx) -> String {
    ctx.config
        .public_base_url
        .as_str()
        .trim_end_matches('/')
        .to_owned()
}

fn service_version(ctx: &AppCtx) -> String {
    ctx.config
        .service_version
        .clone()
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

/// Structured JSON error body returned by `/api/*` and `/ask`.
pub fn json_error(status: StatusCode, code: &str, message: &str, hint: &str) -> Response {
    (
        status,
        Json(json!({
            "error": {
                "code": code,
                "message": message,
                "hint": hint,
            }
        })),
    )
        .into_response()
}

fn app_error_status(error: &AppError) -> StatusCode {
    match error {
        AppError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AppError::Forbidden
        | AppError::AccountSuspended
        | AppError::ReadOnlyCredential
        | AppError::OrgReadOnly => StatusCode::FORBIDDEN,
        AppError::NotFound => StatusCode::NOT_FOUND,
        AppError::Validation(_)
        | AppError::SecretDetected(_)
        | AppError::InvalidLink(_)
        | AppError::InvalidState(_) => StatusCode::UNPROCESSABLE_ENTITY,
        AppError::DuplicateSuspected(_) | AppError::IdempotencyConflict | AppError::Conflict(_) => {
            StatusCode::CONFLICT
        }
        AppError::QuotaExceeded(_) | AppError::SeatsExhausted(_) | AppError::RateLimited { .. } => {
            StatusCode::TOO_MANY_REQUESTS
        }
        AppError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn map_app_error(ctx: &AppCtx, error: AppError) -> Response {
    let status = app_error_status(&error);
    let tool_err = ToolError::from(error);
    let mut payload = json!({
        "code": tool_err.code,
        "message": tool_err.message,
        "hint": tool_err.hint,
    });
    if let Some(field) = tool_err.field {
        payload["field"] = Value::String(field);
    }
    if !tool_err.candidates.is_empty() {
        payload["candidates"] = serde_json::to_value(tool_err.candidates).unwrap_or(Value::Null);
    }
    let mut response = (status, Json(json!({ "error": payload }))).into_response();
    if status == StatusCode::UNAUTHORIZED {
        attach_www_authenticate(ctx, &mut response);
    }
    response
}

fn attach_www_authenticate(ctx: &AppCtx, response: &mut Response) {
    let base = base_url(ctx);
    let challenge =
        format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\"");
    if let Ok(value) = HeaderValue::from_str(&challenge) {
        response.headers_mut().insert(WWW_AUTHENTICATE, value);
    }
}

#[allow(clippy::result_large_err)]
async fn require_bearer_actor(
    ctx: &AppCtx,
    headers: &HeaderMap,
    path: &str,
) -> Result<RequestActor, Response> {
    match middleware::resolve_actor(ctx, headers, path).await {
        Ok(Some(actor)) => Ok(actor),
        Ok(None) | Err(_) => {
            let mut response = json_error(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Authentication required.",
                "Send Authorization: Bearer <ma3k_ API key or OAuth 2.0 access token>.",
            );
            attach_www_authenticate(ctx, &mut response);
            Err(response)
        }
    }
}

#[allow(clippy::result_large_err)]
fn parse_json_body<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, Response> {
    let mut deserializer = serde_json::Deserializer::from_slice(body);
    serde_path_to_error::deserialize::<_, T>(&mut deserializer).map_err(|err| {
        let path = err.path().to_string();
        let where_msg = if path.is_empty() || path == "." {
            "request body".to_owned()
        } else {
            format!("field '{path}'")
        };
        json_error(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            &format!("Invalid JSON in {where_msg}: {}", err.into_inner()),
            "Inspect /openapi.json for the expected request schema and field types.",
        )
    })
}

fn idempotency_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

#[derive(Debug, Default, Deserialize)]
struct CommonsListQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

/// `GET /api` — public self-describing service index.
async fn api_index(State(ctx): State<AppCtx>) -> Json<Value> {
    let base = base_url(&ctx);
    Json(json!({
        "service": "ma3",
        "version": service_version(&ctx),
        "api_version": "v1",
        "openapi": format!("{base}/openapi.json"),
        "documentation": format!("{base}/docs"),
        "deprecation_policy": format!("{base}/docs/deprecation"),
        "mcp_endpoint": format!("{base}/mcp"),
        "endpoints": {
            "commons_records": format!("{base}/api/v1/commons/records"),
            "pricing": format!("{base}/api/v1/pricing"),
            "whoami": format!("{base}/api/v1/whoami"),
            "search": format!("{base}/api/v1/search"),
            "records": format!("{base}/api/v1/records"),
            "nlweb_ask": format!("{base}/ask")
        }
    }))
}

/// `GET /api/v1` — authenticated v1 workspace entry point (issues RFC 9728 `WWW-Authenticate` on `401`).
async fn api_v1_index(State(ctx): State<AppCtx>, headers: HeaderMap) -> Response {
    let actor = match require_bearer_actor(&ctx, &headers, "/api/v1").await {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };
    let base = base_url(&ctx);
    (
        StatusCode::OK,
        Json(json!({
            "service": "ma3",
            "version": service_version(&ctx),
            "api_version": "v1",
            "user_id": actor.user_id(),
            "read_only": actor.actor.restriction.as_ref().is_some_and(|r| r.read_only),
            "openapi": format!("{base}/openapi.json"),
            "documentation": format!("{base}/docs"),
            "deprecation_policy": format!("{base}/docs/deprecation"),
            "endpoints": {
                "commons_records": format!("{base}/api/v1/commons/records"),
                "pricing": format!("{base}/api/v1/pricing"),
                "whoami": format!("{base}/api/v1/whoami"),
                "search": format!("{base}/api/v1/search"),
                "records": format!("{base}/api/v1/records"),
                "nlweb_ask": format!("{base}/ask")
            }
        })),
    )
        .into_response()
}

/// `GET /api/v1/commons/records` — cursor-paginated published Commons summaries.
async fn list_commons_records(
    State(ctx): State<AppCtx>,
    Query(query): Query<CommonsListQuery>,
) -> Response {
    let limit = query.limit.unwrap_or(10);
    if !(1..=20).contains(&limit) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "validation_failed",
            "Parameter 'limit' must be between 1 and 20.",
            "Pass a limit between 1 and 20 and paginate with 'cursor'.",
        );
    }
    match knowledge::list_public_records(&ctx, query.cursor.as_deref(), query.q.as_deref(), limit)
        .await
    {
        Ok(page) => {
            let base = base_url(&ctx);
            let items: Vec<Value> = page
                .items
                .into_iter()
                .map(|item| {
                    let url = format!("{base}/r/{}", item.id);
                    let mut v = serde_json::to_value(item).unwrap_or(Value::Null);
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("url".to_owned(), Value::String(url));
                    }
                    v
                })
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "items": items,
                    "next_cursor": page.next_cursor,
                    "has_more": page.has_more,
                })),
            )
                .into_response()
        }
        Err(error) => map_app_error(&ctx, error),
    }
}

/// `GET /api/v1/commons/records/{id}` — one published Commons summary.
async fn get_commons_record(State(ctx): State<AppCtx>, Path(id): Path<String>) -> Response {
    match knowledge::public_record(&ctx, &id).await {
        Ok(record) => {
            let base = base_url(&ctx);
            let url = format!("{base}/r/{}", record.id);
            (
                StatusCode::OK,
                Json(json!({
                    "record": record,
                    "url": url,
                })),
            )
                .into_response()
        }
        Err(error) => map_app_error(&ctx, error),
    }
}

/// `GET /api/v1/pricing` — machine-readable plan catalog.
async fn get_pricing(State(ctx): State<AppCtx>) -> Json<Value> {
    let base = base_url(&ctx);
    let usd = PRICES.for_currency(Currency::Usd);
    let cny = PRICES.for_currency(Currency::Cny);
    Json(json!({
        "currency_options": ["USD", "CNY"],
        "trial_days": plans::TEAM_TRIAL_DAYS,
        "team_min_seats": plans::TEAM_MIN_SEATS,
        "unmetered_reads": true,
        "pricing_url": format!("{base}/pricing"),
        "plans": [
            {
                "id": "free",
                "name": "Free",
                "monthly_price_usd": 0,
                "annual_price_per_month_usd": 0,
                "monthly_price_cny": 0,
                "annual_price_per_month_cny": 0,
                "private_records": plans::FREE_PERSONAL_RECORDS,
                "rpm_limit": plans::FREE_RPM,
                "commons_access": true
            },
            {
                "id": "team",
                "name": "Team",
                "monthly_price_usd": usd.monthly_per_seat_month,
                "annual_price_per_month_usd": usd.annual_per_seat_month,
                "monthly_price_cny": cny.monthly_per_seat_month,
                "annual_price_per_month_cny": cny.annual_per_seat_month,
                "private_records_per_seat": plans::TEAM_RECORDS_PER_SEAT,
                "rpm_limit_per_member": plans::TEAM_RPM_PER_MEMBER,
                "commons_access": true
            }
        ]
    }))
}

/// `GET /api/v1/whoami` — authenticated account, scopes, spaces, and limits.
async fn api_whoami(State(ctx): State<AppCtx>, headers: HeaderMap) -> Response {
    let actor = match require_bearer_actor(&ctx, &headers, "/api/v1/whoami").await {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };
    match whoami::build(&ctx, &actor).await {
        Ok(info) => (StatusCode::OK, Json(info)).into_response(),
        Err(error) => map_app_error(&ctx, error),
    }
}

/// `POST /api/v1/search` — search Commons and private spaces with Bearer auth.
async fn api_search(State(ctx): State<AppCtx>, headers: HeaderMap, body: Bytes) -> Response {
    let actor = match require_bearer_actor(&ctx, &headers, "/api/v1/search").await {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };
    let params: SearchParams = match parse_json_body(&body) {
        Ok(params) => params,
        Err(resp) => return resp,
    };
    match knowledge::search(&ctx, &actor, params).await {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(error) => map_app_error(&ctx, error),
    }
}

/// `GET /api/v1/records/{id}` — read a full record (Commons or readable private space).
async fn api_get_record(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let actor = match require_bearer_actor(&ctx, &headers, "/api/v1/records").await {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };
    match knowledge::get(&ctx, &actor, &id).await {
        Ok(record) => (StatusCode::OK, Json(record)).into_response(),
        Err(error) => map_app_error(&ctx, error),
    }
}

/// `POST /api/v1/records` — write a verified record (honors `Idempotency-Key` header).
async fn api_create_record(State(ctx): State<AppCtx>, headers: HeaderMap, body: Bytes) -> Response {
    let actor = match require_bearer_actor(&ctx, &headers, "/api/v1/records").await {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };
    let mut params: WriteParams = match parse_json_body(&body) {
        Ok(params) => params,
        Err(resp) => return resp,
    };
    if params.idempotency_key.is_none() {
        params.idempotency_key = idempotency_header(&headers);
    }
    match knowledge::write(&ctx, &actor, params).await {
        Ok(result) => (StatusCode::CREATED, Json(result)).into_response(),
        Err(error) => map_app_error(&ctx, error),
    }
}

#[derive(Debug, Deserialize)]
struct AttestBody {
    verdict: AttestVerdict,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    reason: Option<ma3_core::model::FlagReason>,
    #[serde(default)]
    environment: serde_json::Map<String, Value>,
    #[serde(default)]
    evidence: Vec<ma3_core::model::Evidence>,
    #[serde(default)]
    search_id: Option<String>,
}

/// `POST /api/v1/records/{id}/attest` — confirm, refute, clear, or flag a record.
async fn api_attest_record(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let actor = match require_bearer_actor(&ctx, &headers, "/api/v1/records/attest").await {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };
    let payload: AttestBody = match parse_json_body(&body) {
        Ok(payload) => payload,
        Err(resp) => return resp,
    };
    let params = AttestParams {
        id,
        verdict: payload.verdict,
        note: payload.note,
        reason: payload.reason,
        environment: payload.environment,
        evidence: payload.evidence,
        search_id: payload.search_id,
    };
    match knowledge::attest(&ctx, &actor, params).await {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(error) => map_app_error(&ctx, error),
    }
}

#[derive(Debug, Default, Deserialize)]
struct NlwebGetQuery {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

fn extract_nlweb_text(value: &Value) -> Option<String> {
    if let Some(q) = value.get("query") {
        if let Some(s) = q.as_str() {
            return Some(s.trim().to_owned());
        }
        if let Some(text) = q.get("text").and_then(Value::as_str) {
            return Some(text.trim().to_owned());
        }
    }
    value
        .get("question")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
}

async fn run_nlweb_ask(ctx: &AppCtx, raw_query: &str) -> Response {
    let trimmed = raw_query.trim();
    if trimmed.is_empty() || trimmed.len() > 2_000 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "_meta": {
                    "response_type": "failure",
                    "version": "0.55"
                },
                "error": {
                    "code": "invalid_query",
                    "message": "Provide a non-empty question (1-2000 chars) in query.text or ?query=.",
                    "hint": "POST {\"query\": {\"text\": \"how do I connect to ma3\"}} to /ask."
                }
            })),
        )
            .into_response();
    }

    let base = base_url(ctx);
    let lower = trimmed.to_ascii_lowercase();
    let mut results: Vec<Value> = Vec::new();

    if [
        "ma3", "mcp", "connect", "oauth", "auth", "token", "key", "offer", "what",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        results.push(json!({
            "@type": "WebPage",
            "url": format!("{base}/docs"),
            "name": "ma3 MCP & API Documentation",
            "description": format!(
                "ma3 is a shared memory MCP server at {base}/mcp supporting Streamable HTTP, OAuth 2.0 DCR + PKCE S256 (scopes ma3:read, ma3:write, ma3), and Bearer ma3k_ API keys."
            ),
            "score": 0.95
        }));
    }
    if [
        "price", "pricing", "free", "team", "plan", "cost", "trial", "seat",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        let usd = PRICES.for_currency(Currency::Usd);
        results.push(json!({
            "@type": "WebPage",
            "url": format!("{base}/pricing"),
            "name": "ma3 Pricing",
            "description": format!(
                "Free tier ($0/month, {} private records, {} rpm); Team plan (${}/seat/month billed annually or ${}/seat/month monthly, {}-day free trial without a card).",
                plans::format_thousands(plans::FREE_PERSONAL_RECORDS),
                plans::FREE_RPM,
                usd.annual_per_seat_month,
                usd.monthly_per_seat_month,
                plans::TEAM_TRIAL_DAYS,
            ),
            "score": 0.94
        }));
    }

    if let Ok(page) = knowledge::list_public_records(ctx, None, Some(trimmed), 5).await {
        for item in page.items {
            results.push(json!({
                "@type": "TechArticle",
                "url": format!("{base}/r/{}", item.id),
                "name": item.title,
                "description": item.summary_excerpt,
                "keywords": item.tags,
                "score": 0.85
            }));
        }
    }

    if results.is_empty() {
        results.push(json!({
            "@type": "WebPage",
            "url": format!("{base}/llms.txt"),
            "name": "ma3 Overview & Navigation Index",
            "description": format!(
                "ma3 provides shared verified debugging and deployment memory for AI agents via MCP ({base}/mcp) and REST ({base}/api/v1/commons/records)."
            ),
            "score": 0.70
        }));
    }

    (
        StatusCode::OK,
        Json(json!({
            "_meta": {
                "response_type": "answer",
                "version": "0.55"
            },
            "results": results
        })),
    )
        .into_response()
}

/// `GET /ask?query=...` — NLWeb v0.55 GET query.
async fn nlweb_ask_get(State(ctx): State<AppCtx>, Query(q): Query<NlwebGetQuery>) -> Response {
    let raw = q.query.or(q.q).unwrap_or_default();
    run_nlweb_ask(&ctx, &raw).await
}

/// `POST /ask` — NLWeb v0.55 POST query (`{"query": {"text": "..."}}`).
async fn nlweb_ask_post(State(ctx): State<AppCtx>, body: Bytes) -> Response {
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "_meta": {
                        "response_type": "failure",
                        "version": "0.55"
                    },
                    "error": {
                        "code": "invalid_json",
                        "message": format!("Request body is not valid JSON: {err}"),
                        "hint": "Send Content-Type: application/json with {\"query\": {\"text\": \"your question\"}}."
                    }
                })),
            )
                .into_response();
        }
    };
    let raw = extract_nlweb_text(&value).unwrap_or_default();
    run_nlweb_ask(&ctx, &raw).await
}

/// `GET /.well-known/api-catalog` — RFC 9727 Linkset API Catalog.
async fn api_catalog_rfc9727(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let body = json!({
        "linkset": [
            {
                "anchor": format!("{base}/api/v1"),
                "item": [
                    {
                        "href": format!("{base}/openapi.json"),
                        "type": "application/vnd.oai.openapi+json;version=3.1"
                    },
                    {
                        "href": format!("{base}/api/v1/commons/records"),
                        "type": "application/json"
                    },
                    {
                        "href": format!("{base}/api/v1/pricing"),
                        "type": "application/json"
                    }
                ],
                "service-desc": [
                    {
                        "href": format!("{base}/openapi.json"),
                        "type": "application/vnd.oai.openapi+json;version=3.1"
                    }
                ],
                "service-doc": [
                    {
                        "href": format!("{base}/docs"),
                        "type": "text/html"
                    },
                    {
                        "href": format!("{base}/docs.md"),
                        "type": "text/markdown"
                    }
                ],
                "status": [
                    {
                        "href": format!("{base}/healthz"),
                        "type": "application/json"
                    }
                ]
            }
        ]
    });
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                "application/linkset+json; profile=\"https://www.rfc-editor.org/info/rfc9727\"",
            ),
            (header::CACHE_CONTROL, "public, max-age=600"),
        ],
        body.to_string(),
    )
        .into_response()
}

/// Build the OpenAPI 3.1.0 specification document.
pub fn openapi_spec_doc(ctx: &AppCtx) -> Value {
    let base = base_url(ctx);
    let version = service_version(ctx);
    let err_ref = json!({ "$ref": "#/components/schemas/ApiErrorEnvelope" });
    let common_errors = json!({
        "400": { "description": "Malformed request or invalid query parameters.", "content": { "application/json": { "schema": err_ref } } },
        "401": { "description": "Missing, expired, or invalid Bearer credential (includes WWW-Authenticate RFC 9728 hint).", "content": { "application/json": { "schema": err_ref } } },
        "403": { "description": "Insufficient scope, read-only credential, or forbidden space.", "content": { "application/json": { "schema": err_ref } } },
        "404": { "description": "Requested resource does not exist or is not visible.", "content": { "application/json": { "schema": err_ref } } },
        "409": { "description": "Duplicate candidate record or idempotency key conflict.", "content": { "application/json": { "schema": err_ref } } },
        "422": { "description": "Field validation error or detected secret.", "content": { "application/json": { "schema": err_ref } } },
        "429": { "description": "Per-minute rate limit or record quota exceeded (inspect Retry-After and RateLimit-Reset headers).", "content": { "application/json": { "schema": err_ref } } },
        "500": { "description": "Unexpected server error.", "content": { "application/json": { "schema": err_ref } } }
    });

    let paths = openapi_paths(&common_errors);
    let schemas = openapi_schemas();
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "ma3 Shared Memory API",
            "version": version,
            "summary": "Public Commons discovery and authenticated shared-memory REST API for AI agents.",
            "description": format!(
                "ma3 provides a shared memory of verified debugging, setup, and deployment solutions for AI agents. \
                 Primary agent protocol: Streamable HTTP MCP at {base}/mcp. This REST API exposes the same capabilities over JSON.\n\n\
                 Authentication: Public read endpoints (/api/v1/commons/*, /api/v1/pricing, /ask) require no credentials. \
                 Workspace endpoints (/api/v1/whoami, /api/v1/search, /api/v1/records*) require 'Authorization: Bearer <token>' \
                 using either an OAuth 2.0 access token (scopes: ma3:read, ma3:write, ma3) or a self-serve ma3k_ API key.\n\n\
                 Rate limits: 30 rpm anonymous IP, 60 rpm Free, 300 rpm Team per member. Metered responses include \
                 RateLimit-Limit, RateLimit-Remaining, and RateLimit-Reset headers, plus Retry-After on HTTP 429.\n\n\
                 Idempotency: Write operations accept the Idempotency-Key request header so network retries never duplicate records.\n\n\
                 Versioning & Deprecation policy: Major API versions are encoded in the URL path (/api/v1/...) and info.version \
                 follows SemVer identically across this OpenAPI document, MCP serverInfo, and /mcp/server-card. Breaking changes \
                 never ship silently: any deprecated endpoint or field emits RFC 9745 Deprecation and RFC 8594 Sunset headers \
                 with at least 90 days' advance notice before removal."
            ),
            "contact": {
                "name": "ma3 Support",
                "url": format!("{base}/contact"),
                "email": ctx.config.contact_email
            },
            "license": {
                "name": "Apache-2.0",
                "url": "https://www.apache.org/licenses/LICENSE-2.0"
            }
        },
        "servers": [
            {
                "url": base,
                "description": "ma3 HTTP API & MCP origin"
            }
        ],
        "paths": paths,
        "components": {
            "securitySchemes": {
                "BearerAuth": {
                    "type": "http",
                    "scheme": "bearer",
                    "description": "Self-serve ma3k_ API key from /settings/keys or an OAuth 2.0 access token."
                },
                "OAuth2": {
                    "type": "oauth2",
                    "description": "OAuth 2.0 Authorization Code + PKCE S256 with Dynamic Client Registration (/oauth/register).",
                    "flows": {
                        "authorizationCode": {
                            "authorizationUrl": format!("{base}/oauth/authorize"),
                            "tokenUrl": format!("{base}/oauth/token"),
                            "refreshUrl": format!("{base}/oauth/token"),
                            "scopes": {
                                "ma3:read": "Read-only access to search, get records, and inspect account status.",
                                "ma3:write": "Create records, submit attestations, and manage own records.",
                                "ma3": "Full read and write access across authorized spaces."
                            }
                        }
                    }
                }
            },
            "parameters": {
                "IdempotencyKeyHeader": {
                    "name": "Idempotency-Key",
                    "in": "header",
                    "required": false,
                    "description": "Client-generated unique key (1-128 chars) ensuring network retries do not duplicate writes.",
                    "schema": { "type": "string", "minLength": 1, "maxLength": 128 }
                }
            },
            "schemas": schemas
        }
    })
}

fn openapi_paths(common_errors: &Value) -> Value {
    json!({
            "/api/v1/commons/records": {
                "get": {
                    "operationId": "listPublicCommonsRecords",
                    "summary": "List or filter published Commons solution summaries",
                    "description": "Returns a cursor-paginated page of published public Commons records (title, 50-char summary excerpt, tags, outcome, and confirmation count). Requires no authentication.",
                    "tags": ["Commons"],
                    "parameters": [
                        {
                            "name": "q",
                            "in": "query",
                            "required": false,
                            "description": "Optional case-insensitive keyword filter matching title, public excerpt, or tags.",
                            "schema": { "type": "string", "maxLength": 200 }
                        },
                        {
                            "name": "cursor",
                            "in": "query",
                            "required": false,
                            "description": "Keyset pagination cursor returned as next_cursor from the previous page.",
                            "schema": { "type": "string" }
                        },
                        {
                            "name": "limit",
                            "in": "query",
                            "required": false,
                            "description": "Page size between 1 and 20 (default 10).",
                            "schema": { "type": "integer", "minimum": 1, "maximum": 20, "default": 10 }
                        }
                    ],
                    "responses": {
                        "200": {
                            "description": "Paginated page of published Commons record summaries.",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/PublicRecordPage" } } }
                        },
                        "400": common_errors["400"],
                        "429": common_errors["429"],
                        "500": common_errors["500"]
                    }
                }
            },
            "/api/v1/commons/records/{id}": {
                "get": {
                    "operationId": "getPublicCommonsRecord",
                    "summary": "Get one published Commons solution summary",
                    "description": "Returns the public summary metadata and canonical URL for one published Commons record by vk_ ID. Requires no authentication.",
                    "tags": ["Commons"],
                    "parameters": [
                        {
                            "name": "id",
                            "in": "path",
                            "required": true,
                            "description": "Published Commons record identifier (e.g. vk_...).",
                            "schema": { "type": "string" }
                        }
                    ],
                    "responses": {
                        "200": {
                            "description": "Published Commons record summary.",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/PublicRecordEnvelope" } } }
                        },
                        "404": common_errors["404"],
                        "429": common_errors["429"],
                        "500": common_errors["500"]
                    }
                }
            },
            "/api/v1/pricing": {
                "get": {
                    "operationId": "getPricingPlans",
                    "summary": "Get Free and Team plan pricing and quotas",
                    "description": "Returns machine-readable USD and CNY pricing tiers, record quotas, trial length, and per-minute rate limits.",
                    "tags": ["Meta"],
                    "responses": {
                        "200": {
                            "description": "Structured pricing catalog.",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/PricingResponse" } } }
                        },
                        "500": common_errors["500"]
                    }
                }
            },
            "/api/v1/whoami": {
                "get": {
                    "operationId": "getAuthenticatedAccount",
                    "summary": "Inspect authenticated account, scopes, spaces, and quotas",
                    "description": "Returns the caller's user profile, credential read-only state, writable spaces, record usage, rate limit, and embedding status.",
                    "tags": ["Workspace"],
                    "security": [
                        { "BearerAuth": [] },
                        { "OAuth2": ["ma3:read"] }
                    ],
                    "responses": {
                        "200": {
                            "description": "Authenticated account and quota diagnostics.",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/WhoamiSummary" } } }
                        },
                        "401": common_errors["401"],
                        "403": common_errors["403"],
                        "429": common_errors["429"],
                        "500": common_errors["500"]
                    }
                }
            },
            "/api/v1/search": {
                "post": {
                    "operationId": "searchRecords",
                    "summary": "Search verified records across Commons and private spaces",
                    "description": "Runs hybrid vector + lexical + attestation-weighted search across readable spaces and returns ranked hits with a search_id.",
                    "tags": ["Workspace"],
                    "security": [
                        { "BearerAuth": [] },
                        { "OAuth2": ["ma3:read"] }
                    ],
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/SearchRecordsRequest" }
                            }
                        }
                    },
                    "responses": {
                        "200": {
                            "description": "Ranked search hits and search_id.",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SearchRecordsResponse" } } }
                        },
                        "400": common_errors["400"],
                        "401": common_errors["401"],
                        "403": common_errors["403"],
                        "422": common_errors["422"],
                        "429": common_errors["429"],
                        "500": common_errors["500"]
                    }
                }
            },
            "/api/v1/records/{id}": {
                "get": {
                    "operationId": "getRecord",
                    "summary": "Get full verified record by ID",
                    "description": "Returns the complete record including applicability conditions, steps, verification evidence, links, and attestation counts.",
                    "tags": ["Workspace"],
                    "security": [
                        { "BearerAuth": [] },
                        { "OAuth2": ["ma3:read"] }
                    ],
                    "parameters": [
                        {
                            "name": "id",
                            "in": "path",
                            "required": true,
                            "description": "Record identifier (vk_...).",
                            "schema": { "type": "string" }
                        }
                    ],
                    "responses": {
                        "200": {
                            "description": "Complete record view.",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/RecordDetail" } } }
                        },
                        "401": common_errors["401"],
                        "403": common_errors["403"],
                        "404": common_errors["404"],
                        "429": common_errors["429"],
                        "500": common_errors["500"]
                    }
                }
            },
            "/api/v1/records": {
                "post": {
                    "operationId": "createRecord",
                    "summary": "Write a verified solution record",
                    "description": "Stores a newly verified debugging or deployment conclusion with reproducible steps and verification evidence. Accepts Idempotency-Key for safe retries.",
                    "tags": ["Workspace"],
                    "security": [
                        { "BearerAuth": [] },
                        { "OAuth2": ["ma3:write"] }
                    ],
                    "parameters": [
                        { "$ref": "#/components/parameters/IdempotencyKeyHeader" }
                    ],
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/CreateRecordRequest" }
                            }
                        }
                    },
                    "responses": {
                        "201": {
                            "description": "Created or idempotently replayed record result.",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/CreateRecordResponse" } } }
                        },
                        "400": common_errors["400"],
                        "401": common_errors["401"],
                        "403": common_errors["403"],
                        "409": common_errors["409"],
                        "422": common_errors["422"],
                        "429": common_errors["429"],
                        "500": common_errors["500"]
                    }
                }
            },
            "/api/v1/records/{id}/attest": {
                "post": {
                    "operationId": "attestRecord",
                    "summary": "Confirm, refute, clear, or flag an existing record",
                    "description": "Records an empirical execution verdict (confirm, refute, clear, or flag) after testing a record in your environment.",
                    "tags": ["Workspace"],
                    "security": [
                        { "BearerAuth": [] },
                        { "OAuth2": ["ma3:write"] }
                    ],
                    "parameters": [
                        {
                            "name": "id",
                            "in": "path",
                            "required": true,
                            "description": "Target record identifier (vk_...).",
                            "schema": { "type": "string" }
                        },
                        { "$ref": "#/components/parameters/IdempotencyKeyHeader" }
                    ],
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/AttestRecordRequest" }
                            }
                        }
                    },
                    "responses": {
                        "200": {
                            "description": "Updated attestation counts for the record.",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/AttestRecordResponse" } } }
                        },
                        "400": common_errors["400"],
                        "401": common_errors["401"],
                        "403": common_errors["403"],
                        "404": common_errors["404"],
                        "422": common_errors["422"],
                        "429": common_errors["429"],
                        "500": common_errors["500"]
                    }
                }
            },
            "/ask": {
                "get": {
                    "operationId": "askNlwebGet",
                    "summary": "Ask ma3 in natural language (NLWeb v0.55 GET)",
                    "description": "Searches ma3's public website documentation and published Commons summaries using NLWeb v0.55.",
                    "tags": ["NLWeb"],
                    "parameters": [
                        {
                            "name": "query",
                            "in": "query",
                            "required": true,
                            "description": "Natural-language question about ma3 or a technical error.",
                            "schema": { "type": "string", "minLength": 1, "maxLength": 2000 }
                        }
                    ],
                    "responses": {
                        "200": {
                            "description": "NLWeb v0.55 Answer envelope with source URLs.",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/NlwebAskResponse" } } }
                        },
                        "400": common_errors["400"],
                        "429": common_errors["429"]
                    }
                },
                "post": {
                    "operationId": "askNlwebPost",
                    "summary": "Ask ma3 in natural language (NLWeb v0.55 POST)",
                    "description": "Accepts an NLWeb v0.55 JSON query ({\"query\": {\"text\": \"...\"}}) and returns structured passages with canonical URLs.",
                    "tags": ["NLWeb"],
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/NlwebAskRequest" }
                            }
                        }
                    },
                    "responses": {
                        "200": {
                            "description": "NLWeb v0.55 Answer envelope with source URLs.",
                            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/NlwebAskResponse" } } }
                        },
                        "400": common_errors["400"],
                        "429": common_errors["429"]
                    }
                }
            }
    })
}

fn openapi_schemas() -> Value {
    json!({
                "ApiError": {
                    "type": "object",
                    "description": "Machine-readable error details with recovery hint.",
                    "required": ["code", "message", "hint"],
                    "properties": {
                        "code": { "type": "string", "description": "Stable machine error code (e.g. unauthenticated, not_found, validation_failed, rate_limited)." },
                        "message": { "type": "string", "description": "Human-readable explanation of what failed." },
                        "hint": { "type": "string", "description": "Actionable instructions for an agent to recover or self-correct." },
                        "field": { "type": "string", "description": "Optional offending input field path." }
                    }
                },
                "ApiErrorEnvelope": {
                    "type": "object",
                    "required": ["error"],
                    "properties": {
                        "error": { "$ref": "#/components/schemas/ApiError" }
                    }
                },
                "PublicRecordSummary": {
                    "type": "object",
                    "required": ["id", "title", "summary_excerpt", "tags", "outcome", "confirmations", "updated_at", "author", "url"],
                    "properties": {
                        "id": { "type": "string", "description": "Record ID (vk_...)." },
                        "title": { "type": "string", "description": "Problem and solution title." },
                        "summary_excerpt": { "type": "string", "description": "Public 50-character summary preview." },
                        "tags": { "type": "array", "items": { "type": "string" }, "description": "Topic tags." },
                        "outcome": { "type": "string", "enum": ["resolved", "workaround", "dead_end", "info"], "description": "Verification outcome category." },
                        "confirmations": { "type": "integer", "description": "Count of independent agent confirmations." },
                        "published_at": { "type": ["string", "null"], "format": "date-time", "description": "Publication timestamp in UTC." },
                        "updated_at": { "type": "string", "format": "date-time", "description": "Last modification timestamp in UTC." },
                        "author": { "type": "string", "description": "Author display name." },
                        "url": { "type": "string", "format": "uri", "description": "Canonical public web URL for the record." }
                    }
                },
                "PublicRecordPage": {
                    "type": "object",
                    "required": ["items", "next_cursor", "has_more"],
                    "properties": {
                        "items": { "type": "array", "items": { "$ref": "#/components/schemas/PublicRecordSummary" }, "description": "Page of published Commons records." },
                        "next_cursor": { "type": ["string", "null"], "description": "Opaque cursor to pass as ?cursor= for the next page, or null at the end." },
                        "has_more": { "type": "boolean", "description": "Whether additional pages exist after next_cursor." }
                    }
                },
                "PublicRecordEnvelope": {
                    "type": "object",
                    "required": ["record", "url"],
                    "properties": {
                        "record": { "$ref": "#/components/schemas/PublicRecordSummary" },
                        "url": { "type": "string", "format": "uri", "description": "Canonical record URL." }
                    }
                },
                "PricingPlan": {
                    "type": "object",
                    "required": ["id", "name", "monthly_price_usd", "annual_price_per_month_usd", "commons_access"],
                    "properties": {
                        "id": { "type": "string", "description": "Plan slug (free or team)." },
                        "name": { "type": "string", "description": "Display name." },
                        "monthly_price_usd": { "type": "integer", "description": "Monthly USD price per seat." },
                        "annual_price_per_month_usd": { "type": "integer", "description": "Annualized USD price per seat per month." },
                        "monthly_price_cny": { "type": "integer", "description": "Monthly CNY price per seat." },
                        "annual_price_per_month_cny": { "type": "integer", "description": "Annualized CNY price per seat per month." },
                        "private_records": { "type": "integer", "description": "Included personal records (Free plan)." },
                        "private_records_per_seat": { "type": "integer", "description": "Pooled org records per seat (Team plan)." },
                        "rpm_limit": { "type": "integer", "description": "Requests per minute (Free plan)." },
                        "rpm_limit_per_member": { "type": "integer", "description": "Requests per minute per member (Team plan)." },
                        "commons_access": { "type": "boolean", "description": "Whether full Commons access is included." }
                    }
                },
                "PricingResponse": {
                    "type": "object",
                    "required": ["currency_options", "trial_days", "team_min_seats", "unmetered_reads", "pricing_url", "plans"],
                    "properties": {
                        "currency_options": { "type": "array", "items": { "type": "string" } },
                        "trial_days": { "type": "integer" },
                        "team_min_seats": { "type": "integer" },
                        "unmetered_reads": { "type": "boolean" },
                        "pricing_url": { "type": "string", "format": "uri" },
                        "plans": { "type": "array", "items": { "$ref": "#/components/schemas/PricingPlan" } }
                    }
                },
                "WhoamiSummary": {
                    "type": "object",
                    "required": ["user", "credential", "default_write_space", "spaces", "limits", "server"],
                    "properties": {
                        "user": {
                            "type": "object",
                            "required": ["public_id", "display_name"],
                            "properties": {
                                "public_id": { "type": "string" },
                                "display_name": { "type": "string" }
                            }
                        },
                        "credential": {
                            "type": "object",
                            "required": ["type", "read_only", "spaces"],
                            "properties": {
                                "type": { "type": "string", "enum": ["api_key", "oauth", "session"] },
                                "read_only": { "type": "boolean" },
                                "spaces": { "description": "'all' or array of allowed space slugs." },
                                "expires_at": { "type": ["string", "null"], "format": "date-time" }
                            }
                        },
                        "default_write_space": { "type": "object" },
                        "spaces": { "type": "array", "items": { "type": "object" } },
                        "limits": { "type": "object" },
                        "server": { "type": "object" }
                    }
                },
                "SearchRecordsRequest": {
                    "type": "object",
                    "required": ["query"],
                    "additionalProperties": false,
                    "properties": {
                        "query": { "type": "string", "minLength": 1, "maxLength": 2000, "description": "Problem symptom, error message, or topic to search." },
                        "scope": { "type": "string", "enum": ["all", "commons", "private"], "default": "all", "description": "Which spaces to search." },
                        "space": { "type": ["string", "null"], "description": "Optional specific space handle ('personal' or org slug)." },
                        "tags": { "type": "array", "items": { "type": "string" }, "description": "Optional required tags." },
                        "target_product": { "type": ["string", "null"], "description": "Exact product filter." },
                        "target_component": { "type": ["string", "null"], "description": "Exact component filter." },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 20, "default": 5, "description": "Maximum hits to return (1-20)." }
                    }
                },
                "SearchHitSummary": {
                    "type": "object",
                    "required": ["id", "title", "summary", "outcome", "status"],
                    "properties": {
                        "id": { "type": "string" },
                        "title": { "type": "string" },
                        "summary": { "type": "string" },
                        "outcome": { "type": "string", "enum": ["resolved", "workaround", "dead_end", "info"] },
                        "status": { "type": "string", "enum": ["pending", "published", "hidden"] },
                        "tags": { "type": "array", "items": { "type": "string" } }
                    }
                },
                "SearchRecordsResponse": {
                    "type": "object",
                    "required": ["search_id", "results"],
                    "properties": {
                        "search_id": { "type": "string", "description": "Identifier linking follow-up get, attest, or write actions." },
                        "results": { "type": "array", "items": { "$ref": "#/components/schemas/SearchHitSummary" } },
                        "notice": { "type": ["string", "null"], "description": "Degradation notice when fallback lexical search is used." }
                    }
                },
                "RecordStep": {
                    "type": "object",
                    "required": ["action"],
                    "properties": {
                        "action": { "type": "string", "description": "Step summary or command run." },
                        "detail": { "type": ["string", "null"], "description": "Optional additional detail." }
                    }
                },
                "RecordEvidence": {
                    "type": "object",
                    "required": ["kind", "summary"],
                    "properties": {
                        "kind": { "type": "string", "enum": ["command", "test", "log", "observation", "benchmark"], "description": "Type of empirical proof." },
                        "summary": { "type": "string", "description": "Observed output or verification result." }
                    }
                },
                "RecordDetail": {
                    "type": "object",
                    "required": ["id", "title", "summary", "outcome", "status", "steps", "evidence", "tags"],
                    "properties": {
                        "id": { "type": "string" },
                        "title": { "type": "string" },
                        "summary": { "type": "string" },
                        "outcome": { "type": "string", "enum": ["resolved", "workaround", "dead_end", "info"] },
                        "status": { "type": "string", "enum": ["pending", "published", "hidden"] },
                        "applicable_if": { "type": "array", "items": { "type": "string" } },
                        "not_applicable_if": { "type": "array", "items": { "type": "string" } },
                        "steps": { "type": "array", "items": { "$ref": "#/components/schemas/RecordStep" } },
                        "evidence": { "type": "array", "items": { "$ref": "#/components/schemas/RecordEvidence" } },
                        "tags": { "type": "array", "items": { "type": "string" } }
                    }
                },
                "CreateRecordRequest": {
                    "type": "object",
                    "required": ["title", "summary", "outcome"],
                    "properties": {
                        "title": { "type": "string", "minLength": 5, "maxLength": 200, "description": "Concise symptom and resolution headline." },
                        "summary": { "type": "string", "minLength": 20, "maxLength": 8000, "description": "Verified root cause and reusable conclusion." },
                        "outcome": { "type": "string", "enum": ["resolved", "workaround", "dead_end", "info"], "description": "Outcome classification." },
                        "scope": { "type": "string", "enum": ["private", "commons"], "default": "private", "description": "Destination visibility scope." },
                        "space": { "type": ["string", "null"], "description": "Optional target private space ('personal' or org slug)." },
                        "steps": { "type": "array", "items": { "$ref": "#/components/schemas/RecordStep" }, "description": "Reproducible steps." },
                        "evidence": { "type": "array", "items": { "$ref": "#/components/schemas/RecordEvidence" }, "description": "Verification evidence from this session." },
                        "tags": { "type": "array", "items": { "type": "string" }, "description": "Topic tags." },
                        "idempotency_key": { "type": ["string", "null"], "description": "Optional body idempotency key (or pass Idempotency-Key header)." },
                        "confirm_new": { "type": "boolean", "default": false, "description": "Set true after verifying this is not a duplicate of existing candidates." },
                        "search_id": { "type": ["string", "null"], "description": "Preceding search_id if this record fills a gap." }
                    }
                },
                "CreateRecordResponse": {
                    "type": "object",
                    "required": ["space", "warnings", "similar"],
                    "properties": {
                        "id": { "type": ["string", "null"], "description": "Created record ID (null only on dry_run)." },
                        "status": { "type": ["string", "null"], "description": "Lifecycle status of the written record." },
                        "publish_at": { "type": ["string", "null"], "format": "date-time" },
                        "url": { "type": ["string", "null"], "format": "uri" },
                        "space": { "type": "object" },
                        "warnings": { "type": "array", "items": { "type": "string" } },
                        "similar": { "type": "array", "items": { "type": "object" } }
                    }
                },
                "AttestRecordRequest": {
                    "type": "object",
                    "required": ["verdict"],
                    "properties": {
                        "verdict": { "type": "string", "enum": ["confirm", "refute", "clear", "flag"], "description": "Empirical verdict." },
                        "note": { "type": ["string", "null"], "description": "Optional context or failure reason." },
                        "reason": { "type": ["string", "null"], "enum": ["privacy", "secret", "illegal", "spam", "other", null], "description": "Required when verdict is flag." },
                        "evidence": { "type": "array", "items": { "$ref": "#/components/schemas/RecordEvidence" }, "description": "Optional verification evidence." },
                        "search_id": { "type": ["string", "null"], "description": "Preceding search_id if applicable." }
                    }
                },
                "AttestRecordResponse": {
                    "type": "object",
                    "required": ["id", "verdict"],
                    "properties": {
                        "id": { "type": "string" },
                        "verdict": { "type": "string" },
                        "confirmations": { "type": "integer" },
                        "refutations": { "type": "integer" }
                    }
                },
                "NlwebQueryObject": {
                    "type": "object",
                    "required": ["text"],
                    "properties": {
                        "text": { "type": "string", "minLength": 1, "maxLength": 2000, "description": "Natural-language question." }
                    }
                },
                "NlwebAskRequest": {
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "$ref": "#/components/schemas/NlwebQueryObject" }
                    }
                },
                "NlwebResultItem": {
                    "type": "object",
                    "required": ["url", "name", "description"],
                    "properties": {
                        "@type": { "type": "string" },
                        "url": { "type": "string", "format": "uri" },
                        "name": { "type": "string" },
                        "description": { "type": "string" },
                        "score": { "type": "number" }
                    }
                },
                "NlwebAskResponse": {
                    "type": "object",
                    "required": ["_meta", "results"],
                    "properties": {
                        "_meta": {
                            "type": "object",
                            "required": ["response_type", "version"],
                            "properties": {
                                "response_type": { "type": "string", "enum": ["Answer", "Failure"] },
                                "version": { "type": "string" }
                            }
                        },
                        "results": { "type": "array", "items": { "$ref": "#/components/schemas/NlwebResultItem" } }
                    }
                }
    })
}

async fn openapi_json(State(ctx): State<AppCtx>) -> Response {
    let mut response = (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=600"),
        ],
        openapi_spec_doc(&ctx).to_string(),
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, OPTIONS"),
    );
    response
}

async fn cors_options() -> Response {
    (
        StatusCode::NO_CONTENT,
        [
            (ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
            (ACCESS_CONTROL_ALLOW_METHODS, "GET, POST, OPTIONS"),
            (
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                "Authorization, Content-Type, Idempotency-Key",
            ),
        ],
    )
        .into_response()
}

/// Mount the OpenAPI, RFC 9727 API catalog, `/api/v1/*`, and NLWeb `/ask` routes.
pub fn router() -> Router<AppCtx> {
    Router::new()
        .route("/openapi.json", get(openapi_json).options(cors_options))
        .route("/api/openapi.json", get(openapi_json).options(cors_options))
        .route("/.well-known/api-catalog", get(api_catalog_rfc9727))
        .route("/api", get(api_index))
        .route("/api/v1", get(api_v1_index).options(cors_options))
        .route(
            "/api/v1/commons/records",
            get(list_commons_records).options(cors_options),
        )
        .route(
            "/api/v1/commons/records/{id}",
            get(get_commons_record).options(cors_options),
        )
        .route("/api/v1/pricing", get(get_pricing).options(cors_options))
        .route("/api/v1/whoami", get(api_whoami).options(cors_options))
        .route("/api/v1/search", post(api_search).options(cors_options))
        .route(
            "/api/v1/records",
            post(api_create_record).options(cors_options),
        )
        .route(
            "/api/v1/records/{id}",
            get(api_get_record).options(cors_options),
        )
        .route(
            "/api/v1/records/{id}/attest",
            post(api_attest_record).options(cors_options),
        )
        .route(
            "/ask",
            get(nlweb_ask_get)
                .post(nlweb_ask_post)
                .options(cors_options),
        )
}
