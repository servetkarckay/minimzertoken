---
description: Summarize MinimizerToken state and manage learned facts, config and maintenance
---

Run `minimzertoken summary` in the current working directory and report the standardized summary:

- last nudge time
- active fact count (and injectable count)
- envelope sample count (and learned envelope if available)

If `$ARGUMENTS` is provided:

- `explain <fact-id>`: run `minimzertoken microskills explain <fact-id>` and summarize confirming/contradicting sessions, score, re-fire rate and state reason.
- `forget <fact-id>`: run `minimzertoken microskills forget <fact-id>`.
- `unforget <fact-id>`: run `minimzertoken microskills unforget <fact-id>`.
- `doctor`: run `minimzertoken doctor` and report checks.
- `config`: run `minimzertoken config show`.
- `replay <export.json>` or `simulate <export.json>`: run `minimzertoken replay <export.json>` (offline; does not touch live state).
- `gc [older-than]`: run `minimzertoken gc --older-than <duration> --dry-run` first, then without `--dry-run` only if the user confirms.
- `reset <repo-key>`: confirm with the user before running `minimzertoken reset --repo <repo-key>`.

Keep the result concise. Do not invent facts that are not shown.
