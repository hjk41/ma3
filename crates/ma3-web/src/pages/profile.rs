//! `/settings/profile`: identity, language, default space and notification email.

use askama::Template;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use ma3_app::{account, spaces};
use ma3_core::model::SpaceKind;
use serde::Deserialize;

use crate::middleware::AuthContext;

use super::base::{
    PageBase, error_message, form_value, is_session, login_redirect, login_redirect_for, page_base,
    parse_form,
};

#[derive(Debug, Deserialize, Default)]
pub struct ProfileQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub saved: Option<String>,
    #[serde(default)]
    pub verified: Option<String>,
    #[serde(default)]
    pub email_sent: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct VerifyQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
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
    verified: bool,
    email_sent: bool,
    error: String,
    handle: String,
    display_name: String,
    email: String,
    has_email: bool,
    pending_email: String,
    locale: String,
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

#[allow(clippy::too_many_arguments)]
async fn render(
    ctx: &AppCtx,
    actor: &RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    saved: bool,
    verified: bool,
    email_sent: bool,
    error: String,
) -> Response {
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let details = match account::details(ctx, actor.user_id()).await {
        Ok(details) => details,
        Err(error) => {
            return super::base::error_page(base, &error, StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let pending_email = account::pending_email(ctx, actor.user_id())
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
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
    let has_email = details
        .email
        .as_deref()
        .is_some_and(|email| !email.is_empty());
    let template = ProfilePage {
        base,
        spaces,
        saved,
        verified,
        email_sent,
        error,
        handle: details.handle,
        display_name: details.display_name,
        email: details.email.unwrap_or_default(),
        has_email,
        pending_email,
        locale: details.locale,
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
        query.verified.as_deref() == Some("1"),
        query.email_sent.as_deref() == Some("1"),
        String::new(),
    )
    .await
}

fn error_status(error: &AppError) -> StatusCode {
    match error {
        AppError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
        AppError::NotFound => StatusCode::NOT_FOUND,
        AppError::Forbidden => StatusCode::FORBIDDEN,
        _ => StatusCode::BAD_REQUEST,
    }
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

    let mut email_sent = false;
    let mut redirect = false;

    if let Some(display_name) = form_value(&form, "display_name") {
        if let Err(error) = account::set_display_name(&ctx, actor.user_id(), display_name).await {
            return render_error(&ctx, &actor, &headers, lang, error).await;
        }
        redirect = true;
    }
    let mut rate_limited: Option<u64> = None;
    if let Some(handle) = form_value(&form, "handle") {
        match account::set_handle(&ctx, actor.user_id(), handle).await {
            Ok(()) => redirect = true,
            Err(AppError::RateLimited { retry_after_secs }) => {
                rate_limited = Some(retry_after_secs);
            }
            Err(error) => {
                return render_error(&ctx, &actor, &headers, lang, error).await;
            }
        }
    }
    if let Some(locale) = form_value(&form, "locale") {
        if let Err(error) = account::set_locale(&ctx, actor.user_id(), locale).await {
            return render_error(&ctx, &actor, &headers, lang, error).await;
        }
        redirect = true;
    }
    if let Some(default_space) = form_value(&form, "default_space") {
        if let Err(error) = account::set_default_space(&ctx, actor.user_id(), default_space).await {
            return render_error(&ctx, &actor, &headers, lang, error).await;
        }
        redirect = true;
    }
    if let Some(email) = form_value(&form, "email").or_else(|| form_value(&form, "new_email")) {
        if let Err(error) = account::request_verification(&ctx, &actor, email).await {
            return render_error(&ctx, &actor, &headers, lang, error).await;
        }
        email_sent = true;
        redirect = true;
    }

    if let Some(retry_after_secs) = rate_limited {
        let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
        let message = base.t.t("auth.handle_rate_limited");
        let mut response = (
            StatusCode::TOO_MANY_REQUESTS,
            render(&ctx, &actor, &headers, lang, false, false, false, message).await,
        )
            .into_response();
        if let Ok(value) = HeaderValue::from_str(&retry_after_secs.to_string()) {
            response.headers_mut().insert("retry-after", value);
        }
        return response;
    }

    if email_sent {
        return Redirect::to("/settings/profile?email_sent=1").into_response();
    }
    if redirect {
        return Redirect::to("/settings/profile?saved=1").into_response();
    }
    let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
    let message = error_message(
        &base,
        &AppError::Validation(vec![ma3_core::validate::FieldError::new(
            "profile",
            "nothing to update",
        )]),
    );
    render(&ctx, &actor, &headers, lang, false, false, false, message).await
}

async fn render_error(
    ctx: &AppCtx,
    actor: &RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    error: AppError,
) -> Response {
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let message = error_message(&base, &error);
    let status = error_status(&error);
    let mut response = render(ctx, actor, headers, lang, false, false, false, message).await;
    *response.status_mut() = status;
    response
}

/// `GET /settings/email/verify?token=…`.
pub async fn verify_email(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<VerifyQuery>,
    uri: Uri,
    auth: AuthContext,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect_for(&uri);
    };
    let token = query.token.as_deref().unwrap_or_default();
    match account::verify_email(&ctx, &actor, token).await {
        Ok(_) => Redirect::to("/settings/profile?verified=1").into_response(),
        Err(error) => render_error(&ctx, &actor, &headers, query.lang.as_deref(), error).await,
    }
}
