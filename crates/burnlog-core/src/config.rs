//! Configuration structs for `projects.toml`, `devices.toml`, and `pricing.toml`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::paths::{config_dir, normalize_home_tilde};

/// `projects.toml` manifest schema matching legacy Python v0.3.0.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

impl ProjectsManifest {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read projects manifest {}", path.display()))?;
        toml::from_str(&raw)
            .with_context(|| format!("failed to parse projects manifest {}", path.display()))
    }

    pub fn load_default() -> Option<(PathBuf, Self)> {
        let base = crate::paths::local_home();
        let candidates = [
            config_dir().join("projects.toml"),
            PathBuf::from(&base)
                .join(".config")
                .join("token-cost")
                .join("projects.toml"),
            PathBuf::from("projects.toml"),
        ];
        for cand in candidates {
            if cand.is_file()
                && let Ok(m) = Self::load(&cand)
            {
                return Some((cand, m));
            }
        }
        None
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
        for cand in candidates {
            if cand.is_file()
                && let Ok(c) = Self::load(&cand)
            {
                return Some((cand, c));
            }
        }
        None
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
