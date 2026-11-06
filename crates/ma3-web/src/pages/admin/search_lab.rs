//! `/admin/search-lab`: explained Commons-only searches, replay and labels.

use askama::Template;
use axum::Form;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use ma3_app::admin;
use ma3_app::context::AppCtx;
use serde::Deserialize;

use crate::middleware::AuthContext;
use crate::pages::base::{PageBase, format_time};

use super::require_admin_page;

#[derive(Debug, Deserialize, Default)]
pub struct LabQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub replay: Option<String>,
}

#[derive(Debug, Clone)]
struct ExplanationView {
    vector: String,
    keyword: String,
    identifier: bool,
    rrf: String,
    label: String,
    weighted_up: String,
    weighted_down: String,
    q_vote: String,
    q_author: String,
    q_private: String,
    final_score: String,
    superseded: bool,
}

#[derive(Debug, Clone)]
struct HitView {
    id: String,
    title: String,
    author: String,
    space: String,
    status: String,
    published: String,
    explanation: ExplanationView,
    get_hint: i64,
    confirm_hint: i64,
    refute_hint: i64,
}

#[derive(Debug, Clone)]
struct PendingView {
    query: String,
    count: i64,
    zero: i64,
    href: String,
}

#[derive(Debug, Clone)]
struct JudgmentView {
    record_id: String,
    relevance: i32,
    updated: String,
}

#[derive(Debug, Clone)]
struct RecentView {
    query: String,
    href: String,
}

#[derive(Debug, Clone)]
struct EvalView {
    query: String,
    judgments: usize,
    ndcg: String,
}

#[derive(Template)]
#[template(path = "admin_search_lab.html")]
struct SearchLabPage {
    base: PageBase,
    query: String,
    hits: Vec<HitView>,
    notice: String,
    has_result: bool,
    judgments: Vec<JudgmentView>,
    recent: Vec<RecentView>,
    evaluated: bool,
    average_ndcg: String,
    evaluations: Vec<EvalView>,
    pending: Vec<PendingView>,
    error: String,
}

fn number(value: f64) -> String {
    format!("{value:.4}")
}

fn optional_number(value: Option<f64>) -> String {
    value.map(number).unwrap_or_default()
}

fn encode_query(query: &str) -> String {
    url::form_urlencoded::byte_serialize(query.as_bytes()).collect()
}

fn hit_view(item: admin::SearchLabHit) -> HitView {
    let ranking = item.explanation;
    HitView {
        id: item.id,
        title: item.title,
        author: item.author,
        space: item.space,
        status: item.status,
        published: format_time(item.published_at, ""),
        get_hint: item.signals.get,
        confirm_hint: item.signals.confirm,
        refute_hint: item.signals.refute,
        explanation: ExplanationView {
            vector: optional_number(ranking.vector_score),
            keyword: optional_number(ranking.keyword_score),
            identifier: ranking.identifier_match,
            rrf: number(ranking.rrf),
            label: ranking.label,
            weighted_up: number(ranking.weighted_up),
            weighted_down: number(ranking.weighted_down),
            q_vote: number(ranking.q_vote),
            q_author: number(ranking.q_author),
            q_private: number(ranking.q_private),
            final_score: number(ranking.final_score),
            superseded: ranking.superseded,
        },
    }
}

async fn render_page(
    ctx: &AppCtx,
    actor: &ma3_app::actor::RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    query: Option<String>,
    replay: bool,
    mut error: String,
) -> Response {
    let recent_queries = admin::recent_queries(ctx, actor).await.unwrap_or_default();
    let recent: Vec<RecentView> = recent_queries
        .iter()
        .map(|query| RecentView {
            href: format!("/admin/search-lab?q={}", encode_query(query.as_str())),
            query: query.clone(),
        })
        .collect();

    let evaluation = admin::evaluation(ctx, actor).await.unwrap_or_default();
    let evaluations: Vec<EvalView> = evaluation
        .queries
        .iter()
        .map(|row| EvalView {
            query: row.query.clone(),
            judgments: row.judgments,
            ndcg: number(row.ndcg5),
        })
        .collect();

    let query = if replay {
        recent
            .first()
            .map(|row| row.query.clone())
            .or(query)
            .unwrap_or_default()
    } else {
        query.unwrap_or_default()
    };

    let mut hits = Vec::new();
    let mut notice = String::new();
    let mut has_result = false;
    let mut judgments = Vec::new();
    if !query.trim().is_empty() {
        match admin::run_search(ctx, actor, &query, &[], 10).await {
            Ok(result) => {
                has_result = true;
                notice = result.notice.unwrap_or_default();
                hits = result.hits.into_iter().map(hit_view).collect();
                judgments = admin::judgments(ctx, actor, &result.query)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|row| JudgmentView {
                        record_id: row.record_id,
                        relevance: row.relevance,
                        updated: format_time(Some(row.updated_at), ""),
                    })
                    .collect();
            }
            Err(failure) => {
                let base = crate::pages::base::page_base(ctx, headers, lang, Some(actor)).await;
                error = crate::pages::base::error_message(&base, &failure);
            }
        }
    }

    let pending = admin::knowledge_gaps(ctx, actor, 20)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|gap| PendingView {
            href: format!("/admin/search-lab?q={}", encode_query(&gap.query)),
            query: gap.query,
            count: gap.count,
            zero: gap.zero_result_count,
        })
        .collect();
    let base = crate::pages::base::page_base(ctx, headers, lang, Some(actor)).await;
    crate::pages::render(&SearchLabPage {
        base,
        query,
        hits,
        notice,
        has_result,
        judgments,
        recent,
        evaluated: !evaluations.is_empty(),
        average_ndcg: evaluation.average_ndcg5.map(number).unwrap_or_default(),
        evaluations,
        pending,
        error,
    })
}

/// `GET /admin/search-lab`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LabQuery>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, query.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    render_page(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        query.q,
        query.replay.as_deref() == Some("1"),
        String::new(),
    )
    .await
}

#[derive(Debug, Deserialize)]
pub struct JudgeForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub record_id: String,
    #[serde(default)]
    pub relevance: i32,
}

/// `POST /admin/search-lab/judge`.
pub async fn judge(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<JudgeForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match admin::save_judgment(&ctx, &actor, &form.query, &form.record_id, form.relevance).await {
        Ok(()) => Redirect::to(&format!(
            "/admin/search-lab?q={}",
            encode_query(&form.query)
        ))
        .into_response(),
        Err(error) => {
            let message = {
                let base = crate::pages::base::page_base(
                    &ctx,
                    &headers,
                    form.lang.as_deref(),
                    Some(&actor),
                )
                .await;
                crate::pages::base::error_message(&base, &error)
            };
            render_page(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                Some(form.query),
                false,
                message,
            )
            .await
        }
    }
}
