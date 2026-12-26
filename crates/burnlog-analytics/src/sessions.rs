//! Deduplicated session listing, filtering, sorting, and pagination.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use burnlog_attribution::ManifestResolver;
use burnlog_core::{IndexStore, SessionRecord};
use serde::Serialize;

use crate::filter::QueryFilter;
use crate::rollups::filtered_session_costs_by_model;
use crate::shared::filtered_deduped_sessions;

#[derive(Debug, Clone, Serialize)]
pub struct TopSessionRow {
    pub session_key: String,
    /// Title the agent app saved, when it saved one.
    pub title: Option<String>,
    pub source: String,
    pub device_id: String,
    pub org: String,
    pub product: String,
    pub repo: String,
    pub cwd: Option<String>,
    pub started_at_ms: i64,
    pub duration_active_ms: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone)]
pub struct SessionsQuery {
    pub org: Option<String>,
    pub q: Option<String>,
    pub sort: String,
    pub dir: String,
    pub offset: usize,
    pub limit: usize,
}

impl Default for SessionsQuery {
    fn default() -> Self {
        Self {
            org: None,
            q: None,
            sort: "cost".to_string(),
            dir: "desc".to_string(),
            offset: 0,
            limit: 50,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionsPage {
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
    pub rows: Vec<TopSessionRow>,
}

/// Rank the most expensive sessions with resolved org/product/repo labels.
pub fn query_top(
    store: &IndexStore,
    resolver: &ManifestResolver,
    filter: &QueryFilter,
    limit: usize,
) -> Result<Vec<TopSessionRow>> {
    let page = query_sessions_page(
        store,
        resolver,
        filter,
        &SessionsQuery {
            limit,
            ..SessionsQuery::default()
        },
    )?;
    Ok(page.rows)
}

/// Query deduplicated sessions with date bounds, org filter, substring search, sorting, and paging.
pub fn query_sessions_page(
    store: &IndexStore,
    resolver: &ManifestResolver,
    filter: &QueryFilter,
    params: &SessionsQuery,
) -> Result<SessionsPage> {
    let mut deduped = filtered_deduped_sessions(store, filter)?;
    let allowed_sessions: HashSet<String> = deduped.iter().map(|s| s.session_key.clone()).collect();
    if let Some(model_costs) = filtered_session_costs_by_model(store, filter, &allowed_sessions)? {
        deduped.retain_mut(|s| {
            let Some(&cost) = model_costs.get(&s.session_key) else {
                return false;
            };
            s.total_cost_usd = cost;
            true
        });
    }
    let by_key: HashMap<String, &SessionRecord> =
        deduped.iter().map(|s| (s.session_key.clone(), s)).collect();

    let org_filter = params
        .org
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let needle = params
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);

    let mut rows: Vec<TopSessionRow> = deduped
        .iter()
        .filter_map(|s| {
            let attr = resolver.resolve_session(s, &by_key);
            if let Some(ref target_org) = org_filter
                && attr.org.to_lowercase() != *target_org
            {
                return None;
            }
            if let Some(ref q) = needle {
                let org_label = resolver.manifest().org_label(&attr.org);
                let cwd = s.cwd_primary.as_deref().unwrap_or("");
                let title = s.title_redacted.as_deref().unwrap_or("");
                let matched = title.to_lowercase().contains(q)
                    || attr.org.to_lowercase().contains(q)
                    || org_label.to_lowercase().contains(q)
                    || attr.product.to_lowercase().contains(q)
                    || attr.repo.to_lowercase().contains(q)
                    || s.source.to_lowercase().contains(q)
                    || s.device_id.to_lowercase().contains(q)
                    || cwd.to_lowercase().contains(q)
                    || s.session_key.to_lowercase().contains(q);
                if !matched {
                    return None;
                }
            }
            Some(TopSessionRow {
                session_key: s.session_key.clone(),
                title: s.title_redacted.clone(),
                source: s.source.clone(),
                device_id: s.device_id.clone(),
                org: attr.org,
                product: attr.product,
                repo: attr.repo,
                cwd: s.cwd_primary.clone(),
                started_at_ms: s.started_at_ms,
                duration_active_ms: s.duration_active_ms,
                cost_usd: s.total_cost_usd,
            })
        })
        .collect();

    let asc = params.dir.eq_ignore_ascii_case("asc");
    let sort_key = params.sort.as_str();
    rows.sort_by(|a, b| {
        let ord = match sort_key {
            "recent" => a.started_at_ms.cmp(&b.started_at_ms),
            "active" => a.duration_active_ms.cmp(&b.duration_active_ms),
            "agent" => a.source.cmp(&b.source),
            "project" => {
                (a.org.as_str(), a.product.as_str()).cmp(&(b.org.as_str(), b.product.as_str()))
            }
            _ => a
                .cost_usd
                .partial_cmp(&b.cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal),
        };
        let directed = if asc { ord } else { ord.reverse() };
        directed
            .then_with(|| {
                b.cost_usd
                    .partial_cmp(&a.cost_usd)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.session_key.cmp(&b.session_key))
    });

    let total = rows.len();
    let limit = params.limit.clamp(1, 200);
    let offset = params.offset.min(total);
    let end = (offset + limit).min(total);
    let has_more = end < total;
    let page_rows = rows.into_iter().skip(offset).take(end - offset).collect();

    Ok(SessionsPage {
        total,
        offset,
        limit,
        has_more,
        rows: page_rows,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use burnlog_core::config::{DiscoveryConfig, OrgEntry, RepoEntry, UmbrellaConfig};
    use burnlog_core::{ParseBatch, ProjectsManifest};
    use chrono::TimeZone;

    fn ts(y: i32, m: u32, d: u32, h: u32) -> i64 {
        chrono::Utc
            .with_ymd_and_hms(y, m, d, h, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis()
    }

    fn seed_store() -> (IndexStore, ManifestResolver) {
        let mut store = IndexStore::open_in_memory().unwrap();
        let sessions = vec![
            SessionRecord {
                session_key: "dev1:claude:s1".into(),
                device_id: "dev1".into(),
                source: "claude".into(),
                native_id: "s1".into(),
                parent_session_key: None,
                title_redacted: None,
                cwd_primary: Some("~/Projects/acme/alpha".into()),
                org: None,
                project: None,
                repo: None,
                started_at_ms: ts(2026, 11, 20, 10),
                ended_at_ms: ts(2026, 11, 20, 12),
                duration_active_ms: 7_200_000,
                total_cost_usd: 120.0,
                is_local_model: false,
                raw_extra_json: None,
                work_mode: None,
                user_prompts: 0,
            },
            SessionRecord {
                session_key: "dev1:codex:s2".into(),
                device_id: "dev1".into(),
                source: "codex".into(),
                native_id: "s2".into(),
                parent_session_key: None,
                title_redacted: None,
                cwd_primary: Some("~/Projects/acme/beta".into()),
                org: None,
                project: None,
                repo: None,
                started_at_ms: ts(2026, 11, 27, 9),
                ended_at_ms: ts(2026, 11, 27, 10),
                duration_active_ms: 3_600_000,
                total_cost_usd: 45.0,
                is_local_model: false,
                raw_extra_json: None,
                work_mode: None,
                user_prompts: 0,
            },
            SessionRecord {
                session_key: "dev1:gemini:s3".into(),
                device_id: "dev1".into(),
                source: "gemini".into(),
                native_id: "s3".into(),
                parent_session_key: None,
                title_redacted: None,
                cwd_primary: Some("~/Projects/other/gamma".into()),
                org: None,
                project: None,
                repo: None,
                started_at_ms: ts(2026, 12, 1, 14),
                ended_at_ms: ts(2026, 12, 1, 15),
                duration_active_ms: 1_800_000,
                total_cost_usd: 10.0,
                is_local_model: false,
                raw_extra_json: None,
                work_mode: None,
                user_prompts: 0,
            },
        ];
        store
            .upsert_parse_batch(&ParseBatch {
                sessions,
                ..Default::default()
            })
            .unwrap();
        let mut orgs = BTreeMap::new();
        orgs.insert(
            "acme".into(),
            OrgEntry {
                label: Some("Acme Labs".into()),
            },
        );
        let manifest = ProjectsManifest {
            orgs,
            repos: vec![
                RepoEntry {
                    org: "acme".into(),
                    product: "alpha".into(),
                    repo: "alpha-web".into(),
                    remotes: vec![],
                    paths: vec!["~/Projects/acme/alpha".into()],
                    names: vec![],
                },
                RepoEntry {
                    org: "acme".into(),
                    product: "beta".into(),
                    repo: "beta-api".into(),
                    remotes: vec![],
                    paths: vec!["~/Projects/acme/beta".into()],
                    names: vec![],
                },
            ],
            umbrella: UmbrellaConfig::default(),
            discovery: DiscoveryConfig::default(),
            path_rules: vec![],
        };
        (store, ManifestResolver::new(manifest))
    }

    #[test]
    fn filters_sessions_by_date_org_and_search() {
        let (store, resolver) = seed_store();
        let single_day = QueryFilter {
            since: Some("2026-11-27".into()),
            until: Some("2026-11-27".into()),
            ..QueryFilter::default()
        };
        let p =
            query_sessions_page(&store, &resolver, &single_day, &SessionsQuery::default()).unwrap();
        assert_eq!(p.total, 1);
        assert_eq!(p.rows[0].session_key, "dev1:codex:s2");

        let by_org = query_sessions_page(
            &store,
            &resolver,
            &QueryFilter::default(),
            &SessionsQuery {
                org: Some("acme".into()),
                ..SessionsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(by_org.total, 2);

        let by_org_label = query_sessions_page(
            &store,
            &resolver,
            &QueryFilter::default(),
            &SessionsQuery {
                q: Some("acme labs".into()),
                ..SessionsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(by_org_label.total, 2);

        let by_repo = query_sessions_page(
            &store,
            &resolver,
            &QueryFilter::default(),
            &SessionsQuery {
                q: Some("beta-api".into()),
                ..SessionsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(by_repo.total, 1);
        assert_eq!(by_repo.rows[0].session_key, "dev1:codex:s2");
    }

    #[test]
    fn sorts_and_paginates_sessions_deterministically() {
        let (store, resolver) = seed_store();
        let recent = query_sessions_page(
            &store,
            &resolver,
            &QueryFilter::default(),
            &SessionsQuery {
                sort: "recent".into(),
                dir: "desc".into(),
                offset: 0,
                limit: 2,
                ..SessionsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(recent.total, 3);
        assert!(recent.has_more);
        assert_eq!(recent.rows.len(), 2);
        assert_eq!(recent.rows[0].session_key, "dev1:gemini:s3");
        assert_eq!(recent.rows[1].session_key, "dev1:codex:s2");

        let page2 = query_sessions_page(
            &store,
            &resolver,
            &QueryFilter::default(),
            &SessionsQuery {
                sort: "recent".into(),
                dir: "desc".into(),
                offset: 2,
                limit: 2,
                ..SessionsQuery::default()
            },
        )
        .unwrap();
        assert!(!page2.has_more);
        assert_eq!(page2.rows.len(), 1);
        assert_eq!(page2.rows[0].session_key, "dev1:claude:s1");
    }

    #[test]
    fn filters_sessions_by_model_with_request_dedup() {
        use burnlog_core::{TokenCounts, TurnRecord};

        let (mut store, resolver) = seed_store();
        let make_turn =
            |sk: &str, tid: &str, model: &str, ts_ms: i64, cost: f64, rk: Option<&str>| {
                TurnRecord {
                    session_key: sk.into(),
                    turn_id: tid.into(),
                    parent_turn_id: None,
                    model: model.into(),
                    timestamp_ms: ts_ms,
                    cwd: None,
                    tokens: TokenCounts::default(),
                    cost_usd: cost,
                    is_unpriced: false,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: rk.map(str::to_string),
                }
            };
        store
            .upsert_parse_batch(&ParseBatch {
                turns: vec![
                    make_turn(
                        "dev1:claude:s1",
                        "t1",
                        "claude-opus",
                        ts(2026, 11, 20, 10),
                        100.0,
                        Some("r1"),
                    ),
                    make_turn(
                        "dev1:claude:s1",
                        "t2",
                        "claude-haiku",
                        ts(2026, 11, 20, 11),
                        20.0,
                        Some("r2"),
                    ),
                    make_turn(
                        "dev1:codex:s2",
                        "t1",
                        "gpt-5",
                        ts(2026, 11, 27, 9),
                        45.0,
                        None,
                    ),
                ],
                ..Default::default()
            })
            .unwrap();

        let page = query_sessions_page(
            &store,
            &resolver,
            &QueryFilter {
                model: Some("opus".into()),
                ..QueryFilter::default()
            },
            &SessionsQuery::default(),
        )
        .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.rows[0].session_key, "dev1:claude:s1");
        assert!((page.rows[0].cost_usd - 100.0).abs() < 1e-6);
    }
}
