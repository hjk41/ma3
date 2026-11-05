//! Organization invite landing and accept pages.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::org;
use serde::Deserialize;

use crate::middleware::AuthContext;
use crate::pages::LangQuery;
use crate::pages::base::{PageBase, error_message, page_base};

use super::{render_error, render_template, require_session, status_for};

#[derive(Template)]
#[template(path = "invite.html")]
struct InvitePage {
    base: PageBase,
    org_name: String,
    token: String,
    error: String,
}

async fn render_invite(
    ctx: &AppCtx,
    headers: &HeaderMap,
    lang: Option<&str>,
    actor: &RequestActor,
    token: &str,
    org_name: &str,
    error: String,
) -> Response {
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    render_template(&InvitePage {
        base,
        org_name: org_name.to_owned(),
        token: token.to_owned(),
        error,
    })
}

/// `GET /invite/{token}`.
pub async fn invite_page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(token): Path<String>,
    auth: AuthContext,
) -> Response {
    let actor = match require_session(auth, &format!("/invite/{token}")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match org::preview_invite(&ctx, &token).await {
        Ok(preview) => {
            render_invite(
                &ctx,
                &headers,
                query.lang.as_deref(),
                &actor,
                &token,
                &preview.org_name,
                String::new(),
            )
            .await
        }
        Err(error) => render_error(&ctx, &headers, query.lang.as_deref(), &actor, error).await,
    }
}

#[derive(Debug, Deserialize)]
pub struct AcceptForm {
    #[serde(default)]
    pub lang: Option<String>,
}

/// `POST /invite/{token}`.
pub async fn accept_invite(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(token): Path<String>,
    auth: AuthContext,
    Form(form): Form<AcceptForm>,
) -> Response {
    let actor = match require_session(auth, &format!("/invite/{token}")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match org::accept_invite(&ctx, &actor, &token).await {
        Ok(result) => Redirect::to(&format!("/orgs/{}", result.org.slug)).into_response(),
        Err(error) => {
            let name = org::preview_invite(&ctx, &token)
                .await
                .map(|preview| preview.org_name)
                .unwrap_or_default();
            let status = status_for(&error);
            let base = page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor)).await;
            let message = error_message(&base, &error);
            let page = InvitePage {
                base,
                org_name: name,
                token,
                error: message,
            };
            match page.render() {
                Ok(html) => (status, Html(html)).into_response(),
                Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response(),
            }
        }
    }
}
