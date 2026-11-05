use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use chrono::{TimeZone, Utc};
use ma3_app::account;
use ma3_app::actor::{Credential, RequestActor};
use ma3_app::context::{AppConfig, AppCtx, Mode};
use ma3_app::knowledge::{ManageAction, ManageParams, WriteParams, get, manage};
use ma3_app::ports::{ExternalIdentity, FixedClock};
use ma3_store::repo::{oauth, users::UserRow};
use serde_json::json;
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

async fn write_record(ctx: &AppCtx, who: &RequestActor, scope: &str, title: &str) -> String {
    let params: WriteParams = serde_json::from_value(json!({
        "title": title,
        "summary": "A reusable, verified conclusion with enough detail for the tests.",
        "outcome": "resolved",
        "scope": scope,
        "confirm_new": true
    }))
    .unwrap();
    ma3_app::knowledge::write(ctx, who, params)
        .await
        .unwrap()
        .id
        .unwrap()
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

async fn text(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[sqlx::test(migrations = false)]
async fn pages_render_in_both_locales(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, session) = user_and_session(&ctx, "pages-locale").await;
    let record_id = write_record(&ctx, &actor(&ctx, &user), "private", "Locale record").await;
    let app = ma3_web::router(ctx.clone());
    let cookie = cookie(&session);

    for (lang, marker) in [("en-US", "Connect your agent"), ("zh-CN", "连接你的 agent")] {
        for path in ["/home", "/connect", "/settings/keys"] {
            let response = send(
                &app,
                "GET",
                &format!("{path}?lang={lang}"),
                Some(&cookie),
                None,
                None,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK, "{path} {lang}");
            if path == "/connect" {
                let body = text(response).await;
                assert!(body.contains(marker), "{path} {lang}: missing {marker}");
            }
        }
        let response = send(
            &app,
            "GET",
            &format!("/r/{record_id}?lang={lang}"),
            Some(&cookie),
            None,
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "record {lang}");
        let body = text(response).await;
        assert!(body.contains("Locale record"));
        assert!(
            body.contains(if lang == "en-US" {
                "Attestations"
            } else {
                "确认与反驳"
            }),
            "record translations missing for {lang}"
        );
    }
}

#[sqlx::test(migrations = false)]
async fn csp_header_and_anonymous_record_redirect(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, _session) = user_and_session(&ctx, "csp").await;
    let record_id = write_record(&ctx, &actor(&ctx, &user), "private", "CSP record").await;
    let app = ma3_web::router(ctx.clone());

    let landing = send(&app, "GET", "/", None, None, None).await;
    assert_eq!(landing.status(), StatusCode::OK);
    assert!(
        landing
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("default-src 'self'")
    );

    let skill = send(&app, "GET", "/connect/skill.md", None, None, None).await;
    assert_eq!(skill.status(), StatusCode::OK);
    assert!(text(skill).await.contains("ma3"));

    let anonymous = send(&app, "GET", &format!("/r/{record_id}"), None, None, None).await;
    assert_eq!(anonymous.status(), StatusCode::SEE_OTHER);
    assert!(
        anonymous
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("/auth/login?next=")
    );
}

#[sqlx::test(migrations = false)]
async fn selfhost_login_page_is_templated(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut config = AppConfig::for_tests();
    config.mode = Mode::SelfHost;
    let ctx = fixed_ctx(pool).with_config(config);
    let app = ma3_web::router(ctx);

    let response = send(&app, "GET", "/auth/login?lang=en-US", None, None, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = text(response).await;
    assert!(body.contains("Sign in"));
    assert!(body.contains("name=\"username\""));
    assert!(body.contains("name=\"password\""));
}

#[sqlx::test(migrations = false)]
async fn handle_page_renders_and_saves(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (_user, session) = user_and_session(&ctx, "handle-page").await;
    let app = ma3_web::router(ctx.clone());
    let cookie = cookie(&session);

    let response = send(
        &app,
        "GET",
        "/settings/handle?lang=en-US",
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = text(response).await;
    assert!(body.contains("Choose a handle"));
    assert!(body.contains("name=\"_csrf\""));

    let body = form_body(&[
        ("_csrf", &session.csrf_token),
        ("handle", "chosen-handle"),
        ("next", "/"),
    ]);
    let response = send(
        &app,
        "POST",
        "/settings/handle",
        Some(&cookie),
        None,
        Some(body),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        account::users::current_handle(&ctx, &_user.id)
            .await
            .unwrap(),
        "chosen-handle"
    );
}

#[sqlx::test(migrations = false)]
async fn keys_create_list_reveal_delete_and_revoke(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, session) = user_and_session(&ctx, "keys-page").await;
    let app = ma3_web::router(ctx.clone());
    let cookie = cookie(&session);
    let csrf = session.csrf_token.as_str();

    let readable = ma3_app::spaces::readable_spaces(&ctx, &actor(&ctx, &user))
        .await
        .unwrap();
    let mut pairs = vec![
        ("_csrf", csrf),
        ("name", "CI runner"),
        ("read_only", "1"),
        ("expiry", "2027-01-31"),
    ];
    for space in &readable {
        pairs.push(("space_ids", space.ctx.id.as_str()));
    }
    let body = form_body(&pairs);
    let response = send(
        &app,
        "POST",
        "/settings/keys?lang=en-US",
        Some(&cookie),
        None,
        Some(body),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = text(response).await;
    assert!(html.contains("CI runner"));
    assert!(
        html.contains("ma3k_"),
        "created key plaintext should be shown"
    );
    assert!(html.contains("Read-only"));

    let keys = account::list_keys(&ctx, &user.id).await.unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].name, "CI runner");
    assert!(keys[0].read_only);
    assert_eq!(
        keys[0].space_ids.as_ref().map(Vec::len),
        Some(readable.len()),
        "selected spaces should be stored"
    );
    let key_id = keys[0].id.clone();

    let revealed = send(
        &app,
        "POST",
        &format!("/settings/keys/{key_id}/reveal?lang=en-US"),
        Some(&cookie),
        Some(csrf),
        None,
    )
    .await;
    assert_eq!(revealed.status(), StatusCode::OK);
    let reveal_html = text(revealed).await;
    assert!(reveal_html.contains("ma3k_"));

    let keys = account::list_keys(&ctx, &user.id).await.unwrap();
    assert!(keys[0].last_revealed_at.is_some());

    let grant = oauth::insert_grant(
        &ctx.pool,
        "grant_test_page",
        &user.id,
        "https://client.example/meta.json",
        Some("Example Client"),
        "ma3",
        None,
        ctx.clock.now(),
    )
    .await
    .unwrap();
    let response = send(
        &app,
        "POST",
        &format!("/settings/grants/{}/revoke", grant.id),
        Some(&cookie),
        Some(csrf),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let after = oauth::find_grant(&ctx.pool, &grant.id)
        .await
        .unwrap()
        .unwrap();
    assert!(after.revoked_at.is_some());

    let body = form_body(&[("_csrf", csrf)]);
    let response = send(
        &app,
        "POST",
        &format!("/settings/keys/{key_id}/edit"),
        Some(&cookie),
        None,
        Some(body),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let keys = account::list_keys(&ctx, &user.id).await.unwrap();
    assert!(!keys[0].read_only, "edit should clear read-only");

    let response = send(
        &app,
        "POST",
        &format!("/settings/keys/{key_id}/delete"),
        Some(&cookie),
        Some(csrf),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(account::list_keys(&ctx, &user.id).await.unwrap().is_empty());
}

#[sqlx::test(migrations = false)]
async fn record_page_permissions_and_actions(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (author, author_session) = user_and_session(&ctx, "record-author").await;
    let (viewer, viewer_session) = user_and_session(&ctx, "record-viewer").await;
    let author_actor = actor(&ctx, &author);
    let viewer_actor = actor(&ctx, &viewer);

    let pending_id = write_record(&ctx, &author_actor, "commons", "Pending record").await;
    let app = ma3_web::router(ctx.clone());

    let author_page = send(
        &app,
        "GET",
        &format!("/r/{pending_id}?lang=en-US"),
        Some(&cookie(&author_session)),
        None,
        None,
    )
    .await;
    assert_eq!(author_page.status(), StatusCode::OK);
    let html = text(author_page).await;
    assert!(html.contains("Pending record"));
    assert!(html.contains("buffer period"));
    assert!(html.contains("Publish now"));
    assert!(html.contains("Author actions"));

    let viewer_pending = send(
        &app,
        "GET",
        &format!("/r/{pending_id}"),
        Some(&cookie(&viewer_session)),
        None,
        None,
    )
    .await;
    assert_eq!(viewer_pending.status(), StatusCode::NOT_FOUND);

    let publish = send(
        &app,
        "POST",
        &format!("/r/{pending_id}/publish"),
        Some(&cookie(&author_session)),
        Some(&author_session.csrf_token),
        None,
    )
    .await;
    assert_eq!(publish.status(), StatusCode::SEE_OTHER);
    let published = get(&ctx, &viewer_actor, &pending_id).await.unwrap();
    assert_eq!(published.status, ma3_core::model::RecordStatus::Published);

    let viewer_page = send(
        &app,
        "GET",
        &format!("/r/{pending_id}?lang=en-US"),
        Some(&cookie(&viewer_session)),
        None,
        None,
    )
    .await;
    assert_eq!(viewer_page.status(), StatusCode::OK);
    let html = text(viewer_page).await;
    assert!(html.contains("Published record"));
    assert!(html.contains("Your actions"));
    assert!(html.contains("Confirm"));
    assert!(html.contains("Report"));
    assert!(!html.contains("Author actions"));

    let body = form_body(&[("verdict", "confirm"), ("note", "works for me")]);
    let attest = send(
        &app,
        "POST",
        &format!("/r/{pending_id}/attest"),
        Some(&cookie(&viewer_session)),
        Some(&viewer_session.csrf_token),
        Some(body),
    )
    .await;
    assert_eq!(attest.status(), StatusCode::SEE_OTHER);
    let after = get(&ctx, &author_actor, &pending_id).await.unwrap();
    assert_eq!(after.attestations.confirm, 1);

    let flag_body = form_body(&[("reason", "spam"), ("note", "looks wrong")]);
    let flag = send(
        &app,
        "POST",
        &format!("/r/{pending_id}/flag"),
        Some(&cookie(&viewer_session)),
        Some(&viewer_session.csrf_token),
        Some(flag_body),
    )
    .await;
    assert_eq!(flag.status(), StatusCode::SEE_OTHER);

    let no_csrf = send(
        &app,
        "POST",
        &format!("/r/{pending_id}/attest"),
        Some(&cookie(&viewer_session)),
        None,
        Some(form_body(&[("verdict", "confirm")])),
    )
    .await;
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

    let private_id = write_record(&ctx, &author_actor, "private", "Share me").await;
    let share = send(
        &app,
        "POST",
        &format!("/r/{private_id}/share"),
        Some(&cookie(&author_session)),
        Some(&author_session.csrf_token),
        None,
    )
    .await;
    assert_eq!(share.status(), StatusCode::SEE_OTHER);
    let location = share
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(location.starts_with("/r/vk_"));
    let shared_id = location.trim_start_matches("/r/").to_owned();
    let shared = get(&ctx, &author_actor, &shared_id).await.unwrap();
    assert_eq!(shared.status, ma3_core::model::RecordStatus::Pending);

    let delete = send(
        &app,
        "POST",
        &format!("/r/{private_id}/delete"),
        Some(&cookie(&author_session)),
        Some(&author_session.csrf_token),
        None,
    )
    .await;
    assert_eq!(delete.status(), StatusCode::SEE_OTHER);
    assert!(get(&ctx, &author_actor, &private_id).await.is_err());

    let params = ManageParams {
        record_id: pending_id.clone(),
        action: ManageAction::Delete,
        fields: None,
    };
    let _ = manage(&ctx, &author_actor, params).await;
}

#[sqlx::test(migrations = false)]
async fn i18n_catalog_parity(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    use ma3_web::pages::i18n::{I18n, Locale};
    let zh = I18n::load(Locale::ZhCn);
    let en = I18n::load(Locale::EnUs);
    let mut zh_keys: Vec<&str> = zh.keys().collect();
    let mut en_keys: Vec<&str> = en.keys().collect();
    zh_keys.sort_unstable();
    en_keys.sort_unstable();
    assert_eq!(zh_keys, en_keys);
}

#[sqlx::test(migrations = false)]
async fn profile_page_shows_notice_once_and_saves_default(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, session) = user_and_session(&ctx, "profile-page").await;
    sqlx::query(
        "INSERT INTO orgs (id, slug, name, created_by, trial_ends_at) \
         VALUES ('org_houdu', 'houdu', 'Houdu', $1, $2)",
    )
    .bind(&user.id)
    .bind(ctx.clock.now() + chrono::Duration::days(14))
    .execute(&ctx.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO org_members (org_id, user_id, role) VALUES ('org_houdu', $1, 'owner')",
    )
    .bind(&user.id)
    .execute(&ctx.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO spaces (id, kind, owner_org_id) VALUES ('sp_houdu', 'org', 'org_houdu')",
    )
    .execute(&ctx.pool)
    .await
    .unwrap();
    account::on_joined_org(&ctx, &user.id, "sp_houdu")
        .await
        .unwrap();

    let app = ma3_web::router(ctx.clone());
    let cookie = cookie(&session);
    let response = send(
        &app,
        "GET",
        "/settings/profile?lang=en-US",
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = text(response).await;
    assert!(body.contains("Default writes now go to Houdu"), "{body}");
    assert!(body.contains("name=\"default_space\""));
    assert!(body.contains("value=\"sp_houdu\" selected"));

    let personal: String =
        sqlx::query_scalar("SELECT id FROM spaces WHERE kind = 'personal' AND owner_user_id = $1")
            .bind(&user.id)
            .fetch_one(&ctx.pool)
            .await
            .unwrap();
    let form = form_body(&[("_csrf", &session.csrf_token), ("default_space", &personal)]);
    let response = send(
        &app,
        "POST",
        "/settings/profile",
        Some(&cookie),
        None,
        Some(form),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        account::default_space_id(&ctx, &user.id)
            .await
            .unwrap()
            .as_deref(),
        Some(personal.as_str())
    );

    let response = send(
        &app,
        "GET",
        "/settings/profile?lang=en-US",
        Some(&cookie),
        None,
        None,
    )
    .await;
    let body = text(response).await;
    assert!(
        !body.contains("Default writes now go to Houdu"),
        "notice must only show once: {body}"
    );
}
