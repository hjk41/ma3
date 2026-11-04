# Rust operations

Default deployment path for the compiled Rust application. `deploy/rust/deploy.sh`
builds/uses an immutable binary, uploads it with client assets and real Rust
client artifacts, and invokes the health/public-smoke gated blue/green helper. `deploy/rust/build-artifacts.sh`
produces real per-target client binaries and SHA256SUMS. The legacy Python
`deploy/deploy.sh` remains explicitly available for old-release rollback/reference.

Production deployment and acceptance are performed only by the supervisor.

## Server

```bash
ma3 check-config          # redacted public configuration
ma3 migrate               # additive schema/versioned-vector bootstrap
ma3 serve                 # Axum HTTP + MCP + outbox/buffer workers
```

The server never invokes the Python application. Historical Python code/tests
remain only as a differential reference.

## Durable Batch re-embedding

```bash
ma3 reembed start
ma3 reembed plan <migration_id>
ma3 reembed submit <migration_id> --limit 10
ma3 reembed poll <migration_id>
ma3 reembed status <migration_id>
ma3 reembed outbox --limit 100
```

* `plan` is idempotent and groups up to 20 documents per job. Each JSONL line
  contains one document with its own `custom_id` and content hash. This avoids
  ambiguous repeated `index: 0` values returned by Flash for multi-input lines.
* `submit` marks an ambiguous batch-create timeout as `ambiguous`; it never
  automatically re-submits.
* `poll` first reconciles `ambiguous` jobs by provider metadata `chunk_key`.
* Old `record_embeddings` rows are never mutated, so rollback keeps the previous
  vector space intact.

## Blue/green

`bluegreen.sh` is a supervisor-owned helper. It does not SSH or touch remote
hosts itself; it starts an immutable Rust binary on the idle loopback port,
waits for `/healthz`, switches the Caddy upstream snippet, drains the old slot,
and records state for rollback.

```bash
RUN_DIR=/srv/ma3 BINARY=/srv/ma3/releases/<sha>/ma3 RELEASE_ID=<sha> \
SERVICE_VERSION=<semver> ASSET_DIR=/srv/ma3/releases/<sha> \
PORT_A=8000 PORT_B=8001 \
CADDY_UPSTREAM_FILE=/etc/caddy/ma3-upstream.caddy \
./deploy/rust/bluegreen.sh deploy

./deploy/rust/bluegreen.sh status
./deploy/rust/bluegreen.sh rollback
```

Required production values (`RUN_DIR`, `BINARY`, `RELEASE_ID`) are host-owned and
must not be committed. `MA3_ENV_FILE`, when set, is sourced from the host so
credentials stay outside the repository. If unset, `deploy.sh` uses
`$REMOTE_DIR/ma3-rust.env`; an explicit `MA3_ENV_FILE` always overrides it. A
missing configured env file is a warning; health/readiness gates still decide
whether the slot is accepted.

`deploy/rust/deploy.sh <config.env> [deploy|rollback|status]` forwards the same
explicit host configuration for all three actions: `PORT_A/PORT_B`,
`MA3_ENV_FILE`, `CADDY_UPSTREAM_FILE`, `CADDY_RELOAD_CMD`, `SERVICE_VERSION` /
`MA3_SERVICE_VERSION`, `ASSET_DIR`, timeouts, `RELEASES_DIR`, and all smoke gate
commands. Rollback and status never fall back to an implicit environment.

### Packaged release layout

`deploy.sh` publishes each immutable release as:

```text
releases/<sha>/
  bin/ma3
  code/client/...
  code/rust/dist/<target>/ma3
```

The server runs with `cwd=ASSET_DIR=<release dir>`, so the host-owned Rust env
must set `MA3_CLIENT_DIR=code/client` and `MA3_RUST_DIST_DIR=code/rust/dist`.
Those relative paths then resolve inside the immutable release.

Before any SSH mutation, `deploy.sh` verifies the required client bundle files
and at least one real, non-empty executable `dist/<target>/ma3`. It copies
client files from `<repo>/code/client` and artifacts from `MA3_RUST_DIST_DIR`
(relative paths resolve against the repo) or `<repo>/code/rust/dist`. It never
creates or fabricates artifacts; build them with
`deploy/rust/build-artifacts.sh` first.

### Recorded state

State lives in `$RUN_DIR/data/bluegreen`. Each release is recorded consistently:

```text
active_port active_pid active_release active_binary active_asset_dir active_service_version
previous_port previous_pid previous_release previous_binary previous_asset_dir previous_service_version
```

`active_*` is the live release; `previous_*` is the one-step rollback target.
Rollback snapshots the current release before overwriting state, starts the
previous immutable `previous_asset_dir`, and then swaps `active_*`/`previous_*` so
a second rollback is immediately reversible. A process is stopped only after its
PID is verified against the recorded immutable binary: Linux `/proc/<pid>/exe`
mismatches never fall back to a basename match; the portable fallback compares
an exact command argv path. A stale or reused PID is left alone with a warning.

`RELEASES_DIR`, when configured, keeps `current` and `previous` symlinks aligned
with the recorded asset directories.

### First Python-to-Rust cutover

There is no `active_binary` before the first Rust deploy. The helper therefore:

* prefers `PORT_B`, but checks both slots and starts the first Rust release on
  a port with no listener (the preserved app may be on either slot); it refuses
  if both slots are occupied rather than health-checking an unrelated process;
* records no Rust `previous_*` release (clears stale entries);
* leaves any legacy PID/process alone because there is no recorded Rust binary
  to verify;
* reports `previous port none` and lets `rollback` say no previous release.

Before cutover, root should preserve the old Python release separately (release
directory, env file, exact foreground start command, health URL). Do not point
the Rust `previous_*` state at Python or guess a service name.

### Explicit legacy Python bridge

`legacy-python-bridge.sh` is an intentional, opt-in bridge for that preserved
Python release. It does not SSH, guess host paths, or mutate Rust
`active_*`/`previous_*`. It plans by default:

```bash
RUN_DIR=/srv/ma3 \
LEGACY_RELEASE_DIR=/srv/ma3/legacy/python-<release> \
LEGACY_START_CMD='./.venv/bin/uvicorn app.main:app --host 127.0.0.1 --port 8000' \
LEGACY_ENV_FILE=/srv/ma3/legacy/python.env \
LEGACY_PORT=8000 \
CADDY_UPSTREAM_FILE=/etc/caddy/ma3-upstream.caddy \
CADDY_RELOAD_CMD='caddy reload --config /etc/caddy/Caddyfile' \
./deploy/rust/legacy-python-bridge.sh plan

LEGACY_PYTHON_CONFIRM=YES ... ./deploy/rust/legacy-python-bridge.sh start
```

Contract:

* `LEGACY_START_CMD` must be a foreground command; it runs with
  `cwd=$LEGACY_RELEASE_DIR`, `MA3_LISTEN=127.0.0.1:$LEGACY_PORT`,
  `PORT=$LEGACY_PORT`, and the bridge env file loaded if configured.
* `start` requires `CADDY_UPSTREAM_FILE`; it health-checks the legacy release,
  then switches the upstream with the same restore-on-failed-reload behavior as
  blue/green.
* On success it writes `$RUN_DIR/data/bluegreen/legacy_bridge_active` plus
  `legacy_bridge_release_dir|port|pid|started_at`. While that marker exists,
  `bluegreen.sh deploy|rollback` refuses to run.
* The marker is deliberately not removed automatically. Root must stop the
  legacy process and remove the marker before another Rust operation; this
  prevents an implicit bridge from silently fighting the Rust state machine.
  Restore the upstream to the recorded Rust `active_port` (or run a reviewed
  Rust deploy) before removing the marker.
* `plan` and `status` are read-only. There is no automatic stop action.

`deploy/rust/deploy.sh` uploads `run-active.sh`, `legacy-python-bridge.sh`, and
`ma3-active.service` into `$REMOTE_DIR/bin` during a deploy. It never installs or
enables a systemd unit.

### Optional systemd startup

The old production app is not assumed to have a `ma3.service`. Use
`ma3-active.service` as a template if a managed restart is required. The helper
`run-active.sh` reads the recorded `active_binary`, `active_asset_dir`,
`active_port`, and service version, sources the configured env file, writes its
own PID to `active_pid`, `cd`s to the immutable asset directory, and execs the
recorded binary. Reboots therefore return to the recorded release rather than a
guessed path. If no active release is recorded, or a legacy bridge marker is
active, the helper refuses to start.

```ini
Environment=RUN_DIR=/srv/ma3
Environment=MA3_ENV_FILE=/srv/ma3/ma3-rust.env
ExecStart=/srv/ma3/bin/run-active.sh
```

Installation and `systemctl enable` remain root-owned live operations.

## Tests

```bash
code/server/.venv/bin/python -m pytest code/rust/migration/acceptance/test_bluegreen.py -q
cargo test -p ma3 --test supervisor_sync_client   # unaffected client contract
```

All blue/green tests use isolated fixture servers and files; none touch
production.
