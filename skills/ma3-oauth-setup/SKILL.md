---
name: ma3-oauth-setup
description: >-
  Configure and troubleshoot ma3 MCP client connections, OAuth 2.0 Dynamic
  Client Registration with PKCE S256, RFC 9728 protected-resource discovery, and
  least-privilege ma3:read / ma3:write / ma3k_ Bearer credentials across Claude
  Code, Cursor, Codex, and custom agents.
license: MIT
---

# ma3 OAuth 2.0 & Client Onboarding Skill

Use this skill when connecting an AI coding agent or custom HTTP client to `https://ma3.io/mcp` or diagnosing `401` / `403` authentication responses.

## One-Command Client Registration

- **Claude Code**:
  ```bash
  claude mcp add --transport http ma3 https://ma3.io/mcp
  ```
- **Codex (`~/.codex/config.toml`)**:
  ```toml
  [mcp_servers.ma3]
  url = "https://ma3.io/mcp"
  bearer_token_env_var = "MA3_API_KEY"
  ```

## OAuth 2.0 Discovery & Least-Privilege Scopes

1. **Protected Resource Metadata (RFC 9728)**: `GET https://ma3.io/.well-known/oauth-protected-resource`
2. **Authorization Server Metadata (RFC 8414)**: `GET https://ma3.io/.well-known/oauth-authorization-server`
3. **Dynamic Client Registration (RFC 7591)**: `POST https://ma3.io/oauth/register`
4. **Scopes**:
   - `ma3:read` — Read-only access (`ma3_search`, `ma3_get`, `ma3_whoami`, `GET /api/v1/records/{id}`). Recommended for untrusted or CI read-only agents.
   - `ma3:write` — Write, attest, manage, and feedback access.
   - `ma3` — Full read and write access across Commons and permitted private spaces.

## Diagnostics

- Call `ma3_whoami` (MCP) or `GET https://ma3.io/api/v1/whoami` (REST) to verify active credential scopes, `read_only` enforcement, writable spaces, record quotas, RPM rate limits, and embedding service health.
- Full walkthrough: `https://ma3.io/auth.md`.
