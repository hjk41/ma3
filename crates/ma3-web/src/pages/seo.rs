//! `robots.txt` and the public XML sitemap (architecture §10, L3-10).

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, SecondsFormat, Utc};
use ma3_app::context::AppCtx;
use ma3_app::seo::SITEMAP_SHARD_SIZE;

const SITEMAP_CACHE_TTL_SECS: i64 = 600;

const SEARCH_BOTS: &[&str] = &[
    "Googlebot",
    "Bingbot",
    "Baiduspider",
    "OAI-SearchBot",
    "ChatGPT-User",
    "PerplexityBot",
    "Perplexity-User",
    "Claude-SearchBot",
    "Claude-User",
];

const BLOCKED_BOTS: &[&str] = &[
    "GPTBot",
    "ClaudeBot",
    "CCBot",
    "Google-Extended",
    "Applebot-Extended",
    "Bytespider",
    "meta-externalagent",
];

const ALLOWED_PATHS: &[&str] = &[
    "/",
    "/r/",
    "/docs",
    "/pricing",
    "/connect",
    "/about",
    "/contact",
    "/terms",
    "/privacy",
    "/refund",
    "/mcp",
    "/llms.txt",
    "/openapi.json",
    "/api/v1/commons",
    "/ask",
];

const DISALLOWED_PATHS: &[&str] = &[
    "/settings",
    "/orgs",
    "/admin",
    "/auth",
    "/oauth",
    "/search",
    "/home",
    "/me",
];

const STATIC_PAGES: &[&str] = &[
    "/", "/docs", "/pricing", "/connect", "/about", "/contact", "/terms", "/privacy", "/refund",
];

fn base_url(ctx: &AppCtx) -> String {
    ctx.config
        .public_base_url
        .as_str()
        .trim_end_matches('/')
        .to_owned()
}

fn robots_body(ctx: &AppCtx) -> String {
    let mut out = String::new();
    for bot in SEARCH_BOTS {
        out.push_str(&format!("User-agent: {bot}\n"));
    }
    for path in ALLOWED_PATHS {
        out.push_str(&format!("Allow: {path}\n"));
    }
    out.push('\n');

    for bot in BLOCKED_BOTS {
        out.push_str(&format!("User-agent: {bot}\nDisallow: /\n\n"));
    }

    out.push_str("User-agent: *\n");
    for path in ALLOWED_PATHS {
        out.push_str(&format!("Allow: {path}\n"));
    }
    for path in DISALLOWED_PATHS {
        out.push_str(&format!("Disallow: {path}\n"));
    }
    out.push_str(&format!("\nSitemap: {}/sitemap.xml\n", base_url(ctx)));
    out
}

/// `GET /robots.txt`.
pub async fn robots(State(ctx): State<AppCtx>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        robots_body(&ctx),
    )
        .into_response()
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn xml_response(body: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/xml; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=600"),
        ],
        body,
    )
        .into_response()
}

async fn cached(ctx: &AppCtx, key: &str) -> Option<String> {
    ctx.cache.get(
        key,
        ctx.clock.now(),
        chrono::Duration::seconds(SITEMAP_CACHE_TTL_SECS),
    )
}

fn remember(ctx: &AppCtx, key: String, value: String) -> String {
    ctx.cache.put(key, ctx.clock.now(), value.clone());
    value
}

/// `GET /sitemap.xml` — an index of Commons published-record shards.
pub async fn sitemap_index(State(ctx): State<AppCtx>) -> Response {
    let key = format!("{}:sitemap:index", base_url(&ctx));
    if let Some(body) = cached(&ctx, &key).await {
        return xml_response(body);
    }

    let count = match ma3_app::seo::record_count(&ctx).await {
        Ok(count) => count,
        Err(error) => {
            tracing::error!(error = %error, "sitemap count failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "sitemap unavailable").into_response();
        }
    };
    let lastmod = ma3_app::seo::latest_lastmod(&ctx)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| ctx.clock.now());
    let shards = ((count + SITEMAP_SHARD_SIZE - 1) / SITEMAP_SHARD_SIZE).max(1);

    let mut body = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    for shard in 1..=shards {
        body.push_str(&format!(
            "  <sitemap><loc>{}/sitemap-{shard}.xml</loc><lastmod>{}</lastmod></sitemap>\n",
            xml_escape(&base_url(&ctx)),
            timestamp(lastmod),
        ));
    }
    body.push_str("</sitemapindex>\n");

    xml_response(remember(&ctx, key, body))
}

/// `GET /sitemap-{n}.xml` — one shard of public records plus static pages.
pub async fn sitemap_shard(State(ctx): State<AppCtx>, Path(name): Path<String>) -> Response {
    let Some(shard) = name
        .strip_suffix(".xml")
        .and_then(|raw| raw.parse::<u32>().ok())
    else {
        return (StatusCode::NOT_FOUND, "sitemap shard not found").into_response();
    };
    let key = format!("{}:sitemap:{shard}", base_url(&ctx));
    if let Some(body) = cached(&ctx, &key).await {
        return xml_response(body);
    }

    let count = match ma3_app::seo::record_count(&ctx).await {
        Ok(count) => count,
        Err(error) => {
            tracing::error!(error = %error, "sitemap count failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "sitemap unavailable").into_response();
        }
    };
    let shards = ((count + SITEMAP_SHARD_SIZE - 1) / SITEMAP_SHARD_SIZE).max(1);
    if shard < 1 || i64::from(shard) > shards {
        return (StatusCode::NOT_FOUND, "sitemap shard not found").into_response();
    }

    let offset = i64::from(shard - 1) * SITEMAP_SHARD_SIZE;
    let entries = match ma3_app::seo::record_page(&ctx, offset, SITEMAP_SHARD_SIZE).await {
        Ok(entries) => entries,
        Err(error) => {
            tracing::error!(error = %error, "sitemap page failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "sitemap unavailable").into_response();
        }
    };

    let base = base_url(&ctx);
    let now = ctx.clock.now();
    let mut body = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    if shard == 1 {
        for page in STATIC_PAGES {
            body.push_str(&format!(
                "  <url><loc>{}{page}</loc><lastmod>{}</lastmod></url>\n",
                xml_escape(&base),
                timestamp(now),
            ));
        }
    }
    for entry in entries {
        body.push_str(&format!(
            "  <url><loc>{}/r/{}</loc><lastmod>{}</lastmod></url>\n",
            xml_escape(&base),
            xml_escape(&entry.id),
            timestamp(entry.lastmod),
        ));
    }
    body.push_str("</urlset>\n");

    xml_response(remember(&ctx, key, body))
}
