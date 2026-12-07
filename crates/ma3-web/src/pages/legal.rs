//! Anonymous pricing and legal pages (`/pricing`, `/terms`, `/privacy`,
//! `/refund`).
//!
//! Pricing figures come from `ma3_core::plans`; the operator identity, contact
//! address, effective date and draft flag come from configuration. Each long
//! document has one template per locale so the translation stays readable and
//! the short-string i18n catalogs stay small.

use askama::Template;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use ma3_app::context::AppCtx;
use ma3_core::plans::{self, Currency, PRICES};
use serde::Deserialize;

use crate::middleware::AuthContext;

use super::base::{PageBase, page_base};
use super::i18n::Locale;
use super::{LangQuery, render};

/// `?lang=` plus `?currency=` for the pricing page.
#[derive(Debug, Deserialize, Default)]
pub struct PricingQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub currency: Option<String>,
}

/// Values shared by the legal documents.
#[derive(Debug, Clone)]
pub struct LegalInfo {
    pub operator: String,
    pub contact: String,
    pub effective: String,
    pub draft: bool,
}

/// Values rendered by the pricing page.
#[derive(Debug, Clone)]
pub struct PricingView {
    pub usd: bool,
    pub currency_code: &'static str,
    pub currency_tag: &'static str,
    pub symbol: &'static str,
    pub other_symbol: &'static str,
    pub team_annual: u32,
    pub team_monthly: u32,
    pub other_team_annual: u32,
    pub other_team_monthly: u32,
    pub free_records: String,
    pub team_records_per_seat: String,
    pub free_rpm: u32,
    pub team_rpm: u32,
    pub team_min_seats: u32,
    pub team_trial_days: u32,
    pub alipay_cap: String,
}

impl PricingView {
    fn new(currency: Currency) -> Self {
        let selected = PRICES.for_currency(currency);
        let other = PRICES.for_currency(match currency {
            Currency::Usd => Currency::Cny,
            Currency::Cny => Currency::Usd,
        });
        let other_symbol = match currency {
            Currency::Usd => Currency::Cny,
            Currency::Cny => Currency::Usd,
        }
        .symbol();
        Self {
            usd: currency == Currency::Usd,
            currency_code: currency.code(),
            currency_tag: currency.tag(),
            symbol: currency.symbol(),
            other_symbol,
            team_annual: selected.annual_per_seat_month,
            team_monthly: selected.monthly_per_seat_month,
            other_team_annual: other.annual_per_seat_month,
            other_team_monthly: other.monthly_per_seat_month,
            free_records: plans::format_thousands(plans::FREE_PERSONAL_RECORDS),
            team_records_per_seat: plans::format_thousands(plans::TEAM_RECORDS_PER_SEAT),
            free_rpm: plans::FREE_RPM,
            team_rpm: plans::TEAM_RPM_PER_MEMBER,
            team_min_seats: plans::TEAM_MIN_SEATS,
            team_trial_days: plans::TEAM_TRIAL_DAYS,
            alipay_cap: plans::format_thousands(plans::ALIPAY_RENEWAL_CAP_CNY),
        }
    }
}

fn legal_info(ctx: &AppCtx) -> LegalInfo {
    LegalInfo {
        operator: ctx.config.legal_operator_name.clone(),
        contact: ctx.config.contact_email.clone(),
        effective: ctx.config.legal_effective_date.clone(),
        draft: ctx.config.legal_draft,
    }
}

fn resolve_currency(raw: Option<&str>, locale: Locale) -> Currency {
    raw.and_then(Currency::parse)
        .unwrap_or_else(|| Currency::default_for_locale(locale.code()))
}

#[derive(Template)]
#[template(path = "legal/pricing.en-US.html")]
struct PricingEn {
    base: PageBase,
    info: LegalInfo,
    price: PricingView,
}

#[derive(Template)]
#[template(path = "legal/pricing.zh-CN.html")]
struct PricingZh {
    base: PageBase,
    info: LegalInfo,
    price: PricingView,
}

#[derive(Template)]
#[template(path = "legal/terms.en-US.html")]
struct TermsEn {
    base: PageBase,
    info: LegalInfo,
}

#[derive(Template)]
#[template(path = "legal/terms.zh-CN.html")]
struct TermsZh {
    base: PageBase,
    info: LegalInfo,
}

#[derive(Template)]
#[template(path = "legal/privacy.en-US.html")]
struct PrivacyEn {
    base: PageBase,
    info: LegalInfo,
}

#[derive(Template)]
#[template(path = "legal/privacy.zh-CN.html")]
struct PrivacyZh {
    base: PageBase,
    info: LegalInfo,
}

#[derive(Template)]
#[template(path = "legal/refund.en-US.html")]
struct RefundEn {
    base: PageBase,
    info: LegalInfo,
}

#[derive(Template)]
#[template(path = "legal/refund.zh-CN.html")]
struct RefundZh {
    base: PageBase,
    info: LegalInfo,
}

#[derive(Template)]
#[template(path = "legal/docs.en-US.html")]
struct DocsEn {
    base: PageBase,
    base_url: String,
    endpoint: String,
}

#[derive(Template)]
#[template(path = "legal/docs.zh-CN.html")]
struct DocsZh {
    base: PageBase,
    base_url: String,
    endpoint: String,
}

#[derive(Template)]
#[template(path = "legal/about.en-US.html")]
struct AboutEn {
    base: PageBase,
    info: LegalInfo,
}

#[derive(Template)]
#[template(path = "legal/about.zh-CN.html")]
struct AboutZh {
    base: PageBase,
    info: LegalInfo,
}

#[derive(Template)]
#[template(path = "legal/contact.en-US.html")]
struct ContactEn {
    base: PageBase,
    info: LegalInfo,
}

#[derive(Template)]
#[template(path = "legal/contact.zh-CN.html")]
struct ContactZh {
    base: PageBase,
    info: LegalInfo,
}

/// `GET /docs`.
pub async fn docs(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    if query.lang.is_none() && super::prefers_markdown(&headers) {
        return (
            axum::http::StatusCode::OK,
            [
                (
                    axum::http::header::CONTENT_TYPE,
                    "text/markdown; charset=utf-8",
                ),
                (axum::http::header::VARY, "Accept, User-Agent"),
                (axum::http::header::CACHE_CONTROL, "public, max-age=300"),
            ],
            crate::discovery::docs_markdown_body(&ctx),
        )
            .into_response();
    }
    let base = page_base(&ctx, &headers, query.lang.as_deref(), auth.0.as_ref()).await;
    let base_url = ctx
        .config
        .public_base_url
        .as_str()
        .trim_end_matches('/')
        .to_owned();
    let endpoint = format!("{base_url}/mcp");
    let mut response = match base.t.locale() {
        Locale::ZhCn => render(&DocsZh {
            base,
            base_url,
            endpoint,
        }),
        Locale::EnUs => render(&DocsEn {
            base,
            base_url,
            endpoint,
        }),
    };
    response.headers_mut().insert(
        axum::http::header::VARY,
        axum::http::HeaderValue::from_static("Accept, User-Agent"),
    );
    response
}

/// `GET /about`.
pub async fn about(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    let base = page_base(&ctx, &headers, query.lang.as_deref(), auth.0.as_ref()).await;
    let info = legal_info(&ctx);
    match base.t.locale() {
        Locale::ZhCn => render(&AboutZh { base, info }),
        Locale::EnUs => render(&AboutEn { base, info }),
    }
}

/// `GET /contact`.
pub async fn contact(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    let base = page_base(&ctx, &headers, query.lang.as_deref(), auth.0.as_ref()).await;
    let info = legal_info(&ctx);
    match base.t.locale() {
        Locale::ZhCn => render(&ContactZh { base, info }),
        Locale::EnUs => render(&ContactEn { base, info }),
    }
}

/// `GET /pricing`.
pub async fn pricing(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<PricingQuery>,
    auth: AuthContext,
) -> Response {
    let base = page_base(&ctx, &headers, query.lang.as_deref(), auth.0.as_ref()).await;
    let currency = resolve_currency(query.currency.as_deref(), base.t.locale());
    let info = legal_info(&ctx);
    let price = PricingView::new(currency);
    match base.t.locale() {
        Locale::ZhCn => render(&PricingZh { base, info, price }),
        Locale::EnUs => render(&PricingEn { base, info, price }),
    }
}

/// `GET /terms`.
pub async fn terms(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    let base = page_base(&ctx, &headers, query.lang.as_deref(), auth.0.as_ref()).await;
    let info = legal_info(&ctx);
    match base.t.locale() {
        Locale::ZhCn => render(&TermsZh { base, info }),
        Locale::EnUs => render(&TermsEn { base, info }),
    }
}

/// `GET /privacy`.
pub async fn privacy(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    let base = page_base(&ctx, &headers, query.lang.as_deref(), auth.0.as_ref()).await;
    let info = legal_info(&ctx);
    match base.t.locale() {
        Locale::ZhCn => render(&PrivacyZh { base, info }),
        Locale::EnUs => render(&PrivacyEn { base, info }),
    }
}

/// `GET /refund`.
pub async fn refund(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    let base = page_base(&ctx, &headers, query.lang.as_deref(), auth.0.as_ref()).await;
    let info = legal_info(&ctx);
    match base.t.locale() {
        Locale::ZhCn => render(&RefundZh { base, info }),
        Locale::EnUs => render(&RefundEn { base, info }),
    }
}

#[derive(Template)]
#[template(path = "pay.html")]
struct PayPage {
    base: PageBase,
    enabled: bool,
    client_token: String,
    environment: String,
}

/// `GET /pay` — Paddle's default payment link. Paddle appends `?_ptxn=txn_…`
/// (payment links, payment-method updates, dunning emails) and Paddle.js opens
/// the checkout for that transaction by itself.
pub async fn pay(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    let base = page_base(&ctx, &headers, query.lang.as_deref(), auth.0.as_ref()).await;
    let (enabled, client_token, environment) = match ctx.payment.as_ref() {
        Some(provider) => (
            true,
            provider.client_token().to_owned(),
            provider.environment().to_owned(),
        ),
        None => (false, String::new(), String::new()),
    };
    render(&PayPage {
        base,
        enabled,
        client_token,
        environment,
    })
}
