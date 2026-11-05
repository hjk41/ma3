//! Anonymous Commons summary page (architecture §10, L3-9).
//!
//! The view struct intentionally has no body fields. Adding steps, evidence,
//! conditions, environment or links here would be a data leak, not a styling
//! choice.

use askama::Template;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use chrono::{DateTime, SecondsFormat, Utc};
use ma3_app::context::AppCtx;
use ma3_app::knowledge::PublicRecordView;

use super::base::{PageBase, format_time, page_base};

#[derive(Debug, Clone)]
struct PublicRecordItem {
    title: String,
    author: String,
    outcome_code: String,
    outcome_label: String,
    confirmations: i64,
    summary: String,
    tags: Vec<String>,
    published: String,
}

#[derive(Template)]
#[template(path = "record_public.html")]
struct PublicRecordPage {
    base: PageBase,
    record: PublicRecordItem,
    canonical: String,
    description: String,
    json_ld: String,
    signin_url: String,
}

fn rfc3339(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn json_ld(record: &PublicRecordView, canonical: &str) -> String {
    let published = record.published_at.unwrap_or(record.updated_at);
    let value = serde_json::json!({
        "@context": "https://schema.org",
        "@type": "TechArticle",
        "headline": record.title,
        "abstract": record.summary_excerpt,
        "keywords": record.tags.join(", "),
        "datePublished": rfc3339(published),
        "dateModified": rfc3339(record.updated_at),
        "author": {
            "@type": "Person",
            "name": record.author,
        },
        "url": canonical,
        "mainEntityOfPage": canonical,
        "isAccessibleForFree": false,
        "hasPart": {
            "@type": "WebPageElement",
            "isAccessibleForFree": false,
            "cssSelector": ".paywalled",
        },
    });
    let raw = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_owned());
    // Keep the inline script safe even if a title or tag contains markup.
    raw.replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
}

fn login_url(id: &str) -> String {
    let next = format!("/r/{id}");
    let encoded: String = url::form_urlencoded::byte_serialize(next.as_bytes()).collect();
    format!("/auth/login?next={encoded}")
}

/// Render the trimmed public page for a Commons published record.
pub(super) async fn render_public(
    ctx: &AppCtx,
    headers: &HeaderMap,
    lang: Option<&str>,
    record: PublicRecordView,
) -> Response {
    let base = page_base(ctx, headers, lang, None).await;
    let canonical = format!(
        "{}/r/{}",
        ctx.config.public_base_url.as_str().trim_end_matches('/'),
        record.id
    );
    let description = record.summary_excerpt.clone();
    let outcome_label = base
        .t
        .t(&format!("record.outcome.{}", record.outcome.as_str()))
        .to_owned();
    let item = PublicRecordItem {
        title: record.title.clone(),
        author: record.author.clone(),
        outcome_code: record.outcome.as_str().to_owned(),
        outcome_label,
        confirmations: record.confirmations,
        summary: record.summary_excerpt.clone(),
        tags: record.tags.clone(),
        published: format_time(record.published_at, ""),
    };
    let page = PublicRecordPage {
        base,
        json_ld: json_ld(&record, &canonical),
        canonical,
        description,
        signin_url: login_url(&record.id),
        record: item,
    };
    match page.render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => {
            tracing::error!(error = %error, "public record template render failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}
