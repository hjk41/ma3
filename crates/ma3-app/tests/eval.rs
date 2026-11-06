mod common;

use common::*;
use sqlx::PgPool;

#[sqlx::test(migrations = false)]
async fn eval_scores_judged_queries_without_writing_logs_or_events(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let title = "Eval judged query record";
    let record_id =
        publish_commons(&env, &alice, title, &long_summary("Eval judged conclusion")).await;
    sqlx::query(
        "INSERT INTO search_lab_cases (id, query, expectation, created_by) \
         VALUES ('case_eval', $1, 'match', $2)",
    )
    .bind(title)
    .bind(alice.user_id())
    .execute(env.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO search_judgments (id, case_id, query, record_id, relevance, created_by) \
         VALUES ('judg_eval', 'case_eval', $1, $2, 3, $3)",
    )
    .bind(title)
    .bind(&record_id)
    .bind(alice.user_id())
    .execute(env.pool())
    .await
    .unwrap();

    sqlx::query("DELETE FROM usage_events")
        .execute(env.pool())
        .await
        .unwrap();

    let report = ma3_app::eval::run(&env.ctx).await.unwrap();
    assert_eq!(report.queries.len(), 1);
    assert_eq!(report.queries[0].query, title);
    assert_eq!(report.queries[0].hit, Some(true));
    assert!((report.queries[0].ndcg5.unwrap_or(0.0) - 1.0).abs() < 1e-12);
    assert_eq!(report.mean_ndcg5, Some(1.0));
    assert_eq!(report.hit_rate, Some(1.0));

    let logs: i64 = sqlx::query_scalar("SELECT count(*) FROM search_logs")
        .fetch_one(env.pool())
        .await
        .unwrap();
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM usage_events")
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(logs, 0);
    assert_eq!(events, 0);
}

#[sqlx::test(migrations = false)]
async fn explicit_no_match_is_evaluable_with_an_empty_public_corpus(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:negative-case", "negative-case").await;
    sqlx::query(
        "INSERT INTO search_lab_cases (id, query, expectation, created_by) \
         VALUES ('case_empty_corpus', 'No matching knowledge exists', 'no_match', $1)",
    )
    .bind(alice.user_id())
    .execute(env.pool())
    .await
    .unwrap();

    let run = ma3_app::eval::run_experiment(&env.ctx, Default::default())
        .await
        .unwrap();
    assert_eq!(run.report.no_match_cases, 1);
    assert_eq!(run.report.mean_ndcg5, None);
    assert_eq!(run.report.no_match_false_return_rate, Some(0.0));
    assert!(!run.corpus_fingerprint.is_empty());
    assert!(
        ma3_app::eval::run_invalid_reasons(&run).is_empty(),
        "{:?}",
        ma3_app::eval::run_invalid_reasons(&run)
    );
}
