use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use chrono::{TimeZone, Utc};
use ma3_app::adapters::{LogMailer, ResendMailer};
use ma3_app::context::{AppConfig, AppCtx};
use ma3_app::mail::{self, MailContext, MailLocale};
use ma3_app::ports::{Email, FixedClock, MailError, Mailer, PortResult};
use ma3_core::model::OrgState;
use ma3_store::repo::jobs::Job;
use serde_json::{Value, json};
use sqlx::PgPool;

#[derive(Clone, Default)]
struct FakeState {
    requests: Arc<Mutex<Vec<Value>>>,
    status: Option<StatusCode>,
}

async fn fake_resend(State(state): State<FakeState>, body: Bytes) -> StatusCode {
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    state.requests.lock().unwrap().push(parsed);
    state.status.unwrap_or(StatusCode::OK)
}

async fn start_fake(status: Option<StatusCode>) -> (String, FakeState) {
    let state = FakeState {
        requests: Arc::default(),
        status,
    };
    let app = Router::new()
        .route("/emails", post(fake_resend))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), state)
}

fn sample_email() -> Email {
    Email {
        to: vec!["owner@example.com".to_owned()],
        subject: "Trial ends soon".to_owned(),
        text: "Body with TOKEN-SECRET".to_owned(),
        html: Some("<p>Body with TOKEN-SECRET</p>".to_owned()),
    }
}

#[tokio::test]
async fn resend_success_posts_the_expected_json() {
    let (base, state) = start_fake(None).await;
    let mailer = ResendMailer::new("re_test", "ma3 <noreply@ma3.io>", Some(base)).unwrap();
    mailer.send(sample_email()).await.unwrap();

    let requests = state.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["from"], "ma3 <noreply@ma3.io>");
    assert_eq!(requests[0]["to"][0], "owner@example.com");
    assert_eq!(requests[0]["subject"], "Trial ends soon");
    assert_eq!(requests[0]["text"], "Body with TOKEN-SECRET");
}

#[tokio::test]
async fn resend_429_is_retryable() {
    let (base, _state) = start_fake(Some(StatusCode::TOO_MANY_REQUESTS)).await;
    let mailer = ResendMailer::new("re_test", "ma3 <noreply@ma3.io>", Some(base)).unwrap();
    let error = mailer.send(sample_email()).await.unwrap_err();
    let error = error.downcast_ref::<MailError>().expect("mail error");
    assert!(error.retryable(), "{error:?}");
}

#[tokio::test]
async fn resend_4xx_is_permanent() {
    let (base, _state) = start_fake(Some(StatusCode::BAD_REQUEST)).await;
    let mailer = ResendMailer::new("re_test", "ma3 <noreply@ma3.io>", Some(base)).unwrap();
    let error = mailer.send(sample_email()).await.unwrap_err();
    let error = error.downcast_ref::<MailError>().expect("mail error");
    assert!(!error.retryable(), "{error:?}");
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

#[tokio::test]
async fn log_mailer_logs_metadata_but_never_the_body() {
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
    LogMailer::new().send(sample_email()).await.unwrap();
    drop(guard);

    let output = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
    assert!(output.contains("Trial ends soon"), "{output}");
    assert!(output.contains("owner@example.com"), "{output}");
    assert!(!output.contains("TOKEN-SECRET"), "{output}");
}

fn fixed_ctx(pool: PgPool) -> AppCtx {
    AppCtx::with_clock(
        pool,
        Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 11, 4, 12, 0, 0).unwrap(),
        )),
    )
}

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

async fn seed_org(pool: &PgPool, ctx: &AppCtx) -> String {
    ma3_store::migrate(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO users (id, public_id, display_name, email, locale) \
         VALUES ('user:owner','u_owner000000','Owner','owner@example.com','zh-CN')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO orgs (id, slug, name, created_by, trial_ends_at) \
         VALUES ('org_demo','demo','Demo Team','user:owner', $1)",
    )
    .bind(ctx.clock.now() + chrono::Duration::days(2))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO org_members (org_id, user_id, role) VALUES ('org_demo','user:owner','owner')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO spaces (id, kind, owner_org_id) VALUES ('sp_demo','org','org_demo')")
        .execute(pool)
        .await
        .unwrap();
    "org_demo".to_owned()
}

fn notify_job(org_id: &str) -> Job {
    Job {
        id: 1,
        kind: "notify".to_owned(),
        dedupe_key: None,
        payload: json!({"org_id": org_id, "template": "trial_ending_3d", "date": "2026-11-06"}),
        run_at: Utc.with_ymd_and_hms(2026, 11, 4, 12, 0, 0).unwrap(),
        attempts: 0,
        max_attempts: 10,
        locked_by: None,
        locked_until: None,
        last_error: None,
        created_at: Utc.with_ymd_and_hms(2026, 11, 4, 12, 0, 0).unwrap(),
        done_at: None,
    }
}

#[sqlx::test(migrations = false)]
async fn notify_renders_owner_locale_and_skips_missing_emails(pool: PgPool) {
    let ctx = fixed_ctx(pool.clone());
    let org_id = seed_org(&pool, &ctx).await;
    sqlx::query(
        "INSERT INTO users (id, public_id, display_name, locale) \
         VALUES ('user:noemail','u_noemail0000','No Email','en-US')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO org_members (org_id, user_id, role) VALUES ($1,'user:noemail','owner')",
    )
    .bind(&org_id)
    .execute(&pool)
    .await
    .unwrap();

    let capture = Arc::new(CaptureMailer::default());
    let ctx = ctx.with_mailer(capture.clone());
    mail::notify(&ctx, &notify_job(&org_id)).await.unwrap();
    {
        let sent = capture.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to, vec!["owner@example.com".to_owned()]);
        assert!(
            sent[0].subject.contains("ma3 团队试用将在 3 天后结束"),
            "{}",
            sent[0].subject
        );
        assert!(sent[0].text.contains("Demo Team"), "{}", sent[0].text);
        assert!(
            sent[0].text.contains("/orgs/demo/billing"),
            "{}",
            sent[0].text
        );
    }

    sqlx::query("UPDATE users SET locale = 'en-US' WHERE id = 'user:owner'")
        .execute(&pool)
        .await
        .unwrap();
    capture.sent.lock().unwrap().clear();
    mail::notify(&ctx, &notify_job(&org_id)).await.unwrap();
    let sent = capture.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].subject.contains("ends in 3 days"),
        "{}",
        sent[0].subject
    );
}

#[sqlx::test(migrations = false)]
async fn trial_reminders_dedupe_and_read_only_notice(pool: PgPool) {
    let ctx = fixed_ctx(pool.clone());
    let org_id = seed_org(&pool, &ctx).await;

    ma3_app::billing::trial_reminders(&ctx).await.unwrap();
    ma3_app::billing::trial_reminders(&ctx).await.unwrap();
    let ending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'notify' \
         AND payload->>'template' = 'trial_ending_3d' AND payload->>'org_id' = $1",
    )
    .bind(&org_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ending, 1);

    sqlx::query("UPDATE orgs SET trial_ends_at = $1 WHERE id = $2")
        .bind(ctx.clock.now() - chrono::Duration::days(1))
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
    ma3_app::billing::trial_reminders(&ctx).await.unwrap();
    ma3_app::billing::trial_reminders(&ctx).await.unwrap();
    let ended: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'notify' \
         AND payload->>'template' = 'trial_ended' AND payload->>'org_id' = $1",
    )
    .bind(&org_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ended, 1);

    sqlx::query("UPDATE orgs SET trial_ends_at = $1 WHERE id = $2")
        .bind(ctx.clock.now() - chrono::Duration::days(120))
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
    ma3_app::billing::trial_reminders(&ctx).await.unwrap();
    ma3_app::billing::trial_reminders(&ctx).await.unwrap();
    let read_only: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'notify' \
         AND payload->>'template' = 'read_only_90d' AND payload->>'org_id' = $1",
    )
    .bind(&org_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(read_only, 1);
}

#[test]
fn prints_one_email_per_locale_for_the_report() {
    let context = MailContext::new(
        "https://ma3.example",
        "Demo Team",
        "demo",
        OrgState::Trialing,
        "2026-11-07",
        None,
    );
    for locale in [MailLocale::ZhCn, MailLocale::EnUs] {
        let rendered = mail::render("trial_ending_3d", locale, &context).expect("template");
        println!(
            "=== {:?} ===\nSubject: {}\n{}",
            locale, rendered.subject, rendered.text
        );
    }
}

fn _assert_config_defaults() {
    let config = AppConfig::for_tests();
    let _ = config;
}
