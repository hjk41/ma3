//! Browser login, local accounts and handle setup.

use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ma3_app::account::{self, LoginOutcome};
use ma3_app::actor::Credential;
use ma3_app::context::{AppCtx, Mode};
use ma3_app::error::AppError;

use crate::pages::{render_handle, render_login};
use rand::RngCore;
use serde::Deserialize;

use crate::middleware::cookies::{self, LoginState};
use crate::middleware::{AuthContext, append_set_cookie};

const LOGIN_STATE_TTL_SECS: i64 = 600;
const SESSION_COOKIE_MAX_AGE: i64 = 30 * 24 * 60 * 60;

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn base(ctx: &AppCtx) -> String {
    ctx.config
        .public_base_url
        .as_str()
        .trim_end_matches('/')
        .to_owned()
}

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn redirect_with_cookies(target: &str, cookies: Vec<HeaderValue>) -> Response {
    let mut response = Redirect::to(target).into_response();
    for cookie in cookies {
        append_set_cookie(&mut response, cookie);
    }
    response
}

fn set_session(response_target: &str, ctx: &AppCtx, session_id: &str) -> Response {
    redirect_with_cookies(
        response_target,
        vec![cookies::session_cookie(
            ctx,
            session_id,
            SESSION_COOKIE_MAX_AGE,
        )],
    )
}

fn authenticated_session(actor: &ma3_app::actor::RequestActor) -> bool {
    matches!(actor.credential, Credential::Session { .. })
}

#[derive(Debug, Deserialize)]
pub struct NextQuery {
    #[serde(default)]
    pub next: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub updated: Option<String>,
}

/// `GET /auth/login` — redirect to the configured IdP (or the local form).
pub async fn login(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<NextQuery>,
) -> Response {
    let next = cookies::safe_next(query.next.as_deref());
    let Some(idp) = ctx.idp.as_ref() else {
        if ctx.config.mode == Mode::SelfHost {
            return render_login(&ctx, &headers, query.lang.as_deref(), None, &next).await;
        }
        return Redirect::to(&format!("/auth/local?next={}", encode(&next))).into_response();
    };

    let state = random_token();
    let verifier = random_token();
    let nonce = random_token();
    let challenge = account::oauth::s256_challenge(&verifier);
    let redirect_uri = format!("{}/auth/callback", base(&ctx));

    let authorize = match idp
        .authorize_url_with_nonce(&redirect_uri, &state, &challenge, &nonce)
        .await
    {
        Ok(url) => url,
        Err(error) => {
            tracing::error!(error = %error, "failed to build OIDC authorize URL");
            return (StatusCode::BAD_GATEWAY, "login provider unavailable").into_response();
        }
    };

    let login_state = LoginState {
        state,
        code_verifier: verifier,
        nonce,
        next,
        expires_at: ctx.clock.now().timestamp() + LOGIN_STATE_TTL_SECS,
    };
    let Some(sealed) = cookies::seal(&ctx, &login_state) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "session signing unavailable",
        )
            .into_response();
    };

    redirect_with_cookies(
        authorize.as_str(),
        vec![cookies::login_cookie(&ctx, &sealed, LOGIN_STATE_TTL_SECS)],
    )
}

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
}

/// `GET /auth/callback` — exchange the code and create the browser session.
pub async fn callback(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> Response {
    if let Some(error) = query.error {
        let description = query.error_description.unwrap_or_default();
        return (
            StatusCode::BAD_REQUEST,
            format!("login failed: {error} {description}"),
        )
            .into_response();
    }
    let (Some(code), Some(state)) = (query.code, query.state) else {
        return (StatusCode::BAD_REQUEST, "missing code or state").into_response();
    };
    let Some(raw) = cookies::read(&headers, cookies::LOGIN_COOKIE_NAME) else {
        return (StatusCode::BAD_REQUEST, "login state cookie is missing").into_response();
    };
    let Some(login_state) = cookies::open(&ctx, &raw) else {
        return (StatusCode::BAD_REQUEST, "login state cookie is invalid").into_response();
    };
    if login_state.state != state {
        return (StatusCode::BAD_REQUEST, "login state mismatch").into_response();
    }
    let Some(idp) = ctx.idp.as_ref() else {
        return (StatusCode::BAD_REQUEST, "login provider is not configured").into_response();
    };
    let redirect_uri = format!("{}/auth/callback", base(&ctx));
    let identity = match idp
        .exchange_code_with_nonce(
            &code,
            &login_state.code_verifier,
            &redirect_uri,
            &login_state.nonce,
        )
        .await
    {
        Ok(identity) => identity,
        Err(error) => {
            tracing::warn!(error = %error, "OIDC code exchange failed");
            return (StatusCode::BAD_GATEWAY, "login provider rejected the code").into_response();
        }
    };

    let outcome: LoginOutcome = match account::login_or_signup(&ctx, identity).await {
        Ok(outcome) => outcome,
        Err(error) => {
            tracing::error!(error = %error, "login_or_signup failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "could not sign in").into_response();
        }
    };
    let session = match account::create_session(&ctx, &outcome.user.id).await {
        Ok(session) => session,
        Err(error) => {
            tracing::error!(error = %error, "session creation failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not create session",
            )
                .into_response();
        }
    };

    let target = if outcome.needs_handle {
        format!("/settings/handle?next={}", encode(&login_state.next))
    } else {
        login_state.next
    };
    redirect_with_cookies(
        &target,
        vec![
            cookies::session_cookie(&ctx, &session.session_id, SESSION_COOKIE_MAX_AGE),
            cookies::cleared_login_cookie(&ctx),
        ],
    )
}

/// `GET /auth/local` — minimal self-host login form.
pub async fn local_form(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<NextQuery>,
) -> Response {
    if ctx.config.mode != Mode::SelfHost {
        return (StatusCode::NOT_FOUND, "local login is disabled").into_response();
    }
    let next = cookies::safe_next(query.next.as_deref());
    render_login(&ctx, &headers, query.lang.as_deref(), None, &next).await
}

#[derive(Debug, Deserialize)]
pub struct LocalForm {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub next: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
}

/// `POST /auth/local` — verify credentials and create a session.
pub async fn local_submit(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Form(form): Form<LocalForm>,
) -> Response {
    if ctx.config.mode != Mode::SelfHost {
        return (StatusCode::NOT_FOUND, "local login is disabled").into_response();
    }
    let next = cookies::safe_next(form.next.as_deref());
    let outcome = match account::verify_local_login(&ctx, &form.username, &form.password).await {
        Ok(Some(outcome)) => outcome,
        Ok(None) => {
            return (
                StatusCode::UNAUTHORIZED,
                render_login(
                    &ctx,
                    &headers,
                    form.lang.as_deref(),
                    Some("auth.invalid_credentials"),
                    &next,
                )
                .await,
            )
                .into_response();
        }
        Err(error) => {
            tracing::error!(error = %error, "local login failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                render_login(
                    &ctx,
                    &headers,
                    form.lang.as_deref(),
                    Some("auth.unavailable"),
                    &next,
                )
                .await,
            )
                .into_response();
        }
    };
    let session = match account::create_session(&ctx, &outcome.user.id).await {
        Ok(session) => session,
        Err(error) => {
            tracing::error!(error = %error, "session creation failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not create session",
            )
                .into_response();
        }
    };
    let target = if outcome.needs_handle {
        format!("/settings/handle?next={}", encode(&next))
    } else {
        next
    };
    set_session(&target, &ctx, &session.session_id)
}

/// `POST /auth/logout` — revoke the session and clear the cookie.
pub async fn logout(State(ctx): State<AppCtx>, headers: HeaderMap, _auth: AuthContext) -> Response {
    if let Some(session_id) = cookies::read(&headers, account::SESSION_COOKIE_NAME) {
        let _ = account::sessions::revoke_session(&ctx, &session_id).await;
    }
    redirect_with_cookies("/", vec![cookies::cleared_session_cookie(&ctx)])
}

/// `GET /settings/handle` — minimal handle form.
pub async fn handle_form(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<NextQuery>,
    auth: AuthContext,
) -> Response {
    let Some(actor) = auth.0 else {
        let next = format!("/settings/handle?next={}", encode("/"));
        return Redirect::to(&format!("/auth/login?next={}", encode(&next))).into_response();
    };
    if !authenticated_session(&actor) {
        return (StatusCode::FORBIDDEN, "open this page in a browser session").into_response();
    }
    let next = cookies::safe_next(query.next.as_deref());
    let handle = account::users::current_handle(&ctx, actor.user_id())
        .await
        .unwrap_or_default();
    let temporary = handle.starts_with("u-");
    let updated = query.updated.as_deref() == Some("1");
    render_handle(
        &ctx,
        &headers,
        query.lang.as_deref(),
        &actor,
        &handle,
        &next,
        temporary,
        updated,
        None,
    )
    .await
}

#[derive(Debug, Deserialize)]
pub struct HandleForm {
    pub handle: String,
    #[serde(default)]
    pub next: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default, rename = "_csrf")]
    pub csrf: String,
}

/// `POST /settings/handle` — validate, rate-limit and save a handle.
pub async fn handle_submit(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<HandleForm>,
) -> Response {
    let Some(actor) = auth.0 else {
        return Redirect::to("/auth/login?next=%2Fsettings%2Fhandle").into_response();
    };
    if !authenticated_session(&actor) {
        return (StatusCode::FORBIDDEN, "open this page in a browser session").into_response();
    }
    let next = cookies::safe_next(form.next.as_deref());
    let current = account::users::current_handle(&ctx, actor.user_id())
        .await
        .unwrap_or_default();
    let temporary = current.starts_with("u-");

    match account::set_handle(&ctx, actor.user_id(), &form.handle).await {
        Ok(()) => {
            let target = if next == "/" {
                "/settings/handle?updated=1".to_owned()
            } else {
                next
            };
            Redirect::to(&target).into_response()
        }
        Err(AppError::RateLimited { retry_after_secs }) => {
            let mut response = (
                StatusCode::TOO_MANY_REQUESTS,
                render_handle(
                    &ctx,
                    &headers,
                    form.lang.as_deref(),
                    &actor,
                    &form.handle,
                    &next,
                    temporary,
                    false,
                    Some("auth.handle_rate_limited"),
                )
                .await,
            )
                .into_response();
            if let Ok(value) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                response.headers_mut().insert("retry-after", value);
            }
            response
        }
        Err(error) => {
            let key = format!("error.{}", error.code());
            (
                StatusCode::BAD_REQUEST,
                render_handle(
                    &ctx,
                    &headers,
                    form.lang.as_deref(),
                    &actor,
                    &form.handle,
                    &next,
                    temporary,
                    false,
                    Some(&key),
                )
                .await,
            )
                .into_response()
        }
    }
}
