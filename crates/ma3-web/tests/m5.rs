use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use ma3_app::account;
use ma3_app::actor::{Credential, RequestActor};
use ma3_app::context::{AppConfig, AppCtx};
use ma3_app::feedback::{self, FeedbackInput, FeedbackKind, FeedbackSource};
use ma3_app::knowledge::{
    self, ManageAction, ManageParams, Scope, SearchParams, SearchSource, WriteParams, WriteScope,
};
use ma3_app::ports::{Email, ExternalIdentity, Mailer, PortResult};
use ma3_core::model::Outcome;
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

fn ctx(pool: PgPool) -> AppCtx {
    AppCtx::new(pool)
}

async fn user(ctx: &AppCtx, subject: &str) -> (UserRow, account::CreatedSession) {
    let outcome = account::login_or_signup(
        ctx,
        ExternalIdentity {
            provider: "oidc".to_owned(),
            subject: subject.to_owned(),
            email: Some(format!("{subject}@example.com")),
            email_verified: true,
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

fn form_body(pairs: &[(&str, &str)]) -> String {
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

async fn body_text(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn write_params(title: &str) -> WriteParams {
    WriteParams {
        title: title.to_owned(),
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
    }
}

async fn publish_commons(ctx: &AppCtx, who: &RequestActor, title: &str) -> String {
    let id = knowledge::write(ctx, who, write_params(title))
        .await
        .unwrap()
        .id
        .unwrap();
    knowledge::manage(
        ctx,
        who,
        ManageParams {
            id: id.clone(),
            action: ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();
    id
}

#[sqlx::test(migrations = false)]
async fn feedback_page_prefills_submits_rejects_secrets_and_shows_replies(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = ctx(pool.clone());
    let (user, session) = user(&ctx, "m5-feedback").await;
    let app = ma3_web::router(ctx.clone());

    let anonymous = send(&app, "GET", "/feedback", None, None, None).await;
    assert!(anonymous.status().is_redirection());

    let prefilled = send(
        &app,
        "GET",
        "/feedback?kind=search_miss&q=db%20rotation&sid=srch_abc123&lang=en-US",
        Some(&cookie(&session)),
        None,
        None,
    )
    .await;
    assert_eq!(prefilled.status(), StatusCode::OK);
    let html = body_text(prefilled).await;
    assert!(html.contains("value=\"db rotation\""), "{html}");
    assert!(html.contains("value=\"srch_abc123\""), "{html}");
    assert!(html.contains("My feedback"), "{html}");

    let body = form_body(&[
        ("lang", "en-US"),
        ("kind", "search_miss"),
        ("message", "Could not find how to rotate the database"),
        ("query", "db rotation"),
        ("expected", "a rotation guide"),
        ("search_id", "srch_abc123"),
    ]);
    let submitted = send(
        &app,
        "POST",
        "/feedback",
        Some(&cookie(&session)),
        Some(&session.csrf_token),
        Some(body),
    )
    .await;
    assert!(submitted.status().is_redirection());

    let (id, status): (String, String) =
        sqlx::query_as("SELECT id, status FROM feedback WHERE user_id = $1")
            .bind(&user.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "new");
    let stored_search: Option<String> =
        sqlx::query_scalar("SELECT search_id FROM feedback WHERE id = $1")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_search.as_deref(), Some("srch_abc123"));

    sqlx::query("UPDATE feedback SET status = 'done', admin_note = 'We fixed it.' WHERE id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    let mine = send(
        &app,
        "GET",
        "/feedback?lang=en-US&saved=1",
        Some(&cookie(&session)),
        None,
        None,
    )
    .await;
    let html = body_text(mine).await;
    assert!(html.contains("We fixed it."), "{html}");
    assert!(html.contains("Done"), "{html}");

    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM feedback")
        .fetch_one(&pool)
        .await
        .unwrap();
    let secret = form_body(&[
        ("lang", "en-US"),
        ("kind", "bug"),
        ("message", "The key AKIAIOSFODNN7EXAMPLE leaked"),
    ]);
    let rejected = send(
        &app,
        "POST",
        "/feedback",
        Some(&cookie(&session)),
        Some(&session.csrf_token),
        Some(secret),
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::OK);
    let html = body_text(rejected).await;
    assert!(html.contains("secret"), "{html}");
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM feedback")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, after);

    let invalid = form_body(&[
        ("lang", "en-US"),
        ("kind", "search_miss"),
        ("message", "invalid search id is stored as null"),
        ("search_id", "not-a-search-id"),
    ]);
    let accepted = send(
        &app,
        "POST",
        "/feedback",
        Some(&cookie(&session)),
        Some(&session.csrf_token),
        Some(invalid),
    )
    .await;
    assert!(accepted.status().is_redirection());
    let stored: Option<String> =
        sqlx::query_scalar("SELECT search_id FROM feedback WHERE message = $1")
            .bind("invalid search id is stored as null")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, None);
}

#[sqlx::test(migrations = false)]
async fn search_links_carry_sid_and_record_actions_link_back(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = ctx(pool.clone());
    let (alice, _alice_session) = user(&ctx, "m5-alice").await;
    let (bob, bob_session) = user(&ctx, "m5-bob").await;
    let alice_actor = actor(&ctx, &alice);
    let bob_actor = actor(&ctx, &bob);
    let title = "Web search feedback link record";
    let record_id = publish_commons(&ctx, &alice_actor, title).await;
    let app = ma3_web::router(ctx.clone());

    let search = knowledge::search_with_source(
        &ctx,
        &bob_actor,
        SearchParams {
            query: title.to_owned(),
            scope: Scope::Commons,
            space: None,
            tags: Vec::new(),
            target_product: None,
            target_component: None,
            limit: 20,
        },
        SearchSource::Web,
    )
    .await
    .unwrap();
    let sid = search.search_id;
    assert!(search.results.iter().any(|hit| hit.id == record_id));

    let page = send(
        &app,
        "GET",
        "/search?q=web%20search%20feedback%20link%20record&lang=en-US",
        Some(&cookie(&bob_session)),
        None,
        None,
    )
    .await;
    let html = body_text(page).await;
    assert!(html.contains("?sid="), "{html}");
    assert!(html.contains("/feedback?kind=search_miss"), "{html}");

    let empty = send(
        &app,
        "GET",
        "/search?q=zzzz-no-such-record&lang=en-US",
        Some(&cookie(&bob_session)),
        None,
        None,
    )
    .await;
    let html = body_text(empty).await;
    assert!(html.contains("/feedback?kind=search_miss"), "{html}");

    let record = send(
        &app,
        "GET",
        &format!("/r/{record_id}?sid={sid}"),
        Some(&cookie(&bob_session)),
        None,
        None,
    )
    .await;
    assert_eq!(record.status(), StatusCode::OK);
    let get_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_events WHERE kind = 'get' AND source = 'web' \
         AND search_id = $1 AND record_id = $2 AND user_id = $3",
    )
    .bind(&sid)
    .bind(&record_id)
    .bind(&bob.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(get_events, 1);

    let body = form_body(&[
        ("lang", "en-US"),
        ("verdict", "confirm"),
        ("note", "works here"),
        ("search_id", sid.as_str()),
    ]);
    let attested = send(
        &app,
        "POST",
        &format!("/r/{record_id}/attest"),
        Some(&cookie(&bob_session)),
        Some(&bob_session.csrf_token),
        Some(body),
    )
    .await;
    assert!(attested.status().is_redirection());
    let confirm_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_events WHERE kind = 'confirm' AND source = 'web' \
         AND search_id = $1 AND record_id = $2 AND user_id = $3",
    )
    .bind(&sid)
    .bind(&record_id)
    .bind(&bob.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(confirm_events, 1);
}

#[sqlx::test(migrations = false)]
async fn admin_feedback_resolution_mails_once_and_pages_are_admin_only(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut ctx = ctx(pool);
    let (admin, admin_session) = user(&ctx, "m5-admin").await;
    let (alice, _alice_session) = user(&ctx, "m5-submitter").await;
    let (bob, _bob_session) = user(&ctx, "m5-noemail").await;
    let capture = Arc::new(CaptureMailer::default());
    ctx = ctx
        .with_config(AppConfig {
            admin_user_ids: [admin.id.clone()].into_iter().collect(),
            ..AppConfig::for_tests()
        })
        .with_mailer(capture.clone());
    sqlx::query("UPDATE users SET email = NULL WHERE id = $1")
        .bind(&bob.id)
        .execute(&ctx.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET locale = 'en-US' WHERE id = $1")
        .bind(&alice.id)
        .execute(&ctx.pool)
        .await
        .unwrap();
    let app = ma3_web::router(ctx.clone());

    let submitted = feedback::submit(
        &ctx,
        &actor(&ctx, &alice),
        FeedbackInput {
            source: FeedbackSource::Web,
            kind: FeedbackKind::Bug,
            message: "A verified submitter bug".to_owned(),
            query: None,
            expected: None,
            search_id: Some("srch_valid1".to_owned()),
            context: json!({"path": "/feedback"}),
        },
    )
    .await
    .unwrap();
    let without_email = feedback::submit(
        &ctx,
        &actor(&ctx, &bob),
        FeedbackInput {
            source: FeedbackSource::Web,
            kind: FeedbackKind::Other,
            message: "A submitter without an e-mail".to_owned(),
            query: None,
            expected: None,
            search_id: None,
            context: json!({"path": "/feedback"}),
        },
    )
    .await
    .unwrap();

    let forbidden = send(
        &app,
        "GET",
        "/admin/feedback",
        Some(&cookie(&_alice_session)),
        None,
        None,
    )
    .await;
    assert_eq!(forbidden.status(), StatusCode::NOT_FOUND);
    let insights_forbidden = send(
        &app,
        "GET",
        "/admin/insights",
        Some(&cookie(&_alice_session)),
        None,
        None,
    )
    .await;
    assert_eq!(insights_forbidden.status(), StatusCode::NOT_FOUND);
    let allowed = send(
        &app,
        "GET",
        "/admin/feedback",
        Some(&cookie(&admin_session)),
        None,
        None,
    )
    .await;
    assert_eq!(allowed.status(), StatusCode::OK);
    let insights = send(
        &app,
        "GET",
        "/admin/insights",
        Some(&cookie(&admin_session)),
        None,
        None,
    )
    .await;
    assert_eq!(insights.status(), StatusCode::OK);

    let body = form_body(&[
        ("lang", "en-US"),
        ("status", "done"),
        ("admin_note", "Fixed in the next release."),
    ]);
    let updated = send(
        &app,
        "POST",
        &format!("/admin/feedback/{}", submitted.feedback_id),
        Some(&cookie(&admin_session)),
        Some(&admin_session.csrf_token),
        Some(body.clone()),
    )
    .await;
    assert!(updated.status().is_redirection());

    let job = sqlx::query_as::<_, ma3_store::repo::jobs::Job>(
        "SELECT * FROM jobs WHERE kind = 'notify_feedback' AND payload->>'feedback_id' = $1",
    )
    .bind(&submitted.feedback_id)
    .fetch_one(&ctx.pool)
    .await
    .unwrap();
    ma3_app::mail::notify_feedback(&ctx, &job).await.unwrap();
    {
        let sent = capture.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to, vec!["m5-submitter@example.com".to_owned()]);
        assert!(sent[0].subject.contains("handled"), "{}", sent[0].subject);
        assert!(sent[0].text.contains("Fixed in the next release."));
    }

    let again = send(
        &app,
        "POST",
        &format!("/admin/feedback/{}", submitted.feedback_id),
        Some(&cookie(&admin_session)),
        Some(&admin_session.csrf_token),
        Some(body),
    )
    .await;
    assert!(again.status().is_redirection());
    let jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'notify_feedback' AND payload->>'feedback_id' = $1",
    )
    .bind(&submitted.feedback_id)
    .fetch_one(&ctx.pool)
    .await
    .unwrap();
    assert_eq!(jobs, 1);

    let no_email_body = form_body(&[("lang", "en-US"), ("status", "done"), ("admin_note", "")]);
    let no_email = send(
        &app,
        "POST",
        &format!("/admin/feedback/{}", without_email.feedback_id),
        Some(&cookie(&admin_session)),
        Some(&admin_session.csrf_token),
        Some(no_email_body),
    )
    .await;
    assert!(no_email.status().is_redirection());
    let no_email_jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'notify_feedback' AND payload->>'feedback_id' = $1",
    )
    .bind(&without_email.feedback_id)
    .fetch_one(&ctx.pool)
    .await
    .unwrap();
    assert_eq!(no_email_jobs, 0);
}
