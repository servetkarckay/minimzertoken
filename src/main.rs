mod config;
mod envfacts;
mod hook;
mod loopguard;
mod observe;
mod store;
mod util;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use config::{load_config, threshold_value, unset_config_file, update_config_file};
use envfacts::EnvFacts;
use loopguard::{base_thresholds, Tracker};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use store::Store;
use util::{
    atomic_write, canonical_or_absolute, dir_usage, ensure_dir, file_mtime_unix, iso_from_unix,
    iso_now, lock_file, now_unix, parse_duration_secs, redact_text, redact_value,
};

#[derive(Parser)]
#[command(
    name = "minimzertoken",
    version,
    about = "MinimizerToken - experience-driven token cost control for OpenCode coding agents"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Hook dispatcher used by the OpenCode plugin (JSON in, JSON out)
    Hook {
        #[arg(long, default_value = "opencode")]
        host: String,
    },
    /// Show a summary of learned facts, loop guard activity and token usage
    Status {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Inspect or change configuration
    Config {
        #[command(subcommand)]
        action: ConfigCmd,
    },
    /// Inspect, forget or restore learned environment facts
    Microskills {
        #[command(subcommand)]
        action: MicroskillsCmd,
    },
    /// List repositories with MinimizerToken state
    Repos {
        #[arg(long)]
        json: bool,
    },
    /// Fold a saved OpenCode session export into the repository's learned state
    Fold {
        export: PathBuf,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        session: Option<String>,
    },
    /// Check installation and state health
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Remove old session exports and log records
    Gc {
        #[arg(long, default_value = "30d")]
        older_than: String,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Reset learned envelope/fact data for one repository key
    Reset {
        #[arg(long)]
        repo: String,
        #[arg(long)]
        dry_run: bool,
    },
    /// Replay a session export offline against guard profiles without touching live state
    Simulate {
        export: PathBuf,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Alias for simulate: replay a session export offline
    Replay {
        export: PathBuf,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Print the standardized window summary (facts, envelope samples, last nudge)
    Summary {
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Install the embedded OpenCode plugin files and register the plugin
    InstallPlugin {
        #[arg(long)]
        config_dir: Option<PathBuf>,
        #[arg(long)]
        no_link: bool,
    },
    /// Create the state directory and a default configuration file
    Init,
    /// Print version information
    Version,
}

#[derive(Subcommand)]
enum ConfigCmd {
    Show {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    Get {
        key: String,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    Set { key: String, value: String },
    Unset { key: String },
}

#[derive(Subcommand)]
enum MicroskillsCmd {
    Show {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    Forget {
        id: String,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    Unforget {
        id: String,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Explain one fact's confirming/contradicting sessions, score and state reason
    Explain {
        id: String,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
}

fn resolve_repo_dir(explicit: Option<&Path>) -> PathBuf {
    let cwd = match explicit {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    canonical_or_absolute(&cwd)
}

fn normalize_cli_value(raw: &str) -> Value {
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        if v.is_object() || v.is_array() || v.is_boolean() || v.is_number() {
            return v;
        }
    }
    json!(raw)
}

fn config_effective_value(cfg: &config::Config, key: &str) -> Result<Value> {
    let key = key.trim();
    if let Some(name) = key.strip_prefix("loopguard.") {
        if !config::THRESHOLD_KEYS.contains(&name) {
            bail!("unknown loopguard threshold {name:?}");
        }
        let base = base_thresholds(&cfg.loopguard_aggr);
        let default = threshold_value(name, &match name {
            "min_turns" => json!(base.min_turns),
            "edit_churn" => json!(base.edit_churn),
            "distinct_edit_files" => json!(base.distinct_edit_files),
            "error_outputs" => json!(base.error_outputs),
            "stagnation" => json!(base.stagnation),
            "envelope_pct" => json!(base.envelope_pct),
            "envelope_margin" => json!(base.envelope_margin),
            "envelope_min_samples" => json!(base.envelope_min_samples),
            "backstop_mult" => json!(base.backstop_mult),
            "judge_confidence" => json!(base.judge_confidence),
            "gate_min_turns" => json!(base.gate_min_turns),
            "gate_error_outputs" => json!(base.gate_error_outputs),
            _ => json!(0),
        })?;
        let value = cfg.loopguard_thresholds.get(name).copied().unwrap_or(default);
        if value.fract() == 0.0 {
            return Ok(json!(value as i64));
        }
        return Ok(json!(value));
    }
    let map = cfg.to_json();
    match map.get(key) {
        Some(v) => Ok(v.clone()),
        None => bail!("unknown setting {key:?}"),
    }
}

fn print_config_human(cfg: &config::Config, root: &Path) {
    println!("MinimizerToken configuration");
    println!("store: {}", root.display());
    println!("enabled: {}", cfg.enabled);
    println!("microskills: {}", cfg.microskills);
    println!("microskills_max_facts: {}", cfg.microskills_max_facts);
    println!("microskills_max_tokens: {}", cfg.microskills_max_tokens);
    println!("microskills_propose_every: {}", cfg.microskills_propose_every);
    println!("loopguard: {}", cfg.loopguard);
    println!("loopguard_aggr: {}", cfg.loopguard_aggr);
    println!("loopguard_nudges: {}", cfg.loopguard_nudges);
    println!("judge: {}", cfg.judge);
    println!("loopguard thresholds (effective):");
    for key in config::THRESHOLD_KEYS {
        match config_effective_value(cfg, &format!("loopguard.{key}")) {
            Ok(v) => println!("  loopguard.{key} = {}", v),
            Err(_) => {}
        }
    }
    if !cfg.warnings.is_empty() {
        println!("warnings:");
        for w in &cfg.warnings {
            println!("  - {w}");
        }
    }
}

fn cmd_config(action: ConfigCmd) -> Result<()> {
    let store = Store::new();
    let root = store.root.clone();
    let cfg_path = store.global_config_path();
    match action {
        ConfigCmd::Show { json: as_json, repo } => {
            let repo_dir = repo.as_deref().map(|p| resolve_repo_dir(Some(p)));
            let cfg = load_config(&root, repo_dir.as_deref());
            if as_json {
                let mut v = cfg.to_json();
                if let Some(obj) = v.as_object_mut() {
                    let mut thr = BTreeMap::new();
                    for key in config::THRESHOLD_KEYS {
                        if let Ok(val) = config_effective_value(&cfg, &format!("loopguard.{key}")) {
                            thr.insert((*key).to_string(), val);
                        }
                    }
                    obj.insert("effective_thresholds".into(), json!(thr));
                    obj.insert("store".into(), json!(root.to_string_lossy()));
                }
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                print_config_human(&cfg, &root);
            }
        }
        ConfigCmd::Get { key, repo } => {
            let repo_dir = repo.as_deref().map(|p| resolve_repo_dir(Some(p)));
            let cfg = load_config(&root, repo_dir.as_deref());
            let val = config_effective_value(&cfg, &key)?;
            match val {
                Value::String(s) => println!("{s}"),
                other => println!("{other}"),
            }
        }
        ConfigCmd::Set { key, value } => {
            let parsed = normalize_cli_value(&value);
            let probe = update_config_file(&cfg_path, &[(key.clone(), parsed)])?;
            println!("set {key} ({} configured keys in {})", {
                let text = std::fs::read_to_string(&cfg_path).unwrap_or_default();
                serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| v.as_object().map(|o| o.len()))
                    .unwrap_or(0)
            }, cfg_path.display());
            let _ = probe;
        }
        ConfigCmd::Unset { key } => {
            unset_config_file(&cfg_path, &[key.clone()])?;
            println!("unset {key} in {}", cfg_path.display());
        }
    }
    Ok(())
}

fn repo_for(store: &Store, explicit: Option<&Path>) -> store::RepoStore {
    let dir = resolve_repo_dir(explicit);
    store.repo(&dir)
}

fn cmd_microskills(action: MicroskillsCmd) -> Result<()> {
    let store = Store::new();
    match action {
        MicroskillsCmd::Show { json: as_json, repo } => {
            let repo = repo_for(&store, repo.as_deref());
            let facts = EnvFacts::load(&repo);
            let cfg = repo.load_config();
            if as_json {
                let list: Vec<Value> = facts
                    .facts
                    .values()
                    .map(|f| {
                        json!({
                            "id": f.id,
                            "family": f.family,
                            "state": f.life.state,
                            "high": f.life.high,
                            "claim": f.claim(),
                            "injectable": f.injectable(),
                            "confirms": f.life.confirms.len(),
                            "contradicts": f.life.contradicts.len(),
                            "firing_rate": f.life.firing_rate(),
                            "fire_num": f.life.fire_num,
                            "fire_den": f.life.fire_den,
                            "cwd": f.params.cwd,
                            "env_hint": f.params.env_hint,
                        })
                    })
                    .collect();
                let forgotten: Vec<Value> = facts
                    .forgotten
                    .iter()
                    .map(|(id, f)| json!({ "id": id, "claim": f.claim }))
                    .collect();
                let mut out = json!({
                    "repo": repo.path.to_string_lossy(),
                    "key": repo.key,
                    "facts": list,
                    "forgotten": forgotten,
                });
                if cfg.redact_logs {
                    redact_value(&mut out);
                }
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!("Environment facts for {} ({})", repo.label(), repo.path.display());
                if facts.facts.is_empty() {
                    println!("  (no facts learned yet)");
                }
                for f in facts.facts.values() {
                    let mark = if f.injectable() { "injectable" } else { "learning" };
                    println!(
                        "  [{}] {} {} (confirms={} contradicts={} firing={:.2} {}/{})",
                        f.life.state,
                        f.id,
                        mark,
                        f.life.confirms.len(),
                        f.life.contradicts.len(),
                        f.life.firing_rate(),
                        f.life.fire_num,
                        f.life.fire_den
                    );
                    let claim = f.claim();
                    if !claim.is_empty() {
                        println!("      {claim}");
                    }
                }
                if !facts.forgotten.is_empty() {
                    println!("  forgotten:");
                    for (id, f) in &facts.forgotten {
                        println!("    {id}: {}", f.claim);
                    }
                }
            }
        }
        MicroskillsCmd::Forget { id, repo } => {
            let repo = repo_for(&store, repo.as_deref());
            let mut facts = EnvFacts::load(&repo);
            if !facts.forget(&id)? {
                println!("fact {id} was already forgotten");
            } else {
                facts.save(&repo)?;
                let cfg = repo.load_config();
                let outcome = facts.render_outcome(&cfg, None);
                repo.save_injection_meta(&outcome.text, &outcome.ids, &outcome.metadata())?;
                println!("forgot fact {id}; saved state for {}", repo.label());
            }
        }
        MicroskillsCmd::Unforget { id, repo } => {
            let repo = repo_for(&store, repo.as_deref());
            let mut facts = EnvFacts::load(&repo);
            if !facts.unforget(&id)? {
                println!("fact {id} is not forgotten");
            } else {
                facts.save(&repo)?;
                let cfg = repo.load_config();
                let outcome = facts.render_outcome(&cfg, None);
                repo.save_injection_meta(&outcome.text, &outcome.ids, &outcome.metadata())?;
                println!("restored fact {id} for {}", repo.label());
            }
        }
        MicroskillsCmd::Explain { id, json: as_json, repo } => {
            let repo = repo_for(&store, repo.as_deref());
            let facts = EnvFacts::load(&repo);
            let Some(info) = facts.explain(&id) else {
                bail!("unknown fact id: {id}");
            };
            if as_json {
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                println!("Fact {id}");
                println!("  repo: {}", repo.label());
                println!("  family: {}", info["family"].as_str().unwrap_or(""));
                println!("  state: {}", info["state"].as_str().unwrap_or(""));
                println!("  forgotten: {}", info["forgotten"]);
                println!("  injectable: {}", info["injectable"]);
                println!("  score: {:.3}", info["score"].as_f64().unwrap_or(0.0));
                println!(
                    "  re-fire rate: {:.2} ({}/{})",
                    info["firing_rate"].as_f64().unwrap_or(0.0),
                    info["fire_num"],
                    info["fire_den"]
                );
                println!("  claim: {}", redact_text(info["claim"].as_str().unwrap_or("")));
                println!("  reason: {}", info["reason"].as_str().unwrap_or(""));
                if let Some(arr) = info.get("confirms").and_then(|v| v.as_array()) {
                    println!("  confirming sessions:");
                    if arr.is_empty() {
                        println!("    (none)");
                    }
                    for c in arr {
                        println!(
                            "    - session {} at fold {} files={}",
                            c["session"].as_str().unwrap_or("-"),
                            c["at_fold"],
                            c["files"]
                        );
                    }
                }
                if let Some(arr) = info.get("contradicts").and_then(|v| v.as_array()) {
                    println!("  contradicting sessions:");
                    if arr.is_empty() {
                        println!("    (none)");
                    }
                    for c in arr {
                        println!(
                            "    - session {} at fold {}",
                            c["session"].as_str().unwrap_or("-"),
                            c["at_fold"]
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

fn status_report(store: &Store, only_repo: Option<&Path>) -> Value {
    let repos: Vec<store::RepoStore> = if let Some(p) = only_repo {
        vec![store.repo(p)]
    } else {
        store.repos()
    };
    let mut repo_reports = Vec::new();
    let mut total_folds = 0u64;
    let mut total_calls = 0u64;
    let mut total_tokens = 0u64;
    let mut total_cost = 0.0f64;
    let mut total_nudges = 0u64;
    let mut total_aborts = 0u64;
    let mut total_turns = 0u64;
    let mut total_active_facts = 0u64;
    let mut total_facts = 0u64;
    let mut total_injectable = 0u64;
    for repo in repos {
        let facts = EnvFacts::load(&repo);
        let cfg = repo.load_config();
        let ledger = repo.ledger_records();
        let mut sessions = 0u64;
        let mut calls = 0u64;
        let mut tokens = 0u64;
        let mut cost = 0.0f64;
        let mut nudges = 0u64;
        let mut aborts = 0u64;
        let mut turns = 0u64;
        for rec in &ledger {
            match rec.get("kind").and_then(|v| v.as_str()) {
                Some("fold") => {
                    sessions += 1;
                    calls += rec.get("calls").and_then(|v| v.as_u64()).unwrap_or(0);
                    tokens += rec.get("tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                    cost += rec.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0);
                }
                Some("turn") => {
                    turns += 1;
                    nudges += rec.get("nudges").and_then(|v| v.as_u64()).unwrap_or(0);
                    if rec.get("aborted").and_then(|v| v.as_bool()).unwrap_or(false) {
                        aborts += 1;
                    }
                }
                _ => {}
            }
        }
        let active = facts.facts.values().filter(|f| f.life.state == "ACTIVE").count() as u64;
        let injectable = facts.facts.values().filter(|f| f.injectable()).count() as u64;
        let fact_count = facts.facts.len() as u64;
        let tracker = Tracker::load(&repo, &cfg);
        let envelope = tracker.envelope();
        total_folds += sessions;
        total_calls += calls;
        total_tokens += tokens;
        total_cost += cost;
        total_nudges += nudges;
        total_aborts += aborts;
        total_turns += turns;
        total_active_facts += active;
        total_facts += fact_count;
        total_injectable += injectable;
        repo_reports.push(json!({
            "key": repo.key,
            "root": repo.path.to_string_lossy(),
            "label": repo.label(),
            "sessions_folded": sessions,
            "turns": turns,
            "tool_calls": calls,
            "tokens": tokens,
            "cost": cost,
            "nudges": nudges,
            "aborts": aborts,
            "facts_total": fact_count,
            "facts_active": active,
            "facts_injectable": injectable,
            "envelope": envelope,
            "resolved_turn_samples": tracker.data.resolved_turns.len(),
            "last_nudge_at": repo.last_nudge_at().map(iso_from_unix),
        }));
    }
    json!({
        "store": store.root.to_string_lossy(),
        "enabled": load_config(&store.root, None).enabled,
        "repos": repo_reports,
        "summary": {
            "sessions_folded": total_folds,
            "turns": total_turns,
            "tool_calls": total_calls,
            "tokens": total_tokens,
            "cost": total_cost,
            "nudges": total_nudges,
            "aborts": total_aborts,
            "facts_total": total_facts,
            "facts_active": total_active_facts,
            "facts_injectable": total_injectable,
        },
        "generated_at": iso_now(),
    })
}

fn cmd_status(as_json: bool, repo: Option<PathBuf>) -> Result<()> {
    let store = Store::new();
    let only = repo.as_deref().map(|p| resolve_repo_dir(Some(p)));
    let mut report = status_report(&store, only.as_deref());
    if let Some(obj) = report.as_object_mut() {
        obj.remove("totals");
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let summary = report.get("summary").cloned().unwrap_or_default();
        println!("MinimizerToken status");
        println!("store: {}", store.root.display());
        println!("sessions folded: {}", summary["sessions_folded"]);
        println!("turns recorded: {}", summary["turns"]);
        println!("tool calls seen: {}", summary["tool_calls"]);
        println!("tokens (from folds): {}", summary["tokens"]);
        println!("cost (from folds): {:.4}", summary["cost"].as_f64().unwrap_or(0.0));
        println!("loop guard nudges: {}", summary["nudges"]);
        println!("loop guard stuck notices: {}", summary["aborts"]);
        println!(
            "facts: {} total, {} active, {} injectable",
            summary["facts_total"], summary["facts_active"], summary["facts_injectable"]
        );
        if let Some(repos) = report.get("repos").and_then(|v| v.as_array()) {
            if !repos.is_empty() {
                println!("repositories:");
                for r in repos {
                    let env = r
                        .get("envelope")
                        .and_then(|v| v.as_f64())
                        .map(|v| format!("{v:.1}"))
                        .unwrap_or_else(|| "learning".into());
                    println!(
                        "  {} ({}): sessions={} calls={} facts={}/{} active envelope={}",
                        r["label"].as_str().unwrap_or("?"),
                        r["root"].as_str().unwrap_or("?"),
                        r["sessions_folded"],
                        r["tool_calls"],
                        r["facts_active"],
                        r["facts_total"],
                        env
                    );
                }
            }
        }
    }
    Ok(())
}

fn cmd_repos(as_json: bool) -> Result<()> {
    let store = Store::new();
    let list: Vec<Value> = store
        .repos()
        .into_iter()
        .map(|repo| {
            let facts = EnvFacts::load(&repo);
            let ledger = repo.ledger_records();
            let turns = ledger
                .iter()
                .filter(|r| r.get("kind").and_then(|v| v.as_str()) == Some("turn"))
                .count();
            json!({
                "key": repo.key,
                "root": repo.path.to_string_lossy(),
                "label": repo.label(),
                "facts": facts.facts.len(),
                "injectable": facts.facts.values().filter(|f| f.injectable()).count(),
                "turns": turns,
            })
        })
        .collect();
    if as_json {
        println!("{}", serde_json::to_string_pretty(&json!(list))?);
    } else if list.is_empty() {
        println!("No repositories recorded yet.");
    } else {
        for r in list {
            println!(
                "{}  {}  (facts={}, injectable={}, turns={})",
                r["key"].as_str().unwrap_or(""),
                r["root"].as_str().unwrap_or(""),
                r["facts"],
                r["injectable"],
                r["turns"]
            );
        }
    }
    Ok(())
}

fn cmd_fold(export: &Path, repo_dir: Option<&Path>, session: Option<&str>) -> Result<()> {
    let store = Store::new();
    store.ensure()?;
    let repo = repo_for(&store, repo_dir);
    repo.ensure()?;
    let cfg = repo.load_config();
    let sid = session.map(|s| s.to_string()).or_else(|| {
        std::fs::read(export)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| {
                v.get("info")
                    .and_then(|i| i.get("id"))
                    .and_then(|s| s.as_str())
                    .map(|s| s.to_string())
            })
    });
    let injected: Vec<String> = sid
        .as_deref()
        .and_then(|id| hook::read_session_state(&repo, id))
        .map(|s| s.injected_ids)
        .unwrap_or_default();
    let record = hook::fold_export(&repo, &cfg, export, sid.as_deref(), &injected)?;
    println!("{}", serde_json::to_string_pretty(&record)?);
    Ok(())
}


const EMBEDDED_PLUGIN: &str = include_str!("../integrations/opencode/plugin/index.ts");
const EMBEDDED_COMMAND: &str = include_str!("../integrations/opencode/commands/minimzertoken.md");
const EMBEDDED_SKILL: &str = include_str!("../integrations/opencode/skills/minimizertoken/SKILL.md");

fn default_config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("OPENCODE_CONFIG_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    util::home_dir().join(".config").join("opencode")
}

fn cmd_install_plugin(config_dir: Option<PathBuf>, no_link: bool) -> Result<()> {
    let config_dir = canonical_or_absolute(&config_dir.unwrap_or_else(default_config_dir));
    let plugin_dir = config_dir.join("minimzertoken").join("plugin");
    let command_path = config_dir.join("commands").join("minimzertoken.md");
    let skill_path = config_dir
        .join("skills")
        .join("minimizertoken")
        .join("SKILL.md");
    for dir in [
        plugin_dir.clone(),
        command_path.parent().unwrap().to_path_buf(),
        skill_path.parent().unwrap().to_path_buf(),
    ] {
        ensure_dir(&dir)?;
    }
    atomic_write(&plugin_dir.join("index.ts"), EMBEDDED_PLUGIN.as_bytes(), 0o644)?;
    atomic_write(&command_path, EMBEDDED_COMMAND.as_bytes(), 0o644)?;
    atomic_write(&skill_path, EMBEDDED_SKILL.as_bytes(), 0o644)?;
    println!("installed OpenCode plugin files under {}", config_dir.display());

    // Install the running binary into <config>/bin/minimzertoken when possible.
    let exe = std::env::current_exe().ok();
    let global_bin = config_dir.join("bin").join("minimzertoken");
    if let Some(exe) = &exe {
        ensure_dir(&global_bin.parent().unwrap().to_path_buf())?;
        let same = std::fs::canonicalize(exe).ok() == std::fs::canonicalize(&global_bin).ok()
            && std::fs::canonicalize(&global_bin).is_ok();
        if !same {
            let bytes = std::fs::read(exe)?;
            let _lock = lock_file(&global_bin)?;
            atomic_write(&global_bin, &bytes, 0o755)?;
            println!("installed binary to {}", global_bin.display());
        }
    }

    // Register the plugin in opencode.json, preserving all existing entries.
    let config_path = config_dir.join("opencode.json");
    let _lock = lock_file(&config_path)?;
    let original_text = match std::fs::read_to_string(&config_path) {
        Ok(t) => Some(t),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };
    let mut cfg_value: Value = match &original_text {
        Some(text) if !text.trim().is_empty() => serde_json::from_str(text)
            .map_err(|err| anyhow::anyhow!("cannot parse {}: {err}", config_path.display()))?,
        _ => json!({}),
    };
    if !cfg_value.is_object() {
        bail!("{} must contain a JSON object", config_path.display());
    }
    let plugin_entry = plugin_dir.to_string_lossy().to_string();
    let mut changed = false;
    {
        let obj = cfg_value.as_object_mut().unwrap();
        let plugins = obj
            .entry("plugins")
            .or_insert_with(|| Value::Array(Vec::new()));
        if !plugins.is_array() {
            bail!(
                "{} has a non-array \"plugins\" field; refusing to overwrite",
                config_path.display()
            );
        }
        let arr = plugins.as_array_mut().unwrap();
        if !arr.iter().any(|v| v.as_str() == Some(plugin_entry.as_str())) {
            arr.push(json!(plugin_entry));
            changed = true;
        }
    }
    if changed {
        if let Some(text) = &original_text {
            let backup = config_dir.join("opencode.json.bak");
            atomic_write(&backup, text.as_bytes(), 0o600)?;
            println!("backed up existing config to {}", backup.display());
        }
        let mut bytes = serde_json::to_vec_pretty(&cfg_value)?;
        bytes.push(b'\n');
        atomic_write(&config_path, &bytes, 0o600)?;
        println!("registered plugin in {}", config_path.display());
    } else {
        println!("plugin already registered in {}", config_path.display());
    }

    // Best-effort PATH symlink with clear fallback when /usr/local/bin is not writable.
    #[cfg(unix)]
    if !no_link {
        let link = Path::new("/usr/local/bin/minimzertoken");
        let dir = Path::new("/usr/local/bin");
        let dir_writable = std::fs::metadata(dir)
            .map(|m| m.is_dir() && !m.permissions().readonly())
            .unwrap_or(false);
        let mut linked = false;
        if dir_writable {
            let attempt = || -> std::io::Result<()> {
                match std::fs::symlink_metadata(link) {
                    Ok(meta) if meta.file_type().is_symlink() || meta.is_file() => {
                        let _ = std::fs::remove_file(link);
                    }
                    Ok(_) => return Err(std::io::Error::new(std::io::ErrorKind::Other, "existing path is not a file")),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
                std::os::unix::fs::symlink(&global_bin, link)
            };
            if attempt().is_ok() {
                linked = true;
                println!("linked {}", link.display());
            }
        }
        if !linked {
            println!(
                "note: /usr/local/bin is not writable; symlink not installed. The binary remains at {}. Add its directory to PATH or run: sudo ln -sf {} {}",
                global_bin.display(),
                global_bin.display(),
                link.display()
            );
        }
    }
    let store = Store::new();
    store.ensure()?;
    Ok(())
}

fn gc_old_files(dir: &Path, cutoff: u64, dry_run: bool, removed: &mut Vec<Value>) -> Result<()> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !meta.is_file() {
            continue;
        }
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name.ends_with(".lock") {
            continue;
        }
        if file_mtime_unix(&path).map(|m| m <= cutoff).unwrap_or(false) {
            if !dry_run {
                std::fs::remove_file(&path)?;
            }
            removed.push(json!({
                "path": path.to_string_lossy(),
                "bytes": meta.len(),
                "action": if dry_run { "would_remove" } else { "removed" },
            }));
        }
    }
    Ok(())
}

fn gc_prune_jsonl(path: &Path, cutoff: u64, dry_run: bool) -> Result<u64> {
    if !path.is_file() {
        return Ok(0);
    }
    let text = std::fs::read_to_string(path)?;
    let mut kept = Vec::new();
    let mut removed = 0u64;
    for line in text.lines() {
        let old = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| v.get("at").and_then(|a| a.as_u64()))
            .map(|at| at < cutoff)
            .unwrap_or(false);
        if old {
            removed += 1;
        } else {
            kept.push(line);
        }
    }
    if removed > 0 && !dry_run {
        let mut out = kept.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        let _lock = lock_file(path)?;
        atomic_write(path, out.as_bytes(), 0o600)?;
    }
    Ok(removed)
}

fn cmd_gc(older_than: &str, dry_run: bool, as_json: bool) -> Result<()> {
    let seconds = parse_duration_secs(older_than)?;
    let cutoff = now_unix().saturating_sub(seconds);
    let store = Store::new();
    let mut removed_files: Vec<Value> = Vec::new();
    let mut pruned_log_records = 0u64;
    gc_old_files(
        &store.root.join("opencode-sessions"),
        cutoff,
        dry_run,
        &mut removed_files,
    )?;
    for name in ["errors.log"] {
        let path = store.root.join(name);
        if path.is_file()
            && file_mtime_unix(&path)
                .map(|m| m <= cutoff)
                .unwrap_or(false)
        {
            let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if !dry_run {
                std::fs::remove_file(&path)?;
            }
            removed_files.push(json!({
                "path": path.to_string_lossy(),
                "bytes": bytes,
                "action": if dry_run { "would_remove" } else { "removed" },
            }));
        }
    }
    for repo in store.repos() {
        for sub in ["sessions", "turns"] {
            gc_old_files(&repo.dir.join(sub), cutoff, dry_run, &mut removed_files)?;
        }
        for log in ["events.jsonl", "ledger.jsonl"] {
            pruned_log_records += gc_prune_jsonl(&repo.dir.join(log), cutoff, dry_run)?;
        }
    }
    let report = json!({
        "older_than": older_than,
        "cutoff_unix": cutoff,
        "dry_run": dry_run,
        "removed_files": removed_files.len(),
        "pruned_log_records": pruned_log_records,
        "files": removed_files,
    });
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "MinimizerToken gc ({}{})",
            older_than,
            if dry_run { ", dry-run" } else { "" }
        );
        for item in &removed_files {
            println!(
                "  {} {} ({} bytes)",
                item["action"].as_str().unwrap_or("remove"),
                item["path"].as_str().unwrap_or(""),
                item["bytes"]
            );
        }
        println!(
            "  files {}: {}; log records pruned: {}",
            if dry_run { "would remove" } else { "removed" },
            removed_files.len(),
            pruned_log_records
        );
    }
    Ok(())
}

fn cmd_reset(repo_key: &str, dry_run: bool) -> Result<()> {
    let store = Store::new();
    let Some(repo) = store.repos().into_iter().find(|r| r.key == repo_key) else {
        bail!("unknown repository key: {repo_key}");
    };
    let learned = [
        "envfacts.json",
        "envelope.json",
        "injection.json",
        "notices.json",
        "events.jsonl",
        "ledger.jsonl",
    ];
    let mut removed = Vec::new();
    for rel in learned {
        let path = repo.dir.join(rel);
        if path.exists() {
            if !dry_run {
                std::fs::remove_file(&path)?;
            }
            removed.push(rel.to_string());
        }
    }
    println!(
        "{} learned data for {} ({}){}",
        if dry_run { "Would reset" } else { "Reset" },
        repo.key,
        repo.path.display(),
        if removed.is_empty() { ": nothing to remove" } else { "" }
    );
    for rel in &removed {
        println!("  {rel}");
    }
    Ok(())
}

fn simulate_profile(
    repo: &store::RepoStore,
    base_cfg: &config::Config,
    digest: &observe::Digest,
    profile: &str,
) -> Value {
    let mut cfg = base_cfg.clone();
    cfg.loopguard = "nudge".into();
    cfg.loopguard_aggr = profile.to_string();
    let tracker = Tracker::load(repo, &cfg);
    let envelope = tracker.envelope();
    let thr = tracker.thresholds();
    let budget = cfg.loopguard_nudges.max(1) as u32;
    let mut guard = loopguard::TurnGuard::new("simulate");
    let mut actions: Vec<Value> = Vec::new();
    for (idx, call) in digest.calls.iter().enumerate() {
        let is_error = call.ok == Some(false);
        if let Some((action, reason)) = guard.fold(
            &call.tool,
            &call.input,
            &call.output,
            is_error,
            call.exit_code,
            envelope,
            &thr,
            budget,
        ) {
            actions.push(json!({
                "call_index": idx,
                "tool": call.tool,
                "action": action,
                "reason": reason,
            }));
            if action == "nudge" {
                guard.after_nudge();
            }
        }
    }
    json!({
        "profile": profile,
        "envelope": envelope,
        "thresholds": {
            "min_turns": thr.min_turns,
            "edit_churn": thr.edit_churn,
            "distinct_edit_files": thr.distinct_edit_files,
            "error_outputs": thr.error_outputs,
            "stagnation": thr.stagnation,
            "backstop_mult": thr.backstop_mult,
        },
        "nudges": guard.nudges_done,
        "aborted": guard.aborted,
        "actions": actions,
        "summary": guard.summary(true),
    })
}

fn cmd_simulate(export: &Path, repo_dir: Option<&Path>, as_json: bool) -> Result<()> {
    let digest = observe::parse_transcript(export)
        .ok_or_else(|| anyhow::anyhow!("could not parse session export at {}", export.display()))?;
    let store = Store::new();
    let repo = repo_for(&store, repo_dir);
    let base_cfg = repo.load_config();
    let facts = EnvFacts::load(&repo);
    let outcome = facts.render_outcome(&base_cfg, None);
    let mut profiles = serde_json::Map::new();
    for profile in ["conservative", "default", "aggressive"] {
        profiles.insert(
            profile.to_string(),
            simulate_profile(&repo, &base_cfg, &digest, profile),
        );
    }
    let report = json!({
        "export": export.to_string_lossy(),
        "repo": repo.path.to_string_lossy(),
        "live_state_modified": false,
        "digest": {
            "prompts": digest.prompts,
            "calls": digest.calls.len(),
            "edited_files": digest.edited_files,
            "tokens": digest.tokens,
            "cost": digest.cost,
            "models": digest.models,
        },
        "facts": {
            "candidate_count": outcome.candidate_count,
            "rendered_ids": outcome.ids,
            "skipped_ids": outcome.skipped_ids,
            "over_budget_count": outcome.over_budget_count,
            "scope_filtered_count": outcome.scope_filtered_count,
        },
        "profiles": Value::Object(profiles),
    });
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("MinimizerToken offline replay: {}", export.display());
        println!("  live state modified: false");
        println!(
            "  export: {} prompts, {} calls, {} tokens",
            digest.prompts,
            digest.calls.len(),
            digest.tokens
        );
        if let Some(obj) = report["profiles"].as_object() {
            for (name, value) in obj {
                println!(
                    "  profile {name}: envelope={} nudges={} aborted={} actions={}",
                    value["envelope"]
                        .as_f64()
                        .map(|v| format!("{v:.1}"))
                        .unwrap_or_else(|| "learning".into()),
                    value["nudges"],
                    value["aborted"],
                    value["actions"].as_array().map(|a| a.len()).unwrap_or(0)
                );
            }
        }
        println!(
            "  facts: {} candidates, {} rendered, {} skipped ({} over budget)",
            outcome.candidate_count,
            outcome.ids.len(),
            outcome.skipped_ids.len(),
            outcome.over_budget_count
        );
    }
    Ok(())
}

fn cmd_summary(repo: Option<PathBuf>, as_json: bool) -> Result<()> {
    let store = Store::new();
    let repo = repo_for(&store, repo.as_deref());
    let facts = EnvFacts::load(&repo);
    let cfg = repo.load_config();
    let tracker = Tracker::load(&repo, &cfg);
    let active = facts
        .facts
        .values()
        .filter(|f| f.life.state == "ACTIVE")
        .count();
    let injectable = facts.facts.values().filter(|f| f.injectable()).count();
    let envelope = tracker.envelope();
    let samples = tracker.data.resolved_turns.len();
    let last_nudge_unix = repo.last_nudge_at();
    let last_nudge = last_nudge_unix
        .map(iso_from_unix)
        .unwrap_or_else(|| "never".into());
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "repo": repo.path.to_string_lossy(),
                "key": repo.key,
                "label": repo.label(),
                "active_fact_count": active,
                "injectable_fact_count": injectable,
                "total_fact_count": facts.facts.len(),
                "envelope_sample_count": samples,
                "envelope": envelope,
                "loopguard_aggr": cfg.loopguard_aggr,
                "last_nudge_at": last_nudge_unix.map(iso_from_unix),
            }))?
        );
    } else {
        println!("MinimizerToken summary for {} ({})", repo.label(), repo.key);
        println!("last nudge: {last_nudge}");
        println!("active facts: {active} ({injectable} injectable)");
        println!(
            "envelope samples: {samples} (envelope: {})",
            envelope
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "learning".into())
        );
    }
    Ok(())
}

fn cmd_doctor(as_json: bool) -> Result<()> {
    let store = Store::new();
    let mut checks: Vec<Value> = Vec::new();
    let root_ok = ensure_dir(&store.root).is_ok();
    checks.push(json!({
        "name": "state_directory",
        "ok": root_ok,
        "detail": store.root.to_string_lossy(),
    }));
    let config_path = store.global_config_path();
    checks.push(json!({
        "name": "config_file",
        "ok": config_path.is_file(),
        "detail": config_path.to_string_lossy(),
        "hint": if config_path.is_file() { Value::Null } else { json!("run: minimzertoken init") },
    }));
    let exe = std::env::current_exe().ok();
    let exe_exec = exe
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                m.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                let _ = m;
                true
            }
        })
        .unwrap_or(false);
    checks.push(json!({
        "name": "binary",
        "ok": exe.as_ref().map(|p| p.is_file()).unwrap_or(false) && exe_exec,
        "detail": format!(
            "{}{}",
            exe.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
            if exe.is_some() && !exe_exec { " (not executable)" } else { "" }
        ),
    }));
    let config_dir = default_config_dir();
    let plugin_dir = config_dir.join("minimzertoken").join("plugin");
    let plugin_file = plugin_dir.join("index.ts");
    let plugin_readable = std::fs::File::open(&plugin_file).is_ok();
    checks.push(json!({
        "name": "plugin_path",
        "ok": plugin_file.is_file() && plugin_readable,
        "detail": format!(
            "{}{}",
            plugin_file.to_string_lossy(),
            if plugin_file.is_file() && plugin_readable { " (readable)" } else { " (missing or unreadable; run: minimzertoken install-plugin)" }
        ),
    }));
    let opencode_json = config_dir.join("opencode.json");
    let registered = std::fs::read_to_string(&opencode_json)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("plugins").and_then(|p| p.as_array()).cloned())
        .map(|arr| {
            let entry = plugin_dir.to_string_lossy().to_string();
            arr.iter().any(|v| v.as_str() == Some(entry.as_str()))
        })
        .unwrap_or(false);
    checks.push(json!({
        "name": "plugin_registered",
        "ok": registered,
        "detail": if registered { "plugin directory registered in opencode.json".to_string() } else { format!("add {} to plugins in {}", plugin_dir.display(), opencode_json.display()) },
    }));
    let (usage_bytes, usage_files) = dir_usage(&store.root);
    checks.push(json!({
        "name": "disk_usage",
        "ok": true,
        "bytes": usage_bytes,
        "files": usage_files,
        "detail": format!("{} bytes across {} files under {}", usage_bytes, usage_files, store.root.display()),
    }));
    let ttl = load_config(&store.root, None).sessions_ttl_days;
    let cutoff = now_unix().saturating_sub(ttl.saturating_mul(86_400));
    let mut stale = 0u64;
    if let Ok(entries) = std::fs::read_dir(store.root.join("opencode-sessions")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && file_mtime_unix(&path)
                    .map(|m| m <= cutoff)
                    .unwrap_or(false)
            {
                stale += 1;
            }
        }
    }
    checks.push(json!({
        "name": "stale_sessions",
        "ok": stale == 0,
        "stale_count": stale,
        "detail": format!("{stale} exported session file(s) older than TTL {}d (gc --older-than {}d)", ttl, ttl),
    }));
    let env_map: BTreeMap<String, String> = std::env::vars().collect();
    let conflicts = config::env_override_conflicts(&env_map);
    checks.push(json!({
        "name": "env_override_conflicts",
        "ok": conflicts.is_empty(),
        "conflicts": conflicts,
        "detail": if conflicts.is_empty() {
            "no MINIMIZERTOKEN_* / legacy TE_* override conflicts".to_string()
        } else {
            format!("{} conflicting env override(s); MINIMIZERTOKEN_* wins over TE_*", conflicts.len())
        },
    }));
    let cfg = load_config(&store.root, None);
    checks.push(json!({
        "name": "config_valid",
        "ok": cfg.warnings.is_empty(),
        "detail": if cfg.warnings.is_empty() { "no configuration warnings".to_string() } else { cfg.warnings.join("; ") },
        "enabled": cfg.enabled,
        "microskills": cfg.microskills,
        "loopguard": cfg.loopguard,
    }));
    let repos = store.repos();
    checks.push(json!({
        "name": "repositories",
        "ok": true,
        "detail": format!("{} repository state store(s)", repos.len()),
    }));
    for key in ["MINIMIZERTOKEN_HOME", "MINIMIZERTOKEN_DISABLE", "MINIMIZERTOKEN_MICROSKILLS", "MINIMIZERTOKEN_LOOPGUARD"] {
        if let Ok(v) = std::env::var(key) {
            checks.push(json!({ "name": "env", "ok": true, "detail": format!("{key}={v}") }));
        }
    }
    let all_ok = checks.iter().all(|c| c.get("ok").and_then(|v| v.as_bool()).unwrap_or(false));
    if as_json {
        println!("{}", serde_json::to_string_pretty(&json!({ "ok": all_ok, "checks": checks }))?);
    } else {
        println!("MinimizerToken doctor");
        for c in &checks {
            let ok = c.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            println!(
                "  [{}] {}: {}",
                if ok { "ok" } else { "warn" },
                c["name"].as_str().unwrap_or("?"),
                c["detail"].as_str().unwrap_or("")
            );
        }
    }
    if !all_ok {
        // Doctor reports problems without failing scripts that only probe health.
    }
    Ok(())
}

fn cmd_hook() -> Result<()> {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let payload: Value = serde_json::from_str(input.trim()).unwrap_or(Value::Null);
    if !payload.is_object() {
        println!("{{}}");
        return Ok(());
    }
    let out = hook::run_hook(payload);
    println!("{}", serde_json::to_string(&out)?);
    Ok(())
}

fn cmd_init() -> Result<()> {
    let store = Store::new();
    store.ensure()?;
    let cfg_path = store.global_config_path();
    if !cfg_path.exists() {
        let defaults = load_config(&store.root, None);
        let _lock = lock_file(&cfg_path)?;
        util::write_json(&cfg_path, &defaults.to_json())?;
        println!("created {}", cfg_path.display());
    } else {
        println!("config already exists at {}", cfg_path.display());
    }
    println!("state directory ready at {}", store.root.display());
    Ok(())
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Hook { host: _ } => cmd_hook(),
        Commands::Status { json, repo } => cmd_status(json, repo),
        Commands::Config { action } => cmd_config(action),
        Commands::Microskills { action } => cmd_microskills(action),
        Commands::Repos { json } => cmd_repos(json),
        Commands::Fold { export, repo, session } => {
            cmd_fold(&export, repo.as_deref(), session.as_deref())
        }
        Commands::Doctor { json } => cmd_doctor(json),
        Commands::Gc { older_than, dry_run, json } => cmd_gc(&older_than, dry_run, json),
        Commands::Reset { repo, dry_run } => cmd_reset(&repo, dry_run),
        Commands::Simulate { export, repo, json } => {
            cmd_simulate(&export, repo.as_deref(), json)
        }
        Commands::Replay { export, repo, json } => cmd_simulate(&export, repo.as_deref(), json),
        Commands::Summary { repo, json } => cmd_summary(repo, json),
        Commands::InstallPlugin { config_dir, no_link } => cmd_install_plugin(config_dir, no_link),
        Commands::Init => cmd_init(),
        Commands::Version => {
            println!("minimzertoken {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
    }
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}
