# Agent notes for this repository

## Build and test (local, macOS)
- Toolchain is workspace-local: `export CARGO_HOME=$PWD/.tools/cargo RUSTUP_HOME=$PWD/.tools/rustup PATH=$PWD/.tools/cargo/bin:$PATH`
- macOS 27 SDK stubs break linking: `export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk`
- Postgres for tests: `DATABASE_URL='postgres://ma3:ma3dev@127.0.0.1:15434/ma3?options=-c%20search_path%3Dma3v2%2Cpublic'`
- Checks: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo sqlx prepare --workspace --check`, `SQLX_OFFLINE=true cargo build --workspace`
- Store timestamps at microsecond precision (clocks are truncated); Linux CI has nanosecond clocks.

## Deploy (production ma3.io, Alibaba Cloud ap-southeast-1)
- Push to `main`; wait for the `ci` and `release` workflows (release publishes `build-<sha12>`).
- `ARTIFACT_SOURCE=github ./deploy/rust/deploy.sh deploy/deploy.ma3.io.env deploy` (host pulls from GitHub, ~1 min).
- The direct link from the operator (Beijing) to the host is lossy (~200 ms RTT, ~10% loss): avoid large uploads.
- Blue/green slots are systemd units `ma3@8000` / `ma3@8001`; `deploy.sh … rollback` switches back.

## Design docs
- `docs/v2/` (decision log, product design, architecture, implementation plan, v1 migration).
