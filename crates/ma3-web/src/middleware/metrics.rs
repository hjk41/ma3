//! Prometheus metrics: `/metrics` endpoint and HTTP request instrumentation.
//!
//! The endpoint is only available to loopback clients (127.0.0.1 / ::1) or to
//! requests carrying `Authorization: Bearer $MA3_METRICS_TOKEN` when that
//! variable is configured. Everything else gets a plain 404.

use std::net::SocketAddr;
use std::time::Instant;

use axum::extract::{ConnectInfo, MatchedPath, Request, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use ma3_app::context::AppCtx;

const TEXT_FORMAT: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Record `ma3_http_requests_total` / `ma3_http_request_duration_seconds`.
///
/// `route` is the matched axum path (e.g. `/r/{id}`), never the raw URL.
pub async fn http_metrics(req: Request, next: Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|matched| matched.as_str().to_owned())
        .unwrap_or_else(|| "unmatched".to_owned());
    let started = Instant::now();
    let response = next.run(req).await;
    ma3_app::metrics::http_request(
        &route,
        response.status().as_u16(),
        started.elapsed().as_secs_f64(),
    );
    response
}

/// `GET /metrics`.
pub async fn endpoint(State(ctx): State<AppCtx>, req: Request) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0);
    if !authorized(&ctx, req.headers(), peer) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    (
        [(CONTENT_TYPE, TEXT_FORMAT), (CACHE_CONTROL, "no-store")],
        ma3_app::metrics::render(),
    )
        .into_response()
}

fn authorized(ctx: &AppCtx, headers: &HeaderMap, peer: Option<SocketAddr>) -> bool {
    if peer.is_some_and(|address| address.ip().is_loopback()) {
        return true;
    }
    let Some(expected) = ctx.config.metrics_token.as_deref() else {
        return false;
    };
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().strip_prefix("Bearer "))
        .is_some_and(|token| token.trim() == expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[tokio::test]
    async fn loopback_peers_are_always_allowed() {
        let ctx = AppCtx::new(sqlx::PgPool::connect_lazy("postgres://localhost/ma3").unwrap());
        let headers = HeaderMap::new();
        assert!(authorized(
            &ctx,
            &headers,
            Some("127.0.0.1:9000".parse().unwrap())
        ));
        assert!(authorized(
            &ctx,
            &headers,
            Some("[::1]:9000".parse().unwrap())
        ));
        assert!(!authorized(
            &ctx,
            &headers,
            Some("203.0.113.1:9000".parse().unwrap())
        ));
    }

    #[tokio::test]
    async fn bearer_token_is_required_from_remote_peers() {
        let mut config = ma3_app::context::AppConfig::for_tests();
        config.metrics_token = Some("scrape-me".to_owned());
        let ctx = AppCtx::new(sqlx::PgPool::connect_lazy("postgres://localhost/ma3").unwrap())
            .with_config(config);
        let peer = Some("203.0.113.1:9000".parse().unwrap());

        let mut headers = HeaderMap::new();
        assert!(!authorized(&ctx, &headers, peer));
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer wrong"));
        assert!(!authorized(&ctx, &headers, peer));
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer scrape-me"));
        assert!(authorized(&ctx, &headers, peer));
    }
}
