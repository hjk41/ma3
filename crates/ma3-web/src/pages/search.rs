//! Web search (`/search`), backed by the same use case as MCP `ma3_search`.

use askama::Template;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use ma3_app::context::AppCtx;
use ma3_app::knowledge::{Scope, SearchParams, SearchResponse, SearchSource};
use ma3_core::model::SpaceKind;
use serde::Deserialize;

use crate::middleware::AuthContext;

use super::base::{PageBase, is_session, login_redirect, page_base};

#[derive(Debug, Deserialize, Default)]
pub struct SearchQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone)]
struct SpaceOption {
    /// `space:<handle>` value used by the scope select.
    value: String,
    label: String,
}

#[derive(Debug, Clone)]
struct ResultView {
    id: String,
    title: String,
    space_name: String,
    outcome: String,
    outcome_label: String,
    confirm: i64,
    refute: i64,
    summary: String,
}

#[derive(Template)]
#[template(path = "search.html")]
struct SearchPage {
    base: PageBase,
    query: String,
    scope: String,
    spaces: Vec<SpaceOption>,
    results: Vec<ResultView>,
    searched: bool,
    notice: String,
    more_url: String,
    search_id: String,
    feedback_url: String,
}

fn scope_value(raw: Option<&str>) -> String {
    match raw.unwrap_or("all") {
        "commons" => "commons".to_owned(),
        "private" => "private".to_owned(),
        other if other.starts_with("space:") => other.to_owned(),
        _ => "all".to_owned(),
    }
}

fn search_params(query: &str, scope: &str, space: Option<&str>, limit: u32) -> SearchParams {
    let (search_scope, space) = if let Some(handle) = scope.strip_prefix("space:") {
        (Scope::All, Some(handle.to_owned()))
    } else {
        let scope = match scope {
            "commons" => Scope::Commons,
            "private" => Scope::Private,
            _ => Scope::All,
        };
        (scope, space.map(ToOwned::to_owned))
    };
    SearchParams {
        query: query.to_owned(),
        scope: search_scope,
        space,
        tags: Vec::new(),
        target_product: None,
        target_component: None,
        limit,
    }
}

fn scoped_url(query: &str, scope: &str, limit: u32) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("q", query);
    serializer.append_pair("scope", scope);
    serializer.append_pair("limit", &limit.to_string());
    format!("/search?{}", serializer.finish())
}

/// `GET /search`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
    auth: AuthContext,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect("/search");
    };
    let base = page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await;

    let readable = match ma3_app::spaces::readable_spaces(&ctx, &actor).await {
        Ok(spaces) => spaces,
        Err(error) => {
            return super::base::error_page(
                base,
                &error,
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            );
        }
    };
    let spaces: Vec<SpaceOption> = readable
        .iter()
        .filter(|space| space.ctx.kind != SpaceKind::Commons)
        .filter_map(|space| {
            let handle = space.handle.clone()?;
            Some(SpaceOption {
                value: format!("space:{handle}"),
                label: space.display_name.clone(),
            })
        })
        .collect();

    let text = query.q.as_deref().unwrap_or("").trim().to_owned();
    let mut scope = scope_value(query.scope.as_deref());
    if let Some(reference) = scope.strip_prefix("space:")
        && let Some(space) = readable.iter().find(|space| {
            space.ctx.id.as_str() == reference || space.handle.as_deref() == Some(reference)
        })
        && let Some(handle) = &space.handle
    {
        scope = format!("space:{handle}");
    }
    let space_param = query.space.as_deref().and_then(|reference| {
        readable
            .iter()
            .find(|space| {
                space.ctx.id.as_str() == reference || space.handle.as_deref() == Some(reference)
            })
            .and_then(|space| space.handle.clone())
    });
    let limit = query.limit.unwrap_or(10).clamp(1, 20);
    let mut searched = false;
    let mut notice = String::new();
    let mut results = Vec::new();
    let mut more_url = String::new();
    let mut search_id = String::new();

    if !text.is_empty() {
        searched = true;
        let params = search_params(&text, &scope, space_param.as_deref(), limit);
        match ma3_app::knowledge::search_with_source(&ctx, &actor, params, SearchSource::Web).await
        {
            Ok(SearchResponse {
                results: hits,
                search_id: id,
                notice: hint,
            }) => {
                search_id = id;
                notice = hint.unwrap_or_default();
                results = hits
                    .into_iter()
                    .map(|hit| ResultView {
                        id: hit.id,
                        title: hit.title,
                        space_name: hit.space.name,
                        outcome: hit.outcome.as_str().to_owned(),
                        outcome_label: base
                            .t
                            .t(&format!("record.outcome.{}", hit.outcome.as_str())),
                        confirm: hit.attestations.confirm,
                        refute: hit.attestations.refute,
                        summary: hit.summary,
                    })
                    .collect();
                if results.len() == limit as usize && limit < 20 {
                    more_url = scoped_url(&text, &scope, (limit + 10).min(20));
                }
            }
            Err(error) => {
                return super::base::error_page(base, &error, axum::http::StatusCode::BAD_REQUEST);
            }
        }
    }

    let feedback_url = if searched {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        serializer.append_pair("kind", "search_miss");
        serializer.append_pair("q", &text);
        if !search_id.is_empty() {
            serializer.append_pair("sid", &search_id);
        }
        format!("/feedback?{}", serializer.finish())
    } else {
        String::new()
    };

    super::render(&SearchPage {
        base,
        query: text,
        scope,
        spaces,
        results,
        searched,
        notice,
        more_url,
        search_id,
        feedback_url,
    })
}
