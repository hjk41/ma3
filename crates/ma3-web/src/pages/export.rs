//! Streamed JSON exports: `GET /me/export` and `GET /orgs/{slug}/export`.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use ma3_app::knowledge::export::{self, ExportPlan};

use crate::middleware::AuthContext;

use super::base::{is_session, login_redirect};

fn error_response(error: AppError) -> Response {
    let status = match &error {
        AppError::NotFound | AppError::Forbidden => StatusCode::NOT_FOUND,
        AppError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::BAD_REQUEST,
    };
    let mut response = (status, error.code().to_owned()).into_response();
    if let AppError::RateLimited { retry_after_secs } = error
        && let Ok(value) = axum::http::HeaderValue::from_str(&retry_after_secs.to_string())
    {
        response.headers_mut().insert("retry-after", value);
    }
    response
}

fn download(ctx: &AppCtx, plan: ExportPlan) -> Response {
    let stream = export::stream_export(ctx.clone(), plan.clone());
    let mut response = Body::from_stream(stream).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    let disposition = format!("attachment; filename=\"{}\"", plan.filename);
    if let Ok(value) = header::HeaderValue::from_str(&disposition) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

/// `GET /me/export` — the caller's personal space only.
pub async fn personal_export(State(ctx): State<AppCtx>, auth: AuthContext) -> Response {
    let Some(actor) = auth.0 else {
        return login_redirect("/me/export");
    };
    match export::plan_personal(&ctx, &actor).await {
        Ok(plan) => download(&ctx, plan),
        Err(error) => error_response(error),
    }
}

/// `GET /orgs/{slug}/export` — organization owners only.
pub async fn org_export(
    State(ctx): State<AppCtx>,
    Path(slug): Path<String>,
    auth: AuthContext,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect(&format!("/orgs/{slug}/export"));
    };
    match export::plan_org(&ctx, &actor, &slug).await {
        Ok(plan) => download(&ctx, plan),
        Err(error) => error_response(error),
    }
}
