use std::collections::HashSet;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use chrono::{TimeZone, Utc};
use ma3_app::account;
use ma3_app::actor::{Credential, RequestActor};
use ma3_app::admin;
use ma3_app::context::{AppConfig, AppCtx};
use ma3_app::knowledge::{self, AttestParams, AttestVerdict, Scope, WriteParams, WriteScope};
use ma3_app::ports::{ExternalIdentity, FixedClock};
use ma3_core::model::{FlagReason, Outcome};
use ma3_store::repo::users::UserRow;
use sqlx::PgPool;
use tower::ServiceExt;

fn ctx(pool: PgPool) -> AppCtx {
    AppCtx::with_clock(
        pool,
        Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 11, 5, 12, 0, 0).unwrap(),
        )),
    )
}

async fn user(ctx: &AppCtx, subject: &str) -> (UserRow, account::CreatedSession) {
    let outcome = account::login_or_signup(
        ctx,
        ExternalIdentity {
            provider: "oidc".to_owned(),
            subject: subject.to_owned(),
            email: Some(format!("{subject}@example.com")),
            name: Some(subject.to_owned()),
        },
    )
    .await
    .unwrap();
    let session = account::create_session(ctx, &outcome.user.id)
        .await
        .unwrap();
    (outcome.user, session)
}

fn actor(ctx: &AppCtx, user: &UserRow) -> RequestActor {
    account::build_actor(
        ctx,
        user,
        Credential::Session {
            session_id: "audit".into(),
        },
        None,
    )
}

fn cookie(session: &account::CreatedSession) -> String {
    format!("ma3_session={}", session.session_id)
}

async fn get(app: &axum::Router, uri: &str, cookie: Option<&str>) -> axum::response::Response {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    app.clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn admin_pages_are_404_for_anonymous_and_normal_users(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut ctx = ctx(pool);
    let (admin_user, admin_session) = user(&ctx, "m2c-admin").await;
    let (_plain, plain_session) = user(&ctx, "m2c-plain").await;
    ctx = ctx.with_config(AppConfig {
        admin_user_ids: HashSet::from([admin_user.id.clone()]),
        ..AppConfig::for_tests()
    });
    let app = ma3_web::router(ctx);

    for path in [
        "/admin",
        "/admin/flags",
        "/admin/users",
        "/admin/search-lab",
        "/admin/orgs",
    ] {
        let anonymous = get(&app, path, None).await;
        if path == "/admin/orgs" {
            // Existing M3-D page redirects anonymous callers to login.
            assert!(anonymous.status().is_redirection(), "{path}");
        } else {
            assert_eq!(anonymous.status(), StatusCode::NOT_FOUND, "{path}");
        }
        let normal = get(&app, path, Some(&cookie(&plain_session))).await;
        assert_eq!(normal.status(), StatusCode::NOT_FOUND, "{path}");
        let allowed = get(&app, path, Some(&cookie(&admin_session))).await;
        assert_eq!(allowed.status(), StatusCode::OK, "{path}");
    }
}

#[sqlx::test(migrations = false)]
async fn search_lab_renders_chinese_empty_and_embedding_states(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut context = ctx(pool);
    let (admin_user, admin_session) = user(&context, "m2c-lab-admin").await;
    context = context.with_config(AppConfig {
        admin_user_ids: HashSet::from([admin_user.id.clone()]),
        ..AppConfig::for_tests()
    });
    let app = ma3_web::router(context);

    let response = get(
        &app,
        "/admin/search-lab?q=zzzz-no-such-record&lang=zh-CN",
        Some(&cookie(&admin_session)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("当前 Commons 范围内没有匹配结果"), "{html}");
    assert!(html.contains("未配置向量服务"), "{html}");
    assert!(!html.contains("ma3_write"), "{html}");

    let response = get(
        &app,
        "/admin/search-lab?q=zzzz-no-such-record&lang=en-US",
        Some(&cookie(&admin_session)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("No matches in Commons"), "{html}");
    assert!(html.contains("Embedding is not configured"), "{html}");
    assert!(!html.contains("ma3_write"), "{html}");
}

#[sqlx::test(migrations = false)]
async fn search_lab_label_controls_require_commons_scope(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut context = ctx(pool);
    let (admin_user, admin_session) = user(&context, "m2c-label-admin").await;
    let (author, _author_session) = user(&context, "m2c-label-author").await;
    context = context.with_config(AppConfig {
        admin_user_ids: HashSet::from([admin_user.id.clone()]),
        ..AppConfig::for_tests()
    });
    let author_actor = actor(&context, &author);
    let record_id = knowledge::write(
        &context,
        &author_actor,
        WriteParams {
            title: "LabelScopeRecord".to_owned(),
            summary: "A reusable, verified conclusion with enough detail for label tests."
                .to_owned(),
            outcome: Outcome::Resolved,
            scope: WriteScope::Commons,
            space: None,
            applicable_if: Vec::new(),
            not_applicable_if: Vec::new(),
            steps: Vec::new(),
            evidence: Vec::new(),
            tags: Vec::new(),
            target_product: None,
            target_component: None,
            environment: serde_json::Map::new(),
            links: Vec::new(),
            idempotency_key: None,
            dry_run: false,
            confirm_new: true,
            search_id: None,
        },
    )
    .await
    .unwrap()
    .id
    .unwrap();
    knowledge::manage(
        &context,
        &author_actor,
        knowledge::ManageParams {
            record_id: record_id.clone(),
            action: knowledge::ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();

    let app = ma3_web::router(context);
    let commons = get(
        &app,
        "/admin/search-lab?q=LabelScopeRecord&scope=commons&lang=en-US",
        Some(&cookie(&admin_session)),
    )
    .await;
    let body = to_bytes(commons.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("/admin/search-lab/judge"), "{html}");

    let all = get(
        &app,
        "/admin/search-lab?q=LabelScopeRecord&scope=all&lang=en-US",
        Some(&cookie(&admin_session)),
    )
    .await;
    let body = to_bytes(all.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(!html.contains("/admin/search-lab/judge"), "{html}");
    assert!(!html.contains("/admin/search-lab/case"), "{html}");
    assert!(!html.contains("/admin/search-lab/label"), "{html}");
}

#[sqlx::test(migrations = false)]
async fn hidden_commons_record_is_404_for_anonymous(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut ctx = ctx(pool);
    let (admin_user, _admin_session) = user(&ctx, "m2c-hide-admin").await;
    let (author, _author_session) = user(&ctx, "m2c-hide-author").await;
    let (reporter, _reporter_session) = user(&ctx, "m2c-hide-reporter").await;
    ctx = ctx.with_config(AppConfig {
        admin_user_ids: HashSet::from([admin_user.id.clone()]),
        ..AppConfig::for_tests()
    });

    let author_actor = actor(&ctx, &author);
    let reporter_actor = actor(&ctx, &reporter);
    let record_id = knowledge::write(
        &ctx,
        &author_actor,
        WriteParams {
            title: "Hidden by an admin".to_owned(),
            summary: "A reusable, verified conclusion with enough detail for the tests.".to_owned(),
            outcome: Outcome::Resolved,
            scope: WriteScope::Commons,
            space: None,
            applicable_if: Vec::new(),
            not_applicable_if: Vec::new(),
            steps: Vec::new(),
            evidence: Vec::new(),
            tags: Vec::new(),
            target_product: None,
            target_component: None,
            environment: serde_json::Map::new(),
            links: Vec::new(),
            idempotency_key: None,
            dry_run: false,
            confirm_new: true,
            search_id: None,
        },
    )
    .await
    .unwrap()
    .id
    .unwrap();
    knowledge::manage(
        &ctx,
        &author_actor,
        knowledge::ManageParams {
            record_id: record_id.clone(),
            action: knowledge::ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();
    knowledge::attest(
        &ctx,
        &reporter_actor,
        AttestParams {
            record_id: record_id.clone(),
            verdict: AttestVerdict::Flag,
            note: Some("please review".to_owned()),
            reason: Some(FlagReason::Privacy),
            environment: serde_json::Map::new(),
            evidence: Vec::new(),
            search_id: None,
        },
    )
    .await
    .unwrap();

    let admin_actor = actor(&ctx, &admin_user);
    let flags = admin::list_flags(&ctx, &admin_actor).await.unwrap();
    assert_eq!(flags.len(), 1);
    admin::resolve_flag(
        &ctx,
        &admin_actor,
        &flags[0].id,
        admin::AdminFlagAction::Hide,
        Some("privacy review"),
    )
    .await
    .unwrap();

    let app = ma3_web::router(ctx);
    let anonymous = get(&app, &format!("/r/{record_id}"), None).await;
    assert_eq!(anonymous.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = false)]
async fn search_lab_copy_localizes_personal_space_and_orders_active_results_first(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut context = ctx(pool);
    let (admin_user, admin_session) = user(&context, "m2c-visual-admin").await;
    ma3_store::repo::spaces::ensure_personal_space(
        &context.pool,
        &admin_user.id,
        &format!("sp_{}", admin_user.id),
    )
    .await
    .unwrap();
    context = context.with_config(AppConfig {
        admin_user_ids: HashSet::from([admin_user.id.clone()]),
        ..AppConfig::for_tests()
    });
    let app = ma3_web::router(context.clone());

    let response = get(
        &app,
        "/admin/search-lab?lang=en-US",
        Some(&cookie(&admin_session)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(
        html.contains("personal-space diagnosis stays local"),
        "{html}"
    );
    assert!(!html.contains("always limited to Commons"), "{html}");
    assert!(html.contains("Personal space"), "{html}");

    let response = get(
        &app,
        "/admin/search-lab?lang=zh-CN",
        Some(&cookie(&admin_session)),
    )
    .await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("个人空间诊断仅用于当次查看"), "{html}");
    assert!(!html.contains("始终限定在 Commons"), "{html}");
    assert!(html.contains("个人空间"), "{html}");

    let author_actor = actor(&context, &admin_user);
    let record_id = knowledge::write(
        &context,
        &author_actor,
        WriteParams {
            title: "OrderProbeToken record".to_owned(),
            summary: "A reusable, verified conclusion with enough detail for ordering tests."
                .to_owned(),
            outcome: Outcome::Resolved,
            scope: WriteScope::Commons,
            space: None,
            applicable_if: Vec::new(),
            not_applicable_if: Vec::new(),
            steps: Vec::new(),
            evidence: Vec::new(),
            tags: Vec::new(),
            target_product: None,
            target_component: None,
            environment: serde_json::Map::new(),
            links: Vec::new(),
            idempotency_key: None,
            dry_run: false,
            confirm_new: true,
            search_id: None,
        },
    )
    .await
    .unwrap()
    .id
    .unwrap();
    knowledge::manage(
        &context,
        &author_actor,
        knowledge::ManageParams {
            record_id,
            action: knowledge::ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();

    let response = get(
        &app,
        "/admin/search-lab?q=OrderProbeToken&scope=commons&lang=en-US",
        Some(&cookie(&admin_session)),
    )
    .await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("lab-diagnostic"), "{html}");
    let pipeline = html.find("Search pipeline").expect("pipeline section");
    let pending = html.find("To label").expect("pending section");
    assert!(
        pipeline < pending,
        "active diagnostics must appear above the pending queue"
    );
}

fn extract_csrf(html: &str) -> String {
    let marker = "name=\"_csrf\" value=\"";
    let start = html.find(marker).expect("csrf input") + marker.len();
    let end = html[start..].find('"').expect("csrf value end") + start;
    html[start..end].to_owned()
}

fn form_body(pairs: &[(&str, &str)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

async fn post_form(
    app: &axum::Router,
    uri: &str,
    cookie: Option<&str>,
    body: String,
) -> axum::response::Response {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("origin", "http://localhost:8000");
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    app.clone()
        .oneshot(builder.body(Body::from(body)).unwrap())
        .await
        .unwrap()
}

async fn get_html(app: &axum::Router, uri: &str, cookie: &str) -> String {
    let response = get(app, uri, Some(cookie)).await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

fn title_text(html: &str) -> &str {
    let start = html.find("<title>").expect("title start") + "<title>".len();
    let end = html[start..].find("</title>").expect("title end") + start;
    &html[start..end]
}

#[sqlx::test(migrations = false)]
async fn search_lab_private_scope_posts_write_nothing(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut context = ctx(pool);
    let (admin_user, admin_session) = user(&context, "m2c-scope-admin").await;
    ma3_store::repo::spaces::ensure_personal_space(
        &context.pool,
        &admin_user.id,
        &format!("sp_{}", admin_user.id),
    )
    .await
    .unwrap();
    context = context.with_config(AppConfig {
        admin_user_ids: HashSet::from([admin_user.id.clone()]),
        ..AppConfig::for_tests()
    });
    let admin_actor = actor(&context, &admin_user);
    let app_context = context.clone();
    let app = ma3_web::router(context);
    let html = get_html(
        &app,
        "/admin/search-lab?lang=en-US",
        &cookie(&admin_session),
    )
    .await;
    let csrf = extract_csrf(&html);

    let record_id = knowledge::write(
        &app_context,
        &admin_actor,
        WriteParams {
            title: "PrivateScopeToken record".to_owned(),
            summary: "A reusable, verified conclusion with enough detail for scope tests."
                .to_owned(),
            outcome: Outcome::Resolved,
            scope: WriteScope::Commons,
            space: None,
            applicable_if: Vec::new(),
            not_applicable_if: Vec::new(),
            steps: Vec::new(),
            evidence: Vec::new(),
            tags: Vec::new(),
            target_product: None,
            target_component: None,
            environment: serde_json::Map::new(),
            links: Vec::new(),
            idempotency_key: None,
            dry_run: false,
            confirm_new: true,
            search_id: None,
        },
    )
    .await
    .unwrap()
    .id
    .unwrap();
    knowledge::manage(
        &app_context,
        &admin_actor,
        knowledge::ManageParams {
            record_id: record_id.clone(),
            action: knowledge::ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();

    let rejected_query = "PrivateScopeToken private context";
    let response = post_form(
        &app,
        "/admin/search-lab/case",
        Some(&cookie(&admin_session)),
        form_body(&[
            ("_csrf", &csrf),
            ("query", rejected_query),
            ("scope", "private"),
            ("tags", ""),
            ("target_product", ""),
            ("limit", "20"),
            ("intent", "find_record"),
            ("category", "missed_recall"),
            ("expectation", "match"),
            ("note", "should not be saved"),
        ]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cases: i64 = sqlx::query_scalar("SELECT count(*) FROM search_lab_cases WHERE query = $1")
        .bind(rejected_query)
        .fetch_one(&app_context.pool)
        .await
        .unwrap();
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit \
         WHERE action = 'search_lab.case_save' AND detail->>'query' = $1",
    )
    .bind(rejected_query)
    .fetch_one(&app_context.pool)
    .await
    .unwrap();
    assert_eq!(cases, 0);
    assert_eq!(audits, 0);

    let judge_query = "JudgePrivateScopeToken";
    let response = post_form(
        &app,
        "/admin/search-lab/judge",
        Some(&cookie(&admin_session)),
        form_body(&[
            ("_csrf", &csrf),
            ("scope", "private"),
            ("q", judge_query),
            ("query", judge_query),
            ("tags", ""),
            ("target_product", ""),
            ("limit", "20"),
            ("record_id", &record_id),
            ("relevance", "3"),
            ("reason", "private diagnosis"),
        ]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cases: i64 = sqlx::query_scalar("SELECT count(*) FROM search_lab_cases WHERE query = $1")
        .bind(judge_query)
        .fetch_one(&app_context.pool)
        .await
        .unwrap();
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit \
         WHERE action = 'search_lab.label_save' AND detail->>'reason' = 'private diagnosis'",
    )
    .fetch_one(&app_context.pool)
    .await
    .unwrap();
    assert_eq!(cases, 0);
    assert_eq!(audits, 0);

    let valid_case = ma3_app::admin::save_case(
        &app_context,
        &admin_actor,
        ma3_app::admin::CaseInput {
            query: "ValidScopedCase".to_owned(),
            scope: Scope::Commons,
            tags: Vec::new(),
            target_product: None,
            limit: 20,
            intent: "find_record".to_owned(),
            category: "missed_recall".to_owned(),
            expectation: "match".to_owned(),
            critical: false,
            note: String::new(),
        },
    )
    .await
    .unwrap();
    let response = post_form(
        &app,
        "/admin/search-lab/label",
        Some(&cookie(&admin_session)),
        form_body(&[
            ("_csrf", &csrf),
            ("scope", "private"),
            ("case_id", &valid_case.id),
            ("record", &record_id),
            ("relevance", "2"),
            ("reason", "private label"),
        ]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let labels: i64 =
        sqlx::query_scalar("SELECT count(*) FROM search_judgments WHERE case_id = $1")
            .bind(&valid_case.id)
            .fetch_one(&app_context.pool)
            .await
            .unwrap();
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit \
         WHERE action = 'search_lab.label_save' AND target = $1",
    )
    .bind(&valid_case.id)
    .fetch_one(&app_context.pool)
    .await
    .unwrap();
    assert_eq!(labels, 0);
    assert_eq!(audits, 0);
}

#[sqlx::test(migrations = false)]
async fn search_lab_filtered_case_redirect_keeps_input_and_draft(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut context = ctx(pool);
    let (admin_user, admin_session) = user(&context, "m2c-filter-admin").await;
    ma3_store::repo::spaces::ensure_personal_space(
        &context.pool,
        &admin_user.id,
        &format!("sp_{}", admin_user.id),
    )
    .await
    .unwrap();
    context = context.with_config(AppConfig {
        admin_user_ids: HashSet::from([admin_user.id.clone()]),
        ..AppConfig::for_tests()
    });
    let app_context = context.clone();
    let admin_actor = actor(&context, &admin_user);
    let app = ma3_web::router(context);
    let html = get_html(
        &app,
        "/admin/search-lab?lang=en-US",
        &cookie(&admin_session),
    )
    .await;
    let csrf = extract_csrf(&html);

    let mut params = WriteParams {
        title: "FilteredProbeToken record".to_owned(),
        summary: "A reusable, verified conclusion with enough detail for filter tests.".to_owned(),
        outcome: Outcome::Resolved,
        scope: WriteScope::Commons,
        space: None,
        applicable_if: Vec::new(),
        not_applicable_if: Vec::new(),
        steps: Vec::new(),
        evidence: Vec::new(),
        tags: vec!["FilterTag".to_owned()],
        target_product: Some("FilterProduct".to_owned()),
        target_component: None,
        environment: serde_json::Map::new(),
        links: Vec::new(),
        idempotency_key: None,
        dry_run: false,
        confirm_new: true,
        search_id: None,
    };
    params.scope = WriteScope::Commons;
    let record_id = knowledge::write(&app_context, &admin_actor, params)
        .await
        .unwrap()
        .id
        .unwrap();
    knowledge::manage(
        &app_context,
        &admin_actor,
        knowledge::ManageParams {
            record_id: record_id.clone(),
            action: knowledge::ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();

    let response = post_form(
        &app,
        "/admin/search-lab/case",
        Some(&cookie(&admin_session)),
        form_body(&[
            ("_csrf", &csrf),
            ("query", "FilteredProbeToken"),
            ("scope", "commons"),
            ("tags", "FilterTag"),
            ("target_product", "FilterProduct"),
            ("limit", "7"),
            ("intent", "find_record"),
            ("category", "missed_recall"),
            ("expectation", "match"),
            ("note", "filtered case note"),
        ]),
    )
    .await;
    assert!(
        response.status().is_redirection(),
        "{:?}",
        response.status()
    );
    let location = response
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(location.contains("case="), "{location}");
    let case_id = location
        .split("case=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_owned();

    let reopened = get_html(&app, &location, &cookie(&admin_session)).await;
    assert!(
        reopened.contains("value=\"FilteredProbeToken\""),
        "{reopened}"
    );
    assert!(
        reopened.contains("name=\"tags\" value=\"filtertag\""),
        "{reopened}"
    );
    assert!(
        reopened.contains("name=\"target_product\" value=\"filterproduct\""),
        "{reopened}"
    );
    assert!(
        reopened.contains("name=\"limit\" type=\"number\" min=\"1\" max=\"20\" value=\"7\""),
        "{reopened}"
    );
    assert!(reopened.contains("filtered case note"), "{reopened}");

    let response = post_form(
        &app,
        "/admin/search-lab/label",
        Some(&cookie(&admin_session)),
        form_body(&[
            ("_csrf", &csrf),
            ("scope", "commons"),
            ("q", "FilteredProbeToken"),
            ("case_id", &case_id),
            ("record", &record_id),
            ("relevance", "3"),
            ("reason", "because it is the expected answer"),
        ]),
    )
    .await;
    assert!(response.status().is_redirection());
    let reopened = get_html(&app, &location, &cookie(&admin_session)).await;
    assert!(
        reopened.contains("because it is the expected answer"),
        "{reopened}"
    );

    let response = post_form(
        &app,
        "/admin/search-lab/label",
        Some(&cookie(&admin_session)),
        form_body(&[
            ("_csrf", &csrf),
            ("scope", "commons"),
            ("q", "FilteredProbeToken"),
            ("case_id", &case_id),
            ("record", &record_id),
            ("relevance", "2"),
            ("reason", "AKIAIOSFODNN7EXAMPLE"),
        ]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("value=\"AKIAIOSFODNN7EXAMPLE\""), "{html}");
    assert!(html.contains("value=\"2\" selected"), "{html}");

    let case_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM search_lab_cases WHERE query = $1 AND result_limit = 7",
    )
    .bind("FilteredProbeToken")
    .fetch_one(&app_context.pool)
    .await
    .unwrap();
    let label_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM search_judgments WHERE case_id = $1")
            .bind(&case_id)
            .fetch_one(&app_context.pool)
            .await
            .unwrap();
    assert_eq!(case_count, 1, "redirect must not create a duplicate case");
    assert_eq!(label_count, 1, "failed secret label must not overwrite");
}

#[sqlx::test(migrations = false)]
async fn search_lab_phase3_forms_require_csrf_and_private_compare_is_transient(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut context = ctx(pool);
    let (admin_user, admin_session) = user(&context, "m2c-p3-admin").await;
    let (_plain, plain_session) = user(&context, "m2c-p3-plain").await;
    context = context.with_config(AppConfig {
        admin_user_ids: HashSet::from([admin_user.id.clone()]),
        ..AppConfig::for_tests()
    });
    let app = ma3_web::router(context.clone());
    let html = get_html(
        &app,
        "/admin/search-lab?lang=en-US",
        &cookie(&admin_session),
    )
    .await;
    let csrf = extract_csrf(&html);

    let missing_csrf = post_form(
        &app,
        "/admin/search-lab/compare",
        Some(&cookie(&admin_session)),
        form_body(&[
            ("q", "Phase3CompareToken"),
            ("scope", "commons"),
            ("vector_enabled", "1"),
        ]),
    )
    .await;
    assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);

    // A non-admin request is rejected before reaching the admin handler (the
    // admin CSRF token is invalid for the plain session).
    let plain = post_form(
        &app,
        "/admin/search-lab/experiment",
        Some(&cookie(&plain_session)),
        form_body(&[("_csrf", &csrf), ("vector_enabled", "1")]),
    )
    .await;
    assert_eq!(plain.status(), StatusCode::FORBIDDEN);

    let compared = post_form(
        &app,
        "/admin/search-lab/compare",
        Some(&cookie(&admin_session)),
        form_body(&[
            ("_csrf", &csrf),
            ("lang", "en-US"),
            ("q", "Phase3CompareToken"),
            ("scope", "private"),
            ("vector_enabled", "1"),
            ("trigram_enabled", "1"),
            ("identifier_enabled", "1"),
            ("vector_floor", "0.45"),
            ("vector_relative", "0.8"),
            ("trigram_floor", "0.30"),
            ("trigram_relative", "0.75"),
        ]),
    )
    .await;
    assert_eq!(compared.status(), StatusCode::OK);
    let body = to_bytes(compared.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("Single-query comparison"), "{html}");
    let reports: i64 = sqlx::query_scalar("SELECT count(*) FROM search_lab_reports")
        .fetch_one(&context.pool)
        .await
        .unwrap();
    let logs: i64 = sqlx::query_scalar("SELECT count(*) FROM search_logs")
        .fetch_one(&context.pool)
        .await
        .unwrap();
    assert_eq!(reports, 0);
    assert_eq!(logs, 0);

    let reports_page = get_html(
        &app,
        "/admin/search-lab?report=labrep_missing&lang=en-US",
        &cookie(&admin_session),
    )
    .await;
    assert!(
        reports_page.contains("could not be found"),
        "{reports_page}"
    );
}

#[sqlx::test(migrations = false)]
async fn search_lab_title_stays_short_and_panels_render_once(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut context = ctx(pool);
    let (admin_user, admin_session) = user(&context, "m2c-p3-title-admin").await;
    context = context.with_config(AppConfig {
        admin_user_ids: HashSet::from([admin_user.id.clone()]),
        ..AppConfig::for_tests()
    });
    let app = ma3_web::router(context);
    let html = get_html(
        &app,
        "/admin/search-lab?q=Phase3TitleToken&scope=private&tags=secret-tag\
         &target_product=secret-product&limit=7&lang=en-US",
        &cookie(&admin_session),
    )
    .await;

    let title = title_text(&html).trim();
    assert_eq!(title, "Search lab — ma3");
    for leaked in [
        "<",
        ">",
        "_csrf",
        "csrf",
        "Phase3TitleToken",
        "secret-tag",
        "secret-product",
        "action=",
    ] {
        assert!(!title.contains(leaked), "title leaked {leaked:?}: {title}");
    }

    for action in [
        "/admin/search-lab/compare",
        "/admin/search-lab/experiment",
        "/admin/search-lab/issue",
    ] {
        let needle = format!("action=\"{action}\"");
        assert_eq!(
            html.matches(&needle).count(),
            1,
            "expected exactly one {action} form"
        );
    }
    assert_eq!(html.matches("id=\"issues\"").count(), 1);
}

#[sqlx::test(migrations = false)]
async fn search_lab_report_detail_redacts_records_that_became_private(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut context = ctx(pool);
    let (admin_user, admin_session) = user(&context, "m2c-p3-report-admin").await;
    let (author, _author_session) = user(&context, "m2c-p3-report-author").await;
    context = context.with_config(AppConfig {
        admin_user_ids: HashSet::from([admin_user.id.clone()]),
        ..AppConfig::for_tests()
    });
    let admin_actor = actor(&context, &admin_user);
    let author_actor = actor(&context, &author);
    let record_id = knowledge::write(
        &context,
        &author_actor,
        WriteParams {
            title: "Phase3RedactToken record".to_owned(),
            summary: "A reusable, verified conclusion with enough detail for report tests."
                .to_owned(),
            outcome: Outcome::Resolved,
            scope: WriteScope::Commons,
            space: None,
            applicable_if: Vec::new(),
            not_applicable_if: Vec::new(),
            steps: Vec::new(),
            evidence: Vec::new(),
            tags: Vec::new(),
            target_product: None,
            target_component: None,
            environment: serde_json::Map::new(),
            links: Vec::new(),
            idempotency_key: None,
            dry_run: false,
            confirm_new: true,
            search_id: None,
        },
    )
    .await
    .unwrap()
    .id
    .unwrap();
    knowledge::manage(
        &context,
        &author_actor,
        knowledge::ManageParams {
            record_id: record_id.clone(),
            action: knowledge::ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();
    let case = admin::save_case(
        &context,
        &admin_actor,
        ma3_app::admin::CaseInput {
            query: "Phase3RedactToken".to_owned(),
            scope: Scope::Commons,
            tags: Vec::new(),
            target_product: None,
            limit: 20,
            intent: "find_record".to_owned(),
            category: "missed_recall".to_owned(),
            expectation: "match".to_owned(),
            critical: false,
            note: String::new(),
        },
    )
    .await
    .unwrap();
    admin::save_label(
        &context,
        &admin_actor,
        Scope::Commons,
        &case.id,
        &record_id,
        3,
        "direct",
    )
    .await
    .unwrap();
    let (_baseline, candidate) = admin::run_commons_experiment(
        &context,
        &admin_actor,
        ma3_app::knowledge::RetrievalConfig::default(),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE records SET status = 'hidden', hidden_at = now() WHERE id = $1")
        .bind(&record_id)
        .execute(&context.pool)
        .await
        .unwrap();

    let app = ma3_web::router(context);
    let html = get_html(
        &app,
        &format!("/admin/search-lab?report={}&lang=en-US", candidate),
        &cookie(&admin_session),
    )
    .await;
    assert!(html.contains("Unavailable record"), "{html}");
    assert!(!html.contains(&record_id), "{html}");
}
