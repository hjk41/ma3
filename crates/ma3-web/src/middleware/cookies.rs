//! Cookie parsing, `Set-Cookie` headers and the signed login-state cookie.

use axum::http::HeaderMap;
use axum::http::header::HeaderValue;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use ma3_app::context::AppCtx;

/// Name of the signed cookie holding OAuth login state.
pub const LOGIN_COOKIE_NAME: &str = "ma3_login";

/// Read one cookie value from the request headers.
pub fn read(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookies = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|pair| {
        let pair = pair.trim();
        let (key, value) = pair.split_once('=')?;
        (key == name && !value.is_empty()).then(|| value.to_owned())
    })
}

fn secure(ctx: &AppCtx) -> bool {
    ctx.config.public_base_url.scheme() == "https"
}

/// Build a session cookie header value.
pub fn session_cookie(ctx: &AppCtx, session_id: &str, max_age_secs: i64) -> HeaderValue {
    let secure = if secure(ctx) { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "ma3_session={session_id}; HttpOnly{secure}; SameSite=Lax; Path=/; Max-Age={max_age_secs}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("ma3_session=; Max-Age=0; Path=/"))
}

/// A cookie header that clears the session.
pub fn cleared_session_cookie(ctx: &AppCtx) -> HeaderValue {
    session_cookie(ctx, "", 0)
}

/// Login-state payload sealed with HMAC-SHA256.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginState {
    pub state: String,
    pub code_verifier: String,
    pub nonce: String,
    pub next: String,
    pub expires_at: i64,
}

fn sign(key: &[u8; 32], payload: &str) -> Option<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    mac.update(payload.as_bytes());
    Some(hex::encode(mac.finalize().into_bytes()))
}

/// Seal the login state into `payload.signature`.
pub fn seal(ctx: &AppCtx, state: &LoginState) -> Option<String> {
    let key = ctx.config.secret_key.as_ref()?;
    let json = serde_json::to_vec(state).ok()?;
    let payload = URL_SAFE_NO_PAD.encode(json);
    let signature = sign(key, &payload)?;
    Some(format!("{payload}.{signature}"))
}

/// Verify and decode a sealed login state.
pub fn open(ctx: &AppCtx, value: &str) -> Option<LoginState> {
    let key = ctx.config.secret_key.as_ref()?;
    let (payload, signature) = value.rsplit_once('.')?;
    let expected = sign(key, payload)?;
    if !constant_time_eq(expected.as_bytes(), signature.as_bytes()) {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let state: LoginState = serde_json::from_slice(&bytes).ok()?;
    if state.expires_at <= ctx.clock.now().timestamp() {
        return None;
    }
    Some(state)
}

/// Build the login-state cookie header.
pub fn login_cookie(ctx: &AppCtx, value: &str, max_age_secs: i64) -> HeaderValue {
    let secure = if secure(ctx) { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{LOGIN_COOKIE_NAME}={value}; HttpOnly{secure}; SameSite=Lax; Path=/; Max-Age={max_age_secs}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("ma3_login=; Max-Age=0; Path=/"))
}

/// A cookie header that clears the login state.
pub fn cleared_login_cookie(ctx: &AppCtx) -> HeaderValue {
    login_cookie(ctx, "", 0)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Restrict post-login redirects to same-origin relative paths.
pub fn safe_next(raw: Option<&str>) -> String {
    match raw.map(str::trim) {
        Some(path)
            if path.starts_with('/')
                && !path.starts_with("//")
                && !path.contains('\\')
                && !path.contains('\n') =>
        {
            path.to_owned()
        }
        _ => "/".to_owned(),
    }
}
