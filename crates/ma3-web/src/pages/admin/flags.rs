//! `/admin/flags`: the Commons moderation queue.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use ma3_app::admin::{self, AdminFlagAction};
use ma3_app::context::AppCtx;
use serde::Deserialize;

use crate::middleware::AuthContext;
use crate::pages::base::{PageBase, format_time};

use super::require_admin_page;

#[derive(Debug, Deserialize, Default)]
pub struct FlagsQuery {
    #[serde(default)]
    pub lang: Option<String>,
}

#[derive(Debug, Clone)]
struct FlagView {
    id: String,
    record_id: String,
    record_title: String,
    record_status: String,
    flag_status: String,
    reporter: String,
    reporter_public_id: String,
    reason: String,
    note: String,
    hidden_reason: String,
    created: String,
    is_open: bool,
    is_hidden: bool,
}

#[derive(Template)]
#[template(path = "admin_flags.html")]
struct FlagsPage {
    base: PageBase,
    flags: Vec<FlagView>,
    error: String,
}

async fn render_page(
    ctx: &AppCtx,
    actor: &ma3_app::actor::RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    error: String,
) -> Response {
    let rows = match admin::list_flags(ctx, actor).await {
        Ok(rows) => rows,
        Err(error) => {
            let base = crate::pages::base::page_base(ctx, headers, lang, Some(actor)).await;
            return crate::pages::base::error_page(
                base,
                &error,
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            );
        }
    };
    let base = crate::pages::base::page_base(ctx, headers, lang, Some(actor)).await;
    let flags = rows
        .into_iter()
        .map(|row| FlagView {
            id: row.id,
            record_id: row.record_id,
            record_title: row.record_title,
            record_status: row.record_status.clone(),
            flag_status: row.flag_status.clone(),
            reporter: row.reporter,
            reporter_public_id: row.reporter_public_id,
            reason: base
                .t
                .t(&format!("record.flag_reasons.{}", row.reason))
                .to_owned(),
            note: row.note.unwrap_or_default(),
            hidden_reason: row.hidden_reason.unwrap_or_default(),
            created: format_time(Some(row.created_at), ""),
            is_open: row.flag_status == "open",
            is_hidden: row.record_status == "hidden",
        })
        .collect();
    crate::pages::render(&FlagsPage { base, flags, error })
}

/// `GET /admin/flags`.
pub async fn list_page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<FlagsQuery>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, query.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    render_page(&ctx, &actor, &headers, query.lang.as_deref(), String::new()).await
}

#[derive(Debug, Deserialize)]
pub struct HideForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub reason: String,
}

async fn apply(
    ctx: AppCtx,
    headers: HeaderMap,
    actor: ma3_app::actor::RequestActor,
    flag_id: String,
    action: AdminFlagAction,
    reason: Option<String>,
    lang: Option<&str>,
) -> Response {
    match admin::resolve_flag(&ctx, &actor, &flag_id, action, reason.as_deref()).await {
        Ok(()) => Redirect::to("/admin/flags").into_response(),
        Err(error) => {
            let message = {
                let base = crate::pages::base::page_base(&ctx, &headers, lang, Some(&actor)).await;
                crate::pages::base::error_message(&base, &error)
            };
            render_page(&ctx, &actor, &headers, lang, message).await
        }
    }
}

/// `POST /admin/flags/{flag_id}/hide`.
pub async fn hide_flag(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(flag_id): Path<String>,
    auth: AuthContext,
    Form(form): Form<HideForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let reason = Some(form.reason).filter(|value| !value.trim().is_empty());
    apply(
        ctx,
        headers,
        actor,
        flag_id,
        AdminFlagAction::Hide,
        reason,
        form.lang.as_deref(),
    )
    .await
}

/// `POST /admin/flags/{flag_id}/dismiss`.
pub async fn dismiss_flag(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(flag_id): Path<String>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, None, auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    apply(
        ctx,
        headers,
        actor,
        flag_id,
        AdminFlagAction::Dismiss,
        None,
        None,
    )
    .await
}

/// `POST /admin/flags/{flag_id}/restore`.
pub async fn restore_flag(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(flag_id): Path<String>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, None, auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    apply(
        ctx,
        headers,
        actor,
        flag_id,
        AdminFlagAction::Restore,
        None,
        None,
    )
    .await
}
