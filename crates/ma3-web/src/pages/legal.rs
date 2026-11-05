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
use axum::response::Response;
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
    pub enterprise_min_seats: u32,
    pub team_trial_days: u32,
    pub enterprise_poc_days: u32,
    pub enterprise_usd: u32,
    pub enterprise_cny: String,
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
            enterprise_min_seats: plans::ENTERPRISE_MIN_SEATS,
            team_trial_days: plans::TEAM_TRIAL_DAYS,
            enterprise_poc_days: plans::ENTERPRISE_POC_DAYS,
            enterprise_usd: plans::ENTERPRISE_USD_PER_SEAT_MONTH,
            enterprise_cny: plans::format_thousands(plans::ENTERPRISE_CNY_PER_YEAR),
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
