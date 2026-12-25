//! Single-pass SQLite tool-call spend, duration, payload bloat, and CI-waste profiler.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use burnlog_core::IndexStore;
use serde::Serialize;

use crate::rollups::QueryFilter;

#[derive(Debug, Clone, Serialize)]
pub struct ToolCategoryRow {
    pub category: String,
    pub cost_usd: f64,
    pub share_pct: f64,
    pub calls: usize,
    pub error_calls: usize,
    pub error_rate_pct: f64,
    pub duration_hours: f64,
    pub avg_duration_sec: f64,
    pub output_mb: f64,
    pub image_mb: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TopToolCall {
    pub session_key: String,
    pub source: String,
    pub tool_name: String,
    pub category: String,
    pub cost_usd: f64,
    pub duration_sec: f64,
    pub output_kb: f64,
    pub image_kb: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WasteSessionRow {
    pub session_key: String,
    pub source: String,
    pub waste_usd: f64,
    pub session_usd: f64,
    pub waste_share_pct: f64,
    pub poll_calls: usize,
    pub log_mb: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolsReport {
    pub total_cost_usd: f64,
    pub ci_waste_usd: f64,
    pub ci_waste_share_pct: f64,
    pub ci_plus_build_usd: f64,
    pub ci_plus_build_share_pct: f64,
    pub categories: Vec<ToolCategoryRow>,
    pub top_calls: Vec<TopToolCall>,
    pub top_waste_sessions: Vec<WasteSessionRow>,
}

#[derive(Default)]
struct CatAcc {
    cost: f64,
    calls: usize,
    errors: usize,
    dur_ms: u64,
    out_bytes: u64,
    img_bytes: u64,
}

/// Analyze tool-call spend, errors, durations, payload sizes, and CI waste from SQLite.
pub fn query_tools(store: &IndexStore, filter: &QueryFilter) -> Result<ToolsReport> {
    let (since_ms, until_ms) = filter.bounds_ms();
    let has_bounds = since_ms.is_some() || until_ms.is_some();

    // Load turn cost map and count tool calls per `(session_key, turn_id)` so each turn's
    // direct cost splits cleanly without double-counting multi-tool turns.
    let mut turn_meta: HashMap<(String, String), (String, f64, i64)> = HashMap::new();
    let mut sess_cost: HashMap<String, (String, f64)> = HashMap::new();
    let mut t_stmt = store.conn().prepare(
        "SELECT t.session_key, t.turn_id, s.source, s.device_id, t.cost_usd, t.timestamp_ms
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key",
    )?;
    let t_rows = t_stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, f64>(4)?,
            r.get::<_, i64>(5)?,
        ))
    })?;
    for row in t_rows {
        let (sk, tid, src, dev, cost, ts) = row?;
        if let Some(d) = filter.device.as_deref()
            && dev != d
        {
            continue;
        }
        if let Some(sf) = filter.source.as_deref()
            && src != sf
        {
            continue;
        }
        if has_bounds {
            if ts <= 0 {
                if !filter.include_undated {
                    continue;
                }
            } else {
                if let Some(lo) = since_ms
                    && ts < lo
                {
                    continue;
                }
                if let Some(hi) = until_ms
                    && ts > hi
                {
                    continue;
                }
            }
        }
        let sc = sess_cost
            .entry(sk.clone())
            .or_insert_with(|| (src.clone(), 0.0));
        sc.1 += cost;
        turn_meta.insert((sk, tid), (src, cost, ts));
    }

    let mut tc_counts: HashMap<(String, String), usize> = HashMap::new();
    let mut c_stmt = store.conn().prepare(
        "SELECT session_key, turn_id, tool_name, category, duration_ms, output_bytes, image_bytes,
                is_error, is_ci_poll, is_ci_log, is_sleep_wait
         FROM tool_calls",
    )?;
    struct TcRow {
        sk: String,
        tid: String,
        tool_name: String,
        category: String,
        dur_ms: u64,
        out_bytes: u64,
        img_bytes: u64,
        is_error: bool,
        is_ci_poll: bool,
        is_ci_log: bool,
        is_sleep_wait: bool,
    }
    let mut calls = Vec::new();
    let c_rows = c_stmt.query_map([], |r| {
        Ok(TcRow {
            sk: r.get(0)?,
            tid: r.get(1)?,
            tool_name: r.get(2)?,
            category: r.get(3)?,
            dur_ms: r.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as u64,
            out_bytes: r.get::<_, i64>(5)?.max(0) as u64,
            img_bytes: r.get::<_, i64>(6)?.max(0) as u64,
            is_error: r.get::<_, i32>(7)? != 0,
            is_ci_poll: r.get::<_, i32>(8)? != 0,
            is_ci_log: r.get::<_, i32>(9)? != 0,
            is_sleep_wait: r.get::<_, i32>(10)? != 0,
        })
    })?;
    for row in c_rows {
        let tc = row?;
        let key = (tc.sk.clone(), tc.tid.clone());
        if turn_meta.contains_key(&key) {
            *tc_counts.entry(key).or_default() += 1;
            calls.push(tc);
        }
    }

    let mut cats: BTreeMap<String, CatAcc> = BTreeMap::new();
    let mut top_calls = Vec::new();
    let mut waste_by_session: HashMap<String, (String, f64, usize, u64)> = HashMap::new();
    let mut total_cost = 0.0f64;

    for ((sk, tid), (_, cost, _)) in &turn_meta {
        total_cost += *cost;
        if !tc_counts.contains_key(&(sk.clone(), tid.clone())) {
            let acc = cats.entry("no_tool_turn".to_string()).or_default();
            acc.cost += *cost;
            acc.calls += 1;
        }
    }

    for tc in calls {
        let key = (tc.sk.clone(), tc.tid.clone());
        let (src, t_cost, _) = &turn_meta[&key];
        let denom = tc_counts[&key].max(1) as f64;
        let share = *t_cost / denom;
        let acc = cats.entry(tc.category.clone()).or_default();
        acc.cost += share;
        acc.calls += 1;
        if tc.is_error {
            acc.errors += 1;
        }
        acc.dur_ms = acc.dur_ms.saturating_add(tc.dur_ms);
        acc.out_bytes = acc.out_bytes.saturating_add(tc.out_bytes);
        acc.img_bytes = acc.img_bytes.saturating_add(tc.img_bytes);

        if tc.is_ci_poll || tc.is_ci_log || tc.is_sleep_wait {
            let w = waste_by_session
                .entry(tc.sk.clone())
                .or_insert_with(|| (src.clone(), 0.0, 0, 0));
            w.1 += share;
            if tc.is_ci_poll {
                w.2 += 1;
            }
            if tc.is_ci_log {
                w.3 += tc.out_bytes;
            }
        }
        if share >= 1.0 {
            top_calls.push(TopToolCall {
                session_key: tc.sk,
                source: src.clone(),
                tool_name: tc.tool_name,
                category: tc.category,
                cost_usd: share,
                duration_sec: tc.dur_ms as f64 / 1000.0,
                output_kb: tc.out_bytes as f64 / 1000.0,
                image_kb: tc.img_bytes as f64 / 1000.0,
            });
        }
    }

    let denom_cost = if total_cost > 0.0 { total_cost } else { 1.0 };
    let ci_waste_usd: f64 = ["ci_polling", "ci_log_reading", "sleep_wait"]
        .iter()
        .filter_map(|k| cats.get(*k))
        .map(|a| a.cost)
        .sum();
    let build_usd = cats.get("build_and_test").map(|a| a.cost).unwrap_or(0.0);

    let mut categories: Vec<ToolCategoryRow> = cats
        .into_iter()
        .map(|(category, a)| ToolCategoryRow {
            category,
            cost_usd: a.cost,
            share_pct: a.cost / denom_cost * 100.0,
            calls: a.calls,
            error_calls: a.errors,
            error_rate_pct: if a.calls > 0 {
                a.errors as f64 / a.calls as f64 * 100.0
            } else {
                0.0
            },
            duration_hours: a.dur_ms as f64 / 3_600_000.0,
            avg_duration_sec: if a.calls > 0 {
                a.dur_ms as f64 / 1000.0 / a.calls as f64
            } else {
                0.0
            },
            output_mb: a.out_bytes as f64 / 1e6,
            image_mb: a.img_bytes as f64 / 1e6,
        })
        .collect();
    categories.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    top_calls.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    top_calls.truncate(20);

    let mut top_waste_sessions: Vec<WasteSessionRow> = waste_by_session
        .into_iter()
        .filter_map(|(sk, (src, w_usd, polls, log_b))| {
            let s_usd = sess_cost.get(&sk).map(|x| x.1).unwrap_or(0.0);
            if w_usd < 1.0 {
                return None;
            }
            Some(WasteSessionRow {
                session_key: sk,
                source: src,
                waste_usd: w_usd,
                session_usd: s_usd,
                waste_share_pct: if s_usd > 0.0 {
                    w_usd / s_usd * 100.0
                } else {
                    0.0
                },
                poll_calls: polls,
                log_mb: log_b as f64 / 1e6,
            })
        })
        .collect();
    top_waste_sessions.sort_by(|a, b| {
        b.waste_usd
            .partial_cmp(&a.waste_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    top_waste_sessions.truncate(15);

    Ok(ToolsReport {
        total_cost_usd: total_cost,
        ci_waste_usd,
        ci_waste_share_pct: ci_waste_usd / denom_cost * 100.0,
        ci_plus_build_usd: ci_waste_usd + build_usd,
        ci_plus_build_share_pct: (ci_waste_usd + build_usd) / denom_cost * 100.0,
        categories,
        top_calls,
        top_waste_sessions,
    })
}
