//! `/settings/profile`: the user's default write space (L1-18).

use askama::Template;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::{account, spaces};
use ma3_core::model::SpaceKind;
use serde::Deserialize;

use crate::middleware::AuthContext;

use super::base::{
    PageBase, error_message, form_value, is_session, login_redirect, page_base, parse_form,
};

#[derive(Debug, Deserialize, Default)]
pub struct ProfileQuery {
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    saved: Option<String>,
}

#[derive(Debug, Clone)]
struct SpaceOption {
    id: String,
    label: String,
    checked: bool,
}

#[derive(Template)]
#[template(path = "profile.html")]
struct ProfilePage {
    base: PageBase,
    spaces: Vec<SpaceOption>,
    saved: bool,
    error: String,
}

fn label(base: &PageBase, space: &spaces::ResolvedSpace) -> String {
    match space.ctx.kind {
        SpaceKind::Commons => base.t.t("keys.commons").to_owned(),
        SpaceKind::Personal => base.t.t("keys.personal").to_owned(),
        SpaceKind::Org => space.display_name.clone(),
    }
}

#[allow(clippy::result_large_err)]
fn session_actor(auth: AuthContext) -> Result<RequestActor, Response> {
    match auth.0 {
        Some(actor) if is_session(&actor) => Ok(actor),
        _ => Err(login_redirect("/settings/profile")),
    }
}

async fn render(
    ctx: &AppCtx,
    actor: &RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    saved: bool,
    error: String,
) -> Response {
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let current = account::default_space_id(ctx, actor.user_id())
        .await
        .ok()
        .flatten();
    let writable = match spaces::writable_private_spaces(ctx, actor).await {
        Ok(spaces) => spaces,
        Err(error) => {
            return super::base::error_page(base, &error, StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let selected = current.clone().or_else(|| {
        writable
            .iter()
            .find(|space| space.ctx.kind == SpaceKind::Org)
            .or_else(|| {
                writable
                    .iter()
                    .find(|space| space.ctx.kind == SpaceKind::Personal)
            })
            .map(|space| space.ctx.id.to_string())
    });
    let spaces = writable
        .iter()
        .map(|space| SpaceOption {
            id: space.ctx.id.to_string(),
            label: label(&base, space),
            checked: selected.as_deref() == Some(space.ctx.id.as_str()),
        })
        .collect();
    let template = ProfilePage {
        base,
        spaces,
        saved,
        error,
    };
    match template.render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => {
            tracing::error!(error = %error, "profile template render failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}

/// `GET /settings/profile`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<ProfileQuery>,
    auth: AuthContext,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect("/settings/profile");
    };
    render(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        query.saved.as_deref() == Some("1"),
        String::new(),
    )
    .await
}

/// `POST /settings/profile`.
pub async fn save(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<ProfileQuery>,
    auth: AuthContext,
    body: Bytes,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect("/settings/profile");
    };
    let form = parse_form(&body);
    let lang = form_value(&form, "lang").or(query.lang.as_deref());
    let Some(default_space) = form_value(&form, "default_space") else {
        let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
        let message = error_message(
            &base,
            &ma3_app::error::AppError::Validation(vec![ma3_core::validate::FieldError::new(
                "default_space",
                "choose a default write space",
            )]),
        );
        return render(&ctx, &actor, &headers, lang, false, message).await;
    };
    match account::set_default_space(&ctx, actor.user_id(), default_space).await {
        Ok(_) => Redirect::to("/settings/profile?saved=1").into_response(),
        Err(error) => {
            let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
            let message = error_message(&base, &error);
            render(&ctx, &actor, &headers, lang, false, message).await
        }
    }
}
