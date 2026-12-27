//! User-editable grouping rules (`rules.toml`), labels, collection skips, and time preferences.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::model::{SessionRecord, mcp_category};
use crate::paths::{config_dir, expand_home, local_home, normalize_home_tilde};

pub const DEFAULT_IDLE_MINUTES: i64 = 15;

/// Complete `rules.toml` configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RulesConfig {
    #[serde(default)]
    pub collect: CollectRules,
    #[serde(default)]
    pub time: TimeRules,
    #[serde(default)]
    pub label: Vec<LabelRule>,
    #[serde(default)]
    pub category: Vec<CategoryRule>,
}

/// Collection exclusion rules (the only rules that affect totals, always surfaced in reports).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CollectRules {
    #[serde(default)]
    pub skip_agents: Vec<String>,
    #[serde(default)]
    pub skip_folders: Vec<String>,
}

/// Timezone and active-session idle gap defaults.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TimeRules {
    #[serde(default)]
    pub idle_minutes: Option<i64>,
    /// `"utc"` (default) or `"local"`.
    #[serde(default)]
    pub timezone: Option<String>,
}

impl TimeRules {
    pub fn effective_idle_minutes(&self) -> i64 {
        self.idle_minutes
            .filter(|&m| m > 0)
            .unwrap_or(DEFAULT_IDLE_MINUTES)
    }

    pub fn use_local_tz(&self) -> bool {
        self.timezone
            .as_deref()
            .is_some_and(|tz| tz.trim().eq_ignore_ascii_case("local"))
    }
}

/// User-defined session label matching folders, title substrings, or session IDs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LabelRule {
    pub name: String,
    #[serde(default)]
    pub folders: Vec<String>,
    #[serde(default)]
    pub titles: Vec<String>,
    #[serde(default)]
    pub sessions: Vec<String>,
}

/// User-defined tool-call category rule matching extracted program names or tool globs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CategoryRule {
    pub name: String,
    #[serde(default)]
    pub programs: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub waste: bool,
}

/// Outcome of classifying one tool call through [`RulesEngine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CategoryMatch {
    pub category: String,
    pub rule_name: String,
    pub is_user_rule: bool,
    pub is_waste: bool,
}

/// Human-readable description of one active rule (user or built-in).
#[derive(Debug, Clone, Serialize)]
pub struct RuleDescriptor {
    pub name: String,
    pub category: String,
    pub source: String,
    pub is_user_rule: bool,
    pub is_waste: bool,
    pub programs: Vec<String>,
    pub tools: Vec<String>,
}

struct CompiledCategoryRule {
    category: String,
    rule_name: String,
    is_user_rule: bool,
    is_waste: bool,
    programs: Vec<String>,
    tool_globs: Vec<(String, Regex)>,
    raw_tools: Vec<String>,
}

struct CompiledLabelRule {
    name: String,
    folders: Vec<String>,
    titles: Vec<String>,
    sessions: Vec<String>,
}

/// Compiled rule evaluator shared across CLI, analytics, and web API.
pub struct RulesEngine {
    config: RulesConfig,
    skip_agents: Vec<String>,
    skip_folders: Vec<String>,
    user_categories: Vec<CompiledCategoryRule>,
    builtin_categories: Vec<CompiledCategoryRule>,
    labels: Vec<CompiledLabelRule>,
    local_home: String,
}

impl Default for RulesEngine {
    fn default() -> Self {
        Self::new(RulesConfig::default())
    }
}

impl RulesEngine {
    pub fn new(config: RulesConfig) -> Self {
        Self::with_home(config, local_home())
    }

    pub fn with_home(config: RulesConfig, home: String) -> Self {
        let skip_agents = config
            .collect
            .skip_agents
            .iter()
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty())
            .collect();
        let skip_folders = config
            .collect
            .skip_folders
            .iter()
            .map(|p| norm_folder(p, &home))
            .filter(|p| !p.is_empty())
            .collect();

        let user_categories = config
            .category
            .iter()
            .filter(|r| !r.name.trim().is_empty())
            .map(|r| compile_category_rule(r, true))
            .collect();

        let builtin_categories = builtin_category_rules()
            .into_iter()
            .map(|r| compile_category_rule(&r, false))
            .collect();

        let labels = config
            .label
            .iter()
            .filter(|l| !l.name.trim().is_empty())
            .map(|l| CompiledLabelRule {
                name: l.name.trim().to_string(),
                folders: l
                    .folders
                    .iter()
                    .map(|p| norm_folder(p, &home))
                    .filter(|p| !p.is_empty())
                    .collect(),
                titles: l
                    .titles
                    .iter()
                    .map(|t| t.trim().to_ascii_lowercase())
                    .filter(|t| !t.is_empty())
                    .collect(),
                sessions: l
                    .sessions
                    .iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
            })
            .collect();

        Self {
            config,
            skip_agents,
            skip_folders,
            user_categories,
            builtin_categories,
            labels,
            local_home: home,
        }
    }

    /// Return a compiled engine from the default `rules.toml` location, or built-in defaults.
    pub fn load_default() -> Self {
        let cfg = RulesConfig::load_default()
            .map(|(_, c)| c)
            .unwrap_or_default();
        Self::new(cfg)
    }

    pub fn config(&self) -> &RulesConfig {
        &self.config
    }

    pub fn idle_minutes(&self) -> i64 {
        self.config.time.effective_idle_minutes()
    }

    pub fn use_local_tz(&self) -> bool {
        self.config.time.use_local_tz()
    }

    pub fn has_labels(&self) -> bool {
        !self.labels.is_empty()
    }

    pub fn skip_agents(&self) -> &[String] {
        &self.skip_agents
    }

    pub fn skip_folders(&self) -> &[String] {
        &self.skip_folders
    }

    /// Human-readable notice when `[collect]` skips any agents or folders.
    pub fn skipped_notice(&self) -> Option<String> {
        let mut parts = Vec::new();
        if !self.skip_agents.is_empty() {
            parts.push(format!("harnesses: {}", self.skip_agents.join(", ")));
        }
        if !self.skip_folders.is_empty() {
            let n = self.skip_folders.len();
            parts.push(format!("{n} folder{}", if n == 1 { "" } else { "s" }));
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("Skipped by rules.toml ({})", parts.join("; ")))
        }
    }

    pub fn should_skip_agent(&self, agent_id: &str) -> bool {
        let norm = agent_id.trim().to_ascii_lowercase();
        self.skip_agents.iter().any(|s| s == &norm)
    }

    pub fn should_skip_folder(&self, cwd: Option<&str>) -> bool {
        if self.skip_folders.is_empty() {
            return false;
        }
        let Some(raw) = cwd else { return false };
        let norm = norm_folder(raw, &self.local_home);
        self.skip_folders.iter().any(|p| folder_matches(&norm, p))
    }

    /// Classify a tool call using user rules first, then stored/built-in rules.
    ///
    /// User rules always win. Otherwise, specific parser categories (such as `ci_log_reading`,
    /// `ci_polling`, or `images_and_screenshots`) are preserved so stripping CLI flags never
    /// downgrades a log read into a poll. Generic categories (`other_shell`, `other_tool`, or
    /// empty) fall through to built-in rules, and `mcp_tools` expands to `mcp:<server>`.
    pub fn classify_call(
        &self,
        tool_name: &str,
        program: Option<&str>,
        stored_category: &str,
        stored_is_waste: bool,
    ) -> CategoryMatch {
        let norm_prog = program
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty());

        for rule in &self.user_categories {
            if rule_matches(rule, tool_name, norm_prog.as_deref()) {
                return CategoryMatch {
                    category: rule.category.clone(),
                    rule_name: rule.rule_name.clone(),
                    is_user_rule: true,
                    is_waste: rule.is_waste,
                };
            }
        }

        if stored_category == "mcp_tools" {
            let eff_cat = mcp_category(tool_name).unwrap_or_else(|| "mcp_tools".to_string());
            let rule_name = if eff_cat.starts_with("mcp:") {
                "builtin:mcp".to_string()
            } else {
                "builtin:mcp_tools".to_string()
            };
            return CategoryMatch {
                category: eff_cat,
                rule_name,
                is_user_rule: false,
                is_waste: stored_is_waste,
            };
        }

        let is_specific_stored =
            !stored_category.is_empty() && !matches!(stored_category, "other_shell" | "other_tool");
        if is_specific_stored {
            let is_waste = stored_is_waste
                || matches!(
                    stored_category,
                    "ci_polling" | "ci_log_reading" | "sleep_wait"
                );
            return CategoryMatch {
                category: stored_category.to_string(),
                rule_name: format!("builtin:{stored_category}"),
                is_user_rule: false,
                is_waste,
            };
        }

        for rule in &self.builtin_categories {
            if rule_matches(rule, tool_name, norm_prog.as_deref()) {
                return CategoryMatch {
                    category: rule.category.clone(),
                    rule_name: rule.rule_name.clone(),
                    is_user_rule: false,
                    is_waste: rule.is_waste,
                };
            }
        }

        let eff_cat = if stored_category.is_empty() {
            "other_tool".to_string()
        } else {
            stored_category.to_string()
        };
        let is_waste = stored_is_waste
            || matches!(
                eff_cat.as_str(),
                "ci_polling" | "ci_log_reading" | "sleep_wait"
            );
        CategoryMatch {
            category: eff_cat.clone(),
            rule_name: format!("builtin:{eff_cat}"),
            is_user_rule: false,
            is_waste,
        }
    }

    /// Return all user-defined labels matching `session` (may be multiple or empty).
    pub fn match_session_labels(&self, session: &SessionRecord) -> Vec<String> {
        if self.labels.is_empty() {
            return Vec::new();
        }
        let cwd_norm = session
            .cwd_primary
            .as_deref()
            .map(|c| norm_folder(c, &self.local_home));
        let title_low = session
            .title_redacted
            .as_deref()
            .map(str::to_ascii_lowercase);
        let mut matched = Vec::new();
        for rule in &self.labels {
            let folder_hit = cwd_norm
                .as_deref()
                .is_some_and(|c| rule.folders.iter().any(|p| folder_matches(c, p)));
            let title_hit = title_low
                .as_deref()
                .is_some_and(|t| rule.titles.iter().any(|sub| t.contains(sub)));
            let sess_hit = rule.sessions.iter().any(|pat| {
                session.session_key == *pat
                    || session.session_key.starts_with(pat)
                    || session.native_id == *pat
                    || session.native_id.starts_with(pat)
            });
            if folder_hit || title_hit || sess_hit {
                matched.push(rule.name.clone());
            }
        }
        matched
    }

    /// List all active rules (user rules first, then built-in defaults).
    pub fn describe_rules(&self) -> Vec<RuleDescriptor> {
        let mut out =
            Vec::with_capacity(self.user_categories.len() + self.builtin_categories.len());
        for r in self
            .user_categories
            .iter()
            .chain(self.builtin_categories.iter())
        {
            out.push(RuleDescriptor {
                name: r.rule_name.clone(),
                category: r.category.clone(),
                source: if r.is_user_rule {
                    "user".to_string()
                } else {
                    "builtin".to_string()
                },
                is_user_rule: r.is_user_rule,
                is_waste: r.is_waste,
                programs: r.programs.clone(),
                tools: r.raw_tools.clone(),
            });
        }
        out
    }

    /// Validate rules configuration, returning human-readable warnings/errors.
    pub fn validate(&self) -> Vec<String> {
        let mut issues = self.config.validate();
        for i in 0..self.user_categories.len() {
            let a = &self.user_categories[i];
            for b in self.user_categories.iter().skip(i + 1) {
                for p in &b.programs {
                    if a.programs.iter().any(|ap| program_matches(p, ap)) {
                        issues.push(format!(
                            "shadowed program '{p}' in category '{}' (matched earlier by '{}')",
                            b.category, a.category
                        ));
                    }
                }
                for t in &b.raw_tools {
                    if a.tool_globs.iter().any(|(_, re)| re.is_match(t)) {
                        issues.push(format!(
                            "shadowed tool '{t}' in category '{}' (matched earlier by '{}')",
                            b.category, a.category
                        ));
                    }
                }
            }
        }
        issues
    }
}

impl RulesConfig {
    pub fn default_path() -> PathBuf {
        config_dir().join("rules.toml")
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read rules file {}", path.display()))?;
        toml::from_str(&raw)
            .with_context(|| format!("failed to parse rules file {}", path.display()))
    }

    pub fn load_default() -> Option<(PathBuf, Self)> {
        let path = Self::default_path();
        if !path.is_file() {
            return None;
        }
        match Self::load(&path) {
            Ok(cfg) => Some((path, cfg)),
            Err(err) => {
                eprintln!("warning: skipping invalid rules file: {err:#}");
                None
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        crate::paths::ensure_parent_dir(path)?;
        let content = toml::to_string_pretty(self).context("failed to serialize rules.toml")?;
        fs::write(path, content)
            .with_context(|| format!("failed to write rules file {}", path.display()))
    }

    pub fn validate(&self) -> Vec<String> {
        let mut issues = Vec::new();
        if let Some(m) = self.time.idle_minutes
            && m <= 0
        {
            issues.push(format!(
                "time.idle_minutes must be positive (got {m}); using default {DEFAULT_IDLE_MINUTES}"
            ));
        }
        if let Some(ref tz) = self.time.timezone {
            let low = tz.trim().to_ascii_lowercase();
            if low != "utc" && low != "local" {
                issues.push(format!(
                    "time.timezone must be 'utc' or 'local' (got '{tz}')"
                ));
            }
        }
        for (idx, rule) in self.category.iter().enumerate() {
            if rule.name.trim().is_empty() {
                issues.push(format!("category[{idx}] has an empty name"));
            }
            if rule.programs.is_empty() && rule.tools.is_empty() {
                issues.push(format!(
                    "category '{}' has neither programs nor tools",
                    rule.name
                ));
            }
        }
        for (idx, label) in self.label.iter().enumerate() {
            if label.name.trim().is_empty() {
                issues.push(format!("label[{idx}] has an empty name"));
            }
            if label.folders.is_empty() && label.titles.is_empty() && label.sessions.is_empty() {
                issues.push(format!(
                    "label '{}' has no folders, titles, or sessions",
                    label.name
                ));
            }
        }
        issues
    }
}

/// Built-in category rules checked after user `[[category]]` rules.
pub fn builtin_category_rules() -> Vec<CategoryRule> {
    vec![
        CategoryRule {
            name: "ci_polling".into(),
            programs: vec![
                "gh run watch".into(),
                "gh run list".into(),
                "gh pr checks".into(),
                "gh event listen".into(),
                "gh run view".into(),
            ],
            tools: vec!["manage_task".into()],
            waste: true,
        },
        CategoryRule {
            name: "ci_log_reading".into(),
            programs: vec!["gh run view --log".into()],
            tools: vec![],
            waste: true,
        },
        CategoryRule {
            name: "sleep_wait".into(),
            programs: vec!["sleep".into()],
            tools: vec![],
            waste: true,
        },
        CategoryRule {
            name: "build_and_test".into(),
            programs: vec![
                "xcodebuild".into(),
                "gradle".into(),
                "gradlew".into(),
                "cargo build".into(),
                "cargo test".into(),
                "cargo check".into(),
                "cargo clippy".into(),
                "cargo nextest".into(),
                "pnpm build".into(),
                "pnpm test".into(),
                "pnpm lint".into(),
                "pnpm typecheck".into(),
                "pnpm check".into(),
                "pnpm verify".into(),
                "npm build".into(),
                "npm test".into(),
                "npm lint".into(),
                "npm typecheck".into(),
                "npm check".into(),
                "npm verify".into(),
                "yarn build".into(),
                "yarn test".into(),
                "yarn lint".into(),
                "yarn typecheck".into(),
                "bun test".into(),
                "bun build".into(),
                "vitest".into(),
                "jest".into(),
                "pytest".into(),
                "go test".into(),
                "swift build".into(),
                "swift test".into(),
                "turbo".into(),
                "tsc".into(),
                "eslint".into(),
                "biome".into(),
                "docker build".into(),
                "docker compose build".into(),
            ],
            tools: vec![],
            waste: false,
        },
        CategoryRule {
            name: "git_and_pr".into(),
            programs: vec!["git".into(), "gh pr".into(), "gh issue".into()],
            tools: vec![],
            waste: false,
        },
        CategoryRule {
            name: "file_read_search".into(),
            programs: vec![
                "cat".into(),
                "head".into(),
                "tail".into(),
                "sed".into(),
                "awk".into(),
                "rg".into(),
                "grep".into(),
                "find".into(),
                "ls".into(),
                "wc".into(),
                "stat".into(),
                "file".into(),
                "tree".into(),
                "nl".into(),
                "bat".into(),
            ],
            tools: vec![
                "Read".into(),
                "Glob".into(),
                "Grep".into(),
                "LS".into(),
                "read_file".into(),
                "search".into(),
            ],
            waste: false,
        },
        CategoryRule {
            name: "file_edit_write".into(),
            programs: vec![],
            tools: vec![
                "Edit".into(),
                "MultiEdit".into(),
                "Write".into(),
                "NotebookEdit".into(),
                "apply_patch".into(),
                "edit".into(),
                "write".into(),
            ],
            waste: false,
        },
        CategoryRule {
            name: "web_research".into(),
            programs: vec![],
            tools: vec![
                "WebFetch".into(),
                "WebSearch".into(),
                "web_search".into(),
                "web_fetch".into(),
                "search_web".into(),
                "fetch_url".into(),
            ],
            waste: false,
        },
        CategoryRule {
            name: "subagent_and_skill".into(),
            programs: vec![],
            tools: vec![
                "Task".into(),
                "Agent".into(),
                "Skill".into(),
                "TaskOutput".into(),
                "TaskStop".into(),
                "spawn_agent".into(),
                "wait_agent".into(),
                "send_input".into(),
                "close_agent".into(),
            ],
            waste: false,
        },
        CategoryRule {
            name: "images_and_screenshots".into(),
            programs: vec![],
            tools: vec!["view_image".into()],
            waste: false,
        },
    ]
}

fn compile_category_rule(rule: &CategoryRule, is_user_rule: bool) -> CompiledCategoryRule {
    let category = rule.name.trim().to_string();
    let rule_name = if is_user_rule {
        format!("user:{category}")
    } else {
        format!("builtin:{category}")
    };
    let programs = rule
        .programs
        .iter()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    let raw_tools: Vec<String> = rule
        .tools
        .iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let tool_globs = raw_tools
        .iter()
        .map(|pat| (pat.clone(), compile_glob(pat)))
        .collect();
    CompiledCategoryRule {
        category,
        rule_name,
        is_user_rule,
        is_waste: rule.waste,
        programs,
        tool_globs,
        raw_tools,
    }
}

fn compile_glob(pattern: &str) -> Regex {
    let mut re = String::from("(?i)^");
    for ch in pattern.chars() {
        match ch {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
    }
    re.push('$');
    Regex::new(&re).unwrap_or_else(|_| Regex::new("$^").expect("valid fallback"))
}

fn rule_matches(rule: &CompiledCategoryRule, tool_name: &str, program: Option<&str>) -> bool {
    if let Some(p) = program
        && rule.programs.iter().any(|pat| program_matches(p, pat))
    {
        return true;
    }
    rule.tool_globs.iter().any(|(_, re)| re.is_match(tool_name))
}

fn program_matches(program: &str, pattern: &str) -> bool {
    if program == pattern {
        return true;
    }
    program
        .strip_prefix(pattern)
        .is_some_and(|rest| rest.starts_with(' '))
}

fn norm_folder(raw: &str, home: &str) -> String {
    let expanded = expand_home(raw.trim(), Some(home));
    let tilde = normalize_home_tilde(&expanded, Some(home));
    tilde.trim_end_matches('/').to_ascii_lowercase()
}

fn folder_matches(candidate: &str, prefix: &str) -> bool {
    if candidate == prefix {
        return true;
    }
    candidate
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_session(key: &str, cwd: &str, title: &str) -> SessionRecord {
        SessionRecord {
            session_key: key.into(),
            device_id: "dev-a".into(),
            source: "claude".into(),
            native_id: "abc12345".into(),
            parent_session_key: None,
            title_redacted: Some(title.into()),
            cwd_primary: Some(cwd.into()),
            org: None,
            project: None,
            repo: None,
            started_at_ms: 1000,
            ended_at_ms: 2000,
            duration_active_ms: 1000,
            total_cost_usd: 1.0,
            is_local_model: false,
            raw_extra_json: None,
            work_mode: None,
            user_prompts: 1,
        }
    }

    #[test]
    fn user_rules_override_builtins_and_preserve_stored_fallback() {
        let cfg: RulesConfig = toml::from_str(
            r#"
            [time]
            idle_minutes = 30
            timezone = "local"

            [[category]]
            name = "Drafting"
            programs = ["pandoc", "typst"]
            tools = ["mcp__docs__*"]

            [[category]]
            name = "Waiting"
            programs = ["sleep"]
            waste = true
            "#,
        )
        .unwrap();
        let engine = RulesEngine::with_home(cfg, "/home/user".into());
        assert_eq!(engine.idle_minutes(), 30);
        assert!(engine.use_local_tz());

        let m1 = engine.classify_call("Bash", Some("pandoc"), "other_shell", false);
        assert_eq!(m1.category, "Drafting");
        assert!(m1.is_user_rule);
        assert!(!m1.is_waste);

        let m2 = engine.classify_call("mcp__docs__write", None, "mcp_tools", false);
        assert_eq!(m2.category, "Drafting");
        assert!(m2.is_user_rule);

        let m3 = engine.classify_call("Bash", Some("sleep"), "sleep_wait", true);
        assert_eq!(m3.category, "Waiting");
        assert!(m3.is_waste);

        // No program stored -> falls back to stored category with mcp expansion.
        let m4 = engine.classify_call("mcp__mail__send", None, "mcp_tools", false);
        assert_eq!(m4.category, "mcp:mail");
        assert!(!m4.is_user_rule);

        let m5 = engine.classify_call("Bash", Some("git commit"), "other_shell", false);
        assert_eq!(m5.category, "git_and_pr");
        assert!(!m5.is_user_rule);

        // Specific stored classification is preserved when no user rule matches.
        let m6 = engine.classify_call("Bash", Some("gh run view"), "ci_log_reading", true);
        assert_eq!(m6.category, "ci_log_reading");
        assert!(!m6.is_user_rule);
        assert!(m6.is_waste);
    }

    #[test]
    fn user_rule_overrides_specific_stored_category() {
        let cfg: RulesConfig = toml::from_str(
            r#"
            [[category]]
            name = "Custom CI"
            programs = ["gh run view"]
            waste = false
            "#,
        )
        .unwrap();
        let engine = RulesEngine::new(cfg);
        let m = engine.classify_call("Bash", Some("gh run view"), "ci_log_reading", true);
        assert_eq!(m.category, "Custom CI");
        assert!(m.is_user_rule);
        assert!(!m.is_waste);
    }

    #[test]
    fn matches_multiple_labels_and_skip_rules() {
        let cfg: RulesConfig = toml::from_str(
            r#"
            [collect]
            skip_agents = ["lmstudio"]
            skip_folders = ["~/Private"]

            [[label]]
            name = "Grant application"
            folders = ["~/Grants"]

            [[label]]
            name = "Moving house"
            titles = ["moving"]

            [[label]]
            name = "Short id"
            sessions = ["abc1"]
            "#,
        )
        .unwrap();
        let engine = RulesEngine::with_home(cfg, "/home/user".into());
        assert!(engine.should_skip_agent("LMStudio"));
        assert!(!engine.should_skip_agent("claude"));
        assert!(engine.should_skip_folder(Some("/home/user/Private/notes")));
        assert!(!engine.should_skip_folder(Some("/home/user/Private2")));
        assert!(engine.skipped_notice().is_some());

        let sess = sample_session("dev-a:claude:abc12345", "~/Grants/2026", "Moving checklist");
        let labels = engine.match_session_labels(&sess);
        assert_eq!(
            labels,
            vec!["Grant application", "Moving house", "Short id"]
        );
    }

    #[test]
    fn validate_reports_empty_and_shadowed_rules() {
        let cfg: RulesConfig = toml::from_str(
            r#"
            [time]
            idle_minutes = 0
            timezone = "mars"

            [[category]]
            name = "First"
            programs = ["git"]

            [[category]]
            name = "Second"
            programs = ["git commit"]
            "#,
        )
        .unwrap();
        let engine = RulesEngine::new(cfg);
        let issues = engine.validate();
        assert!(issues.iter().any(|i| i.contains("idle_minutes")));
        assert!(issues.iter().any(|i| i.contains("timezone")));
        assert!(
            issues
                .iter()
                .any(|i| i.contains("shadowed program 'git commit'"))
        );
    }
}
