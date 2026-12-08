use std::collections::HashSet;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use chrono::{TimeZone, Utc};
use ma3_app::account;
use ma3_app::actor::{Credential, RequestActor};
use ma3_app::context::{AppConfig, AppCtx};
use ma3_app::knowledge::{self, ManageAction, ManageParams, WriteParams, WriteScope};
use ma3_app::org;
use ma3_app::ports::{ExternalIdentity, FixedClock};
use ma3_app::usage;
use ma3_core::model::{OrgRole, Outcome};
use ma3_store::repo::search_logs;
use ma3_store::repo::users::UserRow;
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8000";

fn ctx(pool: PgPool) -> AppCtx {
    AppCtx::with_clock(
        pool,
        Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 11, 4, 12, 0, 0).unwrap(),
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

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn write_personal(ctx: &AppCtx, who: &RequestActor, title: &str) -> String {
    knowledge::write(
        ctx,
        who,
        WriteParams {
            space: None,
            scope: WriteScope::Private,
            ..write_params(title)
        },
    )
    .await
    .unwrap()
    .id
    .unwrap()
}

fn write_params(title: &str) -> WriteParams {
    WriteParams {
        title: title.to_owned(),
        summary: "A reusable, verified conclusion with enough detail for the tests.".to_owned(),
        outcome: Outcome::Resolved,
        scope: WriteScope::Private,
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

#[sqlx::test(migrations = false)]
async fn export_routes_are_scoped_and_commons_has_none(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = ctx(pool);
    let (owner, owner_session) = user(&ctx, "export-owner").await;
    let (member, member_session) = user(&ctx, "export-member").await;
    let app = ma3_web::router(ctx.clone());

    let personal = write_personal(&ctx, &actor(&ctx, &owner), "Personal export record").await;
    let commons = knowledge::write(
        &ctx,
        &actor(&ctx, &owner),
        WriteParams {
            scope: WriteScope::Commons,
            ..write_params("Commons export record")
        },
    )
    .await
    .unwrap()
    .id
    .unwrap();
    knowledge::manage(
        &ctx,
        &actor(&ctx, &owner),
        ManageParams {
            id: commons.clone(),
            action: ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();

    let response = send(
        &app,
        "GET",
        "/me/export",
        Some(&cookie(&owner_session)),
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let disposition = response
        .headers()
        .get("content-disposition")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        disposition.contains("ma3-export-personal-"),
        "{disposition}"
    );
    let body = json_body(response).await;
    assert_eq!(body["space"]["kind"], "personal");
    let ids: Vec<&str> = body["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&personal.as_str()));
    assert!(!ids.contains(&commons.as_str()));
    assert!(!body.to_string().contains("Commons export record"));

    let commons_route = send(&app, "GET", "/commons/export", None, None, None).await;
    assert_eq!(commons_route.status(), StatusCode::NOT_FOUND);

    let created = org::create_org(&ctx, &actor(&ctx, &owner), "Export Team", "export-team")
        .await
        .unwrap();
    let invite = org::create_invite(
        &ctx,
        &actor(&ctx, &owner),
        "export-team",
        OrgRole::Member,
        1,
        None,
    )
    .await
    .unwrap();
    org::accept_invite(&ctx, &actor(&ctx, &member), &invite.token)
        .await
        .unwrap();
    let _ = created;

    let member_response = send(
        &app,
        "GET",
        "/orgs/export-team/export",
        Some(&cookie(&member_session)),
        None,
        None,
    )
    .await;
    assert_eq!(member_response.status(), StatusCode::NOT_FOUND);

    let owner_response = send(
        &app,
        "GET",
        "/orgs/export-team/export",
        Some(&cookie(&owner_session)),
        None,
        None,
    )
    .await;
    assert_eq!(owner_response.status(), StatusCode::OK);
    let body = json_body(owner_response).await;
    assert_eq!(body["space"]["kind"], "org");
    assert_eq!(body["space"]["slug"], "export-team");

    let anonymous = send(&app, "GET", "/me/export", None, None, None).await;
    assert!(anonymous.status().is_redirection());
}

#[sqlx::test(migrations = false)]
async fn dashboard_card_renders_rollup_numbers(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = ctx(pool);
    let (owner, owner_session) = user(&ctx, "dash-owner").await;
    let (member, member_session) = user(&ctx, "dash-member").await;
    let owner_actor = actor(&ctx, &owner);
    let member_actor = actor(&ctx, &member);
    org::create_org(&ctx, &owner_actor, "Dash Team", "dash-team")
        .await
        .unwrap();
    let invite = org::create_invite(&ctx, &owner_actor, "dash-team", OrgRole::Member, 1, None)
        .await
        .unwrap();
    org::accept_invite(&ctx, &member_actor, &invite.token)
        .await
        .unwrap();
    let record = knowledge::write(
        &ctx,
        &member_actor,
        WriteParams {
            space: Some("dash-team".to_owned()),
            ..write_params("Dashboard reused record")
        },
    )
    .await
    .unwrap()
    .id
    .unwrap();

    let now = ctx.clock.now();
    search_logs::insert(
        &ctx.pool,
        &member.id,
        Some("session:test"),
        "dashboard query",
        "private",
        std::slice::from_ref(&record),
        5,
        now,
    )
    .await
    .unwrap();
    usage::rollup_day(&ctx, now.date_naive()).await.unwrap();

    let app = ma3_web::router(ctx.clone());
    let response = send(
        &app,
        "GET",
        "/orgs/dash-team?lang=en-US",
        Some(&cookie(&member_session)),
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8_lossy(&bytes);
    assert!(html.contains("Team value dashboard"), "{html}");
    assert!(html.contains("Searches"), "{html}");
    assert!(html.contains("Dashboard reused record"), "{html}");
    assert!(!html.contains("No team activity yet"), "{html}");

    let _ = owner_session;
}

#[sqlx::test(migrations = false)]
async fn admin_pages_are_404_for_non_admins_and_write_manual_billing(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut ctx = ctx(pool);
    ctx = ctx.with_config(AppConfig {
        admin_user_ids: HashSet::from(["user:oidc:site-admin".to_owned()]),
        ..AppConfig::for_tests()
    });
    let (owner, owner_session) = user(&ctx, "site-owner").await;
    let (admin, admin_session) = user(&ctx, "site-admin").await;
    org::create_org(
        &ctx,
        &actor(&ctx, &owner),
        "Admin Page Org",
        "admin-page-org",
    )
    .await
    .unwrap();
    let app = ma3_web::router(ctx.clone());

    let denied = send(
        &app,
        "GET",
        "/admin/orgs",
        Some(&cookie(&owner_session)),
        None,
        None,
    )
    .await;
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);

    let allowed = send(
        &app,
        "GET",
        "/admin/orgs?lang=en-US",
        Some(&cookie(&admin_session)),
        None,
        None,
    )
    .await;
    assert_eq!(allowed.status(), StatusCode::OK);
    let bytes = to_bytes(allowed.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8_lossy(&bytes);
    assert!(html.contains("Admin Page Org"), "{html}");

    let detail = send(
        &app,
        "GET",
        "/admin/orgs/admin-page-org?lang=en-US",
        Some(&cookie(&admin_session)),
        None,
        None,
    )
    .await;
    assert_eq!(detail.status(), StatusCode::OK);

    let csrf = account::sessions::load_session(&ctx, &admin_session.session_id)
        .await
        .unwrap()
        .unwrap()
        .csrf_token;
    let body = form_body(&[
        ("seats", "6"),
        ("period_end", "2027-11-04"),
        ("status", "active"),
        ("lang", "en-US"),
    ]);
    let saved = send(
        &app,
        "POST",
        "/admin/orgs/admin-page-org/billing",
        Some(&cookie(&admin_session)),
        Some(&csrf),
        Some(body),
    )
    .await;
    assert!(saved.status().is_redirection(), "{}", saved.status());

    let row: (String, i32, String) = sqlx::query_as(
        "SELECT s.plan, s.seats, s.billing_mode FROM subscriptions s \
         JOIN orgs o ON o.id = s.org_id WHERE o.slug = 'admin-page-org'",
    )
    .fetch_one(&ctx.pool)
    .await
    .unwrap();
    assert_eq!(row, ("enterprise".to_owned(), 6, "manual".to_owned()));

    let audit: i64 =
        sqlx::query_scalar("SELECT count(*) FROM admin_audit WHERE action = 'org.manual_billing'")
            .fetch_one(&ctx.pool)
            .await
            .unwrap();
    assert_eq!(audit, 1);
    let _ = admin;
}
