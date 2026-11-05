# Rust operations (ma3 2.0)

Default deployment path for the compiled Rust application. A v2 release is an
immutable directory with `bin/ma3` and `runtime.env`; all web assets are
embedded, so there is no client bundle. `deploy/rust/deploy.sh` installs the
systemd slot template, uploads the release, runs `ma3 migrate` against the host
env file, and only then invokes the readiness/public-smoke gated blue/green
helper. Both blue and green slots run under systemd as `ma3@<port>.service`, so
the live process restarts after a crash or reboot.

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

Preferred (production): let the host download the release asset that
`.github/workflows/release.yml` publishes for every green `main` commit
(`build-<sha12>`, zstd + sha256). The operator only needs the commit pushed;
nothing large crosses the operator's uplink. The host reads a read-only,
repo-scoped GitHub token from `$REMOTE_DIR/github-release-token` (mode 600).

```bash
git push origin main            # CI, then the release workflow, build the binary
ARTIFACT_SOURCE=github ./deploy/rust/deploy.sh deploy/deploy.ma3.io.env deploy
```

Without `ARTIFACT_SOURCE=github` the script builds locally (Docker) and uploads
a zstd-compressed binary (~7 MB instead of ~35 MB), verifying sha256 on the host.

```bash
./deploy/rust/deploy.sh /path/to/deploy.env deploy
./deploy/rust/deploy.sh /path/to/deploy.env status
./deploy/rust/deploy.sh /path/to/deploy.env rollback
./deploy/rust/deploy.sh /path/to/deploy.env migrate-from-legacy-unit
```

The deploy config file is host-owned and provides `REMOTE_HOST`, `REMOTE_USER`,
`REMOTE_DIR`, `ALLOWED_HOSTS`, and optionally `SSH_KEY`, `PORT_A/PORT_B` (or the
older `BLUE_GREEN_PORT_A/B` names), `CADDY_UPSTREAM_FILE`, `CADDY_RELOAD_CMD`,
`MA3_ENV_FILE` (default `$REMOTE_DIR/ma3-v2.env`), `SERVICE_VERSION`,
`RELEASES_DIR`, timeouts and the `SMOKE_CMD` / `PUBLIC_SMOKE_CMD` gates. Smoke
commands receive `MA3_PORT`, `MA3_SLOT_PORT` and `MA3_READYZ_URL` for the idle
slot.

Deploy steps:

1. Guard the host against `ALLOWED_HOSTS`.
2. Use `MA3_RUST_BINARY` or run `build-linux.sh`; refuse anything that is not a
   Linux x86_64 ELF.
3. Upload the release to `releases/<sha>/` (`bin/ma3` + `runtime.env`), install
   `ma3@.service` at `/etc/systemd/system/ma3@.service`, run
   `systemctl daemon-reload`, and install the helpers in `$REMOTE_DIR/bin/`.
4. Run `ma3 migrate` remotely with the env file **before** the switch; a failure
   aborts and leaves the live slot untouched. The blue/green helper never runs
   migrations or edits `ma3-v2.env`.
5. Call `bluegreen.sh deploy` with `RELEASE_DIR`/`RELEASE_ID`: record the idle
   slot's release, `systemctl restart ma3@<idle>`, wait for `/readyz`, run the
   optional smoke gates, switch the Caddy upstream, update `active_*` /
   `previous_*` and the `current`/`previous` symlinks, `systemctl enable` the
   new slot, drain, then `systemctl disable --now` the old slot and update
   `prometheus-targets.json` when present.

`rollback` starts the recorded previous release on the idle port through the
same systemd flow and swaps state/symlinks, so a second rollback is immediately
reversible. `status` prints the active/previous release+port and
`systemctl is-active` for both slot units.

State lives in `$RUN_DIR/data/bluegreen`:

- `active_*` / `previous_*` describe the release and loopback port.
- `slot_<port>_asset_dir`, `slot_<port>_release`,
  `slot_<port>_service_version` are read by `run-slot.sh` when systemd starts
  that slot.
- `prometheus-targets.json` is rewritten after a successful switch when it
  already exists.

### systemd units

`ma3@.service` is a template unit; the instance is the loopback port. Each
instance runs `/opt/ma3_deploy/bin/run-slot.sh <port>`, which sources the
release's `runtime.env`, exports `MA3_LISTEN=127.0.0.1:<port>` and
`MA3_SERVICE_VERSION`, changes into the release directory, and execs
`<release>/bin/ma3 serve` (logging to `$RUN_DIR/logs/ma3-<port>.log`).
`Restart=on-failure` and `TimeoutStopSec=30` replace the old `nohup` process
management.

## One-time migration from the legacy unit

Older hosts run `ma3-active.service`, whose process is not managed as a
blue/green slot. The new helper refuses `deploy`/`rollback` while that unit is
active, so a normal deploy first installs the release, `ma3@.service` and
`run-slot.sh`, runs migrations, and then stops at the blue/green step with a
clear message. Finish the one-time move with:

```bash
./deploy/rust/deploy.sh /path/to/deploy.env migrate-from-legacy-unit
```

The action is idempotent. If `ma3-active.service` is not active it prints
"nothing to migrate" and exits 0. Otherwise it records `slot_<active_port>_*`
from the existing `active_*` state, starts the same release on the idle port via
`ma3@<idle>`, waits for `/readyz`, switches Caddy to the idle slot, drains,
`systemctl disable --now ma3-active`, and records the new active state. It never
tries to start `ma3@<active_port>` while the legacy unit still owns that port,
so there is no downtime. Run a normal `deploy` again to roll out the new
release on top of the migrated state.

## Cutover from v1 data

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
