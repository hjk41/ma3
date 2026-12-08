//! Browser login and local accounts.

use crate::pages::render_login;
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ma3_app::account::{self, LoginOutcome};
use ma3_app::context::{AppCtx, Mode};
use rand::RngCore;
use serde::Deserialize;

use crate::middleware::cookies::{self, LoginState};
use crate::middleware::{AuthContext, append_set_cookie};

const LOGIN_STATE_TTL_SECS: i64 = 1800;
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

#[derive(Debug, Deserialize)]
pub struct NextQuery {
    #[serde(default)]
    pub next: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub retry: Option<String>,
}

fn canonical_login_redirect(
    ctx: &AppCtx,
    headers: &HeaderMap,
    query: &NextQuery,
) -> Option<Response> {
    if ctx.config.public_base_url.scheme() != "https" {
        return None;
    }
    let canonical_host = ctx.config.public_base_url.host_str()?;
    let raw_host = headers.get(axum::http::header::HOST)?.to_str().ok()?.trim();
    let req_host = raw_host
        .parse::<axum::http::uri::Authority>()
        .ok()
        .map(|authority| authority.host().to_owned())?;
    if req_host.eq_ignore_ascii_case(canonical_host) {
        return None;
    }

    let mut params = url::form_urlencoded::Serializer::new(String::new());
    if let Some(next) = query.next.as_deref() {
        params.append_pair("next", next);
    }
    if let Some(lang) = query.lang.as_deref() {
        params.append_pair("lang", lang);
    }
    if let Some(retry) = query.retry.as_deref() {
        params.append_pair("retry", retry);
    }
    let qs = params.finish();
    let target = if qs.is_empty() {
        format!("{}/auth/login", base(ctx))
    } else {
        format!("{}/auth/login?{qs}", base(ctx))
    };
    Some(Redirect::to(&target).into_response())
}

/// `GET /auth/login` — redirect to the configured IdP (or the local form).
pub async fn login(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<NextQuery>,
) -> Response {
    if let Some(redirect) = canonical_login_redirect(&ctx, &headers, &query) {
        return redirect;
    }
    let next = cookies::safe_next(query.next.as_deref());
    let Some(idp) = ctx.idp.as_ref() else {
        if ctx.config.mode == Mode::SelfHost {
            return render_login(&ctx, &headers, query.lang.as_deref(), None, &next).await;
        }
        return Redirect::to(&format!("/auth/local?next={}", encode(&next))).into_response();
    };

    let state = if query.retry.as_deref() == Some("1") {
        format!("r.{}", random_token())
    } else {
        random_token()
    };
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
    let verified_state = cookies::read(&headers, cookies::LOGIN_COOKIE_NAME)
        .and_then(|raw| cookies::open(&ctx, &raw))
        .filter(|ls| ls.state == state);
    let Some(login_state) = verified_state else {
        if matches!(
            crate::middleware::resolve_actor(&ctx, &headers, "/auth/callback").await,
            Ok(Some(_))
        ) {
            return redirect_with_cookies("/home", vec![cookies::cleared_login_cookie(&ctx)]);
        }
        if !state.starts_with("r.") {
            return redirect_with_cookies(
                "/auth/login?retry=1",
                vec![cookies::cleared_login_cookie(&ctx)],
            );
        }
        return (
            StatusCode::BAD_REQUEST,
            "login state cookie is missing or expired; please enable cookies for ma3.io and sign in from /auth/login",
        )
            .into_response();
    };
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

    let target = login_state.next;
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
    set_session(&next, &ctx, &session.session_id)
}

/// `POST /auth/logout` — revoke the session and clear the cookie.
pub async fn logout(State(ctx): State<AppCtx>, headers: HeaderMap, _auth: AuthContext) -> Response {
    if let Some(session_id) = cookies::read(&headers, account::SESSION_COOKIE_NAME) {
        let _ = account::sessions::revoke_session(&ctx, &session_id).await;
    }
    redirect_with_cookies("/", vec![cookies::cleared_session_cookie(&ctx)])
}
