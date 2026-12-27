//! Deterministic tool-call categorization, timestamp parsing, and active-duration helpers.

use std::borrow::Cow;
use std::sync::LazyLock;

use burnlog_core::mcp_category;
use chrono::{DateTime, NaiveDateTime};
use regex::Regex;

static CI_POLL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:\bgh\s+run\s+(?:watch|list)\b|\bgh\s+pr\s+checks\b|\bgh\s+event\s+listen\b|\bgh\s+api\b[^\n]*(?:actions/runs|check-runs|check-suites|commits/[^\s]+/status|statuses)|\bgh\s+run\s+view\b[^\n]*--json|\b(?:sleep\s+\d+.*gh\s+|while\b.*gh\s+(?:run|pr\s+checks))|\bmanage_task\b)",
    )
    .expect("valid CI_POLL_RE")
});

static CI_LOG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\bgh\s+run\s+view\b[^\n]*--log|\bgh\s+api\b[^\n]*/logs\b)")
        .expect("valid CI_LOG_RE")
});

static BUILD_TEST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:xcodebuild|gradle|\./gradlew|cargo\s+(?:build|test|check|clippy|nextest))\b|\b(?:pnpm|npm|yarn|bun)\s+(?:run\s+)?(?:build|test|lint|typecheck|check|verify)\b|\b(?:vitest|jest|pytest|go\s+test|swift\s+(?:build|test)|turbo\s+run|tsc|eslint|biome)\b|\bdocker\s+(?:build|compose\s+build)\b)",
    )
    .expect("valid BUILD_TEST_RE")
});

static SLEEP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*sleep\s+\d+").expect("valid SLEEP_RE"));

static GIT_PR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:git\s+(?:status|diff|log|fetch|rebase|push|pull|commit|add|restore|checkout|switch|branch|worktree|merge|stash|show|reset)|gh\s+pr\s+(?:create|merge|view|diff|edit|comment|list|ready|close)|gh\s+issue)\b",
    )
    .expect("valid GIT_PR_RE")
});

static FILE_SHELL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(?:cat|head|tail|sed|awk|rg|grep|find|ls|wc|stat|file|tree|nl|bat)\b")
        .expect("valid FILE_SHELL_RE")
});

/// Categorized tool flags stored directly on `tool_calls`.
#[derive(Debug, Clone)]
pub struct ToolClass {
    pub category: Cow<'static, str>,
    pub is_ci_poll: bool,
    pub is_ci_log: bool,
    pub is_sleep_wait: bool,
    pub program: Option<String>,
}

impl ToolClass {
    pub const fn new(category: &'static str) -> Self {
        Self {
            category: Cow::Borrowed(category),
            is_ci_poll: false,
            is_ci_log: false,
            is_sleep_wait: false,
            program: None,
        }
    }

    pub fn owned(category: String) -> Self {
        Self {
            category: Cow::Owned(category),
            is_ci_poll: false,
            is_ci_log: false,
            is_sleep_wait: false,
            program: None,
        }
    }

    fn with_program(mut self, program: Option<String>) -> Self {
        self.program = program;
        self
    }
}

const MULTI_SUBCOMMAND_PROGRAMS: &[&str] = &[
    "git",
    "gh",
    "cargo",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "docker",
    "kubectl",
    "brew",
    "swift",
    "go",
    "uv",
    "pip",
    "rustup",
    "xcrun",
    "adb",
    "terraform",
    "helm",
    "systemctl",
    "launchctl",
    "burnlog",
];

fn is_valid_subcommand_token(tok: &str) -> bool {
    !tok.is_empty()
        && !tok.starts_with('-')
        && !tok.contains('/')
        && !tok.contains('=')
        && !tok.contains(':')
        && tok
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((key, _val)) = tok.split_once('=') else {
        return false;
    };
    !key.is_empty()
        && key.chars().enumerate().all(|(i, c)| {
            (i == 0 && (c.is_ascii_alphabetic() || c == '_'))
                || (i > 0 && (c.is_ascii_alphanumeric() || c == '_'))
        })
}

fn basename_lower(tok: &str) -> Option<String> {
    let cleaned = tok.trim_matches(|c| c == '"' || c == '\'');
    if cleaned.is_empty() || cleaned.contains('=') {
        return None;
    }
    let base = cleaned
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(cleaned)
        .trim()
        .to_ascii_lowercase();
    if base.is_empty()
        || !base
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        return None;
    }
    Some(base)
}

/// Extract the program name (and allowlisted subcommand) from a shell command line.
/// Never returns arguments, flags, paths, URLs, or environment variable values.
pub fn extract_program(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        if tok == "&&" || tok == "||" || tok == ";" || tok == "|" {
            return None;
        }
        if is_env_assignment(tok) {
            i += 1;
            continue;
        }
        match tok {
            "env" | "sudo" | "time" | "nice" | "command" | "nohup" => {
                i += 1;
                // Skip simple wrapper options like `-u user` or `-n 10` or `-p`.
                while i < tokens.len() && tokens[i].starts_with('-') {
                    let flag = tokens[i];
                    i += 1;
                    if matches!(flag, "-u" | "-g" | "-n" | "-C" | "-S") && i < tokens.len() {
                        i += 1;
                    }
                }
                continue;
            }
            "timeout" => {
                i += 1;
                while i < tokens.len() && tokens[i].starts_with('-') {
                    i += 1;
                }
                if i < tokens.len() {
                    // Skip the duration argument.
                    i += 1;
                }
                continue;
            }
            // Skip common shell compound prefixes so we still find the real executable if trivial.
            _ => break,
        }
    }
    let raw_prog = tokens.get(i).copied()?;
    let prog = basename_lower(raw_prog)?;
    i += 1;

    if !MULTI_SUBCOMMAND_PROGRAMS.contains(&prog.as_str()) {
        return Some(prog);
    }

    // For multi-subcommand CLIs, skip leading flags that don't take values? Stop on flags with
    // potential paths/values so we never accidentally capture an argument.
    let mut sub1: Option<String> = None;
    if let Some(tok) = tokens.get(i) {
        let low = tok
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        if is_valid_subcommand_token(&low) {
            sub1 = Some(low);
            i += 1;
        }
    }
    let Some(s1) = sub1 else {
        return Some(prog);
    };

    let wants_sub2 = matches!(
        (prog.as_str(), s1.as_str()),
        ("gh", "run" | "pr") | ("docker", "compose")
    );
    if wants_sub2 && let Some(tok) = tokens.get(i) {
        let low = tok
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        if is_valid_subcommand_token(&low) {
            return Some(format!("{prog} {s1} {low}"));
        }
    }
    Some(format!("{prog} {s1}"))
}

/// Classify a shell command string into a single durable category and extracted program name.
pub fn classify_bash(cmd: &str) -> ToolClass {
    let program = extract_program(cmd);
    if cmd.is_empty() {
        return ToolClass::new("other_shell").with_program(program);
    }
    if CI_POLL_RE.is_match(cmd) {
        return ToolClass {
            category: Cow::Borrowed("ci_polling"),
            is_ci_poll: true,
            is_ci_log: false,
            is_sleep_wait: false,
            program,
        };
    }
    if CI_LOG_RE.is_match(cmd) {
        return ToolClass {
            category: Cow::Borrowed("ci_log_reading"),
            is_ci_poll: false,
            is_ci_log: true,
            is_sleep_wait: false,
            program,
        };
    }
    // `gh run view <id>` without `--log` polls run status.
    let low = cmd.to_ascii_lowercase();
    if low.contains("gh run view") && !low.contains("--log") {
        return ToolClass {
            category: Cow::Borrowed("ci_polling"),
            is_ci_poll: true,
            is_ci_log: false,
            is_sleep_wait: false,
            program,
        };
    }
    if BUILD_TEST_RE.is_match(cmd) {
        return ToolClass::new("build_and_test").with_program(program);
    }
    if SLEEP_RE.is_match(cmd) {
        return ToolClass {
            category: Cow::Borrowed("sleep_wait"),
            is_ci_poll: false,
            is_ci_log: false,
            is_sleep_wait: true,
            program,
        };
    }
    if GIT_PR_RE.is_match(cmd) {
        return ToolClass::new("git_and_pr").with_program(program);
    }
    if FILE_SHELL_RE.is_match(cmd) {
        return ToolClass::new("file_read_search").with_program(program);
    }
    ToolClass::new("other_shell").with_program(program)
}

/// Classify a Claude Code tool call using only its name and structured input.
pub fn classify_claude_tool(name: &str, input: Option<&serde_json::Value>) -> ToolClass {
    match name {
        "Bash" => {
            let cmd = input
                .and_then(|v| v.get("command"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            classify_bash(cmd)
        }
        "Read" | "Glob" | "Grep" | "LS" => ToolClass::new("file_read_search"),
        "WebFetch" | "WebSearch" => ToolClass::new("web_research"),
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => ToolClass::new("file_edit_write"),
        "Task" | "Agent" | "Skill" | "TaskOutput" | "TaskStop" => {
            ToolClass::new("subagent_and_skill")
        }
        n if n.starts_with("mcp__") => mcp_category(n)
            .map(ToolClass::owned)
            .unwrap_or_else(|| ToolClass::new("mcp_tools")),
        _ => ToolClass::new("other_tool"),
    }
}

/// Classify a Codex tool call using its name and raw JSON/text input.
pub fn classify_codex_tool(name: &str, raw_input: &str) -> ToolClass {
    match name {
        "shell" | "shell_command" | "exec" | "exec_command" | "local_shell" => {
            let cmd = serde_json::from_str::<serde_json::Value>(raw_input)
                .ok()
                .and_then(|v| {
                    for k in ["cmd", "command", "script"] {
                        if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
                            return Some(s.to_string());
                        }
                        if let Some(arr) = v.get(k).and_then(|x| x.as_array()) {
                            let joined: Vec<&str> = arr.iter().filter_map(|x| x.as_str()).collect();
                            if !joined.is_empty() {
                                return Some(joined.join(" "));
                            }
                        }
                    }
                    None
                })
                .unwrap_or_else(|| raw_input.to_string());
            let low = cmd.to_ascii_lowercase();
            if low.contains("view_image")
                || low.contains("generated_images")
                || (low.contains("screenshot") && (low.contains(".png") || low.contains("sharp")))
            {
                ToolClass::new("images_and_screenshots")
            } else {
                classify_bash(&cmd)
            }
        }
        "apply_patch" | "edit" | "write" => ToolClass::new("file_edit_write"),
        "spawn_agent" | "wait_agent" | "send_input" | "close_agent" => {
            ToolClass::new("subagent_and_skill")
        }
        "view_image" => ToolClass::new("images_and_screenshots"),
        "web_search" | "web_fetch" | "search_web" | "fetch_url" => ToolClass::new("web_research"),
        "read_file" | "search" => ToolClass::new("file_read_search"),
        n if n.starts_with("mcp__") => mcp_category(n)
            .map(ToolClass::owned)
            .unwrap_or_else(|| ToolClass::new("mcp_tools")),
        _ => ToolClass::new("other_tool"),
    }
}

/// Parse RFC3339, SQLite datetime, or numeric epoch (seconds or ms) into UTC epoch ms.
pub fn parse_timestamp_ms(val: Option<&serde_json::Value>) -> i64 {
    let Some(v) = val else { return 0 };
    match v {
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if i > 10_000_000_000 { i } else { i * 1000 }
            } else if let Some(f) = n.as_f64() {
                if f > 10_000_000_000.0 {
                    f as i64
                } else {
                    (f * 1000.0) as i64
                }
            } else {
                0
            }
        }
        serde_json::Value::String(s) => parse_timestamp_str(s),
        _ => 0,
    }
}

/// Parse a timestamp string (RFC3339 or `YYYY-MM-DD HH:MM:SS`) into UTC epoch ms.
pub fn parse_timestamp_str(s: &str) -> i64 {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return dt.timestamp_millis();
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return ndt.and_utc().timestamp_millis();
        }
    }
    if let Ok(num) = trimmed.parse::<i64>() {
        return if num > 10_000_000_000 {
            num
        } else {
            num * 1000
        };
    }
    0
}

/// Merge timestamps into active duration milliseconds using `gap_ms` bridge (default 15m).
pub fn active_duration_ms(timestamps: &mut [i64], gap_ms: i64) -> u64 {
    let mut valid: Vec<i64> = timestamps.iter().copied().filter(|t| *t > 0).collect();
    if valid.len() < 2 {
        return 0;
    }
    valid.sort_unstable();
    let mut total = 0i64;
    let mut prev = valid[0];
    for ts in valid.into_iter().skip(1) {
        let delta = ts - prev;
        if delta > 0 && delta <= gap_ms {
            total += delta;
        }
        prev = ts;
    }
    total.max(0) as u64
}

/// Normalize a raw model identifier from agent logs, collapsing empty/synthetic markers.
pub fn normalize_model(raw: Option<&str>) -> String {
    match raw.map(str::trim) {
        Some(m) if !m.is_empty() && m != "<synthetic>" => m.to_string(),
        _ => "unknown".to_string(),
    }
}

/// Estimate byte sizes `(output_bytes, image_bytes)` of a JSON tool result payload without storing text.
pub fn measure_payload_bytes(val: &serde_json::Value) -> (u64, u64) {
    match val {
        serde_json::Value::String(s) => {
            if s.starts_with("data:image/") {
                (0, s.len() as u64)
            } else {
                (s.len() as u64, 0)
            }
        }
        serde_json::Value::Array(items) => {
            let mut out = 0u64;
            let mut img = 0u64;
            for item in items {
                if let Some(obj) = item.as_object() {
                    let btype = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if btype == "image" || btype == "input_image" {
                        let data_len = obj
                            .get("source")
                            .and_then(|s| s.get("data"))
                            .and_then(|d| d.as_str())
                            .map(|s| s.len() as u64)
                            .or_else(|| {
                                obj.get("image_url")
                                    .and_then(|u| u.as_str())
                                    .map(|s| s.len() as u64)
                            })
                            .unwrap_or(0);
                        img += data_len;
                        continue;
                    }
                }
                let (o, i) = measure_payload_bytes(item);
                out += o;
                img += i;
            }
            (out, img)
        }
        serde_json::Value::Object(map) => {
            if let Some(btype) = map.get("type").and_then(|v| v.as_str())
                && (btype == "image" || btype == "input_image")
            {
                let data_len = map
                    .get("source")
                    .and_then(|s| s.get("data"))
                    .and_then(|d| d.as_str())
                    .map(|s| s.len() as u64)
                    .or_else(|| {
                        map.get("image_url")
                            .and_then(|u| u.as_str())
                            .map(|s| s.len() as u64)
                    })
                    .unwrap_or(0);
                return (0, data_len);
            }
            let raw_len = serde_json::to_string(val)
                .map(|s| s.len() as u64)
                .unwrap_or(0);
            (raw_len, 0)
        }
        _ => (val.to_string().len() as u64, 0),
    }
}

/// Estimate injected context tokens from payload bytes and image bytes.
pub fn estimate_injected_tokens(output_bytes: u64, image_bytes: u64) -> u64 {
    let text_toks = output_bytes / 4;
    // Base64 PNG/JPEG screenshots typically cost ~1,200–1,600 tokens per 500 KB after resize,
    // capped conservatively per image payload.
    let img_toks = if image_bytes > 0 {
        (image_bytes / 750).clamp(256, 4000)
    } else {
        0
    };
    text_toks.saturating_add(img_toks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_ci_poll_and_log_commands() {
        assert!(classify_bash("gh run watch 123").is_ci_poll);
        assert!(classify_bash("gh pr checks 42").is_ci_poll);
        assert!(classify_bash("gh run view 99").is_ci_poll);
        assert!(classify_bash("gh run view 99 --log-failed").is_ci_log);
        assert!(classify_bash("gh api repos/org-a/repo-a/actions/jobs/1/logs").is_ci_log);
        assert!(!classify_bash("tail -n 200 build.log").is_ci_log);
        assert_eq!(
            classify_bash("tail -n 200 build.log").category,
            "file_read_search"
        );
        assert!(!classify_bash("docker logs app").is_ci_log);
        assert!(classify_bash("sleep 30").is_sleep_wait);
        assert_eq!(
            classify_bash("cargo test --workspace").category,
            "build_and_test"
        );
        assert_eq!(classify_bash("git status -sb").category, "git_and_pr");
    }

    #[test]
    fn classifies_web_research_and_mcp_servers() {
        assert_eq!(
            classify_claude_tool("WebSearch", None).category,
            "web_research"
        );
        assert_eq!(
            classify_claude_tool("WebFetch", None).category,
            "web_research"
        );
        assert_eq!(
            classify_codex_tool("web_search", "").category,
            "web_research"
        );
        assert_eq!(
            classify_codex_tool("fetch_url", "").category,
            "web_research"
        );
        assert_eq!(
            classify_claude_tool("mcp__docs__get_page", None).category,
            "mcp:docs"
        );
        assert_eq!(
            classify_codex_tool("mcp__mail__send", "").category,
            "mcp:mail"
        );
    }

    #[test]
    fn extracts_program_names_and_drops_arguments_and_secrets() {
        assert_eq!(
            extract_program("pandoc draft.md -o out.pdf").as_deref(),
            Some("pandoc")
        );
        assert_eq!(
            extract_program("/usr/local/bin/typst compile secret.typ").as_deref(),
            Some("typst")
        );
        assert_eq!(
            extract_program("TOKEN=abc123 env sudo -u root git commit -m 'secret message'")
                .as_deref(),
            Some("git commit")
        );
        assert_eq!(
            extract_program("timeout 30 gh run watch 999999").as_deref(),
            Some("gh run watch")
        );
        assert_eq!(
            extract_program("docker compose up -d").as_deref(),
            Some("docker compose up")
        );
        assert_eq!(
            extract_program("./gradlew :app:testDebug").as_deref(),
            Some("gradlew")
        );
        assert_eq!(
            extract_program("cargo test --workspace").as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            extract_program("curl https://example.com/private?token=xyz").as_deref(),
            Some("curl")
        );
        assert_eq!(extract_program("   "), None);
    }

    #[test]
    fn merges_active_duration_with_gap_cap() {
        let mut ts = vec![0, 1000, 60_000, 2_000_000, 2_030_000];
        assert_eq!(active_duration_ms(&mut ts, 900_000), 89_000);
    }
}
