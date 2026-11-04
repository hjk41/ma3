//! Axum HTTP surface. Core APIs, local authentication, setup, MCP JSON-RPC,
//! OAuth discovery/token exchange and progressive portal pages.
use crate::auth::{self, Actor};
use crate::config::Config;
use crate::database::Database;
use crate::embedding::EmbeddingClient;
use crate::rate_limit::AccountRateLimiter;
use crate::reembedding::ReembeddingService;
use crate::repo;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, patch, post, put},
};
use base64::Engine;
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: Database,
    pub limiter: AccountRateLimiter,
    pub embedder: Option<EmbeddingClient>,
    pub metrics: Arc<Metrics>,
    pub started_at: String,
}

#[derive(Default)]
pub struct Metrics {
    pub requests: AtomicU64,
    pub errors: AtomicU64,
    pub by_path: Mutex<BTreeMap<String, u64>>,
}

impl Metrics {
    fn record(&self, path: &str, status: StatusCode) {
        self.requests.fetch_add(1, Ordering::Relaxed);
        if status.is_server_error() {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
        if let Ok(mut map) = self.by_path.lock() {
            *map.entry(format!("{path}|{}", status.as_u16())).or_insert(0) += 1;
        }
    }
}

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub detail: Value,
}

impl ApiError {
    pub fn new(status: StatusCode, detail: impl Into<Value>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }
    pub fn bad_request(message: impl Into<Value>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
    pub fn unauthorized(message: impl Into<Value>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, message)
    }
    pub fn forbidden(message: impl Into<Value>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }
    pub fn not_found(message: impl Into<Value>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }
    pub fn conflict(message: impl Into<Value>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }
    pub fn service_unavailable(message: impl Into<Value>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, message)
    }
    pub fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(error = %error, "request failed");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal server error")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"detail": self.detail}))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self::internal(error)
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        Self::internal(error)
    }
}

pub(crate) fn redirect(location: &str) -> Response {
    redirect_status(location, StatusCode::FOUND)
}

pub(crate) fn redirect_status(location: &str, status: StatusCode) -> Response {
    let mut response = status.into_response();
    if let Ok(value) = HeaderValue::from_str(location) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
}

fn ok_error(error: anyhow::Error) -> ApiError {
    // Validation errors become 400; anything else is a logged 500.
    let text = error.to_string();
    if text.contains("must")
        || text.contains("invalid")
        || text.contains("required")
        || text.contains("unsupported")
        || text.contains("limit")
        || text.contains("free tier")
    {
        ApiError::bad_request(text)
    } else {
        ApiError::internal(error)
    }
}

pub async fn build_state(config: Config) -> anyhow::Result<AppState> {
    let db = Database::connect(&config.database_url).await?;
    crate::schema::initialize(&db).await?;
    let limiter = AccountRateLimiter::new(db.clone()).await?;
    let embedder = if config.disable_embeddings {
        None
    } else {
        Some(EmbeddingClient::new(&config)?)
    };
    Ok(AppState {
        started_at: config.started_at.clone(),
        config: Arc::new(config),
        db,
        limiter,
        embedder,
        metrics: Arc::new(Metrics::default()),
    })
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/metrics", get(metrics))
        .route("/api/setup/status", get(api_setup_status))
        .route("/api/setup/registration", patch(api_setup_registration))
        .route("/api/setup/registration/ack", post(api_setup_registration_ack))
        .route("/api/setup/complete", post(api_setup_complete))
        .route("/api/auth/register", post(api_register))
        .route("/api/auth/login", post(api_login))
        .route("/auth/login", get(auth_login_get).post(auth_login_post))
        .route("/auth/login/start", get(auth_login_start))
        .route("/auth/callback", get(auth_callback))
        .route("/auth/register", get(auth_register_get).post(auth_register_post))
        .route("/auth/logout", get(auth_logout).post(auth_logout))
        .route("/auth/whoami", get(auth_whoami))
        .route("/auth/account", get(auth_account))
        .route("/api/me", get(api_me).patch(api_patch_me))
        .route("/api/principals", get(api_principals))
        .route("/api/keys", get(api_list_keys).post(api_create_key))
        .route("/api/keys/{key_id}", patch(api_update_key).delete(api_delete_key))
        .route("/api/orgs", get(crate::management::api_list_orgs).post(crate::management::api_create_org))
        .route("/api/orgs/", get(crate::management::api_list_orgs).post(crate::management::api_create_org))
        .route("/api/orgs/creation-quota", get(crate::management::api_org_creation_quota))
        .route("/api/orgs/{org_id}", get(crate::management::api_get_org))
        .route("/api/orgs/{org_id}/settings", get(crate::management::api_org_settings))
        .route("/api/orgs/{org_id}/members", get(crate::management::api_list_members).post(crate::management::api_add_member))
        .route("/api/orgs/{org_id}/members/{principal_id}", patch(crate::management::api_patch_member).delete(crate::management::api_remove_member))
        .route("/api/orgs/{org_id}/libraries", post(crate::management::api_create_org_library))
        .route("/api/orgs/{org_id}/invites", get(crate::management::api_list_invites).post(crate::management::api_create_invite))
        .route("/api/orgs/{org_id}/invites/{invite_id}", delete(crate::management::api_revoke_invite))
        .route("/api/invites/preview", get(crate::management::api_preview_invite))
        .route("/api/invites/redeem", post(crate::management::api_redeem_invite))
        .route("/api/local-users", get(crate::management::api_list_local_users))
        .route("/api/local-users/", get(crate::management::api_list_local_users))
        .route("/api/local-users/{username}", patch(crate::management::api_patch_local_user))
        .route("/api/admin/observatory/stats", get(crate::management::api_observatory_stats))
        .route("/api/admin/billing/overview", get(crate::management::api_billing_overview))
        .route("/api/admin/users", get(crate::management::api_admin_users))
        .route("/api/admin/users/{principal_id}/plan", patch(crate::management::api_patch_user_plan))
        .route("/api/admin/billing-accounts/{ba_id}", get(crate::management::api_billing_account_detail).patch(crate::management::api_patch_billing_account))
        .route("/api/admin/billing-accounts/{ba_id}/overrides/{quota_key}", put(crate::management::api_put_billing_override).delete(crate::management::api_delete_billing_override))
        .route("/api/admin/orgs", get(crate::management::api_admin_orgs))
        .route("/api/me/billing", get(crate::management::api_me_billing))
        .route("/api/orgs/{org_id}/billing", get(crate::management::api_org_billing))
        .route("/webhooks/stripe", post(crate::management::stripe_webhook))
        .route("/ui/me", get(crate::portal_ui::me))
        .route("/ui/me/", get(crate::portal_ui::me))
        .route("/ui/me/writes/", get(crate::portal_ui::writes))
        .route("/ui/me/writes/batch/", post(crate::portal_ui::writes_batch))
        .route("/ui/me/votes/", get(crate::portal_ui::votes))
        .route("/ui/me/setup/", get(crate::management::ui_me_setup_get).post(crate::management::ui_me_setup_post))
        .route("/ui/me/settings/", get(crate::management::ui_me_settings_get).post(crate::management::ui_me_settings_post))
        .route("/ui/orgs/", get(crate::management::ui_orgs_list))
        .route("/ui/orgs/new/", get(crate::management::ui_org_new_get).post(crate::management::ui_org_new_post))
        .route("/ui/orgs/{org_id}/", get(crate::management::ui_org_detail))
        .route("/ui/orgs/{org_id}/libraries/", post(crate::management::ui_org_create_library))
        .route("/ui/orgs/{org_id}/members/", get(crate::management::ui_org_members).post(crate::management::ui_org_members_add))
        .route("/ui/orgs/{org_id}/invites/", post(crate::management::ui_org_invite_create))
        .route("/ui/orgs/{org_id}/members/remove/", post(crate::management::ui_org_members_remove))
        .route("/ui/orgs/{org_id}/settings/", get(crate::management::ui_org_settings))
        .route("/ui/libraries/{library_id}/grants/", get(crate::management::ui_library_grants).post(crate::management::ui_library_grants_add))
        .route("/ui/libraries/{library_id}/grants/remove/", post(crate::management::ui_library_grants_remove))
        .route("/ui/libraries/{library_id}/records/", get(crate::management::ui_library_records))
        .route("/ui/libraries/{library_id}/storage/", get(crate::management::ui_library_storage))
        .route("/ui/libraries/{library_id}/settings/", get(crate::management::ui_library_settings).post(crate::management::ui_library_settings_save))
        .route("/ui/records/{record_id}/publish", post(crate::management::ui_record_publish))
        .route("/ui/records/{record_id}/edit", post(crate::management::ui_record_edit))
        .route("/ui/records/{record_id}/delete", post(crate::management::ui_record_delete))
        .route("/ui/records/{record_id}/feedback", post(crate::portal_ui::record_feedback))
        .route("/api/libraries", get(api_list_libraries))
        .route("/api/libraries/", get(api_list_libraries))
        .route("/api/libraries/{library_id}", get(api_get_library))
        .route("/api/libraries/{library_id}/stats", get(api_library_stats))
        .route("/api/libraries/{library_id}/records", get(api_library_records))
        .route("/api/libraries/{library_id}/grants", get(api_list_grants).post(api_add_grant))
        .route(
            "/api/libraries/{library_id}/grants/{principal_id}",
            delete(api_remove_grant),
        )
        .route("/api/libraries/{library_id}/storage", get(api_library_storage))
        .route(
            "/api/libraries/{library_id}/settings",
            get(api_get_library_settings).patch(api_patch_library_settings),
        )
        .route("/mcp", get(crate::mcp::http_get).post(crate::mcp::http_post))
        .route("/mcp/info", get(crate::mcp::http_info))
        .route(
            "/.well-known/oauth-protected-resource",
            get(oauth_protected_resource),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(oauth_protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth_authorization_server),
        )
        .route("/oauth/authorize", get(oauth_authorize))
        .route("/oauth/token", post(oauth_token))
        .route("/", get(crate::portal_ui::root))
        .route("/ui", get(crate::portal_ui::root))
        .route("/ui/", get(crate::portal_ui::root))
        .route("/ui/home", get(crate::portal_ui::home))
        .route("/ui/home/", get(crate::portal_ui::home))
        .route("/ui/libraries/", get(crate::portal_ui::libraries))
        .route("/ui/libraries/{library_id}", get(crate::portal_ui::library_detail))
        .route("/ui/libraries/{library_id}/", get(crate::portal_ui::library_detail))
        .route("/ui/records/{record_id}", get(crate::portal_ui::record))
        .route("/ui/records/{record_id}/", get(crate::portal_ui::record))
        .route("/ui/keys", get(crate::portal_ui::keys_list))
        .route("/ui/keys/", get(crate::portal_ui::keys_list))
        .route("/ui/keys/create", post(crate::management::ui_keys_create))
        .route("/ui/keys/{key_id}", get(crate::portal_ui::key_detail))
        .route("/ui/keys/{key_id}/edit", post(crate::portal_ui::key_edit))
        .route("/ui/keys/{key_id}/delete", post(crate::management::ui_keys_delete))
        .route("/ui/setup", get(crate::management::ui_setup_page))
        .route("/ui/setup/", get(crate::management::ui_setup_page))
        .route("/ui/setup/registration", post(crate::management::ui_setup_registration))
        .route("/ui/setup/registration-ack", post(crate::management::ui_setup_registration_ack))
        .route("/ui/setup/complete", post(crate::management::ui_setup_complete))
        .route("/client/manifest.json", get(client_manifest))
        .route("/client/rust/manifest.json", get(client_rust_manifest))
        .route("/client/rust/manifest.txt", get(client_rust_manifest_txt))
        .route("/client/rust/{*path}", get(client_rust_file))
        .route("/client/mcp-tools.json", get(crate::mcp::tools_json))
        .route("/client/{*path}", get(client_file))
        .route("/ui/billing/", get(crate::management::ui_billing))
        .route("/ui/orgs/{org_id}/billing/", get(crate::management::ui_org_billing))
        .route("/ui/billing/upgrade", post(crate::management::ui_billing_upgrade))
        .route("/ui/orgs/{org_id}/billing/upgrade", post(crate::management::ui_org_billing_upgrade))
        .route("/ui/billing/portal", get(crate::management::ui_billing_portal))
        .route("/ui/observatory/stats.json", get(crate::management::ui_observatory_stats_json))
        .route("/ui/observatory", get(crate::management::ui_observatory))
        .route("/ui/observatory/", get(crate::management::ui_observatory))
        .route("/ui/observatory/records/{record_id}", get(crate::management::ui_observatory_record_redirect))
        .route("/ui/observatory/records/{record_id}/feedback", post(crate::management::ui_observatory_feedback))
        .route("/ui/observatory/billing", get(crate::management::ui_observatory_billing))
        .route("/ui/observatory/billing/", get(crate::management::ui_observatory_billing))
        .route("/ui/observatory/users", get(crate::management::ui_observatory_users))
        .route("/ui/observatory/users/", get(crate::management::ui_observatory_users))
        .route("/ui/observatory/users/plan", post(crate::management::ui_observatory_set_plan))
        .route("/ui/observatory/orgs", get(crate::management::ui_observatory_orgs))
        .route("/ui/observatory/orgs/", get(crate::management::ui_observatory_orgs))
        .route("/ui/observatory/local-users", get(crate::management::ui_observatory_local_users))
        .route("/ui/observatory/local-users/", get(crate::management::ui_observatory_local_users))
        .route("/ui/observatory/local-users/registration", post(crate::management::ui_observatory_local_registration))
        .route("/ui/observatory/local-users/admin", post(crate::management::ui_observatory_local_admin))
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            track_metrics,
        ))
        .with_state(state)
}

async fn track_metrics(
    State(state): State<AppState>,
    request: Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> Response {
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    state.metrics.record(&path, response.status());
    response
}

async fn healthz(State(state): State<AppState>) -> Json<Value> {
    let mut features = vec!["mcp", "observatory", state.config.database_backend()];
    if !state.config.disable_embeddings {
        features.push("vector");
    }
    if state.config.local_auth {
        features.push("local_auth");
    }
    Json(json!({
        "status": "ok",
        "service": "ma3",
        "version": state.config.service_version,
        "skill_bundle_version": state.config.skill_version,
        "api_version": state.config.api_version,
        "min_client_version": state.config.min_client_version,
        "recommended_client_version": state.config.recommended_client_version,
        "features": features,
        "public_base_url": state.config.public_base_url,
        "instance_id": state.config.instance_id,
        "git_commit": state.config.git_commit,
        "job_name": null,
        "deployed_at": state.started_at,
        "client_manifest_url": "/client/manifest.json",
    }))
}

async fn metrics(State(state): State<AppState>) -> Response {
    if !state.config.metrics_enabled {
        return (StatusCode::NOT_FOUND, "metrics disabled\n").into_response();
    }
    let mut body = String::new();
    body.push_str("# HELP ma3_build_info Build information\n# TYPE ma3_build_info gauge\n");
    body.push_str(&format!(
        "ma3_build_info{{version=\"{}\",commit=\"{}\"}} 1\n",
        state.config.service_version,
        state.config.git_commit.as_deref().unwrap_or("")
    ));
    body.push_str("# HELP ma3_http_requests_total HTTP requests\n# TYPE ma3_http_requests_total counter\n");
    if let Ok(map) = state.metrics.by_path.lock() {
        for (key, count) in map.iter() {
            if let Some((path, status)) = key.rsplit_once('|') {
                body.push_str(&format!(
                    "ma3_http_requests_total{{path=\"{}\",status=\"{}\"}} {}\n",
                    path, status, count
                ));
            }
        }
    }
    body.push_str(&format!(
        "ma3_http_errors_total {}\n",
        state.metrics.errors.load(Ordering::Relaxed)
    ));
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        body,
    )
        .into_response()
}

fn require_local_auth(state: &AppState) -> Result<(), ApiError> {
    if !state.config.local_auth {
        return Err(ApiError::service_unavailable("local auth is not enabled"));
    }
    Ok(())
}

fn require_admin(actor: &Actor) -> Result<(), ApiError> {
    if !actor.is_admin {
        return Err(ApiError::forbidden("administrator access required"));
    }
    Ok(())
}

async fn api_setup_status(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    require_local_auth(&state)?;
    let mut status = repo::checklist_status(&state.db, &state.config).await?;
    if let Value::Object(map) = &mut status {
        map.insert("local_auth_enabled".to_owned(), Value::Bool(true));
    }
    Ok(Json(status))
}

#[derive(serde::Deserialize)]
struct RegistrationBody {
    open: bool,
}

fn setup_registration_payload(open: bool, ack: Option<String>, handled: bool) -> Value {
    json!({
        "registration_open": open,
        "registration_ack": ack,
        "registration_handled": handled,
    })
}

async fn api_setup_registration(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<RegistrationBody>,
) -> Result<Json<Value>, ApiError> {
    require_local_auth(&state)?;
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    require_admin(&actor)?;
    assert_mutating_auth(&state, &headers, &actor)?;
    crate::schema::set_setting(
        &state.db,
        "local_registration_open",
        if body.open { "true" } else { "false" },
    )
    .await?;
    if !body.open {
        if repo::registration_ack(&state.db).await?.as_deref() == Some("keep_open") {
            crate::schema::delete_setting(&state.db, "setup_registration_ack").await?;
        }
    }
    let open = repo::is_registration_open(&state.db, &state.config).await?;
    let ack = repo::registration_ack(&state.db).await?;
    let handled = repo::registration_policy_handled(&state.db, &state.config).await?;
    Ok(Json(setup_registration_payload(open, ack, handled)))
}

async fn api_setup_registration_ack(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_local_auth(&state)?;
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    require_admin(&actor)?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if !repo::is_registration_open(&state.db, &state.config).await? {
        return Err(ApiError::conflict(
            "registration must be open to acknowledge it",
        ));
    }
    crate::schema::set_setting(&state.db, "setup_registration_ack", "keep_open").await?;
    Ok(Json(setup_registration_payload(
        true,
        Some("keep_open".to_owned()),
        true,
    )))
}

async fn api_setup_complete(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_local_auth(&state)?;
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    require_admin(&actor)?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let status = repo::checklist_status(&state.db, &state.config).await?;
    if status["checklist_ready"] != Value::Bool(true) {
        return Err(ApiError::conflict("setup checklist incomplete"));
    }
    crate::schema::set_setting(&state.db, "setup_complete", "1").await?;
    Ok(Json(json!({"setup_complete": true, "state": "steady"})))
}

// ------------------------------------------------------------ local auth API

#[derive(serde::Deserialize)]
struct ApiKeyRequest {
    label: serde_json::Value,
}

fn api_key_label(value: &ApiKeyRequest) -> Result<String, ApiError> {
    let label = value.label.as_str().unwrap_or_default();
    if label.is_empty() || label.chars().count() > 120 {
        return Err(ApiError::bad_request("label must be 1..120 characters"));
    }
    Ok(label.to_owned())
}

#[derive(serde::Deserialize)]
struct RegisterBody {
    username: String,
    password: String,
    display_name: Option<String>,
    #[serde(alias = "api_key")]
    api_key: Option<ApiKeyRequest>,
    invite: Option<String>,
}

#[derive(serde::Deserialize)]
struct LoginBody {
    username: String,
    password: String,
    api_key: Option<ApiKeyRequest>,
}

async fn api_register(
    State(state): State<AppState>,
    Json(body): Json<RegisterBody>,
) -> Result<Response, ApiError> {
    require_local_auth(&state)?;
    let label = body.api_key.as_ref().map(api_key_label).transpose()?;
    let result = register_user(
        &state,
        &body.username,
        &body.password,
        body.display_name.as_deref(),
        label.as_deref(),
        body.invite.as_deref(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(result)).into_response())
}

async fn api_login(
    State(state): State<AppState>,
    Json(body): Json<LoginBody>,
) -> Result<Json<Value>, ApiError> {
    require_local_auth(&state)?;
    let label = body.api_key.as_ref().map(api_key_label).transpose()?;
    let result = login_user(&state, &body.username, &body.password, label.as_deref()).await?;
    Ok(Json(result))
}

async fn register_user(
    state: &AppState,
    username: &str,
    password: &str,
    display_name: Option<&str>,
    api_key_label: Option<&str>,
    invite: Option<&str>,
) -> Result<Value, ApiError> {
    let username = auth::validate_username(username).map_err(ok_error)?;
    auth::validate_password(password).map_err(ok_error)?;
    let invite_preview = match invite.filter(|token| !token.trim().is_empty()) {
        Some(token) => Some(crate::management::registration_invite_preview(state, token).await?),
        None => None,
    };
    if !repo::is_registration_open(&state.db, &state.config).await? && invite_preview.is_none() {
        return Err(ApiError::forbidden(
            "registration is closed; ask an admin for an invite link",
        ));
    }
    if repo::get_local_account(&state.db, &username).await?.is_some() {
        return Err(ApiError::conflict("username already taken"));
    }
    let first_user = repo::count_local_accounts(&state.db).await? == 0;
    let is_admin = first_user || state.config.auth_admin_users.iter().any(|a| a == &username);
    let name = display_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&username)
        .to_owned();
    let principal_id = format!("user:local:{username}");
    let display_conflict: Option<String> = sqlx::query_scalar(&state.db.sql(
        "SELECT id FROM principals WHERE kind='user' AND lower(display_name)=lower(?)",
    ))
    .bind(&name)
    .fetch_optional(&state.db.pool)
    .await?;
    if display_conflict.is_some() {
        return Err(ApiError::bad_request("显示名已被使用，请换一个"));
    }
    let now = Utc::now().to_rfc3339();
    sqlx::query(&state.db.sql(
        "INSERT INTO principals(id,kind,display_name,sso_user,display_name_locked,plan_code,created_at)
         VALUES (?,'user',?,?,1,'free',?) ON CONFLICT(id) DO UPDATE SET
           display_name=excluded.display_name, display_name_locked=1",
    ))
    .bind(&principal_id)
    .bind(&name)
    .bind(format!("local:{username}"))
    .bind(&now)
    .execute(&state.db.pool)
    .await?;
    sqlx::query(&state.db.sql(
        "INSERT INTO local_accounts(username,password_hash,principal_id,is_admin,created_at)
         VALUES (?,?,?,?,?)",
    ))
    .bind(&username)
    .bind(auth::hash_password(password).map_err(ok_error)?)
    .bind(&principal_id)
    .bind(if is_admin { 1 } else { 0 })
    .bind(&now)
    .execute(&state.db.pool)
    .await?;
    repo::ensure_personal_org(&state.db, &principal_id, &name).await?;
    let mut response = json!({
        "account": {
            "username": username,
            "principal_id": principal_id,
            "display_name": name,
            "is_admin": is_admin,
            "created_at": now,
        }
    });
    if let (Some(token), Some(_preview)) = (invite.filter(|token| !token.trim().is_empty()), invite_preview.as_ref()) {
        response["org_membership"] = crate::management::registration_invite_redeem(
            state,
            token,
            &principal_id,
        )
        .await?;
    }
    if let Some(label) = api_key_label {
        response["api_key"] = repo::create_api_key(
            &state.db,
            &state.config,
            &principal_id,
            &name,
            label,
            None,
        )
        .await?;
    }
    Ok(response)
}

async fn login_user(
    state: &AppState,
    username: &str,
    password: &str,
    api_key_label: Option<&str>,
) -> Result<Value, ApiError> {
    let username = auth::normalize_username(username);
    let account = repo::get_local_account(&state.db, &username)
        .await?
        .ok_or_else(|| ApiError::unauthorized("invalid username or password"))?;
    let hash = account["password_hash"].as_str().unwrap_or_default();
    if !auth::verify_password(hash, password) {
        return Err(ApiError::unauthorized("invalid username or password"));
    }
    let principal_id = account["principal_id"].as_str().unwrap_or_default().to_owned();
    let name = repo::get_principal_display_name(&state.db, &principal_id)
        .await
        .unwrap_or_else(|| username.clone());
    let is_admin = account["is_admin"].as_bool().unwrap_or(false)
        || state.config.auth_admin_users.iter().any(|a| a == &username);
    repo::ensure_personal_org(&state.db, &principal_id, &name).await?;
    let mut response = json!({
        "account": {
            "username": username,
            "principal_id": principal_id,
            "display_name": name,
            "is_admin": is_admin,
            "created_at": account["created_at"],
        }
    });
    if let Some(label) = api_key_label {
        response["api_key"] =
            repo::create_api_key(&state.db, &state.config, &principal_id, &name, label, None)
                .await?;
    }
    Ok(response)
}

fn origin_netloc(value: &str) -> Option<String> {
    let candidate = if value.contains("://") {
        value.to_owned()
    } else {
        format!("http://{value}")
    };
    let parsed = url::Url::parse(&candidate).ok()?;
    Some(parsed[url::Position::BeforeHost..url::Position::AfterPort].to_owned())
}

fn same_origin(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let mut allowed = BTreeSet::new();
    if let Some(public) = &state.config.public_base_url {
        allowed.insert(public.as_str().trim_end_matches('/').to_owned());
    }
    if let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        let scheme = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("http");
        allowed.insert(format!("{scheme}://{host}"));
    }
    let allowed_netlocs: BTreeSet<String> = allowed
        .iter()
        .filter_map(|origin| origin_netloc(origin))
        .collect();
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) {
        if !allowed.contains(origin.trim_end_matches('/')) {
            return Err(ApiError::forbidden("cross-origin request rejected"));
        }
        return Ok(());
    }
    if let Some(referer) = headers.get("referer").and_then(|v| v.to_str().ok()) {
        let netloc = url::Url::parse(referer)
            .ok()
            .map(|url| url[url::Position::BeforeHost..url::Position::AfterPort].to_owned())
            .unwrap_or_default();
        if !netloc.is_empty() && !allowed_netlocs.contains(&netloc) {
            return Err(ApiError::forbidden("cross-origin request rejected"));
        }
        return Ok(());
    }
    Err(ApiError::forbidden("origin or referer required"))
}

pub(crate) fn assert_mutating_auth(state: &AppState, headers: &HeaderMap, actor: &Actor) -> Result<(), ApiError> {
    if !actor.is_authenticated() {
        return Err(ApiError::unauthorized("authentication required"));
    }
    if has_credential(headers) {
        // API-key clients are not vulnerable to browser CSRF.
        return Ok(());
    }
    same_origin(state, headers)
}

fn has_credential(headers: &HeaderMap) -> bool {
    headers.contains_key("x-api-key") || headers.contains_key(header::AUTHORIZATION)
}

fn session_cookie(state: &AppState, token: &str, secure: bool, max_age: i64) -> String {
    format!(
        "{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        state.config.session_cookie,
        token,
        max_age,
        if secure { "; Secure" } else { "" }
    )
}

fn is_secure(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("https"))
        .unwrap_or(false)
}

async fn auth_login_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if !state.config.portal_auth_enabled() {
        return match crate::portal_ui::oidc_required_response(&state, &headers, &params) {
            Ok(response) => response,
            Err(error) => error.into_response(),
        };
    }
    if state.config.oidc_configured() {
        return start_oidc_login(&state, params.get("next").map(String::as_str)).await;
    }
    let next_path = normalize_next_path(params.get("next").map(String::as_str));
    match local_auth_page(&state, &headers, &params, "login", &next_path, None, "").await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn auth_login_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    auth_login_get(State(state), headers, Query(params)).await
}

async fn start_oidc_login(state: &AppState, next: Option<&str>) -> Response {
    let next = auth::oidc_next_path(next);
    let oauth_state = Uuid::new_v4().simple().to_string();
    match auth::oidc_authorize_url(&state.config, &oauth_state, &next).await {
        Ok(url) => {
            let mut response = redirect(&url);
            let secure = state.config.public_base_url.as_ref().is_some_and(|u| u.scheme() == "https");
            for (name, value, max_age) in [
                (state.config.oauth_state_cookie.as_str(), oauth_state.as_str(), 600),
                ("ma3_oauth_next", next.as_str(), 600),
            ] {
                if let Ok(value) = HeaderValue::from_str(&cookie_header(name, value, max_age, secure)) {
                    response.headers_mut().append(header::SET_COOKIE, value);
                }
            }
            response
        }
        Err(error) => Html(page(
            "Login unavailable",
            &format!(r#"<div class="card"><p class="error">{}</p></div>"#, esc(&error.to_string())),
            None,
        ))
        .into_response(),
    }
}

fn cookie_header(name: &str, value: &str, max_age: i64, secure: bool) -> String {
    format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{}",
        if secure { "; Secure" } else { "" }
    )
}

#[derive(serde::Deserialize)]
struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn auth_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<CallbackParams>,
) -> Response {
    if !state.config.oidc_configured() {
        return (StatusCode::NOT_FOUND, "OIDC is not configured").into_response();
    }
    let jar = auth::cookies(&headers);
    let expected_state = jar.get(&state.config.oauth_state_cookie);
    if let Some(error) = &params.error {
        return (
            StatusCode::BAD_REQUEST,
            Html(page(
                "Login failed",
                &format!(r#"<div class="card"><p class="error">Authing 登录失败：{}</p><p><a href="/auth/login">Retry</a></p></div>"#, esc(error)),
                None,
            )),
        )
            .into_response();
    }
    let Some(code) = params.code.as_deref().filter(|code| !code.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Html(page("Login failed", r#"<div class="card"><p class="error">missing code</p></div>"#, None)),
        )
            .into_response();
    };
    if params.state.as_deref().is_none()
        || expected_state.map(String::as_str) != params.state.as_deref()
    {
        return (
            StatusCode::BAD_REQUEST,
            Html(page(
                "Login failed",
                r#"<div class="card"><p class="error">登录状态已过期，请重新登录</p><p><a href="/auth/login">Retry</a></p></div>"#,
                None,
            )),
        )
            .into_response();
    }
    let tokens = match auth::oidc_exchange_code(&state.config, code).await {
        Ok(tokens) => tokens,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                Html(page(
                    "Login failed",
                    &format!(r#"<div class="card"><p class="error">Authing 令牌交换失败：{}</p></div>"#, esc(&error.to_string())),
                    None,
                )),
            )
                .into_response();
        }
    };
    let Some(access_token) = tokens.get("access_token").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_GATEWAY,
            Html(page("Login failed", r#"<div class="card"><p class="error">Authing 未返回 access_token</p></div>"#, None)),
        )
            .into_response();
    };
    let user = match auth::oidc_session_user(&state.config, &state.db, access_token).await {
        Ok(Some(user)) => user,
        _ => {
            return (
                StatusCode::BAD_GATEWAY,
                Html(page("Login failed", r#"<div class="card"><p class="error">用户信息解析失败</p></div>"#, None)),
            )
                .into_response();
        }
    };
    if let Err(error) = repo::ensure_personal_org(&state.db, &user.principal_id, &user.display_name).await {
        tracing::error!(error = %error, "ensure_personal_org failed during OIDC callback");
    }
    let next = auth::oidc_next_path(jar.get("ma3_oauth_next").map(String::as_str));
    let locked = repo::display_name_locked(&state.db, &user.principal_id)
        .await
        .unwrap_or(false);
    let target = if locked {
        next
    } else {
        let encoded: String =
            url::form_urlencoded::byte_serialize(next.as_bytes()).collect();
        format!("/ui/me/setup/?next={encoded}")
    };
    let mut response = redirect(&target);
    let secure = state.config.public_base_url.as_ref().is_some_and(|u| u.scheme() == "https");
    if let Ok(value) = HeaderValue::from_str(&cookie_header(
        &state.config.session_cookie,
        access_token,
        7 * 24 * 3600,
        secure,
    )) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    for name in [state.config.oauth_state_cookie.as_str(), "ma3_oauth_next"] {
        if let Ok(value) = HeaderValue::from_str(&cookie_header(name, "", 0, secure)) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

#[derive(serde::Deserialize)]
struct LoginForm {
    username: String,
    password: String,
    next: Option<String>,
}

async fn auth_login_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<LoginForm>,
) -> Response {
    if state.config.oidc_configured() {
        let next = normalize_next_path(form.next.as_deref());
        return redirect_status(
            &format!("/auth/login?next={}", encode_next(&next)),
            StatusCode::SEE_OTHER,
        );
    }
    let next_path = normalize_next_path(form.next.as_deref());
    match login_user(&state, &form.username, &form.password, None).await {
        Ok(result) => {
            let principal_id = result["account"]["principal_id"]
                .as_str()
                .unwrap_or_default();
            let username = result["account"]["username"].as_str().unwrap_or_default();
            let is_admin = result["account"]["is_admin"].as_bool().unwrap_or(false);
            match auth::issue_local_session(
                &state.config,
                principal_id,
                username,
                is_admin,
                7 * 24 * 3600,
            ) {
                Ok(token) => {
                    let mut response = redirect_status(&next_path, StatusCode::SEE_OTHER);
                    if let Ok(value) = HeaderValue::from_str(&session_cookie(
                        &state,
                        &token,
                        is_secure(&headers),
                        604_800,
                    )) {
                        response.headers_mut().append(header::SET_COOKIE, value);
                    }
                    response
                }
                Err(error) => local_auth_page(
                    &state,
                    &headers,
                    &HashMap::new(),
                    "login",
                    &next_path,
                    Some(&error.to_string()),
                    "",
                )
                .await
                .unwrap_or_else(|error| error.into_response()),
            }
        }
        Err(error) => {
            let message = match error.detail {
                Value::String(text) => text,
                other => other.to_string(),
            };
            local_auth_page(
                &state,
                &headers,
                &HashMap::new(),
                "login",
                &next_path,
                Some(&message),
                "",
            )
            .await
            .unwrap_or_else(|error| error.into_response())
        }
    }
}

async fn auth_register_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if !state.config.portal_auth_enabled() {
        return match crate::portal_ui::oidc_required_response(&state, &headers, &params) {
            Ok(response) => response,
            Err(error) => error.into_response(),
        };
    }
    let next_path = normalize_next_path(params.get("next").map(String::as_str));
    if state.config.oidc_configured() {
        return redirect_status(
            &format!("/auth/login?next={}", encode_next(&next_path)),
            StatusCode::FOUND,
        );
    }
    if !state.config.local_auth_enabled() {
        return match crate::portal_ui::oidc_required_response(&state, &headers, &params) {
            Ok(response) => response,
            Err(error) => error.into_response(),
        };
    }
    if repo::count_local_accounts(&state.db).await.unwrap_or(0) == 0 {
        return redirect_status("/ui/setup/", StatusCode::FOUND);
    }
    let invite = params
        .get("invite")
        .map(|value| value.trim())
        .unwrap_or_default();
    if !invite.is_empty() {
        if let Err(error) = crate::management::registration_invite_preview(&state, invite).await {
            let message = match error.detail {
                Value::String(text) => text,
                other => other.to_string(),
            };
            return local_auth_page(
                &state,
                &headers,
                &params,
                "register",
                &next_path,
                Some(&message),
                invite,
            )
            .await
            .unwrap_or_else(|error| error.into_response());
        }
    }
    match local_auth_page(
        &state,
        &headers,
        &params,
        "register",
        &next_path,
        None,
        invite,
    )
    .await
    {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

#[derive(serde::Deserialize)]
struct RegisterForm {
    username: String,
    password: String,
    #[serde(default)]
    password_confirm: Option<String>,
    display_name: Option<String>,
    invite: Option<String>,
    next: Option<String>,
}

async fn auth_register_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<RegisterForm>,
) -> Response {
    let next_path = normalize_next_path(form.next.as_deref());
    let invite = form.invite.as_deref().unwrap_or("").trim().to_owned();
    if state.config.oidc_configured() {
        return redirect_status(
            &format!("/auth/login?next={}", encode_next(&next_path)),
            StatusCode::SEE_OTHER,
        );
    }
    if !state.config.local_auth_enabled() {
        return match crate::portal_ui::oidc_required_response(
            &state,
            &headers,
            &HashMap::new(),
        ) {
            Ok(response) => response,
            Err(error) => error.into_response(),
        };
    }
    if let Some(confirm) = &form.password_confirm {
        if !confirm.is_empty() && confirm != &form.password {
            return local_auth_page(
                &state,
                &headers,
                &HashMap::new(),
                "register",
                &next_path,
                Some("passwords do not match"),
                &invite,
            )
            .await
            .unwrap_or_else(|error| error.into_response());
        }
    }
    let was_first = repo::count_local_accounts(&state.db).await.unwrap_or(0) == 0;
    match register_user(
        &state,
        &form.username,
        &form.password,
        form.display_name.as_deref(),
        None,
        form.invite.as_deref(),
    )
    .await
    {
        Ok(result) => {
            let principal_id = result["account"]["principal_id"]
                .as_str()
                .unwrap_or_default();
            let username = result["account"]["username"].as_str().unwrap_or_default();
            let is_admin = result["account"]["is_admin"].as_bool().unwrap_or(false);
            match auth::issue_local_session(
                &state.config,
                principal_id,
                username,
                is_admin,
                7 * 24 * 3600,
            ) {
                Ok(token) => {
                    let default_next = matches!(next_path.as_str(), "/ui/me/" | "/ui/home/" | "/");
                    let target = if was_first && default_next {
                        "/ui/setup/".to_owned()
                    } else if default_next {
                        result["org_membership"]["org_id"]
                            .as_str()
                            .filter(|org_id| !org_id.is_empty())
                            .map(|org_id| format!("/ui/orgs/{org_id}/"))
                            .unwrap_or(next_path)
                    } else {
                        next_path
                    };
                    let mut response = redirect_status(&target, StatusCode::SEE_OTHER);
                    if let Ok(value) = HeaderValue::from_str(&session_cookie(
                        &state,
                        &token,
                        is_secure(&headers),
                        604_800,
                    )) {
                        response.headers_mut().append(header::SET_COOKIE, value);
                    }
                    response
                }
                Err(error) => local_auth_page(
                    &state,
                    &headers,
                    &HashMap::new(),
                    "register",
                    &next_path,
                    Some(&error.to_string()),
                    &invite,
                )
                .await
                .unwrap_or_else(|error| error.into_response()),
            }
        }
        Err(error) => {
            let message = match error.detail {
                Value::String(text) => text,
                other => other.to_string(),
            };
            local_auth_page(
                &state,
                &headers,
                &HashMap::new(),
                "register",
                &next_path,
                Some(&message),
                &invite,
            )
            .await
            .unwrap_or_else(|error| error.into_response())
        }
    }
}

async fn auth_logout(State(state): State<AppState>) -> Response {
    let target = if state.config.oidc_configured() {
        auth::oidc_logout_url(&state.config)
            .await
            .unwrap_or_else(|_| "/ui/home/".to_owned())
    } else {
        "/ui/home/".to_owned()
    };
    let mut response = redirect(&target);
    if let Ok(value) = HeaderValue::from_str(&format!(
        "{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0",
        state.config.session_cookie
    )) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

async fn auth_whoami(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !state.config.portal_auth_enabled() {
        return Err(ApiError::service_unavailable(
            "portal auth is not configured",
        ));
    }
    let user = auth::session_user(&state.config, &state.db, &headers)
        .await?
        .ok_or_else(|| ApiError::unauthorized("not authenticated"))?;
    Ok(Json(json!({
        "principal_id": user.principal_id,
        "sub": user.username,
        "display_name": user.display_name,
        "email": user.email,
        "phone": user.phone,
        "is_admin": user.is_admin,
        "via": user.via,
    })))
}

async fn auth_account(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if state.config.local_auth_enabled() {
        return Ok(redirect("/ui/me/settings/"));
    }
    if auth::session_user(&state.config, &state.db, &headers)
        .await?
        .is_none()
    {
        return Ok(redirect("/auth/login?next=/auth/account"));
    }
    let account_url = state.config.resolve_oidc_account_url();
    Ok(redirect(if account_url.is_empty() { "/ui/me/settings/" } else { &account_url }))
}

// -------------------------------------------------------------------- me API

async fn me_payload(state: &AppState, actor: &Actor) -> Result<Value, ApiError> {
    let personal = repo::ensure_personal_library(
        &state.db,
        &actor.principal_id,
        &actor.display_name,
        None,
    )
    .await?;
    let account = repo::get_local_account_by_principal(&state.db, &actor.principal_id).await?;
    Ok(json!({
        "principal_id": actor.principal_id,
        "display_name": actor.display_name,
        "is_admin": actor.is_admin,
        "via": actor.via,
        "display_name_setup_required": !repo::display_name_locked(&state.db, &actor.principal_id).await.unwrap_or(false),
        "username": account.as_ref().and_then(|a| a["username"].as_str()),
        "personal_library_id": personal["library_id"],
        "plan_code": repo::principal_plan_code(&state.db, &actor.principal_id).await,
    }))
}

async fn api_me(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Err(ApiError::unauthorized("authentication required"));
    }
    Ok(Json(me_payload(&state, &actor).await?))
}

#[derive(serde::Deserialize)]
struct PatchMeBody {
    display_name: String,
}

async fn api_patch_me(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<PatchMeBody>,
) -> Result<Json<Value>, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Err(ApiError::unauthorized("authentication required"));
    }
    assert_mutating_auth(&state, &headers, &actor)?;
    if repo::display_name_locked(&state.db, &actor.principal_id)
        .await
        .unwrap_or(false)
    {
        return Err(ApiError::bad_request("显示名已设定，不可修改"));
    }
    let name = auth::normalize_display_name(&body.display_name).map_err(ok_error)?;
    let existing: Option<String> = sqlx::query_scalar(&state.db.sql(
        "SELECT id FROM principals WHERE kind='user' AND lower(display_name)=lower(?) AND id<>?",
    ))
    .bind(&name)
    .bind(&actor.principal_id)
    .fetch_optional(&state.db.pool)
    .await?;
    if existing.is_some() {
        return Err(ApiError::bad_request("显示名已被使用，请换一个"));
    }
    sqlx::query(&state.db.sql(
        "UPDATE principals SET display_name=?, display_name_locked=1 WHERE id=?",
    ))
    .bind(&name)
    .bind(&actor.principal_id)
    .execute(&state.db.pool)
    .await?;
    let mut actor = actor;
    actor.display_name = name.clone();
    Ok(Json(me_payload(&state, &actor).await?))
}

async fn api_principals(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Err(ApiError::unauthorized("authentication required"));
    }
    let query = params.get("q").cloned().unwrap_or_default();
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(10)
        .clamp(1, 50);
    let rows = if query.trim().is_empty() {
        Vec::new()
    } else {
        sqlx::query(&state.db.sql(
            "SELECT id AS principal_id,display_name,kind FROM principals
             WHERE kind='user' AND lower(display_name) LIKE lower(?) ORDER BY display_name LIMIT ?",
        ))
        .bind(format!("%{}%", query.trim()))
        .bind(limit)
        .fetch_all(&state.db.pool)
        .await?
    };
    let principals: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "principal_id": row.try_get::<String,_>("principal_id").unwrap_or_default(),
                "display_name": row.try_get::<String,_>("display_name").unwrap_or_default(),
                "kind": row.try_get::<String,_>("kind").unwrap_or_default(),
            })
        })
        .collect();
    Ok(Json(json!({"principals": principals, "query": query})))
}

// -------------------------------------------------------------------- keys

async fn require_keys_actor(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Actor, ApiError> {
    if !state.config.portal_auth_enabled() {
        return Err(ApiError::service_unavailable(
            "self-service key management requires portal auth",
        ));
    }
    let actor = auth::resolve_actor(&state.config, &state.db, headers).await?;
    if !actor.is_authenticated() {
        return Err(ApiError::unauthorized("authentication required"));
    }
    if !repo::display_name_locked(&state.db, &actor.principal_id)
        .await
        .unwrap_or(false)
    {
        return Err(ApiError::forbidden(
            "complete display name setup at /ui/me/setup/ before managing API keys",
        ));
    }
    Ok(actor)
}

async fn api_list_keys(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let actor = require_keys_actor(&state, &headers).await?;
    repo::ensure_personal_library(&state.db, &actor.principal_id, &actor.display_name, None)
        .await?;
    let keys = repo::list_api_keys(&state.db, &state.config, &actor.principal_id).await?;
    Ok(Json(json!({"keys": keys})))
}

#[derive(serde::Deserialize)]
struct GrantBody {
    library_id: String,
    role: String,
}

#[derive(serde::Deserialize)]
struct CreateKeyBody {
    #[serde(default)]
    label: Option<String>,
    grants: Option<Vec<GrantBody>>,
    #[serde(default)]
    billing_org_id: Option<String>,
}

pub(crate) async fn create_key_with_context(
    state: &AppState,
    actor: &Actor,
    label: &str,
    grants: Option<Vec<(String, String)>>,
    billing_org_id: Option<&str>,
) -> Result<Value, ApiError> {
    let selected = match billing_org_id.filter(|id| !id.trim().is_empty()) {
        None => {
            let teams: i64 = sqlx::query_scalar(&state.db.sql(
                "SELECT COUNT(*) FROM org_members m JOIN organizations o ON o.id=m.org_id
                 WHERE m.principal_id=? AND m.seat_status='active' AND o.kind='team'",
            ))
            .bind(&actor.principal_id)
            .fetch_one(&state.db.pool)
            .await?;
            if teams > 0 {
                return Err(ApiError::bad_request(
                    json!({"error":"billing_context_required"}),
                ));
            }
            None
        }
        Some(org_id) => {
            let org = sqlx::query(&state.db.sql(
                "SELECT id,kind,billing_account_id FROM organizations WHERE id=?",
            ))
            .bind(org_id)
            .fetch_optional(&state.db.pool)
            .await?;
            let Some(org) = org else {
                return Err(ApiError::forbidden(json!({"error":"billing_context_forbidden"})));
            };
            let member: Option<String> = sqlx::query_scalar(&state.db.sql(
                "SELECT role FROM org_members WHERE org_id=? AND principal_id=? AND seat_status='active'",
            ))
            .bind(org_id)
            .bind(&actor.principal_id)
            .fetch_optional(&state.db.pool)
            .await?;
            if member.is_none() {
                return Err(ApiError::forbidden(json!({"error":"billing_context_forbidden"})));
            }
            let mut ba: Option<String> = org.try_get::<Option<String>, _>("billing_account_id").ok().flatten();
            if ba.as_deref().map(|id| id.starts_with("ba_")) != Some(true) {
                ba = Some(repo::ensure_org_billing_account(
                    &state.db,
                    org_id,
                    if org.try_get::<String, _>("kind")? == "team" { "team_stub" } else { "free" },
                )
                .await
                .map_err(ApiError::from)?);
            }
            Some(ba.unwrap_or_default())
        }
    };
    let mut created = repo::create_api_key(
        &state.db,
        &state.config,
        &actor.principal_id,
        &actor.display_name,
        label,
        grants,
    )
    .await
    .map_err(ok_error)?;
    if let Some(ba) = selected {
        let key_id = created["key_id"].as_str().unwrap_or_default().to_owned();
        sqlx::query(&state.db.sql("UPDATE api_keys SET billing_account_id=? WHERE key_id=?"))
            .bind(&ba)
            .bind(&key_id)
            .execute(&state.db.pool)
            .await?;
        created["billing_account_id"] = json!(ba);
    }
    Ok(created)
}

async fn api_create_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateKeyBody>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_keys_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let grants = body.grants.map(|grants| {
        grants
            .into_iter()
            .map(|grant| (grant.library_id, grant.role))
            .collect()
    });
    let created = create_key_with_context(
        &state,
        &actor,
        body.label.as_deref().unwrap_or("agent-key"),
        grants,
        body.billing_org_id.as_deref(),
    )
    .await?;
    Ok(Json(created))
}

#[derive(serde::Deserialize)]
struct UpdateKeyBody {
    label: Option<String>,
    grants: Option<Vec<GrantBody>>,
}

async fn api_update_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
    Json(body): Json<UpdateKeyBody>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_keys_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if body.label.is_none() && body.grants.is_none() {
        return Err(ApiError::bad_request("label or grants required"));
    }
    repo::ensure_personal_library(&state.db, &actor.principal_id, &actor.display_name, None)
        .await
        .map_err(ok_error)?;
    let grants = body
        .grants
        .map(|grants| grants.into_iter().map(|g| (g.library_id, g.role)).collect());
    let key = repo::update_key(
        &state.db,
        &state.config,
        &actor.principal_id,
        &key_id,
        body.label.as_deref(),
        grants,
    )
    .await
    .map_err(ok_error)?;
    key.map(Json)
        .ok_or_else(|| ApiError::not_found("key not found"))
}

async fn api_delete_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_keys_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if actor.key_id.as_deref() == Some(key_id.as_str()) {
        return Err(ApiError::bad_request(
            "cannot delete the API key currently in use",
        ));
    }
    if !repo::delete_api_key(&state.db, &actor.principal_id, &key_id).await? {
        return Err(ApiError::not_found("key not found"));
    }
    Ok(Json(json!({"deleted": true, "key_id": key_id})))
}

// --------------------------------------------------------------- libraries

async fn require_actor_for_read(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Actor, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, headers).await?;
    if !actor.is_authenticated() {
        return Err(ApiError::unauthorized("authentication required"));
    }
    Ok(actor)
}

pub(crate) async fn can_read(state: &AppState, actor: &Actor, library_id: &str) -> Result<bool, ApiError> {
    if actor.is_admin || actor.readable.contains(library_id) {
        return Ok(true);
    }
    let Some(library) = repo::library(&state.db, library_id).await? else {
        return Ok(false);
    };
    Ok(library["visibility"] == "public" || library["kind"] == "community")
}

pub(crate) async fn can_maintain(state: &AppState, actor: &Actor, library_id: &str) -> Result<bool, ApiError> {
    if actor.is_admin || actor.maintainer.contains(library_id) {
        return Ok(true);
    }
    let Some(library) = repo::library(&state.db, library_id).await? else {
        return Ok(false);
    };
    if library["owner_principal_id"].as_str() == Some(actor.principal_id.as_str()) {
        return Ok(true);
    }
    let role: Option<String> = sqlx::query_scalar(&state.db.sql(
        "SELECT role FROM library_grants WHERE library_id=? AND principal_id=?
         UNION ALL
         SELECT m.role FROM org_members m JOIN libraries l ON l.org_id=m.org_id
         WHERE l.id=? AND m.principal_id=? AND m.seat_status='active' AND m.role='admin'
         LIMIT 1",
    ))
    .bind(library_id)
    .bind(&actor.principal_id)
    .bind(library_id)
    .bind(&actor.principal_id)
    .fetch_optional(&state.db.pool)
    .await?;
    Ok(matches!(role.as_deref(), Some("maintainer") | Some("admin")))
}

async fn api_list_libraries(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor_for_read(&state, &headers).await?;
    let libraries = repo::list_libraries(&state.db, &actor.principal_id).await?;
    Ok(Json(json!({"libraries": libraries})))
}

async fn api_get_library(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor_for_read(&state, &headers).await?;
    if !can_read(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let library = repo::library(&state.db, &library_id)
        .await?
        .ok_or_else(|| ApiError::not_found("library not found"))?;
    let stats = repo::library_stats(&state.db, &library_id)
        .await?
        .unwrap_or_else(|| json!({}));
    Ok(Json(json!({
        "library_id": library_id,
        "name": library["name"],
        "visibility": library["visibility"],
        "kind": library["kind"],
        "org_id": library["org_id"],
        "write_buffer_hours": library["write_buffer_hours"],
        "stats": {
            "cases": stats["cases"],
            "records_active": stats["records"]["by_status"]["active"],
            "records_by_status": stats["records"]["by_status"],
        },
        "can_read": true,
        "can_maintain": can_maintain(&state, &actor, &library_id).await?,
    })))
}

async fn api_library_stats(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor_for_read(&state, &headers).await?;
    if !can_read(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let stats = repo::library_stats(&state.db, &library_id)
        .await?
        .ok_or_else(|| ApiError::not_found("library not found"))?;
    let mut payload = stats;
    payload["library_id"] = Value::String(library_id);
    Ok(Json(payload))
}

async fn api_library_records(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor_for_read(&state, &headers).await?;
    if !can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let page = params
        .get("page")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let per_page = params
        .get("per_page")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let status = match params.get("status").map(String::as_str) {
        Some(value @ ("all" | "active" | "buffered" | "draft" | "invalid")) => Some(value),
        _ => Some("all"),
    };
    let status = status.filter(|value| *value != "all");
    let (records, total) = repo::list_library_records(
        &state.db,
        &library_id,
        status,
        per_page,
        (page - 1) * per_page,
    )
    .await?;
    Ok(Json(json!({
        "library_id": library_id,
        "page": page,
        "per_page": per_page,
        "total": total,
        "status": status.unwrap_or("all"),
        "records": records,
    })))
}

async fn api_list_grants(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor_for_read(&state, &headers).await?;
    if !can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    Ok(Json(json!({
        "library_id": library_id,
        "grants": repo::list_library_grants(&state.db, &library_id).await?,
    })))
}

#[derive(serde::Deserialize)]
struct AddGrantBody {
    principal_id: Option<String>,
    username: Option<String>,
    display_name: Option<String>,
    #[serde(default = "default_grant_role")]
    role: String,
}

fn default_grant_role() -> String {
    "reader".to_owned()
}

async fn api_add_grant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
    Json(body): Json<AddGrantBody>,
) -> Result<Response, ApiError> {
    let actor = require_actor_for_read(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if !can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let principal_id = if let Some(id) = body.principal_id {
        id
    } else if let Some(username) = body.username {
        let account = repo::get_local_account(&state.db, &username.to_ascii_lowercase())
            .await?
            .ok_or_else(|| ApiError::not_found("principal not found"))?;
        account["principal_id"].as_str().unwrap_or_default().to_owned()
    } else if let Some(name) = body.display_name {
        sqlx::query_scalar(&state.db.sql(
            "SELECT id FROM principals WHERE kind='user' AND lower(display_name)=lower(?)",
        ))
        .bind(name)
        .fetch_optional(&state.db.pool)
        .await?
        .ok_or_else(|| ApiError::not_found("principal not found"))?
    } else {
        return Err(ApiError::bad_request(
            "principal_id, username or display_name is required",
        ));
    };
    repo::add_library_grant(
        &state.db,
        &library_id,
        &principal_id,
        &body.role,
        &actor.principal_id,
    )
    .await
    .map_err(ok_error)?;
    let display_name = repo::get_principal_display_name(&state.db, &principal_id).await;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "library_id": library_id,
            "principal_id": principal_id,
            "display_name": display_name,
            "role": body.role,
        })),
    )
        .into_response())
}

async fn api_remove_grant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((library_id, principal_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor_for_read(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if !can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    repo::remove_library_grant(&state.db, &library_id, &principal_id).await?;
    Ok(Json(json!({
        "deleted": true,
        "library_id": library_id,
        "principal_id": principal_id,
    })))
}

async fn api_library_storage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor_for_read(&state, &headers).await?;
    if !can_read(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let mut storage = repo::library_storage(&state.db, &library_id).await?;
    storage["max_record_bytes"] = json!(state.config.max_record_bytes);
    Ok(Json(storage))
}

async fn api_get_library_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor_for_read(&state, &headers).await?;
    if !can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let library = repo::library(&state.db, &library_id)
        .await?
        .ok_or_else(|| ApiError::not_found("library not found"))?;
    Ok(Json(json!({
        "library_id": library_id,
        "write_buffer_hours": library["write_buffer_hours"],
    })))
}

#[derive(serde::Deserialize)]
struct PatchSettingsBody {
    write_buffer_hours: i64,
}

async fn api_patch_library_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
    Json(body): Json<PatchSettingsBody>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor_for_read(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if !can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    if !(0..=168).contains(&body.write_buffer_hours) {
        return Err(ApiError::bad_request(
            "write_buffer_hours must be between 0 and 168",
        ));
    }
    repo::set_write_buffer_hours(&state.db, &library_id, body.write_buffer_hours).await?;
    Ok(Json(json!({
        "library_id": library_id,
        "write_buffer_hours": body.write_buffer_hours,
    })))
}

// ------------------------------------------------------------------- OAuth

fn public_base_for(state: &AppState, headers: &HeaderMap) -> String {
    state
        .config
        .public_base_url
        .as_ref()
        .map(|url| url.as_str().trim_end_matches('/').to_owned())
        .or_else(|| {
            headers
                .get(header::HOST)
                .and_then(|host| host.to_str().ok())
                .map(|host| format!("http://{host}"))
        })
        .unwrap_or_else(|| "http://127.0.0.1:8000".to_owned())
}

fn public_base(state: &AppState) -> String {
    public_base_for(state, &HeaderMap::new())
}

async fn oauth_protected_resource(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Json<Value> {
    let base = public_base_for(&state, &headers);
    Json(json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base],
        "bearer_methods_supported": ["header"],
    }))
}

async fn oauth_authorization_server(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Json<Value> {
    let base = public_base_for(&state, &headers);
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": ["mcp.read", "mcp.write"],
        "authorization_response_iss_parameter_supported": true,
        "client_id_metadata_document_supported": true,
    }))
}

fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[derive(serde::Deserialize)]
struct AuthorizeParams {
    response_type: String,
    client_id: String,
    redirect_uri: String,
    state: Option<String>,
    code_challenge: String,
    #[serde(default = "default_challenge_method")]
    code_challenge_method: String,
    resource: Option<String>,
    scope: Option<String>,
}

fn default_challenge_method() -> String {
    "S256".to_owned()
}

fn host_is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

fn redirect_allowed(state: &AppState, uri: &str) -> bool {
    const CHATGPT_STABLE: &str = "https://chatgpt.com/connector_platform_oauth_redirect";
    let raw = uri.trim();
    if raw.is_empty() || raw != uri {
        return false;
    }
    if raw == CHATGPT_STABLE {
        return true;
    }
    if state
        .config
        .mcp_oauth_redirect_uri_allowlist
        .iter()
        .any(|allowed| allowed == raw)
    {
        return true;
    }
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let scheme = url.scheme();
    if matches!(scheme, "cursor" | "vscode" | "vscode-insiders") {
        return !url.path().is_empty();
    }
    if !matches!(scheme, "http" | "https") {
        return false;
    }
    url.host_str().is_some_and(host_is_loopback)
}

fn redirect_matches(declared: &str, requested: &str) -> bool {
    let (Ok(declared), Ok(requested)) = (url::Url::parse(declared), url::Url::parse(requested)) else {
        return false;
    };
    if declared.scheme() != requested.scheme()
        || declared.host_str() != requested.host_str()
        || declared.path() != requested.path()
        || declared.query() != requested.query()
    {
        return false;
    }
    if declared.port() == requested.port() {
        return true;
    }
    // ChatGPT/Codex loopback callbacks may allocate their port at runtime.
    declared.scheme() == "http"
        && declared.port().is_none()
        && requested.port().is_some()
        && declared.host_str().is_some_and(host_is_loopback)
}

async fn client_redirect_allowed(state: &AppState, client_id: &str, redirect_uri: &str) -> bool {
    let trimmed = client_id.trim();
    if trimmed.starts_with("https://") {
        let Ok(url) = url::Url::parse(trimmed) else {
            return false;
        };
        if url.scheme() != "https"
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return false;
        }
        let Some(host) = url.host_str() else { return false };
        let host = host.to_ascii_lowercase();
        if host != "chatgpt.com" && !host.ends_with(".chatgpt.com") {
            return false;
        }
        let Ok(client) = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
        else {
            return false;
        };
        let Ok(response) = client.get(trimmed).send().await else {
            return false;
        };
        if !response.status().is_success()
            || !response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.contains("application/json"))
        {
            return false;
        }
        let Ok(body) = response.bytes().await else {
            return false;
        };
        if body.len() > 64 * 1024 {
            return false;
        }
        let Ok(metadata) = serde_json::from_slice::<Value>(&body) else {
            return false;
        };
        if metadata.get("client_id").and_then(Value::as_str) != Some(trimmed) {
            return false;
        }
        let auth_methods = metadata
            .get("token_endpoint_auth_methods_supported")
            .and_then(Value::as_array)
            .cloned()
            .or_else(|| {
                metadata
                    .get("token_endpoint_auth_method")
                    .and_then(Value::as_str)
                    .map(|method| vec![Value::String(method.to_owned())])
            })
            .unwrap_or_default();
        if !auth_methods.iter().any(|method| method.as_str() == Some("none")) {
            return false;
        }
        return metadata
            .get("redirect_uris")
            .and_then(Value::as_array)
            .is_some_and(|uris| {
                uris.iter()
                    .filter_map(Value::as_str)
                    .any(|declared| redirect_matches(declared, redirect_uri))
            });
    }
    redirect_allowed(state, redirect_uri)
}

fn authorize_resume_url(params: &AuthorizeParams) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer
        .append_pair("response_type", &params.response_type)
        .append_pair("client_id", &params.client_id)
        .append_pair("redirect_uri", &params.redirect_uri)
        .append_pair("code_challenge", &params.code_challenge)
        .append_pair("code_challenge_method", "S256");
    if let Some(state) = &params.state {
        serializer.append_pair("state", state);
    }
    if let Some(resource) = &params.resource {
        serializer.append_pair("resource", resource);
    }
    if let Some(scope) = &params.scope {
        serializer.append_pair("scope", scope);
    }
    format!("/oauth/authorize?{}", serializer.finish())
}

async fn oauth_authorize(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<AuthorizeParams>,
) -> Result<Response, ApiError> {
    // Destination validation must happen before any redirect, including errors.
    if !client_redirect_allowed(&state, &params.client_id, &params.redirect_uri).await {
        return Err(ApiError::bad_request("redirect_uri is not allowed"));
    }
    if params.response_type != "code" {
        return Ok(oauth_redirect_error(&params.redirect_uri, &params.state, "invalid_request"));
    }
    if params.code_challenge_method != "S256" {
        return Ok(oauth_redirect_error(&params.redirect_uri, &params.state, "invalid_request"));
    }
    if !valid_pkce_challenge(&params.code_challenge) {
        return Ok(oauth_redirect_error(&params.redirect_uri, &params.state, "invalid_request"));
    }
    let Some(user) = auth::session_user(&state.config, &state.db, &headers).await? else {
        return Ok(redirect(&format!(
            "/auth/login?{}",
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("next", &authorize_resume_url(&params))
                .finish()
        )));
    };
    if !repo::display_name_locked(&state.db, &user.principal_id)
        .await
        .unwrap_or(false)
    {
        let next = authorize_resume_url(&params);
        let encoded: String = url::form_urlencoded::byte_serialize(next.as_bytes()).collect();
        return Ok(redirect(&format!("/ui/me/setup/?next={encoded}")));
    }
    let code = format!("ma3c_{}", Uuid::new_v4().simple());
    let now = Utc::now();
    sqlx::query(&state.db.sql(
        "INSERT INTO mcp_oauth_auth_codes
         (code_id,code_hash,principal_id,client_id,redirect_uri,code_challenge,
          code_challenge_method,resource,scope,expires_at,created_at)
         VALUES (?,?,?,?,?,?,?,?,?,?,?)",
    ))
    .bind(format!("code_{}", Uuid::new_v4().simple()))
    .bind(sha256_hex(&code))
    .bind(&user.principal_id)
    .bind(&params.client_id)
    .bind(&params.redirect_uri)
    .bind(&params.code_challenge)
    .bind("S256")
    .bind(params.resource.clone().unwrap_or_else(|| format!("{}/mcp", public_base(&state))))
    .bind(params.scope.clone().unwrap_or_else(|| "mcp.read mcp.write".to_owned()))
    .bind((now + Duration::minutes(10)).to_rfc3339())
    .bind(now.to_rfc3339())
    .execute(&state.db.pool)
    .await?;
    let mut target = url::Url::parse(&params.redirect_uri)
        .map_err(|_| ApiError::bad_request("invalid redirect_uri"))?;
    {
        let mut query = target.query_pairs_mut();
        query.append_pair("code", &code);
        if let Some(state_param) = &params.state {
            query.append_pair("state", state_param);
        }
        query.append_pair("iss", &public_base_for(&state, &headers));
    }
    Ok(redirect(target.as_str()))
}

#[derive(serde::Deserialize)]
struct TokenBody {
    grant_type: String,
    code: String,
    redirect_uri: String,
    client_id: String,
    code_verifier: String,
    resource: Option<String>,
}

fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    (status, Json(json!({"error": error, "error_description": description}))).into_response()
}

fn valid_pkce_challenge(challenge: &str) -> bool {
    challenge.len() == 43
        && challenge
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_code_verifier(verifier: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
}

fn oauth_redirect_error(redirect_uri: &str, state: &Option<String>, error: &str) -> Response {
    match url::Url::parse(redirect_uri) {
        Ok(mut target) => {
            {
                let mut query = target.query_pairs_mut();
                query.append_pair("error", error);
                if let Some(state) = state {
                    query.append_pair("state", state);
                }
            }
            redirect(target.as_str())
        }
        Err(_) => ApiError::bad_request("invalid redirect_uri").into_response(),
    }
}

async fn oauth_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Form(body): axum::extract::Form<TokenBody>,
) -> Result<Response, ApiError> {
    if body.grant_type != "authorization_code" {
        return Ok(oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type", "grant_type must be authorization_code"));
    }
    if !valid_code_verifier(&body.code_verifier) {
        return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "invalid code_verifier"));
    }
    let Some(resource) = body.resource.clone() else {
        return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_target", "resource is required"));
    };
    let host_resource = format!("{}/mcp", public_base_for(&state, &headers));
    if resource != format!("{}/mcp", public_base(&state)) && resource != host_resource {
        return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_target", "resource does not match this server"));
    }
    let verifier_hash = base64url(&Sha256::digest(body.code_verifier.as_bytes()));
    let now = Utc::now();
    let mut transaction = state.db.pool.begin().await?;
    // One atomic guarded write claims the code. Losers of a concurrent race see
    // zero rows and receive invalid_grant instead of a lock/upgrade error.
    let consumed = sqlx::query(&state.db.sql(
        "UPDATE mcp_oauth_auth_codes SET consumed_at=?
         WHERE code_hash=? AND consumed_at IS NULL
           AND client_id=? AND redirect_uri=? AND code_challenge=?
           AND resource=? AND expires_at>?",
    ))
    .bind(now.to_rfc3339())
    .bind(sha256_hex(&body.code))
    .bind(&body.client_id)
    .bind(&body.redirect_uri)
    .bind(&verifier_hash)
    .bind(&resource)
    .bind(now.to_rfc3339())
    .execute(&mut *transaction)
    .await?;
    if consumed.rows_affected() != 1 {
        transaction.rollback().await?;
        return Ok(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "invalid or already used authorization code",
        ));
    }
    let row = sqlx::query(&state.db.sql(
        "SELECT principal_id,scope,resource FROM mcp_oauth_auth_codes WHERE code_hash=?",
    ))
    .bind(sha256_hex(&body.code))
    .fetch_one(&mut *transaction)
    .await?;
    let token = format!("ma3mcp_{}", Uuid::new_v4().simple());
    let token_id = format!("tok_{}", Uuid::new_v4().simple());
    sqlx::query(&state.db.sql(
        "INSERT INTO mcp_oauth_tokens
         (token_id,token_hash,principal_id,resource,scope,client_id,expires_at,created_at)
         VALUES (?,?,?,?,?,?,?,?)",
    ))
    .bind(&token_id)
    .bind(sha256_hex(&token))
    .bind(row.try_get::<String, _>("principal_id")?)
    .bind(row.try_get::<String, _>("resource").unwrap_or_else(|_| resource.clone()))
    .bind(row.try_get::<String, _>("scope").unwrap_or_default())
    .bind(&body.client_id)
    .bind((now + Duration::hours(1)).to_rfc3339())
    .bind(now.to_rfc3339())
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Json(json!({
        "access_token": token,
        "token_type": "Bearer",
        "expires_in": 3600,
        "scope": row.try_get::<String,_>("scope").unwrap_or_default(),
        "resource": resource,
    })).into_response())
}

// -------------------------------------------------------------------- portal

pub(crate) fn esc(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub(crate) fn page(title: &str, body: &str, actor: Option<&Actor>) -> String {
    let mut page = crate::ui::Page::new(title, body);
    page.instance_id = std::env::var("MA3_INSTANCE_ID")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    page.service_version = std::env::var("MA3_SERVICE_VERSION")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "1.0.0".to_owned());
    if let Some(actor) = actor {
        page = page.user(actor.display_name.clone(), actor.is_admin);
    }
    crate::ui::render_string("", "zh-CN", page)
}

fn normalize_next_path(value: Option<&str>) -> String {
    match value {
        Some(path) if path.starts_with('/') && !path.starts_with("//") => path.to_owned(),
        _ => "/ui/me/".to_owned(),
    }
}

fn encode_next(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

async fn local_auth_page(
    state: &AppState,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    mode: &str,
    next_path: &str,
    error: Option<&str>,
    invite_token: &str,
) -> Result<Response, ApiError> {
    let locale = crate::ui::resolve_locale(headers, query);
    let base = crate::ui::base_url(state, headers);
    let tr = |key: &str| crate::ui::tr(&locale, key, &[]);
    let is_register = mode == "register";
    let needs_owner = state.config.local_auth_enabled()
        && repo::count_local_accounts(&state.db).await.unwrap_or(0) == 0;
    let reg_open = repo::is_registration_open(&state.db, &state.config)
        .await
        .unwrap_or(true);
    let invite_ok = !invite_token.is_empty() && is_register && !needs_owner;
    let allow_register_form = !is_register || needs_owner || reg_open || invite_ok;
    let (title, subtitle, submit) = if needs_owner && is_register {
        (
            tr("setup.admin_title"),
            tr("setup.admin_lead"),
            tr("setup.admin_submit"),
        )
    } else if is_register && !reg_open && !invite_ok {
        (
            tr("auth.local.register_title"),
            tr("auth.local.registration_closed"),
            tr("auth.local.register_title"),
        )
    } else if is_register {
        (
            tr("auth.local.register_title"),
            if invite_ok {
                tr("auth.local.invite_subtitle")
            } else {
                tr("auth.local.subtitle_member")
            },
            tr("auth.local.register_title"),
        )
    } else {
        (
            tr("auth.local.login_title"),
            tr("auth.local.subtitle_login"),
            tr("auth.local.login_title"),
        )
    };
    let action = if is_register { "/auth/register" } else { "/auth/login" };
    let encoded_next = encode_next(next_path);
    let switch = if is_register && !needs_owner && (reg_open || invite_ok) {
        format!(
            r#"<p class="card-muted">{} <a href="/auth/login?next={}">{}</a></p>"#,
            esc(&tr("auth.local.have_account")),
            esc(&encoded_next),
            esc(&tr("auth.local.login_link")),
        )
    } else if !needs_owner && !(is_register && !allow_register_form) {
        format!(
            r#"<p class="card-muted">{} <a href="/auth/register?next={}">{}</a></p>"#,
            esc(&tr("auth.local.need_account")),
            esc(&encoded_next),
            esc(&tr("auth.local.register_link")),
        )
    } else {
        String::new()
    };
    let error_html = error
        .filter(|value| !value.trim().is_empty())
        .map(|value| format!(r#"<div class="alert error">{}</div>"#, esc(value)))
        .unwrap_or_default();
    let form_body = if is_register && !allow_register_form {
        format!(
            r#"<p class="card-muted">{}</p><p><a class="btn primary" href="/auth/login?next={}">{}</a></p>"#,
            esc(&tr("auth.local.registration_closed_help")),
            esc(&encoded_next),
            esc(&tr("auth.local.login_link")),
        )
    } else {
        let display_field = if is_register {
            format!(
                r#"<label style="display:block;margin:12px 0 4px;">{}</label>
        <input name="display_name" type="text" maxlength="32" placeholder="{}" style="width:100%;max-width:360px;" />"#,
                esc(&tr("auth.local.display_name")),
                esc(&tr("auth.local.display_name_hint")),
            )
        } else {
            String::new()
        };
        let invite_hidden = if is_register && !invite_token.is_empty() {
            format!(
                r#"<input type="hidden" name="invite" value="{}" />"#,
                esc(invite_token)
            )
        } else {
            String::new()
        };
        let confirm_field = if is_register {
            format!(
                r#"<label style="display:block;margin:12px 0 4px;">{}</label>
        <input name="password_confirm" type="password" autocomplete="new-password" required style="width:100%;max-width:360px;" />"#,
                esc(&tr("auth.local.password_confirm")),
            )
        } else {
            String::new()
        };
        let autocomplete = if is_register { "new-password" } else { "current-password" };
        format!(
            r#"<form method="post" action="{action}">
        <input type="hidden" name="next" value="{next}" />
        {invite_hidden}
        <label style="display:block;margin:12px 0 4px;">{username_label}</label>
        <input name="username" type="text" required autocomplete="username" style="width:100%;max-width:360px;" />
        <label style="display:block;margin:12px 0 4px;">{password_label}</label>
        <input name="password" type="password" autocomplete="{autocomplete}" required minlength="8" maxlength="200" style="width:100%;max-width:360px;" />
        {confirm_field}
        {display_field}
        <div class="actions" style="margin-top:16px;">
          <button type="submit" class="btn primary">{submit}</button>
        </div>
      </form>
      {switch}"#,
            action = esc(action),
            next = esc(next_path),
            invite_hidden = invite_hidden,
            username_label = esc(&tr("auth.local.username")),
            password_label = esc(&tr("auth.local.password")),
            autocomplete = autocomplete,
            confirm_field = confirm_field,
            display_field = display_field,
            submit = esc(&submit),
            switch = switch,
        )
    };
    let body = format!(
        r#"
  <div class="card" style="margin-top:24px;max-width:480px;">
    <div class="card-header"><h1 style="margin:0;font-size:20px;">{}</h1></div>
    <div class="card-body">
      <p class="card-muted">{}</p>
      {}
      {}
    </div>
  </div>"#,
        esc(&title),
        esc(&subtitle),
        error_html,
        form_body,
    );
    let page = crate::ui::Page::new(title, body)
        .minimal()
        .brand(format!("{base}/ui/home/"));
    crate::ui::render(state, headers, query, page)
}

async fn portal_root(State(state): State<AppState>) -> Response {
    if state.config.local_auth_enabled() && repo::count_local_accounts(&state.db).await.unwrap_or(0) == 0 {
        return redirect("/ui/setup/");
    }
    redirect("/ui/home/")
}

async fn portal_home(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Html<String>, ApiError> {
    if state.config.local_auth_enabled() && repo::count_local_accounts(&state.db).await.unwrap_or(0) == 0 {
        return Ok(Html(page(
            "Welcome",
            r#"<div class="card"><h2>Welcome to ma3</h2><p>This instance is not configured yet.</p><p><a class="btn primary" href="/ui/setup/">Start setup</a></p><p class="muted">Agents can discover the server at <a href="/mcp/info">/mcp/info</a>.</p></div>"#,
            None,
        )));
    }
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(Html(page("Login", r#"<p><a class="btn" href="/auth/login">Login</a></p>"#, None)));
    }
    let libraries = repo::list_libraries(&state.db, &actor.principal_id).await?;
    let rows = libraries
        .iter()
        .map(|library| {
            format!(
                r#"<tr><td><a href="/ui/libraries/{}">{}</a></td><td>{}</td><td>{}</td></tr>"#,
                esc(library["library_id"].as_str().unwrap_or_default()),
                esc(library["name"].as_str().unwrap_or_default()),
                esc(library["visibility"].as_str().unwrap_or_default()),
                esc(library["kind"].as_str().unwrap_or_default())
            )
        })
        .collect::<String>();
    Ok(Html(page(
        "Home",
        &format!(
            r#"<div class="card"><h2>Welcome, {}</h2><p class="muted">Plan: {}</p></div>
<div class="card"><h2>Libraries</h2><table><thead><tr><th>Name</th><th>Visibility</th><th>Kind</th></tr></thead><tbody>{rows}</tbody></table></div>"#,
            esc(&actor.display_name),
            esc(&repo::principal_plan_code(&state.db, &actor.principal_id).await)
        ),
        Some(&actor),
    )))
}

async fn portal_libraries(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if state.config.local_auth_enabled() && repo::count_local_accounts(&state.db).await.unwrap_or(0) == 0 {
        return Ok(redirect("/ui/setup/"));
    }
    Ok(portal_home(State(state), headers).await?.into_response())
}

async fn portal_library(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
) -> Result<Html<String>, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(Html(page("Login", r#"<p><a class="btn" href="/auth/login">Login</a></p>"#, None)));
    }
    if !can_read(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let library = repo::library(&state.db, &library_id)
        .await?
        .ok_or_else(|| ApiError::not_found("library not found"))?;
    let (records, total) =
        repo::list_library_records(&state.db, &library_id, Some("active"), 50, 0).await?;
    let rows = records
        .iter()
        .map(|record| {
            format!(
                r#"<tr><td><a href="/ui/records/{}">{}</a></td><td>{}</td><td>{}</td></tr>"#,
                esc(record["id"].as_str().unwrap_or_default()),
                esc(record["problem"].as_str().unwrap_or_default()),
                esc(record["outcome"].as_str().unwrap_or_default()),
                esc(record["created_at"].as_str().unwrap_or_default())
            )
        })
        .collect::<String>();
    Ok(Html(page(
        library["name"].as_str().unwrap_or("Library"),
        &format!(
            r#"<div class="card"><p class="muted">{} · {} · {}</p><p>{} active record(s) shown ({} total).</p></div>
<div class="card"><table><thead><tr><th>Problem</th><th>Outcome</th><th>Created</th></tr></thead><tbody>{rows}</tbody></table></div>"#,
            esc(&library_id),
            esc(library["visibility"].as_str().unwrap_or_default()),
            esc(library["kind"].as_str().unwrap_or_default()),
            records.len(),
            total
        ),
        Some(&actor),
    )))
}

async fn record_payload(state: &AppState, record_id: &str) -> Result<Value, ApiError> {
    let column = if state.config.database_backend() == "postgresql" {
        "payload_json::text"
    } else {
        "payload_json"
    };
    let raw: Option<String> = sqlx::query_scalar(&state.db.sql(&format!(
        "SELECT {column} FROM records WHERE id=?"
    )))
    .bind(record_id)
    .fetch_optional(&state.db.pool)
    .await?
    .flatten();
    Ok(raw
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_else(|| json!({})))
}

async fn ensure_record_readable(
    state: &AppState,
    actor: &Actor,
    record_id: &str,
) -> Result<Value, ApiError> {
    let row = sqlx::query(&state.db.sql(
        "SELECT id,library_id,case_id,status,problem,outcome,result_summary,created_at,created_by
         FROM records WHERE id=?",
    ))
    .bind(record_id)
    .fetch_optional(&state.db.pool)
    .await?
    .ok_or_else(|| ApiError::not_found("record not found"))?;
    let library_id: String = row.try_get("library_id")?;
    let status: String = row.try_get("status")?;
    let created_by: Option<String> = row.try_get("created_by").ok().flatten();
    let owner = created_by.as_deref() == Some(actor.principal_id.as_str());
    if status != "active" && !owner && !actor.is_admin {
        return Err(ApiError::not_found("record not found"));
    }
    if !can_read(state, actor, &library_id).await? && !owner {
        return Err(ApiError::not_found("record not found"));
    }
    Ok(json!({
        "id": row.try_get::<String,_>("id").unwrap_or_default(),
        "library_id": library_id,
        "case_id": row.try_get::<Option<String>,_>("case_id").ok().flatten(),
        "status": status,
        "problem": row.try_get::<String,_>("problem").unwrap_or_default(),
        "outcome": row.try_get::<String,_>("outcome").unwrap_or_default(),
        "result_summary": row.try_get::<String,_>("result_summary").unwrap_or_default(),
        "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
        "created_by": created_by,
    }))
}

async fn portal_record(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(record_id): Path<String>,
) -> Result<Html<String>, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(Html(page("Login", r#"<p><a class="btn" href="/auth/login">Login</a></p>"#, None)));
    }
    let record = ensure_record_readable(&state, &actor, &record_id).await?;
    let payload = record_payload(&state, &record_id).await?;
    Ok(Html(page(
        "Record",
        &format!(
            r#"<div class="card"><p class="muted">{} · {}</p><h2>{}</h2><p><strong>Outcome:</strong> {}</p><p><strong>Summary:</strong> {}</p><pre>{}</pre></div>"#,
            esc(&record_id),
            esc(record["status"].as_str().unwrap_or_default()),
            esc(record["problem"].as_str().unwrap_or_default()),
            esc(record["outcome"].as_str().unwrap_or_default()),
            esc(record["result_summary"].as_str().unwrap_or_default()),
            esc(&serde_json::to_string_pretty(&payload).unwrap_or_default())
        ),
        Some(&actor),
    )))
}

// -------------------------------------------------------------- client bundle

async fn client_manifest(State(state): State<AppState>) -> Json<Value> {
    const FILES: &[(&str, &str)] = &[
        ("agent-onboarding.md", "/client/agent-onboarding.md"),
        ("connect.md", "/client/connect.md"),
        ("templates/ma3-agent-policy.mdc", "/client/templates/ma3-agent-policy.mdc"),
        ("templates/ma3-client.env.example", "/client/templates/ma3-client.env.example"),
        ("skills/ma3/SKILL.md", "/client/skills/ma3/SKILL.md"),
        ("mcp-tools.json", "/client/mcp-tools.json"),
        ("scripts/sync_ma3_client.sh", "/client/scripts/sync_ma3_client.sh"),
        ("scripts/sync_ma3_client.py", "/client/scripts/sync_ma3_client.py"),
        ("lib/ma3_sync_core.py", "/client/lib/ma3_sync_core.py"),
    ];
    let mut files = Vec::new();
    for (path, url) in FILES {
        let bytes = if *path == "mcp-tools.json" {
            crate::mcp::tools_document_bytes()
        } else {
            match tokio::fs::read(state.config.client_dir.join(path)).await {
                Ok(bytes) => bytes,
                Err(_) => Vec::new(),
            }
        };
        let digest = Sha256::digest(&bytes);
        let mut sha = String::with_capacity(64);
        for byte in digest {
            use std::fmt::Write;
            let _ = write!(sha, "{byte:02x}");
        }
        files.push(json!({
            "path": path,
            "url": url,
            "sha256": sha,
            "size": bytes.len(),
        }));
    }
    Json(json!({
        "skill_bundle_version": state.config.skill_version,
        "tool_schema_version": crate::mcp::TOOL_SCHEMA_VERSION,
        "sync_tooling_version": "1.0.0",
        "min_skill_bundle_version": state.config.min_client_version,
        "min_tool_schema_version": "ma3.mcp.v1",
        "recommended_skill_bundle_version": state.config.recommended_client_version,
        "service_version": state.config.service_version,
        "client_state_path": ".ma3/ma3-client.json",
        "client_config_template": "/client/templates/ma3-client.env.example",
        "sync_command": "bash \"${MA3_BIN_DIR:-$HOME/.ma3/bin}/sync_ma3_client.sh\" sync",
        "files": files,
        "min_client_version": state.config.min_client_version,
        "recommended_client_version": state.config.recommended_client_version,
    }))
}

async fn client_rust_manifest(State(state): State<AppState>) -> Json<Value> {
    let dist = std::env::var("MA3_RUST_DIST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("code/rust/dist"));
    let mut artifacts = Vec::new();
    if let Ok(mut entries) = tokio::fs::read_dir(&dist).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let target = entry.file_name().to_string_lossy().to_string();
            if target.starts_with('.') {
                continue;
            }
            let candidates = [entry.path().join("ma3"), entry.path().join("ma3.exe")];
            for binary in candidates {
                let Ok(bytes) = tokio::fs::read(&binary).await else { continue };
                let digest = Sha256::digest(&bytes);
                let mut sha = String::with_capacity(64);
                for byte in digest {
                    use std::fmt::Write;
                    let _ = write!(sha, "{byte:02x}");
                }
                let filename = binary.file_name().and_then(|name| name.to_str()).unwrap_or("ma3");
                artifacts.push(json!({
                    "target": target,
                    "url": format!("/client/rust/{target}/{filename}"),
                    "sha256": sha,
                    "size": bytes.len(),
                    "kind": "binary",
                }));
                break;
            }
        }
    }
    artifacts.sort_by(|a, b| a["target"].as_str().cmp(&b["target"].as_str()));
    Json(json!({
        "service_version": state.config.service_version,
        "tool_schema_version": crate::mcp::TOOL_SCHEMA_VERSION,
        "skill_bundle_version": state.config.skill_version,
        "runtime": "rust",
        "artifacts": artifacts,
    }))
}

async fn client_rust_manifest_txt(State(_state): State<AppState>) -> Response {
    let dist = std::env::var("MA3_RUST_DIST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("code/rust/dist"));
    let mut lines = String::new();
    if let Ok(mut entries) = tokio::fs::read_dir(&dist).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let target = entry.file_name().to_string_lossy().to_string();
            if target.starts_with('.') { continue; }
            let binary = entry.path().join("ma3");
            let Ok(bytes) = tokio::fs::read(&binary).await else { continue };
            let digest = Sha256::digest(&bytes);
            let mut sha = String::with_capacity(64);
            for byte in digest {
                use std::fmt::Write;
                let _ = write!(sha, "{byte:02x}");
            }
            lines.push_str(&format!("{target} /client/rust/{target}/ma3 {sha}\n"));
        }
    }
    (StatusCode::OK, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], lines).into_response()
}

async fn client_rust_file(
    State(_state): State<AppState>,
    Path(path): Path<String>,
) -> Result<Response, ApiError> {
    let dist = std::env::var("MA3_RUST_DIST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("code/rust/dist"));
    let safe = !path.contains("..") && !path.starts_with('/') && !path.contains('\\');
    if !safe {
        return Err(ApiError::not_found("artifact not found"));
    }
    let root = tokio::fs::canonicalize(&dist)
        .await
        .map_err(|_| ApiError::not_found("artifact not found"))?;
    let file = tokio::fs::canonicalize(dist.join(&path))
        .await
        .map_err(|_| ApiError::not_found("artifact not found"))?;
    if !file.starts_with(&root) {
        return Err(ApiError::not_found("artifact not found"));
    }
    let bytes = tokio::fs::read(&file)
        .await
        .map_err(|_| ApiError::not_found("artifact not found"))?;
    let content_type = if path.ends_with(".json") {
        "application/json"
    } else if path.ends_with(".tar.gz") {
        "application/gzip"
    } else {
        "application/octet-stream"
    };
    Ok((StatusCode::OK, [(header::CONTENT_TYPE, content_type)], bytes).into_response())
}

async fn client_file(
    State(state): State<AppState>,
    Path(path): Path<String>,
) -> Result<Response, ApiError> {
    let safe = !path.contains("..") && !path.starts_with('/');
    if !safe {
        return Err(ApiError::not_found("file not found"));
    }
    let root = &state.config.client_dir;
    let file = root.join(&path);
    let Ok(canonical_root) = tokio::fs::canonicalize(root).await else {
        return Err(ApiError::not_found("file not found"));
    };
    let Ok(canonical) = tokio::fs::canonicalize(&file).await else {
        return Err(ApiError::not_found("file not found"));
    };
    if !canonical.starts_with(&canonical_root) {
        return Err(ApiError::not_found("file not found"));
    }
    let bytes = tokio::fs::read(&canonical)
        .await
        .map_err(|_| ApiError::not_found("file not found"))?;
    let content_type = match canonical.extension().and_then(|ext| ext.to_str()) {
        Some("json") => "application/json",
        Some("md") => "text/markdown; charset=utf-8",
        Some("sh") => "text/x-shellscript; charset=utf-8",
        Some("py") => "text/x-python; charset=utf-8",
        Some("mdc") => "text/markdown; charset=utf-8",
        _ => "application/octet-stream",
    };
    Ok((StatusCode::OK, [(header::CONTENT_TYPE, content_type)], bytes).into_response())
}

pub async fn publish_due_buffered(state: &AppState) -> anyhow::Result<usize> {
    let now = Utc::now().to_rfc3339();
    let rows = sqlx::query(&state.db.sql(
        "SELECT id FROM records WHERE status='buffered' AND publish_at IS NOT NULL AND publish_at<=?",
    ))
    .bind(&now)
    .fetch_all(&state.db.pool)
    .await?;
    let mut published = 0usize;
    for row in rows {
        let id: String = row.try_get("id")?;
        let result = sqlx::query(&state.db.sql(
            "UPDATE records SET status='active',publish_at=NULL WHERE id=? AND status='buffered'",
        ))
        .bind(&id)
        .execute(&state.db.pool)
        .await?;
        if result.rows_affected() == 1 {
            sqlx::query(&state.db.sql(
                "UPDATE record_search_index SET status='active',updated_at=? WHERE record_id=?",
            ))
            .bind(&now)
            .bind(&id)
            .execute(&state.db.pool)
            .await?;
            published += 1;
        }
    }
    Ok(published)
}

pub async fn serve(config: Config) -> anyhow::Result<()> {
    let state = build_state(config).await?;
    if state.config.local_auth && state.config.bootstrap_selfhost {
        bootstrap_selfhost(&state).await?;
    }
    let app = router(state.clone());

    let publisher = {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                if let Err(error) = publish_due_buffered(&state).await {
                    tracing::warn!(error = %error, "buffer publish loop failed");
                }
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        })
    };
    let billing = {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                if let Err(error) = crate::management::billing_maintenance(&state).await {
                    tracing::warn!(error = ?error, "billing maintenance failed");
                }
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        })
    };
    let outbox = {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                if !state.config.disable_embeddings && state.config.embedding_api_key.is_some() {
                    if let Ok(service) = ReembeddingService::new(&state.config, state.db.clone()) {
                        match service.process_outbox(50).await {
                            Ok(processed) if processed > 0 => {
                                tracing::info!(processed, "embedding outbox drained")
                            }
                            Ok(_) => {}
                            Err(error) => tracing::warn!(error = %error, "embedding outbox failed"),
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        })
    };

    let listener = tokio::net::TcpListener::bind(state.config.listen).await?;
    tracing::info!(listen = %state.config.listen, "ma3 listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    publisher.abort();
    billing.abort();
    outbox.abort();
    Ok(())
}

async fn bootstrap_selfhost(state: &AppState) -> anyhow::Result<()> {
    // Mirrors the Python bootstrap: only when no local account owns a non-bootstrap key.
    let accounts = repo::count_local_accounts(&state.db).await?;
    if accounts == 0 {
        return Ok(());
    }
    let already = repo::admin_has_non_bootstrap_key(&state.db, &state.config).await?;
    if already {
        return Ok(());
    }
    let row = sqlx::query(&state.db.sql(
        "SELECT principal_id,display_name FROM principals WHERE id=?",
    ))
    .bind(&state.config.bootstrap_principal_id)
    .fetch_optional(&state.db.pool)
    .await?;
    let Some(row) = row else { return Ok(()) };
    let principal_id: String = row.try_get("principal_id")?;
    let display_name: String = row.try_get("display_name")?;
    let label = "self-host bootstrap";
    let plaintext = auth::new_plaintext_key();
    let key_id = "key_selfhost_bootstrap";
    let exists: Option<String> = sqlx::query_scalar(&state.db.sql("SELECT key_id FROM api_keys WHERE key_id=?"))
        .bind(key_id)
        .fetch_optional(&state.db.pool)
        .await?;
    if exists.is_some() {
        return Ok(());
    }
    sqlx::query(&state.db.sql(
        "INSERT INTO api_keys(key_id,key_hash,key_prefix,key_ciphertext,principal_id,label,created_at,created_by)
         VALUES (?,?,?,?,?,?,?,?)",
    ))
    .bind(key_id)
    .bind(auth::hash_api_key(&plaintext))
    .bind(auth::key_prefix(&plaintext))
    .bind(auth::encrypt_secret(&state.config.api_key_encryption_secret, &plaintext)?)
    .bind(&principal_id)
    .bind(label)
    .bind(Utc::now().to_rfc3339())
    .bind(&principal_id)
    .execute(&state.db.pool)
    .await?;
    let personal = repo::ensure_personal_library(&state.db, &principal_id, &display_name, None).await?;
    for library_id in [personal["library_id"].as_str().unwrap_or_default(), crate::schema::DEFAULT_LIBRARY_ID] {
        sqlx::query(&state.db.sql(
            "INSERT INTO api_key_grants(key_id,library_id,role) VALUES (?,?,'admin')
             ON CONFLICT(key_id,library_id) DO UPDATE SET role='admin'",
        ))
        .bind(key_id)
        .bind(library_id)
        .execute(&state.db.pool)
        .await?;
    }
    let path = std::path::Path::new("./data/bootstrap_api_key.txt");
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.ok();
    }
    tokio::fs::write(path, format!("{plaintext}\n")).await.ok();
    tracing::info!(key_id, "self-host bootstrap API key written");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.ok();
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
