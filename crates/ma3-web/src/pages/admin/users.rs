//! `/admin/users`: search, bans and abuse-signal badges.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use ma3_app::admin;
use ma3_app::context::AppCtx;
use serde::Deserialize;

use crate::middleware::AuthContext;
use crate::pages::base::{PageBase, format_time};

use super::require_admin_page;

#[derive(Debug, Deserialize, Default)]
pub struct UsersQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
}

#[derive(Debug, Clone)]
struct UserView {
    id: String,
    public_id: String,
    display_name: String,
    email: String,
    created: String,
    last_active: String,
    records: i64,
    reputation: i64,
    banned: bool,
    banned_at: String,
    signal_count: i64,
    signal_kinds: String,
}

#[derive(Template)]
#[template(path = "admin_users.html")]
struct UsersPage {
    base: PageBase,
    users: Vec<UserView>,
    query: String,
    error: String,
}

async fn render_page(
    ctx: &AppCtx,
    actor: &ma3_app::actor::RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    query: &str,
    error: String,
) -> Response {
    let rows = match admin::search_users(ctx, actor, query).await {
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
    let users = rows
        .into_iter()
        .map(|row| UserView {
            id: row.id,
            public_id: row.public_id,
            display_name: row.display_name,
            email: row.email.unwrap_or_default(),
            created: format_time(Some(row.created_at), ""),
            last_active: format_time(Some(row.last_active_at), ""),
            records: row.records,
            reputation: row.reputation,
            banned: row.banned_at.is_some(),
            banned_at: format_time(row.banned_at, ""),
            signal_count: row.signal_count,
            signal_kinds: row.signal_kinds.join(", "),
        })
        .collect();
    crate::pages::render(&UsersPage {
        base,
        users,
        query: query.to_owned(),
        error,
    })
}

/// `GET /admin/users`.
pub async fn list_page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<UsersQuery>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, query.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let search = query.q.as_deref().unwrap_or("").trim().to_owned();
    render_page(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        &search,
        String::new(),
    )
    .await
}

#[derive(Debug, Deserialize)]
pub struct BanForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub reason: String,
}

/// `POST /admin/users/{user_id}/ban`.
pub async fn ban(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    auth: AuthContext,
    Form(form): Form<BanForm>,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, form.lang.as_deref(), auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match admin::ban_user(&ctx, &actor, &user_id, &form.reason).await {
        Ok(()) => Redirect::to("/admin/users").into_response(),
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
            render_page(&ctx, &actor, &headers, form.lang.as_deref(), "", message).await
        }
    }
}

/// `POST /admin/users/{user_id}/unban`.
pub async fn unban(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_page(&ctx, &headers, None, auth).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match admin::unban_user(&ctx, &actor, &user_id).await {
        Ok(()) => Redirect::to("/admin/users").into_response(),
        Err(error) => {
            let message = {
                let base = crate::pages::base::page_base(&ctx, &headers, None, Some(&actor)).await;
                crate::pages::base::error_message(&base, &error)
            };
            render_page(&ctx, &actor, &headers, None, "", message).await
        }
    }
}
