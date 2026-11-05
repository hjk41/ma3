//! Payment webhook endpoints.
//!
//! Paddle calls this endpoint without a session, CSRF token or rate-limit
//! budget; authentication is the HMAC signature over the raw body.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use ma3_app::billing::{self, WebhookError};
use ma3_app::context::AppCtx;

/// Maximum accepted webhook body (1 MiB).
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

/// `POST /webhooks/paddle`.
pub fn router() -> Router<AppCtx> {
    Router::new()
        .route("/webhooks/paddle", post(paddle))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

async fn paddle(State(ctx): State<AppCtx>, headers: HeaderMap, body: Bytes) -> Response {
    match billing::handle_webhook(&ctx, &headers, &body).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(WebhookError::Invalid(message)) => {
            tracing::warn!(error = %message, "rejected Paddle webhook");
            (StatusCode::BAD_REQUEST, "invalid webhook").into_response()
        }
        Err(WebhookError::Internal(error)) => {
            tracing::error!(error = %error, "failed to persist Paddle webhook");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "webhook processing failed",
            )
                .into_response()
        }
    }
}
