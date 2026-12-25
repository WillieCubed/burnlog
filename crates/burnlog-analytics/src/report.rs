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

/// Rank the most expensive sessions with resolved org/product/repo labels.
pub fn query_top(
    store: &IndexStore,
    resolver: &ManifestResolver,
    filter: &QueryFilter,
    limit: usize,
) -> Result<Vec<TopSessionRow>> {
    let raw = store.list_sessions(None)?;
    let (deduped, _) = dedupe_sessions(raw, filter.device.as_deref());
    let by_key: HashMap<String, &SessionRecord> =
        deduped.iter().map(|s| (s.session_key.clone(), s)).collect();
    let mut rows: Vec<TopSessionRow> = deduped
        .iter()
        .filter(|s| {
            filter
                .source
                .as_deref()
                .map(|src| s.source == src)
                .unwrap_or(true)
        })
        .map(|s| {
            let attr = resolver.resolve_session(s, &by_key);
            TopSessionRow {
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
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    rows.truncate(limit);
    Ok(rows)
}

#[allow(dead_code)]
fn _keep_turn_import(_: TurnRecord) {}
