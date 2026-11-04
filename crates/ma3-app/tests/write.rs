mod common;

use std::sync::Arc;

use common::*;
use ma3_app::adapters::FakeEmbedder;
use ma3_app::error::AppError;
use ma3_app::ids;
use ma3_app::knowledge::{self, Scope};
use ma3_core::model::{Outcome, RecordContent, RecordStatus};
use ma3_core::validate;
use ma3_store::repo::records::{self, NewRecord};
use ma3_store::repo::spaces;
use sqlx::PgPool;

#[sqlx::test(migrations = false)]
async fn private_write_is_published_immediately(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let result = knowledge::write(
        &env.ctx,
        &alice,
        write_params("私有记录标题", &long_summary("私有结论")),
    )
    .await
    .unwrap();

    assert_eq!(result.status, Some(RecordStatus::Published));
    assert!(result.publish_at.is_none());
    assert!(result.id.is_some());
    assert!(result.url.as_deref().unwrap().contains("/r/vk_"));

    let view = knowledge::get(&env.ctx, &alice, result.id.as_deref().unwrap())
        .await
        .unwrap();
    assert_eq!(view.status, RecordStatus::Published);
    assert!(view.published_at.is_some());
}

#[sqlx::test(migrations = false)]
async fn commons_write_is_pending_and_only_visible_to_author(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;

    let id = write_commons(
        &env,
        &alice,
        "数据库连接超时排查",
        &long_summary("连接超时根因"),
    )
    .await;

    let alice_hits = search_ids(&env, &alice, "数据库连接超时排查", Scope::All).await;
    assert!(
        alice_hits.contains(&id),
        "author must see their pending record"
    );
    let bob_hits = search_ids(&env, &bob, "数据库连接超时排查", Scope::All).await;
    assert!(!bob_hits.contains(&id), "pending records are author-only");

    publish(&env, &alice, &id).await;
    let bob_hits = search_ids(&env, &bob, "数据库连接超时排查", Scope::All).await;
    assert!(bob_hits.contains(&id), "published records are readable");
}

#[sqlx::test(migrations = false)]
async fn validation_collects_all_field_errors(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let error = knowledge::write(&env.ctx, &alice, write_params("x", "short"))
        .await
        .unwrap_err();
    let AppError::Validation(errors) = error else {
        panic!("expected validation, got {error:?}");
    };
    let fields: Vec<&str> = errors.iter().map(|error| error.field.as_str()).collect();
    assert!(fields.contains(&"title"));
    assert!(fields.contains(&"summary"));
}

#[sqlx::test(migrations = false)]
async fn commons_secrets_are_rejected_with_field_paths(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let error = knowledge::write(
        &env.ctx,
        &alice,
        commons_params(
            "Leaked AKIAIOSFODNN7EXAMPLE",
            &long_summary("公开记录不能包含密钥"),
        ),
    )
    .await
    .unwrap_err();
    let AppError::SecretDetected(findings) = error else {
        panic!("expected secret_detected, got {error:?}");
    };
    assert!(
        findings.iter().any(|finding| finding.field_path == "title"),
        "findings: {findings:?}"
    );
}

#[sqlx::test(migrations = false)]
async fn private_secrets_are_redacted(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let summary = format!(
        "{} 密钥 AKIAIOSFODNN7EXAMPLE 已经脱敏",
        long_summary("私有结论")
    );
    let result = knowledge::write(&env.ctx, &alice, write_params("私有密钥记录", &summary))
        .await
        .unwrap();
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.contains("redacted 1 secret"))
    );

    let view = knowledge::get(&env.ctx, &alice, result.id.as_deref().unwrap())
        .await
        .unwrap();
    assert!(view.summary.contains("[REDACTED:AwsKey]"));
    assert!(!view.summary.contains("AKIAIOSFODNN7EXAMPLE"));
}

#[sqlx::test(migrations = false)]
async fn idempotency_replay_and_conflict(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let mut params = write_params("幂等记录标题", &long_summary("幂等结论"));
    params.idempotency_key = Some("key-1".to_owned());
    let first = knowledge::write(&env.ctx, &alice, params.clone())
        .await
        .unwrap();

    let replay = knowledge::write(&env.ctx, &alice, params.clone())
        .await
        .unwrap();
    assert_eq!(first.id, replay.id);
    assert_eq!(record_count(env.pool()).await, 1);

    let mut different = params;
    different.title = "幂等记录不同标题".to_owned();
    let error = knowledge::write(&env.ctx, &alice, different)
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::IdempotencyConflict));
}

#[sqlx::test(migrations = false)]
async fn commons_daily_write_quota_is_enforced(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let bucket = day_bucket("commons_writes", env.clock.now());
    set_counter(env.pool(), "user:user:alice", &bucket, 20).await;

    let error = knowledge::write(
        &env.ctx,
        &alice,
        commons_params("配额记录标题", &long_summary("配额结论")),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::QuotaExceeded(_)), "got {error:?}");
}

#[sqlx::test(migrations = false)]
async fn dry_run_does_not_insert(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let mut params = write_params("试运行记录标题", &long_summary("试运行结论"));
    params.dry_run = true;
    let result = knowledge::write(&env.ctx, &alice, params).await.unwrap();
    assert!(result.id.is_none());
    assert_eq!(result.status, Some(RecordStatus::Published));
    assert_eq!(record_count(env.pool()).await, 0);
}

async fn insert_neighbour(
    env: &Env,
    who: &ma3_app::actor::RequestActor,
    title: &str,
    summary: &str,
    embedding: Vec<f32>,
) -> String {
    let space_id = spaces::personal_space_id(env.pool(), who.user_id())
        .await
        .unwrap()
        .unwrap();
    let content = RecordContent {
        title: title.to_owned(),
        summary: summary.to_owned(),
        outcome: Outcome::Resolved,
        ..RecordContent::default()
    };
    let validated = validate::validate_content(&content).unwrap();
    let content_hash = validate::content_hash(&validated);
    let id = ids::new_id("vk_");
    let new = NewRecord {
        id: id.clone(),
        space_id,
        author_id: who.user_id().to_owned(),
        credential_id: Some(who.credential.audit_id()),
        client: None,
        status: "published".to_owned(),
        content: validated.content.clone(),
        size_bytes: validate::size_bytes(&validated) as i32,
        content_hash: content_hash.clone(),
        search_text: validate::search_text(&validated),
        embedding: Some(embedding),
        embedding_model: Some("fake-embedding".to_owned()),
        embedding_hash: Some(content_hash),
        publish_at: None,
        published_at: Some(env.clock.now()),
        extra: serde_json::json!({}),
    };
    let mut conn = env.pool().acquire().await.unwrap();
    records::insert(&mut conn, &new).await.unwrap();
    id
}

#[sqlx::test(migrations = false)]
async fn dedupe_blocks_at_086_and_confirm_new_bypasses(pool: PgPool) {
    let mut env = Env::new(pool).await;
    env.ctx = env.ctx.clone().with_embedder(Arc::new(FakeEmbedder::new()));
    let alice = env.user("user:alice", "alice").await;

    let title = "重复检测记录标题";
    let summary = long_summary("重复检测结论");
    let fake = FakeEmbedder::new();
    let vector = fake.vector_for(&format!("{title}\n{summary}"));
    let neighbour = insert_neighbour(
        &env,
        &alice,
        title,
        &summary,
        vector_with_cosine(&vector, 0.86),
    )
    .await;

    let error = knowledge::write(&env.ctx, &alice, write_params(title, &summary))
        .await
        .unwrap_err();
    let AppError::DuplicateSuspected(candidates) = error else {
        panic!("expected duplicate_suspected, got {error:?}");
    };
    assert!(candidates.iter().any(|candidate| candidate.id == neighbour));

    let mut params = write_params(title, &summary);
    params.confirm_new = true;
    let result = knowledge::write(&env.ctx, &alice, params).await.unwrap();
    assert!(result.id.is_some());
}

#[sqlx::test(migrations = false)]
async fn similar_list_is_returned_between_warn_and_block(pool: PgPool) {
    let mut env = Env::new(pool).await;
    env.ctx = env.ctx.clone().with_embedder(Arc::new(FakeEmbedder::new()));
    let alice = env.user("user:alice", "alice").await;

    let title = "相似记录标题";
    let summary = long_summary("相似结论");
    let fake = FakeEmbedder::new();
    let vector = fake.vector_for(&format!("{title}\n{summary}"));
    let neighbour = insert_neighbour(
        &env,
        &alice,
        title,
        &summary,
        vector_with_cosine(&vector, 0.82),
    )
    .await;

    let result = knowledge::write(&env.ctx, &alice, write_params(title, &summary))
        .await
        .unwrap();
    assert!(result.id.is_some());
    let similar = result
        .similar
        .iter()
        .find(|candidate| candidate.id == neighbour)
        .expect("neighbour should be listed as similar");
    assert!((similar.similarity - 0.82).abs() < 0.01, "{similar:?}");
}
