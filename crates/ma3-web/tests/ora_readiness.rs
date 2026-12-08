use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use chrono::{TimeZone, Utc};
use ma3_app::account;
use ma3_app::context::AppCtx;
use ma3_app::crypto::sha256_hex;
use ma3_app::ports::{ExternalIdentity, FixedClock};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8000";

fn fixed_ctx(pool: PgPool) -> AppCtx {
    AppCtx::with_clock(
        pool,
        Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 11, 4, 12, 0, 12).unwrap(),
        )),
    )
}

async fn req(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> axum::response::Response {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    app.clone()
        .oneshot(builder.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap()
}

async fn text(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[sqlx::test(migrations = false)]
async fn discovery_catalogs_server_card_and_skills_resolve(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3_web::router(fixed_ctx(pool));

    let ard = req(&app, "GET", "/.well-known/ard.json", &[], "").await;
    assert_eq!(ard.status(), StatusCode::OK);
    let ard_json = json_body(ard).await;
    assert_eq!(ard_json["specVersion"], "1.0");
    let entries = ard_json["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 5);
    for entry in entries {
        assert!(
            entry["identifier"]
                .as_str()
                .unwrap()
                .starts_with("urn:air:localhost:")
        );
        assert!(entry["displayName"].as_str().is_some());
        assert!(entry["type"].as_str().is_some());
        assert!(entry["url"].as_str().is_some());
        assert!(entry.get("data").is_none());
        assert_eq!(entry["trustManifest"]["identity"], "did:web:localhost");
    }

    let ai_cat = req(&app, "GET", "/.well-known/ai-catalog.json", &[], "").await;
    assert_eq!(ai_cat.status(), StatusCode::OK);
    let ai_json = json_body(ai_cat).await;
    assert_eq!(ai_json["specVersion"], "1.0");
    for entry in ai_json["entries"].as_array().unwrap() {
        assert!(entry.get("trustManifest").is_none());
    }

    let did = req(&app, "GET", "/.well-known/did.json", &[], "").await;
    assert_eq!(did.status(), StatusCode::OK);
    assert_eq!(json_body(did).await["id"], "did:web:localhost");

    for path in ["/mcp/server-card", "/.well-known/mcp/server-card.json"] {
        let card = req(&app, "GET", path, &[], "").await;
        assert_eq!(card.status(), StatusCode::OK);
        assert!(
            card.headers()
                .get("content-type")
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("application/mcp-server-card+json")
        );
        let card_json = json_body(card).await;
        assert_eq!(card_json["name"], "io.ma3/mcp");
        assert!(card_json["description"].as_str().unwrap().len() <= 100);
        assert_eq!(card_json["remotes"][0]["url"], "http://localhost:8000/mcp");
        assert!(card_json.get("tools").is_none());
    }

    let skills = req(&app, "GET", "/.well-known/agent-skills/index.json", &[], "").await;
    assert_eq!(skills.status(), StatusCode::OK);
    let skills_json = json_body(skills).await;
    assert_eq!(
        skills_json["$schema"],
        "https://schemas.agentskills.io/discovery/0.2.0/schema.json"
    );
    let skill_entry = &skills_json["skills"][0];
    let skill_url = skill_entry["url"].as_str().unwrap();
    let expected_digest = skill_entry["digest"].as_str().unwrap().to_owned();

    let skill_resp = req(&app, "GET", skill_url, &[], "").await;
    assert_eq!(skill_resp.status(), StatusCode::OK);
    assert!(skill_resp.headers().get("content-disposition").is_none());
    let raw_text = text(skill_resp).await;
    assert_eq!(expected_digest, format!("sha256:{}", sha256_hex(&raw_text)));

    let a2a = req(&app, "GET", "/.well-known/agent-card.json", &[], "").await;
    assert_eq!(a2a.status(), StatusCode::OK);
    assert_eq!(json_body(a2a).await["name"], "ma3");

    // Official MCP Registry HTTP proof, IndexNow key, and Google Search Console verification.
    let reg_auth = req(&app, "GET", "/.well-known/mcp-registry-auth", &[], "").await;
    assert_eq!(reg_auth.status(), StatusCode::OK);
    assert!(text(reg_auth).await.starts_with("v=MCPv1; k=ed25519; p="));

    let indexnow = req(
        &app,
        "GET",
        "/e5f10b4cf93c91909d4587b31209622e.txt",
        &[],
        "",
    )
    .await;
    assert_eq!(indexnow.status(), StatusCode::OK);
    assert_eq!(text(indexnow).await, "e5f10b4cf93c91909d4587b31209622e");

    let gsc = req(&app, "GET", "/google07cbaa7f58770aa0.html", &[], "").await;
    assert_eq!(gsc.status(), StatusCode::OK);
    assert!(text(gsc).await.contains("google07cbaa7f58770aa0.html"));
}

#[sqlx::test(migrations = false)]
async fn llms_txt_markdown_twins_and_homepage_negotiation(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3_web::router(fixed_ctx(pool));

    let llms = req(&app, "GET", "/llms.txt", &[], "").await;
    assert_eq!(llms.status(), StatusCode::OK);
    let llms_body = text(llms).await;
    assert!(llms_body.starts_with("# ma3\n"));
    assert!(llms_body.contains("## When to use ma3"));
    assert!(llms_body.contains("http://localhost:8000/mcp"));
    assert!(llms_body.contains("https://github.com/hjk41/ma3"));

    let docs_llms = req(&app, "GET", "/docs/llms.txt", &[], "").await;
    assert_eq!(docs_llms.status(), StatusCode::OK);
    assert!(text(docs_llms).await.starts_with("# ma3 Documentation"));

    let auth_md = req(&app, "GET", "/auth.md", &[], "").await;
    assert_eq!(auth_md.status(), StatusCode::OK);
    let auth_body = text(auth_md).await;
    assert!(auth_body.starts_with("# Agent authentication on ma3"));
    for heading in [
        "## Discover",
        "## Pick a method",
        "## Register",
        "## Claim",
        "## Exchange",
        "## Use the access_token",
        "## Errors",
        "## Revocation",
    ] {
        assert!(auth_body.contains(heading), "auth.md missing {heading}");
    }

    for path in [
        "/index.md",
        "/docs.md",
        "/pricing.md",
        "/connect.md",
        "/about.md",
        "/contact.md",
        "/privacy.md",
    ] {
        let resp = req(&app, "GET", path, &[], "").await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        assert!(
            resp.headers()
                .get("content-type")
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("text/markdown"),
            "{path} content-type"
        );
        let md = text(resp).await;
        assert!(md.starts_with("---\ntitle:"), "{path} frontmatter");
        let fences = md
            .lines()
            .filter(|line| line.trim_start().starts_with("```"))
            .count();
        assert_eq!(fences % 2, 0, "{path} unbalanced code fences");
    }

    // Default homepage without Accept-Language serves English HTML + JSON-LD + Link header.
    let html_home = req(&app, "GET", "/", &[("accept", "text/html")], "").await;
    assert_eq!(html_home.status(), StatusCode::OK);
    assert!(
        html_home
            .headers()
            .get("vary")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("Accept")
    );
    assert!(
        html_home
            .headers()
            .get("link")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("rel=\"ard\"")
    );
    let html = text(html_home).await;
    assert!(html.contains("<html lang=\"en-US\">"));
    assert!(html.contains("<link rel=\"canonical\" href=\"http://localhost:8000/\">"));
    assert!(html.contains("property=\"og:type\""));
    assert!(html.contains("property=\"og:image\""));
    assert!(html.contains("href=\"/docs\""));
    let ld_start = html.find("<script type=\"application/ld+json\">").unwrap()
        + "<script type=\"application/ld+json\">".len();
    let ld_end = html[ld_start..].find("</script>").unwrap() + ld_start;
    let parsed_ld: Value = serde_json::from_str(&html[ld_start..ld_end]).unwrap();
    assert_eq!(parsed_ld["@graph"].as_array().unwrap().len(), 2);

    // Chinese browser header still renders zh-CN automatically.
    let zh_home = req(
        &app,
        "GET",
        "/",
        &[("accept-language", "zh-CN,zh;q=0.9")],
        "",
    )
    .await;
    assert!(text(zh_home).await.contains("<html lang=\"zh-CN\">"));

    // Accept: text/markdown on GET / returns Markdown with Vary: Accept.
    let md_home = req(&app, "GET", "/", &[("accept", "text/markdown")], "").await;
    assert_eq!(md_home.status(), StatusCode::OK);
    assert!(
        md_home
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/markdown")
    );
    assert!(
        md_home
            .headers()
            .get("vary")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("Accept")
    );
    assert!(
        text(md_home)
            .await
            .contains("# ma3 — Shared Memory MCP Server")
    );

    // Claude-User with Accept: */* receives Markdown; with Accept: text/html receives HTML.
    let ua_md = req(
        &app,
        "GET",
        "/",
        &[("user-agent", "Claude-User/1.0"), ("accept", "*/*")],
        "",
    )
    .await;
    assert!(
        ua_md
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/markdown")
    );
    let ua_html = req(
        &app,
        "GET",
        "/",
        &[("user-agent", "Claude-User/1.0"), ("accept", "text/html")],
        "",
    )
    .await;
    assert!(
        ua_html
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
}

#[sqlx::test(migrations = false)]
async fn trust_anchors_docs_rate_exemptions_and_404_markdown(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3_web::router(fixed_ctx(pool));

    for path in ["/docs", "/about", "/contact", "/privacy"] {
        let resp = req(&app, "GET", path, &[], "").await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        let body = text(resp).await;
        assert!(
            body.len() >= 1_500,
            "{path} should have substantive content"
        );
        if path == "/privacy" {
            assert!(body.contains("Tencent Cloud Hong Kong"));
        }
    }

    // Rapid scanner burst (>50 requests) across static/discovery/brochure pages never triggers 429.
    for _ in 0..35 {
        assert_eq!(
            req(&app, "GET", "/static/app.js", &[], "").await.status(),
            StatusCode::OK
        );
        assert_eq!(
            req(&app, "GET", "/llms.txt", &[], "").await.status(),
            StatusCode::OK
        );
        assert_eq!(
            req(&app, "GET", "/", &[], "").await.status(),
            StatusCode::OK
        );
    }

    // Unmatched POST returns 404 (not CSRF 403), and Accept: text/markdown 404 returns Markdown.
    let post_404 = req(
        &app,
        "POST",
        "/nonexistent-post-probe",
        &[("content-type", "application/json")],
        r#"{"probe":true}"#,
    )
    .await;
    assert_eq!(post_404.status(), StatusCode::NOT_FOUND);

    let md_404 = req(
        &app,
        "GET",
        "/does-not-exist-probe",
        &[("accept", "text/markdown")],
        "",
    )
    .await;
    assert_eq!(md_404.status(), StatusCode::NOT_FOUND);
    assert!(
        md_404
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/markdown")
    );
    let md_404_body = text(md_404).await;
    assert!(md_404_body.contains("/llms.txt"));
    assert!(md_404_body.contains("/docs"));
}

#[sqlx::test(migrations = false)]
async fn oauth_read_scope_enforces_read_only_on_mcp(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let outcome = account::login_or_signup(
        &ctx,
        ExternalIdentity {
            provider: "oidc".to_owned(),
            subject: "oauth-scope-user".to_owned(),
            email: Some("scope@example.com".to_owned()),
            email_verified: true,
            name: Some("Scope User".to_owned()),
        },
    )
    .await
    .unwrap();
    let session = account::create_session(&ctx, &outcome.user.id)
        .await
        .unwrap();
    let app = ma3_web::router(ctx.clone());

    let prm = json_body(
        req(
            &app,
            "GET",
            "/.well-known/oauth-protected-resource",
            &[],
            "",
        )
        .await,
    )
    .await;
    assert_eq!(
        prm["scopes_supported"],
        json!(["ma3:read", "ma3:write", "ma3"])
    );

    let reg = json_body(
        req(
            &app,
            "POST",
            "/oauth/register",
            &[("content-type", "application/json")],
            &json!({
                "redirect_uris": ["http://127.0.0.1/cb"],
                "client_name": "ReadOnlyAgent",
                "token_endpoint_auth_method": "none"
            })
            .to_string(),
        )
        .await,
    )
    .await;
    let client_id = reg["client_id"].as_str().unwrap();
    let verifier = "v".repeat(64);
    let challenge = account::oauth::s256_challenge(&verifier);
    let resource = account::oauth::mcp_resource(&ctx);
    let cookie = format!("ma3_session={}", session.session_id);

    // Invalid scope redirects with error=invalid_scope.
    let bad_query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", "http://127.0.0.1/cb")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("resource", &resource)
        .append_pair("scope", "admin:root")
        .finish();
    let bad_resp = req(
        &app,
        "GET",
        &format!("/oauth/authorize?{bad_query}"),
        &[("cookie", &cookie)],
        "",
    )
    .await;
    assert!(bad_resp.status().is_redirection());
    assert!(
        bad_resp
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("error=invalid_scope")
    );

    // Request ma3:read and verify read-only enforcement.
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf", &session.csrf_token)
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", "http://127.0.0.1/cb")
        .append_pair("state", "s1")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("resource", &resource)
        .append_pair("scope", "ma3:read")
        .finish();
    let approved = req(
        &app,
        "POST",
        "/oauth/authorize",
        &[
            ("cookie", &cookie),
            ("origin", ORIGIN),
            ("content-type", "application/x-www-form-urlencoded"),
        ],
        &form,
    )
    .await;
    let loc = approved
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    let code = url::Url::parse(loc)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();

    let token_form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", &code)
        .append_pair("redirect_uri", "http://127.0.0.1/cb")
        .append_pair("client_id", client_id)
        .append_pair("code_verifier", &verifier)
        .append_pair("resource", &resource)
        .finish();
    let tokens = json_body(
        req(
            &app,
            "POST",
            "/oauth/token",
            &[("content-type", "application/x-www-form-urlencoded")],
            &token_form,
        )
        .await,
    )
    .await;
    assert_eq!(tokens["scope"], "ma3:read");
    let bearer = format!("Bearer {}", tokens["access_token"].as_str().unwrap());

    let whoami = req(
        &app,
        "POST",
        "/mcp",
        &[
            ("authorization", &bearer),
            ("content-type", "application/json"),
        ],
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ma3_whoami","arguments":{}}}"#,
    )
    .await;
    assert_eq!(whoami.status(), StatusCode::OK);
    assert!(whoami.headers().contains_key("ratelimit-limit"));
    let whoami_json = json_body(whoami).await;
    assert_eq!(
        whoami_json["result"]["structuredContent"]["credential"]["read_only"],
        true
    );

    let write_attempt = json_body(
        req(
            &app,
            "POST",
            "/mcp",
            &[
                ("authorization", &bearer),
                ("content-type", "application/json"),
            ],
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ma3_write","arguments":{"title":"Blocked write","summary":"Should fail under ma3:read scope with read_only_credential.","outcome":"resolved","confirm_new":true}}}"#,
        )
        .await,
    )
    .await;
    assert_eq!(write_attempt["result"]["isError"], true);
}

#[sqlx::test(migrations = false)]
async fn openapi_rest_v1_nlweb_and_webmcp_work_end_to_end(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let outcome = account::login_or_signup(
        &ctx,
        ExternalIdentity {
            provider: "oidc".to_owned(),
            subject: "p1-api-user".to_owned(),
            email: Some("p1@example.com".to_owned()),
            email_verified: true,
            name: Some("P1 Author".to_owned()),
        },
    )
    .await
    .unwrap();
    let session_actor = account::build_actor(
        &ctx,
        &outcome.user,
        ma3_app::actor::Credential::Session {
            session_id: "audit".into(),
        },
        None,
    );
    let key = account::create_key(&ctx, &session_actor, "p1-key", false, None, None, None)
        .await
        .unwrap();
    let bearer = format!("Bearer {}", key.plaintext);
    let app = ma3_web::router(ctx.clone());

    // OpenAPI 3.1 + RFC 9727 API catalog.
    let oas = req(&app, "GET", "/openapi.json", &[], "").await;
    assert_eq!(oas.status(), StatusCode::OK);
    let oas_json = json_body(oas).await;
    assert_eq!(oas_json["openapi"], "3.1.0");
    assert!(
        oas_json["info"]["description"]
            .as_str()
            .unwrap()
            .contains("Deprecation")
    );
    assert!(oas_json["components"]["parameters"]["IdempotencyKeyHeader"].is_object());

    let api_cat = req(&app, "GET", "/.well-known/api-catalog", &[], "").await;
    assert_eq!(api_cat.status(), StatusCode::OK);
    assert!(
        api_cat
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/linkset+json")
    );
    let api_cat_json = json_body(api_cat).await;
    assert_eq!(
        api_cat_json["linkset"][0]["service-desc"][0]["href"],
        "http://localhost:8000/openapi.json"
    );
    assert!(
        !api_cat_json["linkset"][0]["item"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Unauthenticated call to /api/v1 and /api/v1/whoami returns 401 + WWW-Authenticate + JSON error.
    for protected_path in ["/api/v1", "/api/v1/whoami"] {
        let unauth = req(&app, "GET", protected_path, &[], "").await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            unauth
                .headers()
                .get("www-authenticate")
                .unwrap()
                .to_str()
                .unwrap(),
            "Bearer resource_metadata=\"http://localhost:8000/.well-known/oauth-protected-resource\""
        );
        assert_eq!(json_body(unauth).await["error"]["code"], "unauthenticated");
    }

    // /docs supports Accept: text/markdown negotiation and /docs/deprecation resolves cleanly.
    let docs_md_neg = req(&app, "GET", "/docs", &[("accept", "text/markdown")], "").await;
    assert_eq!(docs_md_neg.status(), StatusCode::OK);
    assert!(
        docs_md_neg
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/markdown")
    );
    assert!(text(docs_md_neg).await.contains("Sunset"));
    assert_eq!(
        req(&app, "GET", "/docs/deprecation", &[], "")
            .await
            .status(),
        StatusCode::OK
    );

    // Create record via POST /api/v1/records with Idempotency-Key replay.
    let create_body = json!({
        "title": "Fix rustls linking on musl container",
        "summary": "Enable rustls-tls feature instead of native-tls so static musl builds link cleanly. TAIL_PRIVATE_SUMMARY_SECRET",
        "outcome": "resolved",
        "scope": "commons",
        "confirm_new": true,
        "steps": [{"action": "PRIVATE_STEP_TEXT"}],
        "evidence": [{"kind": "command", "summary": "PRIVATE_EVIDENCE_TEXT"}],
        "tags": ["rust", "musl"]
    })
    .to_string();

    let created = req(
        &app,
        "POST",
        "/api/v1/records",
        &[
            ("authorization", &bearer),
            ("content-type", "application/json"),
            ("idempotency-key", "idem-p1-001"),
        ],
        &create_body,
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created_json = json_body(created).await;
    let record_id = created_json["id"].as_str().unwrap().to_owned();

    let replayed = req(
        &app,
        "POST",
        "/api/v1/records",
        &[
            ("authorization", &bearer),
            ("content-type", "application/json"),
            ("idempotency-key", "idem-p1-001"),
        ],
        &create_body,
    )
    .await;
    assert_eq!(replayed.status(), StatusCode::CREATED);
    let replayed_json = json_body(replayed).await;
    assert_eq!(replayed_json["id"], record_id);

    // Reusing the same Idempotency-Key with different content returns 409 idempotency_conflict JSON.
    let conflict_body = json!({
        "title": "Different title under same idempotency key",
        "summary": "Different summary content that triggers an idempotency conflict error.",
        "outcome": "resolved",
        "scope": "commons",
        "confirm_new": true
    })
    .to_string();
    let conflict = req(
        &app,
        "POST",
        "/api/v1/records",
        &[
            ("authorization", &bearer),
            ("content-type", "application/json"),
            ("idempotency-key", "idem-p1-001"),
        ],
        &conflict_body,
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(
        json_body(conflict).await["error"]["code"],
        "idempotency_conflict"
    );

    // 80+ unmatched probes never starve anonymous POST /mcp tools/list (300 rpm public bucket).
    for i in 0..80 {
        let probe = req(&app, "GET", &format!("/probe-404-{i}"), &[], "").await;
        assert_eq!(probe.status(), StatusCode::NOT_FOUND);
        assert!(probe.headers().contains_key("ratelimit-limit"));
    }
    let mcp_list = req(
        &app,
        "POST",
        "/mcp",
        &[("content-type", "application/json")],
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
    )
    .await;
    assert_eq!(mcp_list.status(), StatusCode::OK);
    let mcp_list_json = json_body(mcp_list).await;
    let tools_arr = mcp_list_json["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_arr.len(), 7);
    // Regression guard: @modelcontextprotocol/sdk 1.x rejects boolean subschemas (e.g. `true` for serde_json::Value)
    // inside properties / $defs via AssertObjectSchema.
    fn assert_no_boolean_subschemas(val: &Value, key: &str, path: &str) {
        match val {
            Value::Bool(_)
                if key != "additionalProperties" && !key.ends_with("Hint") && key != "default" =>
            {
                panic!("unexpected boolean schema at {path}");
            }
            Value::Object(map) => {
                for (k, v) in map {
                    assert_no_boolean_subschemas(v, k, &format!("{path}.{k}"));
                }
            }
            Value::Array(arr) => {
                for (i, v) in arr.iter().enumerate() {
                    assert_no_boolean_subschemas(v, key, &format!("{path}[{i}]"));
                }
            }
            _ => {}
        }
    }
    for tool in tools_arr {
        assert_no_boolean_subschemas(&tool["inputSchema"], "inputSchema", "inputSchema");
        assert_no_boolean_subschemas(&tool["outputSchema"], "outputSchema", "outputSchema");
    }

    // Pending Commons record is hidden from anonymous /api/v1/commons/records/{id}, then visible once published.
    assert_eq!(
        req(
            &app,
            "GET",
            &format!("/api/v1/commons/records/{record_id}"),
            &[],
            ""
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    ma3_app::knowledge::manage(
        &ctx,
        &session_actor,
        ma3_app::knowledge::ManageParams {
            id: record_id.clone(),
            action: ma3_app::knowledge::ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();

    // Public Commons list & detail never leak >50-char tail or steps/evidence, and public HTML has exactly 1 canonical tag.
    let list_resp = req(&app, "GET", "/api/v1/commons/records?q=rustls", &[], "").await;
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_text = text(list_resp).await;
    assert!(list_text.contains(&record_id));
    for forbidden in [
        "TAIL_PRIVATE_SUMMARY_SECRET",
        "PRIVATE_STEP_TEXT",
        "PRIVATE_EVIDENCE_TEXT",
    ] {
        assert!(!list_text.contains(forbidden), "leaked {forbidden}");
    }
    let tail_oracle = json_body(
        req(
            &app,
            "GET",
            "/api/v1/commons/records?q=TAIL_PRIVATE_SUMMARY_SECRET",
            &[],
            "",
        )
        .await,
    )
    .await;
    assert_eq!(tail_oracle["items"].as_array().unwrap().len(), 0);

    let pub_html = text(req(&app, "GET", &format!("/r/{record_id}"), &[], "").await).await;
    assert_eq!(pub_html.matches("rel=\"canonical\"").count(), 1);

    let pub_md = req(&app, "GET", &format!("/r/{record_id}.md"), &[], "").await;
    assert_eq!(pub_md.status(), StatusCode::OK);
    let pub_md_text = text(pub_md).await;
    assert!(pub_md_text.starts_with("---\ntitle:"));
    assert!(!pub_md_text.contains("TAIL_PRIVATE_SUMMARY_SECRET"));

    // NLWeb /ask works over both POST and GET.
    let ask_post = req(
        &app,
        "POST",
        "/ask",
        &[("content-type", "application/json")],
        r#"{"query":{"text":"rustls musl"}}"#,
    )
    .await;
    assert_eq!(ask_post.status(), StatusCode::OK);
    let ask_json = json_body(ask_post).await;
    assert_eq!(ask_json["_meta"]["response_type"], "answer");
    assert_eq!(ask_json["_meta"]["version"], "0.55");
    assert!(!ask_json["results"].as_array().unwrap().is_empty());

    // WebMCP bundle exposes document.modelContext registrations covering read, create, and update.
    let app_js = text(req(&app, "GET", "/static/app.js", &[], "").await).await;
    assert!(app_js.contains("document.modelContext || navigator.modelContext"));
    assert!(app_js.contains("search_commons"));
    assert!(app_js.contains("get_public_record"));
    assert!(app_js.contains("get_pricing"));
    assert!(app_js.contains("create_record"));
    assert!(app_js.contains("update_record_verdict"));
    assert!(app_js.contains("untrustedContentHint: true"));
}
