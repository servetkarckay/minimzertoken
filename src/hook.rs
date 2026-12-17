use crate::config::Config;
use crate::envfacts::EnvFacts;
use crate::loopguard::{record_turn, Tracker, TurnGuard};
use crate::observe::parse_transcript;
use crate::store::{RepoStore, Store};
use crate::util::{read_json, sha256_hex, safe_session_file, write_json, now_unix};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SessionState {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub started: u64,
    #[serde(default)]
    pub updated: u64,
    #[serde(default)]
    pub turn: Option<TurnGuard>,
    #[serde(default)]
    pub turn_count: u32,
    #[serde(default)]
    pub injected_ids: Vec<String>,
    #[serde(default)]
    pub injected_text: String,
    #[serde(default)]
    pub nudges: u32,
    #[serde(default)]
    pub aborts: u32,
    #[serde(default)]
    pub ended: bool,
}

fn session_rel(session_id: &str) -> String {
    format!("sessions/{}", safe_session_file(session_id))
}

fn load_session(repo: &RepoStore, session_id: &str, cwd: &Path) -> SessionState {
    let mut s: SessionState = repo.read_json(&session_rel(session_id)).unwrap_or_default();
    if s.session_id.is_empty() {
        s.session_id = session_id.to_string();
        s.started = now_unix();
    }
    if s.cwd.is_empty() {
        s.cwd = cwd.to_string_lossy().to_string();
    }
    s
}

fn save_session(repo: &RepoStore, s: &mut SessionState) -> Result<()> {
    s.updated = now_unix();
    repo.write_json(&session_rel(&s.session_id), s)
}

fn payload_session_id(p: &Value) -> Option<String> {
    p.get("session_id")
        .or_else(|| p.get("sessionID"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn payload_cwd(p: &Value) -> PathBuf {
    p.get("cwd")
        .or_else(|| p.get("directory"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn text_of_content(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(s) => s.clone(),
                Value::Object(obj) => obj
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                _ => String::new(),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Object(obj)) => obj
            .get("text")
            .or_else(|| obj.get("content"))
            .map(|v| text_of_content(Some(v)))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn parse_tool_response(p: &Value) -> (String, bool, Option<i64>) {
    let resp = p.get("tool_response").cloned().unwrap_or(Value::Null);
    let mut output = if let Some(s) = resp.as_str() {
        s.to_string()
    } else if resp.is_object() {
        let content = text_of_content(resp.get("content"));
        if content.is_empty() {
            resp.get("output")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        } else {
            content
        }
    } else {
        p.get("error")
            .and_then(|e| e.as_str().or_else(|| e.get("message").and_then(|m| m.as_str())))
            .unwrap_or("")
            .to_string()
    };
    let mut is_error = resp
        .get("isError")
        .or_else(|| p.get("is_error"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || p.get("hook_event_name").and_then(|v| v.as_str()) == Some("PostToolUseFailure");
    let mut exit_code = resp
        .get("exit_code")
        .or_else(|| resp.get("exit"))
        .or_else(|| resp.get("metadata").and_then(|m| m.get("exit")))
        .or_else(|| resp.get("metadata").and_then(|m| m.get("exit_code")))
        .and_then(|v| v.as_i64());
    if let Some(c) = exit_code {
        if c != 0 {
            is_error = true;
        }
    }
    if is_error && exit_code.is_none() {
        exit_code = Some(1);
    }
    if output.trim().is_empty() {
        if let Some(err) = p.get("error") {
            output = err
                .as_str()
                .map(|s| s.to_string())
                .or_else(|| err.get("message").and_then(|m| m.as_str()).map(|s| s.to_string()))
                .unwrap_or_default();
        }
    }
    (output, is_error, exit_code)
}

fn hook_output(event: &str, additional: Option<String>, notice: Option<String>) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(text) = additional {
        if !text.is_empty() {
            out.insert(
                "hookSpecificOutput".into(),
                json!({
                    "hookEventName": event,
                    "additionalContext": text,
                }),
            );
        }
    }
    if let Some(msg) = notice {
        if !msg.is_empty() {
            out.insert("systemMessage".into(), json!(msg));
        }
    }
    Value::Object(out)
}

pub fn fold_export(
    repo: &RepoStore,
    cfg: &Config,
    transcript: &Path,
    session_id: Option<&str>,
    injected_ids: &[String],
) -> Result<Value> {
    let digest = parse_transcript(transcript)
        .ok_or_else(|| anyhow::anyhow!("could not parse session export at {}", transcript.display()))?;
    let _state_lock = repo.lock()?;
    let mut facts = EnvFacts::load(repo);
    let ids: BTreeSet<String> = injected_ids.iter().cloned().collect();
    facts.fold_session(&digest, &ids, session_id);
    facts.save(repo)?;
    let outcome = facts.render_outcome(cfg, None);
    repo.save_injection_meta(&outcome.text, &outcome.ids, &outcome.metadata())?;
    let active = facts.facts.values().filter(|f| f.injectable()).count();
    let record = json!({
        "kind": "fold",
        "at": now_unix(),
        "session_id": session_id,
        "repo": repo.key,
        "prompts": digest.prompts,
        "calls": digest.calls.len(),
        "edited_files": digest.edited_files,
        "tokens": digest.tokens,
        "cost": digest.cost,
        "models": digest.models,
        "injected_facts": ids.len(),
        "rendered_facts": outcome.ids.len(),
        "rendered_ids": outcome.ids,
        "skipped_ids": outcome.skipped_ids,
        "over_budget_count": outcome.over_budget_count,
        "active_facts": active,
    });
    repo.append_ledger(&record);
    Ok(record)
}

fn close_turn(
    repo: &RepoStore,
    cfg: &Config,
    session: &mut SessionState,
    stopped_normally: bool,
) -> Option<Value> {
    let guard = session.turn.take()?;
    let summary = guard.summary(stopped_normally);
    if guard.cum_turns > 0 {
        record_turn(repo, cfg, &guard, stopped_normally);
        let mut rec = serde_json::Map::new();
        rec.insert("kind".into(), json!("turn"));
        rec.insert("at".into(), json!(now_unix()));
        rec.insert("session_id".into(), json!(session.session_id));
        if let Some(obj) = summary.as_object() {
            for (k, v) in obj {
                rec.insert(k.clone(), v.clone());
            }
        }
        repo.append_ledger(&Value::Object(rec));
        let short = summary
            .get("turn_key")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let _ = short;
    }
    Some(summary)
}

fn session_start(repo: &RepoStore, cfg: &Config, p: &Value, cwd: &Path) -> Result<Value> {
    let sid = payload_session_id(p).unwrap_or_default();
    let mut s = load_session(repo, &sid, cwd);
    let mut additional = None;
    let mut notice = None;
    if cfg.microskills != "off" {
        let facts = EnvFacts::load(repo);
        let outcome = facts.render_outcome(cfg, Some(cwd));
        let text = outcome.text.clone();
        let ids = outcome.ids.clone();
        repo.save_injection_meta(&text, &ids, &outcome.metadata())?;
        if !text.is_empty() {
            let hash = sha256_hex(&text);
            let mut seen = repo.notices();
            let already = seen.get("injection").and_then(|v| v.as_str()) == Some(hash.as_str());
            additional = Some(text.clone());
            s.injected_ids = ids;
            s.injected_text = text;
            if !already {
                let n_facts = s.injected_ids.len();
                notice = Some(format!(
                    "MinimizerToken: added {n_facts} learned fact(s) about {} to this session's context (review with `minimizertoken microskills`).",
                    repo.label()
                ));
                if let Some(obj) = seen.as_object_mut() {
                    obj.insert("injection".into(), json!(hash));
                } else {
                    seen = json!({ "injection": hash });
                }
                repo.save_notices(&seen)?;
            }
        }
    }
    s.ended = false;
    save_session(repo, &mut s)?;
    repo.log_event("session_start", json!({ "session_id": sid }));
    Ok(hook_output("SessionStart", additional, notice))
}

fn user_prompt(repo: &RepoStore, cfg: &Config, p: &Value, cwd: &Path) -> Result<Value> {
    let sid = payload_session_id(p).unwrap_or_default();
    let mut s = load_session(repo, &sid, cwd);
    if cfg.loopguard != "off" {
        if s.turn.as_ref().map(|g| g.cum_turns > 0).unwrap_or(false) {
            close_turn(repo, cfg, &mut s, false);
        }
        let key = p
            .get("prompt_id")
            .and_then(|v| v.as_str())
            .filter(|k| !k.is_empty())
            .map(|k| k.to_string())
            .unwrap_or_else(|| {
                s.turn_count += 1;
                format!("{sid}:{}", s.turn_count)
            });
        s.turn = Some(TurnGuard::new(&key));
        repo.log_event("prompt", json!({ "session_id": sid, "turn_key": key }));
    }
    save_session(repo, &mut s)?;
    Ok(json!({}))
}

fn post_tool(repo: &RepoStore, cfg: &Config, p: &Value, cwd: &Path) -> Result<Value> {
    if cfg.loopguard == "off" {
        return Ok(json!({}));
    }
    let sid = payload_session_id(p).unwrap_or_default();
    let mut s = load_session(repo, &sid, cwd);
    let key = p
        .get("prompt_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if let Some(existing) = &s.turn {
        if !key.is_empty() && !existing.turn_key.is_empty() && existing.turn_key != key {
            close_turn(repo, cfg, &mut s, false);
        }
    }
    if s.turn.is_none() {
        let fallback = if key.is_empty() { format!("{sid}:adhoc") } else { key.clone() };
        s.turn = Some(TurnGuard::new(&fallback));
    }
    let tool_name = p.get("tool_name").and_then(|v| v.as_str()).unwrap_or("");
    let tool_input = p.get("tool_input").cloned().unwrap_or_else(|| json!({}));
    let (output, is_error, exit_code) = parse_tool_response(p);

    let tracker = Tracker::load(repo, cfg);
    let envelope = tracker.envelope();
    let thr = tracker.thresholds();
    let budget = cfg.loopguard_nudges.max(1) as u32;

    let mut notice = None;
    let mut additional = None;
    let mut decision_summary: Option<(String, String)> = None;

    if let Some(guard) = s.turn.as_mut() {
        if let Some((action, reason)) = guard.fold(
            tool_name,
            &tool_input,
            &output,
            is_error,
            exit_code,
            envelope,
            &thr,
            budget,
        ) {
            let short = reason.split(':').next().unwrap_or("stuck").to_string();
            if action == "nudge" {
                let body = guard.nudge_body();
                guard.after_nudge();
                s.nudges += 1;
                additional = Some(body);
                notice = Some(format!(
                    "MinimizerToken nudged this turn ({short}): the same failure kept recurring."
                ));
                decision_summary = Some((action, reason));
            } else if action == "abort" && !guard.abort_delivered {
                guard.abort_delivered = true;
                s.aborts += 1;
                notice = Some(format!(
                    "MinimizerToken: this turn still looks stuck after a redirect ({short}, {} tool calls). Stop this turn and start a new prompt, or tell the agent to try a different hypothesis; the plugin does not stop it itself.",
                    guard.cum_turns
                ));
                decision_summary = Some((action, reason));
            }
        }
    }
    save_session(repo, &mut s)?;
    let event = p
        .get("hook_event_name")
        .and_then(|v| v.as_str())
        .unwrap_or("PostToolUse");
    if let Some((action, reason)) = decision_summary {
        repo.log_event(
            action.as_str(),
            json!({ "session_id": sid, "reason": reason, "tool_calls": s.turn.as_ref().map(|g| g.cum_turns).unwrap_or(0) }),
        );
    }
    Ok(hook_output(event, additional, notice))
}

fn stop(repo: &RepoStore, cfg: &Config, p: &Value, cwd: &Path) -> Result<Value> {
    let sid = payload_session_id(p).unwrap_or_default();
    let mut s = load_session(repo, &sid, cwd);
    let stopped_normally = p
        .get("stopped_normally")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if s.turn.is_some() {
        close_turn(repo, cfg, &mut s, stopped_normally);
        save_session(repo, &mut s)?;
    }
    Ok(json!({}))
}

fn session_end(
    store: &Store,
    repo: &RepoStore,
    cfg: &Config,
    p: &Value,
    cwd: &Path,
) -> Result<Value> {
    let sid = payload_session_id(p).unwrap_or_default();
    let mut s = load_session(repo, &sid, cwd);
    let stopped_normally = p
        .get("stopped_normally")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if s.turn.is_some() {
        close_turn(repo, cfg, &mut s, stopped_normally);
    }
    let transcript = p
        .get("transcript_path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| store.root.join("opencode-sessions").join(format!("{sid}.json")));
    if transcript.is_file() {
        let injected = s.injected_ids.clone();
        match fold_export(repo, cfg, &transcript, Some(&sid), &injected) {
            Ok(_) => {
                repo.log_event("fold", json!({ "session_id": sid, "transcript": transcript.to_string_lossy() }));
            }
            Err(err) => {
                let _ = crate::util::record_error(&store.root, &format!("fold failed: {err:#}"));
            }
        }
    }
    s.ended = true;
    save_session(repo, &mut s)?;
    repo.log_event("session_end", json!({ "session_id": sid, "reason": p.get("reason") }));
    Ok(json!({}))
}

fn dispatch(store: &Store, p: &Value) -> Result<Value> {
    let Some(sid) = payload_session_id(p) else {
        return Ok(json!({}));
    };
    let _ = sid;
    let event = p
        .get("hook_event_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let cwd = payload_cwd(p);
    store.ensure()?;
    let repo = store.repo(&cwd);
    repo.ensure()?;
    let cfg = repo.load_config();
    let _ = store.prune_opencode_sessions(cfg.sessions_ttl_days);
    match event {
        "SessionStart" => session_start(&repo, &cfg, p, &cwd),
        "UserPromptSubmit" => user_prompt(&repo, &cfg, p, &cwd),
        "PostToolUse" | "PostToolUseFailure" => post_tool(&repo, &cfg, p, &cwd),
        "Stop" => stop(&repo, &cfg, p, &cwd),
        "SessionEnd" => session_end(store, &repo, &cfg, p, &cwd),
        _ => Ok(json!({})),
    }
}

pub fn run_hook(payload: Value) -> Value {
    let store = Store::new();
    if !store.ensure().is_ok() {
        return json!({});
    }
    match dispatch(&store, &payload) {
        Ok(v) => v,
        Err(err) => {
            crate::util::record_error(&store.root, &format!("hook error: {err:#}"));
            json!({})
        }
    }
}

pub fn session_state_path(repo: &RepoStore, session_id: &str) -> PathBuf {
    repo.dir.join(session_rel(session_id))
}

pub fn read_session_state(repo: &RepoStore, session_id: &str) -> Option<SessionState> {
    read_json::<SessionState>(&session_state_path(repo, session_id)).ok().flatten()
}

pub fn write_empty_session(repo: &RepoStore, session_id: &str) -> Result<()> {
    let s = SessionState {
        session_id: session_id.to_string(),
        started: now_unix(),
        updated: now_unix(),
        ..Default::default()
    };
    write_json(&session_state_path(repo, session_id), &s)
}

pub fn validate_export(path: &Path) -> Result<()> {
    if parse_transcript(path).is_none() {
        bail!("no messages found in export {}", path.display());
    }
    Ok(())
}
