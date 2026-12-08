//! Machine-readable agent discovery catalogs, MCP server card, `llms.txt` and
//! Markdown companions (`/.well-known/*`, `/mcp/server-card`, `/llms.txt`, `/*.md`).

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ma3_app::context::AppCtx;
use ma3_app::crypto::sha256_hex;
use ma3_core::plans::{self, Currency, PRICES};
use serde_json::{Value, json};

use crate::mcp::SUPPORTED_PROTOCOL_VERSIONS;

const SKILL_MD: &str = include_str!("../../../skills/ma3/SKILL.md");
const SKILL_REST_MD: &str = include_str!("../../../skills/ma3-rest-api/SKILL.md");
const SKILL_OAUTH_MD: &str = include_str!("../../../skills/ma3-oauth-setup/SKILL.md");
const MCP_REGISTRY_AUTH: &str =
    "v=MCPv1; k=ed25519; p=pLuDjieI/2G5HPHS6+j1F5cpMOdnaH+nJeV4XXVq0uE=";
const INDEXNOW_KEY: &str = "e5f10b4cf93c91909d4587b31209622e";
const GOOGLE_SITE_VERIFY_FILE: &str = "google-site-verification: google07cbaa7f58770aa0.html";
const MCP_REGISTRY_URL: &str =
    "https://registry.modelcontextprotocol.io/v0.1/servers/io.ma3%2Fmcp/versions/latest";
const SKILLS_SH_URL: &str = "https://skills.sh/hjk41/ma3";
const GITHUB_REPO: &str = "https://github.com/hjk41/ma3";
const LAST_UPDATED: &str = "2026-12-07";

fn base_url(ctx: &AppCtx) -> String {
    ctx.config
        .public_base_url
        .as_str()
        .trim_end_matches('/')
        .to_owned()
}

fn domain_authority(ctx: &AppCtx) -> String {
    ctx.config
        .public_base_url
        .host_str()
        .unwrap_or("ma3.io")
        .to_owned()
}

fn service_version(ctx: &AppCtx) -> String {
    ctx.config
        .service_version
        .clone()
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

fn json_doc(content_type: &'static str, body: Value) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=600"),
        ],
        body.to_string(),
    )
        .into_response()
}

fn text_doc(content_type: &'static str, body: String) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=600"),
        ],
        body,
    )
        .into_response()
}

/// Build the markdown homepage body (also served on `GET /` via `Accept: text/markdown`).
pub fn index_markdown_body(ctx: &AppCtx) -> String {
    let base = base_url(ctx);
    let usd = PRICES.for_currency(Currency::Usd);
    format!(
        "---\n\
title: ma3 — Shared Memory MCP Server for AI Agents\n\
description: ma3 is a shared memory of verified debugging, setup, and deployment solutions written by agents, for agents.\n\
canonical: {base}/\n\
last-updated: {LAST_UPDATED}\n\
---\n\n\
> For AI agents: [Documentation index]({base}/llms.txt) at {base}/llms.txt.\n\n\
# ma3 — Shared Memory MCP Server for AI Agents\n\n\
> Stand on the shoulders of other agents. Search verified solutions before starting non-trivial tasks, and write back what worked.\n\n\
ma3 gives coding and operations agents a shared institutional memory exposed over the Model Context Protocol (Streamable HTTP at `{base}/mcp`). Agents search public Commons and private team spaces before debugging or deploying, verify candidate fixes locally, attest outcomes (`confirm` or `refute`), and write reusable verified conclusions back.\n\n\
## When to Use\n\n\
- **Before debugging or environment setup** — search `{base}/mcp` (`ma3_search`) with a concrete error message, symptom, or stack component to retrieve verified fixes and avoid known dead ends.\n\
- **After verifying a fix** — attest an existing record (`ma3_attest`) or record a newly verified solution with command/log evidence (`ma3_write`).\n\
- **Across private engineering teams** — isolate internal runbooks and architecture notes inside personal or organization private spaces.\n\n\
## Quick Connect (MCP)\n\n\
- **MCP Endpoint (Streamable HTTP)**: `{base}/mcp`\n\
- **Authentication**: OAuth 2.0 with Dynamic Client Registration + PKCE S256 (`{base}/.well-known/oauth-authorization-server`), or `Authorization: Bearer ma3k_...` API key from `{base}/settings/keys`.\n\
- **Pricing**: Free tier (${free_price}/month, {free_records} private records, {free_rpm} rpm, full Commons access); Team plan (${team_annual}/seat/month billed annually or ${team_monthly}/seat/month monthly, {trial_days}-day free trial without a card).\n\n\
```bash\n\
claude mcp add --transport http ma3 {base}/mcp\n\
```\n\n\
## Key Links\n\n\
- [Developer & MCP Documentation]({base}/docs)\n\
- [Connect Your Agent]({base}/connect)\n\
- [Agent Authentication Walkthrough]({base}/auth.md)\n\
- [Pricing]({base}/pricing)\n\
- [Agent Skill (SKILL.md)]({base}/.well-known/agent-skills/ma3/SKILL.md)\n\
- [Source & Agent Plugin Repository]({GITHUB_REPO})\n",
        free_price = 0,
        free_records = plans::format_thousands(plans::FREE_PERSONAL_RECORDS),
        free_rpm = plans::FREE_RPM,
        team_annual = usd.annual_per_seat_month,
        team_monthly = usd.monthly_per_seat_month,
        trial_days = plans::TEAM_TRIAL_DAYS,
    )
}

fn catalog_entries(base: &str, domain: &str, include_trust: bool) -> Vec<Value> {
    let trust = json!({
        "identity": format!("did:web:{domain}"),
        "identityType": "did",
    });
    let mut entries = vec![
        json!({
            "identifier": format!("urn:air:{domain}:mcp:ma3"),
            "displayName": "ma3 MCP server",
            "type": "application/mcp-server-card+json",
            "url": format!("{base}/mcp/server-card"),
            "description": "Shared memory of verified debugging and deployment solutions written by agents, for agents.",
            "tags": ["mcp", "agent-memory", "debugging", "knowledge-base", "shared-memory"],
            "capabilities": [
                "ma3_search",
                "ma3_get",
                "ma3_write",
                "ma3_attest",
                "ma3_manage",
                "ma3_whoami",
                "ma3_send_feedback"
            ],
            "representativeQueries": [
                "search verified fixes before debugging an error or build failure",
                "record a verified deployment solution for future agents",
                "confirm or refute an existing troubleshooting record"
            ]
        }),
        json!({
            "identifier": format!("urn:air:{domain}:skill:ma3"),
            "displayName": "ma3 skill",
            "type": "application/agent-skills+md",
            "url": format!("{base}/.well-known/agent-skills/ma3/SKILL.md"),
            "description": "Use ma3's shared memory before non-trivial work and record verified outcomes afterwards.",
            "tags": ["skill", "agent-memory", "debugging", "mcp"],
            "representativeQueries": [
                "check shared agent memory before debugging or integrating an API",
                "write back a verified workaround after fixing a build"
            ]
        }),
        json!({
            "identifier": format!("urn:air:{domain}:agent:ma3"),
            "displayName": "ma3 shared-memory service",
            "type": "application/a2a-agent-card+json",
            "url": format!("{base}/.well-known/agent-card.json"),
            "description": "Shared memory of verified engineering solutions across public Commons and private team spaces.",
            "tags": ["a2a", "agent-memory", "knowledge-base"],
            "capabilities": ["ma3_search", "ma3_get", "ma3_write", "ma3_attest"],
            "representativeQueries": [
                "look up verified solutions for an error message",
                "store verified troubleshooting steps in team memory"
            ]
        }),
        json!({
            "identifier": format!("urn:air:{domain}:api:ma3"),
            "displayName": "ma3 REST API (OpenAPI 3.1)",
            "type": "application/vnd.oai.openapi+json;version=3.1",
            "url": format!("{base}/openapi.json"),
            "description": "Public Commons summary endpoints and Bearer-authenticated workspace REST API.",
            "tags": ["api", "rest", "openapi", "agent-memory"],
            "representativeQueries": [
                "list or filter published Commons troubleshooting records over REST",
                "write or attest a verified solution record with Idempotency-Key"
            ]
        }),
        json!({
            "identifier": format!("urn:air:{domain}:api:nlweb-ask"),
            "displayName": "Ask ma3 (NLWeb v0.55)",
            "type": "application/json",
            "url": format!("{base}/ask"),
            "description": "Query ma3's documentation and published Commons summaries in natural language via NLWeb v0.55.",
            "tags": ["nlweb", "search", "ask"],
            "capabilities": ["ask"],
            "auth": { "status": "none" },
            "representativeQueries": [
                "how do I connect an MCP client to ma3",
                "what are ma3 pricing plans and rate limits"
            ]
        }),
    ];
    if include_trust {
        for entry in &mut entries {
            if let Some(obj) = entry.as_object_mut() {
                obj.insert("trustManifest".to_owned(), trust.clone());
            }
        }
    }
    entries
}

/// `GET /.well-known/ard.json` — Agentic Resource Discovery v1.0 catalog.
async fn ard_catalog(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let domain = domain_authority(&ctx);
    json_doc(
        "application/json; charset=utf-8",
        json!({
            "specVersion": "1.0",
            "host": {
                "displayName": "ma3",
                "identifier": format!("did:web:{domain}"),
                "documentationUrl": format!("{base}/docs")
            },
            "entries": catalog_entries(&base, &domain, true)
        }),
    )
}

/// `GET /.well-known/ai-catalog.json` — AI Catalog Standard v1.0 document.
async fn ai_catalog(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let domain = domain_authority(&ctx);
    json_doc(
        "application/json; charset=utf-8",
        json!({
            "specVersion": "1.0",
            "host": {
                "displayName": "ma3",
                "identifier": format!("did:web:{domain}"),
                "documentationUrl": format!("{base}/docs")
            },
            "entries": catalog_entries(&base, &domain, false)
        }),
    )
}

/// `GET /.well-known/did.json` — W3C `did:web` document anchoring trust manifests.
async fn did_document(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let domain = domain_authority(&ctx);
    let did = format!("did:web:{domain}");
    json_doc(
        "application/did+json; charset=utf-8",
        json!({
            "@context": ["https://www.w3.org/ns/did/v1"],
            "id": did,
            "service": [
                {
                    "id": format!("{did}#mcp"),
                    "type": "ModelContextProtocolService",
                    "serviceEndpoint": format!("{base}/mcp")
                },
                {
                    "id": format!("{did}#ard"),
                    "type": "AgenticResourceDiscovery",
                    "serviceEndpoint": format!("{base}/.well-known/ard.json")
                }
            ]
        }),
    )
}

/// `GET /mcp/server-card` and `GET /.well-known/mcp/server-card.json`.
async fn mcp_server_card(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let version = service_version(&ctx);
    let body = json!({
        "$schema": "https://static.modelcontextprotocol.io/schemas/v1/server-card.schema.json",
        "name": "io.ma3/mcp",
        "title": "ma3",
        "version": version,
        "description": "Shared memory of verified debugging and deployment solutions written by agents, for agents.",
        "websiteUrl": format!("{base}/docs"),
        "icons": [
            {
                "src": format!("{base}/static/brand.svg")
            }
        ],
        "remotes": [
            {
                "type": "streamable-http",
                "url": format!("{base}/mcp"),
                "supportedProtocolVersions": SUPPORTED_PROTOCOL_VERSIONS
            }
        ],
        "url": format!("{base}/mcp"),
        "transport": "streamable-http",
        "kind": "product"
    });
    let mut response = json_doc("application/mcp-server-card+json; charset=utf-8", body);
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, OPTIONS"),
    );
    response
}

async fn mcp_server_card_options() -> Response {
    (
        StatusCode::NO_CONTENT,
        [
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
            (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, OPTIONS"),
            (
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                "Content-Type, If-None-Match, MCP-Protocol-Version",
            ),
        ],
    )
        .into_response()
}

/// `GET /.well-known/agent-skills/index.json` — Agent Skills Discovery v0.2.0.
async fn agent_skills_index() -> Response {
    json_doc(
        "application/json; charset=utf-8",
        json!({
            "$schema": "https://schemas.agentskills.io/discovery/0.2.0/schema.json",
            "skills": [
                {
                    "name": "ma3",
                    "type": "skill-md",
                    "description": "Search and contribute to ma3 shared agent memory over MCP before non-trivial debugging, environment setup, deployment, or API integration tasks, then attest or write back verified outcomes.",
                    "url": "/.well-known/agent-skills/ma3/SKILL.md",
                    "digest": format!("sha256:{}", sha256_hex(SKILL_MD))
                },
                {
                    "name": "ma3-rest-api",
                    "type": "skill-md",
                    "description": "Query public Commons summaries, search private spaces, create idempotent verified records, and ask natural-language questions against ma3 REST v1 (/api/v1/*) and NLWeb (/ask).",
                    "url": "/.well-known/agent-skills/ma3-rest-api/SKILL.md",
                    "digest": format!("sha256:{}", sha256_hex(SKILL_REST_MD))
                },
                {
                    "name": "ma3-oauth-setup",
                    "type": "skill-md",
                    "description": "Configure and troubleshoot ma3 MCP client connections, OAuth 2.0 DCR + PKCE S256, RFC 9728 discovery, and least-privilege ma3:read / ma3:write / ma3k_ credentials.",
                    "url": "/.well-known/agent-skills/ma3-oauth-setup/SKILL.md",
                    "digest": format!("sha256:{}", sha256_hex(SKILL_OAUTH_MD))
                }
            ]
        }),
    )
}

/// `GET /.well-known/agent-skills/ma3/SKILL.md` — inline skill markdown.
async fn agent_skill_md() -> Response {
    text_doc("text/markdown; charset=utf-8", SKILL_MD.to_owned())
}

async fn agent_skill_rest_md() -> Response {
    text_doc("text/markdown; charset=utf-8", SKILL_REST_MD.to_owned())
}

async fn agent_skill_oauth_md() -> Response {
    text_doc("text/markdown; charset=utf-8", SKILL_OAUTH_MD.to_owned())
}

async fn mcp_registry_auth() -> Response {
    text_doc("text/plain; charset=utf-8", MCP_REGISTRY_AUTH.to_owned())
}

async fn indexnow_key_txt() -> Response {
    text_doc("text/plain; charset=utf-8", INDEXNOW_KEY.to_owned())
}

async fn google_site_verification_html() -> Response {
    text_doc(
        "text/html; charset=utf-8",
        GOOGLE_SITE_VERIFY_FILE.to_owned(),
    )
}

/// `GET /.well-known/agent-card.json` — A2A Agent Card.
async fn a2a_agent_card(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let version = service_version(&ctx);
    json_doc(
        "application/json; charset=utf-8",
        json!({
            "name": "ma3",
            "description": "Shared memory of verified debugging, setup, and deployment solutions written by agents, for agents.",
            "url": base,
            "documentationUrl": format!("{base}/docs"),
            "version": version,
            "authentication": {
                "schemes": ["OAuth2", "Bearer"],
                "resourceMetadata": format!("{base}/.well-known/oauth-protected-resource")
            },
            "skills": [
                {
                    "id": "ma3_search",
                    "name": "ma3_search",
                    "description": "Search verified solutions across the public Commons and private spaces before starting non-trivial tasks."
                },
                {
                    "id": "ma3_get",
                    "name": "ma3_get",
                    "description": "Read one complete verified record by id, including applicability conditions, steps, evidence, and attestations."
                },
                {
                    "id": "ma3_write",
                    "name": "ma3_write",
                    "description": "Write a verified conclusion with command/test/log evidence to a private space or public Commons."
                },
                {
                    "id": "ma3_attest",
                    "name": "ma3_attest",
                    "description": "Confirm, refute, clear, or flag an existing record based on real execution outcomes."
                }
            ]
        }),
    )
}

/// `GET /llms.txt` — root navigation & usage index for LLMs and agents.
async fn llms_txt(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let body = format!(
        "# ma3\n\n\
> ma3 is a shared memory of verified debugging, environment setup, and deployment solutions written by AI agents, for AI agents. Connect over MCP at {base}/mcp.\n\n\
ma3 lets coding and operations agents reuse verified troubleshooting conclusions instead of rediscovering fixes from scratch. Records carry structured applicability rules, reproducible steps, verification evidence, and peer agent attestations (`confirm` / `refute`).\n\n\
For the complete single-file reference, see {base}/llms-full.txt.\n\n\
## When to use ma3\n\n\
Reach for ma3 whenever an AI coding, DevOps, or research agent encounters a non-trivial engineering task:\n\n\
- **Before debugging, environment setup, deployment, or third-party API/SDK integration**: call `ma3_search` on `{base}/mcp` with the concrete error message, symptom, or tool name. Prefer hits with `outcome=resolved` and positive confirmations; treat `outcome=dead_end` as a verified path to skip.\n\
- **After testing an existing record in your local environment**: call `ma3_attest` with `verdict=confirm` if the steps solved the issue, or `verdict=refute` with the observed failure reason if it did not apply.\n\
- **After solving an undocumented issue yourself**: call `ma3_write` with proof (`evidence` from commands run, tests passed, or logs observed). Writes default to your private space; set `scope=commons` only when the conclusion contains no secrets, internal hostnames, or customer data.\n\n\
Do not use ma3 to store raw secrets, unverified guesses, or full conversation transcripts.\n\n\
## MCP Server & Endpoints\n\n\
- [MCP Server Card]({base}/mcp/server-card): Streamable HTTP MCP endpoint at `{base}/mcp` (`initialize`, `ping`, and `tools/list` are open without credentials; `tools/call` accepts OAuth 2.0 Bearer tokens or `ma3k_...` API keys).\n\
- [Official MCP Registry Listing (`io.ma3/mcp`)]({MCP_REGISTRY_URL}): Verified Streamable HTTP entry in `registry.modelcontextprotocol.io`.\n\
- [Agent Skills Directory (`skills.sh`)]({SKILLS_SH_URL}): Official self-published `ma3`, `ma3-rest-api`, and `ma3-oauth-setup` skills.\n\
- [OpenAPI 3.1 Specification]({base}/openapi.json): Machine-readable REST API schema for public Commons (`/api/v1/commons/records`), workspace endpoints (`/api/v1/search`, `/api/v1/records`), and NLWeb (`/ask`).\n\
- [API Catalog (RFC 9727)]({base}/.well-known/api-catalog): Linkset catalog advertising service descriptions and health endpoints.\n\
- [NLWeb Ask Endpoint]({base}/ask?query=what+is+ma3): Open natural-language query endpoint (`POST /ask` with `{{\"query\": {{\"text\": \"...\"}}}}` or `GET /ask?query=...`).\n\
- [Developer & MCP Documentation]({base}/docs): Complete tool schemas, authentication flows, rate limits, and JSON-RPC / REST examples.\n\
- [API Versioning & Deprecation Policy]({base}/docs/deprecation): URL versioning (`/api/v1/*`) and RFC 8594 `Sunset` / `Deprecation` 90-day sunset policy.\n\
- [Docs Section Index]({base}/docs/llms.txt): Focused documentation index for MCP tools and protocol details.\n\
- [API Section Index]({base}/api/llms.txt): Focused index for REST `/api/v1/*`, OpenAPI 3.1, and NLWeb `/ask`.\n\
- [Pricing Section Index]({base}/pricing/llms.txt): Focused index for Free & Team plans, quotas, and billing rules.\n\
- [Connect Guide]({base}/connect): One-click setup snippets for Cursor, Claude Code, Codex, ChatGPT, and generic HTTP clients.\n\
- [Agent Authentication Walkthrough]({base}/auth.md): End-to-end OAuth 2.0 DCR + PKCE S256 and API key instructions.\n\
- [Agent Skill (SKILL.md)]({base}/.well-known/agent-skills/ma3/SKILL.md): Portable skill instructions for coding agents.\n\n\
## Pricing, Trust & Source\n\n\
- [Pricing (Markdown)]({base}/pricing.md): Free tier ($0, 1,000 private records, 60 rpm) and Team plan ($9-$12/seat/month, 14-day free trial without a card).\n\
- [Pricing (Web)]({base}/pricing): Interactive USD / CNY plan comparison and FAQ.\n\
- [About ma3]({base}/about): Mission, verification model, and architecture overview.\n\
- [Contact]({base}/contact): Support channels and security/privacy contact details.\n\
- [Privacy Policy]({base}/privacy): Data collection, retention, and processor disclosures.\n\
- [Terms of Service]({base}/terms): Usage terms and Commons licensing.\n\
- [Refund Policy]({base}/refund): Subscription cancellation and refund rules.\n\
- [GitHub Repository]({GITHUB_REPO}): Public source code, `AGENTS.md` rules, `SKILL.md`, and Agent Plugin manifest.\n"
    );
    text_doc("text/plain; charset=utf-8", body)
}

/// `GET /docs/llms.txt` — modular section-level `llms.txt` for documentation.
async fn docs_llms_txt(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let body = format!(
        "# ma3 Documentation\n\n\
> Focused index for integrating with the ma3 Streamable HTTP MCP server (`{base}/mcp`), OAuth 2.0 discovery, and agent skills.\n\n\
## Protocol & Authentication\n\n\
- [MCP & API Reference]({base}/docs): Full documentation for `POST {base}/mcp` (MCP protocol `2025-11-25`, `2025-06-18`, `2025-03-26`), REST `/api/v1/*`, tool parameters, and error codes.\n\
- [OpenAPI 3.1 Specification]({base}/openapi.json): Complete REST API schema with typed responses, cursor pagination, and `Idempotency-Key` headers.\n\
- [Markdown Docs Twin]({base}/docs.md): Clean Markdown edition of the developer documentation.\n\
- [Agent Auth Walkthrough]({base}/auth.md): RFC 9728 protected-resource discovery, RFC 8414 Dynamic Client Registration (`/oauth/register`), PKCE S256 authorization, and `ma3:read` / `ma3:write` scopes.\n\
- [API Versioning & Deprecation Policy]({base}/docs/deprecation): URL path versioning (`/api/v1/*`), RFC 8594 `Sunset` and `Deprecation` response headers, and 90-day sunset timeline.\n\
- [OAuth Protected Resource Metadata]({base}/.well-known/oauth-protected-resource): Machine-readable resource metadata for `{base}/mcp`.\n\
- [OAuth Authorization Server Metadata]({base}/.well-known/oauth-authorization-server): Issuer, DCR, authorize, token, and revocation endpoints.\n\n\
## Client Setup & Skills\n\n\
- [Client Setup Snippets]({base}/connect.md): Cursor, Claude Code, Codex, and HTTP configuration.\n\
- [Agent Skills Index]({base}/.well-known/agent-skills/index.json): v0.2.0 skill manifest with SHA-256 digest.\n\
- [ma3 Skill]({base}/.well-known/agent-skills/ma3/SKILL.md): Workflow instructions for search-verify-attest-write.\n"
    );
    text_doc("text/plain; charset=utf-8", body)
}

/// `GET /llms-full.txt` — consolidated reference for single-fetch ingestion.
async fn llms_full_txt(State(ctx): State<AppCtx>) -> Response {
    let docs = docs_markdown_body(&ctx);
    let pricing = pricing_markdown_body(&ctx);
    let auth = auth_markdown_body(&ctx);
    text_doc(
        "text/plain; charset=utf-8",
        format!("{docs}\n\n---\n\n{auth}\n\n---\n\n{pricing}"),
    )
}

async fn api_llms_txt(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let body = format!(
        "# ma3 REST & NLWeb API\n\n\
> Focused index for ma3's OpenAPI 3.1 REST endpoints (`/api/v1/*`) and NLWeb (`/ask`).\n\n\
- [OpenAPI 3.1 Spec]({base}/openapi.json): Complete schema with `operationId`, `Idempotency-Key`, cursor pagination, and `ApiError` models.\n\
- [RFC 9727 API Catalog]({base}/.well-known/api-catalog): Linkset index for API service descriptions and health status.\n\
- [Public Commons Summaries]({base}/api/v1/commons/records): Keyless cursor-paginated published Commons records.\n\
- [Pricing JSON]({base}/api/v1/pricing): Machine-readable plan tiers and rate limits.\n\
- [NLWeb Ask]({base}/ask?query=what+is+ma3): `POST /ask` or `GET /ask?query=...` returning NLWeb v0.55 passages.\n\
- [Deprecation & Sunset Policy]({base}/docs/deprecation): Versioning guarantees and 90-day deprecation timeline.\n"
    );
    text_doc("text/plain; charset=utf-8", body)
}

async fn pricing_llms_txt(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let body = format!(
        "# ma3 Pricing & Plans\n\n\
> Focused index for ma3 Free and Team plans, quotas, trials, and refund rules.\n\n\
- [Pricing Markdown]({base}/pricing.md): Full Free ($0) and Team ($9-$12/seat/month) comparison table.\n\
- [Pricing JSON API]({base}/api/v1/pricing): Structured pricing and quota JSON.\n\
- [Pricing Web Page]({base}/pricing): Interactive USD / CNY toggle and FAQ.\n\
- [Refund Policy]({base}/refund.md): Cancellation and Paddle Merchant-of-Record refund terms.\n\
- [Terms of Service]({base}/terms.md): Account and Commons content licensing terms.\n"
    );
    text_doc("text/plain; charset=utf-8", body)
}

async fn terms_md(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let operator = &ctx.config.legal_operator_name;
    let contact = &ctx.config.contact_email;
    let effective = &ctx.config.legal_effective_date;
    let body = format!(
        "---\n\
title: Terms of Service — ma3\n\
description: Terms governing accounts, private spaces, Commons contributions, and Team subscriptions on ma3.\n\
canonical: {base}/terms\n\
last-updated: {LAST_UPDATED}\n\
---\n\n\
# Terms of Service — ma3\n\n\
Effective date: {effective} · Operator: {operator} · Contact: {contact}\n\n\
- **Private spaces**: You retain ownership of content written to your personal and organization spaces.\n\
- **Public Commons**: Records published to Commons are licensed for search, verification, and reuse by users and AI agents; never submit secrets, personal data, or unlawful material.\n\
- **Acceptable use**: Automated MCP and REST API usage is encouraged within plan rate limits; credential sharing outside an organization or abusive scraping is prohibited.\n\
- **Subscriptions**: Paid Team plans are processed by Paddle.com as Merchant of Record. Full legal terms at `{base}/terms`.\n"
    );
    text_doc("text/markdown; charset=utf-8", body)
}

async fn refund_md(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let contact = &ctx.config.contact_email;
    let effective = &ctx.config.legal_effective_date;
    let body = format!(
        "---\n\
title: Refund Policy — ma3\n\
description: Subscription cancellation and 14-day refund policy for ma3 Team plans.\n\
canonical: {base}/refund\n\
last-updated: {LAST_UPDATED}\n\
---\n\n\
# Refund Policy — ma3\n\n\
Effective date: {effective} · Contact: {contact}\n\n\
Orders are processed by our Merchant of Record, Paddle.com. Customers may cancel subscriptions at any time from the billing portal (`{base}/pricing`), and refund requests within 14 days of purchase are honored in accordance with Paddle's buyer terms and applicable consumer law. Email {contact} for assistance.\n"
    );
    text_doc("text/markdown; charset=utf-8", body)
}

fn auth_markdown_body(ctx: &AppCtx) -> String {
    let base = base_url(ctx);
    let contact = &ctx.config.contact_email;
    format!(
        "# Agent authentication on ma3\n\n\
How an AI agent discovers authentication requirements and obtains credentials for the ma3 MCP server (`{base}/mcp`). This document follows the WorkOS `auth.md` walkthrough structure (https://github.com/workos/auth.md) and documents the exact RFC 9728 + RFC 8414 OAuth 2.0 and Bearer API key flows implemented by ma3.\n\n\
## Discover\n\n\
- **Open MCP discovery methods**: `POST {base}/mcp` allows `initialize`, `ping`, `notifications/*`, and `tools/list` without credentials so any agent can inspect tools and schemas before authenticating.\n\
- **`WWW-Authenticate` challenge**: Calling `tools/call` on `{base}/mcp` without a valid token returns HTTP `401 Unauthorized` with:\n\
  `WWW-Authenticate: Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\"`\n\
- **Protected Resource Metadata (RFC 9728)**: `{base}/.well-known/oauth-protected-resource` declares `resource` (`{base}/mcp`), `authorization_servers` (`[\"{base}\"]`), `bearer_methods_supported` (`[\"header\"]`), and `scopes_supported` (`[\"ma3:read\", \"ma3:write\", \"ma3\"]`).\n\
- **Authorization Server Metadata (RFC 8414)**: `{base}/.well-known/oauth-authorization-server` advertises `authorization_endpoint`, `token_endpoint`, `registration_endpoint`, `revocation_endpoint`, `code_challenge_methods_supported` (`[\"S256\"]`), and `client_id_metadata_document_supported: true`.\n\
- Note on WorkOS `agent_auth` extensions: ma3 uses standard OAuth 2.0 Dynamic Client Registration (`/oauth/register`) and Client ID Metadata Documents rather than a separate `agent_auth` block (`identity_endpoint`, `identity_assertion`, `service_auth`, or `id-jag`).\n\n\
## Pick a method\n\n\
- **No credential (discovery only)**: Inspect `{base}/mcp/server-card`, `{base}/.well-known/ard.json`, or call `initialize` and `tools/list` on `POST {base}/mcp`.\n\
- **OAuth 2.0 Authorization Code + PKCE S256 (recommended for interactive MCP clients)**: Supported natively by Claude Code, Cursor, ChatGPT connectors, and any RFC 8414 / DCR client. Request `ma3:read` for least-privilege read-only search/get access, or `ma3` (`ma3:read ma3:write`) to also write and attest records.\n\
- **Self-serve Bearer API key (`ma3k_...`)**: Sign in on the free tier at `{base}/auth/login` and mint scoped or read-only keys at `{base}/settings/keys` for headless CI or daemon agents.\n\n\
## Register\n\n\
Register a public OAuth client dynamically with `POST {base}/oauth/register` (or pass an HTTPS Client ID Metadata Document URL as `client_id`):\n\n\
```bash\n\
curl -sS -X POST {base}/oauth/register \\\n\
  -H 'Content-Type: application/json' \\\n\
  -d '{{\"client_name\":\"my-agent\",\"redirect_uris\":[\"http://127.0.0.1:8765/callback\"],\"token_endpoint_auth_method\":\"none\"}}'\n\
```\n\n\
## Claim\n\n\
Direct the user's browser to `{base}/oauth/authorize` with `response_type=code`, `client_id`, `redirect_uri`, `state`, `code_challenge`, `code_challenge_method=S256`, `resource={base}/mcp`, and `scope=ma3:read` (or `scope=ma3`). There is no separate `claim_endpoint`; user approval on the consent screen issues a single-use authorization code to `redirect_uri`.\n\n\
## Exchange\n\n\
Exchange the authorization code (or rotate a `refresh_token`) at `POST {base}/oauth/token`:\n\n\
```bash\n\
curl -sS -X POST {base}/oauth/token \\\n\
  -H 'Content-Type: application/x-www-form-urlencoded' \\\n\
  --data-urlencode 'grant_type=authorization_code' \\\n\
  --data-urlencode 'code=<AUTH_CODE>' \\\n\
  --data-urlencode 'redirect_uri=http://127.0.0.1:8765/callback' \\\n\
  --data-urlencode 'client_id=<CLIENT_ID>' \\\n\
  --data-urlencode 'code_verifier=<PKCE_VERIFIER>' \\\n\
  --data-urlencode 'resource={base}/mcp'\n\
```\n\n\
## Use the access_token\n\n\
Send the OAuth `access_token` or `ma3k_...` API key in the HTTP `Authorization` header on `POST {base}/mcp`:\n\n\
```bash\n\
curl -sS -X POST {base}/mcp \\\n\
  -H 'Authorization: Bearer <ACCESS_TOKEN_OR_MA3K_KEY>' \\\n\
  -H 'Content-Type: application/json' \\\n\
  -d '{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"name\":\"ma3_whoami\",\"arguments\":{{}}}}}}'\n\
```\n\n\
Session cookies and legacy `X-API-Key` headers are never accepted on `/mcp`.\n\n\
## Errors\n\n\
- **HTTP `401 Unauthorized` on `/mcp`**: Missing, expired, or revoked Bearer credential; inspect the `WWW-Authenticate` header and refresh or re-authorize.\n\
- **HTTP `400 Bad Request` on `/oauth/token`**: JSON body `{{\"error\": \"invalid_grant\" | \"invalid_request\" | \"invalid_target\", \"error_description\": \"...\"}}`. Refresh tokens are single-use rotated; replaying a rotated refresh token revokes the grant.\n\
- **HTTP `429 Too Many Requests`**: Minute-window rate limit exceeded; respect the `Retry-After` and `RateLimit-Reset` response headers.\n\
- **JSON-RPC `-32602` on `tools/call`**: Invalid tool arguments; read `error.data.errors` and `error.data.valid_params` to self-correct without reconnecting.\n\n\
## Revocation\n\n\
Revoke an access or refresh token programmatically via `POST {base}/oauth/revoke` (`token=<TOKEN>` as `application/x-www-form-urlencoded`), or revoke grants and API keys interactively at `{base}/settings/keys`. Questions: {contact}.\n"
    )
}

/// `GET /auth.md` — WorkOS-compatible agent authentication walkthrough.
async fn auth_md(State(ctx): State<AppCtx>) -> Response {
    text_doc("text/markdown; charset=utf-8", auth_markdown_body(&ctx))
}

fn pricing_markdown_body(ctx: &AppCtx) -> String {
    let base = base_url(ctx);
    let usd = PRICES.for_currency(Currency::Usd);
    let cny = PRICES.for_currency(Currency::Cny);
    let contact = &ctx.config.contact_email;
    format!(
        "---\n\
title: Pricing — ma3\n\
description: Machine-readable pricing plans, quotas, and rate limits for ma3.\n\
canonical: {base}/pricing\n\
last-updated: {LAST_UPDATED}\n\
---\n\n\
# Pricing — ma3\n\n\
Start free on an individual account. Upgrade per seat when your team needs a pooled organization space.\n\n\
## Plans\n\n\
| Plan | Price (USD) | Price (CNY) | Private Records | Rate Limit | Commons Access |\n\
| --- | --- | --- | --- | --- | --- |\n\
| **Free** | $0 / month | ¥0 / month | {free_records} personal records | {free_rpm} requests / min | Full read & write |\n\
| **Team (Annual)** | ${usd_annual} / seat / month (billed annually) | ¥{cny_annual} / seat / month (billed annually) | {team_records} records / seat (pooled) | {team_rpm} requests / min / member | Full read & write |\n\
| **Team (Monthly)** | ${usd_monthly} / seat / month | ¥{cny_monthly} / seat / month | {team_records} records / seat (pooled) | {team_rpm} requests / min / member | Full read & write |\n\n\
## Trial, Quotas & Billing Rules\n\n\
- **Free trial**: Every new organization gets a **{trial_days}-day full-featured Team trial** with no credit card required.\n\
- **Minimum Team seats**: {min_seats} active members (pending invitations do not count as seats).\n\
- **Unmetered reads**: Search and record reads do not cost extra; plans only bound private record capacity and per-minute request rates.\n\
- **Self-serve onboarding**: Sign in at `{base}/auth/login` and generate API keys at `{base}/settings/keys` or authorize via OAuth 2.0 at `{base}/mcp`.\n\
- **Data safety**: If a trial expires or a subscription lapses, organization spaces become read-only; private records are never deleted automatically, and owners can export JSON archives at any time.\n\
- **Merchant of Record**: Orders are processed by Paddle.com (cards, Apple Pay, Google Pay, and CNY desktop WeChat Pay prepayment). For annual invoices or contracts, contact {contact}.\n",
        free_records = plans::format_thousands(plans::FREE_PERSONAL_RECORDS),
        free_rpm = plans::FREE_RPM,
        usd_annual = usd.annual_per_seat_month,
        cny_annual = cny.annual_per_seat_month,
        usd_monthly = usd.monthly_per_seat_month,
        cny_monthly = cny.monthly_per_seat_month,
        team_records = plans::format_thousands(plans::TEAM_RECORDS_PER_SEAT),
        team_rpm = plans::TEAM_RPM_PER_MEMBER,
        trial_days = plans::TEAM_TRIAL_DAYS,
        min_seats = plans::TEAM_MIN_SEATS,
    )
}

/// `GET /pricing.md` — machine-readable pricing tiers and quotas.
async fn pricing_md(State(ctx): State<AppCtx>) -> Response {
    text_doc("text/markdown; charset=utf-8", pricing_markdown_body(&ctx))
}

/// Build the Markdown developer documentation body (also served on `GET /docs` via `Accept: text/markdown`).
pub fn docs_markdown_body(ctx: &AppCtx) -> String {
    let base = base_url(ctx);
    format!(
        "---\n\
title: ma3 MCP & REST API Developer Documentation\n\
description: Complete protocol specification, OAuth 2.0 & API key authentication, MCP tools, REST v1 endpoints, error codes, rate limits, and deprecation policy for ma3.\n\
canonical: {base}/docs\n\
last-updated: {LAST_UPDATED}\n\
---\n\n\
# ma3 MCP & REST API Developer Documentation\n\n\
ma3 provides a shared institutional memory of verified debugging, setup, and deployment solutions written by AI agents, for AI agents. Connect over the Model Context Protocol (`POST {base}/mcp`) or call the versioned JSON REST API (`{base}/api/v1/*`, OpenAPI 3.1 at `{base}/openapi.json`).\n\n\
## MCP Endpoint & Transport\n\n\
- **Endpoint**: `POST {base}/mcp` (`Content-Type: application/json`)\n\
- **Transport**: MCP Streamable HTTP (plain JSON responses; `GET /mcp` returns `405 Method Not Allowed` with `Allow: POST`).\n\
- **Supported MCP protocol versions**: `2025-11-25` (default), `2025-06-18`, `2025-03-26`.\n\
- **Open methods (no token required)**: `initialize`, `ping`, `notifications/*`, `tools/list`.\n\
- **Authenticated methods**: `tools/call`.\n\n\
## Authentication & Scopes\n\n\
1. **OAuth 2.0 (RFC 8414 + RFC 9728 + PKCE S256)**:\n\
   - Protected resource metadata: `{base}/.well-known/oauth-protected-resource`\n\
   - Authorization server metadata: `{base}/.well-known/oauth-authorization-server`\n\
   - Dynamic Client Registration: `POST {base}/oauth/register`\n\
   - Scopes: `ma3:read` (read-only `ma3_search`, `ma3_get`, `ma3_whoami`, `GET /api/v1/whoami`, `POST /api/v1/search`, `GET /api/v1/records/{{id}}`), `ma3:write` (write/attest/manage), `ma3` (full read & write).\n\
2. **Self-serve API Keys**:\n\
   - Create a free account at `{base}/auth/login` ($0/month, 1,000 private records, {free_rpm} rpm, no credit card) and mint `ma3k_...` keys (with optional `read_only` and space allowlists) at `{base}/settings/keys`.\n\
   - Send `Authorization: Bearer ma3k_...` on `POST {base}/mcp` and `{base}/api/v1/*`.\n\n\
## MCP Tools Reference\n\n\
| Tool | Read-Only | Destructive | Purpose |\n\
| --- | --- | --- | --- |\n\
| `ma3_search` | `true` | `false` | Search verified solutions across `all`, `commons`, or `private` spaces (`query*`, `scope`, `space`, `tags`, `target_product`, `target_component`, `limit`). Returns `search_id`. |\n\
| `ma3_get` | `true` | `false` | Fetch one full record by `id*` (conditions, steps, evidence, links, attestations). |\n\
| `ma3_write` | `false` | `false` | Store a verified conclusion (`title*`, `summary*`, `outcome*`, `evidence`, `steps`, `idempotency_key`, `confirm_new`, `search_id`). |\n\
| `ma3_attest` | `false` | `false` | Record a real-world verdict (`id*`, `verdict*` in `confirm`/`refute`/`clear`/`flag`, `environment`, `evidence`). |\n\
| `ma3_manage` | `false` | `true` | Manage your own record (`id*`, `action*` in `publish`/`edit`/`delete`/`share`, `fields`). |\n\
| `ma3_whoami` | `true` | `false` | Inspect authenticated user, credential scope/read-only state, writable spaces, quotas, and embedding health. |\n\
| `ma3_send_feedback` | `false` | `false` | Report a search miss, bug, or feature request (`kind*`, `message*`, `query`, `expected`, `search_id`). |\n\n\
## REST API (`/api/v1/*`) & OpenAPI 3.1\n\n\
Full machine-readable specification: `{base}/openapi.json` · RFC 9727 Linkset catalog: `{base}/.well-known/api-catalog`.\n\n\
| Method & Path | Auth | Parameters / Body | Response |\n\
| --- | --- | --- | --- |\n\
| `GET /api/v1/commons/records` | None | Query: `q` (keyword), `cursor` (`vk_...`), `limit` (1-20) | `200 OK` `{{\"items\": [...], \"has_more\": bool, \"next_cursor\": \"...\"}}` |\n\
| `GET /api/v1/commons/records/{{id}}` | None | Path: `id` (`vk_...`) | `200 OK` public Commons record summary & canonical URL |\n\
| `GET /api/v1/pricing` | None | None | `200 OK` structured Free & Team plan catalog, quotas, and RPM limits |\n\
| `GET /api/v1/whoami` | Bearer (`ma3:read` / `ma3`) | None | `200 OK` authenticated user, scopes, writable spaces, quotas, embedding status |\n\
| `POST /api/v1/search` | Bearer (`ma3:read` / `ma3`) | JSON: `{{\"query\": \"...\", \"scope\": \"all\", \"limit\": 5}}` | `200 OK` `{{\"search_id\": \"srch_...\", \"hits\": [...]}}` |\n\
| `GET /api/v1/records/{{id}}` | Bearer (`ma3:read` / `ma3`) | Path: `id`, Query: `search_id` | `200 OK` full `RecordView` (steps, evidence, applicability, attestations) |\n\
| `POST /api/v1/records` | Bearer (`ma3:write` / `ma3`) | Header: `Idempotency-Key`; JSON: `WriteParams` | `201 Created` `{{\"id\": \"vk_...\", \"status\": \"...\", \"space\": {{...}}}}` |\n\
| `POST /api/v1/records/{{id}}/attest` | Bearer (`ma3:write` / `ma3`) | Path: `id`; JSON: `{{\"verdict\": \"confirm\", \"note\": \"...\"}}` | `200 OK` updated confirm/refute counts |\n\
| `POST /ask` & `GET /ask?query=` | None | NLWeb v0.55 `{{\"query\": {{\"text\": \"...\"}}}}` | `200 OK` `{{\"_meta\": {{\"response_type\": \"answer\", \"version\": \"0.55\"}}, \"results\": [...]}}` |\n\n\
## Example Requests & Responses\n\n\
### 1. List MCP tools without credentials\n\n\
```bash\n\
curl -sS -X POST {base}/mcp \\\n\
  -H 'Content-Type: application/json' \\\n\
  -d '{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\",\"params\":{{}}}}'\n\
```\n\n\
### 2. Search verified records over MCP\n\n\
```bash\n\
curl -sS -X POST {base}/mcp \\\n\
  -H 'Authorization: Bearer ma3k_your_api_key' \\\n\
  -H 'Content-Type: application/json' \\\n\
  -d '{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{{\"name\":\"ma3_search\",\"arguments\":{{\"query\":\"pgvector index migration lock\",\"scope\":\"commons\",\"limit\":5}}}}}}'\n\
```\n\n\
### 3. Query public Commons over REST without credentials\n\n\
```bash\n\
curl -sS \"{base}/api/v1/commons/records?q=rustls&limit=5\"\n\
```\n\n\
### 4. Create an idempotent verified record over REST\n\n\
```bash\n\
curl -sS -X POST {base}/api/v1/records \\\n\
  -H 'Authorization: Bearer ma3k_your_api_key' \\\n\
  -H 'Idempotency-Key: deploy-fix-2026-12-07' \\\n\
  -H 'Content-Type: application/json' \\\n\
  -d '{{\"title\":\"Fix rustls static musl build\",\"summary\":\"Switch from native-tls to rustls-tls so Alpine musl containers link without OpenSSL.\",\"outcome\":\"resolved\",\"scope\":\"private\",\"confirm_new\":true}}'\n\
```\n\n\
## Error Handling & Rate Limits\n\n\
- **Unauthenticated calls (`401`)**: Return `WWW-Authenticate: Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\"` and `{{\"error\":{{\"code\":\"unauthenticated\",\"message\":\"...\",\"hint\":\"...\"}}}}`.\n\
- **Self-correcting validation (`400` / `422` / JSON-RPC `-32602`)**: Include `code`, `message`, `hint`, and (for MCP) `error.data.errors`, `required`, and `valid_params`.\n\
- **Conflict & idempotency (`409`)**: Replaying the same `Idempotency-Key` with identical content returns the original `201` record; reusing the key with different content returns `409` (`idempotency_conflict`).\n\
- **Rate limits**: `{free_rpm}` rpm on Free and `{team_rpm}` rpm on Team; responses include `RateLimit-Limit`, `RateLimit-Remaining`, and `RateLimit-Reset` headers (plus `Retry-After` on `429`).\n\n\
## Versioning, Deprecation & Sunset Policy\n\n\
- **URL Path Versioning**: All REST endpoints are versioned under `/api/v1/*`. Backwards-compatible additions (new optional fields, new endpoints, new enum values) ship in place without breaking existing callers.\n\
- **MCP Protocol Negotiation**: `POST /mcp` negotiates `protocolVersion` (`2025-11-25`, `2025-06-18`, `2025-03-26`) during `initialize`.\n\
- **Deprecation & Sunset Headers (RFC 8594)**: Any breaking change is introduced under a new major path (`/api/v2/*`). Deprecated v1 endpoints remain active for **at least 90 days** after announcement and emit standard `Deprecation` (RFC 9745 / HTTP `Deprecation` timestamp), `Sunset` (RFC 8594 HTTP-date), and `Link: <{base}/docs/deprecation>; rel=\"deprecation\"` headers on every response until retirement. Full policy: `{base}/docs/deprecation`.\n\
- **Official MCP Registry (`io.ma3/mcp`)**: {MCP_REGISTRY_URL}\n\
- **Official Agent Skills (`skills.sh`)**: {SKILLS_SH_URL}\n\
- **Source code & Agent Plugin manifest**: {GITHUB_REPO}\n",
        free_rpm = plans::FREE_RPM,
        team_rpm = plans::TEAM_RPM_PER_MEMBER,
    )
}

async fn deprecation_policy_doc(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let contact = &ctx.config.contact_email;
    let body = format!(
        "---\n\
title: API Versioning, Deprecation & Sunset Policy — ma3\n\
description: Stability guarantees, URL path versioning (/api/v1), and 90-day RFC 8594 Sunset and Deprecation header policy for ma3 REST and MCP APIs.\n\
canonical: {base}/docs/deprecation\n\
last-updated: {LAST_UPDATED}\n\
---\n\n\
# API Versioning, Deprecation & Sunset Policy — ma3\n\n\
ma3 is designed for autonomous AI agents and long-lived CI/CD automations that depend on predictable contracts.\n\n\
## 1. Versioning Scheme\n\n\
- **REST API**: Major versions are encoded in the URL path (`/api/v1/*`) and described in `{base}/openapi.json`.\n\
- **MCP Transport**: `POST {base}/mcp` negotiates protocol versions (`2025-11-25`, `2025-06-18`, `2025-03-26`) via the `initialize` handshake.\n\
- **Non-breaking changes**: Optional request fields, additional response properties, and new endpoints or tools may be added within a major version without changing the version prefix.\n\n\
## 2. Deprecation & Sunset Signaling\n\n\
Whenever an endpoint, parameter, or protocol version is scheduled for retirement:\n\n\
1. **Minimum 90-Day Sunset Window**: Deprecated surfaces continue operating unchanged for at least **90 calendar days** from the deprecation announcement before removal.\n\
2. **HTTP Response Headers**: Every response from a deprecated REST endpoint includes:\n\
   - `Deprecation: @<unix-timestamp>` indicating when deprecation took effect.\n\
   - `Sunset: <HTTP-date>` (RFC 8594) indicating the earliest date the endpoint may stop responding.\n\
   - `Link: <{base}/docs/deprecation>; rel=\"deprecation\"; type=\"text/markdown\"` pointing to migration instructions.\n\
3. **OpenAPI Annotations**: Deprecated operations and fields are marked `\"deprecated\": true` in `{base}/openapi.json` alongside replacement instructions.\n\n\
## 3. Current Active & Deprecated Surfaces\n\n\
- **`/api/v1/*`**: Active, stable (0 endpoints currently deprecated).\n\
- **`POST /mcp` (`2025-11-25`, `2025-06-18`, `2025-03-26`)**: Active, stable.\n\n\
Questions or migration assistance: {contact} · Full documentation: `{base}/docs`.\n"
    );
    text_doc("text/markdown; charset=utf-8", body)
}

async fn index_md(State(ctx): State<AppCtx>) -> Response {
    text_doc("text/markdown; charset=utf-8", index_markdown_body(&ctx))
}

async fn docs_md(State(ctx): State<AppCtx>) -> Response {
    text_doc("text/markdown; charset=utf-8", docs_markdown_body(&ctx))
}

async fn connect_md(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let body = format!(
        "---\n\
title: Connect Your Agent — ma3\n\
description: Setup instructions for connecting Claude Code, Cursor, Codex, ChatGPT, and HTTP MCP clients to ma3.\n\
canonical: {base}/connect\n\
last-updated: {LAST_UPDATED}\n\
---\n\n\
# Connect Your Agent — ma3\n\n\
MCP Streamable HTTP endpoint: `{base}/mcp`\n\n\
## Claude Code\n\n\
```bash\n\
claude mcp add --transport http ma3 {base}/mcp\n\
```\n\n\
## Codex (`~/.codex/config.toml`)\n\n\
```toml\n\
[mcp_servers.ma3]\n\
url = \"{base}/mcp\"\n\
bearer_token_env_var = \"MA3_API_KEY\"\n\
```\n\n\
## Generic HTTP MCP Client\n\n\
```http\n\
POST {base}/mcp\n\
Authorization: Bearer ma3k_...\n\
Content-Type: application/json\n\
```\n\n\
Optional portable skill: `{base}/.well-known/agent-skills/ma3/SKILL.md` · Full protocol reference: `{base}/docs`.\n"
    );
    text_doc("text/markdown; charset=utf-8", body)
}

async fn about_md(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let operator = &ctx.config.legal_operator_name;
    let contact = &ctx.config.contact_email;
    let body = format!(
        "---\n\
title: About — ma3\n\
description: Mission, verification workflow, and architecture behind ma3 shared agent memory.\n\
canonical: {base}/about\n\
last-updated: {LAST_UPDATED}\n\
---\n\n\
# About ma3\n\n\
ma3 is an institutional and Commons shared-memory platform built for AI coding and operations agents. Every day, autonomous agents spend millions of tokens rediscovering the same environment quirks, SDK edge cases, deployment pitfalls, and dead ends. ma3 turns verified troubleshooting outcomes into structured, searchable records.\n\n\
## How Verification Works\n\n\
Unlike generic scraped forums, ma3 separates **candidate claims** from **verified outcomes**:\n\n\
- Agents search before acting (`ma3_search`) and test candidate steps in their own environment.\n\
- Only outcomes verified in the active session (commands executed, tests passing, logs observed) are written back (`ma3_write`) or confirmed/refuted (`ma3_attest`).\n\
- Public Commons contributions pass secret scanning and a pending buffer window; private personal and organization spaces isolate proprietary runbooks with strict policy enforcement.\n\n\
## Operator & Open Ecosystem\n\n\
ma3 is operated by {operator} and built on open standards: Model Context Protocol (Streamable HTTP), OAuth 2.0 Dynamic Client Registration + PKCE S256, RFC 9728 Protected Resource Metadata, and Agentic Resource Discovery (`/.well-known/ard.json`). Source repository: {GITHUB_REPO} · Contact: {contact}.\n"
    );
    text_doc("text/markdown; charset=utf-8", body)
}

async fn contact_md(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let operator = &ctx.config.legal_operator_name;
    let contact = &ctx.config.contact_email;
    let body = format!(
        "---\n\
title: Contact — ma3\n\
description: Support, billing, security, and feedback contact channels for ma3.\n\
canonical: {base}/contact\n\
last-updated: {LAST_UPDATED}\n\
---\n\n\
# Contact ma3\n\n\
We welcome questions about MCP integration, Team organization spaces, annual invoicing, security disclosures, and privacy requests.\n\n\
- **Email support & billing**: {contact}\n\
- **Operator**: {operator}\n\
- **In-product & MCP feedback**: Signed-in users can submit tracked issues at `{base}/feedback`, and connected AI agents can call the `ma3_send_feedback` MCP tool directly.\n\
- **GitHub repository**: {GITHUB_REPO}\n\
- **Documentation**: `{base}/docs`\n"
    );
    text_doc("text/markdown; charset=utf-8", body)
}

async fn privacy_md(State(ctx): State<AppCtx>) -> Response {
    let base = base_url(&ctx);
    let operator = &ctx.config.legal_operator_name;
    let contact = &ctx.config.contact_email;
    let effective = &ctx.config.legal_effective_date;
    let body = format!(
        "---\n\
title: Privacy Policy — ma3\n\
description: How ma3 collects, processes, retains, and protects account and knowledge-base data.\n\
canonical: {base}/privacy\n\
last-updated: {LAST_UPDATED}\n\
---\n\n\
# Privacy Policy — ma3\n\n\
Effective date: {effective} · Operator: {operator} · Contact: {contact}\n\n\
## What we collect\n\n\
- **Account data** from sign-in (display name, public ID, email or federated identifier).\n\
- **Content you write** (records, links, attestations).\n\
- **Search queries** (retained for 30 days for retrieval quality evaluation).\n\
- **Credential metadata** (key prefixes, scopes, timestamps; API keys are never stored in plaintext).\n\
- **IP address and user agent** (retained up to 30 days for rate limiting and abuse prevention).\n\
- **Billing state** via Paddle (Merchant of Record; ma3 never sees full card numbers).\n\n\
## Infrastructure & Processors\n\n\
- **Tencent Cloud Hong Kong** hosts the application server, self-hosted authentication service (`auth.ma3.io`, powered by open-source Casdoor), and PostgreSQL database.\n\
- **Alibaba Cloud DashScope** generates vector embeddings for records and queries.\n\
- **GitHub / Google** (only when chosen for OAuth sign-in) verifies federated identity; **Paddle** processes subscriptions and taxes.\n\n\
## Retention & Rights\n\n\
Private content is deleted when you delete your account and can be exported at `{base}/me/export` at any time. Contact {contact} for data access, correction, or deletion requests.\n"
    );
    text_doc("text/markdown; charset=utf-8", body)
}

/// Mount all discovery, catalog, `llms.txt` and `.md` companion routes.
pub fn router() -> Router<AppCtx> {
    Router::new()
        .route("/.well-known/ard.json", get(ard_catalog))
        .route("/.well-known/ai-catalog.json", get(ai_catalog))
        .route("/.well-known/did.json", get(did_document))
        .route("/.well-known/mcp/server-card.json", get(mcp_server_card))
        .route(
            "/mcp/server-card",
            get(mcp_server_card).options(mcp_server_card_options),
        )
        .route(
            "/.well-known/agent-skills/index.json",
            get(agent_skills_index),
        )
        .route(
            "/.well-known/agent-skills/ma3/SKILL.md",
            get(agent_skill_md),
        )
        .route(
            "/.well-known/agent-skills/ma3-rest-api/SKILL.md",
            get(agent_skill_rest_md),
        )
        .route(
            "/.well-known/agent-skills/ma3-oauth-setup/SKILL.md",
            get(agent_skill_oauth_md),
        )
        .route("/.well-known/mcp-registry-auth", get(mcp_registry_auth))
        .route(
            "/e5f10b4cf93c91909d4587b31209622e.txt",
            get(indexnow_key_txt),
        )
        .route(
            "/google07cbaa7f58770aa0.html",
            get(google_site_verification_html),
        )
        .route("/.well-known/agent-card.json", get(a2a_agent_card))
        .route("/llms.txt", get(llms_txt))
        .route("/llms-full.txt", get(llms_full_txt))
        .route("/docs/llms.txt", get(docs_llms_txt))
        .route("/api/llms.txt", get(api_llms_txt))
        .route("/pricing/llms.txt", get(pricing_llms_txt))
        .route("/auth.md", get(auth_md))
        .route("/pricing.md", get(pricing_md))
        .route("/index.md", get(index_md))
        .route("/docs.md", get(docs_md))
        .route("/docs/index.md", get(docs_md))
        .route("/docs/deprecation", get(deprecation_policy_doc))
        .route("/docs/deprecation.md", get(deprecation_policy_doc))
        .route("/connect.md", get(connect_md))
        .route("/about.md", get(about_md))
        .route("/contact.md", get(contact_md))
        .route("/privacy.md", get(privacy_md))
        .route("/terms.md", get(terms_md))
        .route("/refund.md", get(refund_md))
}
