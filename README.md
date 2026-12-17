# MinimizerToken

Experience-driven token cost control for OpenCode coding agents. It learns
from real sessions which command forms and environment facts actually work
in a repository, injects only the ones that proved useful, and guards against
repetitive loops. Everything runs locally and deterministically - no model
calls, no network.

Binary and package name: `minimzertoken` (the project name is MinimizerToken).

## Features

### Environment facts (`microskills`)

- Fact families: `form_repair` (a failing bare command repaired by a working
  form with the same intent, e.g. `pytest` -> `python -m pytest`),
  `absent_tool` (a missing tool no other form made work) and `env_hint`
  (environment preconditions).
- `cwd` scoping: facts can apply only in a subdirectory of the repository.
- Lifecycle with an evidence gate: a candidate becomes `ACTIVE` after 3
  distinct confirmations; an active fact is injected only after it has been
  exercised at least 4 times and fired at least 40% of the time. Facts are
  retired when their score decays below zero or when contradicted.
- Confirming/contradicting sessions are tracked; `microskills explain <id>`
  shows them with the score, re-fire rate and the ACTIVE/RETIRED reason.
- Injection is rendered from active facts with a greedy budget
  (`microskills_max_facts`, `microskills_max_tokens`); `injection.json`
  records the selected ids plus skipped/over-budget counts.

### Loop guard

Per prompt-turn it tracks edit churn (edits to one file), distinct edited
files, error outputs, recurring identical failure signatures, and overall
stagnation, with a backstop. Depending on the profile
(`conservative`/`default`/`aggressive`) it nudges or aborts. After a nudge it
records whether the failure signature changed
(`failure_signature_changed`), so nudge effectiveness is measurable.

### Offline replay

`simulate` / `replay <session-export.json>` runs a saved export against the
conservative, default and aggressive profiles and reports envelopes,
thresholds, nudges and actions - without touching live sessions.

### Durable, private state

- State lives under `~/.minimizertoken` (override `MINIMIZERTOKEN_HOME`):
  per-repository env facts, injection, envelope, notices and config.
- Atomic writes (temp + fsync + rename) and advisory file locking for every
  read-modify-write of `envfacts.json`, `injection.json`, `envelope.json`,
  `notices.json` and `config.json`.
- Secret-looking values are redacted from `events.jsonl`, `ledger.jsonl`,
  `errors.log` and `microskills show --json` (`redact_logs`).
- Exported OpenCode sessions are pruned after `sessions_ttl_days`.

### Maintenance

- `summary` - standardized window summary: last nudge time, active fact
  count, envelope sample count (used by `/minimzertoken`).
- `gc --older-than 30d [--dry-run]` - remove old exports/logs.
- `reset --repo <key> [--dry-run]` - clear one repository's learned data.
- `doctor` - plugin path/readability, disk usage, stale sessions,
  `MINIMIZERTOKEN_*` vs legacy `TE_*` override conflicts.

## Configuration

Global config at `~/.minimizertoken/config.json`, plus a per-repository
`config.json` that overrides it.

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Master switch. |
| `microskills` | `"envfacts"` | `off`, `envfacts` or `envfacts+distiller`. |
| `microskills_max_facts` | `4` | Maximum facts injected at session start. |
| `microskills_max_tokens` | budget | Cap for the injected block. |
| `loopguard` | `"nudge"` | Loop-guard action. |
| `loopguard_aggr` | `"default"` | `conservative`, `default` or `aggressive`. |
| `loopguard_nudges` | limit | Maximum nudges per session. |
| `sessions_ttl_days` | `30` | TTL for exported session files. |
| `redact_logs` | `true` | Redact secret-looking values in logs. |

Environment overrides: `MINIMIZERTOKEN_DISABLE`, `MINIMIZERTOKEN_MICROSKILLS`,
`MINIMIZERTOKEN_LOOPGUARD`, `MINIMIZERTOKEN_LOOPGUARD_AGGR`,
`MINIMIZERTOKEN_LOOPGUARD_NUDGES`, `MINIMIZERTOKEN_JUDGE`,
`MINIMIZERTOKEN_SESSIONS_TTL_DAYS`, `MINIMIZERTOKEN_REDACT_LOGS`,
`MINIMIZERTOKEN_HOME`. Legacy `TE_*` equivalents are still read;
`MINIMIZERTOKEN_*` wins when both are set (conflicts are reported by
`doctor`).

## CLI

```bash
minimzertoken status                 # window status
minimzertoken summary                # last nudge, active facts, envelope samples
minimzertoken config show|get|set|unset
minimzertoken microskills show [--json] [--repo PATH]
minimzertoken microskills explain <fact-id>
minimzertoken microskills forget <fact-id>
minimzertoken microskills unforget <fact-id>
minimzertoken repos
minimzertoken fold <session-export.json>
minimzertoken simulate <session-export.json>   # offline profile replay
minimzertoken replay <session-export.json>     # alias
minimzertoken gc --older-than 30d [--dry-run] [--json]
minimzertoken reset --repo <key> [--dry-run]
minimzertoken doctor [--json]
minimzertoken install-plugin [--config-dir DIR] [--no-link]
minimzertoken init
minimzertoken version
minimzertoken hook                 # OpenCode plugin dispatcher (internal)
```

## Install

```bash
cd /root/minimzertoken
./install.sh
```

Requires only Rust (`cargo`); the installer and plugin registration are pure
Rust (`install-plugin`). It builds offline by default
(`MINIMIZERTOKEN_ONLINE=1` allows Cargo network access), installs the binary
atomically to `~/.config/opencode/bin/minimzertoken`, writes the OpenCode
plugin/command/skill files, registers the plugin in `opencode.json`
(existing entries preserved, `opencode.json.bak` written first) and
symlinks `/usr/local/bin/minimzertoken` when writable.

## Development

```bash
cargo test --offline
cargo build --release --offline
./tests/smoke.sh
```

Unit tests cover command classification/normalization, fact lifecycle and
promotion/retirement, envelope computation, failure-signature normalization,
redaction, duration parsing and configuration precedence
(CLI/env -> repo config -> global config -> defaults).

## License

MIT. See `LICENSE` and `NOTICE`.
