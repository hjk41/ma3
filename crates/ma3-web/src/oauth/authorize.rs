//! `GET/POST /oauth/authorize` and the consent page.

use axum::extract::{Form, OriginalUri, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use ma3_app::account;
use ma3_app::actor::Credential;
use ma3_app::context::AppCtx;
use ma3_app::spaces::{self, ResolvedSpace};
use ma3_core::model::SpaceKind;
use serde::Deserialize;

use super::client::{self, ClientInfo};
use super::redirect_error;
use crate::middleware::AuthContext;
use crate::middleware::cookies;

#[derive(Debug, Clone, Deserialize)]
pub struct AuthorizeParams {
    #[serde(default)]
    pub response_type: Option<String>,
    pub client_id: String,
    pub redirect_uri: String,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub code_challenge: Option<String>,
    #[serde(default)]
    pub code_challenge_method: Option<String>,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

struct Validated {
    client: ClientInfo,
    resource: String,
    scope: String,
}

fn invalid_challenge(challenge: &str) -> bool {
    challenge.len() != 43
        || !challenge
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[allow(clippy::result_large_err)]
async fn validate(ctx: &AppCtx, params: &AuthorizeParams) -> Result<Validated, Response> {
    let state = params.state.as_deref();
    let client = client::resolve(&params.client_id, &params.redirect_uri)
        .await
        .map_err(|message| {
            super::oauth_error(StatusCode::BAD_REQUEST, "invalid_request", &message)
        })?;

    if params.response_type.as_deref() != Some("code") {
        return Err(redirect_error(
            &params.redirect_uri,
            state,
            "unsupported_response_type",
        ));
    }
    if params.code_challenge_method.as_deref() != Some("S256") {
        return Err(redirect_error(
            &params.redirect_uri,
            state,
            "invalid_request",
        ));
    }
    let Some(challenge) = params.code_challenge.as_deref() else {
        return Err(redirect_error(
            &params.redirect_uri,
            state,
            "invalid_request",
        ));
    };
    if invalid_challenge(challenge) {
        return Err(redirect_error(
            &params.redirect_uri,
            state,
            "invalid_request",
        ));
    }

    let expected_resource = account::oauth::mcp_resource(ctx);
    if let Some(resource) = params.resource.as_deref()
        && resource != expected_resource
    {
        return Err(redirect_error(
            &params.redirect_uri,
            state,
            "invalid_target",
        ));
    }

    let scope = match params.scope.as_deref().map(str::trim) {
        None | Some("") => "ma3".to_owned(),
        Some(raw) => {
            let tokens: Vec<&str> = raw.split_whitespace().collect();
            if tokens
                .iter()
                .any(|token| !super::SUPPORTED_SCOPES.contains(token))
            {
                return Err(redirect_error(&params.redirect_uri, state, "invalid_scope"));
            }
            tokens.join(" ")
        }
    };

    Ok(Validated {
        client,
        resource: params.resource.clone().unwrap_or(expected_resource),
        scope,
    })
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn consent_page(
    params: &AuthorizeParams,
    validated: &Validated,
    csrf: &str,
    default_spaces: &[ResolvedSpace],
    selected: Option<&str>,
) -> String {
    let host = url::Url::parse(&params.redirect_uri)
        .ok()
        .and_then(|url| url.host_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| params.redirect_uri.clone());
    let mut hidden = String::new();
    for (name, value) in [
        (
            "response_type",
            params
                .response_type
                .clone()
                .unwrap_or_else(|| "code".into()),
        ),
        ("client_id", params.client_id.clone()),
        ("redirect_uri", params.redirect_uri.clone()),
        ("state", params.state.clone().unwrap_or_default()),
        (
            "code_challenge",
            params.code_challenge.clone().unwrap_or_default(),
        ),
        (
            "code_challenge_method",
            params
                .code_challenge_method
                .clone()
                .unwrap_or_else(|| "S256".into()),
        ),
        ("resource", validated.resource.clone()),
        ("scope", validated.scope.clone()),
        ("_csrf", csrf.to_owned()),
    ] {
        hidden.push_str(&format!(
            "<input type=\"hidden\" name=\"{}\" value=\"{}\">",
            escape(name),
            escape(&value)
        ));
    }
    let mut options = String::new();
    for space in default_spaces {
        let id = escape(space.ctx.id.as_str());
        let label = escape(&space.display_name);
        let checked = if selected == Some(space.ctx.id.as_str()) {
            " selected"
        } else {
            ""
        };
        options.push_str(&format!("<option value=\"{id}\"{checked}>{label}</option>"));
    }
    let required = if default_spaces
        .iter()
        .any(|space| space.ctx.kind == SpaceKind::Org)
    {
        " required"
    } else {
        ""
    };
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>Authorize {client}</title></head><body><main>\
         <h1>Authorize {client}</h1>\
         <p><strong>{client}</strong> wants to access your ma3 account.</p>\
         <p>It will be redirected to <code>{host}</code>.</p>\
         <form method=\"post\" action=\"/oauth/authorize\">{hidden}\
         <p><label for=\"default-space\">Default write space</label><br>\
         <select id=\"default-space\" name=\"default_space\"{required}>{options}</select></p>\
         <p><button type=\"submit\">Approve</button></p></form>\
         <p><a href=\"/\">Cancel</a></p></main></body></html>",
        client = escape(&validated.client.client_name),
        host = escape(&host),
    )
}

fn pick_default(spaces: &[ResolvedSpace], grant_default: Option<&str>) -> Option<String> {
    grant_default
        .filter(|id| spaces.iter().any(|space| space.ctx.id.as_str() == *id))
        .map(ToOwned::to_owned)
        .or_else(|| {
            spaces
                .iter()
                .find(|space| space.ctx.kind == SpaceKind::Org)
                .or_else(|| {
                    spaces
                        .iter()
                        .find(|space| space.ctx.kind == SpaceKind::Personal)
                })
                .map(|space| space.ctx.id.to_string())
        })
}

/// `GET /oauth/authorize` — require a session, then show consent.
pub async fn authorize(
    State(ctx): State<AppCtx>,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    Query(params): Query<AuthorizeParams>,
    auth: AuthContext,
) -> Response {
    let validated = match validate(&ctx, &params).await {
        Ok(validated) => validated,
        Err(response) => return response,
    };

    let Some(actor) = auth.0 else {
        return login_redirect(&uri);
    };
    if !matches!(actor.credential, Credential::Session { .. }) {
        return login_redirect(&uri);
    }
    let Some(session_id) = cookies::read(&headers, account::SESSION_COOKIE_NAME) else {
        return login_redirect(&uri);
    };
    let Ok(Some(session)) = account::sessions::load_session(&ctx, &session_id).await else {
        return login_redirect(&uri);
    };

    let default_spaces = match spaces::writable_private_spaces(&ctx, &actor).await {
        Ok(spaces) => spaces,
        Err(error) => return super::app_error(error),
    };
    let grant_default =
        account::oauth::grant_default_space(&ctx, actor.user_id(), &validated.client.client_id)
            .await
            .ok()
            .flatten();
    let selected = pick_default(&default_spaces, grant_default.as_deref());
    Html(consent_page(
        &params,
        &validated,
        &session.csrf_token,
        &default_spaces,
        selected.as_deref(),
    ))
    .into_response()
}

fn login_redirect(uri: &axum::http::Uri) -> Response {
    let next = uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("/oauth/authorize");
    Redirect::to(&format!("/auth/login?next={}", encode(next))).into_response()
}

#[derive(Debug, Deserialize)]
pub struct ApproveForm {
    #[serde(default)]
    pub response_type: Option<String>,
    pub client_id: String,
    pub redirect_uri: String,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub code_challenge: Option<String>,
    #[serde(default)]
    pub code_challenge_method: Option<String>,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub default_space: Option<String>,
    #[serde(default, rename = "_csrf")]
    pub csrf: String,
}

impl From<ApproveForm> for AuthorizeParams {
    fn from(form: ApproveForm) -> Self {
        Self {
            response_type: form.response_type,
            client_id: form.client_id,
            redirect_uri: form.redirect_uri,
            state: form.state,
            code_challenge: form.code_challenge,
            code_challenge_method: form.code_challenge_method,
            resource: form.resource,
            scope: form.scope,
        }
    }
}

/// `POST /oauth/authorize` — create/reuse the grant and issue a code.
pub async fn approve(
    State(ctx): State<AppCtx>,
    headers: axum::http::HeaderMap,
    Form(form): Form<ApproveForm>,
) -> Response {
    let default_space = form.default_space.clone();
    let params: AuthorizeParams = form.into();
    let validated = match validate(&ctx, &params).await {
        Ok(validated) => validated,
        Err(response) => return response,
    };

    let Some(session_id) = cookies::read(&headers, account::SESSION_COOKIE_NAME) else {
        return (StatusCode::UNAUTHORIZED, "session required").into_response();
    };
    let Ok(Some(actor)) = account::authenticate_session(&ctx, &session_id).await else {
        return (StatusCode::UNAUTHORIZED, "session required").into_response();
    };

    let grant = match account::oauth::find_or_create_grant(
        &ctx,
        actor.user_id(),
        &validated.client.client_id,
        Some(&validated.client.client_name),
        &validated.scope,
    )
    .await
    {
        Ok(grant) => grant,
        Err(error) => return super::app_error(error),
    };
    if let Err(error) = account::oauth::set_grant_default_space(
        &ctx,
        actor.user_id(),
        &grant.id,
        default_space.as_deref(),
    )
    .await
    {
        return super::app_error(error);
    }

    let Some(challenge) = params.code_challenge.as_deref() else {
        return (StatusCode::BAD_REQUEST, "missing code_challenge").into_response();
    };
    let code = match account::oauth::issue_code(
        &ctx,
        &grant.id,
        &params.redirect_uri,
        challenge,
        &validated.resource,
    )
    .await
    {
        Ok(code) => code,
        Err(error) => return super::app_error(error),
    };

    let Ok(mut target) = url::Url::parse(&params.redirect_uri) else {
        return (StatusCode::BAD_REQUEST, "invalid redirect_uri").into_response();
    };
    {
        let mut query = target.query_pairs_mut();
        query.append_pair("code", &code);
        if let Some(state) = &params.state {
            query.append_pair("state", state);
        }
        query.append_pair("iss", &super::base(&ctx));
    }
    Redirect::to(target.as_str()).into_response()
}
