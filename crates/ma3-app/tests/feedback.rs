mod common;

use common::*;
use ma3_app::actor::Credential;
use ma3_app::context::AppConfig;
use ma3_app::error::AppError;
use ma3_app::feedback::{
    self, AdminFeedbackFilter, FeedbackInput, FeedbackKind, FeedbackSource, FeedbackStatus,
};
use ma3_core::policy::Restriction;
use serde_json::json;
use sqlx::PgPool;

fn input(kind: FeedbackKind, message: &str) -> FeedbackInput {
    FeedbackInput {
        source: FeedbackSource::Mcp,
        kind,
        message: message.to_owned(),
        query: None,
        expected: None,
        search_id: None,
        context: json!({"client": "test@1.0"}),
    }
}

#[sqlx::test(migrations = false)]
async fn submit_is_stored_as_new_and_listed_for_author(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let result = feedback::submit(
        &env.ctx,
        &alice,
        input(
            FeedbackKind::SearchMiss,
            "  Could not find how to rotate the test database.  ",
        ),
    )
    .await
    .unwrap();
    assert!(result.feedback_id.starts_with("fb_"));
    assert_eq!(result.status, "new");
    assert!(result.url.ends_with("/feedback"));

    let mine = feedback::list_mine(&env.ctx, &alice, 10).await.unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].id, result.feedback_id);
    assert_eq!(mine[0].status, "new");
    assert_eq!(
        mine[0].message,
        "Could not find how to rotate the test database."
    );
    assert_eq!(mine[0].context["client"], "test@1.0");
}

#[sqlx::test(migrations = false)]
async fn secrets_are_rejected_with_the_offending_field(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let error = feedback::submit(
        &env.ctx,
        &alice,
        input(
            FeedbackKind::Bug,
            "The key AKIAIOSFODNN7EXAMPLE was printed in an error.",
        ),
    )
    .await
    .unwrap_err();
    match error {
        AppError::SecretDetected(findings) => {
            assert_eq!(findings[0].field_path, "message");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let mut with_query = input(FeedbackKind::SearchMiss, "expected field check");
    with_query.query = Some("token=AKIAIOSFODNN7EXAMPLE".to_owned());
    let error = feedback::submit(&env.ctx, &alice, with_query)
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::SecretDetected(_)));

    assert!(
        feedback::list_mine(&env.ctx, &alice, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test(migrations = false)]
async fn lengths_are_validated(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let empty = feedback::submit(&env.ctx, &alice, input(FeedbackKind::Other, "   "))
        .await
        .unwrap_err();
    assert!(matches!(empty, AppError::Validation(errors) if errors[0].field == "message"));

    let long = "x".repeat(4_001);
    let too_long = feedback::submit(&env.ctx, &alice, input(FeedbackKind::Other, &long))
        .await
        .unwrap_err();
    assert!(matches!(too_long, AppError::Validation(errors) if errors[0].field == "message"));

    let mut with_query = input(FeedbackKind::SearchMiss, "query too long");
    with_query.query = Some("q".repeat(2_001));
    let query_long = feedback::submit(&env.ctx, &alice, with_query)
        .await
        .unwrap_err();
    assert!(matches!(query_long, AppError::Validation(errors) if errors[0].field == "query"));

    let mut with_expected = input(FeedbackKind::SearchMiss, "expected too long");
    with_expected.expected = Some("e".repeat(2_001));
    let expected_long = feedback::submit(&env.ctx, &alice, with_expected)
        .await
        .unwrap_err();
    assert!(matches!(expected_long, AppError::Validation(errors) if errors[0].field == "expected"));
}

#[sqlx::test(migrations = false)]
async fn daily_limit_is_twenty(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    for index in 0..20 {
        feedback::submit(
            &env.ctx,
            &alice,
            input(FeedbackKind::Other, &format!("feedback item {index}")),
        )
        .await
        .unwrap();
    }
    let error = feedback::submit(&env.ctx, &alice, input(FeedbackKind::Other, "one too many"))
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::RateLimited { .. }));
    assert_eq!(
        feedback::list_mine(&env.ctx, &alice, 100)
            .await
            .unwrap()
            .len(),
        20
    );

    env.clock.advance(chrono::Duration::days(1));
    feedback::submit(
        &env.ctx,
        &alice,
        input(FeedbackKind::Other, "next day is allowed"),
    )
    .await
    .unwrap();
}

#[sqlx::test(migrations = false)]
async fn read_only_credentials_and_browser_sessions_can_submit(pool: PgPool) {
    let env = Env::new(pool).await;
    let mut alice = env.user("user:alice", "alice").await;
    alice.actor.restriction = Some(Restriction {
        read_only: true,
        spaces: None,
    });
    alice.credential = Credential::ApiKey {
        key_id: "key_readonly_test".to_owned(),
    };

    let result = feedback::submit(
        &env.ctx,
        &alice,
        input(FeedbackKind::Feature, "Please add a rotate-key button."),
    )
    .await
    .unwrap();
    assert_eq!(result.status, "new");

    let session_user = env.user("user:bob", "bob").await;
    let mut session_input = input(FeedbackKind::Other, "from the web page");
    session_input.source = FeedbackSource::Web;
    feedback::submit(&env.ctx, &session_user, session_input)
        .await
        .unwrap();
}

#[sqlx::test(migrations = false)]
async fn banned_users_are_rejected(pool: PgPool) {
    let env = Env::new(pool).await;
    let mut alice = env.user("user:alice", "alice").await;
    alice.actor.banned = true;

    let error = feedback::submit(
        &env.ctx,
        &alice,
        input(FeedbackKind::Other, "should not work"),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::AccountSuspended));
}

#[sqlx::test(migrations = false)]
async fn admins_can_filter_get_and_update(pool: PgPool) {
    let mut env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let mut admin = env.user("user:admin", "admin").await;
    admin.actor.is_platform_admin = true;
    let mut config = AppConfig::for_tests();
    config.admin_user_ids.insert(admin.user_id().to_owned());
    env.ctx = env.ctx.clone().with_config(config);

    let first = feedback::submit(&env.ctx, &alice, input(FeedbackKind::Bug, "first bug"))
        .await
        .unwrap();
    feedback::submit(&env.ctx, &alice, input(FeedbackKind::Feature, "first idea"))
        .await
        .unwrap();

    let filtered = feedback::admin_list(
        &env.ctx,
        &admin,
        AdminFeedbackFilter {
            status: Some(FeedbackStatus::New),
            kind: Some(FeedbackKind::Bug),
            limit: 10,
            offset: 0,
        },
    )
    .await
    .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, first.feedback_id);

    let loaded = feedback::admin_get(&env.ctx, &admin, &first.feedback_id)
        .await
        .unwrap();
    assert_eq!(loaded.kind, "bug");

    let updated = feedback::admin_update(
        &env.ctx,
        &admin,
        &first.feedback_id,
        FeedbackStatus::Done,
        Some("Fixed in the next release."),
    )
    .await
    .unwrap();
    assert_eq!(updated.status, "done");
    assert_eq!(
        updated.admin_note.as_deref(),
        Some("Fixed in the next release.")
    );
    assert!(updated.resolved_at.is_some());

    assert!(
        feedback::admin_list(&env.ctx, &alice, AdminFeedbackFilter::default())
            .await
            .is_err()
    );
}
