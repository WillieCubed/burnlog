//! Deep spend insights: models, cache, subagents, context tax, waste, concurrency, devices,
//! cost distribution, and work modes.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use burnlog_core::{IndexStore, RulesEngine, SessionRecord, TokenCounts};
use burnlog_pricing::PricingResolver;
use chrono::{DateTime, Datelike, Local, Timelike};
use serde::Serialize;

use crate::cache::{CacheAccumulator, CacheEfficiency};
use crate::distribution::{CostDistribution, compute_distribution};
use crate::filter::QueryFilter;
use crate::models::{ModelAccumulator, ModelBreakdown};
use crate::rollups::{SqlTurnFilter, TOOL_CALL_JOIN};
use crate::shared::filtered_deduped_sessions;
use crate::workmode::{WorkModeRow, canonical_work_mode, classify_work_mode};

const LONG_CONTEXT_THRESHOLD: u64 = 200_000;
const BLOCK_MS: i64 = 5 * 3600 * 1000;
const ACTIVE_GAP_MINUTES: i64 = 15;
const POST_COMPACTION_WINDOW: usize = 3;

/// Primary vs subagent/sidechain spend breakdown.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SubagentBreakdown {
    pub subagent_cost_usd: f64,
    pub primary_cost_usd: f64,
    pub subagent_share_pct: f64,
    pub subagent_turns: usize,
    pub subagent_sessions: usize,
}

/// Long-context >200K cliff and post-compaction spend tax metrics.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ContextTaxBreakdown {
    pub long_context_turns: usize,
    pub long_context_cost_usd: f64,
    pub long_context_share_pct: f64,
    pub compactions: usize,
    pub post_compaction_turns: usize,
    pub post_compaction_cost_usd: f64,
    pub post_compaction_share_pct: f64,
}

/// Error-loop, sleep-wait, CI-polling, and CI-log waste breakdown.
#[derive(Debug, Clone, Default, Serialize)]
pub struct WasteBreakdown {
    pub error_calls: usize,
    pub error_cost_usd: f64,
    pub error_loop_sessions: usize,
    pub sleep_wait_calls: usize,
    pub sleep_wait_cost_usd: f64,
    pub ci_poll_calls: usize,
    pub ci_poll_cost_usd: f64,
    pub ci_log_calls: usize,
    pub ci_log_cost_usd: f64,
    pub total_waste_cost_usd: f64,
    pub total_waste_share_pct: f64,
}

/// Single weekday/hour UTC heatmap cell (`weekday` 0=Mon..6=Sun, `hour` 0..23).
#[derive(Debug, Clone, Serialize)]
pub struct HeatmapCell {
    pub weekday: u8,
    pub hour: u8,
    pub cost_usd: f64,
    pub turns: usize,
    pub sessions: usize,
}

/// 5-hour block concurrency summary and UTC weekday/hour heatmap.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ConcurrencyBreakdown {
    pub peak_block_concurrency: usize,
    pub peak_block_start_iso: Option<String>,
    pub avg_block_concurrency: f64,
    pub heatmap: Vec<HeatmapCell>,
}

/// Per-device spend, session count, and active wall-clock hours.
#[derive(Debug, Clone, Serialize)]
pub struct DeviceRow {
    pub device_id: String,
    pub cost_usd: f64,
    pub share_pct: f64,
    pub sessions: usize,
    pub turns: usize,
    pub active_hours: f64,
}

/// Unified insights report powering analytics endpoints and CLI views.
#[derive(Debug, Clone, Default, Serialize)]
pub struct InsightsReport {
    pub total_cost_usd: f64,
    pub total_sessions: usize,
    pub total_turns: usize,
    pub total_tokens: u64,
    pub models: ModelBreakdown,
    pub cache: CacheEfficiency,
    pub subagent: SubagentBreakdown,
    pub context_tax: ContextTaxBreakdown,
    pub waste: WasteBreakdown,
    pub concurrency: ConcurrencyBreakdown,
    pub devices: Vec<DeviceRow>,
    pub distribution: CostDistribution,
    pub work_mode_breakdown: Vec<WorkModeRow>,
    pub unmapped_by_work_mode: BTreeMap<String, f64>,
}

struct TurnLite {
    sk: String,
    tid: String,
    ts_ms: i64,
    tokens: TokenCounts,
    cost_usd: f64,
}

struct ToolLite {
    sk: String,
    tid: String,
    tool_name: String,
    category: String,
    program: Option<String>,
    is_error: bool,
    is_ci_poll: bool,
    is_ci_log: bool,
    is_sleep_wait: bool,
}

/// Compute all insights metrics across deduplicated sessions and turns matching `filter`.
pub fn query_insights(
    store: &IndexStore,
    pricing: &PricingResolver,
    filter: &QueryFilter,
) -> Result<InsightsReport> {
    query_insights_with_rules(store, pricing, filter, &RulesEngine::default())
}

/// Compute all insights metrics honoring timezone and category rules from `rules`.
pub fn query_insights_with_rules(
    store: &IndexStore,
    pricing: &PricingResolver,
    filter: &QueryFilter,
    rules: &RulesEngine,
) -> Result<InsightsReport> {
    let use_local_tz = rules.use_local_tz();
    let sessions = filtered_deduped_sessions(store, filter)?;
    let sess_by_key: HashMap<String, &SessionRecord> = sessions
        .iter()
        .map(|s| (s.session_key.clone(), s))
        .collect();
    let tf = SqlTurnFilter::from_query_in_tz(filter, use_local_tz);

    let t_sql = format!(
        "SELECT t.session_key, t.turn_id, s.source, t.model, t.timestamp_ms,
                t.input_tokens, t.output_tokens, t.cache_read_tokens,
                t.cache_write_5m_tokens, t.cache_write_1h_tokens, t.reasoning_tokens,
                t.cost_usd, t.is_sidechain, t.request_key
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         {}
         ORDER BY t.session_key ASC, t.timestamp_ms ASC, t.turn_id ASC",
        tf.where_clause(false)
    );
    let mut t_stmt = store.conn().prepare(&t_sql)?;
    let mut seen_req_keys: HashSet<(String, String)> = HashSet::new();
    let mut kept_turns: HashMap<(String, String), f64> = HashMap::new();
    let mut model_acc = ModelAccumulator::default();
    let mut cache_acc = CacheAccumulator::default();
    let mut total_cost = 0.0f64;
    let mut total_tokens = 0u64;
    let mut total_turns = 0usize;

    let mut subagent_cost = 0.0f64;
    let mut subagent_turns = 0usize;
    let mut subagent_sessions: HashSet<String> = HashSet::new();

    let mut long_ctx_turns = 0usize;
    let mut long_ctx_cost = 0.0f64;
    let mut compactions = 0usize;
    let mut post_comp_turns = 0usize;
    let mut post_comp_cost = 0.0f64;

    let mut block_sessions: BTreeMap<i64, HashSet<String>> = BTreeMap::new();
    let mut heatmap_cost = [0.0f64; 168];
    let mut heatmap_turns = [0usize; 168];
    let mut heatmap_sessions: Vec<HashSet<String>> = (0..168).map(|_| HashSet::new()).collect();

    let mut sess_cost: HashMap<String, f64> = HashMap::new();
    let mut sess_turns: HashMap<String, usize> = HashMap::new();
    let mut sess_tokens: HashMap<String, u64> = HashMap::new();
    let mut dev_mins: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut dev_cost: BTreeMap<String, f64> = BTreeMap::new();
    let mut dev_turns: BTreeMap<String, usize> = BTreeMap::new();
    let mut dev_sessions: BTreeMap<String, HashSet<String>> = BTreeMap::new();

    let mut turns_by_sess: HashMap<String, Vec<TurnLite>> = HashMap::new();

    for row in t_stmt.query_map(tf.params(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            TokenCounts {
                input: r.get::<_, i64>(5)?.max(0) as u64,
                output: r.get::<_, i64>(6)?.max(0) as u64,
                cache_read: r.get::<_, i64>(7)?.max(0) as u64,
                cache_write_5m: r.get::<_, i64>(8)?.max(0) as u64,
                cache_write_1h: r.get::<_, i64>(9)?.max(0) as u64,
                reasoning: r.get::<_, i64>(10)?.max(0) as u64,
            },
            r.get::<_, f64>(11)?,
            r.get::<_, i32>(12)? != 0,
            r.get::<_, Option<String>>(13)?,
        ))
    })? {
        let (sk, tid, src, model, ts_ms, tokens, cost_usd, is_sidechain, req_key) = row?;
        let Some(sess) = sess_by_key.get(&sk) else {
            continue;
        };
        if let Some(ref rk) = req_key
            && !rk.is_empty()
            && !seen_req_keys.insert((src, rk.clone()))
        {
            continue;
        }
        let tok_total = tokens.total();
        model_acc.record(&model, &tokens, cost_usd, sess.is_local_model);
        cache_acc.record(&model, &tokens, pricing);

        total_cost += cost_usd;
        total_tokens = total_tokens.saturating_add(tok_total);
        total_turns += 1;

        *sess_cost.entry(sk.clone()).or_default() += cost_usd;
        *sess_turns.entry(sk.clone()).or_default() += 1;
        *sess_tokens.entry(sk.clone()).or_default() += tok_total;
        kept_turns.insert((sk.clone(), tid.clone()), cost_usd);

        let is_sub = is_sidechain
            || sess
                .parent_session_key
                .as_deref()
                .map(|p| !p.is_empty())
                .unwrap_or(false);
        if is_sub {
            subagent_cost += cost_usd;
            subagent_turns += 1;
            subagent_sessions.insert(sk.clone());
        }

        if tokens.context_tokens() > LONG_CONTEXT_THRESHOLD {
            long_ctx_turns += 1;
            long_ctx_cost += cost_usd;
        }

        *dev_cost.entry(sess.device_id.clone()).or_default() += cost_usd;
        *dev_turns.entry(sess.device_id.clone()).or_default() += 1;
        dev_sessions
            .entry(sess.device_id.clone())
            .or_default()
            .insert(sk.clone());

        if ts_ms > 0 {
            let block_start = (ts_ms / BLOCK_MS) * BLOCK_MS;
            block_sessions
                .entry(block_start)
                .or_default()
                .insert(sk.clone());
            dev_mins
                .entry(sess.device_id.clone())
                .or_default()
                .push(ts_ms / 60_000);
            if let Some(dt) = DateTime::from_timestamp_millis(ts_ms) {
                let (wd, hr) = if use_local_tz {
                    let ldt = dt.with_timezone(&Local);
                    (
                        ldt.weekday().num_days_from_monday() as usize,
                        ldt.hour() as usize,
                    )
                } else {
                    (
                        dt.weekday().num_days_from_monday() as usize,
                        dt.hour() as usize,
                    )
                };
                let idx = wd * 24 + hr;
                heatmap_cost[idx] += cost_usd;
                heatmap_turns[idx] += 1;
                heatmap_sessions[idx].insert(sk.clone());
            }
        }

        turns_by_sess.entry(sk.clone()).or_default().push(TurnLite {
            sk,
            tid,
            ts_ms,
            tokens,
            cost_usd,
        });
    }

    // Detect compaction drops and post-compaction spend tax per session.
    for turns in turns_by_sess.values_mut() {
        turns.sort_by(|a, b| {
            a.ts_ms
                .cmp(&b.ts_ms)
                .then_with(|| a.tid.cmp(&b.tid))
                .then_with(|| a.sk.cmp(&b.sk))
        });
        let mut prev_ctx = 0u64;
        let mut remaining_tax_window = 0usize;
        for t in turns.iter() {
            let ctx = t.tokens.context_tokens();
            if prev_ctx > 0 && ctx > 0 && (ctx as f64) < 0.6 * (prev_ctx as f64) {
                compactions += 1;
                remaining_tax_window = POST_COMPACTION_WINDOW;
            }
            if remaining_tax_window > 0 {
                post_comp_turns += 1;
                post_comp_cost += t.cost_usd;
                remaining_tax_window -= 1;
            }
            if ctx > 0 {
                prev_ctx = ctx;
            }
        }
    }

    // Scan tool calls for waste breakdown and work-mode signals.
    let c_sql = format!(
        "SELECT c.session_key, c.turn_id, c.tool_name, c.category, c.program,
                c.is_error, c.is_ci_poll, c.is_ci_log, c.is_sleep_wait
         {TOOL_CALL_JOIN}
         {}
         ORDER BY c.session_key ASC, c.timestamp_ms ASC, c.call_id ASC",
        tf.where_clause(false)
    );
    let mut c_stmt = store.conn().prepare(&c_sql)?;
    let mut calls: Vec<ToolLite> = Vec::new();
    let mut tc_counts: HashMap<(String, String), usize> = HashMap::new();
    let mut tool_sigs_by_sess: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for row in c_stmt.query_map(tf.params(), |r| {
        Ok(ToolLite {
            sk: r.get(0)?,
            tid: r.get(1)?,
            tool_name: r.get(2)?,
            category: r.get(3)?,
            program: r.get(4)?,
            is_error: r.get::<_, i32>(5)? != 0,
            is_ci_poll: r.get::<_, i32>(6)? != 0,
            is_ci_log: r.get::<_, i32>(7)? != 0,
            is_sleep_wait: r.get::<_, i32>(8)? != 0,
        })
    })? {
        let tc = row?;
        let key = (tc.sk.clone(), tc.tid.clone());
        if kept_turns.contains_key(&key) {
            *tc_counts.entry(key).or_default() += 1;
            tool_sigs_by_sess
                .entry(tc.sk.clone())
                .or_default()
                .push((tc.tool_name.clone(), tc.category.clone()));
            calls.push(tc);
        }
    }

    let mut waste = WasteBreakdown::default();
    let mut err_streak: HashMap<String, usize> = HashMap::new();
    let mut err_loop_sessions: HashSet<String> = HashSet::new();
    for tc in &calls {
        let key = (tc.sk.clone(), tc.tid.clone());
        let share = kept_turns[&key] / tc_counts[&key].max(1) as f64;
        let stored_waste = tc.is_ci_poll || tc.is_ci_log || tc.is_sleep_wait;
        let matched = rules.classify_call(
            &tc.tool_name,
            tc.program.as_deref(),
            &tc.category,
            stored_waste,
        );
        if tc.is_error {
            waste.error_calls += 1;
            waste.error_cost_usd += share;
            let st = err_streak.entry(tc.sk.clone()).or_default();
            *st += 1;
            if *st >= 3 {
                err_loop_sessions.insert(tc.sk.clone());
            }
        } else {
            err_streak.insert(tc.sk.clone(), 0);
        }
        if tc.is_sleep_wait || matched.category == "sleep_wait" {
            waste.sleep_wait_calls += 1;
            waste.sleep_wait_cost_usd += share;
        }
        if tc.is_ci_poll {
            waste.ci_poll_calls += 1;
            waste.ci_poll_cost_usd += share;
        }
        if tc.is_ci_log {
            waste.ci_log_calls += 1;
            waste.ci_log_cost_usd += share;
        }
        if tc.is_error || stored_waste || matched.is_waste {
            waste.total_waste_cost_usd += share;
        }
    }
    waste.error_loop_sessions = err_loop_sessions.len();

    let denom = if total_cost > 0.0 { total_cost } else { 1.0 };
    waste.total_waste_share_pct = waste.total_waste_cost_usd / denom * 100.0;

    let subagent = SubagentBreakdown {
        subagent_cost_usd: subagent_cost,
        primary_cost_usd: (total_cost - subagent_cost).max(0.0),
        subagent_share_pct: subagent_cost / denom * 100.0,
        subagent_turns,
        subagent_sessions: subagent_sessions.len(),
    };

    let context_tax = ContextTaxBreakdown {
        long_context_turns: long_ctx_turns,
        long_context_cost_usd: long_ctx_cost,
        long_context_share_pct: long_ctx_cost / denom * 100.0,
        compactions,
        post_compaction_turns: post_comp_turns,
        post_compaction_cost_usd: post_comp_cost,
        post_compaction_share_pct: post_comp_cost / denom * 100.0,
    };

    let mut peak_block_concurrency = 0usize;
    let mut peak_block_start_iso = None;
    let mut sum_conc = 0usize;
    for (start_ms, set) in &block_sessions {
        let c = set.len();
        sum_conc += c;
        if c > peak_block_concurrency {
            peak_block_concurrency = c;
            peak_block_start_iso = DateTime::from_timestamp_millis(*start_ms)
                .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string());
        }
    }
    let avg_block_concurrency = if !block_sessions.is_empty() {
        sum_conc as f64 / block_sessions.len() as f64
    } else {
        0.0
    };
    let heatmap: Vec<HeatmapCell> = (0..168)
        .map(|idx| HeatmapCell {
            weekday: (idx / 24) as u8,
            hour: (idx % 24) as u8,
            cost_usd: heatmap_cost[idx],
            turns: heatmap_turns[idx],
            sessions: heatmap_sessions[idx].len(),
        })
        .collect();
    let concurrency = ConcurrencyBreakdown {
        peak_block_concurrency,
        peak_block_start_iso,
        avg_block_concurrency,
        heatmap,
    };

    let mut devices: Vec<DeviceRow> = dev_cost
        .into_iter()
        .map(|(device_id, cost_usd)| {
            let mins = dev_mins
                .get_mut(&device_id)
                .map(|v| bridged_minutes(v, ACTIVE_GAP_MINUTES))
                .unwrap_or(0);
            DeviceRow {
                sessions: dev_sessions.get(&device_id).map(HashSet::len).unwrap_or(0),
                turns: dev_turns.get(&device_id).copied().unwrap_or(0),
                active_hours: mins as f64 / 60.0,
                share_pct: cost_usd / denom * 100.0,
                cost_usd,
                device_id,
            }
        })
        .collect();
    devices.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.device_id.cmp(&b.device_id))
    });

    // Distribution and work-mode breakdown over sessions with matching turns.
    let mut dist_inputs: Vec<(f64, u64)> = Vec::with_capacity(sess_cost.len());
    let mut wm_buckets: BTreeMap<&'static str, (usize, usize, u64, f64)> = BTreeMap::new();
    let mut unmapped_by_work_mode: BTreeMap<String, f64> = BTreeMap::new();

    for (sk, &cost) in &sess_cost {
        let sess = sess_by_key[sk];
        dist_inputs.push((cost, sess.user_prompts));

        let mode = if let Some(sigs) = tool_sigs_by_sess.get(sk)
            && !sigs.is_empty()
        {
            classify_work_mode(sigs.iter().map(|(n, c)| (n.as_str(), c.as_str())))
        } else {
            canonical_work_mode(sess.work_mode.as_deref()).unwrap_or("general")
        };
        let entry = wm_buckets.entry(mode).or_default();
        entry.0 += 1;
        entry.1 += sess_turns.get(sk).copied().unwrap_or(0);
        entry.2 = entry
            .2
            .saturating_add(sess_tokens.get(sk).copied().unwrap_or(0));
        entry.3 += cost;

        let is_unmapped = sess.cwd_primary.is_none()
            || matches!(sess.org.as_deref(), Some("unmapped" | "__UNATTRIBUTED__"));
        if is_unmapped && cost > 0.0 {
            *unmapped_by_work_mode.entry(mode.to_string()).or_default() += cost;
        }
    }

    let distribution = compute_distribution(&dist_inputs);
    let mut work_mode_breakdown: Vec<WorkModeRow> = wm_buckets
        .into_iter()
        .map(|(mode, (s_cnt, t_cnt, toks, cost))| WorkModeRow {
            work_mode: mode.to_string(),
            sessions: s_cnt,
            turns: t_cnt,
            tokens: toks,
            cost_usd: cost,
            share_pct: cost / denom * 100.0,
        })
        .collect();
    work_mode_breakdown.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.work_mode.cmp(&b.work_mode))
    });

    Ok(InsightsReport {
        total_cost_usd: total_cost,
        total_sessions: sess_cost.len(),
        total_turns,
        total_tokens,
        models: model_acc.finish(),
        cache: cache_acc.finish(),
        subagent,
        context_tax,
        waste,
        concurrency,
        devices,
        distribution,
        work_mode_breakdown,
        unmapped_by_work_mode,
    })
}

fn bridged_minutes(mins: &mut [i64], max_gap: i64) -> i64 {
    if mins.is_empty() {
        return 0;
    }
    mins.sort_unstable();
    let mut total = 1i64;
    let mut prev = mins[0];
    for &cur in &mins[1..] {
        if cur == prev {
            continue;
        }
        let diff = cur - prev;
        total += if diff <= max_gap { diff } else { 1 };
        prev = cur;
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::{ParseBatch, ToolCallRecord, TurnRecord};
    use burnlog_pricing::ModelPrice;
    use chrono::TimeZone;

    fn ts(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        chrono::Utc
            .with_ymd_and_hms(y, m, d, h, min, 0)
            .single()
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn query_insights_computes_all_eight_metrics_and_work_modes() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let t0 = ts(2026, 11, 9, 10, 0); // Monday 10:00 UTC -> weekday=0, hour=10
        let t1 = ts(2026, 11, 9, 10, 5);
        let t2 = ts(2026, 11, 9, 10, 10);
        let t3 = ts(2026, 11, 9, 10, 15);
        let t_other_block = ts(2026, 11, 9, 18, 0);

        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![
                    SessionRecord {
                        session_key: "dev-a:claude:main".into(),
                        device_id: "dev-a".into(),
                        source: "claude".into(),
                        native_id: "main".into(),
                        parent_session_key: None,
                        title_redacted: None,
                        cwd_primary: Some("~/Projects/org-a/repo-a".into()),
                        org: None,
                        project: None,
                        repo: None,
                        started_at_ms: t0,
                        ended_at_ms: t3,
                        duration_active_ms: 900_000,
                        total_cost_usd: 22.0,
                        is_local_model: false,
                        raw_extra_json: None,
                        work_mode: None,
                        user_prompts: 2,
                    },
                    SessionRecord {
                        session_key: "dev-b:claude:sub".into(),
                        device_id: "dev-b".into(),
                        source: "claude".into(),
                        native_id: "sub".into(),
                        parent_session_key: Some("dev-a:claude:main".into()),
                        title_redacted: None,
                        cwd_primary: None, // unmapped
                        org: None,
                        project: None,
                        repo: None,
                        started_at_ms: t1,
                        ended_at_ms: t_other_block,
                        duration_active_ms: 600_000,
                        total_cost_usd: 8.0,
                        is_local_model: false,
                        raw_extra_json: None,
                        work_mode: None,
                        user_prompts: 0,
                    },
                    SessionRecord {
                        session_key: "dev-a:ollama:local".into(),
                        device_id: "dev-a".into(),
                        source: "ollama".into(),
                        native_id: "local".into(),
                        parent_session_key: None,
                        title_redacted: None,
                        cwd_primary: None,
                        org: None,
                        project: None,
                        repo: None,
                        started_at_ms: t2,
                        ended_at_ms: t2,
                        duration_active_ms: 0,
                        total_cost_usd: 0.0,
                        is_local_model: true,
                        raw_extra_json: None,
                        work_mode: None,
                        user_prompts: 1,
                    },
                ],
                turns: vec![
                    // Long context >200K turn
                    TurnRecord {
                        session_key: "dev-a:claude:main".into(),
                        turn_id: "t0".into(),
                        parent_turn_id: None,
                        model: "model-a".into(),
                        timestamp_ms: t0,
                        cwd: None,
                        tokens: TokenCounts {
                            input: 50_000,
                            cache_read: 180_000,
                            output: 1_000,
                            ..Default::default()
                        },
                        cost_usd: 10.0,
                        is_unpriced: false,
                        duration_ms: None,
                        is_sidechain: false,
                        request_key: Some("r0".into()),
                    },
                    // Compaction drop: 230k -> 50k
                    TurnRecord {
                        session_key: "dev-a:claude:main".into(),
                        turn_id: "t1".into(),
                        parent_turn_id: None,
                        model: "model-a".into(),
                        timestamp_ms: t1,
                        cwd: None,
                        tokens: TokenCounts {
                            input: 10_000,
                            cache_read: 40_000,
                            cache_write_5m: 5_000,
                            output: 500,
                            ..Default::default()
                        },
                        cost_usd: 6.0,
                        is_unpriced: false,
                        duration_ms: None,
                        is_sidechain: false,
                        request_key: Some("r1".into()),
                    },
                    TurnRecord {
                        session_key: "dev-a:claude:main".into(),
                        turn_id: "t2".into(),
                        parent_turn_id: None,
                        model: "model-a".into(),
                        timestamp_ms: t2,
                        cwd: None,
                        tokens: TokenCounts {
                            input: 10_000,
                            cache_read: 40_000,
                            output: 500,
                            ..Default::default()
                        },
                        cost_usd: 6.0,
                        is_unpriced: false,
                        duration_ms: None,
                        is_sidechain: false,
                        request_key: Some("r2".into()),
                    },
                    // Subagent turn on dev-b in same 5h block
                    TurnRecord {
                        session_key: "dev-b:claude:sub".into(),
                        turn_id: "s1".into(),
                        parent_turn_id: None,
                        model: "model-b".into(),
                        timestamp_ms: t1,
                        cwd: None,
                        tokens: TokenCounts {
                            input: 20_000,
                            output: 500,
                            ..Default::default()
                        },
                        cost_usd: 5.0,
                        is_unpriced: false,
                        duration_ms: None,
                        is_sidechain: true,
                        request_key: Some("rs1".into()),
                    },
                    // Subagent turn in second 5h block (steady context, not a compaction drop)
                    TurnRecord {
                        session_key: "dev-b:claude:sub".into(),
                        turn_id: "s2".into(),
                        parent_turn_id: None,
                        model: "model-b".into(),
                        timestamp_ms: t_other_block,
                        cwd: None,
                        tokens: TokenCounts {
                            input: 18_000,
                            output: 500,
                            ..Default::default()
                        },
                        cost_usd: 3.0,
                        is_unpriced: false,
                        duration_ms: None,
                        is_sidechain: false,
                        request_key: Some("rs2".into()),
                    },
                    // Duplicate request key must be ignored
                    TurnRecord {
                        session_key: "dev-b:claude:sub".into(),
                        turn_id: "s-dup".into(),
                        parent_turn_id: None,
                        model: "model-a".into(),
                        timestamp_ms: t0,
                        cwd: None,
                        tokens: TokenCounts {
                            input: 10_000,
                            ..Default::default()
                        },
                        cost_usd: 99.0,
                        is_unpriced: false,
                        duration_ms: None,
                        is_sidechain: true,
                        request_key: Some("r0".into()),
                    },
                    // Local model turn
                    TurnRecord {
                        session_key: "dev-a:ollama:local".into(),
                        turn_id: "l1".into(),
                        parent_turn_id: None,
                        model: "local-m1".into(),
                        timestamp_ms: t2,
                        cwd: None,
                        tokens: TokenCounts {
                            input: 1_000,
                            output: 200,
                            ..Default::default()
                        },
                        cost_usd: 0.0,
                        is_unpriced: false,
                        duration_ms: None,
                        is_sidechain: false,
                        request_key: None,
                    },
                ],
                tool_calls: vec![
                    // Error loop (3 consecutive errors on main session, turn r1)
                    ToolCallRecord {
                        session_key: "dev-a:claude:main".into(),
                        turn_id: "r1".into(),
                        call_id: "c1".into(),
                        tool_name: "Bash".into(),
                        category: "build_and_test".into(),
                        timestamp_ms: t1,
                        duration_ms: None,
                        input_bytes: 0,
                        output_bytes: 0,
                        image_bytes: 0,
                        est_injected_tokens: 0,
                        is_error: true,
                        is_ci_poll: false,
                        is_ci_log: false,
                        is_sleep_wait: false,
                        git_commit_sha: None,
                        program: None,
                    },
                    ToolCallRecord {
                        session_key: "dev-a:claude:main".into(),
                        turn_id: "r1".into(),
                        call_id: "c2".into(),
                        tool_name: "Bash".into(),
                        category: "ci_polling".into(),
                        timestamp_ms: t1 + 1000,
                        duration_ms: None,
                        input_bytes: 0,
                        output_bytes: 0,
                        image_bytes: 0,
                        est_injected_tokens: 0,
                        is_error: true,
                        is_ci_poll: true,
                        is_ci_log: false,
                        is_sleep_wait: false,
                        git_commit_sha: None,
                        program: None,
                    },
                    ToolCallRecord {
                        session_key: "dev-a:claude:main".into(),
                        turn_id: "r1".into(),
                        call_id: "c3".into(),
                        tool_name: "Edit".into(),
                        category: "file_edit_write".into(),
                        timestamp_ms: t1 + 2000,
                        duration_ms: None,
                        input_bytes: 0,
                        output_bytes: 0,
                        image_bytes: 0,
                        est_injected_tokens: 0,
                        is_error: true,
                        is_ci_poll: false,
                        is_ci_log: false,
                        is_sleep_wait: false,
                        git_commit_sha: None,
                        program: None,
                    },
                    ToolCallRecord {
                        session_key: "dev-a:claude:main".into(),
                        turn_id: "r2".into(),
                        call_id: "c4".into(),
                        tool_name: "Bash".into(),
                        category: "sleep_wait".into(),
                        timestamp_ms: t2,
                        duration_ms: None,
                        input_bytes: 0,
                        output_bytes: 0,
                        image_bytes: 0,
                        est_injected_tokens: 0,
                        is_error: false,
                        is_ci_poll: false,
                        is_ci_log: false,
                        is_sleep_wait: true,
                        git_commit_sha: None,
                        program: None,
                    },
                    ToolCallRecord {
                        session_key: "dev-b:claude:sub".into(),
                        turn_id: "rs1".into(),
                        call_id: "c5".into(),
                        tool_name: "WebSearch".into(),
                        category: "file_read_search".into(),
                        timestamp_ms: t1,
                        duration_ms: None,
                        input_bytes: 0,
                        output_bytes: 0,
                        image_bytes: 0,
                        est_injected_tokens: 0,
                        is_error: false,
                        is_ci_poll: false,
                        is_ci_log: true,
                        is_sleep_wait: false,
                        git_commit_sha: None,
                        program: None,
                    },
                ],
                ..Default::default()
            })
            .unwrap();

        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(3.0),
                output_per_m: Some(15.0),
                cache_read_per_m: Some(0.3),
                cache_write_5m_per_m: Some(3.75),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let rep = query_insights(&store, &pricing, &QueryFilter::default()).unwrap();

        assert!((rep.total_cost_usd - 30.0).abs() < 1e-6);
        assert_eq!(rep.total_sessions, 3);
        assert_eq!(rep.total_turns, 6);
        // 1 local turn out of 6
        assert_eq!(rep.models.local_turns, 1);
        assert!((rep.models.local_offload_share_pct - (100.0 / 6.0)).abs() < 1e-6);
        // Cache savings > 0 and penalty > 0
        assert!(rep.cache.est_cache_savings_usd > 0.0);
        assert!(rep.cache.est_cache_write_penalty_usd > 0.0);
        // Subagent spend = 8.0 (both turns on dev-b:claude:sub have parent_session_key)
        assert!((rep.subagent.subagent_cost_usd - 8.0).abs() < 1e-6);
        assert!((rep.subagent.primary_cost_usd - 22.0).abs() < 1e-6);
        assert_eq!(rep.subagent.subagent_sessions, 1);
        // Context tax
        assert_eq!(rep.context_tax.long_context_turns, 1);
        assert!((rep.context_tax.long_context_cost_usd - 10.0).abs() < 1e-6);
        assert_eq!(rep.context_tax.compactions, 1);
        assert_eq!(rep.context_tax.post_compaction_turns, 2);
        assert!((rep.context_tax.post_compaction_cost_usd - 12.0).abs() < 1e-6);
        // Waste: r1 ($6 split 3 ways = $2 each, all 3 error, 1 ci_poll) + r2 ($6 sleep) + rs1 ($5 ci_log)
        assert_eq!(rep.waste.error_calls, 3);
        assert_eq!(rep.waste.error_loop_sessions, 1);
        assert!((rep.waste.error_cost_usd - 6.0).abs() < 1e-6);
        assert!((rep.waste.ci_poll_cost_usd - 2.0).abs() < 1e-6);
        assert!((rep.waste.sleep_wait_cost_usd - 6.0).abs() < 1e-6);
        assert!((rep.waste.ci_log_cost_usd - 5.0).abs() < 1e-6);
        // Total unique waste cost = 6 + 6 + 5 = 17 (c2 is both error and ci_poll, counted once!)
        assert!((rep.waste.total_waste_cost_usd - 17.0).abs() < 1e-6);
        // Concurrency: block 1 has 3 sessions, block 2 has 1 session -> peak=3, avg=2.0
        assert_eq!(rep.concurrency.peak_block_concurrency, 3);
        assert!((rep.concurrency.avg_block_concurrency - 2.0).abs() < 1e-6);
        assert_eq!(rep.concurrency.heatmap.len(), 168);
        let mon_10 = &rep.concurrency.heatmap[10];
        assert_eq!(mon_10.weekday, 0);
        assert_eq!(mon_10.hour, 10);
        assert!((mon_10.cost_usd - 27.0).abs() < 1e-6);
        // Devices
        assert_eq!(rep.devices.len(), 2);
        assert_eq!(rep.devices[0].device_id, "dev-a");
        assert!((rep.devices[0].cost_usd - 22.0).abs() < 1e-6);
        assert_eq!(rep.devices[1].device_id, "dev-b");
        assert!((rep.devices[1].cost_usd - 8.0).abs() < 1e-6);
        // Work modes and unmapped_by_work_mode (dev-b:claude:sub has cwd=None -> research: 8.0)
        assert!((rep.unmapped_by_work_mode.get("research").copied().unwrap() - 8.0).abs() < 1e-6);
    }
}
