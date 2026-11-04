//! HTTP interface layer: MCP, pages, OAuth, webhooks and middleware.

pub mod auth;
pub mod mcp;
pub mod middleware;
pub mod oauth;
pub mod pages;
pub mod webhooks;

use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use ma3_app::context::AppCtx;

use crate::middleware::RequireActor;

/// Build the complete web router.
///
/// M1-C replaces the `/mcp` placeholder with the Streamable HTTP transport;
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
        .route(
            "/settings/handle",
            get(auth::handle_form).post(auth::handle_submit),
        )
        .merge(oauth::router())
        .merge(pages::router())
        // ── M1-C mounts the real MCP transport here ──────────────────────
        .route("/mcp", get(mcp_placeholder).post(mcp_placeholder))
        .layer(axum::middleware::from_fn_with_state(
            rate,
            middleware::rate_limit,
        ))
        .layer(axum::middleware::from_fn_with_state(csrf, middleware::csrf))
        .with_state(ctx)
}

async fn mcp_placeholder(_actor: RequireActor) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        "MCP transport is implemented in M1-C",
    )
        .into_response()
}
