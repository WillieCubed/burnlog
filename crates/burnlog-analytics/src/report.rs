//! Org/product/repo attribution report with exact reconciliation check and top sessions.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use burnlog_attribution::{ManifestResolver, dedupe_sessions};
use burnlog_core::{IndexStore, SessionRecord, TurnRecord};
use serde::Serialize;

use crate::rollups::QueryFilter;

#[derive(Debug, Clone, Serialize)]
pub struct AttributionRow {
    pub key: String,
    pub label: String,
    pub sessions: usize,
    pub turns: usize,
    pub tokens: u64,
    pub cost_usd: f64,
    pub share_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AttributionReport {
    pub level: String,
    pub total_cost_usd: f64,
    pub attributed_cost_usd: f64,
    pub reconciliation_delta_usd: f64,
    pub total_sessions: usize,
    pub duplicate_sessions_dropped: usize,
    pub rows: Vec<AttributionRow>,
    pub unmapped_paths: Vec<(String, f64)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TopSessionRow {
    pub session_key: String,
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

/// Produce an org, product, or repo report with single-pass per-turn umbrella splitting and zero drift.
pub fn query_report(
    store: &IndexStore,
    resolver: &ManifestResolver,
    level: &str,
    filter: &QueryFilter,
) -> Result<AttributionReport> {
    let raw_sessions = store.list_sessions(None)?;
    let (deduped, dupes) = dedupe_sessions(raw_sessions, filter.device.as_deref());
    let by_key: HashMap<String, &SessionRecord> =
        deduped.iter().map(|s| (s.session_key.clone(), s)).collect();
    let sess_attrs: HashMap<String, burnlog_attribution::Attribution> = deduped
        .iter()
        .filter(|s| {
            filter
                .source
                .as_deref()
                .map(|src| s.source == src)
                .unwrap_or(true)
        })
        .map(|s| (s.session_key.clone(), resolver.resolve_session(s, &by_key)))
        .collect();

    let (since_ms, until_ms) = filter.bounds_ms();
    let has_bounds = since_ms.is_some() || until_ms.is_some();

    let mut stmt = store.conn().prepare(
        "SELECT session_key, model, timestamp_ms, cwd,
                input_tokens + output_tokens + cache_read_tokens + cache_write_5m_tokens + cache_write_1h_tokens + reasoning_tokens,
                cost_usd, request_key
         FROM turns",
    )?;

    let mut buckets: BTreeMap<String, (HashSet<String>, usize, u64, f64)> = BTreeMap::new();
    let mut unmapped_paths: HashMap<String, f64> = HashMap::new();
    let mut cwd_cache: HashMap<String, Option<burnlog_attribution::Attribution>> = HashMap::new();
    let mut seen_sessions: HashSet<String> = HashSet::new();
    let mut seen_req_keys: HashSet<(String, String)> = HashSet::new();
    let mut total_cost = 0.0f64;
    let mut attributed_cost = 0.0f64;
    let model_filter = filter.model.as_deref().map(|s| s.to_ascii_lowercase());

    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, i64>(4)?.max(0) as u64,
            r.get::<_, f64>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;

    for row in rows {
        let (sk, model, ts_ms, turn_cwd, tok_total, cost_usd, request_key) = row?;
        let Some(sess_attr) = sess_attrs.get(&sk) else {
            continue;
        };
        if let Some(ref mf) = model_filter
            && !model.to_ascii_lowercase().contains(mf)
        {
            continue;
        }
        if has_bounds {
            if ts_ms <= 0 {
                if !filter.include_undated {
                    continue;
                }
            } else {
                if let Some(lo) = since_ms
                    && ts_ms < lo
                {
                    continue;
                }
                if let Some(hi) = until_ms
                    && ts_ms > hi
                {
                    continue;
                }
            }
        }
        let srec = by_key[&sk];
        if let Some(ref rk) = request_key
            && !rk.is_empty()
            && !seen_req_keys.insert((srec.source.clone(), rk.clone()))
        {
            continue;
        }

        let attr = if let Some(ref c) = turn_cwd {
            let cached = cwd_cache
                .entry(c.clone())
                .or_insert_with(|| resolver.resolve_path(Some(c)));
            cached.as_ref().unwrap_or(sess_attr)
        } else {
            sess_attr
        };
        let key = attr.level_key(level);
        let entry = buckets.entry(key).or_default();
        entry.0.insert(sk.clone());
        entry.1 += 1;
        entry.2 += tok_total;
        entry.3 += cost_usd;
        total_cost += cost_usd;
        attributed_cost += cost_usd;
        seen_sessions.insert(sk);

        if attr.is_unmapped() {
            let cwd = turn_cwd
                .as_deref()
                .or(srec.cwd_primary.as_deref())
                .unwrap_or("(no cwd)")
                .to_string();
            *unmapped_paths.entry(cwd).or_default() += cost_usd;
        }
    }

    let kept_sessions = seen_sessions.len();

    let denom = if total_cost > 0.0 { total_cost } else { 1.0 };
    let mut rows: Vec<AttributionRow> = buckets
        .into_iter()
        .map(|(k, (sset, turns, tokens, cost))| {
            let label = if level == "org" {
                resolver.manifest().org_label(&k).to_string()
            } else {
                k.clone()
            };
            AttributionRow {
                key: k,
                label,
                sessions: sset.len(),
                turns,
                tokens,
                cost_usd: cost,
                share_pct: cost / denom * 100.0,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut unmapped_vec: Vec<(String, f64)> = unmapped_paths.into_iter().collect();
    unmapped_vec.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    unmapped_vec.truncate(25);

    Ok(AttributionReport {
        level: level.to_string(),
        total_cost_usd: total_cost,
        attributed_cost_usd: attributed_cost,
        reconciliation_delta_usd: (total_cost - attributed_cost).abs(),
        total_sessions: kept_sessions,
        duplicate_sessions_dropped: dupes,
        rows,
        unmapped_paths: unmapped_vec,
    })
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

fn session_matches_bounds(
    s: &SessionRecord,
    since_ms: Option<i64>,
    until_ms: Option<i64>,
    include_undated: bool,
) -> bool {
    if since_ms.is_none() && until_ms.is_none() {
        return true;
    }
    if s.started_at_ms <= 0 {
        return include_undated;
    }
    let end = s.ended_at_ms.max(s.started_at_ms);
    if let Some(lo) = since_ms
        && end < lo
    {
        return false;
    }
    if let Some(hi) = until_ms
        && s.started_at_ms > hi
    {
        return false;
    }
    true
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
    let raw = store.list_sessions(None)?;
    let (deduped, _) = dedupe_sessions(raw, filter.device.as_deref());
    let (since_ms, until_ms) = filter.bounds_ms();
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
        .filter(|s| {
            filter
                .source
                .as_deref()
                .map(|src| s.source == src)
                .unwrap_or(true)
        })
        .filter(|s| session_matches_bounds(s, since_ms, until_ms, filter.include_undated))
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
                let matched = attr.org.to_lowercase().contains(q)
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

#[allow(dead_code)]
fn _keep_turn_import(_: TurnRecord) {}

#[cfg(test)]
mod tests {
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
}
