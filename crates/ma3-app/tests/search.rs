mod common;

use common::*;
use ma3_app::knowledge::{self, AttestParams, AttestVerdict, Scope, SearchParams, WriteParams};
use ma3_core::model::{LinkKind, LinkSpec, RecordId, SpaceKind};
use sqlx::PgPool;

fn search_params(query: &str) -> SearchParams {
    SearchParams {
        query: query.to_owned(),
        scope: Scope::All,
        space: None,
        tags: Vec::new(),
        target_product: None,
        target_component: None,
        limit: 20,
    }
}

#[sqlx::test(migrations = false)]
async fn private_results_rank_above_commons_at_equal_relevance(pool: PgPool) {
    use std::sync::Arc;

    use ma3_app::adapters::FakeEmbedder;
    use ma3_app::ports::Embedder;
    use ma3_store::repo::records;

    let mut env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let title = "相同相关度记录标题";
    let summary = long_summary("相同相关度结论");

    let private_id = write_private(&env, &alice, title, &summary).await;
    let commons_id = publish_commons(&env, &alice, title, &summary).await;

    // Give each record rank 1 in exactly one channel so RRF relevance ties.
    env.ctx = env.ctx.clone().with_embedder(Arc::new(FakeEmbedder::new()));
    let fake = FakeEmbedder::new();
    let query_vector = fake.embed_query(title).await.unwrap();
    let near_vector = vector_with_cosine(&query_vector, 0.9);
    // The trigram channel orders equal-similarity rows by id ascending.
    let vector_first = if private_id < commons_id {
        commons_id.clone()
    } else {
        private_id.clone()
    };
    let vector_second = if vector_first == private_id {
        commons_id.clone()
    } else {
        private_id.clone()
    };
    for (id, vector) in [(vector_first, query_vector), (vector_second, near_vector)] {
        let record = records::get(env.pool(), &id).await.unwrap().unwrap();
        records::set_embedding(
            env.pool(),
            &id,
            &vector,
            "fake-embedding",
            &record.content_hash,
        )
        .await
        .unwrap();
    }

    let response = knowledge::search(&env.ctx, &alice, search_params(title))
        .await
        .unwrap();
    let ids: Vec<&str> = response.results.iter().map(|hit| hit.id.as_str()).collect();
    assert!(ids.contains(&private_id.as_str()));
    assert!(ids.contains(&commons_id.as_str()));
    assert_eq!(
        response.results[0].id, private_id,
        "private result should win the tie: {ids:?}"
    );
    assert_eq!(response.results[0].space.kind, SpaceKind::Personal);
}

#[sqlx::test(migrations = false)]
async fn superseded_records_are_dropped(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let old = publish_commons(&env, &alice, "旧结论记录标题", &long_summary("旧的结论")).await;

    let mut params = commons_params("新结论记录标题", &long_summary("替代旧结论的新结论"));
    params.links = vec![LinkSpec {
        kind: LinkKind::Supersedes,
        target_id: RecordId::new(old.clone()),
    }];
    let new = knowledge::write(&env.ctx, &alice, params).await.unwrap();
    let new_id = new.id.unwrap();
    publish(&env, &alice, &new_id).await;

    let hits = search_ids(&env, &alice, "旧结论记录标题", Scope::All).await;
    assert!(!hits.contains(&old), "superseded record must be dropped");
}

#[sqlx::test(migrations = false)]
async fn author_self_confirm_is_displayed_but_does_not_reorder(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let title = "自确认排序记录";
    let summary = long_summary("自确认结论");

    let first = publish_commons(&env, &alice, title, &summary).await;
    env.clock.advance(chrono::Duration::seconds(5));
    let second = publish_commons(&env, &alice, title, &summary).await;

    let before = search_ids(&env, &alice, title, Scope::All).await;
    assert!(before.contains(&first));
    assert!(before.contains(&second));

    knowledge::attest(
        &env.ctx,
        &alice,
        AttestParams {
            record_id: first.clone(),
            verdict: AttestVerdict::Confirm,
            note: Some("作者复核".to_owned()),
            reason: None,
            environment: serde_json::Map::new(),
            evidence: Vec::new(),
            search_id: None,
        },
    )
    .await
    .unwrap();

    let response = knowledge::search(&env.ctx, &alice, search_params(title))
        .await
        .unwrap();
    let after: Vec<String> = response.results.iter().map(|hit| hit.id.clone()).collect();
    assert_eq!(
        before, after,
        "author self-confirm must not reorder results"
    );
    let hit = response.results.iter().find(|hit| hit.id == first).unwrap();
    assert!(hit.attestations.author_reviewed);
}

#[sqlx::test(migrations = false)]
async fn lexical_only_search_finds_chinese_text(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let id = publish_commons(
        &env,
        &alice,
        "数据库连接超时排查",
        &long_summary("数据库连接超时排查的完整步骤"),
    )
    .await;

    let response = knowledge::search(&env.ctx, &alice, search_params("连接超时"))
        .await
        .unwrap();
    assert!(
        response.results.iter().any(|hit| hit.id == id),
        "results: {:?}",
        response
            .results
            .iter()
            .map(|hit| &hit.id)
            .collect::<Vec<_>>()
    );
    assert!(
        response
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("not configured")),
        "notice: {:?}",
        response.notice
    );
}

#[sqlx::test(migrations = false)]
async fn identifier_channel_finds_symbols(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let id = write_private(
        &env,
        &alice,
        "UND_ERR_CONNECT_TIMEOUT 排查",
        &long_summary("UND_ERR_CONNECT_TIMEOUT 的根因"),
    )
    .await;

    let hits = search_ids(&env, &alice, "UND_ERR_CONNECT_TIMEOUT", Scope::All).await;
    assert!(hits.contains(&id));
}

#[sqlx::test(migrations = false)]
async fn commons_read_quota_truncates_results(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let title = "配额检索记录";
    let summary = long_summary("配额检索结论");

    let private_id = write_private(&env, &alice, title, &summary).await;
    let commons_a = publish_commons(&env, &alice, title, &summary).await;
    let commons_b = publish_commons(&env, &alice, title, &summary).await;

    let bucket = day_bucket("commons_reads", env.clock.now());
    set_counter(env.pool(), "user:user:alice", &bucket, 199).await;

    let response = knowledge::search(&env.ctx, &alice, search_params(title))
        .await
        .unwrap();
    let ids: Vec<&str> = response.results.iter().map(|hit| hit.id.as_str()).collect();
    assert!(ids.contains(&private_id.as_str()));
    let commons_returned = ids
        .iter()
        .filter(|id| **id == commons_a || **id == commons_b)
        .count();
    assert_eq!(commons_returned, 1, "only one Commons result may fit");
    assert!(
        response
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("truncated"))
    );

    set_counter(env.pool(), "user:user:alice", &bucket, 200).await;
    let response = knowledge::search(&env.ctx, &alice, search_params(title))
        .await
        .unwrap();
    assert_eq!(response.results.len(), 1);
    assert_eq!(response.results[0].id, private_id);
    assert!(
        response
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("private results only"))
    );
}

#[sqlx::test(migrations = false)]
async fn get_commons_counts_toward_the_daily_read_quota(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let commons_id = publish_commons(
        &env,
        &alice,
        "读取配额记录标题",
        &long_summary("读取配额结论"),
    )
    .await;
    let private_id = write_private(
        &env,
        &alice,
        "读取配额私有标题",
        &long_summary("读取配额私有结论"),
    )
    .await;

    let bucket = day_bucket("commons_reads", env.clock.now());
    set_counter(env.pool(), "user:user:alice", &bucket, 200).await;

    let error = knowledge::get(&env.ctx, &alice, &commons_id)
        .await
        .unwrap_err();
    assert!(matches!(error, ma3_app::error::AppError::QuotaExceeded(_)));
    assert!(knowledge::get(&env.ctx, &alice, &private_id).await.is_ok());

    let usage = knowledge::usage(&env.ctx, &alice).await.unwrap();
    assert_eq!(usage.commons_reads_today.limit, Some(200));
    assert!(
        usage
            .spaces
            .iter()
            .any(|space| space.kind == SpaceKind::Commons)
    );
}

#[sqlx::test(migrations = false)]
async fn tags_and_target_product_filter_results(pool: PgPool) {
    use std::sync::Arc;

    use ma3_app::adapters::FakeEmbedder;

    let mut env = Env::new(pool).await;
    env.ctx = env.ctx.clone().with_embedder(Arc::new(FakeEmbedder::new()));
    let alice = env.user("user:alice", "alice").await;

    let mut params = write_params("带标签的记录标题", &long_summary("带标签的结论"));
    params.tags = vec!["Docker".to_owned()];
    params.target_product = Some("Nginx".to_owned());
    params.target_component = None;
    let id = knowledge::write(&env.ctx, &alice, params)
        .await
        .unwrap()
        .id
        .unwrap();

    let mut params = search_params("带标签的记录标题");
    params.tags = vec!["docker".to_owned()];
    params.target_product = Some("nginx".to_owned());
    let response = knowledge::search(&env.ctx, &alice, params).await.unwrap();
    assert!(response.results.iter().any(|hit| hit.id == id));

    let mut params = search_params("带标签的记录标题");
    params.tags = vec!["kubernetes".to_owned()];
    let response = knowledge::search(&env.ctx, &alice, params).await.unwrap();
    assert!(response.results.is_empty());
}

#[allow(dead_code)]
fn _keep_write_params(_: WriteParams) {}
