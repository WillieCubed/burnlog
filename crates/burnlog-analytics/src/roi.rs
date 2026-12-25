//! Outcome-normalized spend joined with local `git log` commits and optional `gh` merged PRs.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use burnlog_attribution::ManifestResolver;
use burnlog_core::{GitOutcome, IndexStore, SessionRecord, expand_home, local_home};
use chrono::DateTime;
use serde::Serialize;

use crate::rollups::QueryFilter;

#[derive(Debug, Clone, Serialize)]
pub struct RoiRow {
    pub repo_label: String,
    pub sessions: usize,
    pub spend_usd: f64,
    pub commits: usize,
    pub merged_prs: usize,
    pub net_loc: u64,
    pub cost_per_commit: Option<f64>,
    pub cost_per_100_loc: Option<f64>,
    pub cost_per_merged_pr: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoiReport {
    pub repos_scanned: usize,
    pub total_spend_usd: f64,
    pub total_commits: usize,
    pub total_merged_prs: usize,
    pub rows: Vec<RoiRow>,
}

/// Scan local git repositories referenced by indexed sessions and compute outcome ROI.
pub fn query_roi(
    store: &mut IndexStore,
    resolver: &ManifestResolver,
    filter: &QueryFilter,
    with_prs: bool,
) -> Result<RoiReport> {
    let sessions = store.list_sessions(filter.device.as_deref())?;
    let home = local_home();
    let by_key: HashMap<String, &SessionRecord> = sessions
        .iter()
        .map(|s| (s.session_key.clone(), s))
        .collect();

    // Group sessions by resolved repo path on disk.
    let mut repo_sessions: BTreeMap<String, (String, Vec<&SessionRecord>)> = BTreeMap::new();
    for s in &sessions {
        if let Some(sf) = filter.source.as_deref()
            && s.source != sf
        {
            continue;
        }
        let Some(raw_cwd) = s.cwd_primary.as_deref() else {
            continue;
        };
        let expanded = expand_home(raw_cwd, Some(&home));
        let repo_path = Path::new(&expanded);
        if !repo_path.join(".git").exists() {
            continue;
        }
        let attr = resolver.resolve_session(s, &by_key);
        let label = format!("{}/{}", attr.org, attr.repo);
        repo_sessions
            .entry(expanded)
            .or_insert_with(|| (label, Vec::new()))
            .1
            .push(s);
    }

    let mut rows = Vec::new();
    let mut total_spend = 0.0f64;
    let mut total_commits = 0usize;
    let mut total_prs = 0usize;

    for (repo_root, (label, s_list)) in &repo_sessions {
        let min_ts = s_list
            .iter()
            .map(|s| s.started_at_ms)
            .filter(|t| *t > 0)
            .min()
            .unwrap_or(0);
        let max_ts = s_list.iter().map(|s| s.ended_at_ms).max().unwrap_or(0);
        let mut outcomes = scan_git_log(repo_root, min_ts, max_ts);
        if with_prs {
            enrich_with_merged_prs(repo_root, &mut outcomes);
        }
        if !outcomes.is_empty() {
            let _ = store.upsert_git_outcomes(&outcomes);
        }

        let spend: f64 = s_list.iter().map(|s| s.total_cost_usd).sum();
        let commits = outcomes.len();
        let net_loc: u64 = outcomes
            .iter()
            .map(|o| o.insertions.saturating_add(o.deletions))
            .sum();
        let merged_prs = outcomes.iter().filter(|o| o.pr_number.is_some()).count();

        total_spend += spend;
        total_commits += commits;
        total_prs += merged_prs;

        rows.push(RoiRow {
            repo_label: label.clone(),
            sessions: s_list.len(),
            spend_usd: spend,
            commits,
            merged_prs,
            net_loc,
            cost_per_commit: if commits > 0 {
                Some(spend / commits as f64)
            } else {
                None
            },
            cost_per_100_loc: if net_loc > 0 {
                Some(spend / (net_loc as f64 / 100.0))
            } else {
                None
            },
            cost_per_merged_pr: if merged_prs > 0 {
                Some(spend / merged_prs as f64)
            } else {
                None
            },
        });
    }

    rows.sort_by(|a, b| {
        b.spend_usd
            .partial_cmp(&a.spend_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    Ok(RoiReport {
        repos_scanned: repo_sessions.len(),
        total_spend_usd: total_spend,
        total_commits,
        total_merged_prs: total_prs,
        rows,
    })
}

/// Parse `git log --numstat` commits falling inside `[since_ms, until_ms]` (+24h buffer).
pub fn scan_git_log(repo_root: &str, since_ms: i64, until_ms: i64) -> Vec<GitOutcome> {
    let mut cmd = Command::new("git");
    cmd.args([
        "-C",
        repo_root,
        "log",
        "--format=COMMIT\t%H\t%at",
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
    parse_git_numstat(repo_root, &String::from_utf8_lossy(&out.stdout))
}

fn parse_git_numstat(repo_root: &str, text: &str) -> Vec<GitOutcome> {
    let mut outcomes = Vec::new();
    let mut current: Option<GitOutcome> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("COMMIT\t") {
            if let Some(c) = current.take() {
                outcomes.push(c);
            }
            let mut parts = rest.split('\t');
            if let (Some(sha), Some(at_str)) = (parts.next(), parts.next()) {
                let ts_ms = at_str.parse::<i64>().unwrap_or(0) * 1000;
                current = Some(GitOutcome {
                    repo_root: repo_root.to_string(),
                    commit_sha: sha.to_string(),
                    author_time_ms: ts_ms,
                    insertions: 0,
                    deletions: 0,
                    files_changed: 0,
                    pr_number: None,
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

fn enrich_with_merged_prs(repo_root: &str, outcomes: &mut [GitOutcome]) {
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
        return;
    };
    if !out.status.success() {
        return;
    }
    let Ok(list) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return;
    };
    let mut by_sha: HashMap<String, (u64, Option<i64>)> = HashMap::new();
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
    for o in outcomes {
        if let Some((num, merged)) = by_sha.get(&o.commit_sha) {
            o.pr_number = Some(*num);
            o.pr_merged_at_ms = *merged;
        }
    }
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
}
