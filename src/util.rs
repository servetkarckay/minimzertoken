use anyhow::{anyhow, Context, Result};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

static REDACT_PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    vec![
        (
            Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----").unwrap(),
            "[REDACTED PRIVATE KEY]",
        ),
        (
            Regex::new(r"\bgh[pousr]_[A-Za-z0-9_]{20,}\b").unwrap(),
            "[REDACTED]",
        ),
        (
            Regex::new(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b").unwrap(),
            "[REDACTED]",
        ),
        (
            Regex::new(r"\bsk-[A-Za-z0-9_-]{16,}\b").unwrap(),
            "[REDACTED]",
        ),
        (
            Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
            "[REDACTED]",
        ),
        (
            Regex::new(r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b").unwrap(),
            "[REDACTED]",
        ),
        (
            Regex::new(r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b").unwrap(),
            "[REDACTED]",
        ),
        (
            Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{8,}").unwrap(),
            "Bearer [REDACTED]",
        ),
        (
            Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)([^/\s:@]+):([^/\s@]+)@").unwrap(),
            "$1[REDACTED]@",
        ),
        (
            Regex::new(r#"(?i)\b([A-Z0-9_]*(?:API_?KEY|ACCESS_?KEY|SECRET|TOKEN|PASSWORD|PASSWD|CREDENTIALS?))(\s*[:=]\s*)("[^"]*"|'[^']*'|[^\s,;]+)"#).unwrap(),
            "$1$2[REDACTED]",
        ),
    ]
});

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn iso_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub fn iso_from_unix(ts: u64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(ts as i64, 0)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| format!("unix:{ts}"))
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn short_hash(input: &str, len: usize) -> String {
    let full = sha256_hex(input);
    full.chars().take(len).collect()
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

pub fn ensure_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("creating directory {}", path.display()))?;
    set_mode(path, 0o700);
    Ok(())
}

fn temp_path_for(path: &Path) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("tmp");
    path.with_extension(format!("{ext}.{}.{stamp}.tmp", std::process::id()))
}

pub fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let tmp = temp_path_for(path);
    {
        let mut fh = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        fh.write_all(bytes)?;
        fh.sync_all().ok();
    }
    set_mode(&tmp, mode);
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("replacing {}", path.display()));
    }
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

pub fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    let mut bytes = bytes;
    bytes.push(b'\n');
    atomic_write(path, &bytes, 0o600)
}

pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => {
            let value = serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing {}", path.display()))?;
            Ok(Some(value))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn read_value(path: &Path) -> Option<Value> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
}

pub fn write_value(path: &Path, value: &Value) -> Result<()> {
    write_json(path, value)
}

pub fn lock_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

pub struct FileLock {
    file: File,
    #[allow(dead_code)]
    path: PathBuf,
}

impl Drop for FileLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            use std::os::unix::io::AsRawFd;
            let _ = libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// Acquire an exclusive advisory lock (flock on Unix) for a state file.
/// The lock is associated with a stable sidecar `<file>.lock` path.
pub fn lock_file(path: &Path) -> Result<FileLock> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let lock_path = lock_path_for(path);
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening lock {}", lock_path.display()))?;
    set_mode(&lock_path, 0o600);
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        loop {
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc == 0 {
                break;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(anyhow!("locking {}: {err}", lock_path.display()));
        }
    }
    Ok(FileLock {
        file,
        path: lock_path,
    })
}

pub fn redact_text(input: &str) -> String {
    let mut out = input.to_string();
    for (re, replacement) in REDACT_PATTERNS.iter() {
        out = re.replace_all(&out, *replacement).into_owned();
    }
    out
}

fn key_looks_secret(key: &str) -> bool {
    let k = key.to_ascii_uppercase();
    k.contains("TOKEN")
        || k.contains("SECRET")
        || k.contains("PASSWORD")
        || k.contains("PASSWD")
        || k.contains("API_KEY")
        || k.contains("APIKEY")
        || k.contains("ACCESS_KEY")
        || k.contains("PRIVATE_KEY")
        || k.contains("CREDENTIAL")
        || k == "AUTHORIZATION"
}

pub fn redact_value(value: &mut Value) {
    match value {
        Value::String(s) => *s = redact_text(s),
        Value::Array(items) => {
            for item in items {
                redact_value(item);
            }
        }
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if key_looks_secret(key) {
                    match item {
                        Value::Null | Value::Bool(_) | Value::Number(_) => {}
                        _ => *item = Value::String("[REDACTED]".into()),
                    }
                } else {
                    redact_value(item);
                }
            }
        }
        _ => {}
    }
}

pub fn append_jsonl_opts(path: &Path, value: &Value, redact: bool) {
    if let Some(parent) = path.parent() {
        let _ = ensure_dir(parent);
    }
    let _lock = lock_file(path).ok();
    let mut clean = value.clone();
    if redact {
        redact_value(&mut clean);
    }
    if let Ok(mut line) = serde_json::to_string(&clean) {
        line.push('\n');
        if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(path) {
            set_mode(path, 0o600);
            let _ = fh.write_all(line.as_bytes());
            let _ = fh.sync_all();
        }
    }
}

pub fn append_jsonl(path: &Path, value: &Value) {
    append_jsonl_opts(path, value, true);
}

pub fn record_error(root: &Path, message: &str) {
    let path = root.join("errors.log");
    if let Some(parent) = path.parent() {
        let _ = ensure_dir(parent);
    }
    let _lock = lock_file(&path).ok();
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&path) {
        set_mode(&path, 0o600);
        let _ = writeln!(fh, "--- {} pid={}", iso_now(), std::process::id());
        let _ = writeln!(fh, "{}", redact_text(message));
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return home_dir();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(raw)
}

pub fn canonical_or_absolute(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(path)
        }
    })
}

pub fn repo_label(root: &Path) -> String {
    root.file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| root.to_string_lossy().to_string())
}

pub fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

pub fn safe_session_file(id: &str) -> String {
    format!("{}.json", short_hash(id, 24))
}

pub fn json_str<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = value.get(*key).and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

pub fn json_u64(value: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(n) = value.get(*key).and_then(|v| v.as_u64()) {
            return Some(n);
        }
        if let Some(s) = value.get(*key).and_then(|v| v.as_str()) {
            if let Ok(n) = s.parse::<u64>() {
                return Some(n);
            }
        }
    }
    None
}

pub fn dir_usage(path: &Path) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut files = 0u64;
    let Ok(entries) = fs::read_dir(path) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let p = entry.path();
        match entry.metadata() {
            Ok(meta) if meta.is_dir() => {
                let (b, f) = dir_usage(&p);
                bytes += b;
                files += f;
            }
            Ok(meta) if meta.is_file() => {
                bytes += meta.len();
                files += 1;
            }
            _ => {}
        }
    }
    (bytes, files)
}

pub fn file_mtime_unix(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

pub fn parse_duration_secs(raw: &str) -> Result<u64> {
    let text = raw.trim().to_ascii_lowercase();
    if text.is_empty() {
        return Err(anyhow!("duration must not be empty"));
    }
    let (num, mult) = if let Some(v) = text.strip_suffix('d') {
        (v, 86_400u64)
    } else if let Some(v) = text.strip_suffix('h') {
        (v, 3_600u64)
    } else if let Some(v) = text.strip_suffix('m') {
        (v, 60u64)
    } else if let Some(v) = text.strip_suffix('s') {
        (v, 1u64)
    } else {
        (text.as_str(), 86_400u64)
    };
    let n: u64 = num
        .trim()
        .parse()
        .map_err(|_| anyhow!("invalid duration {raw:?}; use forms like 30d, 12h, 10m, 45s"))?;
    if n == 0 {
        return Err(anyhow!("duration must be greater than zero"));
    }
    n.checked_mul(mult)
        .ok_or_else(|| anyhow!("duration {raw:?} is too large"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_secrets() {
        let input = "token=ghp_abcdefghijklmnopqrstuvwxyz123456 password=hunter2 Bearer abcdefgh12345678 https://user:pass@example.com";
        let out = redact_text(input);
        assert!(!out.contains("ghp_abcdefghijklmnopqrstuvwxyz123456"));
        assert!(!out.contains("hunter2"));
        assert!(!out.contains("abcdefgh12345678"));
        assert!(!out.contains("user:pass"));
        assert!(out.contains("[REDACTED]"));
    }

    #[test]
    fn redacts_json_keys_recursively() {
        let mut value = serde_json::json!({
            "api_key": "sk-1234567890abcdef1234567890",
            "nested": {"note": "Authorization: Bearer abcdefgh12345678", "token": "abc"}
        });
        redact_value(&mut value);
        assert_eq!(value["api_key"], "[REDACTED]");
        assert_eq!(value["nested"]["token"], "[REDACTED]");
        assert!(!value["nested"]["note"].as_str().unwrap().contains("abcdefgh12345678"));
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration_secs("30d").unwrap(), 30 * 86_400);
        assert_eq!(parse_duration_secs("12h").unwrap(), 12 * 3_600);
        assert_eq!(parse_duration_secs("45s").unwrap(), 45);
        assert!(parse_duration_secs("0d").is_err());
        assert!(parse_duration_secs("nope").is_err());
    }
}
