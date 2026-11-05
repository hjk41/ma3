//! `/me/records`: the caller's records with filters and bulk actions.

use askama::Template;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use ma3_app::context::AppCtx;
use ma3_app::home::{self, MyRecordItem, MyRecordsFilter};
use ma3_app::knowledge::{ManageAction, ManageParams};
use ma3_core::model::{Outcome, RecordStatus, SpaceKind};
use serde::Deserialize;

use crate::middleware::AuthContext;

use super::base::{
    PageBase, form_value, form_values, format_time, is_session, login_redirect, page_base,
    parse_form,
};

const PAGE_SIZE: i64 = 50;

#[derive(Debug, Deserialize, Default)]
pub struct MeQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub before: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct Filters {
    space: String,
    status: String,
    outcome: String,
    q: String,
    before: String,
}

impl Filters {
    fn from_query(query: &MeQuery) -> Self {
        Self {
            space: query.space.clone().unwrap_or_default(),
            status: query.status.clone().unwrap_or_default(),
            outcome: query.outcome.clone().unwrap_or_default(),
            q: query.q.clone().unwrap_or_default(),
            before: query.before.clone().unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone)]
struct SpaceOption {
    id: String,
    label: String,
    selected: bool,
}

#[derive(Debug, Clone)]
struct RowView {
    id: String,
    title: String,
    status_code: String,
    status_label: String,
    space_name: String,
    outcome_code: String,
    outcome_label: String,
    created: String,
}

#[derive(Template)]
#[template(path = "me_records.html")]
struct MeRecordsPage {
    base: PageBase,
    spaces: Vec<SpaceOption>,
    status: String,
    outcome: String,
    query: String,
    rows: Vec<RowView>,
    next_url: String,
    summary: String,
    errors: Vec<String>,
}

fn cursor(before: &str) -> Option<(chrono::DateTime<chrono::Utc>, String)> {
    let (micros, id) = before.split_once('|')?;
    let micros: i64 = micros.parse().ok()?;
    let created = chrono::DateTime::<chrono::Utc>::from_timestamp_micros(micros)?;
    Some((created, id.to_owned()))
}

fn next_cursor(row: &MyRecordItem) -> String {
    format!("{}|{}", row.created_at.timestamp_micros(), row.id)
}

fn list_url(filters: &Filters, before: Option<&str>) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    if !filters.space.is_empty() {
        serializer.append_pair("space", &filters.space);
    }
    if !filters.status.is_empty() {
        serializer.append_pair("status", &filters.status);
    }
    if !filters.outcome.is_empty() {
        serializer.append_pair("outcome", &filters.outcome);
    }
    if !filters.q.is_empty() {
        serializer.append_pair("q", &filters.q);
    }
    if let Some(before) = before {
        serializer.append_pair("before", before);
    }
    format!("/me/records?{}", serializer.finish())
}

fn status_value(raw: &str) -> Option<String> {
    raw.parse::<RecordStatus>()
        .ok()
        .map(|status| status.as_str().to_owned())
}

fn outcome_value(raw: &str) -> Option<String> {
    raw.parse::<Outcome>()
        .ok()
        .map(|outcome| outcome.as_str().to_owned())
}

async fn render_page(
    ctx: &AppCtx,
    actor: &ma3_app::actor::RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    filters: &Filters,
    summary: String,
    errors: Vec<String>,
) -> Response {
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let readable = match ma3_app::spaces::readable_spaces(ctx, actor).await {
        Ok(spaces) => spaces,
        Err(error) => {
            return super::base::error_page(base, &error, StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let space_id = if filters.space.is_empty() {
        None
    } else {
        readable
            .iter()
            .find(|space| {
                space.ctx.id.as_str() == filters.space
                    || space.handle.as_deref() == Some(filters.space.as_str())
            })
            .map(|space| space.ctx.id.to_string())
            .or_else(|| Some(filters.space.clone()))
    };
    let filter = MyRecordsFilter {
        space: space_id.clone(),
        status: status_value(&filters.status),
        outcome: outcome_value(&filters.outcome),
        title_contains: (!filters.q.trim().is_empty()).then(|| filters.q.trim().to_owned()),
        before: cursor(&filters.before),
    };
    let rows = match home::my_records(ctx, actor, &filter, PAGE_SIZE).await {
        Ok(rows) => rows,
        Err(error) => {
            return super::base::error_page(base, &error, StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let next_url = if rows.len() as i64 == PAGE_SIZE {
        rows.last()
            .map(|row| list_url(filters, Some(&next_cursor(row))))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let rows: Vec<RowView> = rows
        .into_iter()
        .map(|row| RowView {
            id: row.id,
            title: row.title,
            status_label: base.t.t(&format!("record.status.{}", row.status)),
            status_code: row.status,
            space_name: row.space_name,
            outcome_code: row.outcome.clone(),
            outcome_label: base.t.t(&format!("record.outcome.{}", row.outcome)),
            created: format_time(Some(row.created_at), ""),
        })
        .collect();
    let spaces = readable
        .iter()
        .map(|space| {
            let label = match space.ctx.kind {
                SpaceKind::Commons => base.t.t("keys.commons"),
                SpaceKind::Personal => base.t.t("keys.personal"),
                SpaceKind::Org => space.display_name.clone(),
            };
            SpaceOption {
                id: space.ctx.id.to_string(),
                label,
                selected: space_id.as_deref() == Some(space.ctx.id.as_str()),
            }
        })
        .collect();
    super::render(&MeRecordsPage {
        base,
        spaces,
        status: filters.status.clone(),
        outcome: filters.outcome.clone(),
        query: filters.q.clone(),
        rows,
        next_url,
        summary,
        errors,
    })
}

/// `GET /me/records`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<MeQuery>,
    auth: AuthContext,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect("/me/records");
    };
    let filters = Filters::from_query(&query);
    render_page(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        &filters,
        String::new(),
        Vec::new(),
    )
    .await
}

/// `POST /me/records/bulk`.
pub async fn bulk(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<MeQuery>,
    auth: AuthContext,
    body: Bytes,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect("/me/records");
    };
    let form = parse_form(&body);
    let lang = form_value(&form, "lang").or(query.lang.as_deref());
    let mut filters = Filters::from_query(&query);
    if let Some(value) = form_value(&form, "space") {
        filters.space = value.to_owned();
    }
    if let Some(value) = form_value(&form, "status") {
        filters.status = value.to_owned();
    }
    if let Some(value) = form_value(&form, "outcome") {
        filters.outcome = value.to_owned();
    }
    if let Some(value) = form_value(&form, "q") {
        filters.q = value.to_owned();
    }

    let action = match form_value(&form, "action") {
        Some("publish") => Some(ManageAction::Publish),
        Some("delete") => Some(ManageAction::Delete),
        _ => None,
    };
    let Some(action) = action else {
        let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
        let message = base.t.t("error.validation_failed");
        return render_page(&ctx, &actor, &headers, lang, &filters, message, Vec::new()).await;
    };

    let mut ids: Vec<String> = form_values(&form, "record_ids")
        .into_iter()
        .chain(form_values(&form, "record_id"))
        .chain(form_values(&form, "ids"))
        .chain(form_values(&form, "id"))
        .map(ToOwned::to_owned)
        .collect();
    ids.sort();
    ids.dedup();

    let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
    if ids.is_empty() {
        return render_page(
            &ctx,
            &actor,
            &headers,
            lang,
            &filters,
            base.t.t("me.bulk_no_selection"),
            Vec::new(),
        )
        .await;
    }

    let mut ok = 0usize;
    let mut errors = Vec::new();
    for id in &ids {
        let params = ManageParams {
            record_id: id.clone(),
            action,
            fields: None,
        };
        match ma3_app::knowledge::manage(&ctx, &actor, params).await {
            Ok(_) => ok += 1,
            Err(error) => {
                errors.push(format!(
                    "{id}: {} ({})",
                    base.t.error(error.code()),
                    error.code()
                ));
            }
        }
    }
    let summary = base.t.format(
        "me.bulk_summary",
        &[
            ("ok", &ok.to_string()),
            ("failed", &errors.len().to_string()),
        ],
    );
    render_page(&ctx, &actor, &headers, lang, &filters, summary, errors).await
}
