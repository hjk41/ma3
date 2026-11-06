mod common;

use std::collections::HashSet;

use common::*;
use ma3_app::admin;
use ma3_app::context::AppConfig;
use ma3_app::error::AppError;
use ma3_app::knowledge::{self, AttestParams, AttestVerdict};
use ma3_core::model::{FlagReason, RecordStatus};
use sqlx::PgPool;

fn with_admins(mut env: Env, user_id: &str) -> Env {
    env.ctx = env.ctx.clone().with_config(AppConfig {
        admin_user_ids: HashSet::from([user_id.to_owned()]),
        ..AppConfig::for_tests()
    });
    env
}

fn admin_actor(user_id: &str) -> ma3_app::actor::RequestActor {
    let mut actor = actor(user_id);
    actor.actor.is_platform_admin = true;
    actor
}

#[sqlx::test(migrations = false)]
async fn dashboard_counts_seeded_activity(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:author", "author").await;
    let id = publish_commons(
        &env,
        &author,
        "Dashboard seeded record",
        &long_summary("Dashboard seeded conclusion"),
    )
    .await;
    ma3_store::repo::search_logs::insert(
        env.pool(),
        author.user_id(),
        Some("session:test"),
        "dashboard seeded query",
        "commons",
        std::slice::from_ref(&id),
        5,
        env.clock.now(),
    )
    .await
    .unwrap();

    let dashboard = admin::dashboard(&env.ctx, &admin).await.unwrap();
    assert_eq!(dashboard.users_total, 2);
    assert_eq!(dashboard.users_new_7d, 2);
    assert_eq!(dashboard.users_active_search_7d, 1);
    assert_eq!(dashboard.users_active_write_7d, 1);
    assert_eq!(dashboard.daily.len(), 14);
    assert!(
        dashboard
            .records
            .iter()
            .any(|row| row.kind == "commons" && row.status == "published" && row.count >= 1)
    );
    assert_eq!(
        dashboard
            .orgs_by_state
            .iter()
            .map(|row| row.count)
            .sum::<i64>(),
        0
    );

    let denied = admin::dashboard(&env.ctx, &author).await.unwrap_err();
    assert!(matches!(denied, AppError::NotFound));
}

#[sqlx::test(migrations = false)]
async fn commons_flags_hide_and_restore_with_reason(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:flag-author", "flag-author").await;
    let reporter = env.user("user:flag-reporter", "flag-reporter").await;
    let id = publish_commons(
        &env,
        &author,
        "Flagged Commons record",
        &long_summary("Flagged Commons conclusion"),
    )
    .await;
    knowledge::attest(
        &env.ctx,
        &reporter,
        AttestParams {
            record_id: id.clone(),
            verdict: AttestVerdict::Flag,
            note: Some("contains private data".to_owned()),
            reason: Some(FlagReason::Privacy),
            environment: serde_json::Map::new(),
            evidence: Vec::new(),
            search_id: None,
        },
    )
    .await
    .unwrap();

    let private_id = write_private(
        &env,
        &author,
        "Private flagged record",
        &long_summary("Private flagged conclusion"),
    )
    .await;
    sqlx::query(
        "INSERT INTO flags (id, record_id, reporter_id, reason, note, status) \
         VALUES ('flag_private', $1, $2, 'spam', 'private note', 'open')",
    )
    .bind(&private_id)
    .bind(reporter.user_id())
    .execute(env.pool())
    .await
    .unwrap();

    let flags = admin::list_flags(&env.ctx, &admin).await.unwrap();
    assert_eq!(flags.len(), 1, "private-space flags must not be listed");
    let flag = &flags[0];
    assert_eq!(flag.record_id, id);

    admin::resolve_flag(
        &env.ctx,
        &admin,
        &flag.id,
        admin::AdminFlagAction::Hide,
        Some("leaked credentials"),
    )
    .await
    .unwrap();
    assert!(!knowledge::anonymous_visible(&env.ctx, &id).await.unwrap());
    let view = knowledge::get(&env.ctx, &author, &id).await.unwrap();
    assert_eq!(view.status, RecordStatus::Hidden);
    assert_eq!(view.hidden_reason.as_deref(), Some("leaked credentials"));

    admin::resolve_flag(
        &env.ctx,
        &admin,
        &flag.id,
        admin::AdminFlagAction::Restore,
        None,
    )
    .await
    .unwrap();
    let view = knowledge::get(&env.ctx, &author, &id).await.unwrap();
    assert_eq!(view.status, RecordStatus::Published);
    assert!(knowledge::anonymous_visible(&env.ctx, &id).await.unwrap());

    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit WHERE action IN ('flag.hide','flag.restore')",
    )
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(audits, 2);
}

#[sqlx::test(migrations = false)]
async fn ban_blocks_writes_and_searches_with_a_clear_error(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:banned", "banned-user").await;
    admin::ban_user(&env.ctx, &admin, author.user_id(), "abuse")
        .await
        .unwrap();

    let mut banned = author.clone();
    banned.actor.banned = true;
    let write = knowledge::write(
        &env.ctx,
        &banned,
        write_params("Banned write", &long_summary("Banned write conclusion")),
    )
    .await
    .unwrap_err();
    assert!(matches!(write, AppError::AccountSuspended));
    assert_eq!(write.code(), "forbidden");
    let search = knowledge::search(
        &env.ctx,
        &banned,
        ma3_app::knowledge::SearchParams {
            query: "anything".to_owned(),
            scope: ma3_app::knowledge::Scope::All,
            space: None,
            tags: Vec::new(),
            target_product: None,
            limit: 5,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(search, AppError::AccountSuspended));

    admin::unban_user(&env.ctx, &admin, author.user_id())
        .await
        .unwrap();
    write_private(
        &env,
        &author,
        "Unbanned write",
        &long_summary("Unbanned write conclusion"),
    )
    .await;
}

#[sqlx::test(migrations = false)]
async fn search_lab_is_commons_only_and_evaluates_judgments(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:lab-author", "lab-author").await;
    let private_id = write_private(
        &env,
        &author,
        "UniqueLabToken private",
        &long_summary("UniqueLabToken private conclusion"),
    )
    .await;
    let commons_id = publish_commons(
        &env,
        &author,
        "UniqueLabToken commons",
        &long_summary("UniqueLabToken commons conclusion"),
    )
    .await;

    let result = admin::run_search(&env.ctx, &admin, "UniqueLabToken", &[], 10)
        .await
        .unwrap();
    assert!(result.hits.iter().any(|hit| hit.id == commons_id));
    assert!(
        result.hits.iter().all(|hit| hit.id != private_id),
        "search lab must never include private records"
    );
    assert!(!result.hits.is_empty());
    assert!(
        result
            .hits
            .iter()
            .all(|hit| !hit.explanation.record_id.is_empty())
    );

    admin::save_judgment(&env.ctx, &admin, "UniqueLabToken", &commons_id, 3)
        .await
        .unwrap();
    let private_label = admin::save_judgment(&env.ctx, &admin, "UniqueLabToken", &private_id, 2)
        .await
        .unwrap_err();
    assert!(matches!(private_label, AppError::NotFound));

    let evaluation = admin::evaluation(&env.ctx, &admin).await.unwrap();
    assert_eq!(evaluation.queries.len(), 1);
    assert!(evaluation.average_ndcg5.unwrap_or(0.0) > 0.0);
}

#[sqlx::test(migrations = false)]
async fn abuse_scan_creates_signals_and_is_idempotent_per_day(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let scanner = env.user("user:scanner", "scanner").await;
    sqlx::query(
        r#"
        INSERT INTO records
            (id, space_id, author_id, status, title, summary, outcome, size_bytes,
             content_hash, search_text, published_at)
        SELECT 'vk_abuse_' || g, 'commons', $1, 'published', 'Abuse seed ' || g,
               'A seeded conclusion used only by the abuse scan test.', 'info', 40,
               'hash' || g, 'abuse seed ' || g, now()
        FROM generate_series(1, 2001) AS g
        "#,
    )
    .bind(scanner.user_id())
    .execute(env.pool())
    .await
    .unwrap();
    let ids: Vec<String> = (1..=2001).map(|i| format!("vk_abuse_{i}")).collect();
    sqlx::query(
        "INSERT INTO search_logs (user_id, query, scope, result_ids, latency_ms) \
         VALUES ($1, 'abuse seed query', 'commons', $2, 1)",
    )
    .bind(scanner.user_id())
    .bind(&ids)
    .execute(env.pool())
    .await
    .unwrap();

    let day = env.clock.now().date_naive();
    let first = admin::scan_day(&env.ctx, day).await.unwrap();
    assert_eq!(first.record_read_signals, 1);
    assert_eq!(first.enumeration_signals, 1);
    let count_after_first: i64 =
        sqlx::query_scalar("SELECT count(*) FROM abuse_signals WHERE user_id = $1")
            .bind(scanner.user_id())
            .fetch_one(env.pool())
            .await
            .unwrap();
    assert_eq!(count_after_first, 2);

    let second = admin::scan_day(&env.ctx, day).await.unwrap();
    assert_eq!(second, first);
    let count_after_second: i64 =
        sqlx::query_scalar("SELECT count(*) FROM abuse_signals WHERE user_id = $1")
            .bind(scanner.user_id())
            .fetch_one(env.pool())
            .await
            .unwrap();
    assert_eq!(count_after_second, 2, "rerun must not duplicate signals");

    let users = admin::search_users(&env.ctx, &admin, "scanner")
        .await
        .unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].signal_count, 2);
    assert!(users[0].signal_kinds.contains(&"record_reads".to_owned()));
}
