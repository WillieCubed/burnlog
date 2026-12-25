//! Cross-host POSIX path normalization and standard config/cache path discovery.

use std::env;
use std::path::{Path, PathBuf};

/// Return the local machine's home directory as a UTF-8 string.
pub fn local_home() -> String {
    if let Ok(h) = env::var("HOME")
        && !h.is_empty()
    {
        return h.trim_end_matches(['/', '\\']).to_string();
    }
    dirs::home_dir()
        .map(|p| {
            p.to_string_lossy()
                .trim_end_matches(['/', '\\'])
                .to_string()
        })
        .unwrap_or_default()
}

/// Return a short stable hostname identifier for this machine.
pub fn local_device_id() -> String {
    if let Ok(id) = env::var("BURNLOG_DEVICE_ID")
        && !id.trim().is_empty()
    {
        return id.trim().to_string();
    }
    if let Ok(h) = env::var("HOSTNAME")
        && !h.trim().is_empty()
    {
        return h.split('.').next().unwrap_or(&h).to_string();
    }
    // Use `gethostname` via `/bin/hostname` or `uname` fallback without adding a crate.
    std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if !s.is_empty() { Some(s) } else { None }
            } else {
                None
            }
        })
        .unwrap_or_else(|| "local".to_string())
}

/// Normalize local home paths and `file://` URIs to portable POSIX `~/...` strings.
pub fn normalize_home_tilde(path: &str, host_home: Option<&str>) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "__UNATTRIBUTED__" {
        return trimmed.to_string();
    }
    let (cleaned, is_uri) = if let Some(rest) = trimmed.strip_prefix("file://") {
        (rest.replace("%20", " "), true)
    } else {
        (trimmed.to_string(), false)
    };
    let mut norm = cleaned.replace('\\', "/");
    if norm != "/" && norm != "~" {
        norm = norm.trim_end_matches('/').to_string();
    }
    if norm == "~" || norm.starts_with("~/") {
        return norm;
    }
    let home_owned;
    let home = match host_home {
        Some(h) if !h.is_empty() => h,
        _ => {
            home_owned = local_home();
            home_owned.as_str()
        }
    };
    let home_norm = home.replace('\\', "/");
    let home_norm = home_norm.trim_end_matches('/');
    if !home_norm.is_empty() {
        let low_norm = norm.to_ascii_lowercase();
        let low_home = home_norm.to_ascii_lowercase();
        if low_norm == low_home {
            return "~".to_string();
        }
        if let Some(rest) = low_norm.strip_prefix(&(low_home + "/")) {
            let offset = norm.len() - rest.len();
            return format!("~/{}", &norm[offset..]);
        }
    }
    if is_uri { trimmed.to_string() } else { norm }
}

/// Expand a `~` or `~/...` path against `host_home` (or the local home directory).
pub fn expand_home(path: &str, host_home: Option<&str>) -> String {
    let home_owned;
    let home = match host_home {
        Some(h) if !h.is_empty() => h.trim_end_matches(['/', '\\']),
        _ => {
            home_owned = local_home();
            home_owned.as_str()
        }
    };
    if path == "~" {
        return home.to_string();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return format!("{home}/{rest}");
    }
    path.to_string()
}

/// Platform config directory (`~/.config/burnlog`, legacy `~/.config/token-cost`, or `BURNLOG_CONFIG_DIR`).
pub fn config_dir() -> PathBuf {
    if let Ok(override_dir) = env::var("BURNLOG_CONFIG_DIR")
        && !override_dir.trim().is_empty()
    {
        return PathBuf::from(override_dir);
    }
    let base = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(local_home()).join(".config"));
    let primary = base.join("burnlog");
    let legacy = base.join("token-cost");
    if !primary.exists() && legacy.exists() {
        legacy
    } else {
        primary
    }
}

/// Platform cache directory (`~/.cache/burnlog` or `BURNLOG_CACHE_DIR`).
pub fn cache_dir() -> PathBuf {
    if let Ok(override_dir) = env::var("BURNLOG_CACHE_DIR")
        && !override_dir.trim().is_empty()
    {
        return PathBuf::from(override_dir);
    }
    if let Ok(xdg) = env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("burnlog");
    }
    PathBuf::from(local_home()).join(".cache").join("burnlog")
}

/// SQLite index path (`BURNLOG_INDEX_PATH` or `<cache_dir>/index.db`).
pub fn index_db_path() -> PathBuf {
    if let Ok(override_path) = env::var("BURNLOG_INDEX_PATH")
        && !override_path.trim().is_empty()
    {
        return PathBuf::from(override_path);
    }
    cache_dir().join("index.db")
}

/// Ensure parent directory exists for a target file path.
pub fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// Roots scanned by agent log adapters; overridable for isolated tests.
#[derive(Debug, Clone)]
pub struct DiscoveryRoots {
    pub home: PathBuf,
    pub claude_projects: PathBuf,
    pub codex_home: PathBuf,
    pub antigravity_dir: PathBuf,
    pub gemini_tmp: PathBuf,
    pub copilot_home: PathBuf,
    pub opencode_dir: PathBuf,
    pub lmstudio_conversations: PathBuf,
}

impl DiscoveryRoots {
    /// Discover agent roots using standard environment variables and `HOME`.
    pub fn from_env() -> Self {
        let home = PathBuf::from(local_home());
        let claude_base = env::var("CLAUDE_CONFIG_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".claude"));
        let codex_home = env::var("CODEX_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex"));
        let gemini_tmp = env::var("GEMINI_DATA_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".gemini").join("tmp"));
        let copilot_home = env::var("COPILOT_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".copilot"));
        let opencode_dir = env::var("OPENCODE_DATA_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share").join("opencode"));
        Self {
            claude_projects: claude_base.join("projects"),
            codex_home,
            antigravity_dir: home.join(".gemini").join("antigravity"),
            gemini_tmp,
            copilot_home,
            opencode_dir,
            lmstudio_conversations: home.join(".lmstudio").join("conversations"),
            home,
        }
    }

    /// Construct isolated roots under a single base directory (for tests).
    pub fn under(base: &Path) -> Self {
        Self {
            home: base.to_path_buf(),
            claude_projects: base.join(".claude").join("projects"),
            codex_home: base.join(".codex"),
            antigravity_dir: base.join(".gemini").join("antigravity"),
            gemini_tmp: base.join(".gemini").join("tmp"),
            copilot_home: base.join(".copilot"),
            opencode_dir: base.join(".local").join("share").join("opencode"),
            lmstudio_conversations: base.join(".lmstudio").join("conversations"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilde_normalization_handles_file_uri_and_case() {
        assert_eq!(
            normalize_home_tilde(
                "file:///Users/alice/Projects/org-a/repo%20one/",
                Some("/Users/alice")
            ),
            "~/Projects/org-a/repo one"
        );
        assert_eq!(
            normalize_home_tilde("/users/alice/work", Some("/Users/alice")),
            "~/work"
        );
        assert_eq!(
            normalize_home_tilde("/Users/alice", Some("/Users/alice")),
            "~"
        );
        assert_eq!(
            expand_home("~/Projects/repo", Some("/home/bob")),
            "/home/bob/Projects/repo"
        );
    }
}
