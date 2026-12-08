use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::{TimeZone, Utc};
use ma3_app::account;
use ma3_app::context::AppCtx;
use ma3_app::ports::{ExternalIdentity, FixedClock};
use ma3_store::repo::users::UserRow;
use sqlx::PgPool;
use tower::ServiceExt;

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

async fn make_org(ctx: &AppCtx, owner: &UserRow, member: &UserRow, slug: &str) -> String {
    let org_id = format!("org_{slug}");
    sqlx::query(
        "INSERT INTO orgs (id, slug, name, created_by, trial_ends_at) \
         VALUES ($1,$2,$3,$4, now() + interval '14 days')",
    )
    .bind(&org_id)
    .bind(slug)
    .bind(format!("Org {slug}"))
    .bind(&owner.id)
    .execute(&ctx.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ($1,$2,'owner')")
        .bind(&org_id)
        .bind(&owner.id)
        .execute(&ctx.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ($1,$2,'member')")
        .bind(&org_id)
        .bind(&member.id)
        .execute(&ctx.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO spaces (id, kind, owner_org_id) VALUES ($1,'org',$2)")
        .bind(format!("sp_org_{slug}"))
        .bind(&org_id)
        .execute(&ctx.pool)
        .await
        .unwrap();
    org_id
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

fn csp(response: &axum::response::Response) -> String {
    response
        .headers()
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

#[sqlx::test(migrations = false)]
async fn billing_page_is_owner_only_and_has_a_paddle_csp(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = ctx(pool);
    let (owner, owner_session) = user(&ctx, "billing-owner").await;
    let (member, member_session) = user(&ctx, "billing-member").await;
    make_org(&ctx, &owner, &member, "billing").await;
    let app = ma3_web::router(ctx.clone());

    let owner_cookie = format!("ma3_session={}", owner_session.session_id);
    let response = get(
        &app,
        "/orgs/billing/billing?lang=en-US",
        Some(&owner_cookie),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let header = csp(&response);
    assert!(header.contains("cdn.paddle.com"), "{header}");
    assert!(
        header.contains("frame-src https://*.paddle.com"),
        "{header}"
    );
    // Paddle.js shows its overlay with inline styles.
    assert!(
        header.contains("style-src 'self' 'unsafe-inline'"),
        "{header}"
    );

    let member_cookie = format!("ma3_session={}", member_session.session_id);
    let response = get(
        &app,
        "/orgs/billing/billing?lang=en-US",
        Some(&member_cookie),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = get(&app, "/home?lang=en-US", Some(&owner_cookie)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let header = csp(&response);
    assert!(
        !header.contains("paddle"),
        "other pages stay strict: {header}"
    );

    let response = get(&app, "/orgs/billing/billing", None).await;
    assert!(response.status().is_redirection());
}

#[sqlx::test(migrations = false)]
async fn default_payment_link_page_is_public_and_may_load_paddle(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3_web::router(ctx(pool));

    // Paddle appends ?_ptxn=… to the default payment link; anonymous buyers land here.
    let response = get(&app, "/pay?_ptxn=txn_01test&lang=en-US", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let header = csp(&response);
    assert!(header.contains("cdn.paddle.com"), "{header}");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    // No payment provider in tests: the page explains instead of loading Paddle.js.
    assert!(html.contains("paddle-pay"), "{html}");
    assert!(
        !html.contains("cdn.paddle.com/paddle/v2/paddle.js"),
        "{html}"
    );
}
