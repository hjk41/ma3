use std::collections::HashSet;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::{TimeZone, Utc};
use ma3_app::account;
use ma3_app::actor::{Credential, RequestActor};
use ma3_app::admin;
use ma3_app::context::{AppConfig, AppCtx};
use ma3_app::knowledge::{self, AttestParams, AttestVerdict, WriteParams, WriteScope};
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
            target: None,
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
