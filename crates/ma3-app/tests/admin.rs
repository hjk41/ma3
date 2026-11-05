mod common;

use std::collections::HashSet;

use common::*;
use ma3_app::admin;
use ma3_app::context::AppConfig;
use ma3_app::error::AppError;
use ma3_app::org;
use ma3_core::model::OrgState;
use sqlx::PgPool;

fn admin_actor(user_id: &str) -> ma3_app::actor::RequestActor {
    let mut actor = actor(user_id);
    actor.actor.is_platform_admin = true;
    actor
}

fn with_admins(mut env: Env) -> Env {
    let config = AppConfig {
        admin_user_ids: HashSet::from(["user:admin".to_owned()]),
        ..AppConfig::for_tests()
    };
    env.ctx = env.ctx.clone().with_config(config);
    env
}

#[sqlx::test(migrations = false)]
async fn admin_access_matrix_and_manual_enterprise(pool: PgPool) {
    let env = with_admins(Env::new(pool).await);
    let owner = env.user("user:owner", "owner").await;
    let admin = admin_actor("user:admin");
    let non_admin = env.user("user:plain", "plain").await;
    let created = org::create_org(&env.ctx, &owner, "Admin Org", "admin-org")
        .await
        .unwrap();

    let error = admin::list_orgs(&env.ctx, &non_admin, None)
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::NotFound), "{error:?}");
    let rows = admin::list_orgs(&env.ctx, &admin, Some("admin"))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].slug, "admin-org");
    assert_eq!(rows[0].state, OrgState::Trialing);

    let period_end = env.clock.now() + chrono::Duration::days(365);
    admin::set_manual_enterprise(&env.ctx, &admin, "admin-org", 8, period_end, "active")
        .await
        .unwrap();

    let sub = ma3_store::repo::billing::subscription(env.pool(), &created.id)
        .await
        .unwrap()
        .expect("manual subscription");
    assert_eq!(sub.plan, "enterprise");
    assert_eq!(sub.billing_mode, "manual");
    assert_eq!(sub.seats, 8);
    assert_eq!(sub.status, "active");
    assert_eq!(sub.provider_subscription_id, None);

    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit WHERE action = 'org.manual_billing' AND target = $1",
    )
    .bind(&created.id)
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(audit, 1);
    let detail: serde_json::Value = sqlx::query_scalar(
        "SELECT detail FROM admin_audit WHERE action = 'org.manual_billing' AND target = $1",
    )
    .bind(&created.id)
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(detail["after"]["plan"], "enterprise");
    assert_eq!(detail["after"]["seats"], 8);

    admin::extend_trial(&env.ctx, &admin, "admin-org", period_end)
        .await
        .unwrap();
    let trial: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT trial_ends_at FROM orgs WHERE id = $1")
            .bind(&created.id)
            .fetch_one(env.pool())
            .await
            .unwrap();
    // Postgres keeps microseconds; Linux clocks have nanoseconds.
    assert_eq!(trial.timestamp_micros(), period_end.timestamp_micros());
    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit WHERE action = 'org.extend_trial' AND target = $1",
    )
    .bind(&created.id)
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(audit, 1);
}

#[sqlx::test(migrations = false)]
async fn manual_billing_is_refused_while_a_provider_subscription_is_live(pool: PgPool) {
    let env = with_admins(Env::new(pool).await);
    let owner = env.user("user:owner", "owner").await;
    let admin = admin_actor("user:admin");
    let created = org::create_org(&env.ctx, &owner, "Paddle Org", "paddle-org")
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO subscriptions \
         (org_id, plan, billing_mode, provider, provider_subscription_id, seats, status, \
          current_period_end, synced_at) \
         VALUES ($1, 'team', 'auto', 'paddle', 'sub_live', 4, 'active', $2, $3)",
    )
    .bind(&created.id)
    .bind(env.clock.now() + chrono::Duration::days(20))
    .bind(env.clock.now())
    .execute(env.pool())
    .await
    .unwrap();

    let error = admin::set_manual_enterprise(
        &env.ctx,
        &admin,
        "paddle-org",
        8,
        env.clock.now() + chrono::Duration::days(365),
        "active",
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::Conflict(_)), "{error:?}");

    let detail = admin::org_detail(&env.ctx, &admin, "paddle-org")
        .await
        .unwrap();
    assert!(!detail.can_edit_manual);
    assert!(detail.manual_block_reason.unwrap().contains("sub_live"));

    let sub = ma3_store::repo::billing::subscription(env.pool(), &created.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sub.plan, "team");
    assert_eq!(sub.provider_subscription_id.as_deref(), Some("sub_live"));
}
