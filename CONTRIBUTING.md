# Contributing to ma3

Thanks for helping. The current design lives in [`docs/v2/`](docs/v2/README.md);
read it before changing behavior.

## Language policy

- Source code and comments are English.
- Default docs are English; Chinese siblings use `*.zh.md`.
- Update the English document first when behavior changes.

## Development workflow

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Tests require `DATABASE_URL` pointing at PostgreSQL with `pgvector`.

When a change adds or modifies `sqlx::query!` calls, regenerate the offline
query data so CI can compile without a database:

```bash
cargo sqlx prepare --workspace
```

Commit the resulting `.sqlx/` directory.

## Pull requests

1. Keep changes focused; prefer small PRs.
2. Run fmt, clippy and tests before opening a PR.
3. Behavior or API changes update the matching English doc under `docs/v2/`.
4. Architecture changes need a decision-log entry in `docs/v2/`.
5. Do not commit secrets or `deploy.*.env` files.
6. Fill the PR template and link issues when applicable.

## License

Contributions are accepted under the Apache License 2.0 (`LICENSE`).
