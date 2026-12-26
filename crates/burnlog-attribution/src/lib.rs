//! Longest-prefix org/product/repo attribution, umbrella per-turn splits, and cross-device dedup.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::process::Command;
use std::sync::LazyLock;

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
            "product" => format!("{}/{}", self.org, self.product),
            _ => format!("{}/{}/{}", self.org, self.product, self.repo),
        }
    }
}

/// Fast compiled matcher derived from `ProjectsManifest`.
pub struct ManifestResolver {
    manifest: ProjectsManifest,
    paths: Vec<(String, Attribution)>,
    remotes: HashMap<String, Attribution>,
    names: Vec<(String, Attribution)>,
    umbrellas: Vec<(String, String, Option<String>, Option<String>)>,
    worktree_roots: Vec<String>,
    path_rules: Vec<(String, Attribution)>,
    discovered_remotes: Vec<(String, String)>,
    local_home: String,
}

impl ManifestResolver {
    pub fn new(manifest: ProjectsManifest) -> Self {
        Self::with_home(manifest, local_home())
    }

    pub fn with_home(manifest: ProjectsManifest, home: String) -> Self {
        let mut paths = Vec::new();
        let mut remotes = HashMap::new();
        let mut names_map: BTreeMap<String, Attribution> = BTreeMap::new();

        for r in &manifest.repos {
            let target = Attribution {
                org: r.org.clone(),
                product: r.product.clone(),
                repo: r.repo.clone(),
            };
            for rem in &r.remotes {
                remotes.insert(rem.to_ascii_lowercase().trim().to_string(), target.clone());
            }
            for p in &r.paths {
                let norm = normalize_home_tilde(p, Some(&home)).to_ascii_lowercase();
                let clean = if norm != "/" && norm != "~" {
                    norm.trim_end_matches('/').to_string()
                } else {
                    norm
                };
                paths.push((clean, target.clone()));
            }
            for n in &r.names {
                names_map.insert(n.to_ascii_lowercase().trim().to_string(), target.clone());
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
                let norm = normalize_home_tilde(&u.path, Some(&home)).to_ascii_lowercase();
                let clean = if norm != "/" && norm != "~" {
                    norm.trim_end_matches('/').to_string()
                } else {
                    norm
                };
                (
                    clean,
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
            .map(|w| {
                normalize_home_tilde(w, Some(&home))
                    .to_ascii_lowercase()
                    .trim_end_matches('/')
                    .to_string()
            })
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
            discovered_remotes: Vec::new(),
            local_home: home,
        }
    }

    pub fn manifest(&self) -> &ProjectsManifest {
        &self.manifest
    }

    /// Add git remote discoveries mapping normalized repo path -> `owner/repo`.
    pub fn add_discovered_remote(&mut self, path: &str, remote: &str) {
        let norm = normalize_home_tilde(path, Some(&self.local_home))
            .to_ascii_lowercase()
            .trim_end_matches('/')
            .to_string();
        if let Some(slug) = clean_remote(remote) {
            self.discovered_remotes.push((norm, slug));
            self.discovered_remotes
                .sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        }
    }

    /// Discover `origin` remotes for direct child repos under `discovery.org_dirs`.
    pub fn discover_local_git_remotes(&mut self) {
        let dirs = self.manifest.discovery.org_dirs.clone();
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
                        self.add_discovered_remote(&p.to_string_lossy(), &slug);
                    }
                }
            }
        }
    }

    pub fn match_remote(&self, remote: Option<&str>) -> Option<&Attribution> {
        let slug = clean_remote(remote?)?;
        self.remotes.get(&slug)
    }

    pub fn match_umbrella(&self, path: &str) -> Option<(&str, Option<&str>, Option<&str>)> {
        let norm = normalize_home_tilde(path, Some(&self.local_home)).to_ascii_lowercase();
        let low = if norm != "/" && norm != "~" {
            norm.trim_end_matches('/')
        } else {
            norm.as_str()
        };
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
        let norm = normalize_home_tilde(raw, Some(&self.local_home)).to_ascii_lowercase();
        let low = if norm != "/" && norm != "~" {
            norm.trim_end_matches('/')
        } else {
            norm.as_str()
        };
        if self.match_umbrella(low).is_some() {
            return None;
        }
        for (rpath, slug) in &self.discovered_remotes {
            if (low == rpath.as_str() || low.starts_with(&format!("{rpath}/")))
                && let Some(hit) = self.remotes.get(slug)
            {
                return Some(hit.clone());
            }
        }
        for (prefix, target) in &self.paths {
            if low == prefix.as_str()
                || low.starts_with(&format!("{prefix}/"))
                || (prefix.ends_with('-') && low.starts_with(prefix.as_str()))
            {
                return Some(target.clone());
            }
        }
        if let Some(wt_name) = self.strip_worktree_repo_name(low) {
            for (k, target) in &self.names {
                if wt_name == *k || wt_name.starts_with(&format!("{k}-")) {
                    return Some(target.clone());
                }
            }
        }
        for (needle, target) in &self.path_rules {
            if low.contains(needle.as_str()) {
                return Some(target.clone());
            }
        }
        None
    }

    fn strip_worktree_repo_name(&self, low_path: &str) -> Option<String> {
        for wt_root in &self.worktree_roots {
            let prefix = format!("{wt_root}/");
            if let Some(rest) = low_path.strip_prefix(&prefix) {
                let parts: Vec<&str> = rest.split('/').collect();
                if wt_root.ends_with("/.codex/worktrees") && parts.len() >= 2 {
                    return Some(parts[1].to_string());
                }
                if let Some(first) = parts.first() {
                    return Some(WORKTREE_TS_RE.replace(first, "").to_string());
                }
            }
        }
        None
    }

    /// Resolve a session's primary attribution, inheriting from parent session or git remote.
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
        // Check embedded git_url / repository hints from Codex and Copilot metadata.
        if let Some(extra) = session.raw_extra_json.as_deref()
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(extra)
        {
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
            return self.resolve_session_inner(parent, by_key, seen);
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
}
