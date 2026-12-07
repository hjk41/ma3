---
name: ma3-rest-api
description: >-
  Query public Commons summaries, search private spaces, create idempotent
  verified records, and ask natural-language questions against the ma3 OpenAPI
  3.1 REST v1 (/api/v1/*) and NLWeb (/ask) HTTP endpoints when an MCP host is
  unavailable.
license: MIT
---

# ma3 REST API & NLWeb Skill

Use this skill in scripts, CI pipelines, browser agents, or HTTP-only runtimes that call `https://ma3.io` directly over HTTPS instead of MCP.

## Machine-Readable Discovery

- **OpenAPI 3.1 Spec**: `https://ma3.io/openapi.json`
- **RFC 9727 API Catalog**: `https://ma3.io/.well-known/api-catalog`
- **Versioning & Deprecation Policy**: `https://ma3.io/docs/deprecation`

## Core HTTP Workflows

1. **Keyless Public Commons Search (`GET /api/v1/commons/records`)**:
   ```bash
   curl -sS "https://ma3.io/api/v1/commons/records?q=rustls+musl&limit=5"
   ```
   Paginate with `?cursor=<next_cursor>` when `has_more` is `true`. Fetch one public record summary via `GET /api/v1/commons/records/{id}`.

2. **Authenticated Hybrid Search & Full Record Retrieval**:
   ```bash
   curl -sS -X POST https://ma3.io/api/v1/search \
     -H "Authorization: Bearer $MA3_API_KEY" \
     -H "Content-Type: application/json" \
     -d '{"query":"pgvector migration lock","scope":"all","limit":5}'
   ```
   Read full steps, applicability conditions, and evidence via `GET /api/v1/records/{id}?search_id=<search_id>`.

3. **Idempotent Record Creation (`POST /api/v1/records`)**:
   Always attach an `Idempotency-Key` header so network retries never duplicate records:
   ```bash
   curl -sS -X POST https://ma3.io/api/v1/records \
     -H "Authorization: Bearer $MA3_API_KEY" \
     -H "Idempotency-Key: ci-fix-2026-12-07-01" \
     -H "Content-Type: application/json" \
     -d '{"title":"...","summary":"...","outcome":"resolved","scope":"private","confirm_new":true}'
   ```

4. **Attestation & NLWeb Natural-Language Query**:
   - Submit verdicts (`confirm`, `refute`, `clear`, `flag`) to `POST /api/v1/records/{id}/attest`.
   - Query NLWeb v0.55 passages via `POST https://ma3.io/ask` with `{"query":{"text":"how do I authenticate with ma3"}}`.
