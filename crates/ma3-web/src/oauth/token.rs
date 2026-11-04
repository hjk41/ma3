//! `POST /oauth/token` (authorization_code + refresh_token) and `/oauth/revoke`.

use axum::Json;
use axum::extract::{Form, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use ma3_app::account;
use ma3_app::context::AppCtx;
use serde::Deserialize;
use serde_json::json;

use super::{app_error, oauth_error};

#[derive(Debug, Default, Deserialize)]
pub struct TokenRequest {
    #[serde(default)]
    pub grant_type: String,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub redirect_uri: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub code_verifier: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub resource: Option<String>,
}

fn token_response(tokens: account::oauth::TokenSet) -> Response {
    let mut response = Json(json!({
        "access_token": tokens.access_token,
        "token_type": "Bearer",
        "expires_in": tokens.expires_in,
        "refresh_token": tokens.refresh_token,
        "scope": tokens.scope,
        "resource": tokens.resource,
    }))
    .into_response();
    response.headers_mut().insert(
        "cache-control",
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
        .headers_mut()
        .insert("pragma", axum::http::HeaderValue::from_static("no-cache"));
    response
}

/// `POST /oauth/token`.
pub async fn token(State(ctx): State<AppCtx>, Form(form): Form<TokenRequest>) -> Response {
    let resource = form
        .resource
        .clone()
        .unwrap_or_else(|| account::oauth::mcp_resource(&ctx));
    match form.grant_type.as_str() {
        "authorization_code" => {
            let (Some(code), Some(redirect_uri), Some(client_id), Some(code_verifier)) = (
                form.code.as_deref(),
                form.redirect_uri.as_deref(),
                form.client_id.as_deref(),
                form.code_verifier.as_deref(),
            ) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "code, redirect_uri, client_id and code_verifier are required",
                );
            };
            match account::oauth::exchange_authorization_code(
                &ctx,
                code,
                redirect_uri,
                client_id,
                code_verifier,
                &resource,
            )
            .await
            {
                Ok(tokens) => token_response(tokens),
                Err(error) => app_error(error),
            }
        }
        "refresh_token" => {
            let (Some(refresh_token), Some(client_id)) =
                (form.refresh_token.as_deref(), form.client_id.as_deref())
            else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "refresh_token and client_id are required",
                );
            };
            match account::oauth::exchange_refresh_token(&ctx, refresh_token, client_id, &resource)
                .await
            {
                Ok(tokens) => token_response(tokens),
                Err(error) => app_error(error),
            }
        }
        _ => oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "grant_type must be authorization_code or refresh_token",
        ),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct RevokeRequest {
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub token_type_hint: Option<String>,
}

/// `POST /oauth/revoke` — always returns 200 for unknown tokens (RFC 7009).
pub async fn revoke(State(ctx): State<AppCtx>, Form(form): Form<RevokeRequest>) -> Response {
    if !form.token.is_empty()
        && let Err(error) = account::oauth::revoke_token(&ctx, &form.token).await
    {
        tracing::error!(error = %error, "OAuth token revocation failed");
    }
    StatusCode::OK.into_response()
}
