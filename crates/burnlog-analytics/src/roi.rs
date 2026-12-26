//! Outcome-normalized spend joined with local `git log` commits and optional `gh` merged PRs.

use std::collections::{BTreeMap, HashMap, HashSet};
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
    pub is_git_repo: bool,
    pub sessions: usize,
    pub spend_usd: f64,
    pub active_hours: f64,
    pub commits: usize,
    pub merged_prs: usize,
    pub net_loc: u64,
    pub cost_per_commit: Option<f64>,
    pub cost_per_100_loc: Option<f64>,
    pub cost_per_merged_pr: Option<f64>,
    pub cost_per_hour: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoiReport {
    pub repos_scanned: usize,
    pub projects_total: usize,
    pub total_spend_usd: f64,
    pub total_all_spend_usd: f64,
    pub total_active_hours: f64,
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
    let (since_ms, until_ms) = filter.bounds_ms();
    let has_bounds = since_ms.is_some() || until_ms.is_some();
    let home = local_home();
    let by_key: HashMap<String, &SessionRecord> = sessions
        .iter()
        .map(|s| (s.session_key.clone(), s))
        .collect();

    // Group sessions by resolved repo label while deduplicating worktrees via canonical git common-dir.
    let mut common_dir_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut repo_groups: BTreeMap<String, (Vec<&SessionRecord>, BTreeMap<String, String>)> =
        BTreeMap::new();
    for s in &sessions {
        if let Some(sf) = filter.source.as_deref()
            && s.source != sf
        {
            continue;
        }
        if has_bounds && s.started_at_ms <= 0 && !filter.include_undated {
            continue;
        }
        if let Some(since) = since_ms
            && s.ended_at_ms < since
        {
            continue;
        }
        if let Some(until) = until_ms
            && s.started_at_ms > until
        {
            continue;
        }
        let attr = resolver.resolve_session(s, &by_key);
        let label = format!("{}/{}", attr.org, attr.repo);
        let entry = repo_groups
            .entry(label)
            .or_insert_with(|| (Vec::new(), BTreeMap::new()));
        entry.0.push(s);

        let Some(raw_cwd) = s.cwd_primary.as_deref() else {
            continue;
        };
        let expanded = expand_home(raw_cwd, Some(&home));
        let repo_path = Path::new(&expanded);
        if !repo_path.join(".git").exists() {
            continue;
        }
        let common_dir = common_dir_cache
            .entry(expanded.clone())
            .or_insert_with(|| canonical_git_common_dir(repo_path))
            .clone()
            .unwrap_or_else(|| expanded.clone());
        entry
            .1
            .entry(common_dir)
            .or_insert_with(|| expanded.clone());
    }

    let cached_prs = store.load_cached_pr_numbers().unwrap_or_default();
    let fetched_prs = if with_prs {
        let mut unique_roots: BTreeMap<String, ()> = BTreeMap::new();
        for (_, common_dirs) in repo_groups.values() {
            for repo_root in common_dirs.values() {
                unique_roots.insert(repo_root.clone(), ());
            }
        }
        let roots: Vec<String> = unique_roots.into_keys().collect();
        fetch_merged_prs_parallel(&roots)
    } else {
        HashMap::new()
    };

    let mut rows = Vec::new();
    let mut repos_scanned = 0usize;
    let mut total_spend = 0.0f64;
    let mut total_all_spend = 0.0f64;
    let mut total_active_hours = 0.0f64;
    let mut total_commits = 0usize;
    let mut total_prs = 0usize;

    for (label, (s_list, common_dirs)) in &repo_groups {
        let is_git_repo = !common_dirs.is_empty();
        let min_ts = s_list
            .iter()
            .map(|s| s.started_at_ms)
            .filter(|t| *t > 0)
            .min()
            .unwrap_or(0);
        let max_ts = s_list.iter().map(|s| s.ended_at_ms).max().unwrap_or(0);
        let mut seen_commits = HashSet::new();
        let mut merged_outcomes = Vec::new();
        for repo_root in common_dirs.values() {
            let mut outcomes = scan_git_log(repo_root, min_ts, max_ts);
            let fetched_for_repo = fetched_prs.get(repo_root);
            for o in &mut outcomes {
                if let Some(fetched) = fetched_for_repo
                    && let Some((num, merged)) = fetched.get(&o.commit_sha)
                {
                    o.pr_number = Some(*num);
                    o.pr_merged_at_ms = *merged;
                } else if o.pr_number.is_none()
                    && let Some(num) = cached_prs.get(&o.commit_sha)
                {
                    o.pr_number = Some(*num);
                }
            }
            for outcome in outcomes {
                if seen_commits.insert(outcome.commit_sha.clone()) {
                    merged_outcomes.push(outcome);
                }
            }
        }
        if !merged_outcomes.is_empty() {
            let _ = store.upsert_git_outcomes(&merged_outcomes);
        }

        let spend: f64 = s_list.iter().map(|s| s.total_cost_usd).sum();
        let active_ms: u64 = s_list.iter().map(|s| s.duration_active_ms).sum();
        let active_hours = active_ms as f64 / 3_600_000.0;
        let commits = merged_outcomes.len();
        let net_loc: u64 = merged_outcomes
            .iter()
            .map(|o| o.insertions.saturating_add(o.deletions))
            .sum();
        let distinct_prs: HashSet<u64> =
            merged_outcomes.iter().filter_map(|o| o.pr_number).collect();
        let merged_prs = distinct_prs.len();

        total_all_spend += spend;
        total_active_hours += active_hours;
        if is_git_repo {
            repos_scanned += 1;
            total_spend += spend;
            total_commits += commits;
            total_prs += merged_prs;
        }

        rows.push(RoiRow {
            repo_label: label.clone(),
            is_git_repo,
            sessions: s_list.len(),
            spend_usd: spend,
            active_hours,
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
            cost_per_hour: if active_hours > 0.0 {
                Some(spend / active_hours)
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
        repos_scanned,
        projects_total: rows.len(),
        total_spend_usd: total_spend,
        total_all_spend_usd: total_all_spend,
        total_active_hours,
        total_commits,
        total_merged_prs: total_prs,
        rows,
    })
}

fn canonical_git_common_dir(repo_path: &Path) -> Option<String> {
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

/// Parse `git log --numstat` commits falling inside `[since_ms, until_ms]` (+24h buffer).
pub fn scan_git_log(repo_root: &str, since_ms: i64, until_ms: i64) -> Vec<GitOutcome> {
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
    parse_git_numstat(repo_root, &String::from_utf8_lossy(&out.stdout))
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

fn fetch_merged_prs_parallel(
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
    fn merges_worktrees_into_single_roi_row() {
        use burnlog_core::config::{DiscoveryConfig, RepoEntry, UmbrellaConfig};
        use burnlog_core::{ProjectsManifest, SessionRecord};

        let dir = tempfile::tempdir().unwrap();
        let main_dir = dir.path().join("repo-main");
        let wt_dir = dir.path().join("repo-wt");
        std::fs::create_dir_all(&main_dir).unwrap();
        let main_str = main_dir.to_string_lossy().to_string();
        let wt_str = wt_dir.to_string_lossy().to_string();

        assert!(
            Command::new("git")
                .args(["-C", &main_str, "init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["-C", &main_str, "config", "user.name", "Test"])
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &main_str, "config", "user.email", "test@example.com"])
            .status()
            .unwrap();
        std::fs::write(main_dir.join("a.txt"), "one\n").unwrap();
        Command::new("git")
            .args(["-C", &main_str, "add", "a.txt"])
            .status()
            .unwrap();
        Command::new("git")
            .args(["-C", &main_str, "commit", "-q", "-m", "init"])
            .status()
            .unwrap();
        assert!(
            Command::new("git")
                .args([
                    "-C", &main_str, "worktree", "add", "-q", "-b", "feat", &wt_str
                ])
                .status()
                .unwrap()
                .success()
        );

        let manifest = ProjectsManifest {
            orgs: BTreeMap::new(),
            repos: vec![RepoEntry {
                org: "org-a".into(),
                product: "app".into(),
                repo: "app".into(),
                remotes: vec![],
                paths: vec![main_str.clone(), wt_str.clone()],
                names: vec![],
            }],
            umbrella: UmbrellaConfig::default(),
            discovery: DiscoveryConfig::default(),
            path_rules: vec![],
        };
        let resolver = ManifestResolver::new(manifest);
        let mut store = IndexStore::open_in_memory().unwrap();
        let make_session = |id: &str, cwd: &str, cost: f64| SessionRecord {
            session_key: format!("dev:claude:{id}"),
            device_id: "dev".into(),
            source: "claude".into(),
            native_id: id.into(),
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: Some(cwd.into()),
            org: None,
            project: None,
            repo: None,
            started_at_ms: 0,
            ended_at_ms: 0,
            duration_active_ms: 1000,
            total_cost_usd: cost,
            is_local_model: false,
            raw_extra_json: None,
        };
        store
            .upsert_parse_batch(&burnlog_core::ParseBatch {
                cursor: None,
                sessions: vec![
                    make_session("s1", &main_str, 12.5),
                    make_session("s2", &wt_str, 7.5),
                ],
                turns: vec![],
                tool_calls: vec![],
                replace_sessions: vec![],
            })
            .unwrap();

        let report = query_roi(&mut store, &resolver, &QueryFilter::default(), false).unwrap();
        assert_eq!(report.repos_scanned, 1);
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].repo_label, "org-a/app");
        assert_eq!(report.rows[0].sessions, 2);
        assert!((report.rows[0].spend_usd - 20.0).abs() < 1e-6);
        assert_eq!(report.rows[0].commits, 1);
        assert_eq!(report.total_commits, 1);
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
    fn includes_non_git_projects_with_active_hours_without_counting_as_git_repo() {
        use burnlog_core::config::{DiscoveryConfig, RepoEntry, UmbrellaConfig};
        use burnlog_core::{ProjectsManifest, SessionRecord};

        let dir = tempfile::tempdir().unwrap();
        let non_git_dir = dir.path().join("notes");
        std::fs::create_dir_all(&non_git_dir).unwrap();
        let non_git_str = non_git_dir.to_string_lossy().to_string();

        let manifest = ProjectsManifest {
            orgs: BTreeMap::new(),
            repos: vec![RepoEntry {
                org: "org-a".into(),
                product: "research".into(),
                repo: "notes".into(),
                remotes: vec![],
                paths: vec![non_git_str.clone()],
                names: vec![],
            }],
            umbrella: UmbrellaConfig::default(),
            discovery: DiscoveryConfig::default(),
            path_rules: vec![],
        };
        let resolver = ManifestResolver::new(manifest);
        let mut store = IndexStore::open_in_memory().unwrap();
        store
            .upsert_parse_batch(&burnlog_core::ParseBatch {
                cursor: None,
                sessions: vec![SessionRecord {
                    session_key: "dev:claude:n1".into(),
                    device_id: "dev".into(),
                    source: "claude".into(),
                    native_id: "n1".into(),
                    parent_session_key: None,
                    title_redacted: None,
                    cwd_primary: Some(non_git_str),
                    org: None,
                    project: None,
                    repo: None,
                    started_at_ms: 0,
                    ended_at_ms: 0,
                    duration_active_ms: 7_200_000,
                    total_cost_usd: 30.0,
                    is_local_model: false,
                    raw_extra_json: None,
                }],
                turns: vec![],
                tool_calls: vec![],
                replace_sessions: vec![],
            })
            .unwrap();

        let report = query_roi(&mut store, &resolver, &QueryFilter::default(), false).unwrap();
        assert_eq!(report.repos_scanned, 0);
        assert_eq!(report.projects_total, 1);
        assert!((report.total_spend_usd - 0.0).abs() < 1e-6);
        assert!((report.total_all_spend_usd - 30.0).abs() < 1e-6);
        assert!((report.total_active_hours - 2.0).abs() < 1e-6);
        assert_eq!(report.rows.len(), 1);
        assert!(!report.rows[0].is_git_repo);
        assert!((report.rows[0].active_hours - 2.0).abs() < 1e-6);
        assert_eq!(report.rows[0].cost_per_hour, Some(15.0));
        assert_eq!(report.rows[0].cost_per_commit, None);
    }
}
