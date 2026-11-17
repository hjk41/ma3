mod mcp_support;

use mcp_support::{
    SUMMARY, TITLE, content_text, error_code, initialize, readonly_key, request, rpc, setup,
    tools_call, write_arguments,
};
use serde_json::{Value, json};
use sqlx::PgPool;

async fn session_id(env: &mcp_support::TestEnv) -> String {
    let response = initialize(env.app.clone(), "2025-06-18", Some(("flow-agent", "1.0"))).await;
    assert_eq!(response.status, axum::http::StatusCode::OK);
    response
        .headers
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned()
}

#[sqlx::test(migrations = false)]
async fn agent_loop_search_write_attest_get_dedupe(pool: PgPool) {
    let env = setup(pool).await;
    let session = session_id(&env).await;

    let empty = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_search",
        json!({"query": "zzzz-no-such-topic-anywhere"}),
    )
    .await;
    assert_eq!(empty.status, axum::http::StatusCode::OK);
    let empty = empty.body.unwrap();
    assert!(
        content_text(&empty)
            .starts_with("No matching records. If you solve this task, consider ma3_write.")
    );
    assert!(content_text(&empty).contains("search_id: srch_"));
    assert_eq!(empty["result"]["structuredContent"]["results"], json!([]));

    let written = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_write",
        write_arguments(),
    )
    .await;
    assert_eq!(written.status, axum::http::StatusCode::OK);
    let written = written.body.unwrap();
    let record_id = written["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        written["result"]["structuredContent"]["status"],
        "published"
    );
    assert!(content_text(&written).starts_with("Recorded vk_"));

    let found = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_search",
        json!({"query": TITLE}),
    )
    .await;
    let found = found.body.unwrap();
    let results = found["result"]["structuredContent"]["results"]
        .as_array()
        .unwrap();
    assert!(results.iter().any(|hit| hit["id"] == record_id));
    let hit = results
        .iter()
        .find(|hit| hit["id"] == record_id)
        .expect("written record in search results");
    assert_eq!(hit["author"], "MCP Tester");
    assert!(content_text(&found).contains(&record_id));

    let attested = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_attest",
        json!({"record_id": record_id, "verdict": "confirm", "note": "worked here"}),
    )
    .await;
    let attested = attested.body.unwrap();
    assert_eq!(error_code(&attested), "");
    assert_eq!(
        attested["result"]["structuredContent"]["attestations"]["confirm"],
        1
    );
    assert_eq!(attested["result"]["structuredContent"]["mine"], "confirm");

    let fetched = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_get",
        json!({"id": record_id}),
    )
    .await;
    let fetched = fetched.body.unwrap();
    assert_eq!(
        fetched["result"]["structuredContent"]["attestations"]["confirm"],
        1
    );
    assert_eq!(
        fetched["result"]["structuredContent"]["author"],
        "MCP Tester"
    );
    assert_eq!(
        fetched["result"]["structuredContent"]["attestations"]["recent"][0]["user"],
        "MCP Tester"
    );
    assert!(content_text(&fetched).contains(TITLE));

    let duplicate = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_write",
        write_arguments(),
    )
    .await;
    let duplicate = duplicate.body.unwrap();
    assert_eq!(duplicate["result"]["isError"], true);
    assert_eq!(error_code(&duplicate), "duplicate_suspected");
    let candidates = duplicate["result"]["structuredContent"]["error"]["candidates"]
        .as_array()
        .unwrap();
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate["id"] == record_id)
    );

    let mut forced = write_arguments();
    forced["confirm_new"] = json!(true);
    let forced = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_write",
        forced,
    )
    .await;
    let forced = forced.body.unwrap();
    assert_ne!(error_code(&forced), "duplicate_suspected");
    assert_eq!(forced["result"]["isError"], json!(null));
    assert!(
        forced["result"]["structuredContent"]["id"]
            .as_str()
            .unwrap()
            .starts_with("vk_")
    );

    let client: Option<String> = sqlx::query_scalar("SELECT client FROM records WHERE id = $1")
        .bind(&record_id)
        .fetch_one(&env.ctx.pool)
        .await
        .unwrap();
    assert_eq!(client.as_deref(), Some("flow-agent@1.0"));
}

#[sqlx::test(migrations = false)]
async fn commons_secret_is_rejected_with_field_path(pool: PgPool) {
    let env = setup(pool).await;
    let session = session_id(&env).await;

    let response = tools_call(
        env.app,
        &env.key,
        Some(&session),
        "ma3_write",
        json!({
            "title": "Leaked AKIAIOSFODNN7EXAMPLE token",
            "summary": SUMMARY,
            "outcome": "info",
            "scope": "commons",
        }),
    )
    .await;
    let body = response.body.unwrap();
    assert_eq!(body["result"]["isError"], true);
    assert_eq!(error_code(&body), "secret_detected");
    let hint = body["result"]["structuredContent"]["error"]["hint"]
        .as_str()
        .unwrap();
    assert!(hint.contains("title"), "hint was {hint}");
}

#[sqlx::test(migrations = false)]
async fn invalid_arguments_report_every_path(pool: PgPool) {
    let env = setup(pool).await;
    let session = session_id(&env).await;

    let response = tools_call(
        env.app,
        &env.key,
        Some(&session),
        "ma3_write",
        json!({"summary": SUMMARY, "outcome": "bogus", "extra": "nope"}),
    )
    .await;
    assert_eq!(response.status, axum::http::StatusCode::OK);
    let body = response.body.unwrap();
    assert_eq!(body["error"]["code"], -32602);
    let errors = body["error"]["data"]["errors"].as_array().unwrap();
    let paths: Vec<&str> = errors
        .iter()
        .map(|error| error["path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"title"), "paths were {paths:?}");
    assert!(paths.contains(&"outcome"), "paths were {paths:?}");
    assert!(paths.contains(&"extra"), "paths were {paths:?}");

    // The response must be self-correcting even for clients that only show
    // error.data: it carries the tool's full parameter list.
    let data = &body["error"]["data"];
    assert_eq!(data["tool"], "ma3_write");
    let valid: Vec<&str> = data["valid_params"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(valid.contains(&"target_product"), "valid were {valid:?}");
    assert!(!valid.contains(&"target"), "valid were {valid:?}");
    let required: Vec<&str> = data["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(required.contains(&"title"), "required were {required:?}");
}

#[sqlx::test(migrations = false)]
async fn renamed_read_only_and_whoami(pool: PgPool) {
    let env = setup(pool).await;
    let session = session_id(&env).await;

    let renamed = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_report",
        json!({}),
    )
    .await;
    let renamed = renamed.body.unwrap();
    assert_eq!(error_code(&renamed), "tool_renamed");
    let hint = renamed["result"]["structuredContent"]["error"]["hint"]
        .as_str()
        .unwrap();
    assert!(hint.contains("ma3_write"));
    assert!(hint.contains("/connect"));

    let read_only = readonly_key(&env).await;
    let denied = tools_call(
        env.app.clone(),
        &read_only,
        Some(&session),
        "ma3_write",
        json!({
            "title": "Another reusable finding",
            "summary": SUMMARY,
            "outcome": "resolved",
        }),
    )
    .await;
    let denied = denied.body.unwrap();
    assert_eq!(error_code(&denied), "read_only_credential");

    let whoami = tools_call(env.app, &env.key, Some(&session), "ma3_whoami", json!({})).await;
    let whoami = whoami.body.unwrap();
    assert_eq!(
        whoami["result"]["structuredContent"]["user"]["public_id"],
        "u_mcptester01"
    );
    assert_eq!(
        whoami["result"]["structuredContent"]["user"]["display_name"],
        "MCP Tester"
    );
    assert!(
        whoami["result"]["structuredContent"]["user"]["handle"].is_null(),
        "user handle must be gone"
    );
    assert_eq!(
        whoami["result"]["structuredContent"]["credential"]["type"],
        "api_key"
    );
    assert_eq!(
        whoami["result"]["structuredContent"]["credential"]["spaces"],
        "all"
    );
    assert_eq!(
        whoami["result"]["structuredContent"]["server"]["embedding"],
        "ok"
    );
    assert!(content_text(&whoami).contains("MCP Tester"));
}

#[sqlx::test(migrations = false)]
async fn whoami_reports_key_expiry_and_space_restriction(pool: PgPool) {
    let env = setup(pool).await;
    let session = session_id(&env).await;
    let key = mcp_support::restricted_expiring_key(&env).await;

    let whoami = tools_call(env.app, &key, Some(&session), "ma3_whoami", json!({})).await;
    let whoami = whoami.body.unwrap();
    assert_eq!(
        whoami["result"]["structuredContent"]["credential"]["spaces"],
        json!(["personal"])
    );
    assert!(
        whoami["result"]["structuredContent"]["credential"]["expires_at"]
            .as_str()
            .is_some()
    );
}

#[sqlx::test(migrations = false)]
async fn read_only_does_not_apply_to_reads(pool: PgPool) {
    let env = setup(pool).await;
    let session = session_id(&env).await;
    let read_only = readonly_key(&env).await;

    let search = rpc(
        env.app,
        request(
            1,
            "tools/call",
            json!({"name": "ma3_search", "arguments": {"query": "anything"}}),
        ),
        Some(&read_only),
        Some(&session),
    )
    .await;
    let search = search.body.unwrap();
    assert_eq!(search["result"]["isError"], json!(null));
}

#[sqlx::test(migrations = false)]
async fn nested_unknown_fields_report_the_exact_path(pool: PgPool) {
    let env = setup(pool).await;
    let session = session_id(&env).await;

    let response = tools_call(
        env.app,
        &env.key,
        Some(&session),
        "ma3_write",
        json!({
            "title": TITLE,
            "summary": SUMMARY,
            "outcome": "resolved",
            "steps": [{"action": "x", "rationale": "y"}],
        }),
    )
    .await;
    assert_eq!(response.status, axum::http::StatusCode::OK);
    let body = response.body.unwrap();
    assert_eq!(body["error"]["code"], -32602);
    let paths: Vec<&str> = body["error"]["data"]["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| error["path"].as_str().unwrap())
        .collect();
    assert!(
        paths.contains(&"steps[0].rationale"),
        "paths were {paths:?}"
    );
}

#[sqlx::test(migrations = false)]
async fn search_text_has_url_and_pending_marker(pool: PgPool) {
    let env = setup(pool).await;
    let session = session_id(&env).await;

    let mut arguments = write_arguments();
    arguments["scope"] = json!("commons");
    let written = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_write",
        arguments,
    )
    .await;
    let written = written.body.unwrap();
    assert_eq!(written["result"]["structuredContent"]["status"], "pending");
    let record_id = written["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let found = tools_call(
        env.app,
        &env.key,
        Some(&session),
        "ma3_search",
        json!({"query": TITLE}),
    )
    .await;
    let found = found.body.unwrap();
    let results = found["result"]["structuredContent"]["results"]
        .as_array()
        .unwrap();
    let hit = results
        .iter()
        .find(|hit| hit["id"] == record_id)
        .expect("pending record is visible to its author");
    let url = hit["url"].as_str().unwrap().to_owned();
    assert!(url.contains(&record_id));
    let text = content_text(&found);
    assert!(text.contains(&url), "text was {text}");
    assert!(
        text.contains("(pending, visible only to you)"),
        "text was {text}"
    );
}

#[sqlx::test(migrations = false)]
async fn write_uses_credential_default_and_reports_the_space(pool: PgPool) {
    let env = setup(pool).await;
    sqlx::query(
        "INSERT INTO orgs (id, slug, name, created_by, trial_ends_at) \
         VALUES ('org_houdu', 'houdu', 'Houdu', $1, $2)",
    )
    .bind(&env.user_id)
    .bind(env.ctx.clock.now() + chrono::Duration::days(14))
    .execute(&env.ctx.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO org_members (org_id, user_id, role) VALUES ('org_houdu', $1, 'owner')",
    )
    .bind(&env.user_id)
    .execute(&env.ctx.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO spaces (id, kind, owner_org_id) VALUES ('sp_houdu', 'org', 'org_houdu')",
    )
    .execute(&env.ctx.pool)
    .await
    .unwrap();

    let user = ma3_store::repo::users::find_by_id(&env.ctx.pool, &env.user_id)
        .await
        .unwrap()
        .unwrap();
    let session_actor = ma3_app::account::build_actor(
        &env.ctx,
        &user,
        ma3_app::actor::Credential::Session {
            session_id: "audit".to_owned(),
        },
        None,
    );
    let key = ma3_app::account::create_key(
        &env.ctx,
        &session_actor,
        "org key",
        false,
        None,
        Some("sp_houdu".to_owned()),
        None,
    )
    .await
    .unwrap()
    .plaintext;

    let session = session_id(&env).await;
    let written = tools_call(
        env.app.clone(),
        &key,
        Some(&session),
        "ma3_write",
        write_arguments(),
    )
    .await;
    let written = written.body.unwrap();
    assert_eq!(
        written["result"]["structuredContent"]["space"]["handle"],
        "houdu"
    );
    assert_eq!(
        written["result"]["structuredContent"]["space"]["name"],
        "Houdu"
    );
    let text = content_text(&written);
    println!("ma3_write text: {text}");
    assert!(text.contains("in Houdu"), "text was {text}");
    let record_id = written["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let space_id: String = sqlx::query_scalar("SELECT space_id FROM records WHERE id = $1")
        .bind(&record_id)
        .fetch_one(&env.ctx.pool)
        .await
        .unwrap();
    assert_eq!(space_id, "sp_houdu");

    let whoami = tools_call(env.app, &key, Some(&session), "ma3_whoami", json!({})).await;
    let whoami = whoami.body.unwrap();
    assert_eq!(
        whoami["result"]["structuredContent"]["default_write_space"]["source"],
        "credential"
    );
    assert_eq!(
        whoami["result"]["structuredContent"]["default_write_space"]["name"],
        "Houdu"
    );
    println!("ma3_whoami text: {}", content_text(&whoami));
    assert!(content_text(&whoami).contains("default write: Houdu (credential)"));
}

#[sqlx::test(migrations = false)]
async fn read_only_org_is_rejected_by_mcp_tools(pool: PgPool) {
    let env = setup(pool).await;
    let session = session_id(&env).await;
    let user = ma3_store::repo::users::find_by_id(&env.ctx.pool, &env.user_id)
        .await
        .unwrap()
        .unwrap();
    let session_actor = ma3_app::account::build_actor(
        &env.ctx,
        &user,
        ma3_app::actor::Credential::Session {
            session_id: "audit".to_owned(),
        },
        None,
    );
    let created = ma3_app::org::create_org(&env.ctx, &session_actor, "Houdu", "houdu")
        .await
        .unwrap();

    let written = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_write",
        json!({
            "title": "Organization finding",
            "summary": SUMMARY,
            "outcome": "resolved",
            "space": "houdu",
        }),
    )
    .await;
    let written = written.body.unwrap();
    assert_eq!(error_code(&written), "");
    let record_id = written["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        written["result"]["structuredContent"]["space"]["kind"],
        "org"
    );

    sqlx::query("UPDATE orgs SET trial_ends_at = $2 WHERE id = $1")
        .bind(&created.id)
        .bind(env.ctx.clock.now() - chrono::Duration::days(1))
        .execute(&env.ctx.pool)
        .await
        .unwrap();

    let write = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_write",
        json!({
            "title": "Blocked organization finding",
            "summary": SUMMARY,
            "outcome": "resolved",
            "space": "houdu",
            "confirm_new": true,
        }),
    )
    .await;
    assert_eq!(error_code(&write.body.unwrap()), "org_read_only");

    let attest = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_attest",
        json!({"record_id": record_id, "verdict": "confirm"}),
    )
    .await;
    assert_eq!(error_code(&attest.body.unwrap()), "org_read_only");

    let manage = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_manage",
        json!({"record_id": record_id, "action": "edit", "fields": {"title": "changed while read-only"}}),
    )
    .await;
    assert_eq!(error_code(&manage.body.unwrap()), "org_read_only");

    let get = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_get",
        json!({"id": record_id}),
    )
    .await;
    assert_eq!(error_code(&get.body.unwrap()), "");

    // Deleting stays available in a read-only org (moderation never waits for payment).
    let delete = tools_call(
        env.app,
        &env.key,
        Some(&session),
        "ma3_manage",
        json!({"record_id": record_id, "action": "delete"}),
    )
    .await;
    assert_eq!(error_code(&delete.body.unwrap()), "");
}

#[sqlx::test(migrations = false)]
async fn tool_errors_are_recorded_for_authenticated_callers(pool: PgPool) {
    let env = setup(pool).await;
    let session = session_id(&env).await;

    let invalid = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_write",
        json!({
            "summary": SUMMARY,
            "outcome": "bogus",
            "note": "key is AKIAIOSFODNN7EXAMPLE here",
        }),
    )
    .await;
    assert_eq!(invalid.body.unwrap()["error"]["code"], -32602);

    let missing = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_get",
        json!({"id": "vk_missing"}),
    )
    .await;
    assert_eq!(error_code(&missing.body.unwrap()), "not_found");

    let renamed = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_report",
        json!({}),
    )
    .await;
    assert_eq!(error_code(&renamed.body.unwrap()), "tool_renamed");

    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT tool, error_code, source FROM usage_events \
         WHERE kind = 'tool_error' ORDER BY id",
    )
    .fetch_all(&env.ctx.pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "ma3_write".to_owned(),
                "invalid_params".to_owned(),
                "mcp".to_owned()
            ),
            (
                "ma3_get".to_owned(),
                "not_found".to_owned(),
                "mcp".to_owned()
            ),
            (
                "ma3_report".to_owned(),
                "tool_renamed".to_owned(),
                "mcp".to_owned()
            ),
        ]
    );

    // Rejected calls store replayable detail: redacted arguments, the
    // field-level errors, and the calling client on the event row.
    let details: Vec<(serde_json::Value, Option<String>)> = sqlx::query_as(
        "SELECT detail, client FROM usage_events WHERE kind = 'tool_error' ORDER BY id",
    )
    .fetch_all(&env.ctx.pool)
    .await
    .unwrap();
    let write_detail = &details[0].0;
    assert!(write_detail["errors"].as_array().unwrap().len() >= 2);
    let note = write_detail["arguments"]["note"].as_str().unwrap();
    assert!(note.contains("[REDACTED:"), "note was not redacted: {note}");
    assert!(!note.contains("AKIAIOSFODNN7EXAMPLE"));
    assert!(
        details
            .iter()
            .all(|(_, client)| client.as_deref() == Some("flow-agent@1.0"))
    );
    assert_eq!(details[1].0["errors"][0]["message"], "not found");
    assert!(
        details[1].0["errors"][0]["hint"]
            .as_str()
            .unwrap()
            .contains("ma3_search")
    );
    assert_eq!(details[2].0["arguments"], serde_json::json!({}));
}

#[sqlx::test(migrations = false)]
async fn send_feedback_records_context_and_allows_read_only_keys(pool: PgPool) {
    let env = setup(pool).await;
    let session = session_id(&env).await;

    let submitted = tools_call(
        env.app.clone(),
        &env.key,
        Some(&session),
        "ma3_send_feedback",
        json!({
            "kind": "search_miss",
            "message": "The search returned nothing useful for this setup.",
            "query": "flaky integration test",
            "expected": "a deterministic clock recipe"
        }),
    )
    .await;
    let submitted = submitted.body.unwrap();
    assert_eq!(error_code(&submitted), "");
    let feedback_id = submitted["result"]["structuredContent"]["feedback_id"]
        .as_str()
        .unwrap();
    assert!(feedback_id.starts_with("fb_"));
    assert_eq!(submitted["result"]["structuredContent"]["status"], "new");
    assert!(content_text(&submitted).contains(feedback_id));

    let context: serde_json::Value =
        sqlx::query_scalar("SELECT context FROM feedback WHERE id = $1")
            .bind(feedback_id)
            .fetch_one(&env.ctx.pool)
            .await
            .unwrap();
    assert_eq!(context["client"], "flow-agent@1.0");

    let read_only = readonly_key(&env).await;
    let submitted = tools_call(
        env.app,
        &read_only,
        Some(&session),
        "ma3_send_feedback",
        json!({"kind": "other", "message": "Read-only credentials can send feedback."}),
    )
    .await;
    let submitted = submitted.body.unwrap();
    assert_eq!(error_code(&submitted), "");
    assert_eq!(submitted["result"]["structuredContent"]["status"], "new");
}
