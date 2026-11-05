//! Billing use cases: checkout, portal, webhook reconciliation, seats,
//! entitlement and prepaid expiry notifications (architecture §9).
//!
//! The provider is the source of truth; `subscriptions` is only a projection.
//! Every reconciler overwrites that projection from a provider snapshot, so
//! duplicate and out-of-order webhooks converge to the same row.

use std::str::FromStr;

use chrono::{DateTime, Months, Utc};
use ma3_core::model::{BillingMode, OrgRole, OrgState, Plan, SubscriptionStatus};
use ma3_core::plans::{self, Currency, Interval};
use ma3_core::quota::{self, SubscriptionView};
use ma3_store::repo::billing::{self, NewPaymentOrder, OrgRow, PaymentOrderRow, SubscriptionRow};
use ma3_store::repo::jobs;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::ports::{self, PaymentOrder, PaymentOrderKind, PaymentProvider, Subscription};
use crate::spaces;

/// Reuse an open checkout for this long (architecture §9.5).
pub const CHECKOUT_REUSE_MINUTES: i64 = 30;
/// Provider name stored on local rows.
pub const PROVIDER: &str = "paddle";

/// Which checkout the owner asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckoutMethod {
    /// Card / Alipay / Apple Pay / Google Pay auto-renewing subscription.
    Subscription,
    /// WeChat Pay one-time prepaid term.
    WechatPrepaid,
}

/// What the browser should do after `start_checkout`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutOutcome {
    /// Open Paddle.js with this transaction.
    Checkout {
        transaction_id: String,
        client_token: String,
        environment: String,
        /// Set when Alipay's ¥1,600 per-charge cap may apply.
        warning: Option<String>,
    },
    /// The organization already has a live subscription; send the owner here.
    Portal { url: String },
}

/// Billing data rendered by `/orgs/{slug}/billing`.
#[derive(Debug, Clone)]
pub struct BillingSnapshot {
    pub org: OrgRow,
    pub subscription: Option<SubscriptionRow>,
    pub state: OrgState,
    pub members: i64,
}

/// Webhook failures the HTTP layer maps to 400 vs 500.
#[derive(Debug, thiserror::Error)]
pub enum WebhookError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

fn parse_interval(raw: Option<&str>) -> Option<Interval> {
    raw.and_then(Interval::parse)
}

fn parse_currency(raw: Option<&str>) -> Option<Currency> {
    raw.and_then(Currency::parse)
}

fn subscription_view(row: &SubscriptionRow) -> AppResult<SubscriptionView> {
    let plan = Plan::from_str(&row.plan)
        .map_err(|_| AppError::Internal(anyhow::anyhow!("bad subscription plan")))?;
    let billing_mode = BillingMode::from_str(&row.billing_mode)
        .map_err(|_| AppError::Internal(anyhow::anyhow!("bad billing mode")))?;
    let status = SubscriptionStatus::from_str(&row.status)
        .map_err(|_| AppError::Internal(anyhow::anyhow!("bad subscription status")))?;
    Ok(SubscriptionView {
        plan,
        billing_mode,
        status,
        current_period_end: row.current_period_end,
    })
}

fn to_port_subscription(row: &SubscriptionRow) -> Subscription {
    Subscription {
        org_id: row.org_id.clone(),
        provider_subscription_id: row.provider_subscription_id.clone(),
        provider_customer_id: row.provider_customer_id.clone(),
        interval: parse_interval(row.interval.as_deref()),
        currency: parse_currency(row.currency.as_deref()),
        seats: u32::try_from(row.seats).unwrap_or(0),
        status: row.status.clone(),
        current_period_end: row.current_period_end,
        cancel_at_period_end: row.cancel_at_period_end,
    }
}

fn map_paddle_status(status: &str) -> &'static str {
    match status {
        "active" | "trialing" => "active",
        "past_due" => "past_due",
        "paused" | "canceled" | "cancelled" => "canceled",
        _ => "canceled",
    }
}

fn interval_days(interval: Interval) -> i64 {
    match interval {
        Interval::Month => 30,
        Interval::Year => 365,
    }
}

fn add_interval(start: DateTime<Utc>, interval: Interval) -> DateTime<Utc> {
    start
        + match interval {
            Interval::Month => Months::new(1),
            Interval::Year => Months::new(12),
        }
}

fn checkout_warning(currency: Currency, interval: Interval, seats: u32) -> Option<String> {
    plans::alipay_cap_warning(currency, interval, seats).then(|| {
        "Alipay subscriptions are capped at ¥1,600 per charge. Choose card, monthly billing, or contact us for manual Team billing.".to_owned()
    })
}

/// Load a live organization for notification/billing jobs.
pub async fn org_row(pool: &PgPool, org_id: &str) -> AppResult<Option<OrgRow>> {
    Ok(billing::org(pool, org_id).await?)
}

/// Load an organization's subscription projection.
pub async fn subscription_row(pool: &PgPool, org_id: &str) -> AppResult<Option<SubscriptionRow>> {
    Ok(billing::subscription(pool, org_id).await?)
}

/// Owners of an organization and their notification contact details.
pub async fn org_owner_contacts(
    pool: &PgPool,
    org_id: &str,
) -> AppResult<Vec<ma3_store::repo::users::OrgOwnerContact>> {
    Ok(ma3_store::repo::users::org_owner_contacts(pool, org_id).await?)
}

/// Derive the organization's effective state from its subscription projection.
pub fn org_state_for(
    org: &OrgRow,
    sub: Option<&SubscriptionRow>,
    now: DateTime<Utc>,
) -> AppResult<OrgState> {
    let view = sub.map(subscription_view).transpose()?;
    Ok(quota::org_state(org.trial_ends_at, view.as_ref(), now))
}

async fn snapshot(ctx: &AppCtx, org_id: &str) -> AppResult<BillingSnapshot> {
    let org = billing::org(&ctx.pool, org_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let sub = billing::subscription(&ctx.pool, org_id).await?;
    let state = org_state_for(&org, sub.as_ref(), ctx.clock.now())?;
    let members = billing::member_count(&ctx.pool, org_id).await?;
    Ok(BillingSnapshot {
        org,
        subscription: sub,
        state,
        members,
    })
}

/// Load an org only when `actor` is one of its owners. Non-members and plain
/// members both get `NotFound` (the billing page is owner-only).
async fn owner_org(ctx: &AppCtx, actor: &RequestActor, org_id: &str) -> AppResult<OrgRow> {
    let readable = spaces::readable_spaces(ctx, actor).await?;
    let allowed = readable.iter().any(|space| {
        space.ctx.owner_org.as_ref().map(|id| id.as_str()) == Some(org_id)
            && space.ctx.actor_role == Some(OrgRole::Owner)
    });
    if !allowed {
        return Err(AppError::NotFound);
    }
    billing::org(&ctx.pool, org_id)
        .await?
        .ok_or(AppError::NotFound)
}

async fn owner_org_by_slug(ctx: &AppCtx, actor: &RequestActor, slug: &str) -> AppResult<OrgRow> {
    let readable = spaces::readable_spaces(ctx, actor).await?;
    let org_id = readable
        .iter()
        .find(|space| {
            space.handle.as_deref() == Some(slug) && space.ctx.actor_role == Some(OrgRole::Owner)
        })
        .and_then(|space| space.ctx.owner_org.as_ref())
        .map(|id| id.as_str().to_owned())
        .ok_or(AppError::NotFound)?;
    owner_org(ctx, actor, &org_id).await
}

/// Owner-only billing page data.
pub async fn billing_snapshot_for_owner(
    ctx: &AppCtx,
    actor: &RequestActor,
    slug: &str,
) -> AppResult<BillingSnapshot> {
    let org = owner_org_by_slug(ctx, actor, slug).await?;
    snapshot(ctx, &org.id).await
}

fn provider(ctx: &AppCtx) -> AppResult<&std::sync::Arc<dyn PaymentProvider>> {
    ctx.payment
        .as_ref()
        .ok_or_else(|| AppError::InvalidState("billing is not configured".into()))
}

/// Provider for starting a new purchase. A sandbox provider accepts Paddle's
/// public test cards, so on a sandbox-connected deployment only platform admins
/// may start checkouts; everyone else would get a free plan.
fn checkout_provider<'a>(
    ctx: &'a AppCtx,
    actor: &RequestActor,
) -> AppResult<&'a std::sync::Arc<dyn PaymentProvider>> {
    let provider = provider(ctx)?;
    if provider.environment() == "sandbox" && !ctx.config.is_platform_admin(actor.user_id()) {
        return Err(AppError::InvalidState(
            "online payment is in test mode; contact us to subscribe".into(),
        ));
    }
    Ok(provider)
}

async fn portal_url_for(ctx: &AppCtx, sub: &SubscriptionRow) -> AppResult<String> {
    let provider = provider(ctx)?;
    let port = to_port_subscription(sub);
    let url = provider
        .customer_portal_url(&port)
        .await
        .map_err(AppError::Internal)?;
    Ok(url.to_string())
}

/// Gate called before a user is added to an organization (invite acceptance).
///
/// Returns an error when the organization cannot take another member: it is
/// read-only, or it is on prepaid billing and every purchased seat is in use.
pub async fn check_can_add_member(ctx: &AppCtx, org_id: &str) -> AppResult<()> {
    let snapshot = snapshot(ctx, org_id).await?;
    if snapshot.state == OrgState::ReadOnly {
        return Err(AppError::OrgReadOnly);
    }
    if let Some(sub) = &snapshot.subscription
        && sub.billing_mode == BillingMode::Prepaid.as_str()
        && snapshot.members >= i64::from(sub.seats)
    {
        return Err(AppError::SeatsExhausted(format!(
            "all {} prepaid seats are in use; add seats at /orgs/{}/billing",
            sub.seats, snapshot.org.slug
        )));
    }
    Ok(())
}

/// Hook called after membership changed (join, leave, removal).
///
/// For auto-renewing subscriptions this enqueues a `seat_sync` job so the
/// provider quantity follows the active member count (architecture §9.6).
pub async fn on_members_changed(ctx: &AppCtx, org_id: &str) -> AppResult<()> {
    let key = format!("seat_sync:{org_id}");
    jobs::enqueue(
        &ctx.pool,
        "seat_sync",
        json!({"org_id": org_id}),
        None,
        Some(&key),
    )
    .await?;
    Ok(())
}

/// Start (or reuse) a Paddle checkout for an organization.
pub async fn start_checkout(
    ctx: &AppCtx,
    actor: &RequestActor,
    org_id: &str,
    currency: Currency,
    interval: Interval,
    seats: u32,
    method: CheckoutMethod,
) -> AppResult<CheckoutOutcome> {
    let org = owner_org(ctx, actor, org_id).await?;
    let provider = checkout_provider(ctx, actor)?;
    let members = billing::member_count(&ctx.pool, org_id).await?;
    let members = u32::try_from(members.max(0)).unwrap_or(0);
    let seats = plans::minimum_seats(seats.max(members));
    let now = ctx.clock.now();
    let sub = billing::subscription(&ctx.pool, org_id).await?;

    if let Some(sub) = &sub
        && sub.billing_mode == BillingMode::Manual.as_str()
    {
        return Err(AppError::InvalidState(
            "this organization is billed manually by an administrator".into(),
        ));
    }

    if let Some(sub) = &sub
        && matches!(sub.status.as_str(), "active" | "past_due")
        && sub.billing_mode != BillingMode::Prepaid.as_str()
    {
        return Ok(CheckoutOutcome::Portal {
            url: portal_url_for(ctx, sub).await?,
        });
    }

    match method {
        CheckoutMethod::Subscription => {
            let kind = "subscription";
            let since = now - chrono::Duration::minutes(CHECKOUT_REUSE_MINUTES);
            if let Some(existing) =
                billing::recent_open_order(&ctx.pool, org_id, kind, since).await?
                && existing.interval.as_deref() == Some(interval.as_str())
                && existing.currency == currency.code()
                && existing.seats == i32::try_from(seats).unwrap_or(i32::MAX)
                && let Some(txn) = existing.provider_txn_id
            {
                return Ok(CheckoutOutcome::Checkout {
                    transaction_id: txn,
                    client_token: provider.client_token().to_owned(),
                    environment: provider.environment().to_owned(),
                    warning: checkout_warning(currency, interval, seats),
                });
            }

            let checkout = provider
                .create_subscription_checkout(
                    &ports::Org {
                        id: org.id.clone(),
                        name: org.name.clone(),
                    },
                    Plan::Team,
                    interval,
                    seats,
                    currency,
                )
                .await
                .map_err(AppError::Internal)?;
            let amount = plans::team_total(currency, interval, seats);
            billing::insert_order(
                &ctx.pool,
                &NewPaymentOrder {
                    id: crate::ids::new_id("ord_"),
                    org_id: org.id.clone(),
                    provider: PROVIDER.to_owned(),
                    provider_txn_id: Some(checkout.transaction_id.clone()),
                    kind: kind.to_owned(),
                    seats: i32::try_from(seats).unwrap_or(i32::MAX),
                    interval: Some(interval.as_str().to_owned()),
                    amount_minor: i64::try_from(amount).unwrap_or(i64::MAX),
                    currency: currency.code().to_owned(),
                    status: "created".to_owned(),
                    period_start: None,
                    period_end: None,
                },
            )
            .await?;
            Ok(CheckoutOutcome::Checkout {
                transaction_id: checkout.transaction_id,
                client_token: provider.client_token().to_owned(),
                environment: provider.environment().to_owned(),
                warning: checkout_warning(currency, interval, seats),
            })
        }
        CheckoutMethod::WechatPrepaid => {
            if currency != Currency::Cny {
                return Err(AppError::Validation(vec![
                    ma3_core::validate::FieldError::new(
                        "currency",
                        "WeChat prepaid is only available in CNY",
                    ),
                ]));
            }
            let kind = "prepaid_term";
            let since = now - chrono::Duration::minutes(CHECKOUT_REUSE_MINUTES);
            if let Some(existing) =
                billing::recent_open_order(&ctx.pool, org_id, kind, since).await?
                && existing.interval.as_deref() == Some(interval.as_str())
                && existing.currency == currency.code()
                && existing.seats == i32::try_from(seats).unwrap_or(i32::MAX)
                && let Some(txn) = existing.provider_txn_id
            {
                return Ok(CheckoutOutcome::Checkout {
                    transaction_id: txn,
                    client_token: provider.client_token().to_owned(),
                    environment: provider.environment().to_owned(),
                    warning: None,
                });
            }

            let order_id = crate::ids::new_id("ord_");
            let amount = plans::team_total(currency, interval, seats);
            let order = PaymentOrder {
                id: order_id.clone(),
                org_id: org.id.clone(),
                kind: PaymentOrderKind::PrepaidTerm,
                seats,
                interval: Some(interval),
                amount_minor: amount,
                currency,
                provider_price_id: None,
                description: None,
            };
            let checkout = provider
                .create_one_time_checkout(
                    &ports::Org {
                        id: org.id.clone(),
                        name: org.name.clone(),
                    },
                    &order,
                )
                .await
                .map_err(AppError::Internal)?;
            billing::insert_order(
                &ctx.pool,
                &NewPaymentOrder {
                    id: order_id,
                    org_id: org.id.clone(),
                    provider: PROVIDER.to_owned(),
                    provider_txn_id: Some(checkout.transaction_id.clone()),
                    kind: kind.to_owned(),
                    seats: i32::try_from(seats).unwrap_or(i32::MAX),
                    interval: Some(interval.as_str().to_owned()),
                    amount_minor: i64::try_from(amount).unwrap_or(i64::MAX),
                    currency: currency.code().to_owned(),
                    status: "created".to_owned(),
                    period_start: None,
                    period_end: None,
                },
            )
            .await?;
            Ok(CheckoutOutcome::Checkout {
                transaction_id: checkout.transaction_id,
                client_token: provider.client_token().to_owned(),
                environment: provider.environment().to_owned(),
                warning: None,
            })
        }
    }
}

/// Customer portal URL for an organization (owner only).
pub async fn portal_url(ctx: &AppCtx, actor: &RequestActor, org_id: &str) -> AppResult<String> {
    owner_org(ctx, actor, org_id).await?;
    let sub = billing::subscription(&ctx.pool, org_id)
        .await?
        .ok_or_else(|| AppError::InvalidState("this organization has no subscription".into()))?;
    if sub.billing_mode == BillingMode::Manual.as_str() {
        return Err(AppError::InvalidState(
            "this organization is billed manually by an administrator".into(),
        ));
    }
    portal_url_for(ctx, &sub).await
}

/// Buy additional seats inside a prepaid term, prorated to the remaining days.
pub async fn topup_prepaid(
    ctx: &AppCtx,
    actor: &RequestActor,
    org_id: &str,
    added_seats: u32,
) -> AppResult<CheckoutOutcome> {
    if added_seats == 0 {
        return Err(AppError::Validation(vec![
            ma3_core::validate::FieldError::new("seats", "add at least one seat"),
        ]));
    }
    let org = owner_org(ctx, actor, org_id).await?;
    let provider = checkout_provider(ctx, actor)?;
    let sub = billing::subscription(&ctx.pool, org_id)
        .await?
        .ok_or_else(|| AppError::InvalidState("this organization has no subscription".into()))?;
    if sub.billing_mode != BillingMode::Prepaid.as_str() {
        return Err(AppError::InvalidState(
            "seat top-ups are only available for prepaid billing".into(),
        ));
    }
    let interval = parse_interval(sub.interval.as_deref()).ok_or_else(|| {
        AppError::InvalidState("prepaid subscription has no billing interval".into())
    })?;
    let period_end = sub
        .current_period_end
        .ok_or_else(|| AppError::InvalidState("prepaid term has no end date".into()))?;
    let now = ctx.clock.now();
    let remaining_seconds = (period_end - now).num_seconds();
    if remaining_seconds <= 0 {
        return Err(AppError::InvalidState(
            "the prepaid term has ended; buy a new term first".into(),
        ));
    }
    let remaining_days = (remaining_seconds + 86_399) / 86_400;
    let period_days = interval_days(interval);
    let unit_price = plans::team_term_price(Currency::Cny, interval);
    let amount = plans::seat_topup_amount(unit_price, added_seats, remaining_days, period_days);

    let order_id = crate::ids::new_id("ord_");
    let order = PaymentOrder {
        id: order_id.clone(),
        org_id: org.id.clone(),
        kind: PaymentOrderKind::SeatTopup,
        seats: added_seats,
        interval: Some(interval),
        amount_minor: amount,
        currency: Currency::Cny,
        provider_price_id: None,
        description: Some(format!("{added_seats} additional seat(s)")),
    };
    let checkout = provider
        .create_one_time_checkout(
            &ports::Org {
                id: org.id.clone(),
                name: org.name.clone(),
            },
            &order,
        )
        .await
        .map_err(AppError::Internal)?;
    billing::insert_order(
        &ctx.pool,
        &NewPaymentOrder {
            id: order_id,
            org_id: org.id,
            provider: PROVIDER.to_owned(),
            provider_txn_id: Some(checkout.transaction_id.clone()),
            kind: PaymentOrderKind::SeatTopup.as_str().to_owned(),
            seats: i32::try_from(added_seats).unwrap_or(i32::MAX),
            interval: Some(interval.as_str().to_owned()),
            amount_minor: i64::try_from(amount).unwrap_or(i64::MAX),
            currency: Currency::Cny.code().to_owned(),
            status: "created".to_owned(),
            period_start: None,
            period_end: None,
        },
    )
    .await?;
    Ok(CheckoutOutcome::Checkout {
        transaction_id: checkout.transaction_id,
        client_token: provider.client_token().to_owned(),
        environment: provider.environment().to_owned(),
        warning: None,
    })
}

fn event_target(event: &ports::WebhookEvent) -> Option<(&'static str, String)> {
    let data = event.payload.get("data");
    let data_id = data
        .and_then(|data| data.get("id"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let subscription_id = data
        .and_then(|data| data.get("subscription_id"))
        .and_then(Value::as_str);
    if event.event_type.starts_with("subscription.") || data_id.starts_with("sub_") {
        if !data_id.is_empty() {
            return Some(("subscription_id", data_id.to_owned()));
        }
        if let Some(id) = subscription_id {
            return Some(("subscription_id", id.to_owned()));
        }
    }
    if (event.event_type.starts_with("transaction.") || data_id.starts_with("txn_"))
        && !data_id.is_empty()
    {
        return Some(("transaction_id", data_id.to_owned()));
    }
    None
}

/// Verify, store and enqueue one Paddle webhook. Duplicate events are a no-op.
pub async fn handle_webhook(
    ctx: &AppCtx,
    headers: &http::HeaderMap,
    body: &[u8],
) -> Result<(), WebhookError> {
    let provider = ctx
        .payment
        .as_ref()
        .ok_or_else(|| WebhookError::Invalid("billing is not configured".into()))?;
    let event = provider
        .verify_webhook(headers, body)
        .map_err(|error| WebhookError::Invalid(error.to_string()))?;
    let inserted = billing::insert_event(
        &ctx.pool,
        PROVIDER,
        &event.id,
        &event.event_type,
        &event.payload,
    )
    .await
    .map_err(|error| WebhookError::Internal(error.into()))?;
    if !inserted {
        return Ok(());
    }

    let Some((field, id)) = event_target(&event) else {
        return Ok(());
    };
    let key = if field == "subscription_id" {
        format!("sub:{id}")
    } else {
        format!("txn:{id}")
    };
    let payload = json!({
        field: id,
        "event_id": event.id,
        "event_type": event.event_type,
    });
    jobs::enqueue(&ctx.pool, "reconcile_payment", payload, None, Some(&key))
        .await
        .map_err(|error| WebhookError::Internal(error.into()))?;
    Ok(())
}

/// Reconcile one subscription from the provider (overwrites the projection).
///
/// The org is resolved only from a local mapping: an existing
/// `subscriptions.provider_subscription_id`, or a server-created payment order
/// whose transaction produced this subscription. `custom_data.org_id` is only
/// a consistency check; Paddle's client token is public, so it is never trusted
/// on its own.
pub async fn reconcile_subscription(
    ctx: &AppCtx,
    _provider: &dyn PaymentProvider,
    remote: &ports::RemoteSubscription,
) -> AppResult<()> {
    let existing = billing::subscription_by_provider_id(&ctx.pool, &remote.id).await?;
    let order = if existing.is_none() {
        billing::order_by_subscription_id(&ctx.pool, &remote.id).await?
    } else {
        None
    };
    let org_id = existing
        .as_ref()
        .map(|row| row.org_id.clone())
        .or_else(|| order.as_ref().map(|order| order.org_id.clone()))
        .ok_or_else(|| {
            AppError::InvalidState(format!(
                "no local mapping for Paddle subscription {}; retrying",
                remote.id
            ))
        })?;

    if let Some(claimed) = &remote.org_id
        && claimed != &org_id
    {
        tracing::error!(
            subscription = %remote.id,
            claimed_org = %claimed,
            resolved_org = %org_id,
            "Paddle subscription org mismatch; refusing to write"
        );
        return Err(AppError::InvalidState(
            "Paddle subscription org mismatch".into(),
        ));
    }

    let current = billing::subscription(&ctx.pool, &org_id).await?;
    if let Some(current) = &current
        && let Some(current_id) = &current.provider_subscription_id
        && current_id != &remote.id
        && matches!(current.status.as_str(), "active" | "past_due")
    {
        tracing::error!(
            org = %org_id,
            current_subscription = %current_id,
            incoming_subscription = %remote.id,
            "refusing to replace a live subscription with a different id"
        );
        return Ok(());
    }

    let previous_status = current.as_ref().map(|row| row.status.clone());
    let new_status = map_paddle_status(&remote.status).to_owned();
    let row = SubscriptionRow {
        org_id: org_id.clone(),
        plan: Plan::Team.as_str().to_owned(),
        billing_mode: BillingMode::Auto.as_str().to_owned(),
        provider: Some(PROVIDER.to_owned()),
        provider_customer_id: remote.customer_id.clone(),
        provider_subscription_id: Some(remote.id.clone()),
        interval: remote.interval.map(|value| value.as_str().to_owned()),
        currency: remote.currency.map(|value| value.code().to_owned()),
        seats: i32::try_from(remote.seats).unwrap_or(i32::MAX),
        status: new_status.clone(),
        current_period_end: remote.current_period_end,
        cancel_at_period_end: remote.cancel_at_period_end,
        synced_at: ctx.clock.now(),
    };
    billing::replace_subscription(&ctx.pool, &row).await?;

    if new_status == "past_due" && previous_status.as_deref() != Some("past_due") {
        let suffix = remote
            .current_period_end
            .map(|end| end.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| ctx.clock.now().format("%Y-%m-%d").to_string());
        enqueue_notification(&ctx.pool, &org_id, "payment_failed", &suffix, json!({}))
            .await
            .map_err(AppError::Internal)?;
    }
    Ok(())
}

/// Reconcile one transaction and apply prepaid effects exactly once.
pub async fn reconcile_transaction(
    ctx: &AppCtx,
    provider: &dyn PaymentProvider,
    remote: &ports::RemoteTransaction,
) -> AppResult<()> {
    let order = match billing::order_by_txn(&ctx.pool, &remote.id).await? {
        Some(order) => Some(order),
        None => match &remote.order_id {
            Some(id) => billing::order_by_id(&ctx.pool, id).await?.filter(|order| {
                order.provider_txn_id.is_none()
                    || order.provider_txn_id.as_deref() == Some(remote.id.as_str())
            }),
            None => None,
        },
    };
    let Some(order) = order else {
        // Not one of our checkouts. A declined seat-change proration leaves the
        // subscription `active`, so tell the owner the card is failing (once per
        // charge). Declined renewals turn the subscription `past_due`, which
        // `reconcile_subscription` already notifies — don't send it twice.
        if remote.status == "past_due"
            && remote.origin.as_deref() == Some("subscription_update")
            && let Some(subscription_id) = &remote.subscription_id
            && let Some(sub) =
                billing::subscription_by_provider_id(&ctx.pool, subscription_id).await?
        {
            enqueue_notification(
                &ctx.pool,
                &sub.org_id,
                "payment_failed",
                &remote.id,
                json!({}),
            )
            .await
            .map_err(AppError::Internal)?;
        }
        return Ok(());
    };

    if let Some(claimed) = &remote.org_id
        && claimed != &order.org_id
    {
        tracing::error!(
            transaction = %remote.id,
            claimed_org = %claimed,
            order_org = %order.org_id,
            "Paddle transaction org mismatch; refusing to write"
        );
        return Err(AppError::InvalidState(
            "Paddle transaction org mismatch".into(),
        ));
    }

    if let Some(subscription_id) = &remote.subscription_id {
        billing::set_order_subscription(
            &ctx.pool,
            &order.id,
            subscription_id,
            remote.customer_id.as_deref(),
        )
        .await?;
        // The mapping now exists: reconcile the subscription right away instead
        // of waiting for a subscription event that arrived first to retry.
        jobs::enqueue(
            &ctx.pool,
            "reconcile_payment",
            json!({"subscription_id": subscription_id}),
            None,
            Some(&format!("sub:{subscription_id}:bound")),
        )
        .await?;
    }

    let now = ctx.clock.now();
    if remote.status == "refunded" {
        billing::set_order_status(&ctx.pool, &order.id, "refunded").await?;
        return Ok(());
    }
    if order.status == "paid" {
        return Ok(());
    }
    let status = match remote.status.as_str() {
        "paid" | "completed" => "paid",
        "canceled" | "cancelled" => "failed",
        _ => "created",
    };
    if status != "paid" {
        billing::set_order_status(&ctx.pool, &order.id, status).await?;
        return Ok(());
    }

    let newly_paid = billing::mark_order_paid(&ctx.pool, &order.id, now).await?;
    if !newly_paid {
        return Ok(());
    }

    let org_id = order.org_id.clone();
    // Credit what was paid: the buyer can change the quantity in the checkout.
    let paid_seats = remote
        .quantity
        .and_then(|quantity| i32::try_from(quantity).ok())
        .filter(|quantity| *quantity > 0)
        .unwrap_or(order.seats);
    if paid_seats != order.seats {
        tracing::info!(
            order = %order.id,
            ordered = order.seats,
            paid = paid_seats,
            "buyer changed the seat quantity at checkout"
        );
        billing::set_order_seats(&ctx.pool, &order.id, paid_seats).await?;
    }
    match order.kind.as_str() {
        "prepaid_term" => {
            let interval = parse_interval(order.interval.as_deref()).unwrap_or(Interval::Month);
            let existing = billing::subscription(&ctx.pool, &org_id).await?;
            let start = existing
                .as_ref()
                .filter(|row| {
                    row.billing_mode == BillingMode::Prepaid.as_str()
                        && row.current_period_end.is_some_and(|end| end > now)
                })
                .and_then(|row| row.current_period_end)
                .unwrap_or(now);
            let end = add_interval(start, interval);
            billing::set_order_period(&ctx.pool, &order.id, start, end).await?;
            billing::upsert_prepaid(
                &ctx.pool,
                &org_id,
                paid_seats,
                interval.as_str(),
                order.currency.as_str(),
                end,
                now,
            )
            .await?;
        }
        "seat_topup" => {
            let existing = billing::subscription(&ctx.pool, &org_id)
                .await?
                .ok_or_else(|| AppError::InvalidState("seat top-up has no subscription".into()))?;
            let seats = existing
                .seats
                .saturating_add(paid_seats)
                .max(i32::try_from(plans::minimum_seats(0)).unwrap_or(2));
            billing::update_seats(&ctx.pool, &org_id, seats, now).await?;
        }
        _ => {}
    }
    let _ = provider;
    Ok(())
}

/// Handle a `reconcile_payment` job payload.
pub async fn reconcile_payment(ctx: &AppCtx, payload: &Value) -> anyhow::Result<()> {
    let provider = ctx
        .payment
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("billing is not configured"))?;
    let event_id = payload.get("event_id").and_then(Value::as_str);
    // Paddle's webhook simulator sends sample payloads whose entities do not
    // exist in the account; record them and stop.
    if let Some(id) = event_id.filter(|id| id.starts_with("ntfsimevt_")) {
        billing::mark_event_processed(&ctx.pool, PROVIDER, id, ctx.clock.now()).await?;
        return Ok(());
    }
    let result = async {
        if let Some(id) = payload.get("subscription_id").and_then(Value::as_str) {
            let remote = provider.fetch_subscription(id).await?;
            reconcile_subscription(ctx, provider.as_ref(), &remote)
                .await
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        } else if let Some(id) = payload.get("transaction_id").and_then(Value::as_str) {
            let remote = provider.fetch_transaction(id).await?;
            reconcile_transaction(ctx, provider.as_ref(), &remote)
                .await
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        }
        anyhow::Ok(())
    }
    .await;

    match &result {
        Ok(()) => {
            if let Some(event_id) = event_id {
                billing::mark_event_processed(&ctx.pool, PROVIDER, event_id, ctx.clock.now())
                    .await?;
            }
            if let Some(id) = payload
                .get("subscription_id")
                .or_else(|| payload.get("transaction_id"))
                .and_then(Value::as_str)
            {
                billing::mark_events_processed_for_object(&ctx.pool, PROVIDER, id, ctx.clock.now())
                    .await?;
            }
        }
        Err(error) => {
            if let Some(event_id) = event_id {
                billing::mark_event_error(&ctx.pool, PROVIDER, event_id, &error.to_string())
                    .await?;
            }
            // The provider says the object does not exist: retrying cannot help.
            if error.to_string().contains("HTTP 404") {
                tracing::error!(error = %error, "Paddle object not found; not retrying");
                return Ok(());
            }
        }
    }
    result
}

/// Enqueue reconciliation for every provider subscription (daily fallback).
pub async fn reconcile_all(ctx: &AppCtx) -> AppResult<usize> {
    let ids = billing::provider_subscription_ids(&ctx.pool).await?;
    let mut enqueued = 0;
    for id in ids {
        let key = format!("sub:{id}");
        if jobs::enqueue(
            &ctx.pool,
            "reconcile_payment",
            json!({"subscription_id": id}),
            None,
            Some(&key),
        )
        .await?
        .is_some()
        {
            enqueued += 1;
        }
    }
    Ok(enqueued)
}

/// Follow the active member count with the provider's subscription quantity.
pub async fn seat_sync(ctx: &AppCtx, org_id: &str) -> AppResult<()> {
    let Some(sub) = billing::subscription(&ctx.pool, org_id).await? else {
        return Ok(());
    };
    // Prepaid and manual organizations never call Paddle for seat changes.
    if sub.billing_mode != BillingMode::Auto.as_str() {
        return Ok(());
    }
    if sub.provider_subscription_id.is_none() {
        return Ok(());
    }
    let members = billing::member_count(&ctx.pool, org_id).await?;
    let members = u32::try_from(members.max(0)).unwrap_or(0);
    let seats = u32::try_from(sub.seats.max(0)).unwrap_or(0);
    if members > seats || (members < seats && seats > plans::minimum_seats(0)) {
        let target = plans::minimum_seats(members);
        let provider = provider(ctx)?;
        provider
            .update_seats(&to_port_subscription(&sub), target)
            .await
            .map_err(AppError::Internal)?;
        billing::update_seats(
            &ctx.pool,
            org_id,
            i32::try_from(target).unwrap_or(i32::MAX),
            ctx.clock.now(),
        )
        .await?;
        enqueue_notification(
            &ctx.pool,
            org_id,
            "seats_changed",
            &ctx.clock.now().format("%Y-%m-%d").to_string(),
            json!({"seats": target}),
        )
        .await
        .map_err(AppError::Internal)?;
    }
    Ok(())
}

fn notification_key(template: &str, org_id: &str, suffix: &str) -> String {
    format!("notify:{org_id}:{template}:{suffix}")
}

async fn enqueue_notification(
    pool: &PgPool,
    org_id: &str,
    template: &str,
    suffix: &str,
    extra: Value,
) -> anyhow::Result<()> {
    let mut payload = json!({"org_id": org_id, "template": template, "date": suffix});
    if let Some(object) = payload.as_object_mut()
        && let Some(extra) = extra.as_object()
    {
        for (key, value) in extra {
            object.insert(key.clone(), value.clone());
        }
    }
    let key = notification_key(template, org_id, suffix);
    jobs::enqueue(pool, "notify", payload, None, Some(&key)).await?;
    Ok(())
}

/// Daily task: enqueue trial/prepaid notifications. State itself is derived, so
/// this never mutates the organization.
pub async fn prepaid_expiry_check(ctx: &AppCtx) -> AppResult<()> {
    let now = ctx.clock.now();
    for sub in billing::prepaid_subscriptions(&ctx.pool).await? {
        let Some(end) = sub.current_period_end else {
            continue;
        };
        let suffix = end.format("%Y-%m-%d").to_string();
        let days = (end - now).num_days();
        if days > 0 && days <= 1 {
            enqueue_notification(
                &ctx.pool,
                &sub.org_id,
                "prepaid_expiring_1d",
                &suffix,
                json!({}),
            )
            .await?;
        } else if days > 0 && days <= 7 {
            enqueue_notification(
                &ctx.pool,
                &sub.org_id,
                "prepaid_expiring_7d",
                &suffix,
                json!({}),
            )
            .await?;
        } else if now > end + chrono::Duration::days(quota::PREPAID_GRACE_DAYS) {
            enqueue_notification(&ctx.pool, &sub.org_id, "read_only", &suffix, json!({})).await?;
        }
    }
    for org in billing::trialing_orgs(&ctx.pool).await? {
        let suffix = org.trial_ends_at.format("%Y-%m-%d").to_string();
        let days = (org.trial_ends_at - now).num_days();
        if days > 0 && days <= 3 {
            enqueue_notification(&ctx.pool, &org.id, "trial_ending_3d", &suffix, json!({})).await?;
        } else if days <= 0 {
            enqueue_notification(&ctx.pool, &org.id, "trial_ended", &suffix, json!({})).await?;
        }
    }
    Ok(())
}

/// Daily task: near/after trial reminders and the 90-day read-only notice.
///
/// Trial reminders are deduped by `notify:<org>:<template>:<trial end date>` so
/// running the task twice on the same day enqueues one job.
pub async fn trial_reminders(ctx: &AppCtx) -> AppResult<()> {
    let now = ctx.clock.now();
    for org in billing::trialing_orgs(&ctx.pool).await? {
        let suffix = org.trial_ends_at.format("%Y-%m-%d").to_string();
        let days = (org.trial_ends_at - now).num_days();
        if days > 0 && days <= 3 {
            enqueue_notification(&ctx.pool, &org.id, "trial_ending_3d", &suffix, json!({})).await?;
        } else if days <= 0 {
            enqueue_notification(&ctx.pool, &org.id, "trial_ended", &suffix, json!({})).await?;
            if now >= org.trial_ends_at + chrono::Duration::days(READ_ONLY_REMINDER_DAYS) {
                enqueue_notification(&ctx.pool, &org.id, "read_only_90d", &suffix, json!({}))
                    .await?;
            }
        }
    }

    for sub in billing::all_subscriptions(&ctx.pool).await? {
        let read_only_since = match sub.billing_mode.as_str() {
            "prepaid" => sub
                .current_period_end
                .map(|end| end + chrono::Duration::days(quota::PREPAID_GRACE_DAYS)),
            _ => {
                if matches!(sub.status.as_str(), "canceled" | "expired") {
                    sub.current_period_end.or(Some(sub.synced_at))
                } else {
                    None
                }
            }
        };
        let Some(since) = read_only_since else {
            continue;
        };
        if now >= since + chrono::Duration::days(READ_ONLY_REMINDER_DAYS) {
            let suffix = since.format("%Y-%m-%d").to_string();
            enqueue_notification(&ctx.pool, &sub.org_id, "read_only_90d", &suffix, json!({}))
                .await?;
        }
    }
    Ok(())
}

/// Days after entering read-only when the final reminder is sent (L6-8).
pub const READ_ONLY_REMINDER_DAYS: i64 = 90;

/// Test/helper accessor for an order row.
pub async fn payment_order(pool: &PgPool, id: &str) -> AppResult<Option<PaymentOrderRow>> {
    Ok(billing::order_by_id(pool, id).await?)
}
