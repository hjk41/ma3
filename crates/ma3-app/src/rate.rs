//! Thin application wrapper around the shared Postgres rate counters, so the
//! web layer can rate limit without depending on `ma3-store`.

use chrono::{DateTime, Utc};

use crate::context::AppCtx;
use crate::error::AppResult;

/// Atomically increment a counter and return the new value.
pub async fn incr(
    ctx: &AppCtx,
    subject: &str,
    bucket: &str,
    by: i32,
    expires_at: DateTime<Utc>,
) -> AppResult<i32> {
    Ok(ma3_store::repo::rate::incr(&ctx.pool, subject, bucket, by, expires_at).await?)
}

/// Expiry of an active counter, if the row has not expired yet.
pub async fn active_until(
    ctx: &AppCtx,
    subject: &str,
    bucket: &str,
) -> AppResult<Option<DateTime<Utc>>> {
    Ok(ma3_store::repo::rate::active_until(&ctx.pool, subject, bucket, ctx.clock.now()).await?)
}

/// Replace a counter with an exact value and expiry (lockouts).
pub async fn set(
    ctx: &AppCtx,
    subject: &str,
    bucket: &str,
    count: i32,
    expires_at: DateTime<Utc>,
) -> AppResult<()> {
    Ok(ma3_store::repo::rate::set(&ctx.pool, subject, bucket, count, expires_at).await?)
}
