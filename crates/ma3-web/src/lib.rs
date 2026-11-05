//! HTTP interface layer: MCP, pages, OAuth, webhooks and middleware.

pub mod auth;
pub mod mcp;
pub mod middleware;
pub mod oauth;
pub mod pages;
pub mod webhooks;

use axum::Router;
use axum::routing::{get, post};
use ma3_app::context::AppCtx;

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
        .route(
            "/settings/handle",
            get(auth::handle_form).post(auth::handle_submit),
        )
        .route("/metrics", get(middleware::metrics::endpoint))
        .merge(oauth::router())
        .merge(mcp::router())
        .merge(webhooks::router())
        .merge(pages::router())
        .layer(axum::middleware::from_fn_with_state(
            rate,
            middleware::rate_limit,
        ))
        .layer(axum::middleware::from_fn_with_state(csrf, middleware::csrf))
        .layer(axum::middleware::from_fn(
            middleware::crawler::block_disallowed,
        ))
        .with_state(ctx)
}
