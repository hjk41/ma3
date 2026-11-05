use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use chrono::{TimeZone, Utc};
use ma3_app::account;
use ma3_app::actor::{Credential, RequestActor};
use ma3_app::context::AppCtx;
use ma3_app::crypto::sha256_hex;
use ma3_app::knowledge::{
    self, AttestParams, AttestVerdict, ManageAction, ManageParams, Scope, SearchParams, WriteParams,
};
use ma3_app::ports::{Email, ExternalIdentity, FixedClock, Mailer, PortResult};
use ma3_store::repo::users::UserRow;
use serde_json::json;
use sqlx::PgPool;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8000";

#[derive(Default)]
struct CaptureMailer {
    sent: Mutex<Vec<Email>>,
}

#[async_trait]
impl Mailer for CaptureMailer {
    async fn send(&self, msg: Email) -> PortResult<()> {
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }
}

fn fixed_ctx(pool: PgPool) -> AppCtx {
    AppCtx::with_clock(
        pool,
        Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 11, 4, 12, 0, 12).unwrap(),
        )),
    )
}

async fn user_and_session(ctx: &AppCtx, subject: &str) -> (UserRow, account::CreatedSession) {
    let outcome = account::login_or_signup(
        ctx,
        ExternalIdentity {
            provider: "oidc".to_owned(),
            subject: subject.to_owned(),
            email: Some(format!("{subject}@example.com")),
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

fn form_body(pairs: &[(&str, &str)]) -> String {
    form_body_owned(
        &pairs
            .iter()
            .map(|(k, v)| (*k, (*v).to_owned()))
            .collect::<Vec<_>>(),
    )
}

fn form_body_owned(pairs: &[(&str, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
    body: Option<String>,
) -> axum::response::Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    if let Some(csrf) = csrf {
        builder = builder.header("x-csrf-token", csrf);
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

async fn text(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn write_record(ctx: &AppCtx, who: &RequestActor, scope: &str, title: &str) -> String {
    let params: WriteParams = serde_json::from_value(json!({
        "title": title,
        "summary": "A reusable, verified conclusion with enough detail for the tests.",
        "outcome": "resolved",
        "scope": scope,
        "confirm_new": true
    }))
    .unwrap();
    knowledge::write(ctx, who, params)
        .await
        .unwrap()
        .id
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn anonymous_pages_redirect_to_login(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3_web::router(fixed_ctx(pool));
    for path in ["/home", "/search", "/me/records", "/settings/profile"] {
        let response = send(&app, "GET", path, None, None, None).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{path}");
        assert!(
            response
                .headers()
                .get("location")
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("/auth/login?next="),
            "{path}"
        );
    }
}

#[sqlx::test(migrations = false)]
async fn signed_in_root_redirects_to_home(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (_user, session) = user_and_session(&ctx, "root-redirect").await;
    let app = ma3_web::router(ctx);
    let response = send(&app, "GET", "/", Some(&cookie(&session)), None, None).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers().get("location").unwrap(), "/home");
}

#[sqlx::test(migrations = false)]
async fn home_shows_records_pending_attestations_reputation_and_last_used(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (author, session) = user_and_session(&ctx, "home-author").await;
    let (witness, _) = user_and_session(&ctx, "home-witness").await;
    let author_actor = actor(&ctx, &author);
    let witness_actor = actor(&ctx, &witness);

    write_record(&ctx, &author_actor, "private", "Home private record").await;
    let pending = write_record(&ctx, &author_actor, "commons", "Home pending record").await;
    let published = write_record(&ctx, &author_actor, "commons", "Home attested record").await;
    knowledge::manage(
        &ctx,
        &author_actor,
        ManageParams {
            record_id: published.clone(),
            action: ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();
    knowledge::attest(
        &ctx,
        &witness_actor,
        AttestParams {
            record_id: published,
            verdict: AttestVerdict::Confirm,
            note: None,
            reason: None,
            environment: serde_json::Map::new(),
            evidence: Vec::new(),
        },
    )
    .await
    .unwrap();

    let created = account::create_key(&ctx, &author_actor, "Home key", false, None, None, None)
        .await
        .unwrap();
    let key_actor = account::authenticate_key(&ctx, &created.plaintext)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(key_actor.user_id(), author.id);
    let last_used: Option<chrono::DateTime<Utc>> =
        sqlx::query_scalar("SELECT last_used_at FROM api_keys WHERE id = $1")
            .bind(&created.key.id)
            .fetch_one(&ctx.pool)
            .await
            .unwrap();
    assert!(last_used.is_some());

    let app = ma3_web::router(ctx.clone());
    let response = send(
        &app,
        "GET",
        "/home?lang=en-US",
        Some(&cookie(&session)),
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = text(response).await;
    assert!(body.contains("Home private record"), "{body}");
    assert!(body.contains("Home pending record"), "{body}");
    assert!(body.contains(&format!("/r/{pending}/publish")), "{body}");
    assert!(body.contains("Home attested record"), "{body}");
    let witness_handle: String = sqlx::query_scalar("SELECT handle::text FROM users WHERE id = $1")
        .bind(&witness.id)
        .fetch_one(&ctx.pool)
        .await
        .unwrap();
    assert!(body.contains(&witness_handle), "{body}");
    assert!(body.contains("Reputation"), "{body}");
    assert!(body.contains("Home key"), "{body}");
    assert!(body.contains("2026-11-04 12:00 UTC"), "{body}");
    assert!(!body.contains(">Never<"), "{body}");
}

#[sqlx::test(migrations = false)]
async fn search_page_matches_mcp_engine_and_logs_web_source(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, session) = user_and_session(&ctx, "search-page").await;
    let who = actor(&ctx, &user);
    let id = write_record(
        &ctx,
        &who,
        "private",
        "Kubernetes image pull secret rotation",
    )
    .await;

    let mcp = knowledge::search(
        &ctx,
        &who,
        SearchParams {
            query: "Kubernetes image pull secret rotation".to_owned(),
            scope: Scope::All,
            space: None,
            tags: Vec::new(),
            target_product: None,
            limit: 5,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        mcp.results.first().map(|hit| hit.id.as_str()),
        Some(id.as_str())
    );

    let app = ma3_web::router(ctx.clone());
    let response = send(
        &app,
        "GET",
        "/search?lang=en-US&q=Kubernetes%20image%20pull%20secret%20rotation",
        Some(&cookie(&session)),
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = text(response).await;
    assert!(
        body.contains("Kubernetes image pull secret rotation"),
        "{body}"
    );
    assert!(body.contains(&format!("/r/{id}")), "{body}");

    let web_logs: Vec<(String, String)> = sqlx::query_as(
        "SELECT query, source FROM search_logs WHERE source = 'web' ORDER BY id DESC",
    )
    .fetch_all(&ctx.pool)
    .await
    .unwrap();
    assert_eq!(web_logs.len(), 1);
    assert_eq!(web_logs[0].0, "Kubernetes image pull secret rotation");
    assert_eq!(web_logs[0].1, "web");
}

#[sqlx::test(migrations = false)]
async fn me_records_filters_and_bulk_actions_report_row_errors(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, session) = user_and_session(&ctx, "me-records").await;
    let (other, _) = user_and_session(&ctx, "me-records-other").await;
    let who = actor(&ctx, &user);
    let other_actor = actor(&ctx, &other);

    let keep = write_record(&ctx, &who, "private", "Keep this record").await;
    let pending = write_record(&ctx, &who, "commons", "Publish this record").await;
    let foreign = write_record(&ctx, &other_actor, "commons", "Foreign record").await;
    knowledge::manage(
        &ctx,
        &other_actor,
        ManageParams {
            record_id: foreign.clone(),
            action: ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();

    let app = ma3_web::router(ctx.clone());
    let cookie = cookie(&session);

    let filtered = send(
        &app,
        "GET",
        "/me/records?lang=en-US&status=pending",
        Some(&cookie),
        None,
        None,
    )
    .await;
    let body = text(filtered).await;
    assert!(body.contains("Publish this record"), "{body}");
    assert!(!body.contains("Keep this record"), "{body}");

    let by_title = send(
        &app,
        "GET",
        "/me/records?lang=en-US&q=Keep",
        Some(&cookie),
        None,
        None,
    )
    .await;
    let body = text(by_title).await;
    assert!(body.contains("Keep this record"), "{body}");
    assert!(!body.contains("Publish this record"), "{body}");
    let _ = keep;

    let publish_body = form_body_owned(&[
        ("_csrf", session.csrf_token.clone()),
        ("lang", "en-US".to_owned()),
        ("action", "publish".to_owned()),
        ("record_ids", pending.clone()),
    ]);
    let publish = send(
        &app,
        "POST",
        "/me/records/bulk",
        Some(&cookie),
        Some(&session.csrf_token),
        Some(publish_body),
    )
    .await;
    assert_eq!(publish.status(), StatusCode::OK);
    let body = text(publish).await;
    assert!(body.contains("1 updated, 0 failed"), "{body}");
    let status: String = sqlx::query_scalar("SELECT status FROM records WHERE id = $1")
        .bind(&pending)
        .fetch_one(&ctx.pool)
        .await
        .unwrap();
    assert_eq!(status, "published");

    let delete_body = form_body_owned(&[
        ("_csrf", session.csrf_token.clone()),
        ("lang", "en-US".to_owned()),
        ("action", "delete".to_owned()),
        ("record_ids", foreign.clone()),
    ]);
    let delete = send(
        &app,
        "POST",
        "/me/records/bulk",
        Some(&cookie),
        Some(&session.csrf_token),
        Some(delete_body),
    )
    .await;
    assert_eq!(delete.status(), StatusCode::OK);
    let body = text(delete).await;
    assert!(body.contains("0 updated, 1 failed"), "{body}");
    assert!(body.contains("forbidden"), "{body}");
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM records WHERE id = $1)")
        .bind(&foreign)
        .fetch_one(&ctx.pool)
        .await
        .unwrap();
    assert!(exists);
}

#[sqlx::test(migrations = false)]
async fn me_records_paginates_and_home_folds_long_lists(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, session) = user_and_session(&ctx, "me-paging").await;
    let who = actor(&ctx, &user);
    for n in 1..=23 {
        write_record(
            &ctx,
            &who,
            "private",
            &format!("Paged record number {n:02}"),
        )
        .await;
    }
    let app = ma3_web::router(ctx.clone());
    let cookie = cookie(&session);
    let page = |path: &'static str| {
        let app = app.clone();
        let cookie = cookie.clone();
        async move { text(send(&app, "GET", path, Some(&cookie), None, None).await).await }
    };
    let rows = |body: &str| body.matches("name=\"record_ids\"").count();

    let first = page("/me/records?lang=en-US").await;
    assert_eq!(rows(&first), 20, "{first}");
    assert!(first.contains("23 records · page 1 of 2"), "{first}");
    assert!(first.contains("href=\"/me/records?page=2\""), "{first}");

    let second = page("/me/records?lang=en-US&page=2").await;
    assert_eq!(rows(&second), 3, "{second}");
    assert!(second.contains("page 2 of 2"), "{second}");
    assert!(second.contains("name=\"page\" value=\"2\""), "{second}");

    let clamped = page("/me/records?lang=en-US&page=99").await;
    assert_eq!(rows(&clamped), 3, "{clamped}");
    let filtered = page("/me/records?lang=en-US&q=number+1").await;
    assert_eq!(rows(&filtered), 10, "{filtered}");
    assert!(!filtered.contains("class=\"pager\""), "{filtered}");

    let home = page("/home?lang=en-US").await;
    assert!(home.contains("id=\"fold-recent\""), "{home}");
    assert!(home.contains("Show all (10)"), "{home}");
}

#[sqlx::test(migrations = false)]
async fn profile_updates_handle_rate_limit_and_locale(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, session) = user_and_session(&ctx, "profile-update").await;
    let app = ma3_web::router(ctx.clone());
    let cookie = cookie(&session);
    let csrf = session.csrf_token.as_str();

    let display = form_body(&[
        ("_csrf", csrf),
        ("lang", "en-US"),
        ("display_name", "New Display"),
    ]);
    let response = send(
        &app,
        "POST",
        "/settings/profile",
        Some(&cookie),
        None,
        Some(display),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let name: String = sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
        .bind(&user.id)
        .fetch_one(&ctx.pool)
        .await
        .unwrap();
    assert_eq!(name, "New Display");

    let first = form_body(&[
        ("_csrf", csrf),
        ("lang", "en-US"),
        ("handle", "first-handle"),
    ]);
    let response = send(
        &app,
        "POST",
        "/settings/profile",
        Some(&cookie),
        None,
        Some(first),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        account::users::current_handle(&ctx, &user.id)
            .await
            .unwrap(),
        "first-handle"
    );

    let second = form_body(&[
        ("_csrf", csrf),
        ("lang", "en-US"),
        ("handle", "second-handle"),
    ]);
    let response = send(
        &app,
        "POST",
        "/settings/profile",
        Some(&cookie),
        None,
        Some(second),
    )
    .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(response.headers().contains_key("retry-after"));
    let body = text(response).await;
    assert!(body.contains("30 days"), "{body}");
    assert_eq!(
        account::users::current_handle(&ctx, &user.id)
            .await
            .unwrap(),
        "first-handle"
    );

    let locale = form_body(&[("_csrf", csrf), ("lang", "en-US"), ("locale", "en-US")]);
    let response = send(
        &app,
        "POST",
        "/settings/profile",
        Some(&cookie),
        None,
        Some(locale),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let stored: String = sqlx::query_scalar("SELECT locale FROM users WHERE id = $1")
        .bind(&user.id)
        .fetch_one(&ctx.pool)
        .await
        .unwrap();
    assert_eq!(stored, "en-US");

    let page = send(&app, "GET", "/settings/profile", Some(&cookie), None, None).await;
    let body = text(page).await;
    assert!(body.contains("Notification email"), "{body}");
    assert!(body.contains("Interface language"), "{body}");
}

fn token_from(mail: &Email) -> String {
    mail.text
        .split("token=")
        .nth(1)
        .expect("verification link has a token")
        .split_whitespace()
        .next()
        .expect("token is present")
        .to_owned()
}

#[sqlx::test(migrations = false)]
async fn email_verification_flow_and_rejections(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mailer = Arc::new(CaptureMailer::default());
    let ctx = fixed_ctx(pool).with_mailer(mailer.clone());
    let (user, session) = user_and_session(&ctx, "email-verify").await;
    let app = ma3_web::router(ctx.clone());
    let cookie_value = cookie(&session);
    let csrf = session.csrf_token.as_str();

    let body = form_body(&[
        ("_csrf", csrf),
        ("lang", "en-US"),
        ("email", "new-address@example.com"),
    ]);
    let response = send(
        &app,
        "POST",
        "/settings/profile",
        Some(&cookie_value),
        None,
        Some(body),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers().get("location").unwrap(),
        "/settings/profile?email_sent=1"
    );
    let sent = mailer.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let token = token_from(&sent[0]);

    // The old address stays in effect until the link is visited.
    let email: Option<String> = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(&user.id)
        .fetch_one(&ctx.pool)
        .await
        .unwrap();
    assert_eq!(email.as_deref(), Some("email-verify@example.com"));

    let verified = send(
        &app,
        "GET",
        &format!("/settings/email/verify?token={token}"),
        Some(&cookie_value),
        None,
        None,
    )
    .await;
    assert_eq!(verified.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        verified.headers().get("location").unwrap(),
        "/settings/profile?verified=1"
    );
    let email: Option<String> = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(&user.id)
        .fetch_one(&ctx.pool)
        .await
        .unwrap();
    assert_eq!(email.as_deref(), Some("new-address@example.com"));

    // Single use.
    let reused = send(
        &app,
        "GET",
        &format!("/settings/email/verify?token={token}"),
        Some(&cookie_value),
        None,
        None,
    )
    .await;
    assert_eq!(reused.status(), StatusCode::BAD_REQUEST);

    // Expired.
    let body = form_body(&[
        ("_csrf", csrf),
        ("lang", "en-US"),
        ("email", "late@example.com"),
    ]);
    send(
        &app,
        "POST",
        "/settings/profile",
        Some(&cookie_value),
        None,
        Some(body),
    )
    .await;
    let sent = mailer.sent.lock().unwrap().clone();
    let token = token_from(sent.last().unwrap());
    sqlx::query("UPDATE email_verifications SET expires_at = $2 WHERE token_hash = $1")
        .bind(sha256_hex(&token))
        .bind(ctx.clock.now() - chrono::Duration::hours(1))
        .execute(&ctx.pool)
        .await
        .unwrap();
    let expired = send(
        &app,
        "GET",
        &format!("/settings/email/verify?token={token}"),
        Some(&cookie_value),
        None,
        None,
    )
    .await;
    assert_eq!(expired.status(), StatusCode::BAD_REQUEST);

    // Wrong signed-in user.
    let (other, other_session) = user_and_session(&ctx, "email-other").await;
    let other_actor = actor(&ctx, &other);
    account::request_verification(&ctx, &other_actor, "other@example.com")
        .await
        .unwrap();
    let sent = mailer.sent.lock().unwrap().clone();
    let other_token = token_from(sent.last().unwrap());
    let wrong = send(
        &app,
        "GET",
        &format!("/settings/email/verify?token={other_token}"),
        Some(&cookie(&other_session)),
        None,
        None,
    )
    .await;
    // The other user is allowed to consume their own token; use the first user
    // for the wrong-user check instead.
    assert_eq!(wrong.status(), StatusCode::SEE_OTHER);

    account::request_verification(&ctx, &other_actor, "other2@example.com")
        .await
        .unwrap();
    let sent = mailer.sent.lock().unwrap().clone();
    let other_token = token_from(sent.last().unwrap());
    let wrong = send(
        &app,
        "GET",
        &format!("/settings/email/verify?token={other_token}"),
        Some(&cookie_value),
        None,
        None,
    )
    .await;
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn email_verification_daily_limit(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mailer = Arc::new(CaptureMailer::default());
    let ctx = fixed_ctx(pool).with_mailer(mailer);
    let (user, _) = user_and_session(&ctx, "email-limit").await;
    let who = actor(&ctx, &user);
    for index in 0..5 {
        account::request_verification(&ctx, &who, &format!("limit{index}@example.com"))
            .await
            .unwrap();
    }
    let error = account::request_verification(&ctx, &who, "limit5@example.com")
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ma3_app::error::AppError::RateLimited { .. }
    ));
}

#[sqlx::test(migrations = false)]
async fn log_mailer_never_writes_the_verification_link(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, _) = user_and_session(&ctx, "email-log").await;
    let who = actor(&ctx, &user);

    let buffer: Arc<Mutex<Vec<u8>>> = Arc::default();
    let writer = {
        let buffer = buffer.clone();
        move || Buffer(buffer.clone())
    };
    let subscriber = tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .without_time()
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    account::request_verification(&ctx, &who, "log@example.com")
        .await
        .unwrap();
    drop(guard);

    let output = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
    assert!(output.contains("log@example.com"), "{output}");
    assert!(!output.contains("token="), "{output}");
    assert!(!output.contains("/settings/email/verify"), "{output}");
}

#[derive(Clone)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[sqlx::test(migrations = false)]
async fn org_owners_without_email_see_the_banner(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (owner, owner_session) = user_and_session(&ctx, "banner-owner").await;
    let (member, member_session) = user_and_session(&ctx, "banner-member").await;
    let owner_actor = actor(&ctx, &owner);
    ma3_app::org::create_org(&ctx, &owner_actor, "Banner Team", "banner-team")
        .await
        .unwrap();
    let invite = ma3_app::org::create_invite(
        &ctx,
        &owner_actor,
        "banner-team",
        ma3_core::model::OrgRole::Member,
        1,
        None,
    )
    .await
    .unwrap();
    ma3_app::org::accept_invite(&ctx, &actor(&ctx, &member), &invite.token)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET email = NULL WHERE id = $1")
        .bind(&owner.id)
        .execute(&ctx.pool)
        .await
        .unwrap();

    let app = ma3_web::router(ctx.clone());
    let owner_cookie = cookie(&owner_session);
    let page = send(
        &app,
        "GET",
        "/orgs/banner-team?lang=en-US",
        Some(&owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(page.status(), StatusCode::OK);
    let body = text(page).await;
    assert!(body.contains("Add a notification email"), "{body}");
    assert!(body.contains("/settings/profile"), "{body}");

    let billing = send(
        &app,
        "GET",
        "/orgs/banner-team/billing?lang=en-US",
        Some(&owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(billing.status(), StatusCode::OK);
    assert!(text(billing).await.contains("Add a notification email"));

    let member_page = send(
        &app,
        "GET",
        "/orgs/banner-team?lang=en-US",
        Some(&cookie(&member_session)),
        None,
        None,
    )
    .await;
    // Members never see the owner-only billing banner.
    let member_body = text(member_page).await;
    assert!(
        !member_body.contains("Add a notification email"),
        "{member_body}"
    );

    sqlx::query("UPDATE users SET email = 'owner@example.com' WHERE id = $1")
        .bind(&owner.id)
        .execute(&ctx.pool)
        .await
        .unwrap();
    let page = send(
        &app,
        "GET",
        "/orgs/banner-team?lang=en-US",
        Some(&owner_cookie),
        None,
        None,
    )
    .await;
    assert!(!text(page).await.contains("Add a notification email"));
}
