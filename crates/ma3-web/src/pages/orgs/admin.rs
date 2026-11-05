//! Organization flags queue and settings pages.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use ma3_app::org::{self, FlagResolution};
use ma3_core::model::OrgRole;
use serde::Deserialize;

use crate::middleware::AuthContext;
use crate::pages::LangQuery;
use crate::pages::base::{PageBase, error_message, format_time, page_base};

use super::{render_error, render_template, require_session};

#[derive(Debug, Clone)]
struct FlagRowView {
    id: String,
    record_id: String,
    record_title: String,
    record_status: String,
    reporter: String,
    reporter_public_id: String,
    reason: String,
    note: String,
    created: String,
}

#[derive(Template)]
#[template(path = "org_flags.html")]
struct FlagsPage {
    base: PageBase,
    name: String,
    slug: String,
    state_code: String,
    state_label: String,
    is_owner: bool,
    flags: Vec<FlagRowView>,
}

/// `GET /orgs/{slug}/flags`.
pub async fn flags_page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(slug): Path<String>,
    auth: AuthContext,
) -> Response {
    let actor = match require_session(auth, &format!("/orgs/{slug}/flags")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let org = match org::get_org(&ctx, &actor, &slug).await {
        Ok(org) => org,
        Err(error) => {
            return render_error(&ctx, &headers, query.lang.as_deref(), &actor, error).await;
        }
    };
    let rows = match org::list_org_flags(&ctx, &actor, &slug).await {
        Ok(rows) => rows,
        Err(error) => {
            return render_error(&ctx, &headers, query.lang.as_deref(), &actor, error).await;
        }
    };
    let state_code = org.state.as_str().to_owned();
    let is_owner = org.role == Some(OrgRole::Owner);
    let base = page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await;
    let state_label = base
        .t
        .t(&format!("orgs.state.{}", org.state.as_str()))
        .to_owned();
    let flags = rows
        .into_iter()
        .map(|flag| FlagRowView {
            id: flag.id,
            record_id: flag.record_id,
            record_title: flag.record_title,
            record_status: flag.record_status,
            reporter: flag.reporter,
            reporter_public_id: flag.reporter_public_id,
            reason: flag.reason,
            note: flag.note.unwrap_or_default(),
            created: format_time(Some(flag.created_at), ""),
        })
        .collect();
    render_template(&FlagsPage {
        base,
        name: org.name,
        slug: org.slug,
        state_code,
        state_label,
        is_owner,
        flags,
    })
}

async fn resolve(
    ctx: &AppCtx,
    auth: AuthContext,
    slug: &str,
    flag_id: &str,
    resolution: FlagResolution,
) -> Response {
    let actor = match require_session(auth, &format!("/orgs/{slug}/flags")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match org::resolve_flag(ctx, &actor, slug, flag_id, resolution).await {
        Ok(()) => Redirect::to(&format!("/orgs/{slug}/flags")).into_response(),
        Err(error) => render_error(ctx, &HeaderMap::new(), None, &actor, error).await,
    }
}

/// `POST /orgs/{slug}/flags/{flag_id}/hide`.
pub async fn hide_flag(
    State(ctx): State<AppCtx>,
    Path((slug, flag_id)): Path<(String, String)>,
    auth: AuthContext,
) -> Response {
    resolve(&ctx, auth, &slug, &flag_id, FlagResolution::Hide).await
}

/// `POST /orgs/{slug}/flags/{flag_id}/dismiss`.
pub async fn dismiss_flag(
    State(ctx): State<AppCtx>,
    Path((slug, flag_id)): Path<(String, String)>,
    auth: AuthContext,
) -> Response {
    resolve(&ctx, auth, &slug, &flag_id, FlagResolution::Dismiss).await
}

#[derive(Template)]
#[template(path = "org_settings.html")]
struct SettingsPage {
    base: PageBase,
    name: String,
    slug: String,
    state_code: String,
    state_label: String,
    is_owner: bool,
    error: String,
}

async fn render_settings(
    ctx: &AppCtx,
    actor: &RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    slug: &str,
    error: String,
) -> Response {
    let org = match org::get_org(ctx, actor, slug).await {
        Ok(org) => org,
        Err(error) => return render_error(ctx, headers, lang, actor, error).await,
    };
    if org.role != Some(OrgRole::Owner) {
        return render_error(ctx, headers, lang, actor, AppError::Forbidden).await;
    }
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let state_code = org.state.as_str().to_owned();
    let state_label = base
        .t
        .t(&format!("orgs.state.{}", org.state.as_str()))
        .to_owned();
    render_template(&SettingsPage {
        base,
        name: org.name,
        slug: org.slug,
        state_code,
        state_label,
        is_owner: true,
        error,
    })
}

/// `GET /orgs/{slug}/settings`.
pub async fn settings_page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(slug): Path<String>,
    auth: AuthContext,
) -> Response {
    let actor = match require_session(auth, &format!("/orgs/{slug}/settings")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    render_settings(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        &slug,
        String::new(),
    )
    .await
}

#[derive(Debug, Deserialize)]
pub struct SettingsForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub name: String,
}

/// `POST /orgs/{slug}/settings`.
pub async fn save_settings(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    auth: AuthContext,
    Form(form): Form<SettingsForm>,
) -> Response {
    let actor = match require_session(auth, &format!("/orgs/{slug}/settings")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match org::rename_org(&ctx, &actor, &slug, &form.name).await {
        Ok(_) => Redirect::to(&format!("/orgs/{slug}/settings?saved=1")).into_response(),
        Err(error) => {
            let base = page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor)).await;
            let message = error_message(&base, &error);
            render_settings(&ctx, &actor, &headers, form.lang.as_deref(), &slug, message).await
        }
    }
}
