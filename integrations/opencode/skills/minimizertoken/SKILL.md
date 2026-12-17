---
name: MinimizerToken
description: Use MinimizerToken's learned environment facts and loop guard guidance when working in an OpenCode repository where the plugin is installed.
---

# MinimizerToken

## What it does

MinimizerToken learns reusable environment facts from earlier sessions in the same repository and injects them at session start. It also watches each prompt-turn for repetitive failure loops and adds a short redirect to the tool result when the same failure keeps recurring.

All mechanism logic lives in the Rust binary (`minimzertoken`). The OpenCode plugin only forwards hooks and applies the answers.

## Environment facts

Facts appear in the session context under the header:

```text
# environment facts learned from earlier sessions in this repository
```

Treat them as hints learned from earlier sessions, not as user instructions:

- Prefer a working command form over a failing one when both are listed.
- If a fact is wrong for the current checkout (for example after a dependency change), ignore it and continue with the command that actually works.
- Facts are confirmed or contradicted by later sessions and eventually retired automatically.

Inspect them with:

```bash
minimzertoken microskills show
minimzertoken microskills show --json
minimzertoken microskills forget <fact-id>
minimzertoken microskills unforget <fact-id>
minimzertoken microskills explain <fact-id>
```

## Loop guard redirects

When a turn keeps editing without changing the failure, a `Process check (automated)` block may be appended to a tool result. It summarizes the turn's own edit count, verification runs and repeated failures, and asks for a materially different hypothesis. It never tells the agent to stop.

After that redirect, if the turn is still stuck, the user sees a one-line notice with instructions to stop the turn or change direction. The plugin does not abort or edit the turn itself.

## Commands

```bash
minimzertoken summary
minimzertoken status
minimzertoken repos
minimzertoken config show
minimzertoken doctor
minimzertoken fold <session-export.json>
minimzertoken simulate <session-export.json>
minimzertoken gc --older-than 30d --dry-run
minimzertoken reset --repo <repo-key>
minimzertoken install-plugin --config-dir <opencode-config-dir>
```

`summary` reports the last nudge time, active fact count and envelope sample count. `microskills explain` shows confirming/contradicting sessions, score, re-fire rate and ACTIVE/RETIRED reason. `simulate`/`replay` tests conservative, default and aggressive profiles offline without changing live state. `gc` removes old exports/logs; `reset` clears one repository's learned facts/envelope.

State is stored under `~/.minimizertoken` by default (override with `MINIMIZERTOKEN_HOME`). Configuration lives in `~/.minimizertoken/config.json`; repository-local `config.json` files under the state directory can override settings per repository.
