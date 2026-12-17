use crate::util::{lock_file, read_value, write_json};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

pub const THRESHOLD_KEYS: &[&str] = &[
    "min_turns",
    "edit_churn",
    "distinct_edit_files",
    "error_outputs",
    "stagnation",
    "envelope_pct",
    "envelope_margin",
    "envelope_min_samples",
    "backstop_mult",
    "judge_confidence",
    "gate_min_turns",
    "gate_error_outputs",
];

const ENV_KEY_PAIRS: &[(&str, &str, &str)] = &[
    ("MICROSKILLS", "MINIMIZERTOKEN_MICROSKILLS", "TE_MICROSKILLS"),
    ("LOOPGUARD", "MINIMIZERTOKEN_LOOPGUARD", "TE_LOOPGUARD"),
    ("LOOPGUARD_AGGR", "MINIMIZERTOKEN_LOOPGUARD_AGGR", "TE_LOOPGUARD_AGGR"),
    ("LOOPGUARD_NUDGES", "MINIMIZERTOKEN_LOOPGUARD_NUDGES", "TE_LOOPGUARD_NUDGES"),
    ("JUDGE", "MINIMIZERTOKEN_JUDGE", "TE_JUDGE"),
    ("SESSIONS_TTL_DAYS", "MINIMIZERTOKEN_SESSIONS_TTL_DAYS", "TE_SESSIONS_TTL_DAYS"),
    ("REDACT_LOGS", "MINIMIZERTOKEN_REDACT_LOGS", "TE_REDACT_LOGS"),
    ("DISABLE", "MINIMIZERTOKEN_DISABLE", "TE_DISABLE"),
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    /// off | envfacts | envfacts+distiller | distiller
    pub microskills: String,
    pub microskills_max_facts: usize,
    pub microskills_max_tokens: usize,
    pub microskills_propose_every: usize,
    /// off | nudge (stop/guard are accepted as aliases of nudge)
    pub loopguard: String,
    pub loopguard_aggr: String,
    pub loopguard_nudges: usize,
    pub loopguard_thresholds: BTreeMap<String, f64>,
    /// heuristic (built-in, no model calls)
    pub judge: String,
    /// TTL for exported session files under opencode-sessions/.
    pub sessions_ttl_days: u64,
    /// Redact secret-looking values in JSONL logs, show --json and doctor output.
    pub redact_logs: bool,
    #[serde(skip)]
    pub warnings: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            microskills: "envfacts".into(),
            microskills_max_facts: 4,
            microskills_max_tokens: 150,
            microskills_propose_every: 3,
            loopguard: "nudge".into(),
            loopguard_aggr: "default".into(),
            loopguard_nudges: 1,
            loopguard_thresholds: BTreeMap::new(),
            judge: "heuristic".into(),
            sessions_ttl_days: 30,
            redact_logs: true,
            warnings: Vec::new(),
        }
    }
}

fn parse_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" | "enable" | "enabled" => Some(true),
            "0" | "false" | "no" | "off" | "disable" | "disabled" => Some(false),
            _ => None,
        },
        Value::Number(n) => Some(n.as_i64().unwrap_or(0) != 0),
        _ => None,
    }
}

fn as_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn truthy_text(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

pub fn normalize_microskills(raw: &str) -> Result<String> {
    let v = raw.trim().to_ascii_lowercase();
    let norm = match v.as_str() {
        "off" | "false" | "no" | "0" | "disable" | "disabled" => "off",
        "envfacts" => "envfacts",
        "envfacts+distiller" | "distiller" => "envfacts+distiller",
        "on" | "true" | "yes" | "1" | "enable" | "enabled" => "envfacts+distiller",
        _ => bail!("microskills must be one of off, envfacts, envfacts+distiller"),
    };
    Ok(norm.to_string())
}

pub fn normalize_loopguard(raw: &str) -> Result<String> {
    let v = raw.trim().to_ascii_lowercase();
    let norm = match v.as_str() {
        "off" | "false" | "no" | "0" | "disable" | "disabled" => "off",
        "nudge" | "on" | "true" | "yes" | "1" | "enable" | "enabled" | "stop" | "guard" => "nudge",
        _ => bail!("loopguard must be off or nudge"),
    };
    Ok(norm.to_string())
}

pub fn normalize_aggr(raw: &str) -> Result<String> {
    let v = raw.trim().to_ascii_lowercase();
    if matches!(v.as_str(), "conservative" | "default" | "aggressive") {
        Ok(v)
    } else {
        bail!("loopguard_aggr must be one of conservative, default, aggressive")
    }
}

pub fn threshold_value(key: &str, value: &Value) -> Result<f64> {
    if !THRESHOLD_KEYS.contains(&key) {
        bail!(
            "unknown loopguard threshold {key:?} (one of {})",
            THRESHOLD_KEYS.join(", ")
        );
    }
    let n = as_f64(value).ok_or_else(|| anyhow!("{key} must be a number"))?;
    if !n.is_finite() {
        bail!("{key} must be finite");
    }
    let (integer, lo, hi) = match key {
        "min_turns" => (true, 1.0, f64::INFINITY),
        "edit_churn" => (true, 1.0, f64::INFINITY),
        "distinct_edit_files" => (true, 1.0, f64::INFINITY),
        "error_outputs" => (true, 1.0, f64::INFINITY),
        "stagnation" => (false, 0.0, 1.0),
        "envelope_pct" => (false, 1.0, 100.0),
        "envelope_margin" => (false, 0.1, f64::INFINITY),
        "envelope_min_samples" => (true, 1.0, f64::INFINITY),
        "backstop_mult" => (false, 0.1, f64::INFINITY),
        "judge_confidence" => (false, 0.0, 1.0),
        "gate_min_turns" => (true, 1.0, f64::INFINITY),
        "gate_error_outputs" => (true, 1.0, f64::INFINITY),
        _ => (false, f64::NEG_INFINITY, f64::INFINITY),
    };
    if integer && n.fract() != 0.0 {
        bail!("{key} must be a whole number");
    }
    if n < lo || n > hi {
        bail!("{key} out of range");
    }
    Ok(n)
}

impl Config {
    pub fn set(&mut self, key: &str, value: &Value) -> Result<()> {
        let key = key.trim();
        if let Some(name) = key.strip_prefix("loopguard.") {
            let v = threshold_value(name, value)?;
            self.loopguard_thresholds.insert(name.to_string(), v);
            return Ok(());
        }
        match key {
            "enabled" => {
                self.enabled =
                    parse_bool(value).ok_or_else(|| anyhow!("enabled must be a boolean"))?;
            }
            "microskills" => {
                let s = value
                    .as_str()
                    .ok_or_else(|| anyhow!("microskills must be a string"))?;
                self.microskills = normalize_microskills(s)?;
            }
            "microskills_max_facts" => {
                let n = as_i64(value).ok_or_else(|| anyhow!("must be a whole number"))?;
                if n < 1 {
                    bail!("microskills_max_facts must be >= 1");
                }
                self.microskills_max_facts = n as usize;
            }
            "microskills_max_tokens" => {
                let n = as_i64(value).ok_or_else(|| anyhow!("must be a whole number"))?;
                if n < 1 {
                    bail!("microskills_max_tokens must be >= 1");
                }
                self.microskills_max_tokens = n as usize;
            }
            "microskills_propose_every" => {
                let n = as_i64(value).ok_or_else(|| anyhow!("must be a whole number"))?;
                if n < 1 {
                    bail!("microskills_propose_every must be >= 1");
                }
                self.microskills_propose_every = n as usize;
            }
            "loopguard" => {
                let s = value
                    .as_str()
                    .ok_or_else(|| anyhow!("loopguard must be a string"))?;
                self.loopguard = normalize_loopguard(s)?;
            }
            "loopguard_aggr" => {
                let s = value
                    .as_str()
                    .ok_or_else(|| anyhow!("loopguard_aggr must be a string"))?;
                self.loopguard_aggr = normalize_aggr(s)?;
            }
            "loopguard_nudges" => {
                let n = as_i64(value).ok_or_else(|| anyhow!("must be a whole number"))?;
                if n < 1 {
                    bail!("loopguard_nudges must be >= 1");
                }
                self.loopguard_nudges = n as usize;
            }
            "loopguard_thresholds" => {
                let obj = value
                    .as_object()
                    .ok_or_else(|| anyhow!("loopguard_thresholds must be an object"))?;
                for (k, v) in obj {
                    let n = threshold_value(k, v)?;
                    self.loopguard_thresholds.insert(k.clone(), n);
                }
            }
            "judge" => {
                let s = value
                    .as_str()
                    .ok_or_else(|| anyhow!("judge must be a string"))?;
                let norm = s.trim().to_ascii_lowercase();
                if norm != "heuristic" {
                    bail!("judge supports only the built-in \"heuristic\" mode (no model calls)");
                }
                self.judge = norm;
            }
            "sessions_ttl_days" => {
                let n = as_i64(value).ok_or_else(|| anyhow!("must be a whole number"))?;
                if n < 1 {
                    bail!("sessions_ttl_days must be >= 1");
                }
                self.sessions_ttl_days = n as u64;
            }
            "redact_logs" => {
                self.redact_logs =
                    parse_bool(value).ok_or_else(|| anyhow!("redact_logs must be a boolean"))?;
            }
            other => bail!("unknown setting {other:?}"),
        }
        Ok(())
    }

    pub fn apply_env_map(&mut self, env: &BTreeMap<String, String>) {
        for (suffix, _new_var, legacy_var) in ENV_KEY_PAIRS {
            let raw = ["MINIMIZERTOKEN_", "TE_"]
                .iter()
                .map(|prefix| format!("{prefix}{suffix}"))
                .find_map(|var| {
                    env.get(&var)
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty())
                        .map(|v| (var, v))
                });
            let Some((var, raw)) = raw else {
                continue;
            };
            if *suffix == "DISABLE" {
                if truthy_text(&raw) {
                    self.enabled = false;
                }
                continue;
            }
            let key = match *suffix {
                "MICROSKILLS" => "microskills",
                "LOOPGUARD" => "loopguard",
                "LOOPGUARD_AGGR" => "loopguard_aggr",
                "LOOPGUARD_NUDGES" => "loopguard_nudges",
                "JUDGE" => "judge",
                "SESSIONS_TTL_DAYS" => "sessions_ttl_days",
                "REDACT_LOGS" => "redact_logs",
                _ => continue,
            };
            let value = if raw.parse::<f64>().is_ok() {
                json!(raw.parse::<f64>().unwrap())
            } else if let Some(b) = parse_bool(&json!(raw)) {
                if matches!(key, "redact_logs" | "enabled") {
                    json!(b)
                } else {
                    json!(raw)
                }
            } else {
                json!(raw)
            };
            if let Err(err) = self.set(key, &value) {
                self.warnings.push(format!("{var}: {err}"));
            }
            let _ = legacy_var;
        }
    }

    pub fn apply_env(&mut self) {
        let env: BTreeMap<String, String> = std::env::vars().collect();
        self.apply_env_map(&env);
    }

    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "microskills": self.microskills,
            "microskills_max_facts": self.microskills_max_facts,
            "microskills_max_tokens": self.microskills_max_tokens,
            "microskills_propose_every": self.microskills_propose_every,
            "loopguard": self.loopguard,
            "loopguard_aggr": self.loopguard_aggr,
            "loopguard_nudges": self.loopguard_nudges,
            "loopguard_thresholds": self.loopguard_thresholds,
            "judge": self.judge,
            "sessions_ttl_days": self.sessions_ttl_days,
            "redact_logs": self.redact_logs,
        })
    }
}

pub fn apply_layer(cfg: &mut Config, source: &str, value: &Value) {
    let Some(map) = value.as_object() else {
        cfg.warnings
            .push(format!("{source}: configuration must be a JSON object"));
        return;
    };
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_by_key(|(k, _)| (*k).clone());
    for (key, value) in entries {
        if let Err(err) = cfg.set(key, value) {
            cfg.warnings.push(format!("{source}: {key}: {err}"));
        }
    }
}

pub fn config_from_layers(
    global: Option<&Value>,
    repo: Option<&Value>,
    env: &BTreeMap<String, String>,
) -> Config {
    let mut cfg = Config::default();
    if let Some(v) = global {
        apply_layer(&mut cfg, "global config", v);
    }
    if let Some(v) = repo {
        apply_layer(&mut cfg, "repo config", v);
    }
    cfg.apply_env_map(env);
    cfg
}

pub fn load_config(root: &Path, repo_dir: Option<&Path>) -> Config {
    let global = read_value(&root.join("config.json"));
    let repo = repo_dir.and_then(|d| read_value(&d.join("config.json")));
    let env: BTreeMap<String, String> = std::env::vars().collect();
    config_from_layers(global.as_ref(), repo.as_ref(), &env)
}

pub fn env_override_conflicts(env: &BTreeMap<String, String>) -> Vec<Value> {
    let mut out = Vec::new();
    for (suffix, new_var, legacy_var) in ENV_KEY_PAIRS {
        let new_val = env
            .get(*new_var)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let legacy_val = env
            .get(*legacy_var)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        if let (Some(nv), Some(lv)) = (new_val, legacy_val) {
            let differ = if *suffix == "DISABLE" {
                truthy_text(&nv) != truthy_text(&lv)
            } else if matches!(*suffix, "REDACT_LOGS") {
                parse_bool(&json!(nv)) != parse_bool(&json!(lv))
            } else {
                nv.to_ascii_lowercase() != lv.to_ascii_lowercase()
            };
            if differ {
                out.push(json!({
                    "setting": suffix.to_ascii_lowercase(),
                    "preferred": new_var,
                    "preferred_value": nv,
                    "legacy": legacy_var,
                    "legacy_value": lv,
                    "detail": "MINIMIZERTOKEN_* wins; legacy TE_* value is ignored",
                }));
            }
        }
    }
    out
}

pub fn update_config_file(path: &Path, updates: &[(String, Value)]) -> Result<Config> {
    let _lock = lock_file(path)?;
    let existing = read_value(path)
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut probe = Config::default();
    for (key, value) in updates {
        probe
            .set(key, value)
            .map_err(|err| anyhow!("{key}: {err}"))?;
    }
    let mut obj = serde_json::Map::new();
    for (key, value) in existing {
        if updates.iter().any(|(k, _)| k == &key) {
            continue;
        }
        if let Some(name) = key.strip_prefix("loopguard.") {
            let entry = obj
                .entry("loopguard_thresholds")
                .or_insert_with(|| Value::Object(Default::default()));
            if let Some(map) = entry.as_object_mut() {
                map.remove(name);
            }
            continue;
        }
        if key == "loopguard_thresholds" {
            let mut map = value.as_object().cloned().unwrap_or_default();
            for (k, _) in updates {
                if let Some(name) = k.strip_prefix("loopguard.") {
                    map.remove(name);
                }
            }
            if !map.is_empty() {
                obj.insert(key, Value::Object(map));
            }
            continue;
        }
        obj.insert(key, value);
    }
    for (key, value) in updates {
        if let Some(name) = key.strip_prefix("loopguard.") {
            let entry = obj
                .entry("loopguard_thresholds")
                .or_insert_with(|| Value::Object(Default::default()));
            let map = entry.as_object_mut().unwrap();
            map.insert(name.to_string(), json!(probe.loopguard_thresholds[name]));
        } else if key == "loopguard_thresholds" {
            let entry = obj
                .entry("loopguard_thresholds")
                .or_insert_with(|| Value::Object(Default::default()));
            if let Some(map) = entry.as_object_mut() {
                for (k, v) in &probe.loopguard_thresholds {
                    map.insert(k.clone(), json!(v));
                }
            }
        } else {
            let normalized = match key.as_str() {
                "microskills" => json!(probe.microskills),
                "loopguard" => json!(probe.loopguard),
                "loopguard_aggr" => json!(probe.loopguard_aggr),
                "enabled" => json!(probe.enabled),
                "microskills_max_facts" => json!(probe.microskills_max_facts),
                "microskills_max_tokens" => json!(probe.microskills_max_tokens),
                "microskills_propose_every" => json!(probe.microskills_propose_every),
                "loopguard_nudges" => json!(probe.loopguard_nudges),
                "judge" => json!(probe.judge),
                "sessions_ttl_days" => json!(probe.sessions_ttl_days),
                "redact_logs" => json!(probe.redact_logs),
                _ => value.clone(),
            };
            obj.insert(key.clone(), normalized);
        }
    }
    write_json(path, &Value::Object(obj))?;
    Ok(probe)
}

pub fn unset_config_file(path: &Path, keys: &[String]) -> Result<()> {
    let _lock = lock_file(path)?;
    let Some(Value::Object(mut obj)) = read_value(path) else {
        return Ok(());
    };
    for key in keys {
        if let Some(name) = key.strip_prefix("loopguard.") {
            if let Some(Value::Object(map)) = obj.get_mut("loopguard_thresholds") {
                map.remove(name);
                if map.is_empty() {
                    obj.remove("loopguard_thresholds");
                }
            }
        } else if key == "loopguard_thresholds" {
            obj.remove("loopguard_thresholds");
        } else {
            if !matches!(
                key.as_str(),
                "enabled"
                    | "microskills"
                    | "microskills_max_facts"
                    | "microskills_max_tokens"
                    | "microskills_propose_every"
                    | "loopguard"
                    | "loopguard_aggr"
                    | "loopguard_nudges"
                    | "judge"
                    | "sessions_ttl_days"
                    | "redact_logs"
            ) && !THRESHOLD_KEYS.contains(&key.as_str())
            {
                bail!("unknown setting {key:?}");
            }
            obj.remove(key);
        }
    }
    write_json(path, &Value::Object(obj))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_aliases() {
        assert_eq!(normalize_microskills("ON").unwrap(), "envfacts+distiller");
        assert_eq!(normalize_loopguard("stop").unwrap(), "nudge");
        assert_eq!(normalize_loopguard("disabled").unwrap(), "off");
        assert!(normalize_microskills("bogus").is_err());
        assert!(normalize_aggr("wild").is_err());
    }

    #[test]
    fn precedence_is_env_then_repo_then_global_then_default() {
        let global = json!({
            "microskills_max_facts": 7,
            "loopguard_aggr": "conservative",
            "sessions_ttl_days": 14
        });
        let repo = json!({
            "microskills_max_facts": 5,
            "loopguard": "off"
        });
        let mut env = BTreeMap::new();
        env.insert("MINIMIZERTOKEN_LOOPGUARD_AGGR".into(), "aggressive".into());
        let cfg = config_from_layers(Some(&global), Some(&repo), &env);
        assert_eq!(cfg.microskills_max_facts, 5);
        assert_eq!(cfg.loopguard, "off");
        assert_eq!(cfg.loopguard_aggr, "aggressive");
        assert_eq!(cfg.sessions_ttl_days, 14);
        assert_eq!(cfg.microskills, "envfacts");
        assert!(cfg.redact_logs);
    }

    #[test]
    fn new_env_wins_over_legacy_env() {
        let mut env = BTreeMap::new();
        env.insert("MINIMIZERTOKEN_LOOPGUARD_AGGR".into(), "aggressive".into());
        env.insert("TE_LOOPGUARD_AGGR".into(), "conservative".into());
        let cfg = config_from_layers(None, None, &env);
        assert_eq!(cfg.loopguard_aggr, "aggressive");
        let conflicts = env_override_conflicts(&env);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0]["preferred"], "MINIMIZERTOKEN_LOOPGUARD_AGGR");
    }

    #[test]
    fn toggles_and_ttl_validate() {
        let mut cfg = Config::default();
        cfg.set("sessions_ttl_days", &json!(7)).unwrap();
        assert_eq!(cfg.sessions_ttl_days, 7);
        assert!(cfg.set("sessions_ttl_days", &json!(0)).is_err());
        cfg.set("redact_logs", &json!("false")).unwrap();
        assert!(!cfg.redact_logs);
    }
}
