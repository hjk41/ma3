use ma3::{auth::Actor, config::{EMBEDDING_FORMAT, FLASH_MODEL},
          database::Database, embedding::{content_hash, serialize_f32_le},
          reembedding::ReembeddingService, repo::{self, SearchOptions}, schema};
use secrecy::SecretString;

async fn fresh() -> Database {
    let db = Database::connect(&SecretString::from("sqlite::memory:".to_owned())).await.unwrap();
    schema::initialize(&db).await.unwrap();
    db
}

async fn record(db: &Database, id: &str, library: &str, problem: &str, timestamp: &str) {
    sqlx::query("INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at) VALUES (?,?,'active',?,'resolved','summary','{}',?)")
        .bind(id).bind(library).bind(problem).bind(timestamp).execute(&db.pool).await.unwrap();
}

#[tokio::test]
async fn older_relevant_records_remain_searchable_past_the_candidate_limit() {
    let db = fresh().await;
    record(&db, "old-relevant", "lib_default", "historyneedle", "2020-01-01T00:00:00Z").await;
    for i in 0..80 {
        record(&db, &format!("new-unrelated-{i}"), "lib_default", "unrelated filler", "2026-01-01T00:00:00Z").await;
    }
    let (hits, _, _) = repo::search_records(&db, None, &Actor::anonymous(), SearchOptions {
        query: "historyneedle", limit: 5, explain: false, vector_threshold: 0.1,
    }).await.unwrap();
    assert!(hits.iter().any(|r| r["id"] == "old-relevant"),
        "relevance must be applied before truncating candidates by recency");
}

#[tokio::test]
async fn recent_weak_matches_cannot_hide_an_older_exact_match_in_lexical_fallback() {
    let db=fresh().await;
    record(&db,"old-exact","lib_default","postgresql cobaltneedle archivefix","2020-01-01T00:00:00Z").await;
    for i in 0..80 {
        record(&db,&format!("recent-weak-{i}"),"lib_default","postgresql unrelated discussion","2026-01-01T00:00:00Z").await;
    }
    let (hits,_,_)=repo::search_records(&db,None,&Actor::anonymous(),SearchOptions{
        query:"postgresql cobaltneedle archivefix",limit:5,explain:false,vector_threshold:0.1,
    }).await.unwrap();
    assert!(hits.iter().any(|r|r["id"]=="old-exact"),
        "matching one common word must not let newer weak matches evict the fully relevant old record before ranking");
    assert_eq!(hits[0]["id"],"old-exact");
}

#[tokio::test]
async fn sqlite_storage_counts_utf8_bytes_for_chinese_and_emoji() {
    let db=fresh().await;let problem="数据库🦀";
    record(&db,"utf8-storage","lib_default",problem,"2026-01-01T00:00:00Z").await;
    let usage=repo::library_storage(&db,"lib_default").await.unwrap();
    let expected=(problem.len()+"resolved".len()+"summary".len()+"{}".len()) as i64;
    assert_eq!(usage["used_bytes"].as_i64().unwrap(),expected,
               "SQLite capacity must count UTF-8 bytes, matching the PostgreSQL and original Python quota contract");
}

#[tokio::test]
async fn mcp_http_search_honors_runtime_hide_wrong_configuration() {
    use axum::{body::{Body, to_bytes}, http::{Request, StatusCode}};
    use ma3::{config::Config, server::{build_state, router}};
    use serde_json::{json, Value};
    use tower::ServiceExt;
    for hidden in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let mut config = Config::from_env().unwrap();
        config.database_url = SecretString::from(format!("sqlite:///{}", directory.path().join("ranking.db").display()));
        config.disable_embeddings = true;
        config.embedding_api_key = None;
        config.bootstrap_selfhost = false;
        config.dev_auth = true;
        config.dev_api_key = SecretString::from("supervisor-config-only".to_owned());
        config.ranking.hide_clearly_wrong = hidden;
        let state = build_state(config).await.unwrap();
        for id in ["good", "stale", "replacement"] {
            record(&state.db, id, "lib_default", "rankneedle proxy docker", "2026-01-01T00:00:00Z").await;
        }
        sqlx::query("INSERT INTO record_relations(source_id,target_id,relation_type,created_at) VALUES ('replacement','stale','supersedes','2026-01-01T00:00:00Z')")
            .execute(&state.db.pool).await.unwrap();
        let request = Request::post("/mcp").header("content-type", "application/json")
            .header("x-api-key", "supervisor-config-only")
            .body(Body::from(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":"ma3_context","arguments":{"problem":"rankneedle proxy docker",
                "target":{"product":"ma3"},"task_type":"implement_feature",
                "max_records_per_case":10,"client_version":"1.6.1","tool_schema_version":"ma3.mcp.v2"}
            }}).to_string())).unwrap();
        let response = router(state).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1024*1024).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(value.get("error").is_none(), "{value}");
        let hits = value["result"]["structuredContent"]["ungrouped_records"].as_array().unwrap();
        assert!(hits.iter().any(|row| row["id"] == "good"), "{value}");
        assert_eq!(hits.iter().any(|row| row["id"] == "stale"), !hidden,
            "MCP must pass the actual runtime ranking configuration into search");
        if !hidden {
            assert_eq!(hits.last().unwrap()["id"], "stale", "visible wrong records still sink below good results");
        }
    }
}

#[tokio::test]
async fn restricted_api_key_cannot_inherit_the_owners_other_private_library() {
    let db = fresh().await;
    for library in ["allowed-library", "private-other-library"] {
        sqlx::query("INSERT INTO libraries(id,org_id,name,visibility,kind) VALUES (?,'org_default',?,'private','custom')")
            .bind(library).bind(library).execute(&db.pool).await.unwrap();
    }
    sqlx::query("INSERT INTO library_grants(library_id,principal_id,role,created_at) VALUES ('private-other-library','user:scoped','reader','2026-01-01T00:00:00Z')")
        .execute(&db.pool).await.unwrap();
    record(&db, "restricted-record", "private-other-library", "privatekeyneedle", "2026-01-01T00:00:00Z").await;
    let mut actor = Actor::anonymous();
    actor.principal_id = "user:scoped".into();
    actor.via = "db_api_key".into();
    actor.key_id = Some("restricted-key".into());
    actor.readable.insert("allowed-library".into());
    let (hits, _, _) = repo::search_records(&db, None, &actor, SearchOptions {
        query: "privatekeyneedle", limit: 5, explain: false, vector_threshold: 0.1,
    }).await.unwrap();
    assert!(hits.is_empty(), "explicit API-key grants must be a capability ceiling");
}

#[tokio::test]
async fn replanning_after_partial_batch_completion_does_not_rebill_inflight_records() {
    let db = fresh().await;
    for i in 0..45 {
        record(&db, &format!("rec_{i:03}"), "lib_default", &format!("problem {i}"), "2026-01-01T00:00:00Z").await;
    }
    let service = ReembeddingService::offline(db.clone());
    let migration = service.create_migration().await.unwrap();
    service.plan_jobs(&migration.id).await.unwrap();
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embedding_batch_jobs")
        .fetch_one(&db.pool).await.unwrap();
    let mut vector = vec![0.0f32; 1024]; vector[0] = 1.0;
    for i in 0..20 {
        sqlx::query("INSERT INTO record_embeddings_versioned(record_id,model,dimensions,input_format,content_hash,embedding,created_at) VALUES (?,?,1024,?,?,?,'2026-01-01T00:00:00Z')")
            .bind(format!("rec_{i:03}")).bind(FLASH_MODEL).bind(EMBEDDING_FORMAT)
            .bind(content_hash(&format!("problem {i}. resolved. summary")))
            .bind(serialize_f32_le(&vector)).execute(&db.pool).await.unwrap();
    }
    sqlx::query("UPDATE embedding_batch_jobs SET status='completed',completed_items=expected_items WHERE id IN (SELECT job_id FROM embedding_batch_items WHERE record_id='rec_000')")
        .execute(&db.pool).await.unwrap();
    sqlx::query("UPDATE embedding_batch_items SET status='completed' WHERE record_id IN (SELECT record_id FROM record_embeddings_versioned)")
        .execute(&db.pool).await.unwrap();
    assert_eq!(service.plan_jobs(&migration.id).await.unwrap(), 0,
        "unchanged records already assigned to pending jobs must not be planned again");
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embedding_batch_jobs")
        .fetch_one(&db.pool).await.unwrap();
    assert_eq!(after, before);
}

#[tokio::test]
async fn failed_job_planning_does_not_leave_a_job_without_its_items() {
    let db = fresh().await;
    record(&db, "rec_atomic", "lib_default", "atomicneedle", "2026-01-01T00:00:00Z").await;
    let service = ReembeddingService::offline(db.clone());
    let migration = service.create_migration().await.unwrap();
    sqlx::query("CREATE TRIGGER reject_batch_items BEFORE INSERT ON embedding_batch_items BEGIN SELECT RAISE(ABORT,'injected planning failure'); END")
        .execute(&db.pool).await.unwrap();
    assert!(service.plan_jobs(&migration.id).await.is_err());
    let orphaned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embedding_batch_jobs j WHERE NOT EXISTS (SELECT 1 FROM embedding_batch_items i WHERE i.job_id=j.id)")
        .fetch_one(&db.pool).await.unwrap();
    assert_eq!(orphaned, 0, "job reservation and its items must be transactional");
}
