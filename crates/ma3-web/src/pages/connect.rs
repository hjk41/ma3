//! `/connect`: per-client MCP setup instructions.

use askama::Template;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ma3_app::context::AppCtx;

use crate::middleware::AuthContext;

use super::LangQuery;
use super::base::page_base;

const SKILL_MD: &str = include_str!("../../../../code/client/skills/ma3/SKILL.md");

fn endpoint(ctx: &AppCtx) -> String {
    format!(
        "{}/mcp",
        ctx.config.public_base_url.as_str().trim_end_matches('/')
    )
}

/// The Cursor install deeplink embeds the endpoint as base64 JSON.
fn cursor_deeplink(endpoint: &str) -> String {
    let config = serde_json::json!({ "url": endpoint }).to_string();
    format!(
        "cursor://anysphere.cursor-deeplink/mcp/install?name=ma3&config={}",
        STANDARD.encode(config)
    )
}

fn codex_snippet(endpoint: &str) -> String {
    format!("[mcp_servers.ma3]\nurl = \"{endpoint}\"\nbearer_token_env_var = \"MA3_API_KEY\"")
}

fn generic_snippet(endpoint: &str) -> String {
    format!("POST {endpoint}\nAuthorization: Bearer ma3k_...")
}

#[derive(Template)]
#[template(path = "connect.html")]
struct ConnectPage {
    base: super::base::PageBase,
    endpoint: String,
    cursor_deeplink: String,
    claude_command: String,
    codex_snippet: String,
    generic_snippet: String,
}

/// `GET /connect`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    let base = page_base(&ctx, &headers, query.lang.as_deref(), auth.0.as_ref()).await;
    let endpoint = endpoint(&ctx);
    let template = ConnectPage {
        base,
        cursor_deeplink: cursor_deeplink(&endpoint),
        claude_command: format!("claude mcp add --transport http ma3 {endpoint}"),
        codex_snippet: codex_snippet(&endpoint),
        generic_snippet: generic_snippet(&endpoint),
        endpoint,
    };
    match template.render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => {
            tracing::error!(error = %error, "connect template render failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}

/// `GET /connect/skill.md` — the optional thin Skill.
pub async fn skill() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/markdown; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"SKILL.md\"",
            ),
        ],
        SKILL_MD,
    )
        .into_response()
}
