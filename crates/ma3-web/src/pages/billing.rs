//! `/orgs/{slug}/billing`: owner-only subscription and prepaid management.

use askama::Template;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use ma3_app::actor::RequestActor;
use ma3_app::billing::{self, BillingSnapshot, CheckoutMethod, CheckoutOutcome};
use ma3_app::context::AppCtx;
use ma3_core::plans::{Currency, Interval};
use serde::Deserialize;

use crate::middleware::AuthContext;

use super::LangQuery;
use super::base::{
    PageBase, error_message, form_value, format_time, is_session, login_redirect, page_base,
    parse_form,
};

#[derive(Debug, Deserialize, Default)]
pub struct BillingQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub checkout: Option<String>,
}

#[derive(Debug, Clone)]
struct CheckoutView {
    transaction_id: String,
    client_token: String,
    environment: String,
    warning: String,
}

#[derive(Template)]
#[template(path = "billing.html")]
struct BillingPage {
    base: PageBase,
    org_name: String,
    org_slug: String,
    missing_notification_email: bool,
    state_code: String,
    state_label: String,
    plan_label: String,
    billing_mode: String,
    seats: i32,
    /// Pre-filled seat count for a new checkout: at least 2 and every active member.
    seat_default: i64,
    members: i64,
    period_end: String,
    cancel_at_period_end: bool,
    payment_enabled: bool,
    checkout_done: bool,
    /// Returned from checkout and the plan is already active: no more polling.
    checkout_confirmed: bool,
    /// Auto-renewing subscription is live: manage it in the portal only.
    show_subscribe: bool,
    show_portal: bool,
    show_topup: bool,
    has_checkout: bool,
    checkout_transaction_id: String,
    checkout_client_token: String,
    checkout_environment: String,
    checkout_warning: String,
    error: String,
}

#[allow(clippy::result_large_err)]
fn session_actor(auth: AuthContext) -> Result<RequestActor, Response> {
    match auth.0 {
        Some(actor) if is_session(&actor) => Ok(actor),
        _ => Err(login_redirect("/orgs")),
    }
}

#[allow(clippy::too_many_arguments)]
async fn render_page(
    ctx: &AppCtx,
    actor: &RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    snapshot: &BillingSnapshot,
    checkout: Option<CheckoutView>,
    error: String,
    checkout_done: bool,
) -> Response {
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let missing_notification_email = ma3_app::account::details(ctx, actor.user_id())
        .await
        .map(|details| details.email.as_deref().is_none_or(str::is_empty))
        .unwrap_or(false);
    let state_code = snapshot.state.as_str().to_owned();
    let state_label = base
        .t
        .t(&format!("billing.state.{}", snapshot.state.as_str()));
    let (plan_label, billing_mode, seats, period_end, cancel_at_period_end) =
        match &snapshot.subscription {
            Some(sub) => (
                base.t.t(&format!("billing.plan.{}", sub.plan)),
                base.t.t(&format!("billing.mode.{}", sub.billing_mode)),
                sub.seats,
                format_time(sub.current_period_end, &base.t.t("common.none")),
                sub.cancel_at_period_end,
            ),
            None => (
                base.t.t("billing.plan.none"),
                base.t.t("billing.mode.none"),
                0,
                base.t.t("common.none"),
                false,
            ),
        };
    let (
        has_checkout,
        checkout_transaction_id,
        checkout_client_token,
        checkout_environment,
        checkout_warning,
    ) = match checkout {
        Some(checkout) => (
            true,
            checkout.transaction_id,
            checkout.client_token,
            checkout.environment,
            // The app layer only signals the Alipay cap; the page owns the wording.
            if checkout.warning.is_empty() {
                String::new()
            } else {
                base.t.t("billing.alipay_cap_warning")
            },
        ),
        None => (
            false,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ),
    };
    let sub = snapshot.subscription.as_ref();
    let live_auto = sub.is_some_and(|sub| {
        sub.billing_mode == "auto" && matches!(sub.status.as_str(), "active" | "past_due")
    });
    let live_prepaid = sub.is_some_and(|sub| {
        sub.billing_mode == "prepaid" && snapshot.state != ma3_core::model::OrgState::ReadOnly
    });
    let manual = sub.is_some_and(|sub| sub.billing_mode == "manual");
    let active = matches!(
        snapshot.state,
        ma3_core::model::OrgState::Active | ma3_core::model::OrgState::PastDue
    );
    let template = BillingPage {
        base,
        org_name: snapshot.org.name.clone(),
        org_slug: snapshot.org.slug.clone(),
        missing_notification_email,
        state_code,
        state_label,
        plan_label,
        billing_mode,
        seats,
        seat_default: snapshot.members.max(i64::from(seats)).max(2),
        members: snapshot.members,
        period_end,
        cancel_at_period_end,
        payment_enabled: ctx.payment.is_some(),
        checkout_done: checkout_done && !active,
        checkout_confirmed: checkout_done && active,
        show_subscribe: !live_auto && !manual,
        show_portal: live_auto || sub.is_some_and(|sub| sub.provider_customer_id.is_some()),
        show_topup: live_prepaid,
        has_checkout,
        checkout_transaction_id,
        checkout_client_token,
        checkout_environment,
        checkout_warning,
        error,
    };
    match template.render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => {
            tracing::error!(error = %error, "billing template render failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}

#[allow(clippy::result_large_err)]
async fn load(ctx: &AppCtx, actor: &RequestActor, slug: &str) -> Result<BillingSnapshot, Response> {
    match billing::billing_snapshot_for_owner(ctx, actor, slug).await {
        Ok(snapshot) => Ok(snapshot),
        Err(ma3_app::error::AppError::NotFound) => {
            let base = page_base(ctx, &HeaderMap::new(), None, Some(actor)).await;
            Err(super::base::error_page(
                base,
                &ma3_app::error::AppError::NotFound,
                StatusCode::NOT_FOUND,
            ))
        }
        Err(error) => {
            let base = page_base(ctx, &HeaderMap::new(), None, Some(actor)).await;
            Err(super::base::error_page(
                base,
                &error,
                StatusCode::INTERNAL_SERVER_ERROR,
            ))
        }
    }
}

/// `GET /orgs/{slug}/billing`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(query): Query<BillingQuery>,
    auth: AuthContext,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect(&format!("/orgs/{slug}/billing"));
    };
    let snapshot = match load(&ctx, &actor, &slug).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    render_page(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        &snapshot,
        None,
        String::new(),
        query.checkout.as_deref() == Some("done"),
    )
    .await
}

fn parse_currency(raw: Option<&str>) -> Currency {
    raw.and_then(Currency::parse).unwrap_or(Currency::Cny)
}

fn parse_interval(raw: Option<&str>) -> Interval {
    raw.and_then(Interval::parse).unwrap_or(Interval::Month)
}

/// `POST /orgs/{slug}/billing/checkout`.
pub async fn checkout(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
    body: Bytes,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect(&format!("/orgs/{slug}/billing"));
    };
    let form = parse_form(&body);
    let lang = form_value(&form, "lang").or(query.lang.as_deref());
    let currency = parse_currency(form_value(&form, "currency"));
    let interval = parse_interval(form_value(&form, "interval"));
    let seats = form_value(&form, "seats")
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .unwrap_or(2);
    let method = match form_value(&form, "method") {
        Some("prepaid") => CheckoutMethod::WechatPrepaid,
        _ => CheckoutMethod::Subscription,
    };
    let snapshot = match load(&ctx, &actor, &slug).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    match billing::start_checkout(
        &ctx,
        &actor,
        &snapshot.org.id,
        currency,
        interval,
        seats,
        method,
    )
    .await
    {
        Ok(CheckoutOutcome::Checkout {
            transaction_id,
            client_token,
            environment,
            warning,
        }) => {
            render_page(
                &ctx,
                &actor,
                &headers,
                lang,
                &snapshot,
                Some(CheckoutView {
                    transaction_id,
                    client_token,
                    environment,
                    warning: warning.unwrap_or_default(),
                }),
                String::new(),
                false,
            )
            .await
        }
        Ok(CheckoutOutcome::Portal { url }) => Redirect::to(&url).into_response(),
        Err(error) => {
            let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
            let message = error_message(&base, &error);
            render_page(
                &ctx, &actor, &headers, lang, &snapshot, None, message, false,
            )
            .await
        }
    }
}

/// `POST /orgs/{slug}/billing/portal`.
pub async fn portal(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
    body: Bytes,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect(&format!("/orgs/{slug}/billing"));
    };
    let form = parse_form(&body);
    let lang = form_value(&form, "lang").or(query.lang.as_deref());
    let snapshot = match load(&ctx, &actor, &slug).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    match billing::portal_url(&ctx, &actor, &snapshot.org.id).await {
        Ok(url) => Redirect::to(&url).into_response(),
        Err(error) => {
            let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
            let message = error_message(&base, &error);
            render_page(
                &ctx, &actor, &headers, lang, &snapshot, None, message, false,
            )
            .await
        }
    }
}

/// `POST /orgs/{slug}/billing/topup` (prepaid seats).
pub async fn topup(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
    body: Bytes,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect(&format!("/orgs/{slug}/billing"));
    };
    let form = parse_form(&body);
    let lang = form_value(&form, "lang").or(query.lang.as_deref());
    let seats = form_value(&form, "seats")
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .unwrap_or(1);
    let snapshot = match load(&ctx, &actor, &slug).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    match billing::topup_prepaid(&ctx, &actor, &snapshot.org.id, seats).await {
        Ok(CheckoutOutcome::Checkout {
            transaction_id,
            client_token,
            environment,
            warning,
        }) => {
            render_page(
                &ctx,
                &actor,
                &headers,
                lang,
                &snapshot,
                Some(CheckoutView {
                    transaction_id,
                    client_token,
                    environment,
                    warning: warning.unwrap_or_default(),
                }),
                String::new(),
                false,
            )
            .await
        }
        Ok(CheckoutOutcome::Portal { url }) => Redirect::to(&url).into_response(),
        Err(error) => {
            let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
            let message = error_message(&base, &error);
            render_page(
                &ctx, &actor, &headers, lang, &snapshot, None, message, false,
            )
            .await
        }
    }
}
