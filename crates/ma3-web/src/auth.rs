//! Browser login, local accounts and handle setup.

use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ma3_app::account::{self, LoginOutcome};
use ma3_app::actor::Credential;
use ma3_app::context::{AppCtx, Mode};
use ma3_app::error::AppError;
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

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title}</title></head><body><main>{body}</main></body></html>"
    )
}

fn login_form(next: &str, error: Option<&str>) -> String {
    let error = error
        .map(|message| {
            format!(
                "<p role=\"alert\" style=\"color:#b00020\">{}</p>",
                escape(message)
            )
        })
        .unwrap_or_default();
    page(
        "Sign in",
        &format!(
            "<h1>Sign in</h1>{error}\
             <form method=\"post\" action=\"/auth/local\">\
             <input type=\"hidden\" name=\"next\" value=\"{}\">\
             <p><label>Username<br><input name=\"username\" autocomplete=\"username\" required></label></p>\
             <p><label>Password<br><input name=\"password\" type=\"password\" autocomplete=\"current-password\" required></label></p>\
             <p><button type=\"submit\">Sign in</button></p>\
             </form>",
            escape(next)
        ),
    )
}

fn handle_form_page(handle: &str, next: &str, csrf: &str, message: Option<&str>) -> String {
    let message = message
        .map(|text| format!("<p role=\"alert\">{}</p>", escape(text)))
        .unwrap_or_default();
    page(
        "Choose a handle",
        &format!(
            "<h1>Choose a handle</h1>{message}\
             <p>Your handle is your public name in Commons.</p>\
             <form method=\"post\" action=\"/settings/handle\">\
             <input type=\"hidden\" name=\"_csrf\" value=\"{csrf}\">\
             <input type=\"hidden\" name=\"next\" value=\"{next}\">\
             <p><input name=\"handle\" value=\"{handle}\" required pattern=\"[a-z0-9][a-z0-9_-]{{1,38}}\"></p>\
             <p><button type=\"submit\">Save</button></p></form>",
            csrf = escape(csrf),
            next = escape(next),
            handle = escape(handle)
        ),
    )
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
}

/// `GET /auth/login` — redirect to the configured IdP (or the local form).
pub async fn login(State(ctx): State<AppCtx>, Query(query): Query<NextQuery>) -> Response {
    let next = cookies::safe_next(query.next.as_deref());
    let Some(idp) = ctx.idp.as_ref() else {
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
pub async fn local_form(State(ctx): State<AppCtx>, Query(query): Query<NextQuery>) -> Response {
    if ctx.config.mode != Mode::SelfHost {
        return (StatusCode::NOT_FOUND, "local login is disabled").into_response();
    }
    let next = cookies::safe_next(query.next.as_deref());
    Html(login_form(&next, None)).into_response()
}

#[derive(Debug, Deserialize)]
pub struct LocalForm {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub next: Option<String>,
}

/// `POST /auth/local` — verify credentials and create a session.
pub async fn local_submit(State(ctx): State<AppCtx>, Form(form): Form<LocalForm>) -> Response {
    if ctx.config.mode != Mode::SelfHost {
        return (StatusCode::NOT_FOUND, "local login is disabled").into_response();
    }
    let next = cookies::safe_next(form.next.as_deref());
    let outcome = match account::verify_local_login(&ctx, &form.username, &form.password).await {
        Ok(Some(outcome)) => outcome,
        Ok(None) => {
            return (
                StatusCode::UNAUTHORIZED,
                Html(login_form(&next, Some("invalid username or password"))),
            )
                .into_response();
        }
        Err(error) => {
            tracing::error!(error = %error, "local login failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Html(login_form(&next, Some("login is temporarily unavailable"))),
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
    let Some(session_id) = cookies::read(&headers, account::SESSION_COOKIE_NAME) else {
        return Redirect::to("/auth/login?next=%2Fsettings%2Fhandle").into_response();
    };
    let Ok(Some(session)) = account::sessions::load_session(&ctx, &session_id).await else {
        return Redirect::to("/auth/login?next=%2Fsettings%2Fhandle").into_response();
    };
    let next = cookies::safe_next(query.next.as_deref());
    let handle = account::users::current_handle(&ctx, actor.user_id())
        .await
        .unwrap_or_default();
    Html(handle_form_page(&handle, &next, &session.csrf_token, None)).into_response()
}

#[derive(Debug, Deserialize)]
pub struct HandleForm {
    pub handle: String,
    #[serde(default)]
    pub next: Option<String>,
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
    let session = match cookies::read(&headers, account::SESSION_COOKIE_NAME) {
        Some(session_id) => account::sessions::load_session(&ctx, &session_id)
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let csrf = session
        .map(|session| session.csrf_token)
        .unwrap_or_default();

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
                Html(handle_form_page(
                    &form.handle,
                    &next,
                    &csrf,
                    Some(&format!(
                        "handle can only be changed once every 30 days; retry in {retry_after_secs}s"
                    )),
                )),
            )
                .into_response();
            if let Ok(value) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                response.headers_mut().insert("retry-after", value);
            }
            response
        }
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Html(handle_form_page(
                &form.handle,
                &next,
                &csrf,
                Some(&error.to_string()),
            )),
        )
            .into_response(),
    }
}
