//! Authentication, CSRF, rate limiting and signed cookies.

pub mod anonymous;
pub mod cookies;
pub mod crawler;
pub mod metrics;

use axum::Json;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::{AUTHORIZATION, ORIGIN, REFERER, SET_COOKIE, WWW_AUTHENTICATE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use chrono::Timelike;
use ma3_app::account;
use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::error::AppResult;
use ma3_core::model::{OrgState, Plan, SpaceKind};
use ma3_core::quota;
use serde_json::json;
use std::net::SocketAddr;

/// Resolve an actor from the credential order defined in architecture §8:
/// API key Bearer, OAuth Bearer, then session cookie (never on `/mcp`).
pub async fn resolve_actor(
    ctx: &AppCtx,
    headers: &HeaderMap,
    path: &str,
) -> AppResult<Option<RequestActor>> {
    if let Some(value) = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    {
        let trimmed = value.trim();
        if let Some(token) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
        {
            let token = token.trim();
            if token.starts_with("ma3k_") {
                return account::authenticate_key(ctx, token).await;
            }
            if !token.is_empty() {
                return account::authenticate_oauth(ctx, token).await;
            }
        }
    }

    // Session cookies are deliberately not accepted by machine endpoints.
    if !path.starts_with("/mcp")
        && !path.starts_with("/api/")
        && path != "/api"
        && path != "/ask"
        && let Some(session_id) = cookies::read(headers, account::SESSION_COOKIE_NAME)
    {
        return account::authenticate_session(ctx, &session_id).await;
    }
    Ok(None)
}

/// Optional authentication result.
pub struct AuthContext(pub Option<RequestActor>);

impl FromRequestParts<AppCtx> for AuthContext {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppCtx,
    ) -> Result<Self, Self::Rejection> {
        let path = parts.uri.path().to_owned();
        let actor = resolve_actor(state, &parts.headers, &path)
            .await
            .ok()
            .flatten();
        Ok(AuthContext(actor))
    }
}

/// Requires an authenticated actor.
pub struct RequireActor(pub RequestActor);

impl FromRequestParts<AppCtx> for RequireActor {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppCtx,
    ) -> Result<Self, Self::Rejection> {
        let path = parts.uri.path().to_owned();
        match resolve_actor(state, &parts.headers, &path).await {
            Ok(Some(actor)) => Ok(RequireActor(actor)),
            Ok(None) => Err(unauthenticated_response(state, parts)),
            Err(_) => Err(unauthenticated_response(state, parts)),
        }
    }
}

fn unauthenticated_response(ctx: &AppCtx, parts: &Parts) -> Response {
    let path = parts.uri.path();
    if path.starts_with("/mcp") {
        let base = ctx.config.public_base_url.as_str().trim_end_matches('/');
        let header =
            format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\"");
        let mut response = (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": {"code": -32001, "message": "authentication required"}
            })),
        )
            .into_response();
        if let Ok(value) = axum::http::HeaderValue::from_str(&header) {
            response.headers_mut().insert(WWW_AUTHENTICATE, value);
        }
        return response;
    }

    let next = parts
        .uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("/");
    let encoded: String = url::form_urlencoded::byte_serialize(next.as_bytes()).collect();
    Redirect::temporary(&format!("/auth/login?next={encoded}")).into_response()
}

/// Per-account request limit: Team rpm while the account belongs to a live
/// (trialing / active / past-due) organization, Free rpm otherwise.
pub async fn user_rpm_limit(ctx: &AppCtx, actor: &RequestActor) -> u32 {
    let team = ma3_app::spaces::readable_spaces(ctx, actor)
        .await
        .map(|spaces| {
            spaces.iter().any(|space| {
                space.ctx.kind == SpaceKind::Org
                    && !matches!(space.ctx.org_state, None | Some(OrgState::ReadOnly))
            })
        })
        .unwrap_or(false);
    quota::rpm_limit(if team { Plan::Team } else { Plan::Free })
}

/// Anonymous pages per-IP limit.
pub fn anonymous_rpm_limit() -> u32 {
    30
}

fn retry_after_secs(now: chrono::DateTime<chrono::Utc>) -> u64 {
    let seconds = 60 - now.second().min(59);
    u64::from(seconds.max(1))
}

/// Anonymous per-IP limit for general API, MCP discovery, and probe traffic.
pub fn anonymous_public_rpm_limit() -> u32 {
    300
}

fn is_stateless_public_get(method: &Method, path: &str, headers: &HeaderMap) -> bool {
    if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return false;
    }
    if path.starts_with("/static/")
        || matches!(
            path,
            "/robots.txt"
                | "/sitemap.xml"
                | "/llms.txt"
                | "/llms-full.txt"
                | "/docs/llms.txt"
                | "/api/llms.txt"
                | "/pricing/llms.txt"
                | "/mcp/server-card"
                | "/connect/skill.md"
                | "/openapi.json"
                | "/api/openapi.json"
                | "/api"
                | "/api/v1"
        )
        || path.starts_with("/sitemap-")
        || (!path.starts_with("/r/") && path.ends_with(".md"))
    {
        return true;
    }
    let has_credentials = headers.contains_key(AUTHORIZATION)
        || cookies::read(headers, account::SESSION_COOKIE_NAME).is_some();
    !has_credentials
        && matches!(
            path,
            "/" | "/docs"
                | "/connect"
                | "/pricing"
                | "/about"
                | "/contact"
                | "/terms"
                | "/privacy"
                | "/refund"
        )
}

fn attach_ratelimit_headers(response: &mut Response, limit: u32, remaining: u32, reset_secs: u64) {
    let headers = response.headers_mut();
    if let Ok(val) = axum::http::HeaderValue::from_str(&limit.to_string()) {
        headers.insert("ratelimit-limit", val);
    }
    if let Ok(val) = axum::http::HeaderValue::from_str(&remaining.to_string()) {
        headers.insert("ratelimit-remaining", val);
    }
    if let Ok(val) = axum::http::HeaderValue::from_str(&reset_secs.to_string()) {
        headers.insert("ratelimit-reset", val);
    }
}

/// Per-user / per-IP minute-window rate limiting.
pub async fn rate_limit(State(ctx): State<AppCtx>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if matches!(path, "/healthz" | "/readyz" | "/metrics")
        || path.starts_with("/.well-known/")
        || path.starts_with("/webhooks/")
        || is_stateless_public_get(req.method(), path, req.headers())
    {
        return next.run(req).await;
    }

    let now = ctx.clock.now();
    let bucket = format!("rpm:{}", now.format("%Y%m%d%H%M"));
    let expires_at = now + chrono::Duration::seconds(61);

    let actor = resolve_actor(&ctx, req.headers(), path)
        .await
        .ok()
        .flatten();
    let (subject, limit) = match &actor {
        Some(actor) => (
            format!("user:{}", actor.user_id()),
            user_rpm_limit(&ctx, actor).await,
        ),
        None if path.starts_with("/r/") => {
            (format!("ip:{}", client_ip(&req)), anonymous_rpm_limit())
        }
        None => (
            format!("ip-pub:{}", client_ip(&req)),
            anonymous_public_rpm_limit(),
        ),
    };

    let count = match ma3_app::rate::incr(&ctx, &subject, &bucket, 1, expires_at).await {
        Ok(count) => count,
        Err(error) => {
            tracing::error!(error = %error, "rate limit counter failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "rate limiter unavailable",
            )
                .into_response();
        }
    };

    let retry = retry_after_secs(now);
    if count as u64 > u64::from(limit) {
        ma3_app::metrics::rate_limited(match &actor {
            Some(_) => "user",
            None => "ip",
        });
        let mut response = if path.starts_with("/api/") || path == "/ask" {
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": {
                        "code": "rate_limited",
                        "message": "Rate limit exceeded.",
                        "hint": format!("Retry after {retry} seconds.")
                    }
                })),
            )
                .into_response()
        } else {
            (StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded").into_response()
        };
        if let Ok(value) = axum::http::HeaderValue::from_str(&retry.to_string()) {
            response.headers_mut().insert("retry-after", value);
        }
        attach_ratelimit_headers(&mut response, limit, 0, retry);
        return response;
    }

    let remaining = limit.saturating_sub(u32::try_from(count.max(0)).unwrap_or(limit));
    let mut response = next.run(req).await;
    attach_ratelimit_headers(&mut response, limit, remaining, retry);
    response
}

fn client_ip(req: &Request) -> String {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|connect| connect.0);
    client_ip_from(req.headers(), peer)
}

/// Resolve the caller IP.
///
/// `X-Forwarded-For` is trusted only when the direct peer is loopback (the
/// Caddy reverse proxy on the same host). For a remote peer the socket address
/// wins. Requests without connection info (tests, embedded callers) fall back
/// to the forwarded header, then to `unknown`.
pub(crate) fn client_ip_from(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    let forwarded = || {
        headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    };

    match peer {
        Some(addr) if !addr.ip().is_loopback() => addr.ip().to_string(),
        Some(addr) => forwarded().unwrap_or_else(|| addr.ip().to_string()),
        None => forwarded().unwrap_or_else(|| "unknown".to_owned()),
    }
}

/// CSRF protection for browser form posts.
///
/// Machine endpoints (`/oauth/token`, `/oauth/register`, `/oauth/revoke`, `/mcp`)
/// are exempt; browser forms must come from the same origin and, when a
/// session exists, carry the session's token in `_csrf` or `X-CSRF-Token`.
pub async fn csrf(State(ctx): State<AppCtx>, req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let machine_endpoint = path.starts_with("/mcp")
        || path.starts_with("/api/")
        || path == "/api"
        || path == "/ask"
        || path.starts_with("/webhooks/")
        || matches!(
            path.as_str(),
            "/oauth/token" | "/oauth/register" | "/oauth/revoke"
        );
    let browser_form = method != Method::GET
        && method != Method::HEAD
        && method != Method::OPTIONS
        && !machine_endpoint;
    if !browser_form {
        return next.run(req).await;
    }

    if !same_origin(&ctx, req.headers()) {
        return (StatusCode::FORBIDDEN, "cross-origin request rejected").into_response();
    }

    let Some(session_id) = cookies::read(req.headers(), account::SESSION_COOKIE_NAME) else {
        // The local login form is the only browser POST without a session.
        return next.run(req).await;
    };
    let Ok(Some(session)) = account::sessions::load_session(&ctx, &session_id).await else {
        return (StatusCode::FORBIDDEN, "no active session").into_response();
    };

    let header_token = req
        .headers()
        .get("x-csrf-token")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);

    let mut req = req;
    let token = match header_token {
        Some(token) => Some(token),
        None => {
            let (parts, body) = req.into_parts();
            let bytes = match to_bytes(body, 64 * 1024).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    return (StatusCode::PAYLOAD_TOO_LARGE, "form body too large").into_response();
                }
            };
            let token = url::form_urlencoded::parse(&bytes)
                .find(|(key, _)| key == "_csrf")
                .map(|(_, value)| value.into_owned());
            req = Request::from_parts(parts, Body::from(bytes));
            token
        }
    };

    if token.as_deref() != Some(session.csrf_token.as_str()) {
        return (StatusCode::FORBIDDEN, "invalid CSRF token").into_response();
    }

    next.run(req).await
}

fn same_origin(ctx: &AppCtx, headers: &HeaderMap) -> bool {
    let base = &ctx.config.public_base_url;
    let candidate = headers
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .or_else(|| headers.get(REFERER).and_then(|value| value.to_str().ok()));
    let Some(candidate) = candidate else {
        return false;
    };
    let Ok(url) = url::Url::parse(candidate) else {
        return false;
    };
    url.scheme() == base.scheme()
        && url.host_str() == base.host_str()
        && url.port_or_known_default() == base.port_or_known_default()
}

/// Build a `Set-Cookie` response header.
pub fn append_set_cookie(response: &mut Response, value: axum::http::HeaderValue) {
    response.headers_mut().append(SET_COOKIE, value);
}
