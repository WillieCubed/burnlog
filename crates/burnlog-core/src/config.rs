//! Configuration structs for `projects.toml`, `devices.toml`, and `pricing.toml`.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize};

use crate::paths::{config_dir, normalize_home_tilde};

/// Category of a tracked project in `projects.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectKind {
    #[default]
    Code,
    Writing,
    Research,
    Design,
    Ops,
    General,
}

impl ProjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Writing => "writing",
            Self::Research => "research",
            Self::Design => "design",
            Self::Ops => "ops",
            Self::General => "general",
        }
    }
}

impl fmt::Display for ProjectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Generalized `[[projects]]` entry supporting both code repos and non-coding work.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectEntry {
    pub org: String,
    pub product: String,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub kind: ProjectKind,
    #[serde(default)]
    pub remotes: Vec<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub mcp_servers: Vec<String>,
    #[serde(default)]
    pub file_patterns: Vec<String>,
    #[serde(default)]
    pub title_patterns: Vec<String>,
}

impl ProjectEntry {
    /// Return the configured `repo` name, defaulting to `product` when omitted.
    pub fn effective_repo(&self) -> &str {
        self.repo
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.product)
    }

    /// Convert to a backwards-compatible `RepoEntry` for path/remote/name matching.
    pub fn to_repo_entry(&self) -> RepoEntry {
        RepoEntry {
            org: self.org.clone(),
            product: self.product.clone(),
            repo: self.effective_repo().to_string(),
            remotes: self.remotes.clone(),
            paths: self.paths.clone(),
            names: self.names.clone(),
        }
    }
}

impl From<RepoEntry> for ProjectEntry {
    fn from(r: RepoEntry) -> Self {
        Self {
            org: r.org,
            product: r.product,
            repo: Some(r.repo),
            kind: ProjectKind::Code,
            remotes: r.remotes,
            paths: r.paths,
            names: r.names,
            mcp_servers: Vec::new(),
            file_patterns: Vec::new(),
            title_patterns: Vec::new(),
        }
    }
}

/// `projects.toml` manifest schema matching legacy Python v0.3.0 while also accepting
/// generalized `[[projects]]` entries.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProjectsManifest {
    #[serde(default)]
    pub orgs: BTreeMap<String, OrgEntry>,
    #[serde(default)]
    pub repos: Vec<RepoEntry>,
    #[serde(default)]
    pub umbrella: UmbrellaConfig,
    #[serde(default)]
    pub discovery: DiscoveryConfig,
    #[serde(default)]
    pub path_rules: Vec<PathRule>,
}

#[derive(Debug, Deserialize)]
struct RawProjectsManifest {
    #[serde(default)]
    orgs: BTreeMap<String, OrgEntry>,
    #[serde(default)]
    repos: Vec<RepoEntry>,
    #[serde(default)]
    projects: Vec<ProjectEntry>,
    #[serde(default)]
    umbrella: UmbrellaConfig,
    #[serde(default)]
    discovery: DiscoveryConfig,
    #[serde(default)]
    path_rules: Vec<PathRule>,
}

impl RawProjectsManifest {
    fn into_parts(self) -> (ProjectsManifest, Vec<ProjectEntry>) {
        let mut repos = self.repos;
        let mut all_projects: Vec<ProjectEntry> =
            repos.iter().cloned().map(ProjectEntry::from).collect();
        for proj in self.projects {
            repos.push(proj.to_repo_entry());
            all_projects.push(proj);
        }
        let manifest = ProjectsManifest {
            orgs: self.orgs,
            repos,
            umbrella: self.umbrella,
            discovery: self.discovery,
            path_rules: self.path_rules,
        };
        (manifest, all_projects)
    }
}

impl<'de> Deserialize<'de> for ProjectsManifest {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawProjectsManifest::deserialize(deserializer)?;
        Ok(raw.into_parts().0)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OrgEntry {
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoEntry {
    pub org: String,
    pub product: String,
    pub repo: String,
    #[serde(default)]
    pub remotes: Vec<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub names: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UmbrellaConfig {
    #[serde(default)]
    pub paths: Vec<UmbrellaPath>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UmbrellaPath {
    pub path: String,
    pub org: String,
    #[serde(default)]
    pub default_product: Option<String>,
    #[serde(default)]
    pub default_repo: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiscoveryConfig {
    #[serde(default)]
    pub org_dirs: Vec<String>,
    #[serde(default = "default_worktree_roots")]
    pub worktree_roots: Vec<String>,
    #[serde(default)]
    pub extra_path_prefixes: Vec<String>,
}

fn default_worktree_roots() -> Vec<String> {
    vec![
        "~/.codex/worktrees".to_string(),
        "~/.gemini/antigravity/worktrees".to_string(),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathRule {
    pub contains: String,
    pub org: String,
    pub product: String,
    pub repo: String,
}

type LoadedManifest = (PathBuf, ProjectsManifest, Vec<ProjectEntry>);

impl ProjectsManifest {
    pub fn load(path: &Path) -> Result<Self> {
        let (manifest, _projects) = Self::load_with_projects(path)?;
        Ok(manifest)
    }

    /// Parse TOML into a backwards-compatible `ProjectsManifest` plus full `[[projects]]` entries.
    pub fn parse_with_projects(raw: &str) -> Result<(Self, Vec<ProjectEntry>)> {
        let parsed: RawProjectsManifest =
            toml::from_str(raw).context("failed to parse projects manifest TOML")?;
        Ok(parsed.into_parts())
    }

    /// Load a manifest file returning both `ProjectsManifest` and full `[[projects]]` metadata.
    pub fn load_with_projects(path: &Path) -> Result<(Self, Vec<ProjectEntry>)> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read projects manifest {}", path.display()))?;
        let parsed: RawProjectsManifest = toml::from_str(&raw)
            .with_context(|| format!("failed to parse projects manifest {}", path.display()))?;
        Ok(parsed.into_parts())
    }

    pub fn load_default() -> Option<(PathBuf, Self)> {
        Self::load_default_with_projects().map(|(path, manifest, _projects)| (path, manifest))
    }

    pub fn load_default_with_projects() -> Option<LoadedManifest> {
        let base = crate::paths::local_home();
        let candidates = [
            config_dir().join("projects.toml"),
            PathBuf::from(&base)
                .join(".config")
                .join("token-cost")
                .join("projects.toml"),
            PathBuf::from("projects.toml"),
        ];
        let (found, warnings) = Self::load_with_projects_from_candidates(&candidates);
        for w in warnings {
            eprintln!("{w}");
        }
        found
    }

    fn load_with_projects_from_candidates(
        candidates: &[PathBuf],
    ) -> (Option<LoadedManifest>, Vec<String>) {
        let mut warnings = Vec::new();
        for cand in candidates {
            if cand.is_file() {
                match Self::load_with_projects(cand) {
                    Ok((m, projects)) => return (Some((cand.clone(), m, projects)), warnings),
                    Err(err) => {
                        warnings.push(format!(
                            "warning: skipping invalid projects manifest: {err:#}"
                        ));
                    }
                }
            }
        }
        (None, warnings)
    }

    pub fn org_label<'a>(&'a self, org_id: &'a str) -> &'a str {
        self.orgs
            .get(org_id)
            .and_then(|e| e.label.as_deref())
            .filter(|s| !s.is_empty())
            .unwrap_or(org_id)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        crate::paths::ensure_parent_dir(path)?;
        let content = toml::to_string_pretty(self).context("failed to serialize projects.toml")?;
        fs::write(path, content)
            .with_context(|| format!("failed to write projects manifest {}", path.display()))
    }

    /// Normalize umbrella prefixes for fast matching against turn `cwd` paths.
    pub fn normalized_umbrella_prefixes(&self, local_home: &str) -> Vec<String> {
        self.umbrella
            .paths
            .iter()
            .map(|u| normalize_home_tilde(&u.path, Some(local_home)))
            .collect()
    }
}

/// `devices.toml` peer configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DevicesConfig {
    #[serde(default)]
    pub devices: Vec<DeviceConfig>,
    #[serde(default)]
    pub sync: SyncConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceConfig {
    pub name: String,
    #[serde(default)]
    pub ssh: Option<String>,
    #[serde(default)]
    pub local: bool,
    #[serde(default)]
    pub burnlog_bin: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncConfig {
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub s3_uri: Option<String>,
}

impl DevicesConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read devices config {}", path.display()))?;
        toml::from_str(&raw)
            .with_context(|| format!("failed to parse devices config {}", path.display()))
    }

    pub fn load_default() -> Option<(PathBuf, Self)> {
        let candidates = [
            config_dir().join("devices.toml"),
            PathBuf::from("devices.toml"),
        ];
        let (found, warnings) = Self::load_from_candidates(&candidates);
        for w in warnings {
            eprintln!("{w}");
        }
        found
    }

    fn load_from_candidates(candidates: &[PathBuf]) -> (Option<(PathBuf, Self)>, Vec<String>) {
        let mut warnings = Vec::new();
        for cand in candidates {
            if cand.is_file() {
                match Self::load(cand) {
                    Ok(c) => return (Some((cand.clone(), c)), warnings),
                    Err(err) => {
                        warnings.push(format!("warning: skipping invalid devices config: {err:#}"));
                    }
                }
            }
        }
        (None, warnings)
    }
}

/// High-level runtime configuration resolved from env vars and config dir.
#[derive(Debug, Clone, Default)]
pub struct BurnlogConfig {
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub index_path: PathBuf,
    pub device_id: String,
}

impl BurnlogConfig {
    pub fn from_env() -> Self {
        Self {
            config_dir: config_dir(),
            cache_dir: crate::paths::cache_dir(),
            index_path: crate::paths::index_db_path(),
            device_id: crate::paths::local_device_id(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(name: &str, contents: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "burnlog-config-test-{}-{}",
            std::process::id(),
            name
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn parses_projects_and_repos_together_with_kind_and_rules() {
        let raw = r#"
[[repos]]
org = "org-a"
product = "cli"
repo = "cli-tool"
paths = ["~/Projects/org-a/cli"]
remotes = ["org-a/cli-tool"]

[[projects]]
org = "org-a"
product = "handbook"
kind = "writing"
paths = ["~/Docs/handbook"]
mcp_servers = ["docs-mcp"]
file_patterns = ["*.md", "chapters/*"]
title_patterns = ["chapter *", "handbook"]

[[projects]]
org = "org-a"
product = "market-notes"
repo = "notes"
kind = "research"
title_patterns = ["competitor review"]
"#;
        let (manifest, projects) = ProjectsManifest::parse_with_projects(raw).unwrap();
        assert_eq!(manifest.repos.len(), 3);
        assert_eq!(projects.len(), 3);

        assert_eq!(projects[0].kind, ProjectKind::Code);
        assert_eq!(projects[0].effective_repo(), "cli-tool");

        assert_eq!(projects[1].kind, ProjectKind::Writing);
        assert_eq!(projects[1].effective_repo(), "handbook");
        assert_eq!(projects[1].mcp_servers, vec!["docs-mcp"]);
        assert_eq!(projects[1].file_patterns, vec!["*.md", "chapters/*"]);
        assert_eq!(projects[1].title_patterns, vec!["chapter *", "handbook"]);

        assert_eq!(projects[2].kind, ProjectKind::Research);
        assert_eq!(projects[2].effective_repo(), "notes");

        // Standard Deserialize also merges [[projects]] into manifest.repos.
        let legacy: ProjectsManifest = toml::from_str(raw).unwrap();
        assert_eq!(legacy.repos.len(), 3);
        assert_eq!(legacy.repos[1].repo, "handbook");
    }

    #[test]
    fn rejects_invalid_project_kind() {
        let raw = r#"
[[projects]]
org = "org-a"
product = "bad"
kind = "invalid_kind"
"#;
        let err = ProjectsManifest::parse_with_projects(raw).unwrap_err();
        assert!(format!("{err:#}").contains("failed to parse projects manifest"));
    }

    #[test]
    fn warns_on_malformed_default_configs_and_falls_back_to_next_candidate() {
        let bad_projects = temp_file("bad-projects.toml", "[[projects]\norg = broken");
        let good_projects = temp_file(
            "good-projects.toml",
            r#"
[[projects]]
org = "org-a"
product = "ops-runbook"
kind = "ops"
"#,
        );
        let (found, warnings) = ProjectsManifest::load_with_projects_from_candidates(&[
            bad_projects.clone(),
            good_projects.clone(),
        ]);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("warning: skipping invalid projects manifest"));
        assert!(warnings[0].contains("bad-projects.toml"));
        let (path, _m, projects) = found.expect("should fall back to valid candidate");
        assert_eq!(path, good_projects);
        assert_eq!(projects[0].kind, ProjectKind::Ops);

        let bad_devices = temp_file("bad-devices.toml", "[sync\nfolder = ");
        let (dev_found, dev_warnings) =
            DevicesConfig::load_from_candidates(std::slice::from_ref(&bad_devices));
        assert!(dev_found.is_none());
        assert_eq!(dev_warnings.len(), 1);
        assert!(dev_warnings[0].contains("warning: skipping invalid devices config"));
        assert!(dev_warnings[0].contains("bad-devices.toml"));

        assert!(ProjectsManifest::load(&bad_projects).is_err());
        assert!(DevicesConfig::load(&bad_devices).is_err());

        let _ = fs::remove_dir_all(bad_projects.parent().unwrap());
        let _ = fs::remove_dir_all(good_projects.parent().unwrap());
        let _ = fs::remove_dir_all(bad_devices.parent().unwrap());
    }
}
