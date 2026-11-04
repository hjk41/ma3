//! Locale catalogs and the shared server-rendered portal shell.
use crate::server::{ApiError, AppState};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;

pub const DEFAULT_LOCALE: &str = "zh-CN";
pub const LOCALE_COOKIE: &str = "ma3_locale";
pub const SUPPORTED: &[&str] = &["zh-CN", "en-US"];
const EN_JSON: &str = include_str!("ui/en-US.json");
const ZH_JSON: &str = include_str!("ui/zh-CN.json");
const THEME_CSS: &str = include_str!("ui/theme.css");
const BRAND_SVG: &str = include_str!("ui/brand.svg");

fn catalogs() -> &'static (Value, Value) {
    static CATALOGS: OnceLock<(Value, Value)> = OnceLock::new();
    CATALOGS.get_or_init(|| {
        (
            serde_json::from_str(ZH_JSON).expect("zh-CN catalog"),
            serde_json::from_str(EN_JSON).expect("en-US catalog"),
        )
    })
}

pub fn normalize_locale(value: Option<&str>) -> Option<String> {
    let raw = value?.trim().replace('_', "-");
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if matches!(lower.as_str(), "zh" | "zh-cn" | "zh-hans" | "zh-hans-cn") {
        return Some("zh-CN".to_owned());
    }
    if lower == "en" || lower.starts_with("en-") {
        return Some("en-US".to_owned());
    }
    if SUPPORTED.contains(&raw.as_str()) {
        return Some(raw);
    }
    None
}

pub fn parse_accept_language(value: Option<&str>) -> Option<String> {
    let value = value?;
    let mut candidates: Vec<(f64, String)> = Vec::new();
    for part in value.split(',') {
        let chunk = part.trim();
        if chunk.is_empty() {
            continue;
        }
        let (tag, weight) = match chunk.split_once(";q=") {
            Some((tag, q)) => (tag.trim(), q.trim().parse::<f64>().unwrap_or(0.0)),
            None => (chunk, 1.0),
        };
        if let Some(locale) = normalize_locale(Some(tag)) {
            candidates.push((weight, locale));
        }
    }
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
    candidates.into_iter().next().map(|(_, locale)| locale)
}

pub fn cookies(headers: &HeaderMap) -> HashMap<String, String> {
    crate::auth::cookies(headers)
}

pub fn resolve_locale(headers: &HeaderMap, query: &HashMap<String, String>) -> String {
    if let Some(locale) = normalize_locale(query.get("lang").map(String::as_str)) {
        return locale;
    }
    let jar = cookies(headers);
    if let Some(locale) = normalize_locale(jar.get(LOCALE_COOKIE).map(String::as_str)) {
        return locale;
    }
    if let Some(locale) = parse_accept_language(
        headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|value| value.to_str().ok()),
    ) {
        return locale;
    }
    DEFAULT_LOCALE.to_owned()
}

fn lookup(locale: &str, key: &str) -> Option<Value> {
    let (zh, en) = catalogs();
    let table = if locale == "en-US" { en } else { zh };
    table
        .get(key)
        .cloned()
        .or_else(|| zh.get(key).cloned())
}

pub fn tr(locale: &str, key: &str, params: &[(&str, &str)]) -> String {
    let Some(value) = lookup(locale, key) else {
        return format!("[[{key}]]");
    };
    let mut text = match value {
        Value::String(text) => text,
        Value::Object(map) => map
            .get("other")
            .or_else(|| map.get("one"))
            .and_then(Value::as_str)
            .unwrap_or(key)
            .to_owned(),
        _ => key.to_owned(),
    };
    for (name, value) in params {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

pub fn tr_count(locale: &str, key: &str, count: i64) -> String {
    let Some(value) = lookup(locale, key) else {
        return format!("[[{key}]]");
    };
    let text = match value {
        Value::Object(map) => {
            let branch = if count == 1 && locale == "en-US" { "one" } else { "other" };
            map.get(branch)
                .or_else(|| map.get("other"))
                .or_else(|| map.get("one"))
                .and_then(Value::as_str)
                .unwrap_or(key)
                .to_owned()
        }
        Value::String(text) => text,
        _ => key.to_owned(),
    };
    text.replace("{count}", &count.to_string())
}

pub struct Page<'a> {
    pub title: String,
    pub subtitle: String,
    pub active_nav: &'a str,
    pub body: String,
    pub user_line: String,
    pub is_admin: bool,
    pub show_logout: bool,
    pub show_minimal_header: bool,
    pub show_login: bool,
    pub brand_href: Option<String>,
    pub meta_description: String,
    pub breadcrumb_html: String,
    pub actions_html: String,
    pub status: StatusCode,
    pub instance_id: Option<String>,
    pub service_version: String,
}

impl<'a> Page<'a> {
    pub fn new(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: String::new(),
            active_nav: "",
            body: body.into(),
            user_line: String::new(),
            is_admin: false,
            show_logout: false,
            show_minimal_header: false,
            show_login: true,
            brand_href: None,
            meta_description: String::new(),
            breadcrumb_html: String::new(),
            actions_html: String::new(),
            status: StatusCode::OK,
            instance_id: None,
            service_version: "1.0.0".to_owned(),
        }
    }
    pub fn subtitle(mut self, value: impl Into<String>) -> Self { self.subtitle = value.into(); self }
    pub fn active(mut self, value: &'a str) -> Self { self.active_nav = value; self }
    pub fn user(mut self, line: impl Into<String>, is_admin: bool) -> Self { self.user_line = line.into(); self.is_admin = is_admin; self.show_logout = true; self }
    pub fn minimal(mut self) -> Self { self.show_minimal_header = true; self }
    pub fn brand(mut self, href: impl Into<String>) -> Self { self.brand_href = Some(href.into()); self }
    pub fn description(mut self, value: impl Into<String>) -> Self { self.meta_description = value.into(); self }
    pub fn breadcrumb(mut self, value: impl Into<String>) -> Self { self.breadcrumb_html = value.into(); self }
    pub fn actions(mut self, value: impl Into<String>) -> Self { self.actions_html = value.into(); self }
    pub fn status(mut self, value: StatusCode) -> Self { self.status = value; self }
}

/// Render a page and set/refresh the locale cookie like the legacy `html_response`.
pub fn render(
    state: &AppState,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    page: Page<'_>,
) -> Result<Response, ApiError> {
    let locale = resolve_locale(headers, query);
    let base = base_url(state, headers);
    let status = page.status;
    let mut page = page;
    page.instance_id = state.config.instance_id.clone();
    page.service_version = state.config.service_version.clone();
    let html = render_html(&base, &locale, page);
    let mut response = (status, Html(html)).into_response();
    let should_set = query.contains_key("lang")
        || !cookies(headers).contains_key(LOCALE_COOKIE);
    if should_set {
        let secure = state.config.public_base_url.as_ref().is_some_and(|u| u.scheme() == "https");
        let cookie = format!(
            "{LOCALE_COOKIE}={locale}; Path=/; Max-Age=31536000; SameSite=Lax{}",
            if secure { "; Secure" } else { "" }
        );
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    Ok(response)
}

pub fn base_url(state: &AppState, headers: &HeaderMap) -> String {
    state
        .config
        .public_base_url
        .as_ref()
        .map(|url| url.as_str().trim_end_matches('/').to_owned())
        .or_else(|| {
            headers
                .get(header::HOST)
                .and_then(|host| host.to_str().ok())
                .map(|host| format!("http://{host}"))
        })
        .unwrap_or_else(|| "http://127.0.0.1:8000".to_owned())
}

fn esc(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn escape(value: &str) -> String {
    esc(value)
}

fn locale_switch(_base: &str, locale: &str) -> String {
    let (target, label) = if locale == "en-US" {
        ("zh-CN", tr(locale, "shell.locale.switch_zh", &[]))
    } else {
        ("en-US", tr(locale, "shell.locale.switch_en", &[]))
    };
    format!(
        r#"<a href="?lang={target}" data-locale-switch="{target}" onclick="return ma3SwitchLocale(this)">{}</a>"#,
        esc(&label)
    )
}

fn public_nav_items(base: &str, locale: &str) -> String {
    [
        ("home", tr(locale, "nav.me", &[]), format!("{base}/ui/home/")),
        ("libraries", tr(locale, "nav.libraries", &[]), format!("{base}/ui/libraries/")),
    ]
    .into_iter()
    .map(|(key, label, href)| format!(r#"<a href="{}" class="{}">{}</a>"#, esc(&href), key, esc(&label)))
    .collect()
}

fn nav_items(base: &str, is_admin: bool, locale: &str) -> String {
    let mut items = vec![
        ("me", tr(locale, "nav.me", &[]), format!("{base}/ui/me/"), false),
        ("libraries", tr(locale, "nav.libraries", &[]), format!("{base}/ui/libraries/"), false),
        ("orgs", tr(locale, "nav.orgs", &[]), format!("{base}/ui/orgs/"), false),
        ("records", tr(locale, "nav.records", &[]), format!("{base}/ui/me/writes/"), false),
        ("votes", tr(locale, "nav.votes", &[]), format!("{base}/ui/me/votes/"), false),
        ("keys", tr(locale, "nav.keys", &[]), format!("{base}/ui/keys/"), false),
        ("billing", tr(locale, "nav.billing", &[]), format!("{base}/ui/billing/"), false),
    ];
    if is_admin {
        items.push(("observatory", tr(locale, "nav.observatory", &[]), format!("{base}/ui/observatory/"), true));
    }
    items.into_iter().map(|(key, label, href, muted)| format!(
        r#"<a href="{}" class="{}{}">{}</a>"#,
        esc(&href), key, if muted { " nav-admin" } else { "" }, esc(&label)
    )).collect()
}

fn render_html(base: &str, locale: &str, page: Page<'_>) -> String {
    let authenticated = page.show_logout;
    let nav = if page.show_minimal_header {
        String::new()
    } else if authenticated {
        nav_items(base, page.is_admin, locale)
    } else {
        public_nav_items(base, locale)
    };
    let switcher = locale_switch(base, locale);
    let logout = if page.show_logout {
        format!(r#"<a href="{base}/auth/logout">{}</a>"#, esc(&tr(locale, "common.logout", &[])))
    } else { String::new() };
    let account = if page.show_logout {
        format!(r#"<a href="{base}/auth/account">{}</a>"#, esc(&tr(locale, "common.account", &[])))
    } else { String::new() };
    let login = if !authenticated {
        format!(r#"<a href="{base}/auth/login?next={base}/ui/home/">{}</a>"#, esc(&tr(locale, "landing.hero.cta_primary", &[])))
    } else { String::new() };
    let user_meta = if page.user_line.is_empty() { String::new() } else { format!("<span>{}</span>", esc(&page.user_line)) };
    let meta = if page.show_logout {
        format!("{user_meta}{account}{logout}{switcher}")
    } else if authenticated {
        format!("{user_meta}{switcher}")
    } else {
        format!("{login}{switcher}")
    };
    let subtitle = if page.subtitle.is_empty() { String::new() } else { format!(r#"<p class="page-subtitle">{}</p>"#, esc(&page.subtitle)) };
    let header = if page.show_minimal_header { String::new() } else {
        format!(r#"<div class="page-header"><div><h1 class="page-title">{}</h1>{subtitle}</div><div class="actions">{}</div></div>"#, esc(&page.title), page.actions_html)
    };
    let description = if page.meta_description.is_empty() { String::new() } else {
        format!(r#"<meta name="description" content="{}"/>"#, esc(&page.meta_description))
    };
    let footer_instance = esc(page.instance_id.as_deref().unwrap_or("local"));
    let footer_version = esc(&page.service_version);
    format!(r#"<!DOCTYPE html>
<html lang="{locale}">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1"/>
{description}<title>{} · ma3</title>
<style>{THEME_CSS}</style>
</head>
<body>
<header class="topbar"><div class="topbar-inner"><div class="page-narrow topbar-row">
<a class="brand" href="{}" aria-label="{}">{BRAND_SVG}</a>
<nav class="topnav">{nav}</nav>
<div class="topbar-meta">{meta}</div>
</div></div></header>
<main class="page"><div class="page-narrow">
{}{header}{}
</div>
<footer class="footer"><div class="footer-inner" style="padding:0;">
<a href="{base}/healthz">healthz</a><a href="{base}/mcp/info">MCP</a>
<a href="{base}/client/manifest.json">manifest</a>
<a href="{base}/client/agent-onboarding.md">onboarding</a>
<a href="https://ma3-talk.slack.com">Slack</a>
<span>v{footer_version} · {footer_instance}</span>
</div></footer></main>
<script>function ma3CopyFrom(btn){{var i=btn.previousElementSibling;if(!i)return;i.select&&i.select();try{{document.execCommand('copy')}}catch(e){{}}}}function ma3SwitchLocale(a){{try{{var u=new URL(window.location.href);u.searchParams.set('lang',a.getAttribute('data-locale-switch'));window.location.assign(u.toString());return false}}catch(e){{return true}}}}</script>
</body></html>"#,
        esc(&page.title),
        esc(page.brand_href.as_deref().unwrap_or(&if authenticated { format!("{base}/ui/me/") } else { format!("{base}/ui/home/") })),
        esc(&tr(locale, "shell.brand_aria", &[])),
        page.breadcrumb_html, page.body
    )
}

pub fn render_string(base: &str, locale: &str, page: Page<'_>) -> String {
    render_html(base, locale, page)
}

pub fn stat_cards(items: &[(String, String, Option<String>)]) -> String {
    let cards = items.iter().map(|(label, value, href)| match href {
        Some(href) => format!(
            r#"<a class="card stat-card stat-card-link" href="{}"><div class="stat-value">{}</div><div class="stat-label">{}</div></a>"#,
            esc(href), esc(value), esc(label)
        ),
        None => format!(
            r#"<div class="card stat-card"><div class="stat-value">{}</div><div class="stat-label">{}</div></div>"#,
            esc(value), esc(label)
        ),
    }).collect::<String>();
    format!(r#"<div class="grid stats">{cards}</div>"#)
}

pub fn badge(text: &str, kind: &str) -> String {
    format!(r#"<span class="badge {}">{}</span>"#, esc(kind), esc(text))
}

pub fn table(headers: &[String], rows: &[Vec<String>], empty: &str) -> String {
    if rows.is_empty() {
        return format!(r#"<div class="empty"><div class="empty-icon">—</div><div>{}</div></div>"#, esc(empty));
    }
    let head = headers.iter().map(|h| format!("<th>{h}</th>")).collect::<String>();
    let body = rows.iter().map(|row| {
        format!("<tr>{}</tr>", row.iter().map(|cell| {
            if cell.trim_start().starts_with('<') { format!("<td>{cell}</td>") } else { format!("<td>{}</td>", esc(cell)) }
        }).collect::<String>())
    }).collect::<String>();
    format!(r#"<div class="table-wrap"><table class="data"><thead><tr>{head}</tr></thead><tbody>{body}</tbody></table></div>"#)
}

pub fn setup_banner(state: &AppState, locale: &str) -> String {
    let _ = state;
    let _ = locale;
    String::new()
}

pub fn user_line(display_name: &str, is_admin: bool, locale: &str) -> String {
    if is_admin {
        format!("{display_name} · {}", tr(locale, "portal.orgs.role.admin", &[]))
    } else {
        display_name.to_owned()
    }
}

pub fn breadcrumb(items: &[(String, Option<String>)]) -> String {
    let parts = items
        .iter()
        .map(|(label, href)| match href {
            Some(href) => format!(r#"<a href="{}">{}</a>"#, esc(href), esc(label)),
            None => format!("<span>{}</span>", esc(label)),
        })
        .collect::<Vec<_>>()
        .join(" / ");
    format!(r#"<div class="breadcrumb">{parts}</div>"#)
}

pub fn format_bytes(value: i64) -> String {
    let n = value.max(0) as f64;
    if n >= 1024.0 * 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} TB", n / (1024.0 * 1024.0 * 1024.0 * 1024.0))
    } else if n >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} GB", n / (1024.0 * 1024.0 * 1024.0))
    } else if n >= 1024.0 * 1024.0 {
        format!("{:.1} MB", n / (1024.0 * 1024.0))
    } else if n >= 1024.0 {
        format!("{:.1} KB", n / 1024.0)
    } else {
        format!("{} B", value.max(0))
    }
}

pub fn storage_meter(used_bytes: i64, limit_bytes: Option<i64>, label: &str) -> String {
    let used = used_bytes.max(0);
    let (pct, fill_class) = match limit_bytes {
        Some(limit) if limit > 0 => {
            let pct = (100.0 * used as f64 / limit as f64).round() as i64;
            let pct = pct.clamp(0, 100);
            let class = if pct >= 100 { " full" } else if pct >= 85 { " warn" } else { "" };
            (pct, class)
        }
        _ => (0, ""),
    };
    format!(
        r#"
<div class="storage-meter">
  <div class="storage-meter-track"><div class="storage-meter-fill{fill_class}" style="width:{pct}%;"></div></div>
  <div class="storage-meter-meta">{}</div>
</div>"#,
        esc(label)
    )
}
