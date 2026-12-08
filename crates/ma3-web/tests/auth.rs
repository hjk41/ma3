use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{TimeZone, Utc};
use ma3_app::account;
use ma3_app::actor::Credential;
use ma3_app::context::AppCtx;
use ma3_app::ports::{ExternalIdentity, FixedClock};
use ma3_store::repo::users::UserRow;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8000";
const WHOAMI_CALL: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ma3_whoami","arguments":{}}}"#;
const PING_CALL: &str = r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{}}"#;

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
            name: Some("Test User".to_owned()),
        },
    )
    .await
    .unwrap();
    let session = account::create_session(ctx, &outcome.user.id)
        .await
        .unwrap();
    (outcome.user, session)
}

fn session_actor(ctx: &AppCtx, user: &UserRow) -> ma3_app::actor::RequestActor {
    account::build_actor(
        ctx,
        user,
        Credential::Session {
            session_id: "audit".into(),
        },
        None,
    )
}

async fn body_json(response: axum::response::Response) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[sqlx::test(migrations = false)]
async fn mcp_without_credentials_returns_exact_challenge(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3_web::router(fixed_ctx(pool));

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .body(Body::from(WHOAMI_CALL))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response
            .headers()
            .get("www-authenticate")
            .unwrap()
            .to_str()
            .unwrap(),
        "Bearer resource_metadata=\"http://localhost:8000/.well-known/oauth-protected-resource\""
    );
    let value = body_json(response).await;
    assert_eq!(value["jsonrpc"], "2.0");
    assert_eq!(value["error"]["code"], -32001);
}

#[sqlx::test(migrations = false)]
async fn cookie_and_x_api_key_are_not_accepted_on_mcp(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, session) = user_and_session(&ctx, "mcp").await;
    let app = ma3_web::router(ctx.clone());

    let cookie_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("cookie", format!("ma3_session={}", session.session_id))
                .body(Body::from(WHOAMI_CALL))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cookie_response.status(), StatusCode::UNAUTHORIZED);

    let created = account::create_key(
        &ctx,
        &session_actor(&ctx, &user),
        "k",
        false,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let key_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("x-api-key", &created.plaintext)
                .body(Body::from(WHOAMI_CALL))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(key_response.status(), StatusCode::UNAUTHORIZED);

    let bearer = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("authorization", format!("Bearer {}", created.plaintext))
                .body(Body::from(WHOAMI_CALL))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bearer.status(), StatusCode::OK);
}

#[sqlx::test(migrations = false)]
async fn csrf_requires_token_and_same_origin(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, session) = user_and_session(&ctx, "csrf").await;
    let app = ma3_web::router(ctx.clone());
    let cookie = format!("ma3_session={}", session.session_id);

    let missing = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/profile?lang=en-US")
                .header("cookie", &cookie)
                .header("origin", ORIGIN)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("display_name=Alice"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::FORBIDDEN);

    let wrong_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/profile?lang=en-US")
                .header("cookie", &cookie)
                .header("origin", "http://evil.example")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={}&display_name=Alice",
                    session.csrf_token
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong_origin.status(), StatusCode::FORBIDDEN);

    let ok = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/profile?lang=en-US")
                .header("cookie", &cookie)
                .header("origin", ORIGIN)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={}&display_name=Alice",
                    session.csrf_token
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(ok.status().is_redirection());
    assert_eq!(
        account::users::current_display_name(&ctx, &user.id)
            .await
            .unwrap(),
        "Alice"
    );
}

#[sqlx::test(migrations = false)]
async fn handle_route_is_gone(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (_user, session) = user_and_session(&ctx, "page").await;
    let app = ma3_web::router(ctx);
    let get = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/handle?lang=en-US")
                .header("cookie", format!("ma3_session={}", session.session_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get.status(), StatusCode::NOT_FOUND);

    let post = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/handle")
                .header("origin", ORIGIN)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("handle=alice"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(post.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = false)]
async fn rate_limit_returns_429_on_the_61st_request(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, _session) = user_and_session(&ctx, "rate").await;
    let key = account::create_key(
        &ctx,
        &session_actor(&ctx, &user),
        "rate",
        false,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let app = ma3_web::router(ctx);

    for index in 0..60 {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("authorization", format!("Bearer {}", key.plaintext))
                    .body(Body::from(PING_CALL))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "request {index} should pass"
        );
    }

    let limited = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("authorization", format!("Bearer {}", key.plaintext))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        limited
            .headers()
            .get("retry-after")
            .unwrap()
            .to_str()
            .unwrap(),
        "48"
    );
}

#[sqlx::test(migrations = false)]
async fn banned_users_still_authenticate_but_are_marked_banned(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (user, _session) = user_and_session(&ctx, "banned").await;
    let key = account::create_key(
        &ctx,
        &session_actor(&ctx, &user),
        "b",
        false,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    ma3_store::repo::users::set_banned(&ctx.pool, &user.id, Some(Utc::now()))
        .await
        .unwrap();

    let actor = account::authenticate_key(&ctx, &key.plaintext)
        .await
        .unwrap()
        .expect("banned users still authenticate");
    assert!(actor.actor.banned);
}

#[sqlx::test(migrations = false)]
async fn oauth_full_flow_with_dcr_pkce_refresh_and_reuse(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let (_user, session) = user_and_session(&ctx, "oauth-flow").await;
    let app = ma3_web::router(ctx.clone());

    let registration = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/oauth/register")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "redirect_uris": ["http://127.0.0.1/callback"],
                        "client_name": "Test Client",
                        "token_endpoint_auth_method": "none"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(registration.status(), StatusCode::CREATED);
    let registration = body_json(registration).await;
    let client_id = registration["client_id"].as_str().unwrap().to_owned();

    let verifier = "a".repeat(64);
    let challenge = account::oauth::s256_challenge(&verifier);
    let redirect_uri = "http://127.0.0.1/callback";
    let resource = account::oauth::mcp_resource(&ctx);
    let cookie = format!("ma3_session={}", session.session_id);

    let authorize_query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("state", "state-1")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("resource", &resource)
        .append_pair("scope", "ma3")
        .finish();

    let consent = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/oauth/authorize?{authorize_query}"))
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(consent.status(), StatusCode::OK);

    let body = format!(
        "_csrf={}&response_type=code&client_id={}&redirect_uri={}&state=state-1&\
         code_challenge={}&code_challenge_method=S256&resource={}&scope=ma3",
        url::form_urlencoded::byte_serialize(session.csrf_token.as_bytes()).collect::<String>(),
        url::form_urlencoded::byte_serialize(client_id.as_bytes()).collect::<String>(),
        url::form_urlencoded::byte_serialize(redirect_uri.as_bytes()).collect::<String>(),
        url::form_urlencoded::byte_serialize(challenge.as_bytes()).collect::<String>(),
        url::form_urlencoded::byte_serialize(resource.as_bytes()).collect::<String>(),
    );
    let approved = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/oauth/authorize")
                .header("cookie", &cookie)
                .header("origin", ORIGIN)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(approved.status().is_redirection());
    let location = approved
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let code = url::Url::parse(&location)
        .unwrap()
        .query_pairs()
        .find(|(key, _)| key == "code")
        .map(|(_, value)| value.into_owned())
        .unwrap();

    let token_body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", &code)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("client_id", &client_id)
        .append_pair("code_verifier", &verifier)
        .append_pair("resource", &resource)
        .finish();
    let tokens = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/oauth/token")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(token_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tokens.status(), StatusCode::OK);
    let tokens = body_json(tokens).await;
    let access_token = tokens["access_token"].as_str().unwrap().to_owned();
    let refresh_token = tokens["refresh_token"].as_str().unwrap().to_owned();

    let refresh_body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "refresh_token")
        .append_pair("refresh_token", &refresh_token)
        .append_pair("client_id", &client_id)
        .append_pair("resource", &resource)
        .finish();
    let rotated = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/oauth/token")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(refresh_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rotated.status(), StatusCode::OK);
    let rotated = body_json(rotated).await;

    let reuse = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/oauth/token")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(refresh_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reuse.status(), StatusCode::BAD_REQUEST);
    let reuse = body_json(reuse).await;
    assert_eq!(reuse["error"], "invalid_grant");

    // Grant revocation makes both the old and the rotated access tokens invalid.
    for token in [
        access_token,
        rotated["access_token"].as_str().unwrap().to_owned(),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from(WHOAMI_CALL))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}

#[sqlx::test(migrations = false)]
async fn cimd_client_metadata_is_fetched_and_validated(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = fixed_ctx(pool);
    let app = ma3_web::router(ctx.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let client_id = format!("http://{address}/client.json");
    tokio::spawn({
        let client_id = client_id.clone();
        async move {
            let app = Router::new()
                .route(
                    "/client.json",
                    get(move || {
                        let client_id = client_id.clone();
                        async move {
                            Json(json!({
                                "client_id": client_id,
                                "redirect_uris": ["http://127.0.0.1/callback"],
                                "token_endpoint_auth_methods_supported": ["none"]
                            }))
                        }
                    }),
                )
                .with_state(());
            axum::serve(listener, app).await.unwrap();
        }
    });

    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", "http://127.0.0.1/callback")
        .append_pair("code_challenge", &"a".repeat(43))
        .append_pair("code_challenge_method", "S256")
        .finish();
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/oauth/authorize?{query}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // Metadata was fetched and the client validated, so the next step is login.
    assert!(response.status().is_redirection());
    assert!(
        response
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("/auth/login")
    );
}

struct FakeIdp;

#[async_trait::async_trait]
impl ma3_app::ports::IdentityProvider for FakeIdp {
    async fn authorize_url(
        &self,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
    ) -> ma3_app::ports::PortResult<url::Url> {
        let mut url = url::Url::parse("https://auth.ma3.io/login/oauth/authorize").unwrap();
        url.query_pairs_mut()
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state)
            .append_pair("code_challenge", code_challenge);
        Ok(url)
    }

    async fn exchange_code(
        &self,
        code: &str,
        _code_verifier: &str,
        _redirect_uri: &str,
    ) -> ma3_app::ports::PortResult<ExternalIdentity> {
        Ok(ExternalIdentity {
            provider: "oidc".to_owned(),
            subject: format!("gh-{code}"),
            email: Some("octocat@example.com".to_owned()),
            email_verified: true,
            name: Some("Octocat".to_owned()),
        })
    }
}

fn https_idp_ctx(pool: PgPool) -> AppCtx {
    let mut cfg = ma3_app::context::AppConfig::for_tests();
    cfg.public_base_url = url::Url::parse("https://ma3.io").unwrap();
    fixed_ctx(pool).with_config(cfg).with_idp(Arc::new(FakeIdp))
}

#[sqlx::test(migrations = false)]
async fn non_canonical_www_host_redirects_to_canonical_login_before_setting_cookie(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3_web::router(https_idp_ctx(pool));

    let response = app
        .oneshot(
            Request::builder()
                .uri("/auth/login?next=%2Fhome")
                .header("host", "www.ma3.io")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert!(response.status().is_redirection());
    assert_eq!(
        response
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap(),
        "https://ma3.io/auth/login?next=%2Fhome"
    );
    assert!(
        response.headers().get("set-cookie").is_none(),
        "must not set host-only ma3_login cookie on www.ma3.io"
    );
}

#[sqlx::test(migrations = false)]
async fn callback_missing_cookie_recovers_via_single_retry_and_never_loops(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let ctx = https_idp_ctx(pool);
    let app = ma3_web::router(ctx.clone());

    // 1. Callback without ma3_login cookie (e.g. www->apex split or IdP-initiated login)
    // initiates a fresh /auth/login?retry=1 handshake instead of failing with a raw 400.
    let first_cb = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/auth/callback?code=stale-code&state=initial-state")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(first_cb.status().is_redirection());
    assert_eq!(
        first_cb
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap(),
        "/auth/login?retry=1"
    );

    // 2. Following /auth/login?retry=1 issues a SameSite=Lax ma3_login cookie and an `r.` state.
    let retry_login = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/auth/login?retry=1")
                .header("host", "ma3.io")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(retry_login.status().is_redirection());
    let set_cookie = retry_login
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(set_cookie.contains("SameSite=Lax"));
    assert!(set_cookie.contains("Secure"));
    let cookie_pair = set_cookie.split(';').next().unwrap().to_owned();

    let authorize_loc = retry_login
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    let retry_state = url::Url::parse(authorize_loc)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    assert!(retry_state.starts_with("r."));

    // 3. If cookies are blocked by the browser (still missing on `r.` state), stop with 400.
    let blocked_cb = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/auth/callback?code=fresh-code&state={}",
                    url::form_urlencoded::byte_serialize(retry_state.as_bytes())
                        .collect::<String>()
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(blocked_cb.status(), StatusCode::BAD_REQUEST);

    // 4. With cookies enabled, the retry callback succeeds and sets ma3_session.
    let ok_cb = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/auth/callback?code=fresh-code&state={}",
                    url::form_urlencoded::byte_serialize(retry_state.as_bytes())
                        .collect::<String>()
                ))
                .header("cookie", &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(ok_cb.status().is_redirection());
    assert_eq!(
        ok_cb.headers().get("location").unwrap().to_str().unwrap(),
        "/"
    );
    let all_cookies: Vec<&str> = ok_cb
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap())
        .collect();
    assert!(
        all_cookies
            .iter()
            .any(|c| c.starts_with("ma3_session=") && !c.starts_with("ma3_session=;"))
    );

    // 5. Refreshing /auth/callback when already authenticated redirects cleanly to /home.
    let (_user, existing_session) = user_and_session(&ctx, "already-signed-in").await;
    let refreshed_cb = app
        .oneshot(
            Request::builder()
                .uri("/auth/callback?code=used&state=r.expired")
                .header(
                    "cookie",
                    format!("ma3_session={}", existing_session.session_id),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(refreshed_cb.status().is_redirection());
    assert_eq!(
        refreshed_cb
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap(),
        "/home"
    );
}
