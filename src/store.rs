use crate::config::{load_config, Config};
use crate::util::{
    append_jsonl_opts, atomic_write, canonical_or_absolute, ensure_dir, expand_tilde,
    file_mtime_unix, iso_now, lock_file, now_unix, read_json, read_value, repo_label, short_hash,
    write_json, write_value, FileLock,
};
use anyhow::Result;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn new() -> Self {
        let root = std::env::var("MINIMIZERTOKEN_HOME")
            .or_else(|_| std::env::var("TOKENECONOMIZER_HOME"))
            .map(|v| expand_tilde(&v))
            .unwrap_or_else(|_| crate::util::home_dir().join(".minimizertoken"));
        Self { root }
    }

    pub fn ensure(&self) -> Result<()> {
        ensure_dir(&self.root)?;
        ensure_dir(&self.root.join("repos"))?;
        ensure_dir(&self.root.join("opencode-sessions"))?;
        Ok(())
    }

    pub fn global_config_path(&self) -> PathBuf {
        self.root.join("config.json")
    }

    pub fn repo(&self, cwd: &Path) -> RepoStore {
        let root_path = canonical_or_absolute(cwd);
        let key = format!("r{}", short_hash(&root_path.to_string_lossy(), 12));
        let dir = self.root.join("repos").join(&key);
        RepoStore {
            key,
            dir,
            path: root_path,
        }
    }

    pub fn repos(&self) -> Vec<RepoStore> {
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir(self.root.join("repos")) {
            for entry in entries.flatten() {
                let dir = entry.path();
                let key = match dir.file_name().and_then(|s| s.to_str()) {
                    Some(s) => s.to_string(),
                    None => continue,
                };
                if !dir.is_dir() {
                    continue;
                }
                let meta = read_value(&dir.join("repo.json")).unwrap_or(Value::Null);
                let path = meta
                    .get("root")
                    .and_then(|v| v.as_str())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| dir.clone());
                out.push(RepoStore { key, dir, path });
            }
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out
    }

    pub fn lock(&self) -> Result<FileLock> {
        lock_file(&self.root.join(".store"))
    }

    /// Remove exported session files older than the configured TTL.
    /// Returns the number of removed files (0 on errors).
    pub fn prune_opencode_sessions(&self, ttl_days: u64) -> u64 {
        let dir = self.root.join("opencode-sessions");
        let cutoff = now_unix().saturating_sub(ttl_days.saturating_mul(86_400));
        let mut removed = 0u64;
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                if file_mtime_unix(&path).map(|m| m <= cutoff).unwrap_or(false)
                    && fs::remove_file(&path).is_ok()
                {
                    removed += 1;
                }
            }
        }
        removed
    }
}

#[derive(Clone, Debug)]
pub struct RepoStore {
    pub key: String,
    pub dir: PathBuf,
    pub path: PathBuf,
}

impl RepoStore {
    pub fn ensure(&self) -> Result<()> {
        ensure_dir(&self.dir)?;
        ensure_dir(&self.dir.join("sessions"))?;
        ensure_dir(&self.dir.join("turns"))?;
        let meta_path = self.dir.join("repo.json");
        let mut meta = read_value(&meta_path).unwrap_or_else(|| json!({}));
        let now = now_unix();
        let obj = meta.as_object_mut().unwrap();
        obj.entry("created_at").or_insert(json!(now));
        obj.insert("updated_at".into(), json!(now));
        obj.insert("root".into(), json!(self.path.to_string_lossy()));
        obj.insert("label".into(), json!(repo_label(&self.path)));
        obj.insert("key".into(), json!(self.key));
        write_value(&meta_path, &meta)?;
        Ok(())
    }

    /// Exclusive per-repository state lock. Protects read-modify-write cycles
    /// for envfacts.json, injection.json, envelope.json, notices.json and session files.
    pub fn lock(&self) -> Result<FileLock> {
        lock_file(&self.dir.join(".state"))
    }

    pub fn label(&self) -> String {
        repo_label(&self.path)
    }

    pub fn read_json<T: serde::de::DeserializeOwned>(&self, rel: &str) -> Option<T> {
        read_json(&self.dir.join(rel)).ok().flatten()
    }

    pub fn read_value(&self, rel: &str) -> Option<Value> {
        read_value(&self.dir.join(rel))
    }

    pub fn write_json<T: serde::Serialize>(&self, rel: &str, value: &T) -> Result<()> {
        let path = self.dir.join(rel);
        let _lock = lock_file(&path)?;
        write_json(&path, value)
    }

    pub fn write_value(&self, rel: &str, value: &Value) -> Result<()> {
        let path = self.dir.join(rel);
        let _lock = lock_file(&path)?;
        write_value(&path, value)
    }

    pub fn write_text(&self, rel: &str, text: &str) -> Result<()> {
        let path = self.dir.join(rel);
        let _lock = lock_file(&path)?;
        atomic_write(&path, text.as_bytes(), 0o600)
    }

    pub fn load_config(&self) -> Config {
        load_config(
            &self.dir.parent().and_then(|p| p.parent()).unwrap_or(&self.dir),
            Some(&self.dir),
        )
    }

    pub fn log_event(&self, kind: &str, mut fields: Value) {
        let ts = now_unix();
        if let Some(obj) = fields.as_object_mut() {
            obj.insert("kind".into(), json!(kind));
            obj.insert("at".into(), json!(ts));
        } else {
            fields = json!({ "kind": kind, "at": ts, "detail": fields });
        }
        let redact = self.load_config().redact_logs;
        append_jsonl_opts(&self.dir.join("events.jsonl"), &fields, redact);
    }

    pub fn append_ledger(&self, record: &Value) {
        let redact = self.load_config().redact_logs;
        append_jsonl_opts(&self.dir.join("ledger.jsonl"), record, redact);
    }

    pub fn ledger_records(&self) -> Vec<Value> {
        read_jsonl(&self.dir.join("ledger.jsonl"))
    }

    pub fn events_records(&self) -> Vec<Value> {
        read_jsonl(&self.dir.join("events.jsonl"))
    }

    pub fn last_nudge_at(&self) -> Option<u64> {
        let events = self.events_records();
        let mut last = events
            .iter()
            .filter(|r| r.get("kind").and_then(|v| v.as_str()) == Some("nudge"))
            .filter_map(|r| r.get("at").and_then(|v| v.as_u64()))
            .max();
        if last.is_none() {
            last = self
                .ledger_records()
                .iter()
                .filter(|r| {
                    r.get("kind").and_then(|v| v.as_str()) == Some("turn")
                        && r.get("nudges").and_then(|v| v.as_u64()).unwrap_or(0) > 0
                })
                .filter_map(|r| r.get("at").and_then(|v| v.as_u64()))
                .max();
        }
        last
    }

    pub fn injection(&self) -> Option<Value> {
        self.read_value("injection.json")
    }

    pub fn save_injection(&self, rendered: &str, ids: &[String]) -> Result<()> {
        self.save_injection_meta(rendered, ids, &json!({}))
    }

    pub fn save_injection_meta(&self, rendered: &str, ids: &[String], meta: &Value) -> Result<()> {
        let mut obj = json!({
            "rendered": rendered,
            "rendered_ids": ids,
            "selected_ids": ids,
            "updated_at": iso_now(),
        });
        if let (Some(target), Some(extra)) = (obj.as_object_mut(), meta.as_object()) {
            for (k, v) in extra {
                target.insert(k.clone(), v.clone());
            }
        }
        self.write_value("injection.json", &obj)
    }

    pub fn notices(&self) -> Value {
        self.read_value("notices.json").unwrap_or_else(|| json!({}))
    }

    pub fn save_notices(&self, value: &Value) -> Result<()> {
        self.write_value("notices.json", value)
    }
}

pub fn read_jsonl(path: &Path) -> Vec<Value> {
    let mut out = Vec::new();
    if let Ok(text) = fs::read_to_string(path) {
        for line in text.lines() {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                out.push(v);
            }
        }
    }
    out
}
