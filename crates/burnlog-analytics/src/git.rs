//! Local git repository inspection and GitHub merged PR lookup for ROI analysis.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use burnlog_core::GitOutcome;
use chrono::DateTime;

type ScanCacheKey = (String, String, i64, i64);

const MAX_SCAN_CACHE_ENTRIES: usize = 256;

fn git_scan_cache() -> &'static Mutex<HashMap<ScanCacheKey, Vec<GitOutcome>>> {
    static CACHE: OnceLock<Mutex<HashMap<ScanCacheKey, Vec<GitOutcome>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn git_head_sha(repo_root: &str) -> Option<String> {
    let out = Command::new("git")
        .args(["-C", repo_root, "rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.is_empty() { None } else { Some(sha) }
}

pub(crate) fn canonical_git_common_dir(repo_path: &Path) -> Option<String> {
    let abs_out = Command::new("git")
        .args([
            "-C",
            &repo_path.to_string_lossy(),
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
        ])
        .output()
        .ok();
    let raw = if let Some(out) = abs_out
        && out.status.success()
    {
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    } else {
        let rel_out = Command::new("git")
            .args([
                "-C",
                &repo_path.to_string_lossy(),
                "rev-parse",
                "--git-common-dir",
            ])
            .output()
            .ok()?;
        if !rel_out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&rel_out.stdout).trim().to_string()
    };
    if raw.is_empty() {
        return None;
    }
    let candidate = Path::new(&raw);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        repo_path.join(candidate)
    };
    let canonical = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    Some(canonical.to_string_lossy().to_string())
}

/// Path of a repository's main checkout, given its shared git directory.
///
/// Returns `None` for bare repositories and submodules, whose git directory is not `<checkout>/.git`.
pub(crate) fn main_checkout(common_dir: &str) -> Option<String> {
    let dir = Path::new(common_dir);
    if dir.file_name()? != ".git" {
        return None;
    }
    Some(dir.parent()?.to_string_lossy().to_string())
}

/// Parse `git log --numstat` commits falling inside `[since_ms, until_ms]` (+24h buffer).
///
/// Results are cached in-memory by `(repo_root, head_sha, since_ms, until_ms)` so repeated
/// queries avoid re-scanning unchanged repositories.
pub fn scan_git_log(repo_root: &str, since_ms: i64, until_ms: i64) -> Vec<GitOutcome> {
    let head_sha = git_head_sha(repo_root);
    if let Some(ref sha) = head_sha
        && let Ok(cache) = git_scan_cache().lock()
        && let Some(hit) = cache.get(&(repo_root.to_string(), sha.clone(), since_ms, until_ms))
    {
        return hit.clone();
    }

    let mut cmd = Command::new("git");
    cmd.args([
        "-C",
        repo_root,
        "log",
        "--format=COMMIT\t%H\t%at\t%s",
        "--numstat",
    ]);
    if since_ms > 0 {
        let since_sec = (since_ms / 1000).saturating_sub(3600);
        cmd.arg(format!("--since=@{since_sec}"));
    }
    if until_ms > 0 {
        let until_sec = (until_ms / 1000).saturating_add(86_400);
        cmd.arg(format!("--until=@{until_sec}"));
    }
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let outcomes = parse_git_numstat(repo_root, &String::from_utf8_lossy(&out.stdout));
    if let Some(sha) = head_sha
        && let Ok(mut cache) = git_scan_cache().lock()
    {
        if cache.len() >= MAX_SCAN_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(
            (repo_root.to_string(), sha, since_ms, until_ms),
            outcomes.clone(),
        );
    }
    outcomes
}

/// Scan multiple `(repo_root, since_ms, until_ms)` ranges in parallel using at most 6 workers.
pub(crate) fn scan_git_logs_parallel(
    jobs: &[(String, i64, i64)],
) -> HashMap<(String, i64, i64), Vec<GitOutcome>> {
    if jobs.is_empty() {
        return HashMap::new();
    }
    let queue = Mutex::new(jobs.to_vec());
    let results = Mutex::new(HashMap::new());
    let workers = jobs.len().min(6);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let next = queue.lock().ok().and_then(|mut q| q.pop());
                    let Some((root, since_ms, until_ms)) = next else {
                        break;
                    };
                    let outcomes = scan_git_log(&root, since_ms, until_ms);
                    if let Ok(mut map) = results.lock() {
                        map.insert((root, since_ms, until_ms), outcomes);
                    }
                }
            });
        }
    });
    results.into_inner().unwrap_or_default()
}

/// Extract a GitHub PR number from standard merge or squash commit subjects.
pub fn parse_pr_number_from_subject(subject: &str) -> Option<u64> {
    let trimmed = subject.trim();
    if let Some(rest) = trimmed.strip_prefix("Merge pull request #") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return digits.parse::<u64>().ok().filter(|&n| n > 0);
        }
    }
    if let Some(without_close) = trimmed.strip_suffix(')')
        && let Some(idx) = without_close.rfind("(#")
    {
        let digits = &without_close[idx + 2..];
        if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
            return digits.parse::<u64>().ok().filter(|&n| n > 0);
        }
    }
    None
}

fn parse_git_numstat(repo_root: &str, text: &str) -> Vec<GitOutcome> {
    let mut outcomes = Vec::new();
    let mut current: Option<GitOutcome> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("COMMIT\t") {
            if let Some(c) = current.take() {
                outcomes.push(c);
            }
            let mut parts = rest.splitn(3, '\t');
            if let (Some(sha), Some(at_str)) = (parts.next(), parts.next()) {
                let ts_ms = at_str.parse::<i64>().unwrap_or(0) * 1000;
                let subject = parts.next().unwrap_or("");
                let pr_number = parse_pr_number_from_subject(subject);
                current = Some(GitOutcome {
                    repo_root: repo_root.to_string(),
                    commit_sha: sha.to_string(),
                    author_time_ms: ts_ms,
                    insertions: 0,
                    deletions: 0,
                    files_changed: 0,
                    pr_number,
                    pr_merged_at_ms: None,
                    ci_passed: None,
                });
            }
        } else if let Some(ref mut c) = current
            && !line.trim().is_empty()
        {
            let mut parts = line.split('\t');
            let ins = parts
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let del = parts
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            c.insertions = c.insertions.saturating_add(ins);
            c.deletions = c.deletions.saturating_add(del);
            c.files_changed = c.files_changed.saturating_add(1);
        }
    }
    if let Some(c) = current {
        outcomes.push(c);
    }
    outcomes
}

fn fetch_merged_prs_for_repo(repo_root: &str) -> HashMap<String, (u64, Option<i64>)> {
    let mut by_sha = HashMap::new();
    let Ok(out) = Command::new("gh")
        .args([
            "pr",
            "list",
            "--state",
            "merged",
            "--limit",
            "200",
            "--json",
            "number,mergedAt,mergeCommit",
        ])
        .current_dir(repo_root)
        .output()
    else {
        return by_sha;
    };
    if !out.status.success() {
        return by_sha;
    }
    let Ok(list) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return by_sha;
    };
    for pr in list {
        let Some(sha) = pr
            .get("mergeCommit")
            .and_then(|m| m.get("oid"))
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let Some(num) = pr.get("number").and_then(|v| v.as_u64()) else {
            continue;
        };
        let merged_ms = pr
            .get("mergedAt")
            .and_then(|v| v.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp_millis());
        by_sha.insert(sha.to_string(), (num, merged_ms));
    }
    by_sha
}

pub(crate) fn fetch_merged_prs_parallel(
    repo_roots: &[String],
) -> HashMap<String, HashMap<String, (u64, Option<i64>)>> {
    if repo_roots.is_empty() {
        return HashMap::new();
    }
    let queue = std::sync::Mutex::new(repo_roots.to_vec());
    let results = std::sync::Mutex::new(HashMap::new());
    let workers = repo_roots.len().min(6);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let next = queue.lock().ok().and_then(|mut q| q.pop());
                    let Some(root) = next else {
                        break;
                    };
                    let fetched = fetch_merged_prs_for_repo(&root);
                    if !fetched.is_empty()
                        && let Ok(mut map) = results.lock()
                    {
                        map.insert(root, fetched);
                    }
                }
            });
        }
    });
    results.into_inner().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_commits_from_temp_git_repo() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().to_string();
        assert!(
            Command::new("git")
                .args(["-C", &root, "init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["-C", &root, "config", "user.name", "Test"])
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &root, "config", "user.email", "test@example.com"])
            .status()
            .unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello\nworld\n").unwrap();
        Command::new("git")
            .args(["-C", &root, "add", "a.txt"])
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &root, "commit", "-q", "-m", "init"])
            .status()
            .unwrap();

        let outcomes = scan_git_log(&root, 0, 0);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].insertions, 2);
        assert_eq!(outcomes[0].files_changed, 1);
    }

    #[test]
    fn parses_pr_numbers_from_merge_and_squash_subjects() {
        assert_eq!(
            parse_pr_number_from_subject("Merge pull request #42 from owner/branch"),
            Some(42)
        );
        assert_eq!(
            parse_pr_number_from_subject("feat(ui): Add table search (#108)"),
            Some(108)
        );
        assert_eq!(
            parse_pr_number_from_subject("fix: Regular commit without PR"),
            None
        );
        assert_eq!(
            parse_pr_number_from_subject("chore: Mention (#notanumber)"),
            None
        );
        assert_eq!(parse_pr_number_from_subject("Merge pull request #0"), None);
    }

    #[test]
    fn caches_scan_by_head_sha_and_refreshes_on_new_commit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().to_string();
        assert!(
            Command::new("git")
                .args(["-C", &root, "init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["-C", &root, "config", "user.name", "Test"])
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &root, "config", "user.email", "test@example.com"])
            .status()
            .unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        Command::new("git")
            .args(["-C", &root, "add", "a.txt"])
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &root, "commit", "-q", "-m", "first"])
            .status()
            .unwrap();

        let first = scan_git_log(&root, 0, 0);
        assert_eq!(first.len(), 1);
        let head1 = git_head_sha(&root).unwrap();
        assert!(
            git_scan_cache()
                .lock()
                .unwrap()
                .contains_key(&(root.clone(), head1, 0, 0))
        );

        std::fs::write(dir.path().join("b.txt"), "two\n").unwrap();
        Command::new("git")
            .args(["-C", &root, "add", "b.txt"])
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &root, "commit", "-q", "-m", "second"])
            .status()
            .unwrap();

        let parallel = scan_git_logs_parallel(&[(root.clone(), 0, 0)]);
        assert_eq!(parallel[&(root, 0, 0)].len(), 2);
    }
}
