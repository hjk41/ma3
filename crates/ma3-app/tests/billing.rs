mod common;

use std::sync::Arc;

use chrono::{Duration, Months};
use common::*;
use ma3_app::actor::RequestActor;
use ma3_app::adapters::FakePaymentProvider;
use ma3_app::billing::{self, CheckoutMethod, CheckoutOutcome};
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use ma3_app::ports::{Currency, Interval, RemoteSubscription, RemoteTransaction};
use ma3_core::model::OrgState;
use ma3_core::plans;
use ma3_store::repo::billing as repo;
use ma3_store::repo::billing::{NewPaymentOrder, SubscriptionRow};
use serde_json::json;
use sqlx::PgPool;

async fn make_org(env: &Env, owner: &RequestActor, slug: &str) -> (String, String) {
    let org_id = format!("org_{slug}");
    let space_id = format!("sp_org_{slug}");
    let trial_end = env.clock.now() + Duration::days(14);
    sqlx::query(
        "INSERT INTO orgs (id, slug, name, created_by, trial_ends_at) VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(&org_id)
    .bind(slug)
    .bind(format!("Org {slug}"))
    .bind(owner.user_id())
    .bind(trial_end)
    .execute(env.pool())
    .await
    .unwrap();
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ($1,$2,'owner')")
        .bind(&org_id)
        .bind(owner.user_id())
        .execute(env.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO spaces (id, kind, owner_org_id) VALUES ($1,'org',$2)")
        .bind(&space_id)
        .bind(&org_id)
        .execute(env.pool())
        .await
        .unwrap();
    (org_id, space_id)
}

async fn add_member(env: &Env, org_id: &str, user: &str) -> RequestActor {
    let actor = env.user(&format!("user:{user}"), user).await;
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ($1,$2,'member')")
        .bind(org_id)
        .bind(actor.user_id())
        .execute(env.pool())
        .await
        .unwrap();
    actor
}

#[allow(clippy::too_many_arguments)]
async fn put_sub(
    env: &Env,
    org_id: &str,
    billing_mode: &str,
    status: &str,
    seats: i32,
    interval: Option<Interval>,
    currency: Option<Currency>,
    period_end: Option<chrono::DateTime<chrono::Utc>>,
    provider_sub: Option<&str>,
    customer: Option<&str>,
) {
    repo::replace_subscription(
        env.pool(),
        &SubscriptionRow {
            org_id: org_id.to_owned(),
            plan: "team".to_owned(),
            billing_mode: billing_mode.to_owned(),
            provider: Some("paddle".to_owned()),
            provider_customer_id: customer.map(ToOwned::to_owned),
            provider_subscription_id: provider_sub.map(ToOwned::to_owned),
            interval: interval.map(|value| value.as_str().to_owned()),
            currency: currency.map(|value| value.code().to_owned()),
            seats,
            status: status.to_owned(),
            current_period_end: period_end,
            cancel_at_period_end: false,
            synced_at: env.clock.now(),
        },
    )
    .await
    .unwrap();
}

async fn insert_subscription_order(env: &Env, org_id: &str, order_id: &str, txn_id: &str) {
    repo::insert_order(
        env.pool(),
        &NewPaymentOrder {
            id: order_id.to_owned(),
            org_id: org_id.to_owned(),
            provider: "paddle".to_owned(),
            provider_txn_id: Some(txn_id.to_owned()),
            kind: "subscription".to_owned(),
            seats: 2,
            interval: Some("month".to_owned()),
            amount_minor: 9_800,
            currency: "CNY".to_owned(),
            status: "created".to_owned(),
            period_start: None,
            period_end: None,
        },
    )
    .await
    .unwrap();
}

fn remote(
    org_id: &str,
    status: &str,
    seats: u32,
    interval: Interval,
    currency: Currency,
) -> RemoteSubscription {
    RemoteSubscription {
        id: "sub_1".to_owned(),
        status: status.to_owned(),
        seats,
        current_period_end: None,
        cancel_at_period_end: false,
        customer_id: Some("ctm_1".to_owned()),
        currency: Some(currency),
        interval: Some(interval),
        price_id: Some("pri_1".to_owned()),
        org_id: Some(org_id.to_owned()),
    }
}

fn ctx_with_fake(env: &Env, fake: Arc<FakePaymentProvider>) -> AppCtx {
    env.ctx.clone().with_payment(fake)
}

#[sqlx::test(migrations = false)]
async fn checkout_dedupes_double_click(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "dedupe").await;
    let fake = Arc::new(FakePaymentProvider::new());
    let ctx = ctx_with_fake(&env, fake.clone());

    let first = billing::start_checkout(
        &ctx,
        &owner,
        &org_id,
        Currency::Cny,
        Interval::Month,
        2,
        CheckoutMethod::Subscription,
    )
    .await
    .unwrap();
    let second = billing::start_checkout(
        &ctx,
        &owner,
        &org_id,
        Currency::Cny,
        Interval::Month,
        2,
        CheckoutMethod::Subscription,
    )
    .await
    .unwrap();

    let (
        CheckoutOutcome::Checkout {
            transaction_id: a, ..
        },
        CheckoutOutcome::Checkout {
            transaction_id: b, ..
        },
    ) = (first, second)
    else {
        panic!("expected two checkouts");
    };
    assert_eq!(a, b);
    assert_eq!(fake.checkout_count(), 1);
    let orders: i64 = sqlx::query_scalar("SELECT count(*) FROM payment_orders")
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(orders, 1);
}

#[sqlx::test(migrations = false)]
async fn existing_subscription_returns_the_portal(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "portal").await;
    put_sub(
        &env,
        &org_id,
        "auto",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        None,
        Some("sub_1"),
        Some("ctm_1"),
    )
    .await;
    let fake = Arc::new(FakePaymentProvider::new());
    fake.set_portal_url(
        "ctm_1",
        url::Url::parse("https://portal.paddle.test/general").unwrap(),
    );
    let ctx = ctx_with_fake(&env, fake.clone());

    let outcome = billing::start_checkout(
        &ctx,
        &owner,
        &org_id,
        Currency::Cny,
        Interval::Month,
        2,
        CheckoutMethod::Subscription,
    )
    .await
    .unwrap();

    assert_eq!(
        outcome,
        CheckoutOutcome::Portal {
            url: "https://portal.paddle.test/general".to_owned()
        }
    );
    assert_eq!(fake.checkout_count(), 0);
}

#[sqlx::test(migrations = false)]
async fn seat_sync_follows_members_for_auto_and_skips_prepaid(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (auto_org, _) = make_org(&env, &owner, "autoseat").await;
    put_sub(
        &env,
        &auto_org,
        "auto",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Usd),
        None,
        Some("sub_auto"),
        Some("ctm_auto"),
    )
    .await;
    let fake = Arc::new(FakePaymentProvider::new());
    let ctx = ctx_with_fake(&env, fake.clone());

    for name in ["bob", "carol"] {
        add_member(&env, &auto_org, name).await;
    }
    billing::seat_sync(&ctx, &auto_org).await.unwrap();

    assert_eq!(fake.update_seats_calls(), vec![("sub_auto".to_owned(), 3)]);
    let seats = repo::subscription(env.pool(), &auto_org)
        .await
        .unwrap()
        .unwrap()
        .seats;
    assert_eq!(seats, 3);

    let (prepaid_org, _) = make_org(&env, &owner, "prepaidseat").await;
    put_sub(
        &env,
        &prepaid_org,
        "prepaid",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        Some(env.clock.now() + Duration::days(20)),
        None,
        None,
    )
    .await;
    add_member(&env, &prepaid_org, "dave").await;
    billing::seat_sync(&ctx, &prepaid_org).await.unwrap();
    assert_eq!(fake.update_seats_calls().len(), 1);
}

#[sqlx::test(migrations = false)]
async fn prepaid_seats_are_enforced_and_trials_are_allowed(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "prepaidfull").await;
    put_sub(
        &env,
        &org_id,
        "prepaid",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        Some(env.clock.now() + Duration::days(20)),
        None,
        None,
    )
    .await;
    add_member(&env, &org_id, "bob").await;
    let error = billing::check_can_add_member(&env.ctx, &org_id)
        .await
        .unwrap_err();
    assert!(
        matches!(error, AppError::SeatsExhausted(_)),
        "got {error:?}"
    );

    let (trial_org, _) = make_org(&env, &owner, "trialok").await;
    billing::check_can_add_member(&env.ctx, &trial_org)
        .await
        .unwrap();

    let (expired_org, _) = make_org(&env, &owner, "expired").await;
    sqlx::query("UPDATE orgs SET trial_ends_at = $2 WHERE id = $1")
        .bind(&expired_org)
        .bind(env.clock.now() - Duration::days(1))
        .execute(env.pool())
        .await
        .unwrap();
    let error = billing::check_can_add_member(&env.ctx, &expired_org)
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::OrgReadOnly), "got {error:?}");
}

#[sqlx::test(migrations = false)]
async fn prepaid_transaction_extends_period_once(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "prepaidpay").await;
    let period_end = env.clock.now() + Duration::days(10);
    put_sub(
        &env,
        &org_id,
        "prepaid",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        Some(period_end),
        None,
        None,
    )
    .await;
    repo::insert_order(
        env.pool(),
        &NewPaymentOrder {
            id: "ord_prepaid".to_owned(),
            org_id: org_id.clone(),
            provider: "paddle".to_owned(),
            provider_txn_id: Some("txn_prepaid".to_owned()),
            kind: "prepaid_term".to_owned(),
            seats: 3,
            interval: Some("month".to_owned()),
            amount_minor: 14_700,
            currency: "CNY".to_owned(),
            status: "created".to_owned(),
            period_start: None,
            period_end: None,
        },
    )
    .await
    .unwrap();

    let fake = Arc::new(FakePaymentProvider::new());
    fake.set_transaction(RemoteTransaction {
        id: "txn_prepaid".to_owned(),
        status: "completed".to_owned(),
        amount_minor: 14_700,
        currency: Some(Currency::Cny),
        subscription_id: None,
        customer_id: None,
        org_id: Some(org_id.clone()),
        kind: Some("prepaid_term".to_owned()),
        order_id: Some("ord_prepaid".to_owned()),
        quantity: None,
        origin: None,
    });
    let ctx = ctx_with_fake(&env, fake);

    billing::reconcile_payment(&ctx, &json!({"transaction_id": "txn_prepaid"}))
        .await
        .unwrap();
    let after_first = repo::subscription(env.pool(), &org_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_first.seats, 3);
    assert_eq!(
        after_first.current_period_end,
        Some(period_end + Months::new(1))
    );
    let order = repo::order_by_id(env.pool(), "ord_prepaid")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.status, "paid");

    billing::reconcile_payment(&ctx, &json!({"transaction_id": "txn_prepaid"}))
        .await
        .unwrap();
    let after_second = repo::subscription(env.pool(), &org_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after_second.current_period_end,
        after_first.current_period_end
    );
}

#[sqlx::test(migrations = false)]
async fn prepaid_topup_is_prorated(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "topup").await;
    put_sub(
        &env,
        &org_id,
        "prepaid",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        Some(env.clock.now() + Duration::days(10)),
        None,
        None,
    )
    .await;
    let fake = Arc::new(FakePaymentProvider::new());
    let ctx = ctx_with_fake(&env, fake.clone());

    let outcome = billing::topup_prepaid(&ctx, &owner, &org_id, 1)
        .await
        .unwrap();
    assert!(matches!(outcome, CheckoutOutcome::Checkout { .. }));
    let expected = plans::seat_topup_amount(
        plans::team_term_price(Currency::Cny, Interval::Month),
        1,
        10,
        30,
    );
    assert_eq!(expected, 1_634);

    let calls = fake.calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        ma3_app::adapters::FakeCall::CreateOneTime {
            org_id: called_org,
            kind,
            amount_minor,
            ..
        } => {
            assert_eq!(called_org, &org_id);
            assert_eq!(*kind, ma3_app::ports::PaymentOrderKind::SeatTopup);
            assert_eq!(*amount_minor, 1_634);
        }
        other => panic!("unexpected call: {other:?}"),
    }
}

#[sqlx::test(migrations = false)]
async fn webhook_duplicate_is_stored_and_enqueued_once(pool: PgPool) {
    let env = Env::new(pool).await;
    let fake = Arc::new(FakePaymentProvider::new());
    let ctx = ctx_with_fake(&env, fake);
    let body = br#"{"event_id":"evt_1","event_type":"subscription.updated","data":{"id":"sub_1"}}"#;

    billing::handle_webhook(&ctx, &http::HeaderMap::new(), body)
        .await
        .unwrap();
    billing::handle_webhook(&ctx, &http::HeaderMap::new(), body)
        .await
        .unwrap();

    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM payment_events")
        .fetch_one(env.pool())
        .await
        .unwrap();
    let jobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs WHERE kind = 'reconcile_payment'")
            .fetch_one(env.pool())
            .await
            .unwrap();
    assert_eq!(events, 1);
    assert_eq!(jobs, 1);
}

#[sqlx::test(migrations = false)]
async fn out_of_order_events_converge_to_the_provider_state(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "outoforder").await;
    put_sub(
        &env,
        &org_id,
        "auto",
        "past_due",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        None,
        Some("sub_1"),
        Some("ctm_1"),
    )
    .await;
    let fake = Arc::new(FakePaymentProvider::new());
    fake.set_subscription(remote(&org_id, "active", 2, Interval::Month, Currency::Cny));
    let ctx = ctx_with_fake(&env, fake);

    // An older past_due event arrives after the provider has already recovered.
    billing::reconcile_payment(&ctx, &json!({"subscription_id": "sub_1"}))
        .await
        .unwrap();
    billing::reconcile_payment(&ctx, &json!({"subscription_id": "sub_1"}))
        .await
        .unwrap();

    let sub = repo::subscription(env.pool(), &org_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sub.status, "active");
}

#[sqlx::test(migrations = false)]
async fn lifecycle_trial_past_due_cancel_resubscribe(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "lifecycle").await;
    let fake = Arc::new(FakePaymentProvider::new());
    let ctx = ctx_with_fake(&env, fake.clone());

    let state = billing::billing_snapshot_for_owner(&ctx, &owner, "lifecycle")
        .await
        .unwrap()
        .state;
    assert_eq!(state, OrgState::Trialing);
    billing::check_can_add_member(&ctx, &org_id).await.unwrap();

    insert_subscription_order(&env, &org_id, "ord_lifecycle", "txn_lifecycle").await;
    fake.set_transaction(RemoteTransaction {
        id: "txn_lifecycle".to_owned(),
        status: "completed".to_owned(),
        amount_minor: 9_800,
        currency: Some(Currency::Cny),
        subscription_id: Some("sub_1".to_owned()),
        customer_id: Some("ctm_1".to_owned()),
        org_id: Some(org_id.clone()),
        kind: Some("subscription".to_owned()),
        order_id: Some("ord_lifecycle".to_owned()),
        quantity: None,
        origin: None,
    });
    billing::reconcile_payment(&ctx, &json!({"transaction_id": "txn_lifecycle"}))
        .await
        .unwrap();

    fake.set_subscription(remote(&org_id, "active", 2, Interval::Month, Currency::Cny));
    billing::reconcile_payment(&ctx, &json!({"subscription_id": "sub_1"}))
        .await
        .unwrap();
    assert_eq!(
        billing::billing_snapshot_for_owner(&ctx, &owner, "lifecycle")
            .await
            .unwrap()
            .state,
        OrgState::Active
    );

    fake.set_subscription(remote(
        &org_id,
        "past_due",
        2,
        Interval::Month,
        Currency::Cny,
    ));
    billing::reconcile_payment(&ctx, &json!({"subscription_id": "sub_1"}))
        .await
        .unwrap();
    assert_eq!(
        billing::billing_snapshot_for_owner(&ctx, &owner, "lifecycle")
            .await
            .unwrap()
            .state,
        OrgState::PastDue
    );
    billing::check_can_add_member(&ctx, &org_id).await.unwrap();

    fake.set_subscription(remote(
        &org_id,
        "canceled",
        2,
        Interval::Month,
        Currency::Cny,
    ));
    billing::reconcile_payment(&ctx, &json!({"subscription_id": "sub_1"}))
        .await
        .unwrap();
    assert_eq!(
        billing::billing_snapshot_for_owner(&ctx, &owner, "lifecycle")
            .await
            .unwrap()
            .state,
        OrgState::ReadOnly
    );
    assert!(matches!(
        billing::check_can_add_member(&ctx, &org_id)
            .await
            .unwrap_err(),
        AppError::OrgReadOnly
    ));

    fake.set_subscription(remote(&org_id, "active", 2, Interval::Month, Currency::Cny));
    billing::reconcile_payment(&ctx, &json!({"subscription_id": "sub_1"}))
        .await
        .unwrap();
    assert_eq!(
        billing::billing_snapshot_for_owner(&ctx, &owner, "lifecycle")
            .await
            .unwrap()
            .state,
        OrgState::Active
    );
}

#[sqlx::test(migrations = false)]
async fn expiry_check_enqueues_stable_notification_templates(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "expiry").await;
    put_sub(
        &env,
        &org_id,
        "prepaid",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        Some(env.clock.now() + Duration::days(5)),
        None,
        None,
    )
    .await;
    let (trial_org, _) = make_org(&env, &owner, "trialsoon").await;
    sqlx::query("UPDATE orgs SET trial_ends_at = $2 WHERE id = $1")
        .bind(&trial_org)
        .bind(env.clock.now() + Duration::days(2))
        .execute(env.pool())
        .await
        .unwrap();

    billing::prepaid_expiry_check(&env.ctx).await.unwrap();

    let templates: Vec<String> = sqlx::query_scalar(
        "SELECT payload->>'template' FROM jobs WHERE kind = 'notify' ORDER BY payload->>'template'",
    )
    .fetch_all(env.pool())
    .await
    .unwrap();
    assert_eq!(
        templates,
        vec![
            "prepaid_expiring_7d".to_owned(),
            "trial_ending_3d".to_owned()
        ]
    );
}

#[sqlx::test(migrations = false)]
async fn reconcile_all_enqueues_each_subscription_once(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "reconcileall").await;
    put_sub(
        &env,
        &org_id,
        "auto",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        None,
        Some("sub_all"),
        Some("ctm_all"),
    )
    .await;

    assert_eq!(billing::reconcile_all(&env.ctx).await.unwrap(), 1);
    assert_eq!(billing::reconcile_all(&env.ctx).await.unwrap(), 0);
    let payload: serde_json::Value =
        sqlx::query_scalar("SELECT payload FROM jobs WHERE kind = 'reconcile_payment'")
            .fetch_one(env.pool())
            .await
            .unwrap();
    assert_eq!(payload["subscription_id"], "sub_all");
}

#[sqlx::test(migrations = false)]
async fn attacker_custom_data_cannot_bind_a_victim_org(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "victim").await;
    put_sub(
        &env,
        &org_id,
        "auto",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        None,
        Some("sub_victim"),
        Some("ctm_victim"),
    )
    .await;
    let fake = Arc::new(FakePaymentProvider::new());
    let ctx = ctx_with_fake(&env, fake.clone());

    // A subscription that only claims the victim org in custom_data, with no
    // server-created order, must not resolve.
    fake.set_subscription(RemoteSubscription {
        id: "sub_attacker".to_owned(),
        status: "canceled".to_owned(),
        seats: 2,
        current_period_end: None,
        cancel_at_period_end: false,
        customer_id: Some("ctm_attacker".to_owned()),
        currency: Some(Currency::Cny),
        interval: Some(Interval::Month),
        price_id: None,
        org_id: Some(org_id.clone()),
    });
    assert!(
        billing::reconcile_payment(&ctx, &json!({"subscription_id": "sub_attacker"}))
            .await
            .is_err()
    );

    // Same for a transaction we never created.
    fake.set_transaction(RemoteTransaction {
        id: "txn_attacker".to_owned(),
        status: "completed".to_owned(),
        amount_minor: 1,
        currency: Some(Currency::Cny),
        subscription_id: Some("sub_attacker".to_owned()),
        customer_id: Some("ctm_attacker".to_owned()),
        org_id: Some(org_id.clone()),
        kind: Some("subscription".to_owned()),
        order_id: None,
        quantity: None,
        origin: None,
    });
    billing::reconcile_payment(&ctx, &json!({"transaction_id": "txn_attacker"}))
        .await
        .unwrap();

    let row = repo::subscription(env.pool(), &org_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "active");
    assert_eq!(row.provider_subscription_id.as_deref(), Some("sub_victim"));
    let orders: i64 = sqlx::query_scalar("SELECT count(*) FROM payment_orders")
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(orders, 0);
}

#[sqlx::test(migrations = false)]
async fn second_subscription_cannot_replace_a_live_one(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "secondsub").await;
    put_sub(
        &env,
        &org_id,
        "auto",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        None,
        Some("sub_first"),
        Some("ctm_1"),
    )
    .await;
    insert_subscription_order(&env, &org_id, "ord_second", "txn_second").await;
    repo::set_order_subscription(env.pool(), "ord_second", "sub_second", Some("ctm_1"))
        .await
        .unwrap();
    let fake = Arc::new(FakePaymentProvider::new());
    let ctx = ctx_with_fake(&env, fake.clone());
    fake.set_subscription(RemoteSubscription {
        id: "sub_second".to_owned(),
        status: "active".to_owned(),
        seats: 2,
        current_period_end: None,
        cancel_at_period_end: false,
        customer_id: Some("ctm_1".to_owned()),
        currency: Some(Currency::Cny),
        interval: Some(Interval::Month),
        price_id: None,
        org_id: Some(org_id.clone()),
    });

    billing::reconcile_payment(&ctx, &json!({"subscription_id": "sub_second"}))
        .await
        .unwrap();

    let row = repo::subscription(env.pool(), &org_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.provider_subscription_id.as_deref(), Some("sub_first"));
}

#[sqlx::test(migrations = false)]
async fn custom_data_org_mismatch_is_rejected_without_writing(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "mismatch").await;
    put_sub(
        &env,
        &org_id,
        "auto",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        None,
        Some("sub_1"),
        Some("ctm_1"),
    )
    .await;
    let fake = Arc::new(FakePaymentProvider::new());
    let ctx = ctx_with_fake(&env, fake.clone());
    fake.set_subscription(remote(
        "org_someone_else",
        "canceled",
        2,
        Interval::Month,
        Currency::Cny,
    ));

    assert!(
        billing::reconcile_payment(&ctx, &json!({"subscription_id": "sub_1"}))
            .await
            .is_err()
    );
    let row = repo::subscription(env.pool(), &org_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "active");
}

#[sqlx::test(migrations = false)]
async fn past_due_notification_fires_only_on_transition(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "notifyonce").await;
    put_sub(
        &env,
        &org_id,
        "auto",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        Some(env.clock.now() + Duration::days(20)),
        Some("sub_1"),
        Some("ctm_1"),
    )
    .await;
    let fake = Arc::new(FakePaymentProvider::new());
    fake.set_subscription(remote(
        &org_id,
        "past_due",
        2,
        Interval::Month,
        Currency::Cny,
    ));
    let ctx = ctx_with_fake(&env, fake);

    billing::reconcile_payment(&ctx, &json!({"subscription_id": "sub_1"}))
        .await
        .unwrap();
    billing::reconcile_payment(&ctx, &json!({"subscription_id": "sub_1"}))
        .await
        .unwrap();

    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs \
         WHERE kind = 'notify' AND payload->>'template' = 'payment_failed'",
    )
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test(migrations = false)]
async fn one_reconcile_marks_all_coalesced_events_processed(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "coalesce").await;
    put_sub(
        &env,
        &org_id,
        "auto",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Cny),
        None,
        Some("sub_1"),
        Some("ctm_1"),
    )
    .await;
    let fake = Arc::new(FakePaymentProvider::new());
    fake.set_subscription(remote(&org_id, "active", 2, Interval::Month, Currency::Cny));
    let ctx = ctx_with_fake(&env, fake);

    for event_id in ["evt_coalesce_1", "evt_coalesce_2"] {
        let body = format!(
            r#"{{"event_id":"{event_id}","event_type":"subscription.updated","data":{{"id":"sub_1"}}}}"#
        );
        billing::handle_webhook(&ctx, &http::HeaderMap::new(), body.as_bytes())
            .await
            .unwrap();
    }
    let payload: serde_json::Value =
        sqlx::query_scalar("SELECT payload FROM jobs WHERE kind = 'reconcile_payment'")
            .fetch_one(env.pool())
            .await
            .unwrap();
    billing::reconcile_payment(&ctx, &payload).await.unwrap();

    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM payment_events WHERE processed_at IS NULL")
            .fetch_one(env.pool())
            .await
            .unwrap();
    assert_eq!(pending, 0);
}

#[sqlx::test(migrations = false)]
async fn sandbox_checkout_is_limited_to_platform_admins(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "sandboxed").await;
    let fake = Arc::new(FakePaymentProvider::sandbox());
    let ctx = ctx_with_fake(&env, fake.clone());

    let error = billing::start_checkout(
        &ctx,
        &owner,
        &org_id,
        Currency::Usd,
        Interval::Month,
        2,
        CheckoutMethod::Subscription,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("test mode"), "{error}");

    let mut config = (*ctx.config).clone();
    config.admin_user_ids.insert("user:owner".to_owned());
    let admin_ctx = AppCtx {
        config: Arc::new(config),
        ..ctx.clone()
    };
    billing::start_checkout(
        &admin_ctx,
        &owner,
        &org_id,
        Currency::Usd,
        Interval::Month,
        2,
        CheckoutMethod::Subscription,
    )
    .await
    .unwrap();
}

#[sqlx::test(migrations = false)]
async fn simulated_and_missing_objects_do_not_retry_forever(pool: PgPool) {
    let env = Env::new(pool).await;
    let fake = Arc::new(FakePaymentProvider::new());
    let ctx = ctx_with_fake(&env, fake);

    // Paddle's webhook simulator: sample entity ids that do not exist.
    billing::reconcile_payment(
        &ctx,
        &json!({"event_id": "ntfsimevt_01test", "transaction_id": "txn_01doesnotexist"}),
    )
    .await
    .unwrap();
}

#[sqlx::test(migrations = false)]
async fn prepaid_credits_the_quantity_actually_paid(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "paidqty").await;
    repo::insert_order(
        env.pool(),
        &NewPaymentOrder {
            id: "ord_qty".to_owned(),
            org_id: org_id.clone(),
            provider: "paddle".to_owned(),
            provider_txn_id: Some("txn_qty".to_owned()),
            kind: "prepaid_term".to_owned(),
            seats: 3,
            interval: Some("month".to_owned()),
            amount_minor: 14_700,
            currency: "CNY".to_owned(),
            status: "created".to_owned(),
            period_start: None,
            period_end: None,
        },
    )
    .await
    .unwrap();

    // The buyer raised the quantity from 3 to 5 in Paddle's checkout.
    let fake = Arc::new(FakePaymentProvider::new());
    fake.set_transaction(RemoteTransaction {
        id: "txn_qty".to_owned(),
        status: "completed".to_owned(),
        amount_minor: 24_500,
        currency: Some(Currency::Cny),
        subscription_id: None,
        customer_id: None,
        org_id: Some(org_id.clone()),
        kind: Some("prepaid_term".to_owned()),
        order_id: Some("ord_qty".to_owned()),
        quantity: Some(5),
        origin: None,
    });
    let ctx = ctx_with_fake(&env, fake);
    billing::reconcile_payment(&ctx, &json!({"transaction_id": "txn_qty"}))
        .await
        .unwrap();

    let sub = repo::subscription(env.pool(), &org_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sub.seats, 5);
    let order = repo::order_by_id(env.pool(), "ord_qty")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.seats, 5);
}

#[sqlx::test(migrations = false)]
async fn declined_proration_on_active_subscription_notifies_once(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "declined").await;
    put_sub(
        &env,
        &org_id,
        "auto",
        "active",
        3,
        Some(Interval::Month),
        Some(Currency::Usd),
        Some(env.clock.now() + Duration::days(20)),
        Some("sub_declined"),
        Some("ctm_declined"),
    )
    .await;
    let fake = Arc::new(FakePaymentProvider::new());
    fake.set_transaction(RemoteTransaction {
        id: "txn_proration".to_owned(),
        status: "past_due".to_owned(),
        amount_minor: 1_306,
        currency: Some(Currency::Usd),
        subscription_id: Some("sub_declined".to_owned()),
        customer_id: Some("ctm_declined".to_owned()),
        org_id: None,
        kind: None,
        order_id: None,
        quantity: Some(3),
        origin: Some("subscription_update".to_owned()),
    });
    let ctx = ctx_with_fake(&env, fake);
    for _ in 0..2 {
        billing::reconcile_payment(&ctx, &json!({"transaction_id": "txn_proration"}))
            .await
            .unwrap();
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'notify' AND payload->>'template' = 'payment_failed'",
    )
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test(migrations = false)]
async fn declined_renewal_transaction_does_not_notify_twice(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let (org_id, _) = make_org(&env, &owner, "renewalfail").await;
    put_sub(
        &env,
        &org_id,
        "auto",
        "active",
        2,
        Some(Interval::Month),
        Some(Currency::Usd),
        Some(env.clock.now() + Duration::days(1)),
        Some("sub_renew"),
        Some("ctm_renew"),
    )
    .await;
    let fake = Arc::new(FakePaymentProvider::new());
    fake.set_transaction(RemoteTransaction {
        id: "txn_renewal".to_owned(),
        status: "past_due".to_owned(),
        amount_minor: 2_613,
        currency: Some(Currency::Usd),
        subscription_id: Some("sub_renew".to_owned()),
        customer_id: Some("ctm_renew".to_owned()),
        org_id: None,
        kind: None,
        order_id: None,
        quantity: Some(2),
        origin: Some("subscription_recurring".to_owned()),
    });
    let ctx = ctx_with_fake(&env, fake);
    billing::reconcile_payment(&ctx, &json!({"transaction_id": "txn_renewal"}))
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'notify' AND payload->>'template' = 'payment_failed'",
    )
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(
        count, 0,
        "renewal failures are notified by the subscription transition"
    );
}
