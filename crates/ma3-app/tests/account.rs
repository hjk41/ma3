use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{TimeZone, Utc};
use ma3_app::account;
use ma3_app::actor::Credential;
use ma3_app::adapters::OidcProvider;
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use ma3_app::ports::{ExternalIdentity, FixedClock, IdentityProvider};
use ma3_store::repo::spaces;
use serde_json::{Value, json};
use sqlx::PgPool;

fn fixed_ctx(pool: PgPool) -> AppCtx {
    AppCtx::with_clock(
        pool,
        Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 11, 4, 12, 0, 0).unwrap(),
        )),
    )
}

fn identity(subject: &str, name: &str) -> ExternalIdentity {
    ExternalIdentity {
        provider: "oidc".to_owned(),
        subject: subject.to_owned(),
        email: Some(format!("{subject}@example.com")),
        email_verified: true,
        name: Some(name.to_owned()),
    }
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

#[sqlx::test(migrations = false)]
async fn signup_creates_user_identity_and_personal_space(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);

    let first = account::login_or_signup(&ctx, identity("abc", "Alice"))
        .await
        .unwrap();
    assert_eq!(first.user.id, "user:oidc:abc");
    assert!(first.user.public_id.starts_with("u_"));
    assert_eq!(first.user.public_id.len(), 14);
    assert_eq!(first.user.display_name, "Alice");

    assert_eq!(count(&ctx.pool, "SELECT count(*) FROM users").await, 1);
    assert_eq!(count(&ctx.pool, "SELECT count(*) FROM identities").await, 1);
    assert_eq!(
        count(
            &ctx.pool,
            "SELECT count(*) FROM spaces WHERE kind = 'personal'"
        )
        .await,
        1
    );

    let second = account::login_or_signup(&ctx, identity("abc", "Alice"))
        .await
        .unwrap();
    assert_eq!(second.user.id, first.user.id);
    assert_eq!(count(&ctx.pool, "SELECT count(*) FROM users").await, 1);
    assert_eq!(count(&ctx.pool, "SELECT count(*) FROM identities").await, 1);
    assert_eq!(
        count(
            &ctx.pool,
            "SELECT count(*) FROM spaces WHERE kind = 'personal'"
        )
        .await,
        1
    );
}

#[sqlx::test(migrations = false)]
async fn signup_display_name_never_falls_back_to_email_or_subject(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);

    let named = account::login_or_signup(&ctx, identity("named", "  Alice  "))
        .await
        .unwrap();
    assert_eq!(named.user.display_name, "Alice");
    assert!(named.user.public_id.starts_with("u_"));
    assert_ne!(named.user.public_id, "named");
    assert_ne!(named.user.display_name, "named@example.com");

    let mut unnamed = identity("unnamed", "");
    unnamed.name = None;
    unnamed.email = Some("private@example.com".to_owned());
    let fallback = account::login_or_signup(&ctx, unnamed).await.unwrap();
    assert_eq!(fallback.user.display_name, fallback.user.public_id);
    assert_ne!(fallback.user.display_name, "private@example.com");
    assert_ne!(fallback.user.display_name, "unnamed");

    let public_ids: Vec<String> =
        sqlx::query_scalar("SELECT public_id FROM users ORDER BY public_id")
            .fetch_all(&ctx.pool)
            .await
            .unwrap();
    assert_eq!(public_ids.len(), 2);
    assert_ne!(public_ids[0], public_ids[1]);
    assert!(public_ids.iter().all(|id| id.starts_with("u_")));
}

#[sqlx::test(migrations = false)]
async fn sessions_round_trip_and_revoke(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let outcome = account::login_or_signup(&ctx, identity("session", "Session"))
        .await
        .unwrap();

    let session = account::create_session(&ctx, &outcome.user.id)
        .await
        .unwrap();
    let actor = account::authenticate_session(&ctx, &session.session_id)
        .await
        .unwrap()
        .expect("valid session");
    assert_eq!(actor.user_id(), outcome.user.id);
    assert!(!actor.actor.banned);

    assert!(
        account::revoke_session(&ctx, &session.session_id)
            .await
            .unwrap()
    );
    assert!(
        account::authenticate_session(&ctx, &session.session_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrations = false)]
async fn api_keys_create_authenticate_reveal_restrict_expire_delete(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let outcome = account::login_or_signup(&ctx, identity("keys", "Keys"))
        .await
        .unwrap();
    let actor = account::build_actor(
        &ctx,
        &outcome.user,
        Credential::Session {
            session_id: "audit".into(),
        },
        None,
    );

    let created = account::create_key(&ctx, &actor, "laptop", false, None, None, None)
        .await
        .unwrap();
    assert_eq!(created.plaintext.len(), 37);
    assert!(created.plaintext.starts_with("ma3k_"));
    assert!(created.key.prefix.starts_with("ma3k_"));
    assert!(created.key.prefix.ends_with('…'));

    let authenticated = account::authenticate_key(&ctx, &created.plaintext)
        .await
        .unwrap()
        .expect("key authenticates");
    assert_eq!(authenticated.user_id(), outcome.user.id);
    assert!(authenticated.actor.restriction.is_none());

    let revealed = account::reveal_key(&ctx, &actor, &created.key.id)
        .await
        .unwrap();
    assert_eq!(revealed, created.plaintext);

    let personal = spaces::personal_space_id(&ctx.pool, &outcome.user.id)
        .await
        .unwrap()
        .unwrap();
    let restricted = account::update_key(
        &ctx,
        &actor,
        &created.key.id,
        "restricted",
        true,
        Some(vec![personal]),
        None,
        None,
    )
    .await
    .unwrap();
    assert!(restricted.read_only);
    let authenticated = account::authenticate_key(&ctx, &created.plaintext)
        .await
        .unwrap()
        .expect("key still authenticates");
    let restriction = authenticated.actor.restriction.expect("restriction");
    assert!(restriction.read_only);
    assert_eq!(restriction.spaces.unwrap().len(), 1);

    let expired = account::create_key(
        &ctx,
        &actor,
        "old",
        false,
        None,
        None,
        Some(Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap()),
    )
    .await
    .unwrap();
    assert!(
        account::authenticate_key(&ctx, &expired.plaintext)
            .await
            .unwrap()
            .is_none()
    );

    assert!(
        account::delete_key(&ctx, &actor, &created.key.id)
            .await
            .is_ok()
    );
    assert!(
        account::authenticate_key(&ctx, &created.plaintext)
            .await
            .unwrap()
            .is_none()
    );

    // API keys cannot mint keys.
    let fresh = account::create_key(&ctx, &actor, "fresh", false, None, None, None)
        .await
        .unwrap();
    let key_actor = account::authenticate_key(&ctx, &fresh.plaintext)
        .await
        .unwrap()
        .unwrap();
    assert!(key_actor.actor.restriction.is_none());
    let minted = account::create_key(&ctx, &key_actor, "nested", false, None, None, None).await;
    assert!(matches!(minted, Err(AppError::Forbidden)));
}

#[sqlx::test(migrations = false)]
async fn oauth_code_exchange_refresh_rotation_and_reuse_detection(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let outcome = account::login_or_signup(&ctx, identity("oauth", "OAuth"))
        .await
        .unwrap();

    let grant = account::oauth::find_or_create_grant(
        &ctx,
        &outcome.user.id,
        "client-1",
        Some("Test client"),
        "ma3",
    )
    .await
    .unwrap();
    let challenge = account::oauth::s256_challenge("verifier-verifier-verifier-verifier-verifier");
    let resource = account::oauth::mcp_resource(&ctx);
    let code = account::oauth::issue_code(
        &ctx,
        &grant.id,
        "http://127.0.0.1/callback",
        &challenge,
        &resource,
    )
    .await
    .unwrap();

    let tokens = account::oauth::exchange_authorization_code(
        &ctx,
        &code,
        "http://127.0.0.1/callback",
        "client-1",
        "verifier-verifier-verifier-verifier-verifier",
        &resource,
    )
    .await
    .unwrap();
    let actor = account::authenticate_oauth(&ctx, &tokens.access_token)
        .await
        .unwrap()
        .expect("access token works");
    assert_eq!(actor.user_id(), outcome.user.id);

    // Authorization codes are single use.
    assert!(
        account::oauth::exchange_authorization_code(
            &ctx,
            &code,
            "http://127.0.0.1/callback",
            "client-1",
            "verifier-verifier-verifier-verifier-verifier",
            &resource,
        )
        .await
        .is_err()
    );

    let rotated =
        account::oauth::exchange_refresh_token(&ctx, &tokens.refresh_token, "client-1", &resource)
            .await
            .unwrap();
    assert_ne!(rotated.refresh_token, tokens.refresh_token);

    // Reusing the old refresh token revokes the whole grant.
    assert!(
        account::oauth::exchange_refresh_token(&ctx, &tokens.refresh_token, "client-1", &resource,)
            .await
            .is_err()
    );
    assert!(
        account::authenticate_oauth(&ctx, &rotated.access_token)
            .await
            .unwrap()
            .is_none()
    );
    let grants = account::list_grants(&ctx, &outcome.user.id).await.unwrap();
    assert!(grants.iter().any(|grant| grant.revoked_at.is_some()));
}

#[sqlx::test(migrations = false)]
async fn local_accounts_self_host_only(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let mut ctx = fixed_ctx(pool);
    let user_id = account::create_local_user(&ctx, "Admin", "hunter2", "Admin", true)
        .await
        .unwrap_err();
    assert!(matches!(user_id, AppError::Forbidden));

    ctx = ctx.with_config(ma3_app::context::AppConfig {
        mode: ma3_app::context::Mode::SelfHost,
        ..ma3_app::context::AppConfig::for_tests()
    });
    let user_id = account::create_local_user(&ctx, "Admin", "hunter2", "Admin", true)
        .await
        .unwrap();
    assert_eq!(user_id, "user:local:admin");

    assert!(
        account::verify_local_login(&ctx, "admin", "wrong")
            .await
            .unwrap()
            .is_none()
    );
    let outcome = account::verify_local_login(&ctx, "ADMIN", "hunter2")
        .await
        .unwrap()
        .expect("valid password");
    assert_eq!(outcome.user.id, user_id);
}

#[tokio::test]
async fn oidc_flow_against_in_process_fake_issuer() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");

    async fn discovery(State(base): State<String>) -> Json<Value> {
        Json(json!({
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "userinfo_endpoint": format!("{base}/userinfo"),
        }))
    }
    async fn token() -> Json<Value> {
        Json(json!({"access_token": "token-1", "token_type": "Bearer"}))
    }
    async fn userinfo() -> Json<Value> {
        Json(json!({
            "sub": "subject-1",
            "email": "user@example.com",
            "name": "OIDC User"
        }))
    }

    let app = Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/token", post(token))
        .route("/userinfo", get(userinfo))
        .with_state(base.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let provider = OidcProvider::new(&base, "client", "secret", "oidc").unwrap();
    let url = provider
        .authorize_url_with_nonce(
            "http://127.0.0.1/callback",
            "state-1",
            "challenge-1",
            "nonce-1",
        )
        .await
        .unwrap();
    let query = url.query().unwrap();
    assert!(query.contains("code_challenge_method=S256"));
    assert!(query.contains("nonce=nonce-1"));
    assert!(query.contains("state=state-1"));

    let identity = provider
        .exchange_code_with_nonce("code-1", "verifier", "http://127.0.0.1/callback", "nonce-1")
        .await
        .unwrap();
    assert_eq!(identity.provider, "oidc");
    assert_eq!(identity.subject, "subject-1");
    assert_eq!(identity.name.as_deref(), Some("OIDC User"));
    assert_eq!(identity.email.as_deref(), Some("user@example.com"));
}

async fn add_org(ctx: &AppCtx, user_id: &str, slug: &str, name: &str) -> String {
    let org_id = format!("org_{slug}");
    let space_id = format!("sp_{slug}");
    sqlx::query(
        "INSERT INTO orgs (id, slug, name, created_by, trial_ends_at) \
         VALUES ($1, $2::citext, $3, $4, $5)",
    )
    .bind(&org_id)
    .bind(slug)
    .bind(name)
    .bind(user_id)
    .bind(ctx.clock.now() + chrono::Duration::days(14))
    .execute(&ctx.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ($1, $2, 'owner')")
        .bind(&org_id)
        .bind(user_id)
        .execute(&ctx.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO spaces (id, kind, owner_org_id) VALUES ($1, 'org', $2)")
        .bind(&space_id)
        .bind(&org_id)
        .execute(&ctx.pool)
        .await
        .unwrap();
    space_id
}

#[sqlx::test(migrations = false)]
async fn key_defaults_follow_org_and_user_settings(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let outcome = account::login_or_signup(&ctx, identity("defaults", "Defaults"))
        .await
        .unwrap();
    let actor = account::build_actor(
        &ctx,
        &outcome.user,
        Credential::Session {
            session_id: "audit".into(),
        },
        None,
    );
    let personal = spaces::personal_space_id(&ctx.pool, &outcome.user.id)
        .await
        .unwrap()
        .unwrap();

    let no_org = account::create_key(&ctx, &actor, "personal", false, None, None, None)
        .await
        .unwrap();
    assert_eq!(
        no_org.key.default_space_id.as_deref(),
        Some(personal.as_str())
    );

    let org_space = add_org(&ctx, &outcome.user.id, "houdu", "Houdu").await;
    let with_org = account::create_key(&ctx, &actor, "org", false, None, None, None)
        .await
        .unwrap();
    assert_eq!(
        with_org.key.default_space_id.as_deref(),
        Some(org_space.as_str())
    );

    let explicit = account::create_key(
        &ctx,
        &actor,
        "explicit",
        false,
        None,
        Some("personal".to_owned()),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        explicit.key.default_space_id.as_deref(),
        Some(personal.as_str())
    );

    // Joining an org changes the user default and queues a one-time notice.
    account::on_joined_org(&ctx, &outcome.user.id, &org_space)
        .await
        .unwrap();
    assert_eq!(
        account::default_space_id(&ctx, &outcome.user.id)
            .await
            .unwrap()
            .as_deref(),
        Some(org_space.as_str())
    );
    assert_eq!(
        account::pending_default_space_notice(&ctx, &outcome.user.id)
            .await
            .unwrap()
            .as_deref(),
        Some("Houdu")
    );
    assert!(
        account::pending_default_space_notice(&ctx, &outcome.user.id)
            .await
            .unwrap()
            .is_none(),
        "the notice is consumed once"
    );

    account::set_default_space(&ctx, &outcome.user.id, "personal")
        .await
        .unwrap();
    assert_eq!(
        account::default_space_id(&ctx, &outcome.user.id)
            .await
            .unwrap()
            .as_deref(),
        Some(personal.as_str())
    );
}

#[sqlx::test(migrations = false)]
async fn oauth_consent_default_is_stored_on_the_grant(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let outcome = account::login_or_signup(&ctx, identity("consent", "Consent"))
        .await
        .unwrap();
    let personal = spaces::personal_space_id(&ctx.pool, &outcome.user.id)
        .await
        .unwrap()
        .unwrap();
    let org_space = add_org(&ctx, &outcome.user.id, "houdu", "Houdu").await;

    let grant = account::oauth::find_or_create_grant(
        &ctx,
        &outcome.user.id,
        "client-consent",
        Some("Consent client"),
        "ma3",
    )
    .await
    .unwrap();
    assert_eq!(grant.default_space_id.as_deref(), Some(org_space.as_str()));

    account::oauth::set_grant_default_space(&ctx, &outcome.user.id, &grant.id, Some("personal"))
        .await
        .unwrap();
    let grant = ma3_store::repo::oauth::find_grant(&ctx.pool, &grant.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(grant.default_space_id.as_deref(), Some(personal.as_str()));

    let challenge = account::oauth::s256_challenge("verifier-verifier-verifier-verifier-verifier");
    let resource = account::oauth::mcp_resource(&ctx);
    let code = account::oauth::issue_code(
        &ctx,
        &grant.id,
        "http://127.0.0.1/callback",
        &challenge,
        &resource,
    )
    .await
    .unwrap();
    let tokens = account::oauth::exchange_authorization_code(
        &ctx,
        &code,
        "http://127.0.0.1/callback",
        "client-consent",
        "verifier-verifier-verifier-verifier-verifier",
        &resource,
    )
    .await
    .unwrap();
    let actor = account::authenticate_oauth(&ctx, &tokens.access_token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(actor.default_space_id.as_deref(), Some(personal.as_str()));
}

#[sqlx::test(migrations = false)]
async fn verified_email_links_new_oidc_identity_to_existing_authing_user(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);

    // Legacy user originally signed up through Authing with a verified email.
    let legacy = account::login_or_signup(
        &ctx,
        ExternalIdentity {
            provider: "authing".to_owned(),
            subject: "legacy-authing-sub".to_owned(),
            email: Some("Owner@Example.com".to_owned()),
            email_verified: true,
            name: Some("Owner".to_owned()),
        },
    )
    .await
    .unwrap();
    assert_eq!(legacy.user.id, "user:legacy-authing-sub");
    let legacy_space = spaces::personal_space_id(&ctx.pool, &legacy.user.id)
        .await
        .unwrap()
        .unwrap();

    // After migrating IdP to Casdoor (`oidc`), logging in with the same verified email
    // links to the existing user row, preserving `user.id`, `public_id`, and personal space.
    let relinked = account::login_or_signup(
        &ctx,
        ExternalIdentity {
            provider: "oidc".to_owned(),
            subject: "casdoor-uuid-999".to_owned(),
            email: Some("owner@example.com".to_owned()),
            email_verified: true,
            name: Some("Owner Casdoor".to_owned()),
        },
    )
    .await
    .unwrap();
    assert_eq!(relinked.user.id, legacy.user.id);
    assert_eq!(relinked.user.public_id, legacy.user.public_id);
    assert_eq!(count(&ctx.pool, "SELECT count(*) FROM users").await, 1);
    assert_eq!(count(&ctx.pool, "SELECT count(*) FROM identities").await, 2);
    let after_space = spaces::personal_space_id(&ctx.pool, &relinked.user.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_space, legacy_space);
}

#[sqlx::test(migrations = false)]
async fn unverified_email_never_links_or_squats_existing_account(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);

    // 1. Pre-account-takeover attempt: attacker signs up with unverified victim email first.
    let squatter = account::login_or_signup(
        &ctx,
        ExternalIdentity {
            provider: "oidc".to_owned(),
            subject: "attacker-sub-1".to_owned(),
            email: Some("victim@example.com".to_owned()),
            email_verified: false,
            name: Some("Attacker".to_owned()),
        },
    )
    .await
    .unwrap();
    assert_eq!(squatter.user.email, None);

    // 2. Victim signs in with verified email -> gets a separate clean account, NOT the squatter's.
    let victim = account::login_or_signup(
        &ctx,
        ExternalIdentity {
            provider: "oidc".to_owned(),
            subject: "victim-sub-real".to_owned(),
            email: Some("victim@example.com".to_owned()),
            email_verified: true,
            name: Some("Real Victim".to_owned()),
        },
    )
    .await
    .unwrap();
    assert_ne!(victim.user.id, squatter.user.id);
    assert_eq!(victim.user.email.as_deref(), Some("victim@example.com"));

    // 3. Post-account-takeover attempt: another unverified login claiming victim@example.com
    // must NOT link to victim's account.
    let attacker2 = account::login_or_signup(
        &ctx,
        ExternalIdentity {
            provider: "oidc".to_owned(),
            subject: "attacker-sub-2".to_owned(),
            email: Some("victim@example.com".to_owned()),
            email_verified: false,
            name: Some("Attacker 2".to_owned()),
        },
    )
    .await
    .unwrap();
    assert_ne!(attacker2.user.id, victim.user.id);
    assert_eq!(attacker2.user.email, None);
}
