//! Shared page context, session helpers and form parsing.

use askama::Template;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use chrono::{NaiveDate, TimeZone, Utc};
use ma3_app::account;
use ma3_app::actor::{Credential, RequestActor};
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use ma3_app::org::OrgNav;

use crate::middleware::cookies;

use super::i18n::{I18n, Locale};

/// Fields shared by every page (header, footer, CSRF and locale).
#[derive(Debug, Clone)]
pub struct PageBase {
    pub t: I18n,
    pub lang: &'static str,
    pub csrf: String,
    pub display_name: String,
    pub logged_in: bool,
    pub is_admin: bool,
    pub banned: bool,
    pub orgs: Vec<OrgNav>,
    pub contact_email: String,
    pub public_base_url: String,
    /// One-time notice rendered as a banner, if any.
    pub notice: String,
    /// Whether the public Commons space exists on this deployment.
    pub commons_enabled: bool,
}

impl PageBase {
    /// Context for an anonymous page.
    pub fn anonymous(locale: Locale) -> Self {
        Self {
            t: I18n::load(locale),
            lang: locale.code(),
            csrf: String::new(),
            display_name: String::new(),
            logged_in: false,
            is_admin: false,
            banned: false,
            orgs: Vec::new(),
            contact_email: String::new(),
            public_base_url: "http://localhost:8000".to_owned(),
            notice: String::new(),
            commons_enabled: true,
        }
    }

    /// Avatar letter for the signed-in user.
    pub fn initial(&self) -> String {
        self.initial_of(&self.display_name)
    }

    /// First visible character of `name`, upper-cased, for avatar and space icons.
    pub fn initial_of(&self, name: &str) -> String {
        name.trim()
            .chars()
            .next()
            .map(|c| c.to_uppercase().collect())
            .unwrap_or_else(|| "?".to_owned())
    }
}

/// Resolve the active locale: `?lang=`, then `users.locale`, then `Accept-Language`.
pub async fn resolve_locale(
    ctx: &AppCtx,
    headers: &HeaderMap,
    lang: Option<&str>,
    actor: Option<&RequestActor>,
) -> Locale {
    if let Some(locale) = lang.and_then(Locale::parse) {
        return locale;
    }
    if let Some(actor) = actor
        && let Ok(raw) = account::users::current_locale(ctx, actor.user_id()).await
        && let Some(locale) = Locale::parse(&raw)
    {
        return locale;
    }
    Locale::from_accept_language(headers)
}

/// The live session's CSRF token, if a session cookie is present.
pub async fn session_csrf(ctx: &AppCtx, headers: &HeaderMap) -> String {
    let Some(session_id) = cookies::read(headers, account::SESSION_COOKIE_NAME) else {
        return String::new();
    };
    account::sessions::load_session(ctx, &session_id)
        .await
        .ok()
        .flatten()
        .map(|session| session.csrf_token)
        .unwrap_or_default()
}

/// True when the actor authenticated with a browser session.
pub fn is_session(actor: &RequestActor) -> bool {
    matches!(actor.credential, Credential::Session { .. })
}

/// Build the shared page context. Only browser sessions get a CSRF token and
/// a logged-in header; API-key/OAuth callers see the anonymous shell.
pub async fn page_base(
    ctx: &AppCtx,
    headers: &HeaderMap,
    lang: Option<&str>,
    actor: Option<&RequestActor>,
) -> PageBase {
    let locale = resolve_locale(ctx, headers, lang, actor).await;
    let mut base = PageBase::anonymous(locale);
    base.contact_email = ctx.config.contact_email.clone();
    base.public_base_url = ctx
        .config
        .public_base_url
        .as_str()
        .trim_end_matches('/')
        .to_owned();
    base.commons_enabled = ctx.config.commons_enabled;
    let Some(actor) = actor.filter(|actor| is_session(actor)) else {
        return base;
    };
    base.logged_in = true;
    base.is_admin = ctx.config.is_platform_admin(actor.user_id());
    base.banned = actor.actor.banned;
    base.display_name = account::users::current_display_name(ctx, actor.user_id())
        .await
        .unwrap_or_default();
    base.csrf = session_csrf(ctx, headers).await;
    base.orgs = account_orgs(ctx, actor.user_id()).await;
    if let Ok(Some(space_name)) = account::pending_default_space_notice(ctx, actor.user_id()).await
    {
        base.notice = base
            .t
            .format("settings.default_notice", &[("space", &space_name)]);
    }
    base
}

async fn account_orgs(ctx: &AppCtx, user_id: &str) -> Vec<OrgNav> {
    ma3_app::org::nav_orgs(ctx, user_id)
        .await
        .unwrap_or_default()
}

/// Redirect to the login page, preserving the current path.
pub fn login_redirect(path: &str) -> Response {
    let encoded: String = url::form_urlencoded::byte_serialize(path.as_bytes()).collect();
    Redirect::to(&format!("/auth/login?next={encoded}")).into_response()
}

/// Redirect to the login page using the request URI.
pub fn login_redirect_for(uri: &axum::http::Uri) -> Response {
    let path = uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("/");
    login_redirect(path)
}

/// Parse an `application/x-www-form-urlencoded` body, preserving repeats.
pub fn parse_form(body: &[u8]) -> Vec<(String, String)> {
    url::form_urlencoded::parse(body)
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

/// First value for `key`.
pub fn form_value<'a>(form: &'a [(String, String)], key: &str) -> Option<&'a str> {
    form.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

/// Every value for `key`, ignoring empty strings.
pub fn form_values<'a>(form: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    form.iter()
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.is_empty())
        .collect()
}

/// Parse an HTML `date` input into end-of-day UTC.
pub fn parse_expiry(raw: Option<&str>) -> Option<chrono::DateTime<Utc>> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let date = NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()?;
    let datetime = date.and_hms_opt(23, 59, 59)?;
    Some(Utc.from_utc_datetime(&datetime))
}

/// Format a timestamp for display.
pub fn format_time(value: Option<chrono::DateTime<Utc>>, never: &str) -> String {
    value
        .map(|value| value.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| never.to_owned())
}

/// Render an error page (full document) with a localized message.
#[derive(Template)]
#[template(path = "error.html")]
pub struct ErrorPage {
    pub base: PageBase,
    pub title: String,
    pub message: String,
}

/// Full-page error response that never exposes internal details.
pub fn error_page(base: PageBase, error: &AppError, status: StatusCode) -> Response {
    let message = base.t.error(error.code()).to_owned();
    let page = ErrorPage {
        title: base.t.t("app.name").to_owned(),
        base,
        message,
    };
    match page.render() {
        Ok(html) => (status, Html(html)).into_response(),
        Err(_) => (status, "error").into_response(),
    }
}

/// Error message string for an `AppError`.
pub fn error_message(base: &PageBase, error: &AppError) -> String {
    base.t.error(error.code()).to_owned()
}
