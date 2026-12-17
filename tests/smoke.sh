#!/usr/bin/env bash
# Smoke tests for MinimizerToken using an isolated state directory.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${MINIMIZERTOKEN_BIN:-$REPO/target/release/minimzertoken}"
[ -x "$BIN" ] || { echo "binary not built: $BIN" >&2; exit 1; }
command -v node >/dev/null || { echo "node is required for smoke tests" >&2; exit 1; }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
export MINIMIZERTOKEN_HOME="$TMP/home"
WORK="$TMP/repo"
mkdir -p "$WORK"
FIXTURE="$REPO/tests/fixtures/export.json"

fail() { echo "FAIL: $*" >&2; exit 1; }

# 1. Micro-skills: repeated fold promotes and renders an environment fact.
for i in 1 2 3 4 5 6; do
  "$BIN" fold "$FIXTURE" --repo "$WORK" >/dev/null
done
"$BIN" microskills show --repo "$WORK" > "$TMP/micro.txt"
grep -q "ACTIVE" "$TMP/micro.txt" || fail "fact was not promoted to ACTIVE"
grep -q 'python -m pytest' "$TMP/micro.txt" || fail "claim missing"
grep -q "injectable" "$TMP/micro.txt" || fail "fact is not injectable"
"$BIN" microskills ignore-unknown >/dev/null 2>&1 && fail "unknown subcommand accepted" || true

# 2. Forgetting and restoring a fact updates injection.
ID="$(node -e 'const fs=require("fs");const t=fs.readFileSync(process.argv[1],"utf8");const m=t.match(/\[ACTIVE\]\s+(\S+)/);if(!m)process.exit(1);console.log(m[1])' "$TMP/micro.txt")"
"$BIN" microskills forget "$ID" --repo "$WORK" >/dev/null
"$BIN" microskills show --repo "$WORK" | grep -q "forgotten" || fail "forget did not record fact"
"$BIN" microskills unforget "$ID" --repo "$WORK" >/dev/null
"$BIN" microskills show --repo "$WORK" | grep -q "ACTIVE" || fail "unforget did not restore fact"

# 3. Hook flow: SessionStart injects facts, warm-up learns envelope, spiral gets nudge then notice.
node - "$BIN" "$WORK" <<'NODE'
const { spawnSync } = require("node:child_process")
const [bin, repo] = process.argv.slice(2)
const call = (payload) => {
  const r = spawnSync(bin, ["hook"], {
    input: JSON.stringify({ session_id: "ses_smoke", cwd: repo, ...payload }),
    encoding: "utf8",
    env: process.env,
  })
  if (r.status !== 0) throw new Error(`hook exited ${r.status}: ${r.stderr}`)
  return JSON.parse(r.stdout.trim().split("\n").pop() || "{}")
}
const start = call({ hook_event_name: "SessionStart", source: "startup" })
const ctx = start?.hookSpecificOutput?.additionalContext || ""
if (!ctx.includes("environment facts learned")) throw new Error("SessionStart did not inject facts")
if (!ctx.includes("python -m pytest")) throw new Error("SessionStart injection missing claim")

for (let t = 0; t < 5; t++) {
  call({ hook_event_name: "UserPromptSubmit", prompt_id: `ses_smoke:warm${t}`, prompt: "fix" })
  call({ hook_event_name: "PostToolUse", prompt_id: `ses_smoke:warm${t}`, tool_name: "edit",
         tool_input: { path: `f${t}.py` }, tool_response: { content: "ok", isError: false, exit_code: 0 } })
  call({ hook_event_name: "PostToolUse", prompt_id: `ses_smoke:warm${t}`, tool_name: "bash",
         tool_input: { command: "python -m pytest -q" },
         tool_response: { content: "3 passed in 0.1s", isError: false, exit_code: 0 } })
  call({ hook_event_name: "Stop", prompt_id: `ses_smoke:warm${t}`, stopped_normally: true })
}

call({ hook_event_name: "UserPromptSubmit", prompt_id: "ses_smoke:bad", prompt: "fix failing tests" })
let nudged = false
let stuck = false
for (let i = 0; i < 40 && !(nudged && stuck); i++) {
  call({ hook_event_name: "PostToolUse", prompt_id: "ses_smoke:bad", tool_name: "edit",
         tool_input: { path: "app.py" }, tool_response: { content: "ok", isError: false, exit_code: 0 } })
  const out = call({ hook_event_name: "PostToolUse", prompt_id: "ses_smoke:bad", tool_name: "bash",
         tool_input: { command: "python -m pytest -q" },
         tool_response: { content: "FAILED test_app.py::test_x - AssertionError: assert 1 == 2", isError: true, exit_code: 1 } })
  if (out?.hookSpecificOutput?.additionalContext?.includes("Process check (automated)")) nudged = true
  if (typeof out?.systemMessage === "string" && out.systemMessage.includes("still looks stuck")) stuck = true
}
if (!nudged) throw new Error("loop guard never produced a nudge")
if (!stuck) throw new Error("loop guard never produced a stuck notice")
call({ hook_event_name: "Stop", prompt_id: "ses_smoke:bad", stopped_normally: true })
NODE

# 4. Status and config round-trip.
"$BIN" status --repo "$WORK" > "$TMP/status.txt"
grep -q "loop guard nudges: 1" "$TMP/status.txt" || fail "status nudges count wrong"
grep -q "stuck notices: 1" "$TMP/status.txt" || fail "status aborts count wrong"
"$BIN" config set loopguard.min_turns 30 >/dev/null
[ "$("$BIN" config get loopguard.min_turns)" = "30" ] || fail "config set/get failed"
"$BIN" config unset loopguard.min_turns >/dev/null
"$BIN" config set microskills off >/dev/null
[ "$("$BIN" config get microskills)" = "off" ] || fail "config microskills off failed"
"$BIN" config set microskills envfacts >/dev/null
"$BIN" doctor --json > "$TMP/doctor.json"
grep -q '"state_directory"' "$TMP/doctor.json" || fail "doctor output invalid"


# 4b. Explain, standardized summary, offline replay, gc/reset and doctor expansion.
ID="$(MINIMIZERTOKEN_HOME="$TMP/home" "$BIN" microskills show --json --repo "$WORK" | python3 -c 'import json,sys; rows=json.load(sys.stdin)["facts"]; print(rows[0]["id"])')"
"$BIN" microskills explain "$ID" --repo "$WORK" > "$TMP/explain.txt"
grep -q "confirming sessions:" "$TMP/explain.txt" || fail "explain omitted confirming sessions"
grep -q "re-fire rate:" "$TMP/explain.txt" || fail "explain omitted re-fire rate"
grep -q "state: ACTIVE" "$TMP/explain.txt" || fail "explain omitted state"
"$BIN" microskills explain "$ID" --json --repo "$WORK" > "$TMP/explain.json"
grep -q '"reason"' "$TMP/explain.json" || fail "explain json omitted reason"

"$BIN" summary --repo "$WORK" > "$TMP/summary.txt"
grep -q "last nudge:" "$TMP/summary.txt" || fail "summary omitted last nudge"
grep -q "active facts:" "$TMP/summary.txt" || fail "summary omitted active facts"
grep -q "envelope samples:" "$TMP/summary.txt" || fail "summary omitted envelope samples"
"$BIN" summary --json --repo "$WORK" > "$TMP/summary.json"
grep -q '"active_fact_count"' "$TMP/summary.json" || fail "summary json missing active count"
grep -q '"envelope_sample_count"' "$TMP/summary.json" || fail "summary json missing envelope samples"

"$BIN" simulate "$FIXTURE" --repo "$WORK" --json > "$TMP/simulate.json"
grep -q '"live_state_modified": false' "$TMP/simulate.json" || fail "simulate did not stay offline"
grep -q '"conservative"' "$TMP/simulate.json" || fail "simulate missing conservative profile"
grep -q '"default"' "$TMP/simulate.json" || fail "simulate missing default profile"
grep -q '"aggressive"' "$TMP/simulate.json" || fail "simulate missing aggressive profile"
"$BIN" replay "$FIXTURE" --repo "$WORK" > "$TMP/replay.txt"
grep -q "offline replay" "$TMP/replay.txt" || fail "replay failed"

mkdir -p "$TMP/home/opencode-sessions"
printf '{}\n' > "$TMP/home/opencode-sessions/old.json"
touch -d "40 days ago" "$TMP/home/opencode-sessions/old.json"
"$BIN" gc --older-than 30d --dry-run --json > "$TMP/gc-dry.json"
grep -q '"dry_run": true' "$TMP/gc-dry.json" || fail "gc dry-run not reported"
[ -f "$TMP/home/opencode-sessions/old.json" ] || fail "gc dry-run deleted a file"
"$BIN" gc --older-than 30d --json > "$TMP/gc.json"
[ ! -f "$TMP/home/opencode-sessions/old.json" ] || fail "gc did not delete old export"

KEY="$("$BIN" microskills show --json --repo "$WORK" | python3 -c 'import json,sys; print(json.load(sys.stdin)["key"])')"
"$BIN" reset --repo "$KEY" > "$TMP/reset.txt"
grep -q "Reset learned data" "$TMP/reset.txt" || fail "reset did not report"
[ ! -f "$TMP/home/repos/$KEY/envfacts.json" ] || fail "reset did not clear envfacts"
[ ! -f "$TMP/home/repos/$KEY/envelope.json" ] || fail "reset did not clear envelope"

grep -q '"plugin_path"' "$TMP/doctor.json" || fail "doctor missing plugin_path"
grep -q '"disk_usage"' "$TMP/doctor.json" || fail "doctor missing disk_usage"
grep -q '"stale_sessions"' "$TMP/doctor.json" || fail "doctor missing stale_sessions"
grep -q '"env_override_conflicts"' "$TMP/doctor.json" || fail "doctor missing env conflicts"

# 4c. Installer is pure Rust, backs up opencode.json and preserves existing entries.
CFG="$TMP/opencode"
mkdir -p "$CFG"
printf '{"plugins":["/keep/me"],"mcp":{"existing":{}},"theme":"keep"}\n' > "$CFG/opencode.json"
chmod 600 "$CFG/opencode.json"
"$BIN" install-plugin --config-dir "$CFG" --no-link > "$TMP/install.txt"
[ -f "$CFG/opencode.json.bak" ] || fail "install-plugin did not create backup"
[ -x "$CFG/bin/minimzertoken" ] || fail "install-plugin did not install binary"
[ -f "$CFG/minimzertoken/plugin/index.ts" ] || fail "install-plugin did not write plugin"
python3 - "$CFG/opencode.json" <<'PYVERIFY'
import json, sys
with open(sys.argv[1]) as fh:
    data = json.load(fh)
assert "/keep/me" in data["plugins"], data
assert any(p.endswith("/minimzertoken/plugin") for p in data["plugins"]), data
assert data["mcp"] == {"existing": {}}, data
assert data["theme"] == "keep", data
PYVERIFY

# 4d. JSONL logs redact secret-looking values.
SECRET="ghp_abcdefghijklmnopqrstuvwxyz123456"
printf '{"hook_event_name":"UserPromptSubmit","session_id":"ses_redact","cwd":"%s","prompt_id":"%s"}\n' "$WORK" "$SECRET" | "$BIN" hook >/dev/null
for LOG in "$TMP"/home/repos/*/events.jsonl "$TMP"/home/repos/*/ledger.jsonl; do
  [ -f "$LOG" ] || continue
  if grep -q "$SECRET" "$LOG"; then fail "secret leaked into JSONL logs"; fi
done
if ! grep -q '\[REDACTED\]' "$TMP"/home/repos/*/events.jsonl; then fail "redaction marker missing from JSONL logs"; fi

# 5. CLI output English-only sanity (no non-ASCII control labels).
if LC_ALL=C grep -nP '[^\x00-\x7F]' "$TMP/status.txt" "$TMP/micro.txt"; then
  fail "CLI output contains non-ASCII text"
fi

echo "smoke tests passed"
