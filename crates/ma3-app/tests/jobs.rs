mod common;

use std::sync::Arc;

use common::*;
use ma3_app::adapters::FakeEmbedder;
use ma3_app::knowledge::{self, AttestParams, AttestVerdict};
use ma3_core::model::{Outcome, RecordContent, RecordStatus};
use ma3_core::validate;
use ma3_store::repo::records::{self, NewRecord};
use ma3_store::repo::{reputation, spaces};
use sqlx::PgPool;

#[sqlx::test(migrations = false)]
async fn publish_pending_job_publishes_due_records(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let id = write_commons(
        &env,
        &alice,
        "定时发布记录标题",
        &long_summary("定时发布结论"),
    )
    .await;

    env.clock.advance(chrono::Duration::hours(73));
    knowledge::jobs::publish_pending(&env.ctx, &id)
        .await
        .unwrap();

    let view = knowledge::get(&env.ctx, &alice, &id).await.unwrap();
    assert_eq!(view.status, RecordStatus::Published);
}

#[sqlx::test(migrations = false)]
async fn embed_record_job_fills_a_missing_embedding(pool: PgPool) {
    let mut env = Env::new(pool).await;
    env.ctx = env.ctx.clone().with_embedder(Arc::new(FakeEmbedder::new()));
    let alice = env.user("user:alice", "alice").await;

    let space_id = spaces::personal_space_id(env.pool(), alice.user_id())
        .await
        .unwrap()
        .unwrap();
    let content = RecordContent {
        title: "待补向量记录标题".to_owned(),
        summary: long_summary("待补向量的结论"),
        outcome: Outcome::Resolved,
        ..RecordContent::default()
    };
    let validated = validate::validate_content(&content).unwrap();
    let id = ma3_app::ids::new_id("vk_");
    let new = NewRecord {
        id: id.clone(),
        space_id,
        author_id: alice.user_id().to_owned(),
        credential_id: None,
        client: None,
        status: "published".to_owned(),
        content: validated.content.clone(),
        size_bytes: validate::size_bytes(&validated) as i32,
        content_hash: validate::content_hash(&validated),
        search_text: validate::search_text(&validated),
        embedding: None,
        embedding_model: None,
        embedding_hash: None,
        publish_at: None,
        published_at: Some(env.clock.now()),
        extra: serde_json::json!({}),
    };
    let mut conn = env.pool().acquire().await.unwrap();
    records::insert(&mut conn, &new).await.unwrap();

    knowledge::jobs::embed_record(&env.ctx, &id).await.unwrap();

    let vector = records::embedding_vector(env.pool(), &id).await.unwrap();
    assert!(vector.is_some());
    let target = records::embedding_target(env.pool(), &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        target.embedding_hash.as_deref(),
        Some(target.content_hash.as_str())
    );
}

#[sqlx::test(migrations = false)]
async fn reputation_refresh_excludes_self_confirmations(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let record_id = publish_commons(&env, &alice, "声誉记录标题", &long_summary("声誉结论")).await;

    for who in [&alice, &bob] {
        knowledge::attest(
            &env.ctx,
            who,
            AttestParams {
                record_id: record_id.clone(),
                verdict: AttestVerdict::Confirm,
                note: None,
                reason: None,
                environment: serde_json::Map::new(),
                evidence: Vec::new(),
                search_id: None,
            },
        )
        .await
        .unwrap();
    }

    reputation::refresh(env.pool()).await.unwrap();
    assert_eq!(
        reputation::score(env.pool(), alice.user_id())
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        reputation::score(env.pool(), bob.user_id()).await.unwrap(),
        0
    );
}
