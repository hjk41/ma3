//! `/feedback`: submit feedback and review the caller's own items (M5-5).

use std::str::FromStr;

use askama::Template;
use axum::Form;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use ma3_app::context::AppCtx;
use ma3_app::feedback::{self, FeedbackInput, FeedbackKind, FeedbackSource};
use ma3_core::validate::FieldError;
use serde::Deserialize;
use serde_json::json;

use crate::middleware::AuthContext;

use super::base::{PageBase, error_message, format_time, is_session, login_redirect, page_base};

#[derive(Debug, Deserialize, Default)]
pub struct FeedbackQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub sid: Option<String>,
    #[serde(default)]
    pub saved: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct FeedbackForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub expected: Option<String>,
    #[serde(default)]
    pub search_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct Prefill {
    kind: String,
    message: String,
    query: String,
    expected: String,
    search_id: String,
}

#[derive(Debug, Clone)]
struct FeedbackItemView {
    kind_label: String,
    category_pill: String,
    status_label: String,
    status_pill: String,
    message: String,
    created: String,
    admin_note: String,
}

#[derive(Debug, Clone)]
struct KindOption {
    value: String,
    label: String,
    selected: bool,
}

#[derive(Template)]
#[template(path = "feedback.html")]
struct FeedbackPage {
    base: PageBase,
    items: Vec<FeedbackItemView>,
    kinds: Vec<KindOption>,
    prefill: Prefill,
    error: String,
    saved: bool,
}

fn kind_label(base: &PageBase, kind: &str) -> String {
    base.t.t(&format!("feedback.kind.{kind}"))
}

fn status_label(base: &PageBase, status: &str) -> String {
    base.t.t(&format!("feedback.status.{status}"))
}

fn category_pill(kind: &str) -> &'static str {
    match kind {
        "search_miss" => "pill-warn",
        "feature" => "pill-acc",
        "bug" => "pill-bad",
        _ => "pill-plain",
    }
}

fn status_pill(status: &str) -> &'static str {
    match status {
        "new" => "pill-pending",
        "planned" => "pill-acc",
        "done" => "pill-ok",
        "declined" => "pill-bad",
        _ => "pill-plain",
    }
}

fn kind_options(base: &PageBase, selected: &str) -> Vec<KindOption> {
    ["search_miss", "feature", "bug", "other"]
        .into_iter()
        .map(|value| KindOption {
            value: value.to_owned(),
            label: kind_label(base, value),
            selected: value == selected,
        })
        .collect()
}

async fn render_page(
    ctx: &AppCtx,
    actor: &ma3_app::actor::RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    prefill: Prefill,
    error: String,
    saved: bool,
) -> Response {
    let rows = match feedback::list_mine(ctx, actor, 50).await {
        Ok(rows) => rows,
        Err(error) => {
            let base = page_base(ctx, headers, lang, Some(actor)).await;
            return crate::pages::base::error_page(
                base,
                &error,
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            );
        }
    };
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let items = rows
        .into_iter()
        .map(|row| FeedbackItemView {
            kind_label: kind_label(&base, &row.kind),
            category_pill: category_pill(&row.kind).to_owned(),
            status_label: status_label(&base, &row.status),
            status_pill: status_pill(&row.status).to_owned(),
            message: row.message,
            created: format_time(Some(row.created_at), ""),
            admin_note: row.admin_note.unwrap_or_default(),
        })
        .collect();
    let kinds = kind_options(&base, &prefill.kind);
    crate::pages::render(&FeedbackPage {
        base,
        items,
        kinds,
        prefill,
        error,
        saved,
    })
}

/// `GET /feedback`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<FeedbackQuery>,
    auth: AuthContext,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect("/feedback");
    };
    let kind = query
        .kind
        .as_deref()
        .and_then(|raw| FeedbackKind::from_str(raw).ok())
        .map(|kind| kind.as_str().to_owned())
        .unwrap_or_else(|| "other".to_owned());
    let prefill = Prefill {
        kind,
        message: String::new(),
        query: query.q.unwrap_or_default(),
        expected: String::new(),
        search_id: query.sid.unwrap_or_default(),
    };
    render_page(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        prefill,
        String::new(),
        query.saved.as_deref() == Some("1"),
    )
    .await
}

/// `POST /feedback`.
pub async fn submit(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<FeedbackForm>,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect("/feedback");
    };
    let lang = form.lang.as_deref();
    let prefill = Prefill {
        kind: form.kind.clone(),
        message: form.message.clone(),
        query: form.query.clone().unwrap_or_default(),
        expected: form.expected.clone().unwrap_or_default(),
        search_id: form.search_id.clone().unwrap_or_default(),
    };
    let kind = match FeedbackKind::from_str(form.kind.trim()) {
        Ok(kind) => kind,
        Err(()) => {
            let error = {
                let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
                error_message(
                    &base,
                    &ma3_app::error::AppError::Validation(vec![FieldError::new(
                        "kind",
                        "invalid feedback kind",
                    )]),
                )
            };
            return render_page(&ctx, &actor, &headers, lang, prefill, error, false).await;
        }
    };
    let input = FeedbackInput {
        source: FeedbackSource::Web,
        kind,
        message: form.message,
        query: form.query,
        expected: form.expected,
        search_id: form.search_id,
        context: json!({"path": "/feedback"}),
    };
    match feedback::submit(&ctx, &actor, input).await {
        Ok(_) => {
            let target = match lang {
                Some(lang) => format!("/feedback?saved=1&lang={lang}"),
                None => "/feedback?saved=1".to_owned(),
            };
            Redirect::to(&target).into_response()
        }
        Err(error) => {
            let message = {
                let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
                error_message(&base, &error)
            };
            render_page(&ctx, &actor, &headers, lang, prefill, message, false).await
        }
    }
}
