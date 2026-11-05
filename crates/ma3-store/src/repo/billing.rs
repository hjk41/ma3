//! Billing persistence: organizations, subscription projections, one-time
//! payment orders and raw provider webhook events (architecture §4.1, §9).

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;

use crate::Result;

/// An organization as needed by billing.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct OrgRow {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub trial_ends_at: Option<DateTime<Utc>>,
}

/// The local projection of a provider subscription.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct SubscriptionRow {
    pub org_id: String,
    pub plan: String,
    pub billing_mode: String,
    pub provider: Option<String>,
    pub provider_customer_id: Option<String>,
    pub provider_subscription_id: Option<String>,
    pub interval: Option<String>,
    pub currency: Option<String>,
    pub seats: i32,
    pub status: String,
    pub current_period_end: Option<DateTime<Utc>>,
    pub cancel_at_period_end: bool,
    pub synced_at: DateTime<Utc>,
}

const SUBSCRIPTION_COLUMNS: &str = r#"
    org_id, plan, billing_mode, provider, provider_customer_id,
    provider_subscription_id, interval, currency, seats, status,
    current_period_end, cancel_at_period_end, synced_at
"#;

/// A payment order row.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct PaymentOrderRow {
    pub id: String,
    pub org_id: String,
    pub provider: String,
    pub provider_txn_id: Option<String>,
    pub provider_subscription_id: Option<String>,
    pub provider_customer_id: Option<String>,
    pub kind: String,
    pub seats: i32,
    pub interval: Option<String>,
    pub amount_minor: i64,
    pub currency: String,
    pub status: String,
    pub period_start: Option<DateTime<Utc>>,
    pub period_end: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub paid_at: Option<DateTime<Utc>>,
}

const ORDER_COLUMNS: &str = r#"
    id, org_id, provider, provider_txn_id, provider_subscription_id,
    provider_customer_id, kind, seats, interval, amount_minor, currency,
    status, period_start, period_end, created_at, paid_at
"#;

/// Values for inserting a payment order.
#[derive(Debug, Clone)]
pub struct NewPaymentOrder {
    pub id: String,
    pub org_id: String,
    pub provider: String,
    pub provider_txn_id: Option<String>,
    pub kind: String,
    pub seats: i32,
    pub interval: Option<String>,
    pub amount_minor: i64,
    pub currency: String,
    pub status: String,
    pub period_start: Option<DateTime<Utc>>,
    pub period_end: Option<DateTime<Utc>>,
}

/// Load a live organization.
pub async fn org(pool: &PgPool, org_id: &str) -> Result<Option<OrgRow>> {
    sqlx::query_as::<_, OrgRow>(
        "SELECT id, slug::text AS slug, name, trial_ends_at \
         FROM orgs WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

/// Load a live organization by slug.
pub async fn org_by_slug(pool: &PgPool, slug: &str) -> Result<Option<OrgRow>> {
    sqlx::query_as::<_, OrgRow>(
        "SELECT id, slug::text AS slug, name, trial_ends_at \
         FROM orgs WHERE slug = $1 AND deleted_at IS NULL",
    )
    .bind(slug)
    .fetch_optional(pool)
    .await
}

/// Number of active (non-deleted) members.
pub async fn member_count(pool: &PgPool, org_id: &str) -> Result<i64> {
    sqlx::query_scalar("SELECT count(*) FROM org_members WHERE org_id = $1")
        .bind(org_id)
        .fetch_one(pool)
        .await
}

/// The organization's subscription projection.
pub async fn subscription(pool: &PgPool, org_id: &str) -> Result<Option<SubscriptionRow>> {
    let sql = format!("SELECT {SUBSCRIPTION_COLUMNS} FROM subscriptions WHERE org_id = $1");
    sqlx::query_as::<_, SubscriptionRow>(&sql)
        .bind(org_id)
        .fetch_optional(pool)
        .await
}

/// Look a subscription up by its provider id (webhook reconciliation).
pub async fn subscription_by_provider_id(
    pool: &PgPool,
    provider_subscription_id: &str,
) -> Result<Option<SubscriptionRow>> {
    let sql = format!(
        "SELECT {SUBSCRIPTION_COLUMNS} FROM subscriptions WHERE provider_subscription_id = $1"
    );
    sqlx::query_as::<_, SubscriptionRow>(&sql)
        .bind(provider_subscription_id)
        .fetch_optional(pool)
        .await
}

/// Every provider subscription id, for the daily fallback reconciliation.
pub async fn provider_subscription_ids(pool: &PgPool) -> Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT provider_subscription_id FROM subscriptions \
         WHERE provider_subscription_id IS NOT NULL ORDER BY provider_subscription_id",
    )
    .fetch_all(pool)
    .await
}

/// Overwrite the subscription projection with a provider snapshot.
pub async fn replace_subscription(pool: &PgPool, row: &SubscriptionRow) -> Result<()> {
    sqlx::query(
        "INSERT INTO subscriptions \
         (org_id, plan, billing_mode, provider, provider_customer_id, provider_subscription_id, \
          interval, currency, seats, status, current_period_end, cancel_at_period_end, synced_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) \
         ON CONFLICT (org_id) DO UPDATE SET \
           plan = EXCLUDED.plan, \
           billing_mode = EXCLUDED.billing_mode, \
           provider = EXCLUDED.provider, \
           provider_customer_id = EXCLUDED.provider_customer_id, \
           provider_subscription_id = EXCLUDED.provider_subscription_id, \
           interval = EXCLUDED.interval, \
           currency = EXCLUDED.currency, \
           seats = EXCLUDED.seats, \
           status = EXCLUDED.status, \
           current_period_end = EXCLUDED.current_period_end, \
           cancel_at_period_end = EXCLUDED.cancel_at_period_end, \
           synced_at = EXCLUDED.synced_at",
    )
    .bind(&row.org_id)
    .bind(&row.plan)
    .bind(&row.billing_mode)
    .bind(&row.provider)
    .bind(&row.provider_customer_id)
    .bind(&row.provider_subscription_id)
    .bind(&row.interval)
    .bind(&row.currency)
    .bind(row.seats)
    .bind(&row.status)
    .bind(row.current_period_end)
    .bind(row.cancel_at_period_end)
    .bind(row.synced_at)
    .execute(pool)
    .await?;
    Ok(())
}

/// Upsert a prepaid subscription (no provider subscription id).
pub async fn upsert_prepaid(
    pool: &PgPool,
    org_id: &str,
    seats: i32,
    interval: &str,
    currency: &str,
    current_period_end: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO subscriptions \
         (org_id, plan, billing_mode, provider, provider_customer_id, provider_subscription_id, \
          interval, currency, seats, status, current_period_end, cancel_at_period_end, synced_at) \
         VALUES ($1,'team','prepaid','paddle',NULL,NULL,$2,$3,$4,'active',$5,false,$6) \
         ON CONFLICT (org_id) DO UPDATE SET \
           plan = 'team', \
           billing_mode = 'prepaid', \
           provider = 'paddle', \
           provider_customer_id = NULL, \
           provider_subscription_id = NULL, \
           interval = EXCLUDED.interval, \
           currency = EXCLUDED.currency, \
           seats = EXCLUDED.seats, \
           status = 'active', \
           current_period_end = EXCLUDED.current_period_end, \
           cancel_at_period_end = false, \
           synced_at = EXCLUDED.synced_at",
    )
    .bind(org_id)
    .bind(interval)
    .bind(currency)
    .bind(seats)
    .bind(current_period_end)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Update just the seat count of an existing subscription.
pub async fn update_seats(
    pool: &PgPool,
    org_id: &str,
    seats: i32,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query("UPDATE subscriptions SET seats = $2, synced_at = $3 WHERE org_id = $1")
        .bind(org_id)
        .bind(seats)
        .bind(now)
        .execute(pool)
        .await?;
    Ok(())
}

/// Insert a payment order.
pub async fn insert_order(pool: &PgPool, order: &NewPaymentOrder) -> Result<()> {
    sqlx::query(
        "INSERT INTO payment_orders \
         (id, org_id, provider, provider_txn_id, provider_subscription_id, provider_customer_id, \
          kind, seats, interval, amount_minor, currency, status, period_start, period_end) \
         VALUES ($1,$2,$3,$4,NULL,NULL,$5,$6,$7,$8,$9,$10,$11,$12)",
    )
    .bind(&order.id)
    .bind(&order.org_id)
    .bind(&order.provider)
    .bind(&order.provider_txn_id)
    .bind(&order.kind)
    .bind(order.seats)
    .bind(&order.interval)
    .bind(order.amount_minor)
    .bind(&order.currency)
    .bind(&order.status)
    .bind(order.period_start)
    .bind(order.period_end)
    .execute(pool)
    .await?;
    Ok(())
}

/// An open checkout created at or after `since`, newest first.
pub async fn recent_open_order(
    pool: &PgPool,
    org_id: &str,
    kind: &str,
    since: DateTime<Utc>,
) -> Result<Option<PaymentOrderRow>> {
    let sql = format!(
        "SELECT {ORDER_COLUMNS} FROM payment_orders \
         WHERE org_id = $1 AND kind = $2 AND status = 'created' \
           AND provider_txn_id IS NOT NULL AND created_at >= $3 \
         ORDER BY created_at DESC LIMIT 1"
    );
    sqlx::query_as::<_, PaymentOrderRow>(&sql)
        .bind(org_id)
        .bind(kind)
        .bind(since)
        .fetch_optional(pool)
        .await
}

/// Find an order by provider transaction id.
pub async fn order_by_txn(pool: &PgPool, txn_id: &str) -> Result<Option<PaymentOrderRow>> {
    let sql = format!("SELECT {ORDER_COLUMNS} FROM payment_orders WHERE provider_txn_id = $1");
    sqlx::query_as::<_, PaymentOrderRow>(&sql)
        .bind(txn_id)
        .fetch_optional(pool)
        .await
}

/// Find a server-created order that produced this provider subscription.
pub async fn order_by_subscription_id(
    pool: &PgPool,
    provider_subscription_id: &str,
) -> Result<Option<PaymentOrderRow>> {
    let sql = format!(
        "SELECT {ORDER_COLUMNS} FROM payment_orders \
         WHERE provider_subscription_id = $1 ORDER BY created_at DESC LIMIT 1"
    );
    sqlx::query_as::<_, PaymentOrderRow>(&sql)
        .bind(provider_subscription_id)
        .fetch_optional(pool)
        .await
}

/// Record the subscription/customer a server-created order produced.
pub async fn set_order_subscription(
    pool: &PgPool,
    id: &str,
    provider_subscription_id: &str,
    provider_customer_id: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "UPDATE payment_orders SET provider_subscription_id = $2, provider_customer_id = $3 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(provider_subscription_id)
    .bind(provider_customer_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Find an order by local id.
pub async fn order_by_id(pool: &PgPool, id: &str) -> Result<Option<PaymentOrderRow>> {
    let sql = format!("SELECT {ORDER_COLUMNS} FROM payment_orders WHERE id = $1");
    sqlx::query_as::<_, PaymentOrderRow>(&sql)
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Mark an order paid. Returns `false` when it was already paid (idempotency).
pub async fn mark_order_paid(pool: &PgPool, id: &str, now: DateTime<Utc>) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE payment_orders SET status = 'paid', paid_at = COALESCE(paid_at, $2) \
         WHERE id = $1 AND status <> 'paid'",
    )
    .bind(id)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Set an order's status without marking it paid.
pub async fn set_order_status(pool: &PgPool, id: &str, status: &str) -> Result<()> {
    sqlx::query("UPDATE payment_orders SET status = $2 WHERE id = $1")
        .bind(id)
        .bind(status)
        .execute(pool)
        .await?;
    Ok(())
}

/// Record the paid period on an order.
pub async fn set_order_period(
    pool: &PgPool,
    id: &str,
    period_start: DateTime<Utc>,
    period_end: DateTime<Utc>,
) -> Result<()> {
    sqlx::query("UPDATE payment_orders SET period_start = $2, period_end = $3 WHERE id = $1")
        .bind(id)
        .bind(period_start)
        .bind(period_end)
        .execute(pool)
        .await?;
    Ok(())
}

/// Record the seat count actually paid for an order.
pub async fn set_order_seats(pool: &PgPool, id: &str, seats: i32) -> Result<()> {
    sqlx::query("UPDATE payment_orders SET seats = $2 WHERE id = $1")
        .bind(id)
        .bind(seats)
        .execute(pool)
        .await?;
    Ok(())
}

/// Insert a raw webhook event; `false` means it was a duplicate.
pub async fn insert_event(
    pool: &PgPool,
    provider: &str,
    event_id: &str,
    event_type: &str,
    payload: &Value,
) -> Result<bool> {
    let row: Option<String> = sqlx::query_scalar(
        "INSERT INTO payment_events (provider, event_id, event_type, payload) \
         VALUES ($1,$2,$3,$4) ON CONFLICT (provider, event_id) DO NOTHING \
         RETURNING event_id",
    )
    .bind(provider)
    .bind(event_id)
    .bind(event_type)
    .bind(payload)
    .fetch_optional(pool)
    .await?;
    Ok(row.is_some())
}

/// Mark an event as processed.
pub async fn mark_event_processed(
    pool: &PgPool,
    provider: &str,
    event_id: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "UPDATE payment_events SET processed_at = $3, error = NULL \
         WHERE provider = $1 AND event_id = $2",
    )
    .bind(provider)
    .bind(event_id)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Mark every pending event for a provider object (subscription / transaction)
/// as processed. Coalesced webhooks share one reconcile job, so all of them
/// become "done" together.
pub async fn mark_events_processed_for_object(
    pool: &PgPool,
    provider: &str,
    object_id: &str,
    now: DateTime<Utc>,
) -> Result<u64> {
    let result = sqlx::query(
        "UPDATE payment_events SET processed_at = $3, error = NULL \
         WHERE provider = $1 AND processed_at IS NULL \
           AND payload->'data'->>'id' = $2",
    )
    .bind(provider)
    .bind(object_id)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Record a reconciliation error on an event.
pub async fn mark_event_error(
    pool: &PgPool,
    provider: &str,
    event_id: &str,
    error: &str,
) -> Result<()> {
    sqlx::query("UPDATE payment_events SET error = $3 WHERE provider = $1 AND event_id = $2")
        .bind(provider)
        .bind(event_id)
        .bind(error)
        .execute(pool)
        .await?;
    Ok(())
}

/// Every prepaid subscription (daily expiry notifications).
pub async fn prepaid_subscriptions(pool: &PgPool) -> Result<Vec<SubscriptionRow>> {
    let sql = format!(
        "SELECT {SUBSCRIPTION_COLUMNS} FROM subscriptions \
         WHERE billing_mode = 'prepaid' ORDER BY org_id"
    );
    sqlx::query_as::<_, SubscriptionRow>(&sql)
        .fetch_all(pool)
        .await
}

/// Organizations still in their trial (no subscription row).
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct TrialOrgRow {
    pub id: String,
    pub slug: String,
    pub trial_ends_at: DateTime<Utc>,
}

/// Organizations with a trial end and no subscription.
pub async fn trialing_orgs(pool: &PgPool) -> Result<Vec<TrialOrgRow>> {
    sqlx::query_as::<_, TrialOrgRow>(
        "SELECT o.id, o.slug::text AS slug, o.trial_ends_at \
         FROM orgs o LEFT JOIN subscriptions s ON s.org_id = o.id \
         WHERE o.deleted_at IS NULL AND o.trial_ends_at IS NOT NULL AND s.org_id IS NULL \
         ORDER BY o.id",
    )
    .fetch_all(pool)
    .await
}

/// Every subscription projection (read-only reminders).
pub async fn all_subscriptions(pool: &PgPool) -> Result<Vec<SubscriptionRow>> {
    let sql = format!("SELECT {SUBSCRIPTION_COLUMNS} FROM subscriptions ORDER BY org_id");
    sqlx::query_as::<_, SubscriptionRow>(&sql)
        .fetch_all(pool)
        .await
}

/// Insert or replace a manual enterprise subscription (platform admin only).
#[allow(clippy::too_many_arguments)]
pub async fn upsert_manual(
    pool: &PgPool,
    org_id: &str,
    seats: i32,
    status: &str,
    current_period_end: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO subscriptions \
         (org_id, plan, billing_mode, provider, provider_customer_id, provider_subscription_id, \
          interval, currency, seats, status, current_period_end, cancel_at_period_end, synced_at) \
         VALUES ($1,'enterprise','manual',NULL,NULL,NULL,NULL,NULL,$2,$3,$4,false,$5) \
         ON CONFLICT (org_id) DO UPDATE SET \
           plan = 'enterprise', \
           billing_mode = 'manual', \
           provider = NULL, \
           provider_customer_id = NULL, \
           provider_subscription_id = NULL, \
           interval = NULL, \
           currency = NULL, \
           seats = EXCLUDED.seats, \
           status = EXCLUDED.status, \
           current_period_end = EXCLUDED.current_period_end, \
           cancel_at_period_end = false, \
           synced_at = EXCLUDED.synced_at",
    )
    .bind(org_id)
    .bind(seats)
    .bind(status)
    .bind(current_period_end)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}
