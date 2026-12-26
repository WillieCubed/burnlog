//! Combined tracked non-git deliverables and inferred session artifact counts per project.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use burnlog_attribution::ManifestResolver;
use burnlog_core::{IndexStore, SessionRecord};
use serde::Serialize;

use crate::filter::QueryFilter;
use crate::rollups::{SqlTurnFilter, filtered_session_costs_by_model};
use crate::shared::filtered_deduped_sessions;

/// Tracked outcome entry returned from the local `outcomes` table.
#[derive(Debug, Clone, Serialize)]
pub struct OutcomeItem {
    pub id: String,
    pub project_key: String,
    pub kind: String,
    pub title: String,
    pub occurred_ms: i64,
    pub count: u64,
    pub source: String,
}

/// Per-project rollup combining tracked deliverables and inferred session artifacts.
#[derive(Debug, Clone, Serialize)]
pub struct ProjectOutcomesRow {
    pub project_key: String,
    pub org: String,
    pub repo: String,
    pub sessions: usize,
    pub spend_usd: f64,
    pub active_hours: f64,
    pub tracked_outcomes_count: u64,
    pub inferred_artifact_count: u64,
    pub tracked_by_kind: BTreeMap<String, u64>,
    pub cost_per_outcome: Option<f64>,
}

/// Cross-project outcomes summary combining `outcomes` records and inferred artifacts.
#[derive(Debug, Clone, Serialize)]
pub struct OutcomesReport {
    pub total_tracked_outcomes: u64,
    pub total_inferred_artifacts: u64,
    pub total_spend_usd: f64,
    pub by_kind: BTreeMap<String, u64>,
    pub projects: Vec<ProjectOutcomesRow>,
    pub recent_outcomes: Vec<OutcomeItem>,
}

#[derive(Default)]
struct ProjectAcc {
    org: String,
    repo: String,
    sessions: usize,
    spend_usd: f64,
    active_ms: u64,
    tracked_count: u64,
    inferred_artifacts: u64,
    by_kind: BTreeMap<String, u64>,
}

/// Combine local non-git deliverables recorded in `outcomes` with inferred session artifact
/// counts (`file_edit_write` calls and distinct recorded commit SHAs) per `org/repo`.
pub fn query_outcomes(
    store: &IndexStore,
    resolver: &ManifestResolver,
    filter: &QueryFilter,
) -> Result<OutcomesReport> {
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

    let by_key: HashMap<String, &SessionRecord> = sessions
        .iter()
        .map(|s| (s.session_key.clone(), s))
        .collect();
    let mut sess_to_project: HashMap<String, String> = HashMap::new();
    let mut projects: BTreeMap<String, ProjectAcc> = BTreeMap::new();
    let mut total_spend_usd = 0.0f64;

    for s in &sessions {
        let attr = resolver.resolve_session(s, &by_key);
        let project_key = format!("{}/{}", attr.org, attr.repo);
        sess_to_project.insert(s.session_key.clone(), project_key.clone());
        let entry = projects.entry(project_key).or_insert_with(|| ProjectAcc {
            org: attr.org.clone(),
            repo: attr.repo.clone(),
            ..Default::default()
        });
        entry.sessions += 1;
        entry.spend_usd += s.total_cost_usd;
        entry.active_ms = entry.active_ms.saturating_add(s.duration_active_ms);
        total_spend_usd += s.total_cost_usd;
    }

    // Count inferred artifacts from tool calls (`file_edit_write` edits and unique commits).
    let tf = SqlTurnFilter::from_query(filter);
    let sql = format!(
        "SELECT c.session_key, c.category, c.git_commit_sha
         FROM tool_calls c
         JOIN turns t ON t.session_key = c.session_key AND t.turn_id = c.turn_id
         JOIN sessions s ON s.session_key = t.session_key
         {}",
        tf.where_clause(false)
    );
    let mut stmt = store.conn().prepare(&sql)?;
    let mut seen_commits: HashSet<(String, String)> = HashSet::new();
    let mut total_inferred_artifacts = 0u64;
    for row in stmt.query_map(tf.params(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })? {
        let (sk, category, commit_sha) = row?;
        let Some(project_key) = sess_to_project.get(&sk) else {
            continue;
        };
        let entry = projects.get_mut(project_key).expect("project present");
        if category == "file_edit_write" {
            entry.inferred_artifacts = entry.inferred_artifacts.saturating_add(1);
            total_inferred_artifacts = total_inferred_artifacts.saturating_add(1);
        }
        if let Some(sha) = commit_sha.filter(|s| !s.is_empty())
            && seen_commits.insert((project_key.clone(), sha))
        {
            entry.inferred_artifacts = entry.inferred_artifacts.saturating_add(1);
            total_inferred_artifacts = total_inferred_artifacts.saturating_add(1);
        }
    }

    let (since_ms, until_ms) = filter.bounds_ms();
    let tracked = store.list_outcomes(None, since_ms, until_ms)?;
    let mut total_tracked_outcomes = 0u64;
    let mut by_kind: BTreeMap<String, u64> = BTreeMap::new();
    let mut recent_outcomes = Vec::with_capacity(tracked.len().min(50));

    for o in tracked {
        let (org, repo) = split_project_key(&o.project_key);
        let entry = projects
            .entry(o.project_key.clone())
            .or_insert_with(|| ProjectAcc {
                org,
                repo,
                ..Default::default()
            });
        entry.tracked_count = entry.tracked_count.saturating_add(o.count);
        *entry.by_kind.entry(o.kind.clone()).or_default() += o.count;
        *by_kind.entry(o.kind.clone()).or_default() += o.count;
        total_tracked_outcomes = total_tracked_outcomes.saturating_add(o.count);

        if recent_outcomes.len() < 50 {
            recent_outcomes.push(OutcomeItem {
                id: o.id,
                project_key: o.project_key,
                kind: o.kind,
                title: o.title,
                occurred_ms: o.occurred_ms,
                count: o.count,
                source: o.source,
            });
        }
    }

    let mut rows: Vec<ProjectOutcomesRow> = projects
        .into_iter()
        .map(|(project_key, acc)| ProjectOutcomesRow {
            project_key,
            org: acc.org,
            repo: acc.repo,
            sessions: acc.sessions,
            spend_usd: acc.spend_usd,
            active_hours: acc.active_ms as f64 / 3_600_000.0,
            tracked_outcomes_count: acc.tracked_count,
            inferred_artifact_count: acc.inferred_artifacts,
            tracked_by_kind: acc.by_kind,
            cost_per_outcome: if acc.tracked_count > 0 {
                Some(acc.spend_usd / acc.tracked_count as f64)
            } else {
                None
            },
        })
        .collect();
    rows.sort_by(|a, b| {
        b.spend_usd
            .partial_cmp(&a.spend_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.tracked_outcomes_count.cmp(&a.tracked_outcomes_count))
            .then_with(|| a.project_key.cmp(&b.project_key))
    });

    Ok(OutcomesReport {
        total_tracked_outcomes,
        total_inferred_artifacts,
        total_spend_usd,
        by_kind,
        projects: rows,
        recent_outcomes,
    })
}

fn split_project_key(key: &str) -> (String, String) {
    if let Some((org, repo)) = key.split_once('/') {
        (org.to_string(), repo.to_string())
    } else {
        ("unmapped".to_string(), key.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::config::{DiscoveryConfig, RepoEntry, UmbrellaConfig};
    use burnlog_core::{
        OutcomeRecord, ParseBatch, ProjectsManifest, TokenCounts, ToolCallRecord, TurnRecord,
    };
    use chrono::TimeZone;

    fn ts(y: i32, m: u32, d: u32) -> i64 {
        chrono::Utc
            .with_ymd_and_hms(y, m, d, 12, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn combines_tracked_outcomes_and_inferred_artifacts() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let t_ms = ts(2026, 11, 10);
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![SessionRecord {
                    session_key: "dev-a:claude:s1".into(),
                    device_id: "dev-a".into(),
                    source: "claude".into(),
                    native_id: "s1".into(),
                    parent_session_key: None,
                    title_redacted: None,
                    cwd_primary: Some("~/Projects/org-a/repo-a".into()),
                    org: None,
                    project: None,
                    repo: None,
                    started_at_ms: t_ms,
                    ended_at_ms: t_ms + 3_600_000,
                    duration_active_ms: 3_600_000,
                    total_cost_usd: 20.0,
                    is_local_model: false,
                    raw_extra_json: None,
                    work_mode: None,
                    user_prompts: 4,
                }],
                turns: vec![TurnRecord {
                    session_key: "dev-a:claude:s1".into(),
                    turn_id: "t1".into(),
                    parent_turn_id: None,
                    model: "model-a".into(),
                    timestamp_ms: t_ms,
                    cwd: Some("~/Projects/org-a/repo-a".into()),
                    tokens: TokenCounts {
                        input: 500,
                        output: 200,
                        ..Default::default()
                    },
                    cost_usd: 20.0,
                    is_unpriced: false,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: None,
                }],
                tool_calls: vec![
                    ToolCallRecord {
                        session_key: "dev-a:claude:s1".into(),
                        turn_id: "t1".into(),
                        call_id: "c1".into(),
                        tool_name: "Edit".into(),
                        category: "file_edit_write".into(),
                        timestamp_ms: t_ms,
                        duration_ms: None,
                        input_bytes: 0,
                        output_bytes: 100,
                        image_bytes: 0,
                        est_injected_tokens: 25,
                        is_error: false,
                        is_ci_poll: false,
                        is_ci_log: false,
                        is_sleep_wait: false,
                        git_commit_sha: Some("abc123".into()),
                    },
                    ToolCallRecord {
                        session_key: "dev-a:claude:s1".into(),
                        turn_id: "t1".into(),
                        call_id: "c2".into(),
                        tool_name: "Bash".into(),
                        category: "git_and_pr".into(),
                        timestamp_ms: t_ms,
                        duration_ms: None,
                        input_bytes: 0,
                        output_bytes: 50,
                        image_bytes: 0,
                        est_injected_tokens: 12,
                        is_error: false,
                        is_ci_poll: false,
                        is_ci_log: false,
                        is_sleep_wait: false,
                        // Duplicate commit SHA must only be counted once.
                        git_commit_sha: Some("abc123".into()),
                    },
                ],
                ..Default::default()
            })
            .unwrap();

        store
            .insert_outcome(&OutcomeRecord {
                id: "out-1".into(),
                project_key: "org-a/repo-a".into(),
                kind: "doc".into(),
                title: "Architecture spec".into(),
                occurred_ms: t_ms,
                count: 2,
                source: "manual".into(),
                metadata: None,
            })
            .unwrap();
        store
            .insert_outcome(&OutcomeRecord {
                id: "out-2".into(),
                project_key: "org-b/notes".into(),
                kind: "memo".into(),
                title: "Research brief".into(),
                occurred_ms: t_ms,
                count: 1,
                source: "manual".into(),
                metadata: None,
            })
            .unwrap();

        let manifest = ProjectsManifest {
            orgs: BTreeMap::new(),
            repos: vec![RepoEntry {
                org: "org-a".into(),
                product: "prod-a".into(),
                repo: "repo-a".into(),
                remotes: vec![],
                paths: vec!["~/Projects/org-a/repo-a".into()],
                names: vec![],
            }],
            umbrella: UmbrellaConfig::default(),
            discovery: DiscoveryConfig::default(),
            path_rules: vec![],
        };
        let resolver = ManifestResolver::new(manifest);
        let report = query_outcomes(
            &store,
            &resolver,
            &QueryFilter {
                since: Some("2026-11-09".into()),
                until: Some("2026-11-11".into()),
                ..QueryFilter::default()
            },
        )
        .unwrap();

        assert_eq!(report.total_tracked_outcomes, 3);
        // 1 file_edit_write + 1 unique commit SHA
        assert_eq!(report.total_inferred_artifacts, 2);
        assert!((report.total_spend_usd - 20.0).abs() < 1e-6);
        assert_eq!(report.by_kind.get("doc"), Some(&2));
        assert_eq!(report.by_kind.get("memo"), Some(&1));
        assert_eq!(report.projects.len(), 2);

        let proj_a = &report.projects[0];
        assert_eq!(proj_a.project_key, "org-a/repo-a");
        assert_eq!(proj_a.tracked_outcomes_count, 2);
        assert_eq!(proj_a.inferred_artifact_count, 2);
        assert_eq!(proj_a.cost_per_outcome, Some(10.0));

        let proj_b = &report.projects[1];
        assert_eq!(proj_b.project_key, "org-b/notes");
        assert_eq!(proj_b.sessions, 0);
        assert_eq!(proj_b.tracked_outcomes_count, 1);
    }
}
