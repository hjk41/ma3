use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use chrono::{Duration, TimeZone, Utc};
use ma3_app::account;
use ma3_app::actor::{Credential, RequestActor};
use ma3_app::context::AppCtx;
use ma3_app::knowledge::{self, WriteParams, WriteScope};
use ma3_app::org;
use ma3_app::ports::{ExternalIdentity, FixedClock};
use ma3_core::model::{OrgRole, Outcome, RecordStatus};
use ma3_store::repo::{records, users::UserRow};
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

async fn setup_org(
    ctx: &AppCtx,
) -> (
    UserRow,
    account::CreatedSession,
    UserRow,
    account::CreatedSession,
    org::OrgView,
) {
    let (owner, owner_session) = user_and_session(ctx, "org-owner").await;
    let (member, member_session) = user_and_session(ctx, "org-member").await;
    let created = org::create_org(ctx, &actor(ctx, &owner), "Houdu", "houdu")
        .await
        .unwrap();
    let invite = org::create_invite(ctx, &actor(ctx, &owner), "houdu", OrgRole::Member, 1, None)
        .await
        .unwrap();
    org::accept_invite(ctx, &actor(ctx, &member), &invite.token)
        .await
        .unwrap();
    (owner, owner_session, member, member_session, created)
}

async fn write_org_record(ctx: &AppCtx, member: &UserRow, slug: &str, title: &str) -> String {
    knowledge::write(
        ctx,
        &actor(ctx, member),
        WriteParams {
            title: title.to_owned(),
            summary: "A reusable, verified conclusion with enough detail for the tests.".to_owned(),
            outcome: Outcome::Resolved,
            scope: WriteScope::Private,
            space: Some(slug.to_owned()),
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
    .unwrap()
}

#[sqlx::test(migrations = false)]
async fn org_page_access_matrix_and_navigation(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (owner, owner_session, member, member_session, _created) = setup_org(&ctx).await;
    let (outsider, outsider_session) = user_and_session(&ctx, "org-outsider").await;
    let _ = outsider;
    let app = ma3_web::router(ctx.clone());

    // Anonymous: login redirect.
    let anonymous = send(&app, "GET", "/orgs/houdu", None, None, None).await;
    assert_eq!(anonymous.status(), StatusCode::SEE_OTHER);

    // Owner and member may read; non-member gets 404.
    for session in [&owner_session, &member_session] {
        let response = send(
            &app,
            "GET",
            "/orgs/houdu?lang=en-US",
            Some(&cookie(session)),
            None,
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let outsider_page = send(
        &app,
        "GET",
        "/orgs/houdu",
        Some(&cookie(&outsider_session)),
        None,
        None,
    )
    .await;
    assert_eq!(outsider_page.status(), StatusCode::NOT_FOUND);

    let members = send(
        &app,
        "GET",
        "/orgs/houdu/members",
        Some(&cookie(&member_session)),
        None,
        None,
    )
    .await;
    assert_eq!(members.status(), StatusCode::OK);
    let members_body = text(members).await;
    for user in [&owner, &member] {
        assert!(
            members_body.contains(&user.display_name),
            "display name missing: {}",
            user.display_name
        );
        assert!(
            members_body.contains(&user.public_id),
            "public id missing: {}",
            user.public_id
        );
    }

    let flags_member = send(
        &app,
        "GET",
        "/orgs/houdu/flags",
        Some(&cookie(&member_session)),
        None,
        None,
    )
    .await;
    assert_eq!(flags_member.status(), StatusCode::FORBIDDEN);
    let flags_owner = send(
        &app,
        "GET",
        "/orgs/houdu/flags",
        Some(&cookie(&owner_session)),
        None,
        None,
    )
    .await;
    assert_eq!(flags_owner.status(), StatusCode::OK);

    let settings_member = send(
        &app,
        "GET",
        "/orgs/houdu/settings",
        Some(&cookie(&member_session)),
        None,
        None,
    )
    .await;
    assert_eq!(settings_member.status(), StatusCode::FORBIDDEN);
    let settings_owner = send(
        &app,
        "GET",
        "/orgs/houdu/settings?lang=en-US",
        Some(&cookie(&owner_session)),
        None,
        None,
    )
    .await;
    assert_eq!(settings_owner.status(), StatusCode::OK);

    // Navigation lists the user's org.
    let home = send(
        &app,
        "GET",
        "/home?lang=en-US",
        Some(&cookie(&owner_session)),
        None,
        None,
    )
    .await;
    let body = text(home).await;
    assert!(body.contains("Houdu"), "{body}");
    assert!(body.contains("/orgs/houdu"), "{body}");
}

#[sqlx::test(migrations = false)]
async fn create_org_page_requires_csrf_and_creates_org(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (_user, session) = user_and_session(&ctx, "org-creator").await;
    let app = ma3_web::router(ctx.clone());
    let cookie = cookie(&session);

    let page = send(
        &app,
        "GET",
        "/orgs/new?lang=en-US",
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_eq!(page.status(), StatusCode::OK);
    let body = text(page).await;
    assert!(body.contains("Create an organization"));
    assert!(body.contains("name=\"_csrf\""));

    let no_csrf = send(
        &app,
        "POST",
        "/orgs/new",
        Some(&cookie),
        None,
        Some(form_body(&[("name", "Team"), ("slug", "team")])),
    )
    .await;
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

    let created = send(
        &app,
        "POST",
        "/orgs/new",
        Some(&cookie),
        Some(&session.csrf_token),
        Some(form_body(&[("name", "My Team"), ("slug", "my-team")])),
    )
    .await;
    assert_eq!(created.status(), StatusCode::SEE_OTHER);
    assert_eq!(created.headers().get("location").unwrap(), "/orgs/my-team");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM orgs WHERE slug = 'my-team'")
        .fetch_one(&ctx.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);

    let reserved = send(
        &app,
        "POST",
        "/orgs/new",
        Some(&cookie),
        Some(&session.csrf_token),
        Some(form_body(&[("name", "Bad"), ("slug", "admin")])),
    )
    .await;
    assert_eq!(reserved.status(), StatusCode::OK, "form is re-rendered");
}

#[sqlx::test(migrations = false)]
async fn invite_page_requires_login_and_accepts(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (owner, _owner_session) = user_and_session(&ctx, "invite-owner").await;
    let (guest, guest_session) = user_and_session(&ctx, "invite-guest").await;
    org::create_org(&ctx, &actor(&ctx, &owner), "Houdu", "houdu")
        .await
        .unwrap();
    let invite = org::create_invite(
        &ctx,
        &actor(&ctx, &owner),
        "houdu",
        OrgRole::Member,
        1,
        None,
    )
    .await
    .unwrap();
    let app = ma3_web::router(ctx.clone());

    let anonymous = send(
        &app,
        "GET",
        &format!("/invite/{}", invite.token),
        None,
        None,
        None,
    )
    .await;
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

    let page = send(
        &app,
        "GET",
        &format!("/invite/{}?lang=en-US", invite.token),
        Some(&cookie(&guest_session)),
        None,
        None,
    )
    .await;
    assert_eq!(page.status(), StatusCode::OK);
    let body = text(page).await;
    assert!(body.contains("Houdu"));
    assert!(body.contains("Accept invite"));

    let accepted = send(
        &app,
        "POST",
        &format!("/invite/{}", invite.token),
        Some(&cookie(&guest_session)),
        Some(&guest_session.csrf_token),
        Some(form_body(&[("lang", "en-US")])),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::SEE_OTHER);
    assert_eq!(accepted.headers().get("location").unwrap(), "/orgs/houdu");
    let role: Option<String> =
        sqlx::query_scalar("SELECT role FROM org_members WHERE user_id = $1")
            .bind(&guest.id)
            .fetch_optional(&ctx.pool)
            .await
            .unwrap();
    assert_eq!(role.as_deref(), Some("member"));
}

#[sqlx::test(migrations = false)]
async fn read_only_org_rejects_web_record_actions_and_invite_accept(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (owner, owner_session, member, member_session, created) = setup_org(&ctx).await;
    let record_id = write_org_record(&ctx, &member, "houdu", "Read only record").await;
    let invite = org::create_invite(
        &ctx,
        &actor(&ctx, &owner),
        "houdu",
        OrgRole::Member,
        1,
        None,
    )
    .await
    .unwrap();
    let readable_id = write_org_record(&ctx, &member, "houdu", "Still readable record").await;
    let (guest, guest_session) = user_and_session(&ctx, "readonly-guest").await;
    let _ = guest;

    sqlx::query("UPDATE orgs SET trial_ends_at = $2 WHERE id = $1")
        .bind(&created.id)
        .bind(ctx.clock.now() - Duration::days(1))
        .execute(&ctx.pool)
        .await
        .unwrap();

    let app = ma3_web::router(ctx.clone());
    let body = form_body(&[("verdict", "confirm")]);
    let attest = send(
        &app,
        "POST",
        &format!("/r/{record_id}/attest?lang=en-US"),
        Some(&cookie(&member_session)),
        Some(&member_session.csrf_token),
        Some(body),
    )
    .await;
    assert_eq!(attest.status(), StatusCode::BAD_REQUEST);
    assert!(text(attest).await.contains("read-only"));

    let delete = send(
        &app,
        "POST",
        &format!("/r/{record_id}/delete?lang=en-US"),
        Some(&cookie(&owner_session)),
        Some(&owner_session.csrf_token),
        None,
    )
    .await;
    // Deleting stays available in a read-only organization (M3-A decision).
    assert_eq!(delete.status(), StatusCode::SEE_OTHER);

    let accept = send(
        &app,
        "POST",
        &format!("/invite/{}", invite.token),
        Some(&cookie(&guest_session)),
        Some(&guest_session.csrf_token),
        Some(form_body(&[("lang", "en-US")])),
    )
    .await;
    assert_eq!(accept.status(), StatusCode::CONFLICT);
    assert!(text(accept).await.contains("read-only"));

    // Reads still work.
    let view = send(
        &app,
        "GET",
        &format!("/r/{readable_id}"),
        Some(&cookie(&member_session)),
        None,
        None,
    )
    .await;
    assert_eq!(view.status(), StatusCode::OK);
}

#[sqlx::test(migrations = false)]
async fn owner_sees_and_can_hide_others_org_records(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (owner, owner_session, member, member_session, _created) = setup_org(&ctx).await;
    let (witness, witness_session) = user_and_session(&ctx, "org-hide-witness").await;
    let invite = org::create_invite(
        &ctx,
        &actor(&ctx, &owner),
        "houdu",
        OrgRole::Member,
        1,
        None,
    )
    .await
    .unwrap();
    org::accept_invite(&ctx, &actor(&ctx, &witness), &invite.token)
        .await
        .unwrap();
    let record_id = write_org_record(&ctx, &member, "houdu", "Hide from the page").await;
    let app = ma3_web::router(ctx.clone());

    let page = send(
        &app,
        "GET",
        &format!("/r/{record_id}?lang=en-US"),
        Some(&cookie(&owner_session)),
        None,
        None,
    )
    .await;
    assert_eq!(page.status(), StatusCode::OK);
    let body = text(page).await;
    assert!(body.contains(">Hide<"), "{body}");
    assert!(body.contains(&format!("/r/{record_id}/hide")), "{body}");
    assert!(body.contains(&format!("/r/{record_id}/delete")), "{body}");

    let hide = send(
        &app,
        "POST",
        &format!("/r/{record_id}/hide"),
        Some(&cookie(&owner_session)),
        Some(&owner_session.csrf_token),
        None,
    )
    .await;
    assert_eq!(hide.status(), StatusCode::SEE_OTHER);
    let row = records::get(&ctx.pool, &record_id).await.unwrap().unwrap();
    assert_eq!(row.status, RecordStatus::Hidden.as_str());

    let author_view = send(
        &app,
        "GET",
        &format!("/r/{record_id}"),
        Some(&cookie(&member_session)),
        None,
        None,
    )
    .await;
    assert_eq!(
        author_view.status(),
        StatusCode::OK,
        "authors may read hidden records"
    );

    let member_view = send(
        &app,
        "GET",
        &format!("/r/{record_id}"),
        Some(&cookie(&witness_session)),
        None,
        None,
    )
    .await;
    assert_eq!(member_view.status(), StatusCode::NOT_FOUND);
    let owner_view = send(
        &app,
        "GET",
        &format!("/r/{record_id}"),
        Some(&cookie(&owner_session)),
        None,
        None,
    )
    .await;
    assert_eq!(owner_view.status(), StatusCode::OK);
    let _ = owner;
}

#[sqlx::test(migrations = false)]
async fn org_traffic_uses_team_rpm_while_live(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (owner, _session, _member, _member_session, created) = setup_org(&ctx).await;
    let owner_actor = actor(&ctx, &owner);

    assert_eq!(
        ma3_web::middleware::user_rpm_limit(&ctx, &owner_actor).await,
        300
    );

    sqlx::query("UPDATE orgs SET trial_ends_at = $2 WHERE id = $1")
        .bind(&created.id)
        .bind(ctx.clock.now() - Duration::days(1))
        .execute(&ctx.pool)
        .await
        .unwrap();
    assert_eq!(
        ma3_web::middleware::user_rpm_limit(&ctx, &owner_actor).await,
        60
    );

    sqlx::query(
        "INSERT INTO subscriptions (org_id, plan, billing_mode, seats, status) \
         VALUES ($1, 'team', 'auto', 2, 'active')",
    )
    .bind(&created.id)
    .execute(&ctx.pool)
    .await
    .unwrap();
    assert_eq!(
        ma3_web::middleware::user_rpm_limit(&ctx, &owner_actor).await,
        300
    );
}

#[sqlx::test(migrations = false)]
async fn invite_action_rejects_when_read_only(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (owner, _owner_session, _member, _member_session, created) = setup_org(&ctx).await;
    let invite = org::create_invite(
        &ctx,
        &actor(&ctx, &owner),
        "houdu",
        OrgRole::Member,
        1,
        None,
    )
    .await
    .unwrap();
    sqlx::query("UPDATE orgs SET trial_ends_at = $2 WHERE id = $1")
        .bind(&created.id)
        .bind(ctx.clock.now() - Duration::days(1))
        .execute(&ctx.pool)
        .await
        .unwrap();
    let (guest, guest_session) = user_and_session(&ctx, "post-readonly-guest").await;
    let _ = guest;
    let app = ma3_web::router(ctx.clone());
    let accept = send(
        &app,
        "POST",
        &format!("/invite/{}", invite.token),
        Some(&cookie(&guest_session)),
        Some(&guest_session.csrf_token),
        Some(form_body(&[("lang", "en-US")])),
    )
    .await;
    assert_eq!(accept.status(), StatusCode::CONFLICT);
}

#[sqlx::test(migrations = false)]
async fn org_i18n_catalog_parity(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    use ma3_web::pages::i18n::{I18n, Locale};
    let zh = I18n::load(Locale::ZhCn);
    let en = I18n::load(Locale::EnUs);
    let mut zh_keys: Vec<&str> = zh.keys().collect();
    let mut en_keys: Vec<&str> = en.keys().collect();
    zh_keys.sort_unstable();
    en_keys.sort_unstable();
    assert_eq!(zh_keys, en_keys);
    for key in [
        "orgs.new_title",
        "orgs.members",
        "orgs.flags",
        "orgs.settings",
        "invite.accept",
        "record.hide",
    ] {
        assert_ne!(zh.t(key), key);
        assert_ne!(en.t(key), key);
    }
}
