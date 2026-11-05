//! `/me/records`: the caller's records with filters and bulk actions.

use askama::Template;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use ma3_app::context::AppCtx;
use ma3_app::home::{self, MyRecordsFilter};
use ma3_app::knowledge::{ManageAction, ManageParams};
use ma3_core::model::{Outcome, RecordStatus, SpaceKind};
use serde::Deserialize;

use crate::middleware::AuthContext;

use super::base::{
    PageBase, form_value, form_values, format_time, is_session, login_redirect, page_base,
    parse_form,
};

const PAGE_SIZE: i64 = 20;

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
    pub page: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct Filters {
    space: String,
    status: String,
    outcome: String,
    q: String,
    page: i64,
}

impl Filters {
    fn from_query(query: &MeQuery) -> Self {
        Self {
            space: query.space.clone().unwrap_or_default(),
            status: query.status.clone().unwrap_or_default(),
            outcome: query.outcome.clone().unwrap_or_default(),
            q: query.q.clone().unwrap_or_default(),
            page: parse_page(query.page.as_deref()),
        }
    }
}

fn parse_page(raw: Option<&str>) -> i64 {
    raw.and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(1)
        .max(1)
}

/// One entry in the pagination bar: a page link or a gap ("…").
#[derive(Debug, Clone)]
struct PageLink {
    number: i64,
    url: String,
    current: bool,
    gap: bool,
}

/// Page numbers to show: first, last, and a window around the current page.
fn page_links(filters: &Filters, page: i64, page_count: i64) -> Vec<PageLink> {
    let mut links = Vec::new();
    let mut previous = 0;
    for number in 1..=page_count {
        let near = (number - page).abs() <= 2;
        if number != 1 && number != page_count && !near {
            continue;
        }
        if number - previous > 1 {
            links.push(PageLink {
                number: 0,
                url: String::new(),
                current: false,
                gap: true,
            });
        }
        links.push(PageLink {
            number,
            url: list_url(filters, number),
            current: number == page,
            gap: false,
        });
        previous = number;
    }
    links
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
    page: i64,
    page_summary: String,
    pages: Vec<PageLink>,
    prev_url: String,
    next_url: String,
    summary: String,
    errors: Vec<String>,
}

fn list_url(filters: &Filters, page: i64) -> String {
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
    if page > 1 {
        serializer.append_pair("page", &page.to_string());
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
    };
    let result = match home::my_records(ctx, actor, &filter, filters.page, PAGE_SIZE).await {
        Ok(result) => result,
        Err(error) => {
            return super::base::error_page(base, &error, StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let page = result.page;
    let page_count = result.page_count();
    let page_summary = base.t.format(
        "me.page_summary",
        &[
            ("total", &result.total.to_string()),
            ("page", &page.to_string()),
            ("pages", &page_count.to_string()),
        ],
    );
    let pages = if page_count > 1 {
        page_links(filters, page, page_count)
    } else {
        Vec::new()
    };
    let prev_url = if page > 1 {
        list_url(filters, page - 1)
    } else {
        String::new()
    };
    let next_url = if page < page_count {
        list_url(filters, page + 1)
    } else {
        String::new()
    };
    let rows: Vec<RowView> = result
        .items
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
        page,
        page_summary,
        pages,
        prev_url,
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
    if let Some(value) = form_value(&form, "page") {
        filters.page = parse_page(Some(value));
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
