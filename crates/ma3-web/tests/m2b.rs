use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use chrono::{DateTime, Duration, TimeZone, Utc};
use ma3_app::account;
use ma3_app::actor::{Credential, RequestActor};
use ma3_app::context::AppCtx;
use ma3_app::knowledge::{ManageAction, ManageParams, WriteParams, get, manage, summary_excerpt};
use ma3_app::ports::{Clock, ExternalIdentity, FixedClock};
use ma3_store::repo::users::UserRow;
use serde_json::json;
use sqlx::PgPool;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8000";
const IP: &str = "203.0.113.10";

fn fixed_ctx(pool: PgPool) -> AppCtx {
    AppCtx::with_clock(
        pool,
        Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 11, 4, 12, 0, 0).unwrap(),
        )),
    )
}

struct TestClock {
    now: Mutex<DateTime<Utc>>,
}

impl TestClock {
    fn new(now: DateTime<Utc>) -> Self {
        Self {
            now: Mutex::new(now),
        }
    }

    fn advance(&self, duration: Duration) {
        let mut now = self.now.lock().unwrap();
        *now += duration;
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }
}

async fn user_and_session(ctx: &AppCtx, subject: &str) -> (UserRow, account::CreatedSession) {
    let outcome = account::login_or_signup(
        ctx,
        ExternalIdentity {
            provider: "oidc".to_owned(),
            subject: subject.to_owned(),
            email: Some(format!("{subject}@example.com")),
            email_verified: true,
            name: Some(format!("User {subject}")),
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

fn public_params(summary: &str) -> WriteParams {
    serde_json::from_value(json!({
        "title": "Public searchable title",
        "summary": summary,
        "outcome": "resolved",
        "scope": "commons",
        "confirm_new": true,
        "steps": [{"action": "SECRET_STEP_ACTION", "detail": "SECRET_STEP_DETAIL"}],
        "evidence": [{"kind": "observation", "summary": "SECRET_EVIDENCE_SUMMARY"}],
        "applicable_if": ["SECRET_APPLICABLE"],
        "not_applicable_if": ["SECRET_NOT_APPLICABLE"],
        "environment": {"host": "SECRET_ENV_HOST"},
        "target_product": "SECRET_PRODUCT",
        "target_component": "SECRET_COMPONENT",
        "tags": ["public-tag"]
    }))
    .unwrap()
}

fn private_params(title: &str) -> WriteParams {
    serde_json::from_value(json!({
        "title": title,
        "summary": "A private conclusion with enough detail for the test suite.",
        "outcome": "resolved",
        "scope": "private",
        "confirm_new": true
    }))
    .unwrap()
}

async fn write(ctx: &AppCtx, who: &RequestActor, params: WriteParams) -> String {
    ma3_app::knowledge::write(ctx, who, params)
        .await
        .unwrap()
        .id
        .unwrap()
}

async fn publish(ctx: &AppCtx, who: &RequestActor, id: &str) {
    manage(
        ctx,
        who,
        ManageParams {
            id: id.to_owned(),
            action: ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> axum::response::Response {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    if method != "GET" {
        builder = builder.header("origin", ORIGIN);
    }
    if body.is_some() {
        builder = builder.header("content-type", "application/x-www-form-urlencoded");
    }
    app.clone()
        .oneshot(builder.body(Body::from(body.unwrap_or_default())).unwrap())
        .await
        .unwrap()
}

async fn get_anon(app: &axum::Router, uri: &str) -> axum::response::Response {
    send(app, "GET", uri, &[("x-forwarded-for", IP)], None).await
}

async fn text(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[sqlx::test(migrations = false)]
async fn anonymous_commons_page_is_trimmed_and_indexable(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (author, _session) = user_and_session(&ctx, "m2b-public-author").await;
    let author_actor = actor(&ctx, &author);

    let summary =
        "This is the public part of the summary that is long enough. TAIL_MARKER_SHOULD_NOT_APPEAR";
    let id = write(&ctx, &author_actor, public_params(summary)).await;
    publish(&ctx, &author_actor, &id).await;

    let app = ma3_web::router(ctx.clone());
    let response = get_anon(&app, &format!("/r/{id}?lang=en-US")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = text(response).await;

    let excerpt = summary_excerpt(summary);
    assert!(body.contains("Public searchable title"), "{body}");
    assert!(body.contains(&excerpt), "{body}");
    assert!(body.contains("public-tag"), "{body}");
    assert!(body.contains("Resolved"), "{body}");
    assert!(body.contains("0 confirmations"), "{body}");
    assert!(
        body.contains(&format!(
            r#"<link rel="canonical" href="http://localhost:8000/r/{id}">"#
        )),
        "{body}"
    );
    assert!(
        body.contains(r#""@type":"TechArticle""#),
        "missing JSON-LD TechArticle"
    );
    assert!(body.contains(r#""isAccessibleForFree":false"#), "{body}");
    assert!(body.contains(r#""cssSelector":".paywalled""#), "{body}");
    assert!(body.contains("Sign in to see the full solution"), "{body}");
    assert!(body.contains("Connect your agent"), "{body}");
    assert!(
        body.contains(&format!("/auth/login?next=%2Fr%2F{id}")),
        "sign-in CTA must preserve next={id}"
    );

    for secret in [
        "TAIL_MARKER_SHOULD_NOT_APPEAR",
        "SECRET_STEP_ACTION",
        "SECRET_STEP_DETAIL",
        "SECRET_EVIDENCE_SUMMARY",
        "SECRET_APPLICABLE",
        "SECRET_NOT_APPLICABLE",
        "SECRET_ENV_HOST",
        "SECRET_PRODUCT",
        "SECRET_COMPONENT",
    ] {
        assert!(!body.contains(secret), "public HTML leaked {secret}");
    }

    let display_name = account::users::current_display_name(&ctx, &author.id)
        .await
        .unwrap();
    assert!(body.contains(&display_name), "author display name missing");
}

#[sqlx::test(migrations = false)]
async fn anonymous_pages_hide_private_pending_hidden_and_missing(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (author, _session) = user_and_session(&ctx, "m2b-hidden-author").await;
    let author_actor = actor(&ctx, &author);

    let private_id = write(&ctx, &author_actor, private_params("Private record")).await;
    let pending_id = write(
        &ctx,
        &author_actor,
        public_params("A pending Commons record with a sufficiently long summary body."),
    )
    .await;

    let hidden_id = write(
        &ctx,
        &author_actor,
        public_params("A hidden Commons record with a sufficiently long summary body."),
    )
    .await;
    publish(&ctx, &author_actor, &hidden_id).await;
    let now = ctx.clock.now();
    sqlx::query(
        "UPDATE records SET status = 'hidden', hidden_at = $2, updated_at = $2 WHERE id = $1",
    )
    .bind(&hidden_id)
    .bind(now)
    .execute(&ctx.pool)
    .await
    .unwrap();

    let app = ma3_web::router(ctx.clone());
    for id in [&private_id, &pending_id, &hidden_id] {
        let response = get_anon(&app, &format!("/r/{id}")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "id {id}");
    }
    let missing = get_anon(&app, "/r/vk_doesnotexist").await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = false)]
async fn signed_in_users_still_get_the_full_record(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (author, author_session) = user_and_session(&ctx, "m2b-full-author").await;
    let (viewer, viewer_session) = user_and_session(&ctx, "m2b-full-viewer").await;
    let author_actor = actor(&ctx, &author);

    let id = write(
        &ctx,
        &author_actor,
        public_params("A public record with body fields that signed-in users can read."),
    )
    .await;
    publish(&ctx, &author_actor, &id).await;

    let app = ma3_web::router(ctx.clone());
    let response = send(
        &app,
        "GET",
        &format!("/r/{id}?lang=en-US"),
        &[("cookie", &cookie(&viewer_session))],
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = text(response).await;
    assert!(body.contains("SECRET_STEP_ACTION"), "{body}");
    assert!(body.contains("SECRET_EVIDENCE_SUMMARY"), "{body}");
    assert!(body.contains("SECRET_APPLICABLE"), "{body}");
    assert!(body.contains("SECRET_ENV_HOST"), "{body}");

    let author_page = send(
        &app,
        "GET",
        &format!("/r/{id}?lang=en-US"),
        &[("cookie", &cookie(&author_session))],
        None,
    )
    .await;
    assert_eq!(author_page.status(), StatusCode::OK);
    let _ = get(&ctx, &actor(&ctx, &viewer), &id).await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn robots_txt_lists_policy_and_sitemap(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let app = ma3_web::router(ctx);

    let response = send(&app, "GET", "/robots.txt", &[], None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "text/plain; charset=utf-8"
    );
    let body = text(response).await;
    for bot in [
        "Googlebot",
        "Bingbot",
        "Baiduspider",
        "OAI-SearchBot",
        "ChatGPT-User",
        "PerplexityBot",
        "Perplexity-User",
        "Claude-SearchBot",
        "Claude-User",
    ] {
        assert!(
            body.contains(&format!("User-agent: {bot}")),
            "missing {bot}"
        );
    }
    for bot in [
        "GPTBot",
        "ClaudeBot",
        "CCBot",
        "Google-Extended",
        "Applebot-Extended",
        "Bytespider",
        "meta-externalagent",
    ] {
        assert!(
            body.contains(&format!("User-agent: {bot}")),
            "missing {bot}"
        );
    }
    assert!(body.contains("User-agent: *"));
    for path in ["/mcp", "/docs", "/llms.txt", "/about", "/contact"] {
        assert!(
            body.contains(&format!("Allow: {path}")),
            "missing Allow: {path}"
        );
    }
    assert!(!body.contains("Disallow: /mcp"));
    for path in [
        "/settings",
        "/orgs",
        "/admin",
        "/auth",
        "/oauth",
        "/search",
        "/home",
        "/me",
    ] {
        assert!(
            body.contains(&format!("Disallow: {path}")),
            "missing {path}"
        );
    }
    assert!(body.contains("Sitemap: http://localhost:8000/sitemap.xml"));
}

#[sqlx::test(migrations = false)]
async fn sitemap_index_and_shard_contain_only_public_commons(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (author, _session) = user_and_session(&ctx, "m2b-sitemap-author").await;
    let author_actor = actor(&ctx, &author);

    let public_id = write(
        &ctx,
        &author_actor,
        public_params("A public sitemap record with a sufficiently long summary body."),
    )
    .await;
    publish(&ctx, &author_actor, &public_id).await;
    let private_id = write(
        &ctx,
        &author_actor,
        private_params("Private sitemap record"),
    )
    .await;
    let pending_id = write(
        &ctx,
        &author_actor,
        public_params("A pending sitemap record with a sufficiently long summary body."),
    )
    .await;

    let app = ma3_web::router(ctx.clone());
    let index = send(&app, "GET", "/sitemap.xml", &[], None).await;
    assert_eq!(index.status(), StatusCode::OK);
    let index_body = text(index).await;
    assert!(index_body.contains("<sitemapindex"));
    assert!(index_body.contains("/sitemap-1.xml"));

    let shard = send(&app, "GET", "/sitemap-1.xml", &[], None).await;
    assert_eq!(shard.status(), StatusCode::OK);
    let shard_body = text(shard).await;
    assert!(shard_body.contains("<urlset"));
    assert!(
        shard_body.contains(&format!("http://localhost:8000/r/{public_id}")),
        "{shard_body}"
    );
    assert!(!shard_body.contains(&private_id), "private record leaked");
    assert!(!shard_body.contains(&pending_id), "pending record leaked");
    for page in ["/pricing", "/connect", "/terms", "/privacy", "/refund"] {
        assert!(
            shard_body.contains(&format!("http://localhost:8000{page}")),
            "missing static page {page}"
        );
    }
}

#[sqlx::test(migrations = false)]
async fn blocked_crawlers_get_403_everywhere(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let app = ma3_web::router(ctx);

    for user_agent in [
        "Mozilla/5.0 (compatible; GPTBot/1.0; +https://openai.com/gptbot)",
        "CCBot/2.0",
        "Google-Extended",
        "Bytespider",
    ] {
        for path in ["/", "/robots.txt", "/sitemap.xml", "/r/vk_missing"] {
            let response = send(&app, "GET", path, &[("user-agent", user_agent)], None).await;
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "{user_agent} on {path}"
            );
        }
    }

    let allowed = send(
        &app,
        "GET",
        "/",
        &[("user-agent", "Mozilla/5.0 (compatible; OAI-SearchBot/1.0)")],
        None,
    )
    .await;
    assert_eq!(allowed.status(), StatusCode::OK);
}

#[sqlx::test(migrations = false)]
async fn anonymous_record_rate_limit_returns_429_with_retry_after(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (author, _session) = user_and_session(&ctx, "m2b-rate-author").await;
    let author_actor = actor(&ctx, &author);
    let id = write(
        &ctx,
        &author_actor,
        public_params("A public rate-limited record with a sufficiently long summary body."),
    )
    .await;
    publish(&ctx, &author_actor, &id).await;

    let app = ma3_web::router(ctx.clone());
    for _ in 0..30 {
        let response = get_anon(&app, &format!("/r/{id}")).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let limited = get_anon(&app, &format!("/r/{id}")).await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(limited.headers().contains_key("retry-after"));
}

#[sqlx::test(migrations = false)]
async fn sequential_enumeration_locks_the_ip_for_an_hour(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let clock = Arc::new(TestClock::new(
        Utc.with_ymd_and_hms(2026, 11, 4, 12, 0, 0).unwrap(),
    ));
    let ctx = AppCtx::with_clock(pool, clock.clone());
    let app = ma3_web::router(ctx);

    for _ in 0..30 {
        let response = get_anon(&app, "/r/vk_enum_missing").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    clock.advance(Duration::seconds(61));
    for _ in 0..20 {
        let response = get_anon(&app, "/r/vk_enum_missing").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    let locked = get_anon(&app, "/r/vk_enum_missing").await;
    assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry = locked
        .headers()
        .get("retry-after")
        .unwrap()
        .to_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(retry >= 3600, "expected a one-hour lockout, got {retry}");

    let still_locked = get_anon(&app, "/r/vk_another_missing").await;
    assert_eq!(still_locked.status(), StatusCode::TOO_MANY_REQUESTS);
}
