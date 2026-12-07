//! Record detail page and htmx action endpoints.

use askama::Template;
use axum::Form;
use axum::extract::{ConnectInfo, Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use ma3_app::knowledge::{
    self, AttestParams, AttestVerdict, EditFields, GetParams, ManageAction, ManageParams,
    RecordPermissions,
};
use ma3_core::model::{FlagReason, Outcome};
use ma3_core::validate::FieldError;
use serde::Deserialize;
use std::net::SocketAddr;

use crate::middleware::{self, AuthContext};

use super::LangQuery;
use super::base::{error_message, is_session, login_redirect, page_base};
use super::record_public::render_public;
use super::record_view::render_record;

#[derive(Debug, Deserialize, Default)]
pub struct RecordQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub sid: Option<String>,
}

#[derive(Template)]
#[template(path = "error_fragment.html")]
struct ErrorFragment {
    message: String,
}

fn status_for(error: &AppError) -> StatusCode {
    match error {
        AppError::NotFound => StatusCode::NOT_FOUND,
        AppError::Forbidden => StatusCode::FORBIDDEN,
        AppError::Unauthenticated => StatusCode::UNAUTHORIZED,
        _ => StatusCode::BAD_REQUEST,
    }
}

async fn record_permissions(ctx: &AppCtx, actor: &RequestActor, id: &str) -> RecordPermissions {
    knowledge::permissions(ctx, actor, id)
        .await
        .unwrap_or_default()
}

fn is_htmx(headers: &HeaderMap) -> bool {
    headers.contains_key("HX-Request")
}

fn htmx_redirect(target: &str) -> Response {
    let mut response = StatusCode::OK.into_response();
    if let Ok(value) = HeaderValue::from_str(target) {
        response.headers_mut().insert("HX-Redirect", value);
    }
    response
}

async fn render_action_error(
    ctx: &AppCtx,
    actor: &RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    id: &str,
    error: AppError,
) -> Response {
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let message = error_message(&base, &error);
    if is_htmx(headers) {
        let template = ErrorFragment { message };
        let mut response = match template.render() {
            Ok(html) => Html(html).into_response(),
            Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response(),
        };
        response
            .headers_mut()
            .insert("HX-Retarget", HeaderValue::from_static("#record-error"));
        return response;
    }
    match knowledge::get(ctx, actor, id).await {
        Ok(view) => {
            let perms = record_permissions(ctx, actor, id).await;
            render_record(base, view, perms, "", message, status_for(&error))
        }
        Err(load_error) => super::base::error_page(base, &load_error, status_for(&load_error)),
    }
}

/// `GET /r/{id}`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<RecordQuery>,
    Path(id): Path<String>,
    auth: AuthContext,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Response {
    if let Some(raw_id) = id.strip_suffix(".md") {
        return anonymous_markdown_page(
            &ctx,
            &headers,
            raw_id,
            connect.map(|Extension(connect)| connect.0),
        )
        .await;
    }
    let Some(actor) = auth.0.filter(is_session) else {
        return anonymous_page(
            &ctx,
            &headers,
            query.lang.as_deref(),
            &id,
            connect.map(|Extension(connect)| connect.0),
        )
        .await;
    };
    let base = page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await;
    match knowledge::get_with_params(
        &ctx,
        &actor,
        GetParams {
            id: id.clone(),
            search_id: query.sid.clone(),
        },
    )
    .await
    {
        Ok(view) => {
            let perms = record_permissions(&ctx, &actor, &id).await;
            render_record(
                base,
                view,
                perms,
                query.sid.as_deref().unwrap_or(""),
                String::new(),
                StatusCode::OK,
            )
        }
        Err(error) => super::base::error_page(base, &error, status_for(&error)),
    }
}

async fn anonymous_page(
    ctx: &AppCtx,
    headers: &HeaderMap,
    lang: Option<&str>,
    id: &str,
    peer: Option<SocketAddr>,
) -> Response {
    if let Some(response) = middleware::anonymous::check_record_access(ctx, headers, peer).await {
        return response;
    }
    match ma3_app::knowledge::public_record(ctx, id).await {
        Ok(view) => render_public(ctx, headers, lang, view).await,
        Err(AppError::NotFound) => {
            if let Some(response) = middleware::anonymous::note_not_found(ctx, headers, peer).await
            {
                return response;
            }
            let base = page_base(ctx, headers, lang, None).await;
            super::base::error_page(base, &AppError::NotFound, StatusCode::NOT_FOUND)
        }
        Err(error) => {
            let base = page_base(ctx, headers, lang, None).await;
            super::base::error_page(base, &error, status_for(&error))
        }
    }
}

async fn anonymous_markdown_page(
    ctx: &AppCtx,
    headers: &HeaderMap,
    id: &str,
    peer: Option<SocketAddr>,
) -> Response {
    if let Some(response) = middleware::anonymous::check_record_access(ctx, headers, peer).await {
        return response;
    }
    match ma3_app::knowledge::public_record(ctx, id).await {
        Ok(view) => {
            let base = ctx.config.public_base_url.as_str().trim_end_matches('/');
            let updated = view.updated_at.format("%Y-%m-%d").to_string();
            let tags = if view.tags.is_empty() {
                "none".to_owned()
            } else {
                view.tags.join(", ")
            };
            let md = format!(
                "---\n\
title: {}\n\
description: {}\n\
canonical: {base}/r/{}\n\
last-updated: {updated}\n\
---\n\n\
# {}\n\n\
- **Outcome**: `{}` · **Confirmations**: {} · **Author**: {}\n\
- **Tags**: {}\n\n\
## Summary Excerpt\n\n\
{}\n\n\
> Sign in at {base}/auth/login or connect your agent via MCP at `{base}/mcp` (`ma3_get(id=\"{}\")`) to read the complete steps and verification evidence.\n",
                view.title.replace('\n', " "),
                view.summary_excerpt.replace('\n', " "),
                view.id,
                view.title,
                view.outcome.as_str(),
                view.confirmations,
                view.author,
                tags,
                view.summary_excerpt,
                view.id,
            );
            (
                StatusCode::OK,
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/markdown; charset=utf-8",
                )],
                md,
            )
                .into_response()
        }
        Err(AppError::NotFound) => {
            if let Some(response) = middleware::anonymous::note_not_found(ctx, headers, peer).await
            {
                return response;
            }
            (
                StatusCode::NOT_FOUND,
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/markdown; charset=utf-8",
                )],
                "# 404 Not Found\n\nThis record does not exist or is not publicly published.\n",
            )
                .into_response()
        }
        Err(error) => (status_for(&error), "error").into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct AttestForm {
    pub verdict: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub sid: Option<String>,
    #[serde(default)]
    pub search_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct FlagForm {
    pub reason: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EditForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub applicable_if: String,
    #[serde(default)]
    pub not_applicable_if: String,
    #[serde(default)]
    pub tags: String,
}

fn lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn comma_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn finish(headers: &HeaderMap, target: &str) -> Response {
    if is_htmx(headers) {
        htmx_redirect(target)
    } else {
        Redirect::to(target).into_response()
    }
}

/// `POST /r/{id}/attest`.
pub async fn attest(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(id): Path<String>,
    auth: AuthContext,
    Form(form): Form<AttestForm>,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect(&format!("/r/{id}"));
    };
    let lang = form.lang.as_deref().or(query.lang.as_deref());
    let verdict = match form.verdict.as_str() {
        "confirm" => AttestVerdict::Confirm,
        "refute" => AttestVerdict::Refute,
        "clear" => AttestVerdict::Clear,
        _ => {
            return render_action_error(
                &ctx,
                &actor,
                &headers,
                lang,
                &id,
                AppError::Validation(vec![FieldError::new("verdict", "invalid verdict")]),
            )
            .await;
        }
    };
    let params = AttestParams {
        id: id.clone(),
        verdict,
        note: form.note.filter(|note| !note.trim().is_empty()),
        reason: None,
        environment: serde_json::Map::new(),
        evidence: Vec::new(),
        search_id: form.search_id.or(form.sid),
    };
    match knowledge::attest(&ctx, &actor, params).await {
        Ok(_) => finish(&headers, &format!("/r/{id}")),
        Err(error) => render_action_error(&ctx, &actor, &headers, lang, &id, error).await,
    }
}

/// `POST /r/{id}/flag`.
pub async fn flag(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(id): Path<String>,
    auth: AuthContext,
    Form(form): Form<FlagForm>,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect(&format!("/r/{id}"));
    };
    let lang = form.lang.as_deref().or(query.lang.as_deref());
    let reason = form.reason.parse::<FlagReason>().ok();
    let params = AttestParams {
        id: id.clone(),
        verdict: AttestVerdict::Flag,
        note: form.note.filter(|note| !note.trim().is_empty()),
        reason,
        environment: serde_json::Map::new(),
        evidence: Vec::new(),
        search_id: None,
    };
    match knowledge::attest(&ctx, &actor, params).await {
        Ok(_) => finish(&headers, &format!("/r/{id}")),
        Err(error) => render_action_error(&ctx, &actor, &headers, lang, &id, error).await,
    }
}

async fn manage_action(
    ctx: &AppCtx,
    headers: &HeaderMap,
    lang: Option<&str>,
    id: &str,
    actor: RequestActor,
    action: ManageAction,
    fields: Option<EditFields>,
) -> Response {
    let params = ManageParams {
        id: id.to_owned(),
        action,
        fields,
    };
    match knowledge::manage(ctx, &actor, params).await {
        Ok(result) => {
            let target = if action == ManageAction::Delete {
                "/".to_owned()
            } else if action == ManageAction::Share {
                result
                    .new_record_id
                    .as_deref()
                    .map(|new_id| format!("/r/{new_id}"))
                    .unwrap_or_else(|| format!("/r/{id}"))
            } else {
                format!("/r/{id}")
            };
            finish(headers, &target)
        }
        Err(error) => render_action_error(ctx, &actor, headers, lang, id, error).await,
    }
}

/// `POST /r/{id}/publish`.
pub async fn publish(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(id): Path<String>,
    auth: AuthContext,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect(&format!("/r/{id}"));
    };
    manage_action(
        &ctx,
        &headers,
        query.lang.as_deref(),
        &id,
        actor,
        ManageAction::Publish,
        None,
    )
    .await
}

/// `POST /r/{id}/edit`.
pub async fn edit(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(id): Path<String>,
    auth: AuthContext,
    Form(form): Form<EditForm>,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect(&format!("/r/{id}"));
    };
    let lang = form.lang.as_deref().or(query.lang.as_deref());
    let outcome = match form.outcome.parse::<Outcome>() {
        Ok(outcome) => outcome,
        Err(_) => {
            return render_action_error(
                &ctx,
                &actor,
                &headers,
                lang,
                &id,
                AppError::Validation(vec![FieldError::new("outcome", "invalid outcome")]),
            )
            .await;
        }
    };
    let fields = EditFields {
        title: Some(form.title),
        summary: Some(form.summary),
        outcome: Some(outcome),
        applicable_if: Some(lines(&form.applicable_if)),
        not_applicable_if: Some(lines(&form.not_applicable_if)),
        tags: Some(comma_list(&form.tags)),
        ..EditFields::default()
    };
    manage_action(
        &ctx,
        &headers,
        lang,
        &id,
        actor,
        ManageAction::Edit,
        Some(fields),
    )
    .await
}

/// `POST /r/{id}/delete`.
pub async fn delete(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(id): Path<String>,
    auth: AuthContext,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect(&format!("/r/{id}"));
    };
    manage_action(
        &ctx,
        &headers,
        query.lang.as_deref(),
        &id,
        actor,
        ManageAction::Delete,
        None,
    )
    .await
}

/// `POST /r/{id}/hide` (organization owner moderation).
pub async fn hide(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(id): Path<String>,
    auth: AuthContext,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect(&format!("/r/{id}"));
    };
    let lang = query.lang.as_deref();
    match ma3_app::org::hide_record(&ctx, &actor, &id, None).await {
        Ok(()) => finish(&headers, &format!("/r/{id}")),
        Err(error) => render_action_error(&ctx, &actor, &headers, lang, &id, error).await,
    }
}

/// `POST /r/{id}/share`.
pub async fn share(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(id): Path<String>,
    auth: AuthContext,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect(&format!("/r/{id}"));
    };
    manage_action(
        &ctx,
        &headers,
        query.lang.as_deref(),
        &id,
        actor,
        ManageAction::Share,
        None,
    )
    .await
}
