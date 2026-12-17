use crate::config::Config;
use crate::observe::{form_repairs, is_bare_form, tool_of, Digest, Stage};
use crate::store::RepoStore;
use crate::util::redact_text;
use anyhow::{bail, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

const HEADER: &str = "# environment facts learned from earlier sessions in this repository";
const K_PROMOTE: usize = 3;
const GAMMA: f64 = 0.8;
const LAMBDA: f64 = 5.0;
const FIRE_GATE: f64 = 0.40;
const FIRE_MIN_N: u32 = 4;

static LINT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(skip|no need|don'?t|do not|stop|done|completed?|finish(?:ed)?|verify|verification|instead of (?:running|testing))\b").unwrap()
});

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Lifecycle {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub high: bool,
    #[serde(default)]
    pub drift: bool,
    #[serde(default = "default_state")]
    pub state: String,
    #[serde(default)]
    pub confirms: Vec<(u64, Vec<String>)>,
    #[serde(default)]
    pub contradicts: Vec<u64>,
    #[serde(default)]
    pub fire_num: u32,
    #[serde(default)]
    pub fire_den: u32,
    #[serde(default)]
    pub confirm_sessions: Vec<String>,
    #[serde(default)]
    pub contradict_sessions: Vec<String>,
    #[serde(default)]
    pub promoted_at: Option<u64>,
    #[serde(default)]
    pub retired_at: Option<u64>,
}

fn default_state() -> String {
    "CANDIDATE".into()
}

impl Lifecycle {
    pub fn new(key: &str, high: bool, drift: bool) -> Self {
        Self {
            key: key.to_string(),
            high,
            drift,
            state: "CANDIDATE".into(),
            ..Default::default()
        }
    }

    pub fn firing_rate(&self) -> f64 {
        if self.fire_den == 0 {
            0.0
        } else {
            self.fire_num as f64 / self.fire_den as f64
        }
    }

    pub fn injectable(&self) -> bool {
        self.state == "ACTIVE"
            && self.fire_den >= FIRE_MIN_N
            && self.firing_rate() >= FIRE_GATE
    }

    fn drifted_confirms(&self) -> usize {
        if !self.drift {
            return self.confirms.len();
        }
        let mut kept: Vec<BTreeSet<String>> = Vec::new();
        for (_, files) in &self.confirms {
            let set: BTreeSet<String> = files.iter().cloned().collect();
            if set.is_empty() || kept.iter().all(|k| set.is_disjoint(k)) {
                kept.push(set);
            }
        }
        kept.len()
    }

    pub fn score(&self, now: u64) -> f64 {
        let confirm: f64 = self
            .confirms
            .iter()
            .map(|(i, _)| GAMMA.powi(now.saturating_sub(*i) as i32))
            .sum();
        let contra: f64 = self
            .contradicts
            .iter()
            .map(|i| GAMMA.powi(now.saturating_sub(*i) as i32))
            .sum();
        confirm - LAMBDA * contra
    }

    pub fn state_reason(&self) -> String {
        match self.state.as_str() {
            "ACTIVE" => {
                let injectable = self.injectable();
                let gate = if injectable {
                    "meets the re-fire gate"
                } else {
                    "is gated until it meets the re-fire gate (fire rate >= 0.40 with at least 4 exercises)"
                };
                format!(
                    "promoted at fold {} after {} distinct confirmation(s); re-fire rate {:.2} ({}/{}) {}",
                    self.promoted_at.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                    self.drifted_confirms(),
                    self.firing_rate(),
                    self.fire_num,
                    self.fire_den,
                    gate
                )
            }
            "RETIRED" => {
                let at = self
                    .retired_at
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "?".into());
                if self.high && !self.contradicts.is_empty() {
                    format!("retired at fold {at} after a hard contradiction on a high-confidence fact")
                } else {
                    format!(
                        "retired at fold {at} because decayed score {:.3} fell below zero",
                        self.score(self.retired_at.unwrap_or(self.promoted_at.unwrap_or(0)))
                    )
                }
            }
            "CANDIDATE" => format!(
                "candidate: {} of {} distinct confirmation(s) needed for promotion",
                self.drifted_confirms(),
                K_PROMOTE
            ),
            other => format!("state {other}"),
        }
    }

    pub fn update(
        &mut self,
        now: u64,
        verdict: Option<&str>,
        fired: bool,
        exercised: bool,
        files: &[String],
    ) {
        self.update_with_session(now, verdict, fired, exercised, files, "");
    }

    pub fn update_with_session(
        &mut self,
        now: u64,
        verdict: Option<&str>,
        fired: bool,
        exercised: bool,
        files: &[String],
        session_id: &str,
    ) {
        if exercised {
            self.fire_den += 1;
            if fired {
                self.fire_num += 1;
            }
        }
        match verdict {
            Some("confirm") => {
                let session = if session_id.is_empty() {
                    "-".to_string()
                } else {
                    session_id.to_string()
                };
                self.confirm_sessions.push(session);
                self.confirms.push((now, files.to_vec()));
            }
            Some("contradict") => {
                let session = if session_id.is_empty() {
                    "-".to_string()
                } else {
                    session_id.to_string()
                };
                self.contradict_sessions.push(session);
                self.contradicts.push(now);
            }
            _ => {}
        }
        if self.state == "CANDIDATE" {
            if self.drifted_confirms() >= K_PROMOTE {
                self.state = "ACTIVE".into();
                self.promoted_at = Some(now);
            }
        } else if self.state == "ACTIVE" {
            let hard = self.high && verdict == Some("contradict");
            if hard || self.score(now) < 0.0 {
                self.state = "RETIRED".into();
                self.retired_at = Some(now);
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct FactParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub b_counts: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub b_fails: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub error_counts: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Optional relative subdirectory scope for future subproject-aware facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Optional environment precondition (for example an interpreter or virtualenv hint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_hint: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RenderOutcome {
    pub text: String,
    pub ids: Vec<String>,
    pub candidate_count: usize,
    pub skipped_ids: Vec<String>,
    pub over_budget_count: usize,
    pub scope_filtered_count: usize,
}

impl RenderOutcome {
    pub fn metadata(&self) -> Value {
        json!({
            "candidate_count": self.candidate_count,
            "selected_count": self.ids.len(),
            "selected_ids": self.ids,
            "skipped_count": self.skipped_ids.len(),
            "over_budget_count": self.over_budget_count,
            "skipped_ids": self.skipped_ids,
            "scope_filtered_count": self.scope_filtered_count,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fact {
    pub id: String,
    pub family: String,
    pub high: bool,
    #[serde(default)]
    pub params: FactParams,
    pub life: Lifecycle,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Forgotten {
    pub claim: String,
    pub record: Fact,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct EnvFacts {
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub now: u64,
    #[serde(default)]
    pub facts: BTreeMap<String, Fact>,
    #[serde(default)]
    pub forgotten: BTreeMap<String, Forgotten>,
    #[serde(default)]
    pub last_digest: Option<serde_json::Value>,
}

fn error_phrase(outcome: &str) -> &'static str {
    match outcome {
        "module_missing" => "ModuleNotFoundError",
        "command_missing" => "command not found",
        "script_missing" => "a file-not-found error",
        "usage_error" => "a usage error",
        "permission_denied" => "permission denied",
        _ => "an environment error",
    }
}

fn best_error(params: &FactParams) -> String {
    params
        .error_counts
        .iter()
        .max_by(|(ka, va), (kb, vb)| va.cmp(vb).then_with(|| kb.cmp(ka)))
        .map(|(k, _)| k.clone())
        .unwrap_or_else(|| "error".into())
}

fn moves_shell(form: &str) -> bool {
    form.starts_with("cd ") && form.contains(" && ")
}

fn working_form(fact: &Fact) -> Option<String> {
    let params = &fact.params;
    let mut net: Vec<(String, i64, u32)> = Vec::new();
    for (form, count) in &params.b_counts {
        let fails = params.b_fails.get(form).copied().unwrap_or(0);
        let n = *count as i64 - fails as i64;
        if n > 0 {
            net.push((form.clone(), n, *count));
        }
    }
    if net.is_empty() {
        return None;
    }
    let pool: Vec<_> = net.iter().filter(|(f, _, _)| !moves_shell(f)).cloned().collect();
    let pool = if pool.is_empty() { net } else { pool };
    pool.into_iter()
        .max_by(|a, b| {
            a.1.cmp(&b.1)
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| b.0.cmp(&a.0))
        })
        .map(|(f, _, _)| f)
}

impl Fact {
    pub fn claim(&self) -> String {
        let base = match self.family.as_str() {
            "form_repair" => {
                let Some(a) = &self.params.a else {
                    return String::new();
                };
                let Some(b) = working_form(self) else {
                    return String::new();
                };
                let err = best_error(&self.params);
                format!(
                    "`{a}` fails here with {}; `{b}` works.",
                    error_phrase(&err)
                )
            }
            "absent_tool" => {
                let Some(tool) = &self.params.tool else {
                    return String::new();
                };
                format!(
                    "`{tool}` fails here with command not found, and no other way to run it has worked."
                )
            }
            "env_hint" => self.params.env_hint.clone().unwrap_or_default(),
            _ => String::new(),
        };
        if base.is_empty() {
            return base;
        }
        let mut claim = base;
        if self.family != "env_hint" {
            if let Some(hint) = &self.params.env_hint {
                let h = hint.trim();
                if !h.is_empty() {
                    claim.push_str(&format!(" Precondition: {h}."));
                }
            }
        }
        if let Some(cwd) = &self.params.cwd {
            let c = cwd.trim().trim_matches('/');
            if !c.is_empty() {
                claim.push_str(&format!(" Applies in `{c}`."));
            }
        }
        claim
    }

    pub fn scope_matches(&self, cwd: Option<&Path>) -> bool {
        let Some(scope) = self.params.cwd.as_deref() else {
            return true;
        };
        let scope = scope.trim().trim_matches('/');
        if scope.is_empty() {
            return true;
        }
        let Some(current) = cwd else {
            return true;
        };
        let cur = current.to_string_lossy().replace('\\', "/");
        cur == scope || cur.ends_with(&format!("/{scope}"))
    }

    pub fn injectable(&self) -> bool {
        let claim = self.claim();
        self.life.injectable() && !claim.is_empty() && !LINT_RE.is_match(&claim)
    }
}

fn priority(fact: &Fact) -> u8 {
    match fact.family.as_str() {
        "form_repair" => 0,
        "absent_tool" => 1,
        "env_hint" => 2,
        _ => 9,
    }
}

impl EnvFacts {
    pub fn load(repo: &RepoStore) -> Self {
        let mut facts: Self = repo.read_json("envfacts.json").unwrap_or_default();
        facts.repo = repo.key.clone();
        facts
    }

    pub fn save(&self, repo: &RepoStore) -> Result<()> {
        repo.write_json("envfacts.json", self)
    }

    pub fn ensure_form_repair(&mut self, id: &str, intent: &str, a: &str) -> &mut Fact {
        self.facts.entry(id.to_string()).or_insert_with(|| Fact {
            id: id.to_string(),
            family: "form_repair".into(),
            high: false,
            params: FactParams {
                intent: Some(intent.to_string()),
                a: Some(a.to_string()),
                ..Default::default()
            },
            life: Lifecycle::new(id, false, false),
        })
    }

    fn ensure_absent_tool(&mut self, id: &str, tool: &str, intent: &str) -> &mut Fact {
        self.facts.entry(id.to_string()).or_insert_with(|| Fact {
            id: id.to_string(),
            family: "absent_tool".into(),
            high: true,
            params: FactParams {
                tool: Some(tool.to_string()),
                intent: Some(intent.to_string()),
                ..Default::default()
            },
            life: Lifecycle::new(id, true, false),
        })
    }

    pub fn ensure_env_hint(
        &mut self,
        id: &str,
        hint: &str,
        cwd: Option<&str>,
    ) -> &mut Fact {
        self.facts.entry(id.to_string()).or_insert_with(|| Fact {
            id: id.to_string(),
            family: "env_hint".into(),
            high: false,
            params: FactParams {
                env_hint: Some(hint.to_string()),
                cwd: cwd.map(|s| s.to_string()),
                ..Default::default()
            },
            life: Lifecycle::new(id, false, false),
        })
    }

    pub fn fold_session(
        &mut self,
        digest: &Digest,
        injected_ids: &BTreeSet<String>,
        session_id: Option<&str>,
    ) {
        let session = session_id.unwrap_or("-");
        let now = self.now;
        let files = digest.edited_files.clone();
        let stages: Vec<&Stage> = digest.calls.iter().filter_map(|c| c.stage.as_ref()).collect();

        let mut by_intent: BTreeMap<String, Vec<&Stage>> = BTreeMap::new();
        for stage in &stages {
            by_intent
                .entry(stage.intent.clone())
                .or_default()
                .push(*stage);
        }

        // Discover FormRepair candidates and update working-form counts.
        for intent in ["run_interpreter", "run_tests", "run_build", "package_tool"] {
            let seq = by_intent.get(intent).cloned().unwrap_or_default();
            let mut fails: Vec<&Stage> = seq.iter().copied().filter(|o| o.failed).collect();
            if intent != "run_tests" && intent != "run_build" {
                fails.retain(|o| o.bare);
            }
            for a in &fails {
                let repaired = seq.iter().any(|o| {
                    o.ok
                        && o.form != a.form
                        && form_repairs(&o.form, &a.form, intent)
                });
                if !repaired {
                    continue;
                }
                let id = format!("form_repair:{intent}:{}", a.form);
                let fact = self.ensure_form_repair(&id, intent, &a.form);
                *fact.params.error_counts.entry(a.outcome.clone()).or_insert(0) += 1;
            }

            // One piece of evidence per form per session.
            let mut ok_forms: Vec<String> = Vec::new();
            for o in &seq {
                if o.ok && !ok_forms.contains(&o.form) {
                    ok_forms.push(o.form.clone());
                }
            }
            let mut failed_forms: Vec<String> = Vec::new();
            for o in &seq {
                if o.failed && !ok_forms.contains(&o.form) && !failed_forms.contains(&o.form) {
                    failed_forms.push(o.form.clone());
                }
            }
            let ids: Vec<String> = self
                .facts
                .iter()
                .filter(|(_, f)| {
                    f.family == "form_repair" && f.params.intent.as_deref() == Some(intent)
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in ids {
                if let Some(f) = self.facts.get_mut(&id) {
                    let a = f.params.a.clone().unwrap_or_default();
                    for form in &ok_forms {
                        if form_repairs(form, &a, intent) {
                            *f.params.b_counts.entry(form.clone()).or_insert(0) += 1;
                        }
                    }
                    let known: Vec<String> = f.params.b_counts.keys().cloned().collect();
                    for form in &failed_forms {
                        if known.contains(form) {
                            *f.params.b_fails.entry(form.clone()).or_insert(0) += 1;
                        }
                    }
                }
            }
        }

        // Fold lifecycle for FormRepair facts.
        let form_ids: Vec<String> = self
            .facts
            .iter()
            .filter(|(_, f)| f.family == "form_repair")
            .map(|(id, _)| id.clone())
            .collect();
        for id in form_ids {
            let Some(fact) = self.facts.get(&id).cloned() else {
                continue;
            };
            let intent = fact.params.intent.clone().unwrap_or_default();
            let a = fact.params.a.clone().unwrap_or_default();
            let seq = by_intent.get(&intent).cloned().unwrap_or_default();
            if seq.is_empty() {
                continue;
            }
            let exercised = true;
            let a_failed = seq.iter().any(|o| o.form == a && o.failed);
            let b_forms: BTreeSet<String> = fact.params.b_counts.keys().cloned().collect();
            let b_ran = seq.iter().any(|o| {
                o.ok
                    && (b_forms.contains(&o.form)
                        || (!is_bare_form(&o.form) && form_repairs(&o.form, &a, &intent)))
            });
            let a_runner_ok = (intent == "run_build" || intent == "run_tests")
                && seq.iter().any(|o| o.form == a && o.ok);
            let fired = a_failed || (injected_ids.contains(&id) && b_ran && !a_failed);
            let verdict = if a_failed || (b_ran && !a_runner_ok) {
                Some("confirm")
            } else if a_runner_ok {
                Some("contradict")
            } else {
                None
            };
            if let Some(f) = self.facts.get_mut(&id) {
                f.life
                    .update_with_session(now, verdict, fired, exercised, &files, session);
            }
        }

        // AbsentTool family.
        let repaired_tools: BTreeSet<String> = self
            .facts
            .values()
            .filter(|f| f.family == "form_repair")
            .filter_map(|f| working_form(f))
            .map(|form| tool_of(&form))
            .collect();
        let worked_tools: BTreeSet<String> = stages
            .iter()
            .filter(|o| o.ok)
            .map(|o| tool_of(&o.form))
            .collect();
        let mut missing: BTreeMap<String, String> = BTreeMap::new();
        for stage in &stages {
            if matches!(
                stage.intent.as_str(),
                "run_build" | "run_tests" | "package_tool"
            ) && stage.outcome == "command_missing"
                && stage.bare
                && !stage.form.contains(char::is_whitespace)
                && !repaired_tools.contains(&stage.form)
            {
                missing
                    .entry(stage.form.clone())
                    .or_insert_with(|| stage.intent.clone());
            }
        }
        for (tool, intent) in &missing {
            if worked_tools.contains(tool) {
                continue;
            }
            let id = format!("absent_tool:{tool}");
            self.ensure_absent_tool(&id, tool, intent);
        }
        let absent_ids: Vec<String> = self
            .facts
            .iter()
            .filter(|(_, f)| f.family == "absent_tool")
            .map(|(id, _)| id.clone())
            .collect();
        for id in absent_ids {
            let Some(fact) = self.facts.get(&id).cloned() else {
                continue;
            };
            let tool = fact.params.tool.clone().unwrap_or_default();
            let want_intent = fact.params.intent.clone().unwrap_or_default();
            let seen: Vec<&Stage> = stages
                .iter()
                .copied()
                .filter(|o| tool_of(&o.form) == tool)
                .collect();
            let contradicted =
                repaired_tools.contains(&tool) || seen.iter().any(|o| o.ok);
            let missing_now = seen
                .iter()
                .any(|o| o.outcome == "command_missing" && o.form == tool && o.bare);
            let prevented = injected_ids.contains(&id)
                && !contradicted
                && stages.iter().any(|o| o.intent == want_intent);
            let fired = missing_now || prevented;
            let exercised = fired || contradicted;
            let verdict = if contradicted {
                Some("contradict")
            } else if fired {
                Some("confirm")
            } else {
                None
            };
            if let Some(f) = self.facts.get_mut(&id) {
                f.life
                    .update_with_session(now, verdict, fired, exercised, &files, session);
            }
        }

        self.last_digest = Some(serde_json::json!({
            "prompts": digest.prompts,
            "calls": digest.calls.len(),
            "edited_files": digest.edited_files.len(),
            "injected": injected_ids.len(),
        }));
        self.now += 1;
    }

    pub fn render(&self, cfg: &Config) -> (String, Vec<String>) {
        let outcome = self.render_outcome(cfg, None);
        (outcome.text, outcome.ids)
    }

    pub fn render_outcome(&self, cfg: &Config, cwd: Option<&Path>) -> RenderOutcome {
        let mut eligible = 0usize;
        let mut scope_filtered = 0usize;
        let mut cands: Vec<&Fact> = Vec::new();
        for fact in self.facts.values().filter(|f| f.injectable()) {
            if fact.scope_matches(cwd) {
                eligible += 1;
                cands.push(fact);
            } else {
                scope_filtered += 1;
            }
        }
        cands.sort_by(|a, b| {
            priority(a)
                .cmp(&priority(b))
                .then_with(|| {
                    let a_interp = a.params.intent.as_deref() == Some("run_interpreter");
                    let b_interp = b.params.intent.as_deref() == Some("run_interpreter");
                    b_interp.cmp(&a_interp)
                })
                .then_with(|| {
                    b.life
                        .firing_rate()
                        .partial_cmp(&a.life.firing_rate())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut chosen: Vec<&Fact> = Vec::new();
        let mut skipped_ids: Vec<String> = Vec::new();
        let mut over_budget_count = 0usize;
        for fact in cands {
            if chosen.len() >= cfg.microskills_max_facts {
                skipped_ids.push(fact.id.clone());
                continue;
            }
            let mut trial = chosen.clone();
            trial.push(fact);
            let text = render_lines(trial.iter().map(|f| f.claim()).collect());
            if text.chars().count() > cfg.microskills_max_tokens * 4 {
                over_budget_count += 1;
                skipped_ids.push(fact.id.clone());
                continue;
            }
            chosen = trial;
        }
        let lines: Vec<String> = chosen.iter().map(|f| f.claim()).collect();
        let rendered = render_lines(lines);
        let ids = chosen.iter().map(|f| f.id.clone()).collect();
        RenderOutcome {
            text: rendered,
            ids,
            candidate_count: eligible,
            skipped_ids,
            over_budget_count,
            scope_filtered_count: scope_filtered,
        }
    }

    pub fn explain(&self, id: &str) -> Option<Value> {
        if let Some(f) = self.facts.get(id) {
            let confirms: Vec<Value> = f
                .life
                .confirms
                .iter()
                .enumerate()
                .map(|(i, (at, files))| {
                    json!({
                        "at_fold": at,
                        "session": f.life.confirm_sessions.get(i).cloned().unwrap_or_else(|| "-".into()),
                        "files": files,
                    })
                })
                .collect();
            let contradicts: Vec<Value> = f
                .life
                .contradicts
                .iter()
                .enumerate()
                .map(|(i, at)| {
                    json!({
                        "at_fold": at,
                        "session": f.life.contradict_sessions.get(i).cloned().unwrap_or_else(|| "-".into()),
                    })
                })
                .collect();
            return Some(json!({
                "id": f.id,
                "family": f.family,
                "state": f.life.state,
                "high": f.life.high,
                "forgotten": false,
                "claim": redact_text(&f.claim()),
                "injectable": f.injectable(),
                "score": f.life.score(self.now),
                "firing_rate": f.life.firing_rate(),
                "fire_num": f.life.fire_num,
                "fire_den": f.life.fire_den,
                "confirms": confirms,
                "contradicts": contradicts,
                "promoted_at": f.life.promoted_at,
                "retired_at": f.life.retired_at,
                "reason": f.life.state_reason(),
                "params": f.params,
            }));
        }
        self.forgotten.get(id).map(|entry| {
            json!({
                "id": id,
                "family": entry.record.family,
                "state": entry.record.life.state,
                "high": entry.record.life.high,
                "forgotten": true,
                "claim": redact_text(&entry.claim),
                "injectable": false,
                "score": entry.record.life.score(self.now),
                "firing_rate": entry.record.life.firing_rate(),
                "fire_num": entry.record.life.fire_num,
                "fire_den": entry.record.life.fire_den,
                "reason": "forgotten by the user; restore with microskills unforget",
                "params": entry.record.params,
            })
        })
    }

    pub fn forget(&mut self, id: &str) -> Result<bool> {
        if self.forgotten.contains_key(id) {
            return Ok(false);
        }
        let Some(fact) = self.facts.remove(id) else {
            bail!("unknown fact id: {id}");
        };
        let claim = fact.claim();
        self.forgotten
            .insert(id.to_string(), Forgotten { claim, record: fact });
        Ok(true)
    }

    pub fn unforget(&mut self, id: &str) -> Result<bool> {
        let Some(entry) = self.forgotten.remove(id) else {
            if self.facts.contains_key(id) {
                return Ok(false);
            }
            bail!("unknown fact id: {id}");
        };
        self.facts.insert(id.to_string(), entry.record);
        Ok(true)
    }
}

fn render_lines(claims: Vec<String>) -> String {
    if claims.is_empty() {
        return String::new();
    }
    let mut out = String::from(HEADER);
    out.push('\n');
    for claim in claims {
        out.push_str("- ");
        out.push_str(&claim);
        out.push('\n');
    }
    out
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::Call;

    fn active_fact(facts: &mut EnvFacts, id: &str, a: &str, b: &str, intent: &str) {
        let fact = facts.ensure_form_repair(id, intent, a);
        fact.params.intent = Some(intent.to_string());
        fact.params.a = Some(a.to_string());
        fact.params.b_counts.insert(b.to_string(), 5);
        fact.params.error_counts.insert("module_missing".into(), 1);
        fact.life.state = "ACTIVE".into();
        fact.life.fire_den = 5;
        fact.life.fire_num = 5;
        fact.life.promoted_at = Some(0);
    }

    #[test]
    fn lifecycle_promotes_then_requires_refire_gate() {
        let mut life = Lifecycle::new("k", false, false);
        for i in 0..3 {
            life.update_with_session(i, Some("confirm"), true, true, &[], "s");
        }
        assert_eq!(life.state, "ACTIVE");
        assert_eq!(life.fire_den, 3);
        assert_eq!(life.confirms.len(), 3);
        assert!(!life.injectable());
        life.update_with_session(4, Some("confirm"), true, true, &[], "s4");
        assert_eq!(life.fire_den, 4);
        assert!(life.injectable());
        assert!(life.firing_rate() >= 0.40);
        assert!(life.score(4) > 0.0);
        assert!(life.state_reason().contains("re-fire rate"));
    }

    #[test]
    fn high_fact_retires_on_hard_contradiction() {
        let mut life = Lifecycle::new("high", true, false);
        for i in 0..3 {
            life.update_with_session(i, Some("confirm"), true, true, &[], "s");
        }
        assert_eq!(life.state, "ACTIVE");
        life.update_with_session(10, Some("contradict"), false, true, &[], "s2");
        assert_eq!(life.state, "RETIRED");
        assert!(life.retired_at.is_some());
        assert!(life.state_reason().contains("retired"));
    }

    #[test]
    fn explain_reports_sessions_score_and_reason() {
        let mut facts = EnvFacts::default();
        active_fact(
            &mut facts,
            "form_repair:run_tests:pytest",
            "pytest",
            "python -m pytest",
            "run_tests",
        );
        facts.now = 10;
        let id = "form_repair:run_tests:pytest";
        facts.facts.get_mut(id).unwrap().life.update_with_session(
            1,
            Some("confirm"),
            true,
            true,
            &[],
            "session-a",
        );
        let info = facts.explain(id).unwrap();
        assert_eq!(info["id"], id);
        assert_eq!(info["state"], "ACTIVE");
        assert_eq!(info["confirms"][0]["session"], "session-a");
        assert!(info["score"].as_f64().unwrap() > 0.0);
        assert!(info["reason"].as_str().unwrap().contains("ACTIVE") == false);
        assert!(info["reason"].as_str().unwrap().contains("promoted"));
    }

    #[test]
    fn render_is_greedy_and_records_skipped_and_over_budget() {
        let mut facts = EnvFacts::default();
        active_fact(
            &mut facts,
            "form_repair:run_tests:pytest",
            "pytest",
            "python -m pytest",
            "run_tests",
        );
        active_fact(
            &mut facts,
            "form_repair:run_build:npm run build",
            "npm run build",
            "npx tsc",
            "run_build",
        );
        let mut cfg = Config::default();
        cfg.microskills_max_facts = 1;
        let out = facts.render_outcome(&cfg, None);
        assert_eq!(out.ids.len(), 1);
        assert_eq!(out.candidate_count, 2);
        assert_eq!(out.skipped_ids.len(), 1);
        assert!(!out.text.is_empty());
        let meta = out.metadata();
        assert_eq!(meta["selected_count"], meta["selected_count"]);
        assert_eq!(meta["skipped_count"], 1);

        cfg.microskills_max_facts = 4;
        cfg.microskills_max_tokens = 1;
        let tight = facts.render_outcome(&cfg, None);
        assert!(tight.over_budget_count >= 1);
        assert!(tight.text.chars().count() <= cfg.microskills_max_tokens * 4);
    }

    #[test]
    fn env_hint_and_cwd_scope_are_part_of_fact_model() {
        let mut facts = EnvFacts::default();
        let id = "env_hint:web";
        {
            let f = facts.ensure_env_hint(id, "Use the repository virtualenv", Some("web"));
            f.life.state = "ACTIVE".into();
            f.life.fire_den = 4;
            f.life.fire_num = 4;
        }
        let fact = facts.facts.get(id).unwrap();
        assert!(fact.claim().contains("Use the repository virtualenv"));
        assert!(fact.claim().contains("Applies in `web`"));
        assert!(fact.scope_matches(Some(Path::new("/repo/web"))));
        assert!(!fact.scope_matches(Some(Path::new("/repo/api"))));
        let cfg = Config::default();
        let out = facts.render_outcome(&cfg, Some(Path::new("/repo/api")));
        assert_eq!(out.scope_filtered_count, 1);
        assert!(out.ids.is_empty());
    }

    #[test]
    fn folds_form_repair_and_absent_tool_from_digest() {
        let mut facts = EnvFacts::default();
        let failed = Call {
            tool: "bash".into(),
            input: json!({"command": "pytest -q"}),
            output: "ModuleNotFoundError: No module named pytest".into(),
            ok: Some(false),
            exit_code: Some(1),
            stage: Some(Stage {
                intent: "run_tests".into(),
                form: "pytest -q".into(),
                outcome: "module_missing".into(),
                failed: true,
                ok: false,
                bare: true,
            }),
        };
        let worked = Call {
            tool: "bash".into(),
            input: json!({"command": "python -m pytest -q"}),
            output: "3 passed".into(),
            ok: Some(true),
            exit_code: Some(0),
            stage: Some(Stage {
                intent: "run_tests".into(),
                form: "python -m pytest -q".into(),
                outcome: "ran".into(),
                failed: false,
                ok: true,
                bare: false,
            }),
        };
        let digest = Digest {
            calls: vec![failed, worked],
            edited_files: vec![],
            ..Default::default()
        };
        facts.fold_session(&digest, &BTreeSet::new(), Some("ses-1"));
        let id = "form_repair:run_tests:pytest -q";
        let fact = facts.facts.get(id).expect("form repair fact");
        assert_eq!(fact.life.confirms.len(), 1);
        assert_eq!(fact.life.confirm_sessions, vec!["ses-1".to_string()]);
        assert_eq!(facts.now, 1);
    }
}
