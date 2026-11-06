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
        "INSERT INTO search_judgments (id, query, record_id, relevance, created_by) \
         VALUES ('judg_eval', $1, $2, 3, $3)",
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
    assert!(report.queries[0].hit);
    assert!((report.queries[0].ndcg5 - 1.0).abs() < 1e-12);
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
