# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Unreleased — 2.0

### Changed

- Start of 2.0 rewrite; legacy Python server, client sync scripts, eval harness and v1 docs removed.

## [Unreleased]

### Added

- Self-host local auth, first-run setup, portal REST (orgs/libraries/admin), org invites & member aliases
- Public legal draft docs under `docs/07-commercial/legal/`
- GitHub Actions CI (unit, integration, **integration-postgres**, self-host Docker build)
- `CONTRIBUTING.md`, Issue/PR templates, English README gateway
- `scripts/file_design_backlog_issues.sh` to turn design backlog into GitHub Issues
- Phase 0 off-host uptime probe: `deploy/observability/probe_ma3.sh` (+ systemd examples)
- Phase 1 Prometheus metrics: `GET /metrics` (`MA3_METRICS_ENABLED`, default off), HTTP + MCP tool series, SaaS scrape compose under `deploy/observability/`
- Phase 2/3 observability: Alertmanager alerts, SLO-1–3 recording rules, Grafana dashboard, `run_saas_stack.sh`

### Changed

- **Docs language policy:** English is the default for `README.md` and `docs/**/*.md`; Chinese retained as sibling `*.zh.md` files (former `README.en.md` removed)
- Observability decisions ratified for issue #5 (metrics off by default on self-host; same-host Prometheus later; webhook paging; internal SLO-1–3 first) — see `docs/09-engineering/design-archive/25-metrics-slo-decisions.md`

### Support posture

- All tiers: community **best-effort**, **no SLA** today; formal SLA remains a v1.1+ planning item for paid tiers
