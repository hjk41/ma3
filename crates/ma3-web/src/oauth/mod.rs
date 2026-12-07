//! OAuth authorization server: metadata, CIMD/DCR, authorize, token and revoke.

pub mod authorize;
pub(crate) mod client;
pub mod token;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use serde_json::{Value, json};

use client::RegistrationRequest;

pub(crate) fn base(ctx: &AppCtx) -> String {
    ctx.config
        .public_base_url
        .as_str()
        .trim_end_matches('/')
        .to_owned()
}

pub(crate) fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    let mut response = (
        status,
        Json(json!({"error": error, "error_description": description})),
    )
        .into_response();
    response.headers_mut().insert(
        "cache-control",
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

/// Map an application error from the OAuth services to a protocol error.
pub(crate) fn app_error(error: AppError) -> Response {
    match error {
        AppError::InvalidState(message) => {
            let (code, description) = message
                .split_once(':')
                .map(|(code, description)| (code.trim(), description.trim()))
                .unwrap_or(("invalid_grant", message.as_str()));
            let code = match code {
                "invalid_target" | "invalid_request" => code,
                _ => "invalid_grant",
            };
            oauth_error(StatusCode::BAD_REQUEST, code, description)
        }
        other => {
            tracing::error!(error = %other, "OAuth request failed");
            oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "unexpected error",
            )
        }
    }
}

pub(crate) fn redirect_error(redirect_uri: &str, state: Option<&str>, error: &str) -> Response {
    let Ok(mut target) = url::Url::parse(redirect_uri) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "invalid redirect_uri",
        );
    };
    {
        let mut query = target.query_pairs_mut();
        query.append_pair("error", error);
        if let Some(state) = state {
            query.append_pair("state", state);
        }
    }
    axum::response::Redirect::to(target.as_str()).into_response()
}

/// Endpoints mounted at their well-known and OAuth paths.
pub fn router() -> Router<AppCtx> {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(authorization_server),
        )
        .route("/oauth/register", post(register_client))
        .route(
            "/oauth/authorize",
            get(authorize::authorize).post(authorize::approve),
        )
        .route("/oauth/token", post(token::token))
        .route("/oauth/revoke", post(token::revoke))
}

/// Granular and full-access OAuth scopes offered on the MCP resource.
pub const SUPPORTED_SCOPES: &[&str] = &["ma3:read", "ma3:write", "ma3"];

async fn protected_resource(State(ctx): State<AppCtx>) -> Json<Value> {
    let base = base(&ctx);
    Json(json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base],
        "bearer_methods_supported": ["header"],
        "scopes_supported": SUPPORTED_SCOPES,
        "resource_name": "ma3",
        "resource_documentation": format!("{base}/docs"),
    }))
}

async fn authorization_server(State(ctx): State<AppCtx>) -> Json<Value> {
    let base = base(&ctx);
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "registration_endpoint": format!("{base}/oauth/register"),
        "revocation_endpoint": format!("{base}/oauth/revoke"),
        "service_documentation": format!("{base}/docs"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": SUPPORTED_SCOPES,
        "authorization_response_iss_parameter_supported": true,
        "client_id_metadata_document_supported": true,
    }))
}

async fn register_client(Json(request): Json<RegistrationRequest>) -> Response {
    match client::register(&request) {
        Ok(value) => (StatusCode::CREATED, Json(value)).into_response(),
        Err(message) => oauth_error(StatusCode::BAD_REQUEST, "invalid_client_metadata", &message),
    }
}
