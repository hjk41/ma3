//! Requires the reviewer's isolated PostgreSQL fixture initialized by Python.
use ma3::{database::Database, rate_limit::AccountRateLimiter,
          reembedding::ReembeddingService, schema};
use secrecy::SecretString;
use sqlx::Row;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires MA3_TEST_DATABASE_URL pointing to isolated legacy-schema fixture"]
async fn legacy_postgres_bootstrap_preserves_data_and_uses_shared_minute_limits() {
    let url = std::env::var("MA3_TEST_DATABASE_URL").expect("isolated fixture URL required");
    assert!(url.contains("127.0.0.1:15439"), "this test must never target production");
    let db = Database::connect(&SecretString::from(url)).await.unwrap();
    let table_columns: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM information_schema.columns WHERE table_name='record_search_index' AND column_name IN ('search_tsv','tags_tsv')")
        .fetch_one(&db.pool).await.unwrap();
    assert_eq!(table_columns, 2, "fixture must include actual legacy PostgreSQL constraints");

    let id = format!("supervisor_{}", Uuid::new_v4().simple());
    let old_embedding = vec![42u8; 384 * 4];
    sqlx::query("INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at) VALUES ($1,'lib_default','active','test problem','resolved','test summary',CAST($2 AS JSONB),'2026-11-04T00:00:00+00:00')")
        .bind(&id).bind("{\"tags\":[\"contract\"]}").execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO record_embeddings(record_id,embedding,model,created_at,library_id,status) VALUES ($1,$2,'sentence-transformers/all-MiniLM-L6-v2','2026-11-04T00:00:00+00:00','lib_default','active')")
        .bind(&id).bind(&old_embedding).execute(&db.pool).await.unwrap();
    sqlx::query("UPDATE plans SET rpm=61 WHERE code='free'").execute(&db.pool).await.unwrap();

    schema::initialize(&db).await.unwrap();
    let row = sqlx::query("SELECT embedding,model FROM record_embeddings WHERE record_id=$1")
        .bind(&id).fetch_one(&db.pool).await.unwrap();
    assert_eq!(row.try_get::<Vec<u8>, _>("embedding").unwrap(), old_embedding);
    assert_eq!(row.try_get::<String, _>("model").unwrap(), "sentence-transformers/all-MiniLM-L6-v2");
    let rpm: i64 = sqlx::query_scalar("SELECT rpm FROM plans WHERE code='free'").fetch_one(&db.pool).await.unwrap();
    assert_eq!(rpm, 61, "bootstrap must not overwrite existing plan policy");

    let migration_service = ReembeddingService::offline(db.clone());
    let migration = migration_service.create_migration().await.unwrap();
    assert!(migration_service.plan_jobs(&migration.id).await.unwrap() > 0);
    assert!(!migration_service.coverage(&migration.id).await.unwrap().complete,
            "no activation without imported Flash vectors");

    let a = AccountRateLimiter::new(db.clone()).await.unwrap();
    let b = AccountRateLimiter::new(Database::connect(&SecretString::from(
        std::env::var("MA3_TEST_DATABASE_URL").unwrap())).await.unwrap()).await.unwrap();
    assert!(a.admit_at(&id, 2, Some(100_000)).await.unwrap().allowed);
    assert!(b.admit_at(&id, 2, Some(100_000)).await.unwrap().allowed);
    assert!(!a.admit_at(&id, 2, Some(159_999)).await.unwrap().allowed);
    assert!(b.admit_at(&id, 2, Some(160_000)).await.unwrap().allowed);
    sqlx::query("UPDATE plans SET rpm=60 WHERE code='free'").execute(&db.pool).await.unwrap();
}

#[tokio::test]
#[ignore = "requires MA3_TEST_FRESH_DATABASE_URL pointing to isolated fresh fixture"]
async fn fresh_postgres_has_usable_search_schema_and_counts_jsonb_storage() {
    let url = std::env::var("MA3_TEST_FRESH_DATABASE_URL").expect("fresh fixture URL required");
    assert!(url.contains("127.0.0.1:15439/ma3_rust_fresh"), "this test must never target production");
    let db = Database::connect(&SecretString::from(url)).await.unwrap();
    schema::initialize(&db).await.unwrap();
    let columns: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM information_schema.columns WHERE table_schema='public' AND table_name='record_search_index' AND column_name IN ('search_tsv','tags_tsv')")
        .fetch_one(&db.pool).await.unwrap();
    assert_eq!(columns, 2, "fresh and legacy Postgres search upserts need the same required columns");
    let id = format!("storage_{}", Uuid::new_v4().simple());
    sqlx::query("INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at) VALUES ($1,'lib_default','active','数据库连接问题','resolved','有效的存储计量',CAST($2 AS JSONB),'2026-11-04T00:00:00Z')")
        .bind(&id).bind("{\"tags\":[\"postgres\"]}").execute(&db.pool).await.unwrap();
    let usage = ma3::repo::library_storage(&db, "lib_default").await.unwrap();
    assert!(usage["used_bytes"].as_i64().unwrap() > 0,
        "PostgreSQL JSONB must be counted; SQL errors must not silently produce zero usage");
}

#[tokio::test]
#[ignore = "requires nonempty isolated legacy PostgreSQL fixture"]
async fn legacy_jsonb_records_have_nonzero_storage_usage() {
    let url = std::env::var("MA3_TEST_DATABASE_URL").expect("isolated fixture URL required");
    assert!(url.contains("127.0.0.1:15439"), "this test must never target production");
    let db = Database::connect(&SecretString::from(url)).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM records WHERE library_id='lib_default'")
        .fetch_one(&db.pool).await.unwrap();
    assert!(count > 0, "legacy fixture must contain actual record payloads");
    let usage = ma3::repo::library_storage(&db, "lib_default").await.unwrap();
    assert!(usage["used_bytes"].as_i64().unwrap() > 0,
        "valid JSONB payloads must not be reported as zero storage usage");
}

#[tokio::test]
#[ignore = "requires isolated legacy PostgreSQL fixture"]
async fn postgres_billable_storage_preserves_legacy_utf8_bytes_and_status_filter() {
    let url = std::env::var("MA3_TEST_DATABASE_URL").expect("isolated fixture URL required");
    assert!(url.contains("127.0.0.1:15439"));
    let db = Database::connect(&SecretString::from(url)).await.unwrap();
    let library = format!("storage_{}", Uuid::new_v4().simple());
    sqlx::query("INSERT INTO libraries(id,org_id,name,visibility,kind) VALUES ($1,'org_default','storage fixture','private','custom')")
        .bind(&library).execute(&db.pool).await.unwrap();
    for (status, problem) in [("active","数据库🦀"),("trashed","old deleted content"),("invalid","invalid content")] {
        sqlx::query("INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at) VALUES ($1,$2,$3,$4,'resolved','多字节内容',CAST($5 AS JSONB),'2026-11-04T00:00:00Z')")
            .bind(format!("r_{}",Uuid::new_v4().simple())).bind(&library).bind(status).bind(problem)
            .bind("{\"tags\":[\"数据库\"]}").execute(&db.pool).await.unwrap();
    }
    // This is the existing Python sum_library_record_content_bytes SQL contract.
    let expected:i64 = sqlx::query_scalar("SELECT COALESCE(SUM(octet_length(problem)+octet_length(outcome)+octet_length(result_summary)+octet_length(payload_json::text)),0)::BIGINT FROM records WHERE library_id=$1 AND status IN ('active','buffered','draft')")
        .bind(&library).fetch_one(&db.pool).await.unwrap();
    let usage = ma3::repo::library_storage(&db,&library).await.unwrap();
    assert_eq!(usage["used_bytes"].as_i64().unwrap(),expected,
        "billable storage must count UTF-8 bytes and exclude trashed/invalid records");
    ma3::billing::refresh_library_counters(&db, &library).await.unwrap();
    let maintained: i64 = sqlx::query_scalar("SELECT storage_bytes FROM libraries WHERE id=$1")
        .bind(&library).fetch_one(&db.pool).await.unwrap();
    assert_eq!(maintained, expected,
        "maintained counters must count Unicode JSONB payload bytes too");
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL fixture; real HTTP across two Rust app states"]
async fn postgres_http_keys_oauth_and_session_share_account_minutes_across_slots() {
    use axum::{body::{Body,to_bytes},http::{Request,StatusCode,header}};
    use base64::Engine;
    use ma3::{config::Config,server::{build_state,router}};
    use serde_json::{json,Value};
    use sha2::{Digest,Sha256};
    use tower::ServiceExt;
    async fn send(app:&axum::Router,req:Request<Body>)->(StatusCode,axum::http::HeaderMap,Value){
        let response=app.clone().oneshot(req).await.unwrap();
        let status=response.status();let headers=response.headers().clone();
        let bytes=to_bytes(response.into_body(),1024*1024).await.unwrap();
        (status,headers,serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
    let database_url=std::env::var("MA3_TEST_DATABASE_URL").unwrap();
    assert!(database_url.contains("127.0.0.1:15439"));
    let mut config=Config::from_env().unwrap();
    config.database_url=SecretString::from(database_url);
    config.local_auth=true;config.local_auth_open_registration=true;
    config.dev_auth=false;config.disable_embeddings=true;config.embedding_api_key=None;
    config.bootstrap_selfhost=false;config.rate_limit_enabled=true;
    config.public_base_url=Some("http://fixture.invalid".parse().unwrap());
    config.api_key_encryption_secret=SecretString::from("supervisor-pg-http-only".to_owned());
    let a=build_state(config.clone()).await.unwrap();let db=a.db.clone();
    let app_a=router(a);let app_b=router(build_state(config).await.unwrap());
    let username=format!("pg{}",&Uuid::new_v4().simple().to_string()[..16]);
    let (status,_,registration)=send(&app_a,Request::post("/api/auth/register")
        .header(header::CONTENT_TYPE,"application/json").body(Body::from(json!({
            "username":username,"password":"fixture-password-123","display_name":format!("PG {username}"),"api_key":{"label":"first"}
        }).to_string())).unwrap()).await;
    assert_eq!(status,StatusCode::CREATED,"{registration}");
    let key1=registration["api_key"]["plaintext_key"].as_str().unwrap();
    let principal=format!("user:local:{username}");
    let (status,_,created)=send(&app_b,Request::post("/api/keys").header("x-api-key",key1)
        .header(header::CONTENT_TYPE,"application/json").body(Body::from(json!({
            "label":"second","grants":[{"library_id":"lib_default","role":"writer"}]
        }).to_string())).unwrap()).await;
    assert_eq!(status,StatusCode::OK,"{created}");
    let key2=created["plaintext_key"].as_str().unwrap();
    let account:String=sqlx::query_scalar("SELECT billing_account_id FROM api_keys WHERE principal_id=$1 LIMIT 1")
        .bind(&principal).fetch_one(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO quota_overrides(billing_account_id,quota_key,value) VALUES ($1,'rpm',3)")
        .bind(&account).execute(&db.pool).await.unwrap();
    sqlx::query("UPDATE principals SET display_name_locked=1 WHERE id=$1").bind(&principal).execute(&db.pool).await.unwrap();
    let (_,headers,_)=send(&app_a,Request::post("/auth/login")
        .header(header::CONTENT_TYPE,"application/x-www-form-urlencoded")
        .body(Body::from(format!("username={username}&password=fixture-password-123"))).unwrap()).await;
    let cookie=headers.get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap();
    let verifier="supervisor-pg-shared-account-verifier-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let challenge=base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let resource="http://fixture.invalid/mcp";let redirect="http://127.0.0.1:54321/callback";
    let query=url::form_urlencoded::Serializer::new(String::new())
        .append_pair("response_type","code").append_pair("client_id","cursor-local")
        .append_pair("redirect_uri",redirect).append_pair("code_challenge",&challenge)
        .append_pair("code_challenge_method","S256").append_pair("resource",resource).finish();
    let (status,headers,body)=send(&app_a,Request::get(format!("/oauth/authorize?{query}"))
        .header(header::COOKIE,cookie).body(Body::empty()).unwrap()).await;
    assert!(status.is_redirection(),"{status} {body}");
    let target=url::Url::parse(headers.get(header::LOCATION).unwrap().to_str().unwrap()).unwrap();
    let code=target.query_pairs().find(|(k,_)|k=="code").unwrap().1.to_string();
    let form=url::form_urlencoded::Serializer::new(String::new()).append_pair("grant_type","authorization_code")
        .append_pair("code",&code).append_pair("client_id","cursor-local").append_pair("redirect_uri",redirect)
        .append_pair("code_verifier",verifier).append_pair("resource",resource).finish();
    let (status,_,token)=send(&app_b,Request::post("/oauth/token").header(header::CONTENT_TYPE,"application/x-www-form-urlencoded")
        .body(Body::from(form)).unwrap()).await;
    assert_eq!(status,StatusCode::OK,"{token}");
    let bearer=format!("Bearer {}",token["access_token"].as_str().unwrap());
    for (app,name,value) in [(&app_a,"x-api-key",key1),(&app_b,"x-api-key",key2),(&app_a,"authorization",bearer.as_str())] {
        let (status,_,body)=send(app,Request::post("/mcp").header(name,value)
            .header(header::CONTENT_TYPE,"application/json").body(Body::from(json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ma3_doctor","arguments":{}}
            }).to_string())).unwrap()).await;
        assert_eq!(status,StatusCode::OK,"shared-account request before allowance exhausted: {body}");
    }
    let (status,headers,body)=send(&app_b,Request::post("/mcp").header(header::COOKIE,cookie)
        .header(header::CONTENT_TYPE,"application/json").body(Body::from(json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ma3_doctor","arguments":{}}
        }).to_string())).unwrap()).await;
    assert_eq!(status,StatusCode::TOO_MANY_REQUESTS,"all credential types and slots must share one account: {body}");
    assert!(headers.get(header::RETRY_AFTER).unwrap().to_str().unwrap().parse::<u64>().unwrap()>0);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL fixture; full MCP write/read/patch/trash/restore path"]
async fn postgres_http_record_lifecycle_preserves_jsonb_usage_and_incremental_outbox() {
    use axum::{body::{Body,to_bytes},http::{Request,StatusCode,header}};
    use ma3::{config::Config,server::{build_state,router}};
    use serde_json::{json,Value};
    use tower::ServiceExt;
    async fn request(app:&axum::Router,uri:&str,key:Option<&str>,body:Value)->Value {
        let operation=body["params"]["name"].as_str().unwrap_or(uri).to_owned();
        let mut req=Request::post(uri).header(header::CONTENT_TYPE,"application/json");
        if let Some(key)=key {req=req.header("x-api-key",key);}
        let response=app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let status=response.status();let bytes=to_bytes(response.into_body(),1024*1024).await.unwrap();
        let value:Value=serde_json::from_slice(&bytes).unwrap();
        assert!(status==StatusCode::OK||status==StatusCode::CREATED,"{status} {value}");
        assert!(value.get("error").is_none(),"{operation}: {value}");
        value
    }
    async fn call(app:&axum::Router,key:&str,name:&str,args:Value)->Value {
        let value=request(app,"/mcp",Some(key),json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":args}})).await;
        assert!(value["result"]["structuredContent"].is_object(),"{value}");
        value["result"]["structuredContent"].clone()
    }
    let url=std::env::var("MA3_TEST_DATABASE_URL").unwrap();assert!(url.contains("127.0.0.1:15439"));
    let _=tracing_subscriber::fmt().with_env_filter("ma3=error").with_test_writer().try_init();
    let mut config=Config::from_env().unwrap();config.database_url=SecretString::from(url);
    config.local_auth=true;config.local_auth_open_registration=true;config.dev_auth=false;
    config.disable_embeddings=true;config.embedding_api_key=None;config.bootstrap_selfhost=false;
    config.api_key_encryption_secret=SecretString::from("pg-lifecycle-only".to_owned());
    let state=build_state(config).await.unwrap();let db=state.db.clone();let app=router(state);
    let username=format!("life{}",&Uuid::new_v4().simple().to_string()[..16]);
    let account=request(&app,"/api/auth/register",None,json!({"username":username,"password":"fixture-password-123",
        "display_name":format!("Life {username}"),"api_key":{"label":"lifecycle"}})).await;
    let key=account["api_key"]["plaintext_key"].as_str().unwrap();
    let library=account["api_key"]["personal_library"]["library_id"].as_str().unwrap();
    sqlx::query("UPDATE libraries SET write_buffer_hours=24,deletion_protection=1,retention_days=30 WHERE id=$1")
        .bind(library).execute(&db.pool).await.unwrap();
    let needle=Uuid::new_v4().simple().to_string();
    let report=call(&app,key,"ma3_report",json!({"library_id":library,"problem":format!("数据库 {needle}"),
        "outcome":"fixed","result_summary":"验证中文JSONB与字节计量","evidence":[{"kind":"test","summary":"owned PG fixture"}]})).await;
    let id=report["record_id"].as_str().unwrap();let case=report["case_id"].as_str().unwrap();
    let context=call(&app,key,"ma3_context",json!({"problem":needle})).await;
    assert!(context.to_string().contains(id),"new PG record must be searchable: {context}");
    call(&app,key,"ma3_patch_record",json!({"record_id":id,"problem":format!("数据库 {needle}"),
        "outcome":"fixed","result_summary":"修正后的摘要🦀"})).await;
    let payload:String=sqlx::query_scalar("SELECT payload_json::text FROM records WHERE id=$1")
        .bind(id).fetch_one(&db.pool).await.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&payload).unwrap()["result_summary"],"修正后的摘要🦀");
    call(&app,key,"ma3_publish_record",json!({"record_id":id})).await;
    let case_result=call(&app,key,"ma3_case",json!({"case_id":case})).await;
    assert!(case_result.to_string().contains("修正后的摘要🦀"));
    call(&app,key,"ma3_delete_record",json!({"record_id":id})).await;
    let status:String=sqlx::query_scalar("SELECT status FROM records WHERE id=$1").bind(id).fetch_one(&db.pool).await.unwrap();
    assert_eq!(status,"trashed");
    call(&app,key,"ma3_restore_record",json!({"record_id":id})).await;
    let status:String=sqlx::query_scalar("SELECT status FROM records WHERE id=$1").bind(id).fetch_one(&db.pool).await.unwrap();
    assert_eq!(status,"active");
    let operation:String=sqlx::query_scalar("SELECT operation FROM embedding_outbox WHERE record_id=$1")
        .bind(id).fetch_one(&db.pool).await.unwrap();assert_eq!(operation,"upsert");
    let account_id=account["api_key"]["billing_account_id"].as_str().unwrap();
    let units:i64=sqlx::query_scalar("SELECT SUM(read_units)::BIGINT FROM usage_monthly WHERE billing_account_id=$1")
        .bind(account_id).fetch_one(&db.pool).await.unwrap();assert_eq!(units,2);
}
