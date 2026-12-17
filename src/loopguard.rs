use crate::config::Config;
use crate::observe::{canon_tool, classify_command};
use crate::store::RepoStore;
use crate::util::{short_hash, now_unix};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::LazyLock;
use regex::Regex;

static TEST_RUN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(runtests(\.py)?|\bpytest\b|py\.test|manage\.py\s+test|python\s+-m\s+unittest|\btox\b|\bnox\b|\btrial\b|python\d?\s+-c\b|\bvitest\b|\bjest\b|\bmocha\b|\brspec\b|\bphpunit\b|\bctest\b|\bbats\b|\bgo test\b|cargo\s+test|npm\s+(?:run\s+)?test|pnpm\s+(?:run\s+)?test|yarn\s+test|bun\s+test|dotnet\s+test|mvn\s+.*test|gradle\w*\s+.*test)").unwrap()
});

static ERR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)(Traceback \(most recent call last\)|\b\w*Error\b|\bFAILED\b|\bassert\b|Exception|errors during collection|^# fail [1-9]|^not ok \d|\b[1-9]\d* (?:failing|failures?)\b|Failures: [1-9]|^--- FAIL: |^FAIL\t|^FAIL$|BUILD FAILED|\b[1-9]\d* failed\b|^test result: FAILED)").unwrap()
});

static EDIT_TOOLS: &[&str] = &["edit", "create"];
static CONTENT_TOOLS: &[&str] = &["view", "grep", "glob"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnvelopeData {
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub resolved_turns: Vec<u64>,
    #[serde(default)]
    pub resolved_snaps: Vec<Value>,
}

impl Default for EnvelopeData {
    fn default() -> Self {
        Self { level: "default".into(), resolved_turns: Vec::new(), resolved_snaps: Vec::new() }
    }
}

#[derive(Clone, Debug)]
pub struct Tracker {
    pub data: EnvelopeData,
    pub level: String,
    pub margin: f64,
    pub pct: f64,
    pub min_samples: usize,
    pub overrides: BTreeMap<String, f64>,
}

#[derive(Clone, Debug)]
pub struct Thresholds {
    pub min_turns: f64,
    pub edit_churn: f64,
    pub distinct_edit_files: f64,
    pub error_outputs: f64,
    pub stagnation: f64,
    pub envelope_margin: f64,
    pub envelope_pct: f64,
    pub envelope_min_samples: f64,
    pub judge_confidence: f64,
    pub backstop_mult: f64,
    pub gate_min_turns: f64,
    pub gate_error_outputs: f64,
    pub nudge_on_ambiguous: bool,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            min_turns: 20.0,
            edit_churn: 4.0,
            distinct_edit_files: 3.0,
            error_outputs: 6.0,
            stagnation: 0.20,
            envelope_margin: 1.25,
            envelope_pct: 90.0,
            envelope_min_samples: 5.0,
            judge_confidence: 0.7,
            backstop_mult: 2.5,
            gate_min_turns: 18.0,
            gate_error_outputs: 8.0,
            nudge_on_ambiguous: false,
        }
    }
}

fn percentile(xs: &[u64], p: f64) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let mut sorted = xs.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    if n == 1 {
        return Some(sorted[0] as f64);
    }
    let i = (p / 100.0) * (n as f64 - 1.0);
    let lo = i.floor() as usize;
    let frac = i - lo as f64;
    if lo + 1 >= n {
        return Some(sorted[n - 1] as f64);
    }
    Some(sorted[lo] as f64 + frac * (sorted[lo + 1] as f64 - sorted[lo] as f64))
}

pub fn base_thresholds(level: &str) -> Thresholds {
    let mut t = Thresholds::default();
    match level.trim().to_ascii_lowercase().as_str() {
        "conservative" => {
            t.judge_confidence = 0.85;
            t.envelope_margin = 1.5;
            t.backstop_mult = 3.5;
            t.stagnation = 0.30;
            t.gate_min_turns = 24.0;
            t.min_turns = 28.0;
            t.edit_churn = 5.0;
            t.error_outputs = 8.0;
            t.envelope_min_samples = 7.0;
        }
        "aggressive" => {
            t.judge_confidence = 0.55;
            t.envelope_margin = 1.0;
            t.backstop_mult = 1.8;
            t.stagnation = 0.12;
            t.gate_min_turns = 12.0;
            t.min_turns = 14.0;
            t.edit_churn = 3.0;
            t.error_outputs = 4.0;
            t.envelope_min_samples = 3.0;
            t.nudge_on_ambiguous = true;
        }
        _ => {}
    }
    t
}

impl Tracker {
    pub fn load(repo: &RepoStore, cfg: &Config) -> Self {
        let data: EnvelopeData = repo.read_json("envelope.json").unwrap_or_default();
        let level = if cfg.loopguard_aggr.trim().is_empty() {
            "default".to_string()
        } else {
            cfg.loopguard_aggr.trim().to_ascii_lowercase()
        };
        let base = base_thresholds(&level);
        let ov = &cfg.loopguard_thresholds;
        let margin = ov.get("envelope_margin").copied().unwrap_or(base.envelope_margin);
        let pct = ov.get("envelope_pct").copied().unwrap_or(base.envelope_pct);
        let min_samples = ov
            .get("envelope_min_samples")
            .copied()
            .unwrap_or(base.envelope_min_samples) as usize;
        Self {
            data,
            level,
            margin,
            pct,
            min_samples: min_samples.max(1),
            overrides: ov.clone(),
        }
    }

    pub fn envelope(&self) -> Option<f64> {
        if self.data.resolved_turns.len() < self.min_samples {
            return None;
        }
        percentile(&self.data.resolved_turns, self.pct).map(|v| v * self.margin)
    }

    pub fn thresholds(&self) -> Thresholds {
        let mut t = base_thresholds(&self.level);
        if self.data.resolved_turns.len() >= self.min_samples {
            if let Some(p90) = percentile(&self.data.resolved_turns, 90.0) {
                let scaled = (0.6 * p90).round();
                t.min_turns = scaled.clamp(8.0, t.min_turns);
                t.gate_min_turns = scaled.clamp(6.0, t.gate_min_turns);
            }
        }
        let default = Thresholds::default();
        // Pinned values win over learned / preset values. Envelope-shaping pins
        // (envelope_margin, envelope_pct, envelope_min_samples) were applied by the tracker.
        for (k, v) in &self.overrides {
            match k.as_str() {
                "min_turns" => t.min_turns = *v,
                "edit_churn" => t.edit_churn = *v,
                "distinct_edit_files" => t.distinct_edit_files = *v,
                "error_outputs" => t.error_outputs = *v,
                "stagnation" => t.stagnation = *v,
                "backstop_mult" => t.backstop_mult = *v,
                "judge_confidence" => t.judge_confidence = *v,
                "gate_min_turns" => t.gate_min_turns = *v,
                "gate_error_outputs" => t.gate_error_outputs = *v,
                "envelope_margin" => t.envelope_margin = *v,
                "envelope_pct" => t.envelope_pct = *v,
                "envelope_min_samples" => t.envelope_min_samples = *v,
                _ => {
                    let _ = default;
                }
            }
        }
        t
    }

    pub fn update(&mut self, turns: u64, resolved: bool, snapshot: Option<Value>) {
        if resolved && turns > 0 {
            self.data.resolved_turns.push(turns);
            if let Some(s) = snapshot {
                self.data.resolved_snaps.push(s);
            }
            let cap = 500usize;
            if self.data.resolved_turns.len() > cap {
                let drop = self.data.resolved_turns.len() - cap;
                self.data.resolved_turns.drain(0..drop);
                if self.data.resolved_snaps.len() > cap {
                    let d2 = self.data.resolved_snaps.len() - cap;
                    self.data.resolved_snaps.drain(0..d2);
                }
            }
        }
    }

    pub fn save(&mut self, repo: &RepoStore) -> anyhow::Result<()> {
        self.data.level = self.level.clone();
        repo.write_json("envelope.json", &self.data)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SpiralState {
    #[serde(default)]
    pub turns: u32,
    #[serde(default)]
    pub edit_counts: BTreeMap<String, u32>,
    #[serde(default)]
    pub error_outputs: u32,
    #[serde(default)]
    pub test_runs: u32,
    #[serde(default)]
    pub fail_sigs: BTreeMap<String, u32>,
    #[serde(default)]
    pub repeated_fail_sigs: u32,
    #[serde(default)]
    pub recent: Vec<String>,
    #[serde(default)]
    pub last_failure_sig: Option<String>,
}

impl SpiralState {
    pub fn edit_churn(&self) -> u32 {
        self.edit_counts.values().copied().max().unwrap_or(0)
    }

    pub fn distinct_edit_files(&self) -> u32 {
        self.edit_counts.len() as u32
    }

    pub fn stagnation(&self) -> f64 {
        let total: u32 = self.fail_sigs.values().sum();
        if total == 0 {
            0.0
        } else {
            self.repeated_fail_sigs as f64 / total as f64
        }
    }

    pub fn snapshot(&self) -> Value {
        json!({
            "turns": self.turns,
            "edit_churn": self.edit_churn(),
            "distinct_edit_files": self.distinct_edit_files(),
            "error_outputs": self.error_outputs,
            "test_runs": self.test_runs,
            "fail_sigs": self.fail_sigs,
            "repeated_fail_sigs": self.repeated_fail_sigs,
            "stagnation": (self.stagnation() * 1000.0).round() / 1000.0,
        })
    }
}

fn basename(path: &str) -> String {
    let p = path.replace('\\', "/");
    p.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string()
}

fn edit_paths(tool: &str, input: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if EDIT_TOOLS.contains(&tool) {
        if let Some(arr) = input.get("paths").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(p) = item.as_str() {
                    let b = basename(p);
                    if !b.is_empty() && !out.contains(&b) {
                        out.push(b);
                    }
                }
            }
        }
        if out.is_empty() {
            for key in ["path", "filePath", "file_path", "relative_path"] {
                if let Some(p) = input.get(key).and_then(|v| v.as_str()) {
                    let b = basename(p);
                    if !b.is_empty() {
                        out.push(b);
                        break;
                    }
                }
            }
        }
    }
    out
}

fn failure_sig(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    let first = text.lines().find(|ln| ERR_RE.is_match(ln))?;
    let mut norm = String::new();
    let mut chars = first.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '0' && chars.peek() == Some(&'x') {
            chars.next();
            while let Some(&c) = chars.peek() {
                if c.is_ascii_hexdigit() {
                    chars.next();
                } else {
                    break;
                }
            }
            continue;
        }
        if ch.is_ascii_digit() {
            while let Some(&c) = chars.peek() {
                if c.is_ascii_digit() {
                    chars.next();
                } else {
                    break;
                }
            }
            continue;
        }
        if ch == '/' {
            while let Some(&c) = chars.peek() {
                if !c.is_whitespace() {
                    chars.next();
                } else {
                    break;
                }
            }
            continue;
        }
        norm.push(ch);
    }
    Some(short_hash(norm.trim(), 10))
}

fn update_spiral(
    st: &mut SpiralState,
    tool: &str,
    input: &Value,
    output: &str,
    failed: Option<bool>,
) -> Option<String> {
    st.turns += 1;
    let mut action = if tool.is_empty() { "?".to_string() } else { tool.to_string() };
    if EDIT_TOOLS.contains(&tool) {
        let names = edit_paths(tool, input);
        for b in &names {
            *st.edit_counts.entry(b.clone()).or_insert(0) += 1;
        }
        if !names.is_empty() {
            action = format!("edit {}", names.join(", "));
        }
    }
    let cmd = if tool == "bash" {
        input
            .get("command")
            .or_else(|| input.get("cmd"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
    } else {
        ""
    };
    let mut is_test_run = false;
    if !cmd.is_empty() {
        let one_line = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
        let short: String = one_line.chars().take(90).collect();
        action = format!("$ {short}");
        if TEST_RUN_RE.is_match(cmd) {
            st.test_runs += 1;
            is_test_run = true;
        }
    } else if tool == "grep" || tool == "glob" {
        let pat = input.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
        let pat: String = pat.chars().take(40).collect();
        action = format!("{tool} {pat}");
    } else if tool == "view" {
        let p = input
            .get("path")
            .or_else(|| input.get("file_path"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        action = format!("view {}", basename(p));
    }

    let can_fail = if CONTENT_TOOLS.contains(&tool) {
        failed == Some(true)
    } else {
        failed != Some(false)
    };
    let mut err_sig: Option<String> = None;
    if !output.is_empty() && can_fail && ERR_RE.is_match(output) {
        st.error_outputs += 1;
        if let Some(sig) = failure_sig(output) {
            if st.fail_sigs.contains_key(&sig) {
                st.repeated_fail_sigs += 1;
            }
            *st.fail_sigs.entry(sig.clone()).or_insert(0) += 1;
            st.last_failure_sig = Some(sig.clone());
            err_sig = Some(sig);
        }
    }
    let tag = err_sig
        .map(|s| format!("  [err#{s}]"))
        .unwrap_or_default();
    st.recent.push(format!("{:>3}: {}{}", st.turns, action, tag));
    if st.recent.len() > 40 {
        let drop = st.recent.len() - 40;
        st.recent.drain(0..drop);
    }
    if is_test_run {
        Some("test".into())
    } else {
        None
    }
}

pub fn is_stuck(st: &SpiralState, thr: &Thresholds) -> bool {
    if (st.turns as f64) < thr.min_turns {
        return false;
    }
    let churny = (st.edit_churn() as f64) >= thr.edit_churn
        || (st.distinct_edit_files() as f64) >= thr.distinct_edit_files;
    let noisy = (st.error_outputs as f64) >= thr.error_outputs;
    let repeating = st.stagnation() >= thr.stagnation;
    churny && noisy && repeating
}

fn assess_abort(
    st: &SpiralState,
    envelope: Option<f64>,
    thr: &Thresholds,
) -> (bool, String) {
    if !is_stuck(st, thr) {
        return (false, "not-stuck".into());
    }
    if let Some(env) = envelope {
        if (st.turns as f64) >= env {
            return (true, format!("envelope:{}>={:.0}", st.turns, env));
        }
    }
    (false, "stuck-but-within-envelope".into())
}

pub fn nudge_text(st: &SpiralState) -> String {
    let busiest = st
        .edit_counts
        .iter()
        .max_by(|(ka, va), (kb, vb)| va.cmp(vb).then_with(|| kb.cmp(ka)))
        .map(|(k, _)| k.clone())
        .unwrap_or_else(|| "one file".into());
    let total_edits: u32 = st.edit_counts.values().sum();
    format!(
        "Process check (automated): so far you've made {} edits across {} file(s) (most to `{}`) and run {} verification(s), and the same failure has recurred {} time(s) without the tests going green. This looks like a repetitive loop. Do NOT stop - instead step back and try a MATERIALLY DIFFERENT hypothesis: re-read the failing test's expectation, consider a different file or root cause than the ones you've been editing, and verify the new hypothesis directly before editing again.",
        total_edits,
        st.distinct_edit_files(),
        busiest,
        st.test_runs,
        st.repeated_fail_sigs
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnGuard {
    #[serde(default)]
    pub turn_key: String,
    #[serde(default)]
    pub st: SpiralState,
    #[serde(default)]
    pub whole: SpiralState,
    #[serde(default)]
    pub cum_turns: u32,
    #[serde(default)]
    pub segment: u32,
    #[serde(default)]
    pub nudges_done: u32,
    #[serde(default)]
    pub aborted: bool,
    #[serde(default)]
    pub abort_delivered: bool,
    #[serde(default)]
    pub events: Vec<Value>,
    #[serde(default)]
    pub last_edit: u32,
    #[serde(default)]
    pub last_verify: u32,
    #[serde(default)]
    pub last_verify_failed: bool,
    #[serde(default)]
    pub edits: u32,
    #[serde(default)]
    pub verifications: u32,
    /// Failure signature observed when the first nudge was delivered.
    #[serde(default)]
    pub nudge_baseline_sig: Option<String>,
    /// Tool call index at which the first nudge was delivered.
    #[serde(default)]
    pub nudged_at_call: Option<u32>,
    /// Failure signatures observed after a nudge was delivered.
    #[serde(default)]
    pub post_nudge_sigs: Vec<String>,
    /// Whether a failure signature observed after a nudge differed from the baseline.
    #[serde(default)]
    pub failure_signature_changed: Option<bool>,
}

impl TurnGuard {
    pub fn new(turn_key: &str) -> Self {
        Self {
            turn_key: turn_key.to_string(),
            st: SpiralState::default(),
            whole: SpiralState::default(),
            cum_turns: 0,
            segment: 0,
            nudges_done: 0,
            aborted: false,
            abort_delivered: false,
            events: Vec::new(),
            last_edit: 0,
            last_verify: 0,
            last_verify_failed: false,
            edits: 0,
            verifications: 0,
            nudge_baseline_sig: None,
            nudged_at_call: None,
            post_nudge_sigs: Vec::new(),
            failure_signature_changed: None,
        }
    }

    pub fn resolved_proxy(&self, stopped_normally: bool) -> bool {
        if !stopped_normally || self.aborted || self.cum_turns == 0 {
            return false;
        }
        !(self.last_verify_failed && self.last_verify > self.last_edit)
    }

    pub fn summary(&self, stopped_normally: bool) -> Value {
        json!({
            "turn_key": self.turn_key,
            "tool_calls": self.cum_turns,
            "nudges": self.nudges_done,
            "aborted": self.aborted,
            "resolved_proxy": self.resolved_proxy(stopped_normally),
            "edits": self.edits,
            "verifications": self.verifications,
            "stagnation": (self.whole.stagnation() * 1000.0).round() / 1000.0,
            "failure_signature_changed": self.failure_signature_changed,
            "nudge_baseline_sig": self.nudge_baseline_sig,
            "post_nudge_sigs": self.post_nudge_sigs,
        })
    }

    pub fn fold(
        &mut self,
        tool_name: &str,
        input: &Value,
        output: &str,
        is_error: bool,
        exit_code: Option<i64>,
        envelope: Option<f64>,
        thr: &Thresholds,
        nudge_budget: u32,
    ) -> Option<(String, String)> {
        let tool = canon_tool(tool_name);
        let cmd = if tool == "bash" {
            input
                .get("command")
                .or_else(|| input.get("cmd"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        } else {
            String::new()
        };

        let mut verifies = !cmd.is_empty() && TEST_RUN_RE.is_match(&cmd);
        let mut effective_code = if is_error {
            Some(exit_code.unwrap_or(1))
        } else if let Some(c) = exit_code {
            Some(c)
        } else {
            None
        };
        if tool == "bash" && !cmd.is_empty() {
            if let Some(stage) = classify_command(&cmd, output, Some(!is_error), exit_code) {
                if stage.intent == "run_tests" {
                    verifies = true;
                }
                if !is_error && stage.failed {
                    effective_code = Some(1);
                }
                if stage.ok && exit_code.is_none() {
                    effective_code = Some(0);
                }
            }
        }
        let failed_hint: Option<bool> = if is_error {
            Some(true)
        } else if let Some(c) = effective_code {
            Some(c != 0)
        } else {
            None
        };

        update_spiral(&mut self.st, &tool, input, output, failed_hint);
        update_spiral(&mut self.whole, &tool, input, output, failed_hint);

        if EDIT_TOOLS.contains(&tool.as_str()) {
            self.last_edit = self.cum_turns + 1;
            self.edits += 1;
        }
        if verifies {
            self.last_verify = self.cum_turns + 1;
            self.verifications += 1;
            if let Some(c) = effective_code {
                self.last_verify_failed = c != 0;
            } else {
                let failed_markers = ERR_RE.is_match(output);
                self.last_verify_failed = is_error || failed_markers;
            }
        }
        self.cum_turns += 1;
        if self.nudged_at_call.is_some() {
            if let Some(sig) = self.st.last_failure_sig.clone() {
                if !self.post_nudge_sigs.contains(&sig) {
                    self.post_nudge_sigs.push(sig.clone());
                }
                if let Some(base) = &self.nudge_baseline_sig {
                    if sig != *base {
                        self.failure_signature_changed = Some(true);
                    } else if self.failure_signature_changed.is_none() {
                        self.failure_signature_changed = Some(false);
                    }
                }
            }
        }
        if self.aborted {
            return None;
        }

        let reason = if let Some(env) = envelope {
            let backstop = env * thr.backstop_mult;
            if (self.cum_turns as f64) >= backstop && is_stuck(&self.st, thr) {
                format!("cum-backstop:{}>={:.0}t", self.cum_turns, backstop)
            } else {
                let (abort, r) = assess_abort(&self.st, Some(env), thr);
                if !abort {
                    if thr.nudge_on_ambiguous
                        && r == "judge-ambiguous-spared"
                        && self.nudges_done < nudge_budget
                    {
                        self.stop_decision("nudge", "ambiguous-past-envelope".into(), Some(env));
                        return Some(("nudge".into(), "ambiguous-past-envelope".into()));
                    }
                    return None;
                }
                r
            }
        } else {
            return None;
        };

        if self.nudges_done < nudge_budget {
            self.stop_decision("nudge", reason.clone(), envelope);
            Some(("nudge".into(), reason))
        } else {
            self.stop_decision("abort", reason.clone(), envelope);
            self.aborted = true;
            Some(("abort".into(), reason))
        }
    }

    fn stop_decision(&mut self, action: &str, reason: String, envelope: Option<f64>) {
        if self.events.len() >= 20 {
            let drop = self.events.len() - 19;
            self.events.drain(0..drop);
        }
        self.events.push(json!({
            "segment": self.segment,
            "action": action,
            "turn_in_segment": self.st.turns,
            "cum_turns": self.cum_turns,
            "envelope": envelope,
            "reason": reason,
            "snapshot": self.st.snapshot(),
        }));
    }

    pub fn nudge_body(&self) -> String {
        nudge_text(&self.st)
    }

    pub fn after_nudge(&mut self) {
        self.nudges_done += 1;
        self.segment += 1;
        if self.nudge_baseline_sig.is_none() {
            self.nudge_baseline_sig = self.st.last_failure_sig.clone();
            self.nudged_at_call = Some(self.cum_turns);
        }
        self.st = SpiralState::default();
    }
}

pub fn record_turn(repo: &RepoStore, cfg: &Config, guard: &TurnGuard, stopped_normally: bool) {
    let mut tracker = Tracker::load(repo, cfg);
    let resolved = guard.resolved_proxy(stopped_normally);
    let snap = guard.whole.snapshot();
    tracker.update(guard.cum_turns as u64, resolved, Some(snap));
    let _ = tracker.save(repo);
    let _ = now_unix();
}


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn envelope_percentile_and_margin_are_deterministic() {
        let data = EnvelopeData {
            resolved_turns: vec![4, 6, 8, 10, 12],
            resolved_snaps: Vec::new(),
            level: "default".into(),
        };
        let tracker = Tracker {
            data,
            level: "default".into(),
            margin: 1.25,
            pct: 90.0,
            min_samples: 5,
            overrides: BTreeMap::new(),
        };
        // p90 of 5 sorted values interpolates between index 3 and 4: 10 + 0.6*2 = 11.2
        let env = tracker.envelope().unwrap();
        assert!((env - 14.0).abs() < 1e-9);
        let thr = tracker.thresholds();
        // 0.6 * 11.2 = 6.72 -> rounds to 7, clamped to min 8
        assert_eq!(thr.min_turns, 8.0);
        assert_eq!(thr.gate_min_turns, 7.0);
    }

    #[test]
    fn envelope_needs_min_samples() {
        let tracker = Tracker {
            data: EnvelopeData {
                resolved_turns: vec![1, 2, 3],
                ..Default::default()
            },
            level: "default".into(),
            margin: 1.0,
            pct: 90.0,
            min_samples: 5,
            overrides: BTreeMap::new(),
        };
        assert!(tracker.envelope().is_none());
    }

    #[test]
    fn profiles_have_ordered_thresholds() {
        let cons = base_thresholds("conservative");
        let def = base_thresholds("default");
        let aggr = base_thresholds("aggressive");
        assert!(cons.min_turns > def.min_turns);
        assert!(def.min_turns > aggr.min_turns);
        assert!(cons.error_outputs >= def.error_outputs);
        assert!(def.error_outputs > aggr.error_outputs);
        assert!(aggr.nudge_on_ambiguous);
    }

    #[test]
    fn failure_signature_normalizes_numbers_and_paths() {
        let a = failure_sig("AssertionError: 123 at /tmp/foo.py").unwrap();
        let b = failure_sig("AssertionError: 456 at /tmp/bar.py").unwrap();
        assert_eq!(a, b);
        assert_ne!(a, failure_sig("ModuleNotFoundError: No module named pytest").unwrap());
    }

    #[test]
    fn records_whether_failure_signature_changes_after_nudge() {
        let mut guard = TurnGuard::new("t");
        guard.st.last_failure_sig = Some("baseline".into());
        guard.after_nudge();
        assert_eq!(guard.nudge_baseline_sig.as_deref(), Some("baseline"));
        assert_eq!(guard.nudged_at_call, Some(0));
        let thr = base_thresholds("aggressive");
        let _ = guard.fold(
            "bash",
            &json!({"command": "echo x"}),
            "AssertionError: boom at /tmp/a.py",
            true,
            Some(1),
            None,
            &thr,
            1,
        );
        assert_eq!(guard.failure_signature_changed, Some(true));
        assert!(!guard.post_nudge_sigs.is_empty());
        assert_eq!(guard.summary(true)["failure_signature_changed"], json!(true));
    }
}
