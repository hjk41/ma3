//! HTTP interface layer: MCP, discovery, pages, OAuth, webhooks and middleware.
#![recursion_limit = "512"]

pub mod api;
pub mod auth;
pub mod discovery;
pub mod mcp;
pub mod middleware;
pub mod oauth;
pub mod pages;
pub mod webhooks;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ma3_app::context::AppCtx;
use serde_json::json;

async fn not_found(State(ctx): State<AppCtx>, headers: HeaderMap, uri: Uri) -> Response {
    let base = ctx.config.public_base_url.as_str().trim_end_matches('/');
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let path = uri.path();

    if path.starts_with("/api/")
        || path == "/api"
        || (accept.contains("application/json") && !accept.contains("text/html"))
    {
        return (
            StatusCode::NOT_FOUND,
            [(header::VARY, "Accept")],
            Json(json!({
                "error": {
                    "code": "not_found",
                    "message": format!("No route matches '{path}'."),
                    "hint": format!("See {base}/docs or {base}/llms.txt for valid endpoints.")
                }
            })),
        )
            .into_response();
    }

    if accept.contains("text/markdown") {
        let body = format!(
            "# 404 Not Found\n\n\
The requested path `{path}` does not exist on ma3.\n\n\
- Documentation index: {base}/llms.txt\n\
- MCP & API documentation: {base}/docs\n\
- MCP endpoint: POST {base}/mcp\n\
- Sitemap: {base}/sitemap.xml\n"
        );
        return (
            StatusCode::NOT_FOUND,
            [
                (header::CONTENT_TYPE, "text/markdown; charset=utf-8"),
                (header::VARY, "Accept"),
            ],
            body,
        )
            .into_response();
    }

    let body = format!(
        "404 Not Found: {path}\n\nSee {base}/docs, {base}/llms.txt, or {base}/sitemap.xml.\n"
    );
    (
        StatusCode::NOT_FOUND,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::VARY, "Accept"),
        ],
        body,
    )
        .into_response()
}

/// Build the complete web router.
///
/// M1-D adds the authenticated page routes.
pub fn router(ctx: AppCtx) -> Router {
    let rate = ctx.clone();
    let csrf = ctx.clone();

    Router::new()
        .route("/auth/login", get(auth::login))
        .route("/auth/callback", get(auth::callback))
        .route(
            "/auth/local",
            get(auth::local_form).post(auth::local_submit),
        )
        .route("/auth/logout", post(auth::logout))
        .route("/metrics", get(middleware::metrics::endpoint))
        .merge(api::router())
        .merge(discovery::router())
        .merge(oauth::router())
        .merge(mcp::router())
        .merge(webhooks::router())
        .merge(pages::router())
        .route_layer(axum::middleware::from_fn_with_state(csrf, middleware::csrf))
        .fallback(not_found)
        .layer(axum::middleware::from_fn_with_state(
            rate,
            middleware::rate_limit,
        ))
        .layer(axum::middleware::from_fn(
            middleware::crawler::block_disallowed,
        ))
        .with_state(ctx)
}
