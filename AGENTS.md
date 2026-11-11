# Agent notes for this repository

## Build and test (local, macOS)
- Toolchain is workspace-local: `export CARGO_HOME=$PWD/.tools/cargo RUSTUP_HOME=$PWD/.tools/rustup PATH=$PWD/.tools/cargo/bin:$PATH`
- macOS 27 SDK stubs break linking: `export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk`
- Postgres for tests: `DATABASE_URL='postgres://ma3:ma3dev@127.0.0.1:15434/ma3?options=-c%20search_path%3Dma3v2%2Cpublic'`
- Checks: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo sqlx prepare --workspace --check`, `SQLX_OFFLINE=true cargo build --workspace`
- Store timestamps at microsecond precision (clocks are truncated); Linux CI has nanosecond clocks.

## Deploy (production ma3.io, Tencent Cloud Lighthouse Hong Kong — migrated 2026-11-11)
- Host `43.161.193.107` (`ma3-hk`, 锐驰型 2C4G/60G, Ubuntu 24.04); SSH `root@43.161.193.107`
  with local `~/.ssh/id_rsa` (console key name `ma3_hk_deploy`). Old host was Alibaba SG `47.84.49.254`.
- Push to `main`; wait for the `ci` and `release` workflows (release publishes `build-<sha12>`).
- `ARTIFACT_SOURCE=github ./deploy/rust/deploy.sh deploy/deploy.ma3.io.env deploy` (host pulls from GitHub, ~1 min).
- Blue/green slots are systemd units `ma3@8000` / `ma3@8001`; `deploy.sh … rollback` switches back.
- Caddy 2.11.x serves `ma3.io` + `www` (systemd `caddy.service`, drop-in sets `XDG_DATA_HOME=/`,
  certs at `/caddy`, config `/etc/caddy/Caddyfile` imports `cloudflare-trusted.caddy`).
- PG `ma3db` in docker `ma3-pg` (pgvector/pgvector:pg15, loopback :5432, data `/data/pg-docker`,
  env `/root/ma3-pg.env`); monitoring stack on host network (prom/grafana/alertmanager loopback).
- DNS lives at Cloudflare (zone `ma3.io`, NS kay/wilson) — **all records DNS-only**; CF proxy
  measured slower than direct (~1.3s vs ~0.8s health) so proxying is off; see `deploy/cloudflare/README.md`.
- Lighthouse cloud firewall: TCP 22/80/443 + ICMP open (console → 实例 → 防火墙).

## Design docs
- `docs/v2/` (decision log, product design, architecture, implementation plan, v1 migration).
