mod common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone, Utc};
use common::*;
use ma3_app::context::AppConfig;
use ma3_app::insights;
use ma3_app::jobs;
use ma3_app::ports::{Email, Mailer, PortResult};
use sqlx::PgPool;

async fn insert_search(
    pool: &PgPool,
    user_id: &str,
    credential_id: &str,
    search_id: &str,
    source: &str,
    result_ids: Vec<String>,
    at: DateTime<Utc>,
) {
    sqlx::query(
        "INSERT INTO search_logs \
         (user_id, credential_id, query, scope, result_ids, latency_ms, search_id, source, created_at) \
         VALUES ($1, $2, 'metric fixture', 'commons', $3, 5, $4, $5, $6)",
    )
    .bind(user_id)
    .bind(credential_id)
    .bind(result_ids)
    .bind(search_id)
    .bind(source)
    .bind(at)
    .execute(pool)
    .await
    .unwrap();
}

async fn insert_event(
    pool: &PgPool,
    user_id: &str,
    credential_id: &str,
    kind: &str,
    search_id: Option<&str>,
    record_id: Option<&str>,
    at: DateTime<Utc>,
) {
    sqlx::query(
        "INSERT INTO usage_events \
         (user_id, credential_id, source, kind, search_id, record_id, created_at) \
         VALUES ($1, $2, 'mcp', $3, $4, $5, $6)",
    )
    .bind(user_id)
    .bind(credential_id)
    .bind(kind)
    .bind(search_id)
    .bind(record_id)
    .bind(at)
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = false)]
async fn product_metrics_match_hand_computed_values(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let now = env.clock.now();
    let to = now + Duration::seconds(1);
    let from = to - Duration::hours(2);
    let event_at = to - Duration::hours(1);

    let r1 = publish_commons(
        &env,
        &alice,
        "指标记录一标题",
        &long_summary("指标记录一结论"),
    )
    .await;
    let r2 = publish_commons(
        &env,
        &alice,
        "指标记录二标题",
        &long_summary("指标记录二结论"),
    )
    .await;
    let w1 = write_private(
        &env,
        &alice,
        "指标派生记录标题",
        &long_summary("指标派生结论"),
    )
    .await;
    sqlx::query(
        "INSERT INTO record_links (source_id, target_id, kind) VALUES ($1, $2, 'derived_from')",
    )
    .bind(&w1)
    .bind(&r2)
    .execute(env.pool())
    .await
    .unwrap();

    insert_search(
        env.pool(),
        bob.user_id(),
        "cred-bob",
        "srch_one",
        "mcp",
        vec![r1.clone()],
        event_at,
    )
    .await;
    insert_search(
        env.pool(),
        bob.user_id(),
        "cred-bob",
        "srch_two",
        "web",
        Vec::new(),
        event_at,
    )
    .await;
    insert_search(
        env.pool(),
        alice.user_id(),
        "cred-alice",
        "srch_three",
        "mcp",
        vec![r2.clone()],
        event_at,
    )
    .await;
    insert_search(
        env.pool(),
        alice.user_id(),
        "cred-alice",
        "srch_four",
        "mcp",
        vec![r1.clone()],
        event_at,
    )
    .await;

    insert_event(
        env.pool(),
        bob.user_id(),
        "cred-bob",
        "get",
        Some("srch_one"),
        Some(&r1),
        event_at,
    )
    .await;
    insert_event(
        env.pool(),
        alice.user_id(),
        "cred-alice",
        "write",
        Some("srch_three"),
        Some(&w1),
        event_at,
    )
    .await;
    insert_event(
        env.pool(),
        alice.user_id(),
        "cred-alice",
        "tool_error",
        None,
        None,
        event_at,
    )
    .await;
    sqlx::query("UPDATE usage_events SET tool = 'ma3_search', error_code = 'validation_failed' WHERE kind = 'tool_error'")
        .execute(env.pool())
        .await
        .unwrap();

    for (record, user, verdict) in [
        (r1.as_str(), bob.user_id(), "confirm"),
        (r1.as_str(), alice.user_id(), "confirm"),
        (r2.as_str(), bob.user_id(), "refute"),
    ] {
        sqlx::query(
            "INSERT INTO attestation_events (record_id, user_id, verdict, created_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(record)
        .bind(user)
        .bind(verdict)
        .bind(event_at)
        .execute(env.pool())
        .await
        .unwrap();
    }

    sqlx::query(
        "INSERT INTO users (id, public_id, display_name, created_at) \
         VALUES ('user:activ', 'u_activ000000', 'Activ', $1)",
    )
    .bind(to - Duration::days(10))
    .execute(env.pool())
    .await
    .unwrap();
    insert_event(
        env.pool(),
        "user:activ",
        "cred-activ",
        "get",
        None,
        None,
        to - Duration::days(8),
    )
    .await;
    sqlx::query(
        "INSERT INTO orgs (id, slug, name, created_by, trial_ends_at) \
         VALUES ('org_trial', 'trial', 'Trial Org', 'user:alice', $1)",
    )
    .bind(to - Duration::days(5))
    .execute(env.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO org_members (org_id, user_id, role) VALUES ('org_trial', 'user:activ', 'owner')",
    )
    .execute(env.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO subscriptions \
         (org_id, plan, billing_mode, seats, status, synced_at) \
         VALUES ('org_trial', 'team', 'auto', 2, 'active', $1)",
    )
    .bind(now)
    .execute(env.pool())
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO feedback (id, user_id, source, kind, message, status, created_at, updated_at) \
         VALUES ('fb_new', 'user:alice', 'web', 'bug', 'new', 'new', $1, $1), \
                ('fb_planned', 'user:alice', 'web', 'feature', 'planned', 'planned', $2, $2), \
                ('fb_done', 'user:alice', 'web', 'other', 'done', 'done', $2, $2)",
    )
    .bind(event_at)
    .bind(to - Duration::days(2))
    .execute(env.pool())
    .await
    .unwrap();

    let snapshot = insights::snapshot(&env.ctx, from, to).await.unwrap();
    assert_eq!(snapshot.searches, 4);
    assert_eq!(snapshot.searches_mcp, 3);
    assert_eq!(snapshot.searches_web, 1);
    assert_eq!(snapshot.search_hit_rate, Some(0.75));
    assert_eq!(snapshot.zero_result_rate, Some(0.25));
    assert!((snapshot.useful_hit_rate.unwrap() - 1.0 / 3.0).abs() < 1e-12);
    assert!((snapshot.reuse_rate.unwrap() - 1.0 / 3.0).abs() < 1e-12);
    assert_eq!(snapshot.writeback_per_100, Some(125.0));
    assert!((snapshot.refute_rate.unwrap() - 1.0 / 3.0).abs() < 1e-12);
    assert_eq!(snapshot.commons_external_confirms, 1);
    assert_eq!(snapshot.tool_errors, 1);
    assert_eq!(snapshot.tool_errors_per_100_searches, Some(25.0));
    assert_eq!(snapshot.wau_users, 2);
    assert_eq!(snapshot.wau_credentials, 2);
    assert_eq!(snapshot.team_wau_share, Some(0.0));
    assert_eq!(snapshot.activation_rate, Some(1.0));
    assert_eq!(snapshot.trial_conversion, Some(1.0));
    assert_eq!(snapshot.feedback_new, 1);
    assert_eq!(snapshot.feedback_open, 2);

    let gaps = insights::knowledge_gaps(&env.ctx, from, to, 20)
        .await
        .unwrap();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].query, "metric fixture");
    assert_eq!(gaps[0].count, 3);
    assert_eq!(gaps[0].zero_result_count, 1);

    let refuted = insights::most_refuted_commons(&env.ctx, from, to, 10)
        .await
        .unwrap();
    assert_eq!(refuted.len(), 1);
    assert_eq!(refuted[0].id, r2);

    let tools = insights::tool_errors(&env.ctx, from, to, 10).await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].tool, "ma3_search");
    assert_eq!(tools[0].error_code, "validation_failed");

    let summary = insights::feedback_summary(&env.ctx).await.unwrap();
    assert!(
        summary
            .iter()
            .any(|row| row.status == "new" && row.count == 1)
    );
    assert!(
        summary
            .iter()
            .any(|row| row.status == "planned" && row.count == 1)
    );
}

#[sqlx::test(migrations = false)]
async fn rollup_metrics_is_idempotent(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let now = env.clock.now();
    insert_search(
        env.pool(),
        alice.user_id(),
        "cred",
        "srch_roll",
        "mcp",
        Vec::new(),
        now - Duration::minutes(5),
    )
    .await;
    let day = now.date_naive();

    let first = insights::rollup_day(&env.ctx, day).await.unwrap();
    let count_first: i64 = sqlx::query_scalar("SELECT count(*) FROM metrics_daily WHERE day = $1")
        .bind(day)
        .fetch_one(env.pool())
        .await
        .unwrap();
    let value_first: f64 = sqlx::query_scalar(
        "SELECT value FROM metrics_daily WHERE day = $1 AND metric = 'searches'",
    )
    .bind(day)
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(first, count_first as u64);
    assert_eq!(value_first, 1.0);

    insights::rollup_day(&env.ctx, day).await.unwrap();
    let count_second: i64 = sqlx::query_scalar("SELECT count(*) FROM metrics_daily WHERE day = $1")
        .bind(day)
        .fetch_one(env.pool())
        .await
        .unwrap();
    let value_second: f64 = sqlx::query_scalar(
        "SELECT value FROM metrics_daily WHERE day = $1 AND metric = 'searches'",
    )
    .bind(day)
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(count_first, count_second);
    assert_eq!(value_first, value_second);

    let trend = insights::trend(&env.ctx, day, day).await.unwrap();
    assert_eq!(trend.len(), 1);
    assert_eq!(trend[0].values.get("searches"), Some(&1.0));
}

#[derive(Default)]
struct CaptureMailer {
    sent: Mutex<Vec<Email>>,
}

#[async_trait]
impl Mailer for CaptureMailer {
    async fn send(&self, msg: Email) -> PortResult<()> {
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }
}

#[sqlx::test(migrations = false)]
async fn weekly_digest_only_mails_verified_admins_and_dedupes_the_week(pool: PgPool) {
    let mut env = Env::new(pool).await;
    sqlx::query(
        "INSERT INTO users (id, public_id, display_name, email, locale) \
         VALUES ('user:admin', 'u_admin000000', 'Admin', 'admin@example.com', 'en-US'), \
                ('user:noemail', 'u_noemail0000', 'No Email', NULL, 'en-US')",
    )
    .execute(env.pool())
    .await
    .unwrap();
    let config = AppConfig {
        admin_user_ids: ["user:admin".to_owned(), "user:noemail".to_owned()]
            .into_iter()
            .collect(),
        ..AppConfig::for_tests()
    };
    let capture = Arc::new(CaptureMailer::default());
    env.ctx = env
        .ctx
        .clone()
        .with_config(config)
        .with_mailer(capture.clone());

    let monday = Utc.with_ymd_and_hms(2026, 11, 2, 0, 0, 0).unwrap();
    assert!(
        jobs::enqueue_weekly_digest(env.pool(), monday)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        jobs::enqueue_weekly_digest(env.pool(), monday)
            .await
            .unwrap()
            .is_none()
    );

    insights::weekly_digest(&env.ctx).await.unwrap();
    let sent = capture.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to, vec!["admin@example.com".to_owned()]);
    assert!(sent[0].subject.contains("weekly"), "{}", sent[0].subject);
    assert!(sent[0].text.contains("/admin/insights"));
}
