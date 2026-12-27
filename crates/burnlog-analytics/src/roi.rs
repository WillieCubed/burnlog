//! Outcome-normalized spend joined with local `git log` commits and optional `gh` merged PRs.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use burnlog_attribution::ManifestResolver;
use burnlog_core::{IndexStore, SessionRecord, expand_home, local_home};
use serde::Serialize;

use crate::filter::QueryFilter;
use crate::git::{
    canonical_git_common_dir, fetch_merged_prs_parallel, main_checkout, scan_git_logs_parallel,
};
pub use crate::git::{parse_pr_number_from_subject, scan_git_log};
use crate::rollups::filtered_session_costs_by_model;
use crate::shared::filtered_deduped_sessions;

#[derive(Debug, Clone, Serialize)]
pub struct RoiRow {
    pub repo_label: String,
    pub is_git_repo: bool,
    pub sessions: usize,
    pub messages: u64,
    pub spend_usd: f64,
    pub active_hours: f64,
    pub commits: usize,
    pub merged_prs: usize,
    pub net_loc: u64,
    pub cost_per_commit: Option<f64>,
    pub cost_per_100_loc: Option<f64>,
    pub cost_per_merged_pr: Option<f64>,
    pub cost_per_hour: Option<f64>,
    pub cost_per_message: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoiReport {
    pub repos_scanned: usize,
    pub projects_total: usize,
    pub total_spend_usd: f64,
    pub total_all_spend_usd: f64,
    pub total_active_hours: f64,
    pub total_messages: u64,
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
    let mut sessions = filtered_deduped_sessions(store, filter)?;
    let allowed_sessions: HashSet<String> =
        sessions.iter().map(|s| s.session_key.clone()).collect();
    if let Some(model_costs) = filtered_session_costs_by_model(store, filter, &allowed_sessions)? {
        sessions.retain_mut(|s| {
            let Some(&cost) = model_costs.get(&s.session_key) else {
                return false;
            };
            s.total_cost_usd = cost;
            true
        });
    }
    let (since_ms, until_ms) = filter.bounds_ms();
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
        // Worktrees can have different commits checked out and sessions arrive in no fixed order,
        // so the checkout to count from cannot depend on which session is seen first.
        let root = main_checkout(&common_dir).unwrap_or(expanded);
        entry
            .1
            .entry(common_dir)
            .and_modify(|current| {
                if root < *current {
                    current.clone_from(&root);
                }
            })
            .or_insert(root);
    }

    // Compute clamped `[scan_since, scan_until]` per repo group and scan unique git jobs in parallel.
    let mut group_bounds: HashMap<String, (i64, i64)> = HashMap::new();
    let mut unique_scan_jobs: BTreeSet<(String, i64, i64)> = BTreeSet::new();
    let mut unique_roots: BTreeSet<String> = BTreeSet::new();
    for (label, (s_list, common_dirs)) in &repo_groups {
        let (scan_since, scan_until) = clamp_scan_bounds(s_list, since_ms, until_ms);
        group_bounds.insert(label.clone(), (scan_since, scan_until));
        for repo_root in common_dirs.values() {
            unique_scan_jobs.insert((repo_root.clone(), scan_since, scan_until));
            unique_roots.insert(repo_root.clone());
        }
    }
    let scan_jobs: Vec<(String, i64, i64)> = unique_scan_jobs.into_iter().collect();
    let scanned_logs = scan_git_logs_parallel(&scan_jobs);

    let cached_prs = store.load_cached_pr_numbers().unwrap_or_default();
    let fetched_prs = if with_prs {
        let roots: Vec<String> = unique_roots.into_iter().collect();
        fetch_merged_prs_parallel(&roots)
    } else {
        HashMap::new()
    };

    let mut rows = Vec::new();
    let mut repos_scanned = 0usize;
    let mut total_spend = 0.0f64;
    let mut total_all_spend = 0.0f64;
    let mut total_active_hours = 0.0f64;
    let mut total_messages = 0u64;
    let mut total_commits = 0usize;
    let mut total_prs = 0usize;

    for (label, (s_list, common_dirs)) in &repo_groups {
        let is_git_repo = !common_dirs.is_empty();
        let (scan_since, scan_until) = group_bounds[label];
        let mut seen_commits = HashSet::new();
        let mut merged_outcomes = Vec::new();
        for repo_root in common_dirs.values() {
            let mut outcomes = scanned_logs
                .get(&(repo_root.clone(), scan_since, scan_until))
                .cloned()
                .unwrap_or_default();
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
        let messages: u64 = s_list.iter().map(|s| s.user_prompts).sum();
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
        total_messages = total_messages.saturating_add(messages);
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
            messages,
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
            cost_per_message: if messages > 0 {
                Some(spend / messages as f64)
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
        total_messages,
        total_commits,
        total_merged_prs: total_prs,
        rows,
    })
}

fn clamp_scan_bounds(
    sessions: &[&SessionRecord],
    since_ms: Option<i64>,
    until_ms: Option<i64>,
) -> (i64, i64) {
    let raw_min = sessions
        .iter()
        .map(|s| s.started_at_ms)
        .filter(|t| *t > 0)
        .min()
        .unwrap_or(0);
    let raw_max = sessions
        .iter()
        .map(|s| s.ended_at_ms.max(s.started_at_ms))
        .filter(|t| *t > 0)
        .max()
        .unwrap_or(0);
    let scan_since = match (raw_min, since_ms) {
        (0, Some(lo)) => lo,
        (r, Some(lo)) => r.max(lo),
        (r, None) => r,
    };
    let scan_until = match (raw_max, until_ms) {
        (0, Some(hi)) => hi,
        (r, Some(hi)) => r.min(hi),
        (r, None) => r,
    };
    if scan_since > 0 && scan_until > 0 && scan_since > scan_until {
        (scan_until, scan_until)
    } else {
        (scan_since, scan_until)
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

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
            work_mode: None,
            user_prompts: 0,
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

        std::fs::write(wt_dir.join("b.txt"), "two\n").unwrap();
        for args in [
            &["add", "b.txt"][..],
            &["commit", "-q", "-m", "only on the worktree"][..],
        ] {
            assert!(
                Command::new("git")
                    .args(["-C", &wt_str])
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        for _ in 0..12 {
            let report = query_roi(&mut store, &resolver, &QueryFilter::default(), false).unwrap();
            assert_eq!(report.rows[0].commits, 1);
        }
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
                    work_mode: None,
                    user_prompts: 0,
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

    #[test]
    fn keeps_zero_end_sessions_in_bounds_and_clamps_git_scan_window() {
        use burnlog_core::config::{DiscoveryConfig, RepoEntry, UmbrellaConfig};
        use burnlog_core::{ProjectsManifest, SessionRecord};
        use chrono::TimeZone;

        let ts = |y: i32, m: u32, d: u32| -> i64 {
            chrono::Utc
                .with_ymd_and_hms(y, m, d, 12, 0, 0)
                .single()
                .unwrap()
                .timestamp_millis()
        };

        let dir = tempfile::tempdir().unwrap();
        let non_git = dir.path().join("notes");
        std::fs::create_dir_all(&non_git).unwrap();
        let non_git_str = non_git.to_string_lossy().to_string();

        let manifest = ProjectsManifest {
            orgs: BTreeMap::new(),
            repos: vec![RepoEntry {
                org: "org-a".into(),
                product: "app".into(),
                repo: "app".into(),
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
        let open_session = SessionRecord {
            session_key: "dev:claude:open".into(),
            device_id: "dev".into(),
            source: "claude".into(),
            native_id: "open".into(),
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: Some(non_git_str),
            org: None,
            project: None,
            repo: None,
            started_at_ms: ts(2026, 11, 10),
            ended_at_ms: 0,
            duration_active_ms: 3_600_000,
            total_cost_usd: 15.0,
            is_local_model: false,
            raw_extra_json: None,
            work_mode: None,
            user_prompts: 0,
        };
        store
            .upsert_parse_batch(&burnlog_core::ParseBatch {
                sessions: vec![open_session.clone()],
                ..Default::default()
            })
            .unwrap();

        let filter = QueryFilter {
            since: Some("2026-11-09".into()),
            until: Some("2026-11-11".into()),
            ..QueryFilter::default()
        };
        let report = query_roi(&mut store, &resolver, &filter, false).unwrap();
        assert_eq!(report.projects_total, 1);
        assert!((report.total_all_spend_usd - 15.0).abs() < 1e-6);

        // Verify scan window clamping handles ended_at_ms == 0 and tight filter bounds.
        assert_eq!(
            clamp_scan_bounds(
                &[&open_session],
                Some(ts(2026, 11, 9)),
                Some(ts(2026, 11, 11))
            ),
            (ts(2026, 11, 10), ts(2026, 11, 10))
        );
        let wide = SessionRecord {
            started_at_ms: ts(2026, 1, 1),
            ended_at_ms: ts(2026, 12, 31),
            ..open_session
        };
        assert_eq!(
            clamp_scan_bounds(&[&wide], Some(ts(2026, 11, 1)), Some(ts(2026, 11, 30))),
            (ts(2026, 11, 1), ts(2026, 11, 30))
        );
    }
}
