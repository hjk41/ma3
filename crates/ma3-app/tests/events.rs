mod common;

use common::*;
use ma3_app::knowledge::{
    self, AttestParams, AttestVerdict, GetParams, Scope, SearchParams, SearchResponse, WriteParams,
};
use ma3_core::model::FlagReason;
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

async fn search(env: &Env, who: &ma3_app::actor::RequestActor, query: &str) -> SearchResponse {
    knowledge::search(&env.ctx, who, search_params(query))
        .await
        .unwrap()
}

#[derive(Debug, sqlx::FromRow)]
struct UsageRow {
    source: String,
    search_id: Option<String>,
    inferred: bool,
    record_id: Option<String>,
    rank: Option<i32>,
}

async fn events(pool: &PgPool, kind: &str) -> Vec<UsageRow> {
    sqlx::query_as::<_, UsageRow>(
        "SELECT source, search_id, inferred, record_id, rank \
         FROM usage_events WHERE kind = $1 ORDER BY id",
    )
    .bind(kind)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = false)]
async fn search_returns_and_stores_search_id_and_event(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let id = publish_commons(
        &env,
        &alice,
        "检索事件记录标题",
        &long_summary("检索事件记录结论"),
    )
    .await;

    let response = search(&env, &alice, "检索事件记录标题").await;
    assert!(response.search_id.starts_with("srch_"));
    assert!(response.results.iter().any(|hit| hit.id == id));

    let stored: Option<String> = sqlx::query_scalar(
        "SELECT search_id FROM search_logs WHERE search_id = $1 AND user_id = $2",
    )
    .bind(&response.search_id)
    .bind(alice.user_id())
    .fetch_optional(env.pool())
    .await
    .unwrap();
    assert_eq!(stored.as_deref(), Some(response.search_id.as_str()));

    let search_events = events(env.pool(), "search").await;
    assert_eq!(search_events.len(), 1);
    assert_eq!(
        search_events[0].search_id.as_deref(),
        Some(response.search_id.as_str())
    );
    assert!(!search_events[0].inferred);
    assert_eq!(search_events[0].source, "mcp");
}

#[sqlx::test(migrations = false)]
async fn explicit_search_id_links_get_confirm_and_refute_with_rank(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let record_id = publish_commons(
        &env,
        &alice,
        "显式关联记录标题",
        &long_summary("显式关联结论"),
    )
    .await;

    let response = search(&env, &alice, "显式关联记录标题").await;
    let rank = response
        .results
        .iter()
        .position(|hit| hit.id == record_id)
        .map(|index| index as i32 + 1)
        .expect("record in results");

    knowledge::get_with_params(
        &env.ctx,
        &alice,
        GetParams {
            id: record_id.clone(),
            search_id: Some(response.search_id.clone()),
        },
    )
    .await
    .unwrap();
    let get_events = events(env.pool(), "get").await;
    assert_eq!(get_events.len(), 1);
    assert_eq!(
        get_events[0].search_id.as_deref(),
        Some(response.search_id.as_str())
    );
    assert_eq!(get_events[0].record_id.as_deref(), Some(record_id.as_str()));
    assert_eq!(get_events[0].rank, Some(rank));
    assert!(!get_events[0].inferred);

    for (verdict, kind) in [
        (AttestVerdict::Confirm, "confirm"),
        (AttestVerdict::Refute, "refute"),
    ] {
        knowledge::attest(
            &env.ctx,
            &alice,
            AttestParams {
                record_id: record_id.clone(),
                verdict,
                note: Some("tested".to_owned()),
                reason: None,
                environment: serde_json::Map::new(),
                evidence: Vec::new(),
                search_id: Some(response.search_id.clone()),
            },
        )
        .await
        .unwrap();
        let rows = events(env.pool(), kind).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].search_id.as_deref(),
            Some(response.search_id.as_str())
        );
        assert_eq!(rows[0].rank, Some(rank));
        assert!(!rows[0].inferred);
    }
}

#[sqlx::test(migrations = false)]
async fn explicit_search_id_links_write_without_rank(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let response = search(&env, &alice, "zzzz-nothing-useful").await;
    let mut params = write_params("检索后补写的记录", &long_summary("检索后补写的结论"));
    params.search_id = Some(response.search_id.clone());

    let written = knowledge::write(&env.ctx, &alice, params).await.unwrap();
    let record_id = written.id.unwrap();
    let rows = events(env.pool(), "write").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].search_id.as_deref(),
        Some(response.search_id.as_str())
    );
    assert_eq!(rows[0].record_id.as_deref(), Some(record_id.as_str()));
    assert_eq!(rows[0].rank, None);
    assert!(!rows[0].inferred);
}

#[sqlx::test(migrations = false)]
async fn foreign_search_id_is_ignored_and_inference_is_used(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let record_id = publish_commons(
        &env,
        &alice,
        "跨用户关联记录标题",
        &long_summary("跨用户关联结论"),
    )
    .await;

    let alice_search = search(&env, &alice, "跨用户关联记录标题").await;
    let bob_search = search(&env, &bob, "跨用户关联记录标题").await;

    knowledge::get_with_params(
        &env.ctx,
        &bob,
        GetParams {
            id: record_id.clone(),
            search_id: Some(alice_search.search_id),
        },
    )
    .await
    .unwrap();

    let rows = events(env.pool(), "get").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].search_id.as_deref(),
        Some(bob_search.search_id.as_str())
    );
    assert!(rows[0].inferred);
}

#[sqlx::test(migrations = false)]
async fn inference_requires_window_and_record_in_results(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let record_id = publish_commons(
        &env,
        &alice,
        "推断关联记录标题",
        &long_summary("推断关联结论"),
    )
    .await;

    let response = search(&env, &alice, "推断关联记录标题").await;
    knowledge::get(&env.ctx, &alice, &record_id).await.unwrap();
    let rows = events(env.pool(), "get").await;
    assert_eq!(
        rows.last().and_then(|row| row.search_id.as_deref()),
        Some(response.search_id.as_str())
    );
    assert!(rows.last().unwrap().inferred);
    assert!(rows.last().unwrap().rank.is_some());

    env.clock.advance(chrono::Duration::minutes(11));
    knowledge::get(&env.ctx, &alice, &record_id).await.unwrap();
    let rows = events(env.pool(), "get").await;
    let outside = rows.last().unwrap();
    assert_eq!(outside.search_id, None);
    assert!(!outside.inferred);
    assert_eq!(outside.rank, None);
}

#[sqlx::test(migrations = false)]
async fn inference_ignores_searches_that_did_not_return_the_record(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let record_id = publish_commons(
        &env,
        &alice,
        "未命中推断记录标题",
        &long_summary("未命中推断结论"),
    )
    .await;

    let response = search(&env, &alice, "zzzz-unrelated-query").await;
    assert!(response.results.iter().all(|hit| hit.id != record_id));

    knowledge::get(&env.ctx, &alice, &record_id).await.unwrap();
    let rows = events(env.pool(), "get").await;
    assert_eq!(rows[0].search_id, None);
    assert!(!rows[0].inferred);
}

#[sqlx::test(migrations = false)]
async fn flag_clear_and_dry_run_do_not_record_followups(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let record_id = publish_commons(
        &env,
        &alice,
        "无事件操作记录标题",
        &long_summary("无事件操作结论"),
    )
    .await;
    let response = search(&env, &bob, "无事件操作记录标题").await;

    knowledge::attest(
        &env.ctx,
        &bob,
        AttestParams {
            record_id: record_id.clone(),
            verdict: AttestVerdict::Flag,
            note: Some("spam".to_owned()),
            reason: Some(FlagReason::Spam),
            environment: serde_json::Map::new(),
            evidence: Vec::new(),
            search_id: Some(response.search_id.clone()),
        },
    )
    .await
    .unwrap();
    knowledge::attest(
        &env.ctx,
        &bob,
        AttestParams {
            record_id: record_id.clone(),
            verdict: AttestVerdict::Clear,
            note: None,
            reason: None,
            environment: serde_json::Map::new(),
            evidence: Vec::new(),
            search_id: Some(response.search_id.clone()),
        },
    )
    .await
    .unwrap();

    let writes_before = events(env.pool(), "write").await.len();
    let dry = WriteParams {
        dry_run: true,
        search_id: Some(response.search_id),
        ..write_params("试运行记录标题", &long_summary("试运行结论"))
    };
    let result = knowledge::write(&env.ctx, &bob, dry).await.unwrap();
    assert!(result.id.is_none(), "dry run must not create a record");

    assert!(events(env.pool(), "confirm").await.is_empty());
    assert!(events(env.pool(), "refute").await.is_empty());
    assert_eq!(events(env.pool(), "write").await.len(), writes_before);
}
