//! Anonymous `/r/{id}` limits and enumeration detection (architecture §8.4,
//! L3-11).
//!
//! Counters live in `rate_counters` so blue/green instances share them.

use std::net::SocketAddr;

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use ma3_app::context::AppCtx;

use super::client_ip_from;

/// Anonymous record pages per IP per minute.
pub const RECORD_RPM: u32 = 30;
/// Window used to count anonymous misses.
pub const ENUMERATION_WINDOW_SECS: i64 = 10 * 60;
/// More than this many anonymous misses in the window locks the IP.
pub const ENUMERATION_LIMIT: i32 = 50;
/// Lockout duration after sequential enumeration.
pub const ENUMERATION_LOCK_SECS: i64 = 60 * 60;

const RECORD_BUCKET_PREFIX: &str = "anon_r";
const MISS_BUCKET_PREFIX: &str = "anon_404s";
const LOCK_BUCKET: &str = "anon_enum_lock";

fn subject(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    format!("ip:{}", client_ip_from(headers, peer))
}

fn too_many(retry_after_secs: i64) -> Response {
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        "anonymous request limit exceeded",
    )
        .into_response();
    let value = axum::http::HeaderValue::from_str(&retry_after_secs.max(1).to_string());
    if let Ok(value) = value {
        response.headers_mut().insert("retry-after", value);
    }
    response
}

fn retry_after_minute(now: chrono::DateTime<chrono::Utc>) -> i64 {
    use chrono::Timelike;
    60 - i64::from(now.second().min(59))
}

/// Apply the anonymous record-page rate limit and any active lockout.
pub async fn check_record_access(
    ctx: &AppCtx,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let now = ctx.clock.now();
    let subject = subject(headers, peer);

    match ma3_app::rate::active_until(ctx, &subject, LOCK_BUCKET).await {
        Ok(Some(until)) if until > now => {
            return Some(too_many((until - now).num_seconds()));
        }
        Ok(_) => {}
        Err(error) => {
            tracing::error!(error = %error, "anonymous lockout check failed");
            return Some(
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "rate limiter unavailable",
                )
                    .into_response(),
            );
        }
    }

    let bucket = format!("{RECORD_BUCKET_PREFIX}:{}", now.format("%Y%m%d%H%M"));
    let expires_at = now + chrono::Duration::seconds(61);
    match ma3_app::rate::incr(ctx, &subject, &bucket, 1, expires_at).await {
        Ok(count) if count as u32 > RECORD_RPM => Some(too_many(retry_after_minute(now))),
        Ok(_) => None,
        Err(error) => {
            tracing::error!(error = %error, "anonymous record counter failed");
            Some(
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "rate limiter unavailable",
                )
                    .into_response(),
            )
        }
    }
}

/// Record an anonymous `/r/{id}` miss and lock the IP after too many.
///
/// Returns a 429 response when this miss trips (or hits) the lockout.
pub async fn note_not_found(
    ctx: &AppCtx,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let now = ctx.clock.now();
    let subject = subject(headers, peer);
    let window = now.timestamp() / ENUMERATION_WINDOW_SECS;
    let bucket = format!("{MISS_BUCKET_PREFIX}:{window}");
    let expires_at = now + chrono::Duration::seconds(ENUMERATION_WINDOW_SECS + 60);

    let count = match ma3_app::rate::incr(ctx, &subject, &bucket, 1, expires_at).await {
        Ok(count) => count,
        Err(error) => {
            tracing::error!(error = %error, "anonymous 404 counter failed");
            return Some(
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "rate limiter unavailable",
                )
                    .into_response(),
            );
        }
    };

    if count > ENUMERATION_LIMIT {
        let until = now + chrono::Duration::seconds(ENUMERATION_LOCK_SECS);
        if let Err(error) = ma3_app::rate::set(ctx, &subject, LOCK_BUCKET, 1, until).await {
            tracing::error!(error = %error, "failed to store enumeration lockout");
            return Some(
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "rate limiter unavailable",
                )
                    .into_response(),
            );
        }
        return Some(too_many(ENUMERATION_LOCK_SECS));
    }
    None
}
