//! Longest-prefix org/product/repo attribution, non-coding project matching, umbrella splits, and dedup.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

use anyhow::Result;
pub use burnlog_core::config::{ProjectEntry, ProjectKind};
use burnlog_core::{ProjectsManifest, SessionRecord, TurnRecord, local_home, normalize_home_tilde};
use regex::Regex;

pub const UNMAPPED: &str = "unmapped";

static REMOTE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[:/]([^/:]+/[^/]+?)(?:\.git)?$").expect("valid REMOTE_RE"));
static WORKTREE_TS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-\d{6,}$").expect("valid WORKTREE_TS_RE"));

/// Canonical `(org, product, repo)` attribution target.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Attribution {
    pub org: String,
    pub product: String,
    pub repo: String,
}

impl Attribution {
    pub fn unmapped() -> Self {
        Self {
            org: UNMAPPED.to_string(),
            product: UNMAPPED.to_string(),
            repo: UNMAPPED.to_string(),
        }
    }

    pub fn is_unmapped(&self) -> bool {
        self.org == UNMAPPED
    }

    pub fn level_key(&self, level: &str) -> String {
        match level {
            "org" => self.org.clone(),
            "product" | "project" => format!("{}/{}", self.org, self.product),
            _ => format!("{}/{}/{}", self.org, self.product, self.repo),
        }
    }
}

/// Fast compiled matcher derived from `ProjectsManifest` and optional `[[projects]]` metadata.
pub struct ManifestResolver {
    manifest: ProjectsManifest,
    paths: Vec<(String, Attribution)>,
    remotes: HashMap<String, Attribution>,
    names: Vec<(String, Attribution)>,
    umbrellas: Vec<(String, String, Option<String>, Option<String>)>,
    worktree_roots: Vec<String>,
    path_rules: Vec<(String, Attribution)>,
    project_kinds: HashMap<Attribution, ProjectKind>,
    mcp_rules: Vec<(String, Attribution)>,
    file_rules: Vec<(String, Attribution)>,
    title_rules: Vec<(String, Attribution)>,
    discovered_remotes: Vec<(String, String)>,
    local_home: String,
}

impl ManifestResolver {
    pub fn new(manifest: ProjectsManifest) -> Self {
        Self::with_home(manifest, local_home())
    }

    pub fn with_home(manifest: ProjectsManifest, home: String) -> Self {
        let projects: Vec<ProjectEntry> = manifest
            .repos
            .iter()
            .cloned()
            .map(ProjectEntry::from)
            .collect();
        Self::with_home_and_projects(manifest, home, &projects)
    }

    pub fn with_projects(manifest: ProjectsManifest, projects: &[ProjectEntry]) -> Self {
        Self::with_home_and_projects(manifest, local_home(), projects)
    }

    pub fn with_home_and_projects(
        manifest: ProjectsManifest,
        home: String,
        projects: &[ProjectEntry],
    ) -> Self {
        let mut paths = Vec::new();
        let mut remotes = HashMap::new();
        let mut names_map: BTreeMap<String, Attribution> = BTreeMap::new();
        let mut project_kinds: HashMap<Attribution, ProjectKind> = HashMap::new();
        let mut mcp_rules = Vec::new();
        let mut file_rules = Vec::new();
        let mut title_rules = Vec::new();
        let mut seen_targets: HashSet<Attribution> = HashSet::new();

        // Index manifest repos first so legacy entries always match even if omitted from `projects`.
        for r in &manifest.repos {
            let target = Attribution {
                org: r.org.clone(),
                product: r.product.clone(),
                repo: r.repo.clone(),
            };
            seen_targets.insert(target.clone());
            project_kinds
                .entry(target.clone())
                .or_insert(ProjectKind::Code);
            index_entry_matchers(
                &target,
                &r.remotes,
                &r.paths,
                &r.names,
                &home,
                &mut remotes,
                &mut paths,
                &mut names_map,
            );
        }

        for proj in projects {
            let target = Attribution {
                org: proj.org.clone(),
                product: proj.product.clone(),
                repo: proj.effective_repo().to_string(),
            };
            // Explicit project entry overrides the default Code kind set for manifest repos.
            project_kinds.insert(target.clone(), proj.kind);
            if seen_targets.insert(target.clone()) {
                index_entry_matchers(
                    &target,
                    &proj.remotes,
                    &proj.paths,
                    &proj.names,
                    &home,
                    &mut remotes,
                    &mut paths,
                    &mut names_map,
                );
            }
            for server in &proj.mcp_servers {
                let norm = server.trim().to_ascii_lowercase();
                if !norm.is_empty() {
                    mcp_rules.push((norm, target.clone()));
                }
            }
            for pat in &proj.file_patterns {
                let norm = pat.replace('\\', "/").trim().to_ascii_lowercase();
                if !norm.is_empty() {
                    file_rules.push((norm, target.clone()));
                }
            }
            for pat in &proj.title_patterns {
                let norm = pat.trim().to_ascii_lowercase();
                if !norm.is_empty() {
                    title_rules.push((norm, target.clone()));
                }
            }
        }

        paths.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));

        let mut names: Vec<(String, Attribution)> = names_map.into_iter().collect();
        names.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));

        let mut umbrellas: Vec<_> = manifest
            .umbrella
            .paths
            .iter()
            .map(|u| {
                (
                    normalize_path(&u.path, &home),
                    u.org.clone(),
                    u.default_product.clone(),
                    u.default_repo.clone(),
                )
            })
            .collect();
        umbrellas.sort_by_key(|(p, _, _, _)| std::cmp::Reverse(p.len()));

        let mut worktree_roots: Vec<String> = manifest
            .discovery
            .worktree_roots
            .iter()
            .map(|w| normalize_path(w, &home))
            .collect();
        worktree_roots.sort_by_key(|w| std::cmp::Reverse(w.len()));

        let path_rules = manifest
            .path_rules
            .iter()
            .map(|pr| {
                (
                    pr.contains.replace('\\', "/").to_ascii_lowercase(),
                    Attribution {
                        org: pr.org.clone(),
                        product: pr.product.clone(),
                        repo: pr.repo.clone(),
                    },
                )
            })
            .collect();

        Self {
            manifest,
            paths,
            remotes,
            names,
            umbrellas,
            worktree_roots,
            path_rules,
            project_kinds,
            mcp_rules,
            file_rules,
            title_rules,
            discovered_remotes: Vec::new(),
            local_home: home,
        }
    }

    /// Load a manifest file with full `[[projects]]` metadata into a resolver.
    pub fn from_path(path: &Path) -> Result<Self> {
        let (manifest, projects) = ProjectsManifest::load_with_projects(path)?;
        Ok(Self::with_projects(manifest, &projects))
    }

    /// Load the default manifest file with full `[[projects]]` metadata, if present.
    pub fn load_default() -> Option<Self> {
        let (_path, manifest, projects) = ProjectsManifest::load_default_with_projects()?;
        Some(Self::with_projects(manifest, &projects))
    }

    pub fn manifest(&self) -> &ProjectsManifest {
        &self.manifest
    }

    /// Return the configured `ProjectKind` for an attribution target.
    pub fn project_kind(&self, attr: &Attribution) -> ProjectKind {
        if let Some(&kind) = self.project_kinds.get(attr) {
            return kind;
        }
        if attr.is_unmapped() || attr.repo == "unattributed" {
            ProjectKind::General
        } else {
            ProjectKind::Code
        }
    }

    /// Add a git remote discovery mapping normalized repo path -> `owner/repo`.
    pub fn add_discovered_remote(&mut self, path: &str, remote: &str) {
        if let Some(slug) = clean_remote(remote) {
            let norm = normalize_path(path, &self.local_home);
            let idx = self
                .discovered_remotes
                .partition_point(|(p, _)| p.len() >= norm.len());
            self.discovered_remotes.insert(idx, (norm, slug));
        }
    }

    /// Discover `origin` remotes for direct child repos under `discovery.org_dirs`.
    pub fn discover_local_git_remotes(&mut self) {
        let dirs = self.manifest.discovery.org_dirs.clone();
        let start_len = self.discovered_remotes.len();
        for raw_base in dirs {
            let expanded = burnlog_core::expand_home(&raw_base, Some(&self.local_home));
            let Ok(rd) = std::fs::read_dir(&expanded) else {
                continue;
            };
            for entry in rd.flatten() {
                let p = entry.path();
                if !p.is_dir() || !p.join(".git").exists() {
                    continue;
                }
                if let Ok(out) = Command::new("git")
                    .args(["-C", &p.to_string_lossy(), "remote", "get-url", "origin"])
                    .output()
                    && out.status.success()
                {
                    let url = String::from_utf8_lossy(&out.stdout);
                    if let Some(slug) = clean_remote(url.trim()) {
                        let norm = normalize_path(&p.to_string_lossy(), &self.local_home);
                        self.discovered_remotes.push((norm, slug));
                    }
                }
            }
        }
        if self.discovered_remotes.len() > start_len {
            self.discovered_remotes
                .sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        }
    }

    pub fn match_remote(&self, remote: Option<&str>) -> Option<&Attribution> {
        let slug = clean_remote(remote?)?;
        self.remotes.get(&slug)
    }

    pub fn match_mcp_server(&self, server: &str) -> Option<&Attribution> {
        let norm = server.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return None;
        }
        self.mcp_rules
            .iter()
            .find(|(pat, _)| *pat == norm)
            .map(|(_, target)| target)
    }

    pub fn match_file_path(&self, file_path: &str) -> Option<&Attribution> {
        let norm = file_path.replace('\\', "/").trim().to_ascii_lowercase();
        if norm.is_empty() {
            return None;
        }
        self.file_rules
            .iter()
            .find(|(pat, _)| matches_pattern(&norm, pat))
            .map(|(_, target)| target)
    }

    pub fn match_title(&self, title: Option<&str>) -> Option<&Attribution> {
        let norm = title?.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return None;
        }
        self.title_rules
            .iter()
            .find(|(pat, _)| matches_pattern(&norm, pat))
            .map(|(_, target)| target)
    }

    pub fn match_umbrella(&self, path: &str) -> Option<(&str, Option<&str>, Option<&str>)> {
        let low = normalize_path(path, &self.local_home);
        self.match_umbrella_normalized(&low)
    }

    fn match_umbrella_normalized(&self, low: &str) -> Option<(&str, Option<&str>, Option<&str>)> {
        for (upath, uorg, dprod, drepo) in &self.umbrellas {
            if low == upath.as_str() {
                return Some((uorg.as_str(), dprod.as_deref(), drepo.as_deref()));
            }
        }
        None
    }

    /// Resolve a workspace path (longest prefix -> remote -> worktree name -> path rule).
    pub fn resolve_path(&self, path: Option<&str>) -> Option<Attribution> {
        let raw = path?.trim();
        if raw.is_empty() {
            return None;
        }
        let low = normalize_path(raw, &self.local_home);
        if self.match_umbrella_normalized(&low).is_some() {
            return None;
        }
        for (rpath, slug) in &self.discovered_remotes {
            if path_matches_prefix(&low, rpath)
                && let Some(hit) = self.remotes.get(slug)
            {
                return Some(hit.clone());
            }
        }
        for (prefix, target) in &self.paths {
            if path_matches_prefix(&low, prefix)
                || (prefix.ends_with('-') && low.starts_with(prefix.as_str()))
            {
                return Some(target.clone());
            }
        }
        if let Some(wt_name) = self.strip_worktree_repo_name(&low) {
            for (k, target) in &self.names {
                if name_matches_prefix(&wt_name, k) {
                    return Some(target.clone());
                }
            }
        }
        for (needle, target) in &self.path_rules {
            if low.contains(needle.as_str()) {
                return Some(target.clone());
            }
        }
        for (pat, target) in &self.file_rules {
            if matches_pattern(&low, pat) {
                return Some(target.clone());
            }
        }
        None
    }

    fn strip_worktree_repo_name(&self, low_path: &str) -> Option<String> {
        for wt_root in &self.worktree_roots {
            if let Some(rest) = low_path
                .strip_prefix(wt_root.as_str())
                .and_then(|r| r.strip_prefix('/'))
            {
                let mut parts = rest.split('/');
                let first = parts.next()?;
                if wt_root.ends_with("/.codex/worktrees")
                    && let Some(second) = parts.next()
                {
                    return Some(second.to_string());
                }
                return Some(WORKTREE_TS_RE.replace(first, "").to_string());
            }
        }
        None
    }

    /// Resolve a session's primary attribution and project kind.
    pub fn resolve_session_kind(
        &self,
        session: &SessionRecord,
        by_key: &HashMap<String, &SessionRecord>,
    ) -> (Attribution, ProjectKind) {
        let attr = self.resolve_session(session, by_key);
        let kind = self.project_kind(&attr);
        (attr, kind)
    }

    /// Resolve a session's primary attribution, checking remote, cwd, parent, mcp/file, and title rules.
    pub fn resolve_session(
        &self,
        session: &SessionRecord,
        by_key: &HashMap<String, &SessionRecord>,
    ) -> Attribution {
        let mut seen = HashSet::new();
        self.resolve_session_inner(session, by_key, &mut seen)
    }

    fn resolve_session_inner(
        &self,
        session: &SessionRecord,
        by_key: &HashMap<String, &SessionRecord>,
        seen: &mut HashSet<String>,
    ) -> Attribution {
        if !seen.insert(session.session_key.clone()) {
            return Attribution::unmapped();
        }
        let extra_val = session
            .raw_extra_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
        // Check embedded git_url / repository hints from Codex and Copilot metadata.
        if let Some(val) = extra_val.as_ref() {
            for k in ["git_url", "repository"] {
                if let Some(hit) = self.match_remote(val.get(k).and_then(|v| v.as_str())) {
                    return hit.clone();
                }
            }
            if let Some(uris) = val.get("workspace_uris").and_then(|v| v.as_array()) {
                for u in uris {
                    if let Some(hit) = self.resolve_path(u.as_str()) {
                        return hit;
                    }
                }
            }
        }
        if let Some(cwd) = session.cwd_primary.as_deref() {
            if let Some(hit) = self.resolve_path(Some(cwd)) {
                return hit;
            }
            if let Some((uorg, dprod, drepo)) = self.match_umbrella(cwd) {
                if let Some(pid) = session.parent_session_key.as_deref()
                    && let Some(parent) = by_key.get(pid)
                {
                    let phit = self.resolve_session_inner(parent, by_key, seen);
                    if !phit.is_unmapped() {
                        return phit;
                    }
                }
                if let (Some(dp), Some(dr)) = (dprod, drepo) {
                    return Attribution {
                        org: uorg.to_string(),
                        product: dp.to_string(),
                        repo: dr.to_string(),
                    };
                }
                if uorg != "cross-org" {
                    return Attribution {
                        org: uorg.to_string(),
                        product: "unattributed".to_string(),
                        repo: "unattributed".to_string(),
                    };
                }
            }
        }
        if let Some(pid) = session.parent_session_key.as_deref()
            && let Some(parent) = by_key.get(pid)
        {
            let phit = self.resolve_session_inner(parent, by_key, seen);
            if !phit.is_unmapped() {
                return phit;
            }
        }
        // Fallback to non-coding MCP server, file pattern, and title rules.
        if let Some(val) = extra_val.as_ref() {
            if let Some(servers) = val.get("mcp_servers").and_then(|v| v.as_array()) {
                for s in servers {
                    if let Some(name) = s.as_str()
                        && let Some(hit) = self.match_mcp_server(name)
                    {
                        return hit.clone();
                    }
                }
            }
            for key in ["file_paths", "files"] {
                if let Some(files) = val.get(key).and_then(|v| v.as_array()) {
                    for f in files {
                        if let Some(path) = f.as_str()
                            && let Some(hit) = self.match_file_path(path)
                        {
                            return hit.clone();
                        }
                    }
                }
            }
        }
        if let Some(hit) = self.match_title(session.title_redacted.as_deref()) {
            return hit.clone();
        }
        Attribution::unmapped()
    }

    /// Attribute a single turn using its own `cwd` first, falling back to its parent session.
    pub fn resolve_turn(&self, turn: &TurnRecord, session_fallback: &Attribution) -> Attribution {
        if let Some(cwd) = turn.cwd.as_deref()
            && let Some(hit) = self.resolve_path(Some(cwd))
        {
            return hit;
        }
        session_fallback.clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn index_entry_matchers(
    target: &Attribution,
    entry_remotes: &[String],
    entry_paths: &[String],
    entry_names: &[String],
    home: &str,
    remotes: &mut HashMap<String, Attribution>,
    paths: &mut Vec<(String, Attribution)>,
    names_map: &mut BTreeMap<String, Attribution>,
) {
    for rem in entry_remotes {
        remotes.insert(rem.to_ascii_lowercase().trim().to_string(), target.clone());
    }
    for p in entry_paths {
        paths.push((normalize_path(p, home), target.clone()));
    }
    for n in entry_names {
        names_map.insert(n.to_ascii_lowercase().trim().to_string(), target.clone());
    }
}

fn normalize_path(raw: &str, home: &str) -> String {
    let norm = normalize_home_tilde(raw, Some(home)).to_ascii_lowercase();
    if norm != "/" && norm != "~" {
        norm.trim_end_matches('/').to_string()
    } else {
        norm
    }
}

#[inline]
fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    if path == prefix {
        return true;
    }
    if prefix.ends_with('/') {
        return path.starts_with(prefix);
    }
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[inline]
fn name_matches_prefix(name: &str, prefix: &str) -> bool {
    if name == prefix {
        return true;
    }
    name.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('-'))
}

fn matches_pattern(haystack: &str, pattern: &str) -> bool {
    if pattern.contains('*') || pattern.contains('?') {
        glob_match(pattern.as_bytes(), haystack.as_bytes())
    } else {
        haystack.contains(pattern)
    }
}

fn glob_match(pat: &[u8], text: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;
    while ti < text.len() {
        if pi < pat.len() && (pat[pi] == b'?' || pat[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == b'*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

/// Filter by `device` strictly BEFORE cross-device deduplication on `(source, native_id)`.
pub fn dedupe_sessions(
    sessions: Vec<SessionRecord>,
    device_filter: Option<&str>,
) -> (Vec<SessionRecord>, usize) {
    let mut kept: HashMap<(String, String), SessionRecord> = HashMap::new();
    let mut dupes = 0usize;
    for s in sessions {
        if let Some(dev) = device_filter
            && s.device_id != dev
        {
            continue;
        }
        let key = (s.source.clone(), s.native_id.clone());
        match kept.get(&key) {
            None => {
                kept.insert(key, s);
            }
            Some(existing) => {
                dupes += 1;
                let replace = s.total_cost_usd > existing.total_cost_usd
                    || (s.total_cost_usd == existing.total_cost_usd
                        && s.device_id < existing.device_id);
                if replace {
                    kept.insert(key, s);
                }
            }
        }
    }
    (kept.into_values().collect(), dupes)
}

fn clean_remote(remote: &str) -> Option<String> {
    let trimmed = remote.trim().to_ascii_lowercase();
    let no_git = trimmed.strip_suffix(".git").unwrap_or(&trimmed);
    if no_git.contains("://") || no_git.starts_with("git@") {
        REMOTE_RE.captures(no_git).map(|c| c[1].to_string())
    } else if no_git.contains('/') {
        Some(no_git.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::config::{DiscoveryConfig, RepoEntry, UmbrellaConfig, UmbrellaPath};

    fn sample_resolver() -> ManifestResolver {
        let m = ProjectsManifest {
            orgs: BTreeMap::new(),
            repos: vec![
                RepoEntry {
                    org: "org-a".into(),
                    product: "app-one".into(),
                    repo: "app-one".into(),
                    remotes: vec!["org-a/app-one".into()],
                    paths: vec!["~/Projects/org-a/app-one".into()],
                    names: vec!["app-one".into()],
                },
                RepoEntry {
                    org: "org-a".into(),
                    product: "app-two".into(),
                    repo: "app-two".into(),
                    remotes: vec![],
                    paths: vec!["~/Projects/org-a/app-two".into()],
                    names: vec!["app-two".into()],
                },
            ],
            umbrella: UmbrellaConfig {
                paths: vec![UmbrellaPath {
                    path: "~/Projects/org-a".into(),
                    org: "org-a".into(),
                    default_product: None,
                    default_repo: None,
                }],
            },
            discovery: DiscoveryConfig::default(),
            path_rules: vec![],
        };
        ManifestResolver::with_home(m, "/workspace".into())
    }

    #[test]
    fn resolves_paths_remotes_and_umbrella_turn_splits() {
        let r = sample_resolver();
        let a = r
            .resolve_path(Some("/workspace/Projects/org-a/app-one/sub/dir"))
            .unwrap();
        assert_eq!(a.product, "app-one");
        assert!(r.resolve_path(Some("/workspace/Projects/org-a")).is_none());
        assert_eq!(
            r.match_remote(Some("git@github.com:org-a/app-one.git"))
                .unwrap()
                .repo,
            "app-one"
        );
        let fallback = Attribution {
            org: "org-a".into(),
            product: "unattributed".into(),
            repo: "unattributed".into(),
        };
        let t = TurnRecord {
            session_key: "d:claude:s1".into(),
            turn_id: "t1".into(),
            parent_turn_id: None,
            model: "model-a".into(),
            timestamp_ms: 1000,
            cwd: Some("~/Projects/org-a/app-two".into()),
            tokens: Default::default(),
            cost_usd: 1.0,
            is_unpriced: false,
            duration_ms: None,
            is_sidechain: false,
            request_key: None,
        };
        assert_eq!(r.resolve_turn(&t, &fallback).product, "app-two");
    }

    #[test]
    fn filters_device_before_dedup() {
        let make = |dev: &str, cost: f64| SessionRecord {
            session_key: format!("{dev}:claude:s1"),
            device_id: dev.into(),
            source: "claude".into(),
            native_id: "s1".into(),
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: None,
            org: None,
            project: None,
            repo: None,
            started_at_ms: 1000,
            ended_at_ms: 2000,
            duration_active_ms: 0,
            total_cost_usd: cost,
            is_local_model: false,
            raw_extra_json: None,
            work_mode: None,
            user_prompts: 0,
        };
        let (all, dupes) = dedupe_sessions(vec![make("a", 1.0), make("b", 5.0)], None);
        assert_eq!(all.len(), 1);
        assert_eq!(dupes, 1);
        assert_eq!(all[0].device_id, "b");

        let (only_a, d_a) = dedupe_sessions(vec![make("a", 1.0), make("b", 5.0)], Some("a"));
        assert_eq!(only_a.len(), 1);
        assert_eq!(d_a, 0);
        assert_eq!(only_a[0].device_id, "a");
    }

    #[test]
    fn resolves_non_coding_projects_by_title_file_mcp_and_kind() {
        let raw = r#"
[[repos]]
org = "org-a"
product = "app"
repo = "app"
paths = ["~/Projects/org-a/app"]

[[projects]]
org = "org-a"
product = "handbook"
kind = "writing"
paths = ["~/Docs/handbook"]
mcp_servers = ["Docs-MCP"]
file_patterns = ["chapters/*.md", "drafts/"]
title_patterns = ["chapter *", "style guide"]

[[projects]]
org = "org-a"
product = "research"
kind = "research"
title_patterns = ["market brief"]
"#;
        let (manifest, projects) = ProjectsManifest::parse_with_projects(raw).unwrap();
        let r = ManifestResolver::with_home_and_projects(manifest, "/workspace".into(), &projects);
        let by_key = HashMap::new();

        let make_session =
            |id: &str, cwd: Option<&str>, title: Option<&str>, extra: Option<&str>| SessionRecord {
                session_key: format!("d:claude:{id}"),
                device_id: "d".into(),
                source: "claude".into(),
                native_id: id.into(),
                parent_session_key: None,
                title_redacted: title.map(str::to_string),
                cwd_primary: cwd.map(str::to_string),
                org: None,
                project: None,
                repo: None,
                started_at_ms: 1000,
                ended_at_ms: 2000,
                duration_active_ms: 0,
                total_cost_usd: 1.0,
                is_local_model: false,
                raw_extra_json: extra.map(str::to_string),
                work_mode: None,
                user_prompts: 0,
            };

        // Explicit repo cwd still wins over title pattern and keeps Code kind.
        let s_repo = make_session(
            "s-repo",
            Some("/workspace/Projects/org-a/app"),
            Some("Chapter 1 notes"),
            None,
        );
        let (attr, kind) = r.resolve_session_kind(&s_repo, &by_key);
        assert_eq!(attr.product, "app");
        assert_eq!(kind, ProjectKind::Code);

        // Title glob matches writing project when cwd is unmapped.
        let s_title = make_session(
            "s-title",
            Some("/workspace/tmp"),
            Some("Chapter 4 outline"),
            None,
        );
        let (attr, kind) = r.resolve_session_kind(&s_title, &by_key);
        assert_eq!(attr.product, "handbook");
        assert_eq!(attr.repo, "handbook");
        assert_eq!(kind, ProjectKind::Writing);

        // Title substring matches research project.
        let s_res = make_session("s-res", None, Some("Q4 Market Brief draft"), None);
        let (attr, kind) = r.resolve_session_kind(&s_res, &by_key);
        assert_eq!(attr.product, "research");
        assert_eq!(kind, ProjectKind::Research);

        // MCP server hint in raw_extra_json matches case-insensitively.
        let s_mcp = make_session("s-mcp", None, None, Some(r#"{"mcp_servers":["docs-mcp"]}"#));
        let (attr, kind) = r.resolve_session_kind(&s_mcp, &by_key);
        assert_eq!(attr.product, "handbook");
        assert_eq!(kind, ProjectKind::Writing);

        // File pattern matches both glob and substring hints.
        let s_file = make_session(
            "s-file",
            None,
            None,
            Some(r#"{"file_paths":["chapters/intro.md"]}"#),
        );
        assert_eq!(r.resolve_session(&s_file, &by_key).product, "handbook");
        assert_eq!(
            r.resolve_path(Some("/workspace/notes/drafts/sec1.txt"))
                .unwrap()
                .product,
            "handbook"
        );

        // Unmapped session reports General kind.
        let s_none = make_session("s-none", Some("/workspace/random"), Some("hello"), None);
        let (attr, kind) = r.resolve_session_kind(&s_none, &by_key);
        assert!(attr.is_unmapped());
        assert_eq!(kind, ProjectKind::General);
    }

    #[test]
    fn keeps_discovered_remotes_sorted_and_avoids_partial_prefix_false_matches() {
        let mut r = sample_resolver();
        r.add_discovered_remote("/workspace/short", "org-a/app-one");
        r.add_discovered_remote("/workspace/short/nested", "org-a/app-one");
        assert!(r.discovered_remotes[0].0.len() > r.discovered_remotes[1].0.len());
        assert!(
            r.resolve_path(Some("/workspace/short-other/file"))
                .is_none()
        );
        assert_eq!(
            r.resolve_path(Some("/workspace/short/sub/file"))
                .unwrap()
                .repo,
            "app-one"
        );
        assert!(
            r.resolve_path(Some("/workspace/Projects/org-a/app-one-extra"))
                .is_none()
        );
    }
}
