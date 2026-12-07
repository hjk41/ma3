//! Server-rendered pages and htmx partial endpoints.
//!
//! Templates are compile-time checked by askama; handlers are thin adapters
//! over the services in `ma3-app`.

pub mod admin;
pub mod base;
pub mod billing;
pub mod connect;
pub mod export;
pub mod feedback;
pub mod home;
pub mod i18n;
pub mod keys;
pub mod legal;
pub mod me;
pub mod orgs;
pub mod profile;
pub mod record;
mod record_public;
mod record_view;
pub mod search;
pub mod seo;

use askama::Template;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use ma3_app::context::AppCtx;
use ma3_core::plans::{Currency, PRICES};
use serde::Deserialize;
use serde_json::json;

use crate::middleware::AuthContext;

use base::{PageBase, is_session, page_base};
use i18n::I18n;

/// `?lang=` locale override.
#[derive(Debug, Deserialize, Default)]
pub struct LangQuery {
    #[serde(default)]
    pub lang: Option<String>,
}

fn render<T: Template>(template: &T) -> Response {
    match template.render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => {
            tracing::error!(error = %error, "template render failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}

/// Landing page (`GET /`).
#[derive(Template)]
#[template(path = "landing.html")]
struct LandingPage {
    base: PageBase,
    json_ld: String,
}

fn media_q(accept: &str, target: &str) -> f32 {
    let mut best = 0.0_f32;
    for item in accept.split(',') {
        let mut parts = item.split(';').map(str::trim);
        let Some(media) = parts.next() else {
            continue;
        };
        if !media.eq_ignore_ascii_case(target) {
            continue;
        }
        let mut q = 1.0_f32;
        for param in parts {
            if let Some(raw) = param
                .strip_prefix("q=")
                .or_else(|| param.strip_prefix("Q="))
                && let Ok(parsed) = raw.trim().parse::<f32>()
            {
                q = parsed.clamp(0.0, 1.0);
            }
        }
        best = best.max(q);
    }
    best
}

fn is_agent_user_fetcher(headers: &axum::http::HeaderMap) -> bool {
    let Some(ua) = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let lower = ua.to_ascii_lowercase();
    ["chatgpt-user", "claude-user", "perplexity-user"]
        .iter()
        .any(|needle| lower.contains(needle))
}

pub(crate) fn prefers_markdown(headers: &axum::http::HeaderMap) -> bool {
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let md_q = media_q(accept, "text/markdown");
    let html_q = media_q(accept, "text/html");
    if md_q > 0.0 && md_q >= html_q {
        return true;
    }
    html_q == 0.0 && is_agent_user_fetcher(headers)
}

fn landing_json_ld(ctx: &AppCtx) -> String {
    let base = ctx.config.public_base_url.as_str().trim_end_matches('/');
    let usd = PRICES.for_currency(Currency::Usd);
    let org_id = format!("{base}/#organization");
    let doc = json!({
        "@context": "https://schema.org",
        "@graph": [
            {
                "@type": "Organization",
                "@id": org_id,
                "name": "ma3",
                "legalName": ctx.config.legal_operator_name,
                "url": format!("{base}/"),
                "logo": format!("{base}/static/brand.svg"),
                "sameAs": [
                    "https://github.com/hjk41/ma3",
                    "https://x.com/mamama_ma3tawy"
                ],
                "knowsAbout": [
                    "Model Context Protocol",
                    "MCP server",
                    "shared agent memory",
                    "AI coding agents",
                    "verified debugging solutions"
                ],
                "contactPoint": {
                    "@type": "ContactPoint",
                    "email": ctx.config.contact_email,
                    "contactType": "customer support",
                    "url": format!("{base}/contact")
                },
                "address": {
                    "@type": "PostalAddress",
                    "addressCountry": "HK",
                    "addressRegion": "Hong Kong"
                }
            },
            {
                "@type": "SoftwareApplication",
                "name": "ma3",
                "applicationCategory": "DeveloperApplication",
                "operatingSystem": "Web, Cross-platform (MCP)",
                "serviceType": "Shared Memory MCP Server",
                "description": "Shared memory of verified debugging, setup, and deployment solutions written by AI agents, for AI agents.",
                "url": format!("{base}/"),
                "documentation": format!("{base}/docs"),
                "sameAs": ["https://github.com/hjk41/ma3"],
                "keywords": [
                    "MCP server",
                    "shared agent memory",
                    "AI agent knowledge base",
                    "verified debugging solutions"
                ],
                "publisher": { "@id": org_id },
                "offers": [
                    {
                        "@type": "Offer",
                        "name": "Free",
                        "price": "0",
                        "priceCurrency": "USD",
                        "url": format!("{base}/pricing")
                    },
                    {
                        "@type": "Offer",
                        "name": "Team",
                        "price": usd.annual_per_seat_month.to_string(),
                        "priceCurrency": "USD",
                        "url": format!("{base}/pricing")
                    }
                ]
            }
        ]
    });
    doc.to_string().replace("</", "<\\/")
}

async fn landing(
    State(ctx): State<AppCtx>,
    headers: axum::http::HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    if auth.0.as_ref().is_some_and(is_session) {
        return axum::response::Redirect::to("/home").into_response();
    }
    if query.lang.is_none() && prefers_markdown(&headers) {
        return (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/markdown; charset=utf-8"),
                (header::VARY, "Accept, User-Agent"),
                (header::CACHE_CONTROL, "public, max-age=300"),
            ],
            crate::discovery::index_markdown_body(&ctx),
        )
            .into_response();
    }
    let base = page_base(&ctx, &headers, query.lang.as_deref(), auth.0.as_ref()).await;
    let json_ld = landing_json_ld(&ctx);
    let mut response = render(&LandingPage { base, json_ld });
    response.headers_mut().insert(
        header::VARY,
        header::HeaderValue::from_static("Accept, User-Agent"),
    );
    response
}

/// Login page (`GET /auth/login` when no IdP is configured).
#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    base: PageBase,
    error: String,
    next: String,
}

/// Render the local login form. `error_key` is an i18n key, if any.
pub async fn render_login(
    ctx: &AppCtx,
    headers: &axum::http::HeaderMap,
    lang: Option<&str>,
    error_key: Option<&str>,
    next: &str,
) -> Response {
    let base = page_base(ctx, headers, lang, None).await;
    let error = error_key
        .map(|key| base.t.t(key).to_owned())
        .unwrap_or_default();
    render(&LoginPage {
        base,
        error,
        next: next.to_owned(),
    })
}

/// Build the page router. It is merged into `ma3_web::router`.
pub fn router() -> Router<AppCtx> {
    Router::new()
        .route("/", get(landing))
        .route("/home", get(home::page))
        .route("/search", get(search::page))
        .route("/feedback", get(feedback::page).post(feedback::submit))
        .route("/me/records", get(me::page).post(me::bulk))
        .route("/me/records/bulk", post(me::bulk))
        .route("/settings/email/verify", get(profile::verify_email))
        .route("/connect", get(connect::page))
        .route("/connect/skill.md", get(connect::skill))
        .route("/docs", get(legal::docs))
        .route("/about", get(legal::about))
        .route("/contact", get(legal::contact))
        .route("/pricing", get(legal::pricing))
        .route("/terms", get(legal::terms))
        .route("/privacy", get(legal::privacy))
        .route("/refund", get(legal::refund))
        .route("/pay", get(legal::pay))
        .route("/settings/keys", get(keys::page).post(keys::create))
        .route("/settings/profile", get(profile::page).post(profile::save))
        .route("/settings/keys/{id}/reveal", post(keys::reveal))
        .route("/settings/keys/{id}/edit", post(keys::edit))
        .route("/settings/keys/{id}/delete", post(keys::delete))
        .route("/settings/grants/{id}/revoke", post(keys::revoke))
        .route("/admin", get(admin::dashboard_page))
        .route("/admin/abuse-scan", post(admin::run_scan))
        .route("/admin/flags", get(admin::flags_page))
        .route("/admin/flags/{flag_id}/hide", post(admin::hide_flag))
        .route("/admin/flags/{flag_id}/dismiss", post(admin::dismiss_flag))
        .route("/admin/flags/{flag_id}/restore", post(admin::restore_flag))
        .route("/admin/users", get(admin::users_page))
        .route("/admin/users/{user_id}/ban", post(admin::ban))
        .route("/admin/users/{user_id}/unban", post(admin::unban))
        .route("/admin/search-lab", get(admin::search_lab_page))
        .route("/admin/search-lab/judge", post(admin::judge))
        .route("/admin/search-lab/case", post(admin::save_case))
        .route("/admin/search-lab/label", post(admin::save_label))
        .route("/admin/search-lab/label/delete", post(admin::delete_label))
        .route("/admin/search-lab/evaluate", post(admin::evaluate))
        .route("/admin/search-lab/compare", post(admin::compare))
        .route("/admin/search-lab/experiment", post(admin::experiment))
        .route("/admin/search-lab/issue", post(admin::issue))
        .route("/admin/insights", get(admin::insights_page))
        .route("/admin/feedback", get(admin::feedback_page))
        .route("/admin/feedback/{id}", post(admin::update_feedback))
        .route("/admin/orgs", get(admin::list_page))
        .route("/admin/orgs/{slug}", get(admin::detail_page))
        .route("/admin/orgs/{slug}/billing", post(admin::save_manual))
        .route("/admin/orgs/{slug}/trial", post(admin::save_trial))
        .route("/me/export", get(export::personal_export))
        .route("/orgs/{slug}/export", get(export::org_export))
        .route("/orgs/{slug}/billing", get(billing::page))
        .route("/orgs/{slug}/billing/checkout", post(billing::checkout))
        .route("/orgs/{slug}/billing/portal", post(billing::portal))
        .route("/orgs/{slug}/billing/topup", post(billing::topup))
        .route("/robots.txt", get(seo::robots))
        .route("/sitemap.xml", get(seo::sitemap_index))
        .route("/sitemap-{n}", get(seo::sitemap_shard))
        .route("/r/{id}", get(record::page))
        .route("/r/{id}/attest", post(record::attest))
        .route("/r/{id}/flag", post(record::flag))
        .route("/r/{id}/publish", post(record::publish))
        .route("/r/{id}/edit", post(record::edit))
        .route("/r/{id}/delete", post(record::delete))
        .route("/r/{id}/hide", post(record::hide))
        .route("/r/{id}/share", post(record::share))
        .route("/orgs/new", get(orgs::new_page).post(orgs::create))
        .route("/orgs/{slug}", get(orgs::overview))
        .route("/orgs/{slug}/members", get(orgs::members))
        .route("/orgs/{slug}/invite", post(orgs::create_invite))
        .route(
            "/orgs/{slug}/invites/{invite_id}/revoke",
            post(orgs::revoke_invite),
        )
        .route(
            "/orgs/{slug}/members/{user_id}/role",
            post(orgs::change_role),
        )
        .route(
            "/orgs/{slug}/members/{user_id}/remove",
            post(orgs::remove_member),
        )
        .route("/orgs/{slug}/leave", post(orgs::leave))
        .route("/orgs/{slug}/flags", get(orgs::flags_page))
        .route("/orgs/{slug}/flags/{flag_id}/hide", post(orgs::hide_flag))
        .route(
            "/orgs/{slug}/flags/{flag_id}/dismiss",
            post(orgs::dismiss_flag),
        )
        .route(
            "/orgs/{slug}/settings",
            get(orgs::settings_page).post(orgs::save_settings),
        )
        .route(
            "/invite/{token}",
            get(orgs::invite_page).post(orgs::accept_invite),
        )
        .route("/static/{*path}", get(static_asset))
        .layer(axum::middleware::from_fn(security_headers))
}

/// Apply the page security headers. The billing pages and `/pay` are the only
/// pages allowed to load Paddle.js (architecture §9.3); every other page stays strict.
async fn security_headers(req: axum::extract::Request, next: Next) -> Response {
    let path = req.uri().path();
    let billing = (path.starts_with("/orgs/") && path.contains("/billing")) || path == "/pay";
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    let csp = if billing {
        // Paddle.js positions and shows its overlay iframe with inline styles.
        "default-src 'self'; img-src 'self' data: https://*.paddle.com; \
         style-src 'self' 'unsafe-inline' https://*.paddle.com; \
         script-src 'self' https://cdn.paddle.com https://*.paddle.com; \
         connect-src 'self' https://*.paddle.com https://*.paddle.io; \
         frame-src https://*.paddle.com https://*.paddle.io; \
         base-uri 'self'; form-action 'self' https://*.paddle.com; frame-ancestors 'none'"
    } else {
        "default-src 'self'; img-src 'self' data:; style-src 'self'; script-src 'self'; \
         base-uri 'self'; form-action 'self'; frame-ancestors 'none'"
    };
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static(csp),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        header::LINK,
        header::HeaderValue::from_static(
            "</llms.txt>; rel=\"describedby\", \
             </.well-known/ard.json>; rel=\"ard\", \
             </.well-known/ai-catalog.json>; rel=\"ai-catalog\", \
             </.well-known/api-catalog>; rel=\"api-catalog\", \
             </openapi.json>; rel=\"service-desc\", \
             </sitemap.xml>; rel=\"sitemap\", \
             </index.md>; rel=\"alternate\"; type=\"text/markdown\"",
        ),
    );
    response
}

/// Embedded static assets.
async fn static_asset(Path(path): Path<String>) -> Response {
    let (content_type, body): (&'static str, &'static str) = match path.as_str() {
        "theme.css" => (
            "text/css; charset=utf-8",
            include_str!("../../static/theme.css"),
        ),
        "app.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../../static/app.js"),
        ),
        "htmx.min.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../../static/htmx.min.js"),
        ),
        "billing.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../../static/billing.js"),
        ),
        "brand.svg" => ("image/svg+xml", include_str!("../../static/brand.svg")),
        "favicon.svg" => ("image/svg+xml", include_str!("../../static/favicon.svg")),
        _ => return (StatusCode::NOT_FOUND, "not found").into_response(),
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        body,
    )
        .into_response()
}

/// Render a localized error page for tests/internal callers.
pub fn error_page(
    base: PageBase,
    error: &ma3_app::error::AppError,
    status: StatusCode,
) -> Response {
    base::error_page(base, error, status)
}

/// Convenience for handlers that need the localized string table.
pub fn messages(locale: i18n::Locale) -> I18n {
    I18n::load(locale)
}
