# Rust operations (ma3 2.0)

Default deployment path for the compiled Rust application. A v2 release is a
single binary: all web assets are embedded, so there is no client bundle and no
`code/rust/dist` artifact to upload. `deploy/rust/deploy.sh` uploads the binary,
runs `ma3 migrate` against the host env file, and only then invokes the
health/public-smoke gated blue/green helper.

Production deployment and acceptance are performed only by the supervisor.

## Server

```bash
ma3 check-config          # redacted public configuration
ma3 migrate               # additive schema migrations (ma3v2)
ma3 serve                 # Axum HTTP + MCP + background workers
ma3 reembed [--all|--stale] [--batch 50]
ma3 migrate-v1 [--dry-run|--verify-only]
```

`ma3 serve` and `ma3 migrate-v1` require `MA3_SECRET_KEY`; `ma3 migrate` and
`ma3 check-config` report it as `<unset>` instead of failing.

## Build the Linux binary

```bash
./deploy/rust/build-linux.sh
```

Builds `x86_64-unknown-linux-gnu` in `rust:1.99.1-bookworm` with
`--platform=linux/amd64`, `SQLX_OFFLINE=true`, and caches under
`.tools/linux-build/` (`cargo/`, `target-v2/`). It prints the artifact path,
size, sha256 and `file` output. `deploy.sh` calls it automatically when
`MA3_RUST_BINARY` is unset.

## Configuration (§12)

The host env file defaults to `$REMOTE_DIR/ma3-v2.env` and can be overridden
with `MA3_ENV_FILE`. Keys:

| Variable | Notes |
|---|---|
| `MA3_MODE` | `saas` \| `selfhost` |
| `MA3_PUBLIC_BASE_URL` | OAuth resource / canonical URLs |
| `MA3_DATABASE_URL` | Postgres (or `DATABASE_URL`) |
| `MA3_SECRET_KEY` | 32 bytes, hex or base64; required for `serve`/`migrate-v1` |
| `MA3_ADMIN_USER_IDS` | comma-separated platform admins |
| `MA3_AUTHING_ISSUER` / `_CLIENT_ID` / `_CLIENT_SECRET` | SaaS login; v1 fallbacks `_APP_ID` / `_APP_SECRET` are accepted |
| `MA3_OIDC_*` | optional self-host OIDC |
| `MA3_EMBEDDING_BASE_URL` / `_API_KEY` / `_MODEL` / `_DIM` | unset = lexical-only |
| `MA3_PADDLE_*` | billing (ignored by self-host) |
| `MA3_MAIL_*` | notification mail |
| `MA3_COMMONS_ENABLED` | self-host default `false` |
| `MA3_BIND` / `MA3_LISTEN` | bind address; blue/green sets `MA3_LISTEN`; default `127.0.0.1:8000` |
| `MA3_DB_MAX_CONNECTIONS` | pool size, default 20 |
| `MA3_SERVICE_VERSION` | optional version reported by `/healthz` and `ma3_whoami` |
| `MA3_METRICS_TOKEN` | optional Bearer token for `/metrics` from non-loopback |

`/metrics` is served only to loopback clients or callers presenting
`Authorization: Bearer $MA3_METRICS_TOKEN` when that variable is set; otherwise
it returns 404.

## Deploy and rollback

```bash
./deploy/rust/deploy.sh /path/to/deploy.env deploy
./deploy/rust/deploy.sh /path/to/deploy.env status
./deploy/rust/deploy.sh /path/to/deploy.env rollback
```

The deploy config file is host-owned and provides `REMOTE_HOST`, `REMOTE_USER`,
`REMOTE_DIR`, `ALLOWED_HOSTS`, and optionally `SSH_KEY`, `PORT_A/PORT_B`,
`CADDY_UPSTREAM_FILE`, `CADDY_RELOAD_CMD`, `MA3_ENV_FILE`, `SERVICE_VERSION`,
`RELEASES_DIR`, timeouts and smoke-gate commands.

Deploy steps:

1. Guard the host against `ALLOWED_HOSTS`.
2. Use `MA3_RUST_BINARY` or run `build-linux.sh`; refuse anything that is not a
   Linux x86_64 ELF.
3. Upload to `releases/<sha>/bin/ma3` plus the blue/green helpers.
4. Run `ma3 migrate` remotely with the env file **before** the switch; a failure
   aborts and leaves the live slot untouched.
5. Call `bluegreen.sh deploy` (start green, wait `/healthz`, optional gates,
   switch Caddy upstream, drain old slot).

`rollback` and `status` forward the same host configuration to
`bluegreen.sh`. State lives in `$RUN_DIR/data/bluegreen` and records
`active_*` / `previous_*` (port, pid, release, binary, asset dir, service
version). Rollback starts the previous immutable release and swaps state so a
second rollback is immediately reversible.

## Cutover from v1

Follow [v1-migration §7](../../docs/v2/v1-migration.md#7-切换步骤):

1. Rehearse on a `pg_dump` restore.
2. `ma3 migrate` then `ma3 migrate-v1`; run `ma3 migrate-v1 --verify-only` and
   require every check (including V11 search smoke) to pass.
3. Only then switch Caddy to the v2 release. Keep the v1 binary and `public`
   tables for the two-week rollback window.

## Self-host

See [`deploy/self-host`](../self-host/). The image runs `ma3 migrate` then
`ma3 serve` on `0.0.0.0:8000` with `MA3_MODE=selfhost` and
`MA3_COMMONS_ENABLED=false`, backed by `pgvector/pgvector:pg16`.
