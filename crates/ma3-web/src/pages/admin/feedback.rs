//! `/admin/feedback`: the platform feedback processing queue (M5-5).

use std::str::FromStr;

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use ma3_app::context::AppCtx;
use ma3_app::feedback::{self, AdminFeedbackFilter, FeedbackKind, FeedbackStatus};
use serde::Deserialize;
use serde_json::Value;

use crate::middleware::AuthContext;
use crate::pages::base::{PageBase, error_message, format_time};

use super::require_admin_page;

#[derive(Debug, Deserialize, Default)]
pub struct FeedbackAdminQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct FeedbackUpdateForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub admin_note: String,
}

#[derive(Debug, Clone)]
struct FilterOption {
    value: String,
    label: String,
    selected: bool,
}

#[derive(Debug, Clone)]
struct FeedbackViewRow {
    id: String,
    message: String,
    kind_label: String,
    status_code: String,
    status_label: String,
    status_pill: String,
    category_pill: String,
    submitter: String,
    public_id: String,
    created: String,
    query: String,
    expected: String,
    search_id: String,
    context: String,
    admin_note: String,
}

#[derive(Template)]
#[template(path = "admin_feedback.html")]
struct FeedbackAdminPage {
    base: PageBase,
    items: Vec<FeedbackViewRow>,
    statuses: Vec<FilterOption>,
    kinds: Vec<FilterOption>,
    error: String,
}

fn options(base: &PageBase, values: &[(&str, &str)], selected: &str) -> Vec<FilterOption> {
    values
        .iter()
        .map(|(value, label_key)| FilterOption {
            value: (*value).to_owned(),
            label: base.t.t(label_key),
            selected: *value == selected,
        })
        .collect()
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

fn category_pill(kind: &str) -> &'static str {
    match kind {
        "search_miss" => "pill-warn",
        "feature" => "pill-acc",
        "bug" => "pill-bad",
        _ => "pill-plain",
    }
}

fn context_text(context: &Value) -> String {
    match context {
        Value::Object(map) if !map.is_empty() => map
            .iter()
            .map(|(key, value)| match value {
                Value::String(text) => format!("{key}={text}"),
                other => format!("{key}={other}"),
            })
            .collect::<Vec<_>>()
            .join(", "),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

async fn render_page(
    ctx: &AppCtx,
    actor: &ma3_app::actor::RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    status_filter: &str,
    kind_filter: &str,
    error: String,
) -> Response {
    let filter = AdminFeedbackFilter {
        status: FeedbackStatus::from_str(status_filter).ok(),
        kind: FeedbackKind::from_str(kind_filter).ok(),
        limit: 100,
        offset: 0,
    };
    let rows = match feedback::admin_list(ctx, actor, filter).await {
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
    let items = rows
        .into_iter()
        .map(|row| FeedbackViewRow {
            id: row.id.clone(),
            message: row.message.clone(),
            kind_label: base.t.t(&format!("feedback.kind.{}", row.kind)),
            status_code: row.status.clone(),
            status_label: base.t.t(&format!("feedback.status.{}", row.status)),
            status_pill: status_pill(&row.status).to_owned(),
            category_pill: category_pill(&row.kind).to_owned(),
            submitter: row
                .submitter_display_name
                .clone()
                .unwrap_or_else(|| row.user_id.clone()),
            public_id: row.submitter_public_id.clone().unwrap_or_default(),
            created: format_time(Some(row.created_at), ""),
            query: row.query.clone().unwrap_or_default(),
            expected: row.expected.clone().unwrap_or_default(),
            search_id: row.search_id.clone().unwrap_or_default(),
            context: context_text(&row.context),
            admin_note: row.admin_note.clone().unwrap_or_default(),
        })
        .collect();
    let statuses = options(
        &base,
        &[
            ("", "feedback.filter.all"),
            ("new", "feedback.status.new"),
            ("planned", "feedback.status.planned"),
            ("done", "feedback.status.done"),
            ("declined", "feedback.status.declined"),
        ],
        status_filter,
    );
    let kinds = options(
        &base,
        &[
            ("", "feedback.filter.all"),
            ("search_miss", "feedback.kind.search_miss"),
            ("feature", "feedback.kind.feature"),
            ("bug", "feedback.kind.bug"),
            ("other", "feedback.kind.other"),
        ],
        kind_filter,
    );
    crate::pages::render(&FeedbackAdminPage {
        base,
        items,
        statuses,
        kinds,
        error,
    })
}

/// `GET /admin/feedback`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<FeedbackAdminQuery>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, query.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let status = query.status.as_deref().unwrap_or("").trim().to_owned();
    let kind = query.kind.as_deref().unwrap_or("").trim().to_owned();
    render_page(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        &status,
        &kind,
        String::new(),
    )
    .await
}

/// `POST /admin/feedback/{id}`.
pub async fn update(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(id): Path<String>,
    auth: AuthContext,
    Form(form): Form<FeedbackUpdateForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let lang = form.lang.as_deref();
    let status = match FeedbackStatus::from_str(form.status.trim()) {
        Ok(status) => status,
        Err(()) => {
            let message = {
                let base = crate::pages::base::page_base(&ctx, &headers, lang, Some(&actor)).await;
                error_message(
                    &base,
                    &ma3_app::error::AppError::Validation(vec![
                        ma3_core::validate::FieldError::new("status", "invalid feedback status"),
                    ]),
                )
            };
            return render_page(&ctx, &actor, &headers, lang, "", "", message).await;
        }
    };
    let note = Some(form.admin_note).filter(|note| !note.trim().is_empty());
    match feedback::admin_update(&ctx, &actor, &id, status, note.as_deref()).await {
        Ok(_) => Redirect::to("/admin/feedback").into_response(),
        Err(error) => {
            let message = {
                let base = crate::pages::base::page_base(&ctx, &headers, lang, Some(&actor)).await;
                error_message(&base, &error)
            };
            render_page(&ctx, &actor, &headers, lang, "", "", message).await
        }
    }
}
