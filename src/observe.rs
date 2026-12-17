use regex::Regex;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::LazyLock;

static ERR_LIKE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)(Traceback \(most recent call last\)|\b\w*Error\b|\bFAILED\b|\bassert\b|Exception|errors during collection|^# fail [1-9]|^not ok \d|\b[1-9]\d* (?:failing|failures?)\b|Failures: [1-9]|^--- FAIL: |^FAIL\t|^FAIL$|BUILD FAILED|(?i:\berror: ))").unwrap()
});

static COMMAND_MISSING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)(command not found|not recognized as an internal or external command|executable file not found|: not found\s*$)").unwrap()
});
static MODULE_MISSING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(ModuleNotFoundError|No module named|Cannot find module|MODULE_NOT_FOUND|Module not found|ImportError)").unwrap()
});
static PERMISSION_DENIED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(Permission denied|EACCES|Operation not permitted)").unwrap()
});
static SCRIPT_MISSING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(can't open file|No such file or directory|cannot find the path specified)").unwrap()
});
static USAGE_ERROR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(unrecognized arguments|no such option|invalid option|unknown option|usage:)").unwrap()
});

#[derive(Clone, Debug)]
pub struct Stage {
    pub intent: String,
    pub form: String,
    pub outcome: String,
    pub failed: bool,
    pub ok: bool,
    pub bare: bool,
}

#[derive(Clone, Debug)]
pub struct Call {
    pub tool: String,
    pub input: Value,
    pub output: String,
    pub ok: Option<bool>,
    pub exit_code: Option<i64>,
    pub stage: Option<Stage>,
}

#[derive(Clone, Debug, Default)]
pub struct Digest {
    pub calls: Vec<Call>,
    pub prompts: usize,
    pub prompt_text: String,
    pub edited_files: Vec<String>,
    pub tokens: u64,
    pub cost: f64,
    pub models: Vec<String>,
    pub assistant_messages: usize,
    pub user_messages: usize,
}

pub fn canon_tool(name: &str) -> String {
    let n = name.trim().to_ascii_lowercase();
    match n.as_str() {
        "bash" | "shell" | "powershell" | "sh" | "zsh" => "bash",
        "read" | "view" | "read_file" => "view",
        "grep" | "search" => "grep",
        "glob" | "find_files" => "glob",
        "edit" | "multiedit" | "str_replace" | "str_replace_editor" | "apply_patch" => "edit",
        "write" | "create" | "write_file" => "create",
        _ => return name.trim().to_string(),
    }
    .to_string()
}

pub fn is_content_tool(tool: &str) -> bool {
    matches!(tool, "view" | "grep" | "glob")
}

pub fn is_shell_tool(tool: &str) -> bool {
    tool == "bash"
}

fn basename(path: &str) -> String {
    let p = path.replace('\\', "/");
    let p = p.trim_end_matches('/');
    p.rsplit('/').next().unwrap_or(p).to_string()
}

fn strip_exe(name: &str) -> String {
    let b = basename(name);
    if b.to_ascii_lowercase().ends_with(".exe") {
        b[..b.len() - 4].to_string()
    } else {
        b
    }
}

fn first_business_segment(cmd: &str) -> String {
    let mut pieces = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if ch == '\\' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
                continue;
            }
            cur.push(ch);
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
            cur.push(ch);
        } else if ch == ';' || ch == '\n' {
            pieces.push(std::mem::take(&mut cur));
        } else if ch == '&' {
            if chars.peek() == Some(&'&') {
                chars.next();
                pieces.push(std::mem::take(&mut cur));
            } else {
                cur.push(ch);
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        pieces.push(cur);
    }
    let quiet = [
        "cd", "export", "set", "source", ".", "echo", "printf", "true", "false", ":", "pushd",
        "popd", "pwd",
    ];
    for piece in pieces {
        let seg = piece.split('|').next().unwrap_or("").trim();
        if seg.is_empty() {
            continue;
        }
        let first = seg.split_whitespace().next().unwrap_or("");
        let base = strip_exe(first);
        if quiet.contains(&base.as_str()) {
            continue;
        }
        return seg.to_string();
    }
    cmd.trim().to_string()
}

fn normalize_form_token(token: &str) -> String {
    let t = token.trim().trim_matches(['\'', '"']).replace('\\', "/");
    if t.to_ascii_lowercase().ends_with(".exe") {
        t[..t.len() - 4].to_string()
    } else {
        t
    }
}

struct ParsedCommand {
    intent: String,
    form: String,
}

fn is_runner_base(base: &str) -> bool {
    matches!(
        base,
        "pytest" | "py.test" | "tox" | "nox" | "nosetests" | "trial" | "jest" | "vitest"
            | "mocha" | "playwright" | "cypress" | "rspec" | "phpunit" | "ctest" | "bats"
            | "ava" | "karma" | "minitest"
    )
}

fn is_build_base(base: &str) -> bool {
    matches!(
        base,
        "make" | "cmake" | "ninja" | "bazel" | "tsc" | "eslint" | "prettier" | "ruff"
            | "flake8" | "pylint" | "mypy" | "pyright" | "black" | "isort" | "golangci-lint"
            | "gcc" | "g++" | "clang" | "javac" | "webpack" | "vite" | "pre-commit"
            | "shellcheck" | "cargo" | "go" | "dotnet" | "mvn" | "mvnw" | "gradle" | "gradlew"
            | "hatch"
    )
}

fn is_interpreter_base(base: &str) -> bool {
    base == "python"
        || base.starts_with("python")
        || matches!(
            base,
            "pypy" | "pypy3" | "py" | "node" | "nodejs" | "deno" | "bun" | "tsx" | "ts-node"
                | "ruby" | "perl" | "php" | "rscript" | "julia" | "lua" | "elixir"
        )
}

fn is_package_base(base: &str) -> bool {
    matches!(
        base,
        "pip" | "pip3" | "uv" | "poetry" | "pipenv" | "pdm" | "conda" | "mamba" | "micromamba"
            | "npm" | "yarn" | "pnpm" | "corepack" | "apt" | "apt-get" | "brew" | "gem"
            | "bundle" | "composer" | "cargo" | "go" | "dotnet" | "mvn" | "gradle"
            | "rustup" | "pyenv" | "nvm" | "asdf"
    )
}

fn skip_to_sub(tokens: &[String], start: usize) -> Option<usize> {
    let mut i = start;
    while i < tokens.len() {
        let t = &tokens[i];
        if t.starts_with('-') && t != "-" {
            // Options that consume a value for common package managers.
            if matches!(
                t.as_str(),
                "--prefix"
                    | "--cwd"
                    | "--dir"
                    | "--workspace"
                    | "-w"
                    | "-C"
                    | "--filter"
                    | "--workspace-root"
                    | "--python"
                    | "-p"
                    | "--package"
                    | "--project"
                    | "--directory"
                    | "--extra"
                    | "--with"
                    | "--group"
                    | "--env-file"
            ) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        return Some(i);
    }
    None
}

fn classify_inner(tokens: &[String], prefix: Option<&str>) -> Option<ParsedCommand> {
    if tokens.is_empty() {
        return None;
    }
    // Strip env assignments and wrappers.
    let mut i = 0;
    while i < tokens.len() {
        let t = &tokens[i];
        if t.contains('=') && !t.starts_with('-') && t.split('=').next().unwrap_or("").chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            i += 1;
            continue;
        }
        match strip_exe(t).as_str() {
            "sudo" => {
                i += 1;
                while i < tokens.len() && tokens[i].starts_with('-') {
                    i += 2;
                }
                continue;
            }
            "env" => {
                i += 1;
                while i < tokens.len() && tokens[i].starts_with('-') {
                    i += if tokens[i] == "-u" || tokens[i] == "-C" { 2 } else { 1 };
                }
                continue;
            }
            "time" | "nice" | "timeout" | "nohup" | "exec" => {
                i += 1;
                while i < tokens.len() && tokens[i].starts_with('-') {
                    i += if matches!(
                        tokens[i].as_str(),
                        "-n" | "-s" | "-k" | "-f" | "-o" | "--signal" | "--kill-after"
                    ) {
                        2
                    } else {
                        1
                    };
                }
                if tokens.get(i - 1).map(|s| s.as_str()) == Some("timeout") {
                    // timeout takes a duration argument
                    if i < tokens.len() && !tokens[i].starts_with('-') {
                        i += 1;
                    }
                }
                continue;
            }
            "xvfb-run" => {
                i += 1;
                continue;
            }
            "command" => {
                // `command -v pytest` is a probe, not a run; `command pytest` runs.
                if tokens.get(i + 1).map(|s| s.as_str()) == Some("-v") {
                    return None;
                }
                if tokens.get(i + 1).map(|s| s.as_str()) == Some("-p") {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            _ => break,
        }
    }
    let tokens = &tokens[i..];
    if tokens.is_empty() {
        return None;
    }
    let head = normalize_form_token(&tokens[0]);
    let base = strip_exe(&head);
    let prefix_norm = prefix.map(|p| p.trim().to_string());

    let with_prefix = |form: String| -> String {
        match (&prefix_norm, form.is_empty()) {
            (Some(p), false) => format!("{p} {form}"),
            (Some(p), true) => p.clone(),
            (None, _) => form,
        }
    };

    // Launchers that run another command.
    if matches!(base.as_str(), "npx" | "bunx" | "uvx") {
        let Some(idx) = skip_to_sub(tokens, 1) else {
            return Some(ParsedCommand {
                intent: "package_tool".into(),
                form: with_prefix(head.clone()),
            });
        };
        let child = normalize_form_token(&tokens[idx]);
        let child_base = strip_exe(&child);
        let form = with_prefix(format!("{head} {child}"));
        let intent = if is_runner_base(&child_base) {
            "run_tests"
        } else if is_build_base(&child_base) || matches!(child_base.as_str(), "eslint" | "prettier" | "tsc") {
            "run_build"
        } else {
            "package_tool"
        };
        return Some(ParsedCommand { intent: intent.into(), form });
    }
    if matches!(base.as_str(), "uv" | "poetry" | "pipenv" | "pdm" | "bundle")
        && tokens.get(1).map(|s| s.as_str()) == Some("run")
        || (base == "bundle" && tokens.get(1).map(|s| s.as_str()) == Some("exec"))
    {
        let verb = if base == "bundle" { "exec" } else { "run" };
        let mut idx = 2;
        // Skip launcher options and their values.
        while idx < tokens.len() && tokens[idx].starts_with('-') {
            let takes_value = matches!(
                tokens[idx].as_str(),
                "--with" | "--extra" | "--group" | "--python" | "-p" | "--package" | "--project"
                    | "--directory" | "--env-file" | "--index" | "--pyproject"
            );
            idx += if takes_value { 2 } else { 1 };
        }
        if idx < tokens.len() {
            let child = classify_inner(&tokens[idx..], Some(&format!("{head} {verb}")));
            if child.is_some() {
                return child;
            }
        }
        return Some(ParsedCommand {
            intent: "package_tool".into(),
            form: with_prefix(format!("{head} {verb}")),
        });
    }

    // JavaScript package managers / task heads.
    if matches!(base.as_str(), "npm" | "pnpm" | "yarn" | "bun" | "corepack") {
        let Some(j) = skip_to_sub(tokens, 1) else {
            return Some(ParsedCommand {
                intent: "package_tool".into(),
                form: with_prefix(head.clone()),
            });
        };
        let sub = tokens[j].clone();
        let sub_l = sub.to_ascii_lowercase();
        if matches!(sub_l.as_str(), "test" | "t" | "tst") {
            return Some(ParsedCommand {
                intent: "run_tests".into(),
                form: with_prefix(format!("{head} {sub}")),
            });
        }
        if matches!(sub_l.as_str(), "run" | "run-script") {
            if let Some(k) = skip_to_sub(tokens, j + 1) {
                let script = tokens[k].clone();
                let sl = script.to_ascii_lowercase();
                let intent = if sl.contains("test") || sl == "t" {
                    "run_tests"
                } else if matches!(
                    sl.as_str(),
                    "build" | "check" | "lint" | "typecheck" | "type-check" | "compile" | "format" | "fmt" | "verify"
                ) {
                    "run_build"
                } else {
                    "package_tool"
                };
                return Some(ParsedCommand {
                    intent: intent.into(),
                    form: with_prefix(format!("{head} {sub} {script}")),
                });
            }
            return Some(ParsedCommand {
                intent: "package_tool".into(),
                form: with_prefix(format!("{head} {sub}")),
            });
        }
        let intent = match sub_l.as_str() {
            "build" | "compile" | "lint" | "typecheck" | "type-check" | "format" | "fmt" | "check" => "run_build",
            "install" | "i" | "ci" | "add" | "update" | "uninstall" | "remove" | "exec" | "dlx" => "package_tool",
            _ => {
                if sub_l.starts_with("test") {
                    "run_tests"
                } else if sub_l.starts_with("build") || sub_l.starts_with("lint") {
                    "run_build"
                } else {
                    "package_tool"
                }
            }
        };
        return Some(ParsedCommand {
            intent: intent.into(),
            form: with_prefix(format!("{head} {sub}")),
        });
    }

    // Build/task heads with subcommands.
    if base == "cargo" {
        let j = skip_to_sub(tokens, 1).unwrap_or(1);
        let sub = tokens.get(j).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        let (intent, form) = match sub.as_str() {
            "test" | "nextest" | "bench" => ("run_tests", format!("{head} {sub}")),
            "build" | "check" | "clippy" | "fmt" | "doc" | "audit" => ("run_build", format!("{head} {sub}")),
            "add" | "remove" | "install" | "update" | "publish" => ("package_tool", format!("{head} {sub}")),
            "run" => ("run_interpreter", format!("{head} run")),
            _ => ("run_build", format!("{head} {sub}")),
        };
        return Some(ParsedCommand {
            intent: intent.into(),
            form: with_prefix(form),
        });
    }
    if base == "go" {
        let j = skip_to_sub(tokens, 1).unwrap_or(1);
        let sub = tokens.get(j).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        let (intent, form) = match sub.as_str() {
            "test" => ("run_tests", "go test".to_string()),
            "build" | "vet" | "fmt" | "generate" | "mod" => ("run_build", format!("go {sub}")),
            "get" | "install" => ("package_tool", format!("go {sub}")),
            "run" => ("run_interpreter", "go run".to_string()),
            _ => ("run_build", format!("go {sub}")),
        };
        return Some(ParsedCommand {
            intent: intent.into(),
            form: with_prefix(form),
        });
    }
    if base == "dotnet" {
        let j = skip_to_sub(tokens, 1).unwrap_or(1);
        let sub = tokens.get(j).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        let (intent, form) = match sub.as_str() {
            "test" => ("run_tests", "dotnet test".to_string()),
            "build" | "publish" | "format" => ("run_build", format!("dotnet {sub}")),
            "add" => ("package_tool", "dotnet add".to_string()),
            "run" => ("run_interpreter", "dotnet run".to_string()),
            _ => ("run_build", format!("dotnet {sub}")),
        };
        return Some(ParsedCommand {
            intent: intent.into(),
            form: with_prefix(form),
        });
    }
    if matches!(base.as_str(), "mvn" | "mvnw" | "gradle" | "gradlew") {
        let has_test = tokens.iter().skip(1).any(|t| t.to_ascii_lowercase().ends_with("test") || t.eq_ignore_ascii_case("test"));
        let form = if has_test {
            format!("{head} test")
        } else {
            head.clone()
        };
        return Some(ParsedCommand {
            intent: if has_test { "run_tests" } else { "run_build" }.into(),
            form: with_prefix(form),
        });
    }
    if base == "make" {
        let has_test = tokens
            .iter()
            .skip(1)
            .any(|t| matches!(t.as_str(), "test" | "check" | "tests"));
        let target = tokens
            .iter()
            .skip(1)
            .find(|t| matches!(t.as_str(), "test" | "check" | "tests"))
            .cloned()
            .unwrap_or_else(|| "all".into());
        return Some(ParsedCommand {
            intent: if has_test { "run_tests" } else { "run_build" }.into(),
            form: with_prefix(if has_test { format!("{head} {target}") } else { head.clone() }),
        });
    }
    if base == "hatch" {
        let j = skip_to_sub(tokens, 1).unwrap_or(1);
        let sub = tokens.get(j).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        if sub == "test" {
            return Some(ParsedCommand {
                intent: "run_tests".into(),
                form: with_prefix("hatch test".into()),
            });
        }
        return Some(ParsedCommand {
            intent: "run_build".into(),
            form: with_prefix(format!("hatch {sub}")),
        });
    }

    if base == "bundle" && tokens.get(1).map(|s| s.as_str()) == Some("exec") {
        let child = classify_inner(&tokens[2..], Some(&format!("{head} exec")));
        return child;
    }

    // Interpreters.
    if is_interpreter_base(&base) {
        let mut j = 1;
        let mut module: Option<String> = None;
        let mut script: Option<String> = None;
        while j < tokens.len() {
            let t = &tokens[j];
            if t == "-m" || t == "--module" {
                if let Some(m) = tokens.get(j + 1) {
                    module = Some(normalize_form_token(m));
                }
                break;
            }
            if t.starts_with('-') {
                // options like -c, -u, -W take args sometimes; `-c` ends the search
                if t == "-c" {
                    break;
                }
                j += 1;
                continue;
            }
            script = Some(normalize_form_token(t));
            break;
        }
        if let Some(module) = module {
            let mod_base = strip_exe(&module);
            let is_test_mod = matches!(
                mod_base.as_str(),
                "pytest" | "unittest" | "nose" | "django" | "tox" | "nox" | "nose2"
            );
            let is_build_mod = matches!(
                mod_base.as_str(),
                "mypy" | "ruff" | "compileall" | "py_compile" | "build" | "pylint" | "flake8"
            );
            let intent = if is_test_mod {
                "run_tests"
            } else if is_build_mod {
                "run_build"
            } else {
                "run_interpreter"
            };
            return Some(ParsedCommand {
                intent: intent.into(),
                form: with_prefix(format!("{head} -m {module}")),
            });
        }
        if let Some(script) = script {
            let sbase = strip_exe(&script);
            let sl = sbase.to_ascii_lowercase();
            let is_test_script = matches!(sl.as_str(), "runtests.py" | "manage.py" | "test" | "pytest")
                || sl.ends_with("_test.py")
                || sl.starts_with("test_")
                || sl.ends_with("tests.py");
            if is_test_script {
                let suffix = if sl == "manage.py"
                    && tokens.iter().skip(1).any(|t| t.eq_ignore_ascii_case("test"))
                {
                    format!("{head} {script} test")
                } else {
                    format!("{head} {script}")
                };
                return Some(ParsedCommand {
                    intent: "run_tests".into(),
                    form: with_prefix(suffix),
                });
            }
        }
        return Some(ParsedCommand {
            intent: "run_interpreter".into(),
            form: with_prefix(head.clone()),
        });
    }

    // Known test runners.
    if is_runner_base(&base) {
        return Some(ParsedCommand {
            intent: "run_tests".into(),
            form: with_prefix(head.clone()),
        });
    }

    // Build tools and linters.
    if is_build_base(&base) {
        return Some(ParsedCommand {
            intent: "run_build".into(),
            form: with_prefix(head.clone()),
        });
    }

    // Package tools.
    if is_package_base(&base) {
        let Some(j) = skip_to_sub(tokens, 1) else {
            return Some(ParsedCommand {
                intent: "package_tool".into(),
                form: with_prefix(head.clone()),
            });
        };
        let sub = tokens[j].clone();
        let sub_l = sub.to_ascii_lowercase();
        let form = if matches!(
            sub_l.as_str(),
            "install" | "add" | "remove" | "uninstall" | "update" | "ci" | "i" | "sync" | "get"
        ) {
            format!("{head} {sub}")
        } else {
            head.clone()
        };
        return Some(ParsedCommand {
            intent: "package_tool".into(),
            form: with_prefix(form),
        });
    }

    None
}

pub fn is_bare_form(form: &str) -> bool {
    let head = form.split_whitespace().next().unwrap_or("");
    !head.contains('/')
        && !head.contains('\\')
        && !form.contains(" activate ")
        && !form.contains(" run ")
        && !form.contains(" exec ")
        && !form.starts_with("conda run")
        && !form.starts_with("poetry run")
        && !form.starts_with("pipenv run")
        && !form.starts_with("uv run")
        && !form.starts_with("npx ")
        && !form.starts_with("uvx ")
}

pub fn outcome_from_output(
    output: &str,
    ok_hint: Option<bool>,
    exit_code: Option<i64>,
    form: &str,
) -> (String, bool, bool) {
    let text = output.to_string();
    let command_missing = exit_code == Some(127) || COMMAND_MISSING.is_match(&text);
    let module_missing = MODULE_MISSING.is_match(&text);
    let permission = PERMISSION_DENIED.is_match(&text);
    let script_missing = !command_missing
        && SCRIPT_MISSING.is_match(&text)
        && (form.contains(".py") || form.contains("python") || form.contains("node"));
    let usage = USAGE_ERROR.is_match(&text) && ok_hint == Some(false);
    if command_missing {
        return ("command_missing".into(), true, false);
    }
    if module_missing {
        return ("module_missing".into(), true, false);
    }
    if permission {
        return ("permission_denied".into(), true, false);
    }
    if script_missing {
        return ("script_missing".into(), true, false);
    }
    if usage {
        return ("usage_error".into(), true, false);
    }
    let error_like = ERR_LIKE.is_match(&text);
    let failed_hint = ok_hint == Some(false)
        || exit_code.map(|c| c != 0).unwrap_or(false);
    if error_like || failed_hint {
        return ("error".into(), true, false);
    }
    ("ran".into(), false, true)
}

pub fn classify_command(
    cmd: &str,
    output: &str,
    ok_hint: Option<bool>,
    exit_code: Option<i64>,
) -> Option<Stage> {
    if cmd.trim().is_empty() {
        return None;
    }
    let segment = first_business_segment(cmd);
    if segment.trim().is_empty() {
        return None;
    }
    let tokens: Vec<String> = segment
        .split_whitespace()
        .map(|t| t.trim_matches(['\'', '"']).to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let parsed = classify_inner(&tokens, None)?;
    let (outcome, failed, ok) = outcome_from_output(output, ok_hint, exit_code, &parsed.form);
    let bare = is_bare_form(&parsed.form);
    Some(Stage {
        intent: parsed.intent,
        form: parsed.form,
        outcome,
        failed,
        ok,
        bare,
    })
}

pub fn tool_call_from_parts(name: &str, input: &Value, output: &str, ok: Option<bool>, exit_code: Option<i64>) -> Call {
    let tool = canon_tool(name);
    let stage = if is_shell_tool(&tool) {
        let cmd = input
            .get("command")
            .or_else(|| input.get("cmd"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        classify_command(cmd, output, ok, exit_code)
    } else {
        None
    };
    Call {
        tool,
        input: input.clone(),
        output: output.to_string(),
        ok,
        exit_code,
        stage,
    }
}

fn edited_path_from_input(tool: &str, input: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if matches!(tool, "edit" | "create") {
        for key in ["path", "filePath", "file_path", "relative_path"] {
            if let Some(p) = input.get(key).and_then(|v| v.as_str()) {
                if !p.is_empty() {
                    out.push(basename(p));
                }
            }
        }
        if let Some(arr) = input.get("paths").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(p) = item.as_str() {
                    if !p.is_empty() {
                        out.push(basename(p));
                    }
                }
            }
        }
    }
    out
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
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

fn flat_to_nested(msg: &Value) -> Value {
    if msg.get("info").is_some() || msg.get("parts").is_some() {
        return msg.clone();
    }
    let kind = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if kind != "user" && kind != "assistant" {
        return msg.clone();
    }
    let mut info = serde_json::Map::new();
    info.insert("id".into(), msg.get("id").cloned().unwrap_or(Value::Null));
    info.insert("role".into(), serde_json::json!(kind));
    if kind == "assistant" {
        if let Some(model) = msg.get("model").and_then(|v| v.as_object()) {
            if let Some(id) = model.get("id") {
                info.insert("modelID".into(), id.clone());
            }
        }
        if let Some(model) = msg.get("modelID") {
            info.insert("modelID".into(), model.clone());
        }
        for key in ["cost", "tokens"] {
            if let Some(v) = msg.get(key) {
                info.insert(key.into(), v.clone());
            }
        }
    }
    let mut parts = Vec::new();
    if kind == "user" {
        parts.push(serde_json::json!({
            "type": "text",
            "text": msg.get("text").cloned().unwrap_or_else(|| msg.get("content").cloned().unwrap_or(Value::String(String::new())))
        }));
    } else if let Some(content) = msg.get("content").and_then(|v| v.as_array()) {
        for block in content {
            if let Some(obj) = block.as_object() {
                let btype = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if btype == "text" {
                    parts.push(serde_json::json!({"type": "text", "text": obj.get("text").cloned().unwrap_or(Value::String(String::new()))}));
                } else if btype == "tool" {
                    parts.push(block.clone());
                }
            }
        }
    }
    serde_json::json!({"info": Value::Object(info), "parts": parts})
}

pub fn parse_transcript(path: &std::path::Path) -> Option<Digest> {
    let bytes = std::fs::read(path).ok()?;
    let root: Value = serde_json::from_slice(&bytes).ok()?;
    let messages: Vec<Value> = match root {
        Value::Array(items) => items,
        Value::Object(obj) => {
            let raw = obj.get("messages")?.as_array()?.clone();
            let session_dir = obj
                .get("info")
                .and_then(|i| i.get("directory"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            raw.into_iter()
                .map(|m| {
                    let mut nested = flat_to_nested(&m);
                    if let (Some(dir), Some(info)) = (&session_dir, nested.get_mut("info")) {
                        if let Some(info_obj) = info.as_object_mut() {
                            info_obj.entry("path").or_insert_with(|| serde_json::json!({"cwd": dir}));
                        }
                    }
                    nested
                })
                .collect()
        }
        _ => return None,
    };

    let mut digest = Digest::default();
    let mut edited = BTreeSet::new();
    let mut models = BTreeSet::new();
    for raw in messages {
        let msg = flat_to_nested(&raw);
        let info = msg.get("info").cloned().unwrap_or(Value::Null);
        let role = info.get("role").and_then(|v| v.as_str()).unwrap_or("");
        if role == "user" {
            let text = msg
                .get("parts")
                .and_then(|v| v.as_array())
                .map(|parts| {
                    parts
                        .iter()
                        .filter(|p| {
                            p.get("type").and_then(|v| v.as_str()) == Some("text")
                                && !p.get("synthetic").and_then(|v| v.as_bool()).unwrap_or(false)
                                && !p.get("ignored").and_then(|v| v.as_bool()).unwrap_or(false)
                        })
                        .filter_map(|p| p.get("text").and_then(|v| v.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            if !text.trim().is_empty() {
                digest.prompts += 1;
                digest.user_messages += 1;
                digest.prompt_text = text;
            }
            continue;
        }
        if role != "assistant" {
            continue;
        }
        digest.assistant_messages += 1;
        if let Some(model) = info.get("modelID").and_then(|v| v.as_str()) {
            if !model.is_empty() {
                models.insert(model.to_string());
            }
        }
        if let Some(cost) = info.get("cost").and_then(|v| v.as_f64()) {
            digest.cost += cost;
        }
        if let Some(tokens) = info.get("tokens").and_then(|v| v.as_object()) {
            let cache = tokens.get("cache").and_then(|v| v.as_object());
            let input = tokens.get("input").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let output = tokens.get("output").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let reasoning = tokens.get("reasoning").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let cache_read = cache
                .and_then(|c| c.get("read"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let cache_write = cache
                .and_then(|c| c.get("write"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            digest.tokens += (input + output + reasoning + cache_read + cache_write) as u64;
        }
        if let Some(parts) = msg.get("parts").and_then(|v| v.as_array()) {
            for part in parts {
                if part.get("type").and_then(|v| v.as_str()) != Some("tool") {
                    continue;
                }
                let name = part.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                let state = part.get("state").cloned().unwrap_or(Value::Null);
                let status = state.get("status").and_then(|v| v.as_str()).unwrap_or("");
                let input = state.get("input").cloned().unwrap_or_else(|| serde_json::json!({}));
                let mut ok_hint: Option<bool> = None;
                let mut exit_code: Option<i64> = None;
                if let Some(exit) = state
                    .get("metadata")
                    .and_then(|m| m.get("exit").or_else(|| m.get("exit_code")))
                    .and_then(|v| v.as_i64())
                {
                    exit_code = Some(exit);
                    ok_hint = Some(exit == 0);
                }
                let output = if status == "error" {
                    ok_hint = Some(false);
                    let err = state.get("error").cloned().unwrap_or(Value::Null);
                    if let Some(s) = err.as_str() {
                        s.to_string()
                    } else if let Some(s) = err.get("message").and_then(|v| v.as_str()) {
                        s.to_string()
                    } else {
                        text_of_content(state.get("content"))
                    }
                } else {
                    let out = state
                        .get("output")
                        .or_else(|| state.get("content"))
                        .and_then(|v| {
                            if v.is_string() || v.is_array() || v.is_object() {
                                Some(v)
                            } else {
                                None
                            }
                        });
                    text_of_content(out)
                };
                let call = tool_call_from_parts(name, &input, &output, ok_hint, exit_code);
                for file in edited_path_from_input(&call.tool, &input) {
                    edited.insert(file);
                }
                digest.calls.push(call);
            }
        }
    }
    digest.edited_files = edited.into_iter().collect();
    digest.models = models.into_iter().collect();
    Some(digest)
}

pub fn form_repairs(working: &str, failed: &str, intent: &str) -> bool {
    if working == failed {
        return false;
    }
    if intent == "run_build" {
        let runner_words = [
            "run", "exec", "npx", "uv", "uvx", "pipx", "poetry", "pipenv", "conda",
            "micromamba", "pixi", "-m", "python", "python3", "make", "cargo", "npm", "pnpm",
            "yarn", "bun", "go", "dotnet", "mvn", "gradle",
        ];
        let a_words: Vec<&str> = failed.split_whitespace().collect();
        let b_words: Vec<&str> = working.split_whitespace().collect();
        return b_words.iter().any(|w| {
            a_words.contains(w) && !runner_words.contains(&w.to_ascii_lowercase().as_str())
        });
    }
    if intent == "run_tests" {
        return true;
    }
    !is_bare_form(working)
}

pub fn tool_of(form: &str) -> String {
    let words: Vec<&str> = form.split_whitespace().collect();
    if words.is_empty() {
        return String::new();
    }
    // Prefer the test runner/module name after -m or after common launchers.
    for (i, w) in words.iter().enumerate() {
        if (*w == "-m" || *w == "--module") && i + 1 < words.len() {
            return strip_exe(&words[i + 1]);
        }
    }
    let last = words.last().copied().unwrap_or("");
    if !last.starts_with('-') {
        return strip_exe(last);
    }
    let first = words.first().copied().unwrap_or("");
    strip_exe(first)
}


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonicalizes_tool_names() {
        assert_eq!(canon_tool("Bash"), "bash");
        assert_eq!(canon_tool("shell"), "bash");
        assert_eq!(canon_tool("str_replace_editor"), "edit");
        assert_eq!(canon_tool("read_file"), "view");
        assert_eq!(canon_tool("custom_tool"), "custom_tool");
    }

    #[test]
    fn classifies_and_normalizes_test_commands() {
        let failed = classify_command(
            "pytest -q",
            "ModuleNotFoundError: No module named pytest",
            Some(false),
            Some(1),
        )
        .unwrap();
        assert_eq!(failed.intent, "run_tests");
        assert_eq!(failed.outcome, "module_missing");
        assert!(failed.failed);
        assert!(failed.bare);
        let worked = classify_command(
            "python -m pytest -q",
            "3 passed in 0.1s",
            Some(true),
            Some(0),
        )
        .unwrap();
        assert_eq!(worked.intent, "run_tests");
        assert!(worked.ok);
        assert!(form_repairs(&worked.form, &failed.form, "run_tests"));
    }

    #[test]
    fn outcome_detects_common_failures() {
        let (outcome, failed, ok) =
            outcome_from_output("bash: foo: command not found", Some(false), Some(127), "foo");
        assert_eq!(outcome, "command_missing");
        assert!(failed);
        assert!(!ok);
        let (outcome, failed, ok) = outcome_from_output("All good", Some(true), Some(0), "cmd");
        assert_eq!(outcome, "ran");
        assert!(!failed);
        assert!(ok);
    }

    #[test]
    fn parses_test_fixture_export() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/export.json");
        let digest = parse_transcript(&path).expect("fixture export should parse");
        assert_eq!(digest.prompts, 1);
        assert_eq!(digest.calls.len(), 2);
        assert_eq!(digest.tokens, 150);
        let first = digest.calls[0].stage.as_ref().unwrap();
        assert_eq!(first.intent, "run_tests");
        assert!(first.failed);
    }
}
