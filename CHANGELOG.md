# Changelog

All notable changes to this project are documented here.

## 0.2.0

### Added

- Durable state: atomic temp+fsync+rename writes and advisory file locking for
  env facts, injection, envelope, notices and configuration.
- Secret redaction in `events.jsonl`, `ledger.jsonl`, `errors.log` and
  `microskills show --json` (`redact_logs`).
- Configurable TTL for exported OpenCode sessions (`sessions_ttl_days`).
- `microskills explain <fact-id>`: confirming/contradicting sessions, score,
  re-fire rate and ACTIVE/RETIRED reason.
- Extensible fact model: `cwd` scope and `env_hint` preconditions, still
  respecting the token budget.
- Greedy budget selection recorded in `injection.json` (selected ids,
  skipped and over-budget counts).
- Offline `simulate` / `replay` of session exports against the conservative,
  default and aggressive profiles.
- Loop-guard ledger metric for whether the failure signature changed after a
  nudge.
- Expanded `doctor`: plugin path/readability, disk usage, stale sessions,
  `MINIMIZERTOKEN_*` vs legacy `TE_*` conflicts.
- `gc --older-than <duration> [--dry-run]` and `reset --repo <key>`.
- Standardized `summary` (last nudge, active facts, envelope samples) used by
  `/minimzertoken`.
- `install-plugin` subcommand; `install.sh` no longer needs Node.js.

## 0.1.0

- Initial release: environment-fact learning (`form_repair`, `absent_tool`),
  ACTIVE lifecycle with a re-fire gate, budgeted injection, loop guard with
  nudges/aborts, OpenCode plugin hooks, and the `status`, `config`,
  `microskills`, `fold`, `doctor` and `init` commands.
