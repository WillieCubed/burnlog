//! Compaction-aware causal context-bloat attribution engine with exact cost conservation.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use burnlog_core::{IndexStore, RulesEngine, TokenCounts};
use burnlog_pricing::PricingResolver;
use serde::Serialize;

use crate::rollups::{QueryFilter, SqlTurnFilter, TOOL_CALL_JOIN};
use crate::shared::filtered_deduped_sessions;

#[derive(Debug, Clone, Serialize)]
pub struct BloatCategoryRow {
    pub category: String,
    pub rule_name: String,
    pub is_user_rule: bool,
    pub is_waste: bool,
    pub attributed_bloat_usd: f64,
    pub share_of_total_pct: f64,
    pub calls: usize,
    pub injected_mb: f64,
    pub est_injected_tokens: u64,
    pub avg_bloat_per_call_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BloatSessionRow {
    pub session_key: String,
    pub source: String,
    pub total_cost_usd: f64,
    pub direct_gen_usd: f64,
    pub baseline_ctx_usd: f64,
    pub tool_bloat_usd: f64,
    pub compactions: usize,
    pub top_category: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BloatReport {
    pub sessions_analyzed: usize,
    pub total_cost_usd: f64,
    pub direct_gen_usd: f64,
    pub baseline_ctx_usd: f64,
    pub attributed_tool_bloat_usd: f64,
    pub conservation_delta_usd: f64,
    pub by_category: Vec<BloatCategoryRow>,
    pub top_sessions: Vec<BloatSessionRow>,
}

struct TurnLite {
    turn_id: String,
    model: String,
    tokens: TokenCounts,
    cost_usd: f64,
}

struct ToolLite {
    category: String,
    payload_bytes: u64,
    est_tokens: u64,
}

/// Attribute every turn's context-carry cost (`input + cache_read + cache_write`) back to
/// the prior tool calls that injected tokens into the active context window, attenuating
/// weights on detected compaction drops (`ctx[t] < 0.6 * ctx[t-1]`).
///
/// Conservation invariant per session:
/// `abs((direct_gen_usd + baseline_ctx_usd + sum(attributed_bloat_usd)) - total_cost_usd) < 1e-6`.
pub fn query_bloat(
    store: &IndexStore,
    pricing: &PricingResolver,
    filter: &QueryFilter,
    limit: usize,
) -> Result<BloatReport> {
    query_bloat_with_rules(store, pricing, filter, limit, &RulesEngine::default())
}

/// Attribute context-carry cost across tool calls grouped through `rules`.
pub fn query_bloat_with_rules(
    store: &IndexStore,
    pricing: &PricingResolver,
    filter: &QueryFilter,
    limit: usize,
    rules: &RulesEngine,
) -> Result<BloatReport> {
    let sess_src: HashMap<String, String> = filtered_deduped_sessions(store, filter)?
        .into_iter()
        .map(|s| (s.session_key, s.source))
        .collect();
    let tf = SqlTurnFilter::from_query_in_tz(filter, rules.use_local_tz());

    let mut turns_by_sess: HashMap<String, Vec<TurnLite>> = HashMap::new();
    let mut kept_turns: HashSet<(String, String)> = HashSet::new();
    let mut seen_req_keys: HashSet<(String, String)> = HashSet::new();
    let t_sql = format!(
        "SELECT t.session_key, s.source, t.turn_id, t.model,
                t.input_tokens, t.output_tokens, t.cache_read_tokens,
                t.cache_write_5m_tokens, t.cache_write_1h_tokens, t.reasoning_tokens,
                t.cost_usd, t.request_key
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         {}
         ORDER BY t.session_key ASC, t.timestamp_ms ASC, t.turn_id ASC",
        tf.where_clause(false)
    );
    let mut t_stmt = store.conn().prepare(&t_sql)?;
    for row in t_stmt.query_map(tf.params(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            TurnLite {
                turn_id: r.get(2)?,
                model: r.get(3)?,
                tokens: TokenCounts {
                    input: r.get::<_, i64>(4)?.max(0) as u64,
                    output: r.get::<_, i64>(5)?.max(0) as u64,
                    cache_read: r.get::<_, i64>(6)?.max(0) as u64,
                    cache_write_5m: r.get::<_, i64>(7)?.max(0) as u64,
                    cache_write_1h: r.get::<_, i64>(8)?.max(0) as u64,
                    reasoning: r.get::<_, i64>(9)?.max(0) as u64,
                },
                cost_usd: r.get(10)?,
            },
            r.get::<_, Option<String>>(11)?,
        ))
    })? {
        let (sk, src, tl, request_key) = row?;
        if !sess_src.contains_key(&sk) {
            continue;
        }
        if let Some(ref rk) = request_key
            && !rk.is_empty()
            && !seen_req_keys.insert((src, rk.clone()))
        {
            continue;
        }
        kept_turns.insert((sk.clone(), tl.turn_id.clone()));
        turns_by_sess.entry(sk).or_default().push(tl);
    }

    let mut tools_by_sess: HashMap<String, HashMap<String, Vec<ToolLite>>> = HashMap::new();
    let mut cat_meta: HashMap<String, (String, bool, bool)> = HashMap::new();
    let c_sql = format!(
        "SELECT c.session_key, c.turn_id, c.tool_name, c.category, c.output_bytes + c.image_bytes,
                c.est_injected_tokens, c.program, c.is_ci_poll, c.is_ci_log, c.is_sleep_wait
         {TOOL_CALL_JOIN}
         {}",
        tf.where_clause(false)
    );
    let mut c_stmt = store.conn().prepare(&c_sql)?;
    for row in c_stmt.query_map(tf.params(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?.max(0) as u64,
            r.get::<_, i64>(5)?.max(0) as u64,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, i32>(7)? != 0,
            r.get::<_, i32>(8)? != 0,
            r.get::<_, i32>(9)? != 0,
        ))
    })? {
        let (sk, turn_id, tool_name, raw_cat, payload_bytes, est_tokens, program, p, l, w) = row?;
        if kept_turns.contains(&(sk.clone(), turn_id.clone())) {
            let m = rules.classify_call(&tool_name, program.as_deref(), &raw_cat, p || l || w);
            cat_meta
                .entry(m.category.clone())
                .or_insert((m.rule_name, m.is_user_rule, m.is_waste));
            tools_by_sess
                .entry(sk)
                .or_default()
                .entry(turn_id)
                .or_default()
                .push(ToolLite {
                    category: m.category,
                    payload_bytes,
                    est_tokens,
                });
        }
    }

    let mut cat_bloat: BTreeMap<String, (f64, usize, u64, u64)> = BTreeMap::new();
    let mut session_rows = Vec::new();
    let mut grand_total = 0.0f64;
    let mut grand_gen = 0.0f64;
    let mut grand_base = 0.0f64;
    let mut grand_tool = 0.0f64;
    let mut sessions_analyzed = 0usize;

    for (sk, turns) in turns_by_sess {
        if turns.is_empty() {
            continue;
        }
        let empty_map = HashMap::new();
        let tmap = tools_by_sess.get(&sk).unwrap_or(&empty_map);
        let res = analyze_session_bloat(&turns, tmap, pricing);
        sessions_analyzed += 1;
        grand_total += res.total_cost_usd;
        grand_gen += res.direct_gen_usd;
        grand_base += res.baseline_ctx_usd;
        grand_tool += res.tool_bloat_usd;

        let mut top_cat = "none".to_string();
        let mut top_val = 0.0f64;
        for (cat, (usd, calls, bytes, est_tok)) in res.by_category {
            if usd > top_val {
                top_val = usd;
                top_cat = cat.clone();
            }
            let e = cat_bloat.entry(cat).or_default();
            e.0 += usd;
            e.1 += calls;
            e.2 += bytes;
            e.3 += est_tok;
        }

        if res.tool_bloat_usd > 0.0 || res.total_cost_usd >= 1.0 {
            session_rows.push(BloatSessionRow {
                session_key: sk.clone(),
                source: sess_src[&sk].clone(),
                total_cost_usd: res.total_cost_usd,
                direct_gen_usd: res.direct_gen_usd,
                baseline_ctx_usd: res.baseline_ctx_usd,
                tool_bloat_usd: res.tool_bloat_usd,
                compactions: res.compactions,
                top_category: top_cat,
            });
        }
    }

    let denom = if grand_total > 0.0 { grand_total } else { 1.0 };
    let mut by_category: Vec<BloatCategoryRow> = cat_bloat
        .into_iter()
        .map(|(category, (usd, calls, bytes, est_tok))| {
            let (rule_name, is_user_rule, is_waste) = cat_meta
                .get(&category)
                .cloned()
                .unwrap_or_else(|| (format!("builtin:{category}"), false, false));
            BloatCategoryRow {
                category,
                rule_name,
                is_user_rule,
                is_waste,
                attributed_bloat_usd: usd,
                share_of_total_pct: usd / denom * 100.0,
                calls,
                injected_mb: bytes as f64 / 1e6,
                est_injected_tokens: est_tok,
                avg_bloat_per_call_usd: if calls > 0 { usd / calls as f64 } else { 0.0 },
            }
        })
        .collect();
    by_category.sort_by(|a, b| {
        b.attributed_bloat_usd
            .partial_cmp(&a.attributed_bloat_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    session_rows.sort_by(|a, b| {
        b.tool_bloat_usd
            .partial_cmp(&a.tool_bloat_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    session_rows.truncate(limit);

    let delta = ((grand_gen + grand_base + grand_tool) - grand_total).abs();
    Ok(BloatReport {
        sessions_analyzed,
        total_cost_usd: grand_total,
        direct_gen_usd: grand_gen,
        baseline_ctx_usd: grand_base,
        attributed_tool_bloat_usd: grand_tool,
        conservation_delta_usd: delta,
        by_category,
        top_sessions: session_rows,
    })
}

struct SessionBloatResult {
    total_cost_usd: f64,
    direct_gen_usd: f64,
    baseline_ctx_usd: f64,
    tool_bloat_usd: f64,
    compactions: usize,
    by_category: BTreeMap<String, (f64, usize, u64, u64)>,
}

fn analyze_session_bloat(
    turns: &[TurnLite],
    tools_by_turn: &HashMap<String, Vec<ToolLite>>,
    pricing: &PricingResolver,
) -> SessionBloatResult {
    let mut active_cat_weights: BTreeMap<String, f64> = BTreeMap::new();
    let mut cat_totals: BTreeMap<String, (f64, usize, u64, u64)> = BTreeMap::new();
    let mut total_cost = 0.0f64;
    let mut direct_gen = 0.0f64;
    let mut baseline_ctx = 0.0f64;
    let mut tool_bloat = 0.0f64;
    let mut compactions = 0usize;
    let mut prev_ctx = 0u64;
    let mut baseline_weight = 0.0f64;

    for turn in turns {
        total_cost += turn.cost_usd;
        let ctx_tokens = turn.tokens.context_tokens();

        // Initialize baseline system prompt weight from the first turn with context tokens.
        if prev_ctx == 0 && ctx_tokens > 0 {
            baseline_weight = (ctx_tokens as f64).max(1.0);
        }

        // Detect context compaction drops (>40% shrink) and attenuate carried weights.
        if prev_ctx > 0 && ctx_tokens > 0 && (ctx_tokens as f64) < 0.6 * (prev_ctx as f64) {
            compactions += 1;
            let decay = ((ctx_tokens as f64) / (prev_ctx as f64)).clamp(0.05, 0.25);
            for w in active_cat_weights.values_mut() {
                *w *= decay;
            }
            baseline_weight = (baseline_weight * decay).max((ctx_tokens as f64) * 0.2);
        }
        if ctx_tokens > 0 {
            prev_ctx = ctx_tokens;
        }

        // Split turn cost into context-carry vs generation scaled to exact `turn.cost_usd`.
        let (raw_ctx, raw_gen) = pricing.split_turn_cost(&turn.model, &turn.tokens);
        let raw_sum = raw_ctx + raw_gen;
        let (c_ctx, c_gen) = if raw_sum > 0.0 {
            (
                turn.cost_usd * (raw_ctx / raw_sum),
                turn.cost_usd * (raw_gen / raw_sum),
            )
        } else {
            let tok_sum = turn.tokens.total() as f64;
            if tok_sum > 0.0 {
                let ctx_frac = (ctx_tokens as f64 * 0.5)
                    / (ctx_tokens as f64 * 0.5
                        + (turn.tokens.output + turn.tokens.reasoning) as f64 * 2.5)
                        .max(1.0);
                (turn.cost_usd * ctx_frac, turn.cost_usd * (1.0 - ctx_frac))
            } else {
                (0.0, turn.cost_usd)
            }
        };

        direct_gen += c_gen;

        // Attribute this turn's context-carry cost across active prior tool weights + baseline.
        let active_tool_w: f64 = active_cat_weights.values().sum();
        let total_w = baseline_weight + active_tool_w;
        if total_w > 0.0 && c_ctx > 0.0 {
            let base_share = c_ctx * (baseline_weight / total_w);
            baseline_ctx += base_share;
            for (cat, &w) in &active_cat_weights {
                let share = c_ctx * (w / total_w);
                tool_bloat += share;
                cat_totals.entry(cat.clone()).or_default().0 += share;
            }
        } else {
            baseline_ctx += c_ctx;
        }

        // Inject this turn's tool outputs so they carry cost on all *subsequent* turns.
        if let Some(tcs) = tools_by_turn.get(&turn.turn_id) {
            for tc in tcs {
                let w = tc.est_tokens as f64;
                if w > 0.0 {
                    *active_cat_weights.entry(tc.category.clone()).or_default() += w;
                }
                let entry = cat_totals.entry(tc.category.clone()).or_default();
                entry.1 += 1;
                entry.2 += tc.payload_bytes;
                entry.3 += tc.est_tokens;
            }
        }
    }

    SessionBloatResult {
        total_cost_usd: total_cost,
        direct_gen_usd: direct_gen,
        baseline_ctx_usd: baseline_ctx,
        tool_bloat_usd: tool_bloat,
        compactions,
        by_category: cat_totals,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_pricing::ModelPrice;

    #[test]
    fn causal_bloat_conserves_exact_cost_across_compaction() {
        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(2.0),
                output_per_m: Some(10.0),
                cache_read_per_m: Some(0.2),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let turns = vec![
            TurnLite {
                turn_id: "t1".into(),
                model: "model-a".into(),
                tokens: TokenCounts {
                    input: 10_000,
                    output: 500,
                    ..Default::default()
                },
                cost_usd: 0.025,
            },
            TurnLite {
                turn_id: "t2".into(),
                model: "model-a".into(),
                tokens: TokenCounts {
                    input: 2_000,
                    cache_read: 50_000,
                    output: 500,
                    ..Default::default()
                },
                cost_usd: 0.019,
            },
            // Compaction drop: 52k -> 12k
            TurnLite {
                turn_id: "t3".into(),
                model: "model-a".into(),
                tokens: TokenCounts {
                    input: 2_000,
                    cache_read: 10_000,
                    output: 300,
                    ..Default::default()
                },
                cost_usd: 0.009,
            },
        ];
        let mut tools = HashMap::new();
        tools.insert(
            "t1".into(),
            vec![ToolLite {
                category: "images_and_screenshots".into(),
                payload_bytes: 5_000_000,
                est_tokens: 40_000,
            }],
        );
        let res = analyze_session_bloat(&turns, &tools, &pricing);
        assert_eq!(res.compactions, 1);
        assert!(res.tool_bloat_usd > 0.0);
        let sum = res.direct_gen_usd + res.baseline_ctx_usd + res.tool_bloat_usd;
        assert!((sum - res.total_cost_usd).abs() < 1e-9);
    }

    #[test]
    fn query_bloat_filters_dates_model_and_dedups_sessions_and_requests() {
        use burnlog_core::{ParseBatch, SessionRecord, ToolCallRecord, TurnRecord};
        use chrono::TimeZone;

        let ts = |y: i32, m: u32, d: u32, h: u32| -> i64 {
            chrono::Utc
                .with_ymd_and_hms(y, m, d, h, 0, 0)
                .single()
                .unwrap()
                .timestamp_millis()
        };
        let make_sess = |dev: &str, id: &str, start: i64, end: i64, cost: f64| SessionRecord {
            session_key: format!("{dev}:claude:{id}"),
            device_id: dev.into(),
            source: "claude".into(),
            native_id: id.into(),
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: None,
            org: None,
            project: None,
            repo: None,
            started_at_ms: start,
            ended_at_ms: end,
            duration_active_ms: 0,
            total_cost_usd: cost,
            is_local_model: false,
            raw_extra_json: None,
            work_mode: None,
            user_prompts: 0,
        };
        let make_turn =
            |sk: &str, tid: &str, model: &str, ts_ms: i64, cost: f64, rk: Option<&str>| {
                TurnRecord {
                    session_key: sk.into(),
                    turn_id: tid.into(),
                    parent_turn_id: None,
                    model: model.into(),
                    timestamp_ms: ts_ms,
                    cwd: None,
                    tokens: TokenCounts {
                        input: 5_000,
                        output: 500,
                        cache_read: 10_000,
                        ..Default::default()
                    },
                    cost_usd: cost,
                    is_unpriced: false,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: rk.map(str::to_string),
                }
            };
        let make_tc = |sk: &str, tid: &str, cid: &str| ToolCallRecord {
            session_key: sk.into(),
            turn_id: tid.into(),
            call_id: cid.into(),
            tool_name: "Bash".into(),
            category: "shell".into(),
            timestamp_ms: 0,
            duration_ms: Some(100),
            input_bytes: 0,
            output_bytes: 40_000,
            image_bytes: 0,
            est_injected_tokens: 10_000,
            is_error: false,
            is_ci_poll: false,
            is_ci_log: false,
            is_sleep_wait: false,
            git_commit_sha: None,
            program: None,
        };

        let mut store = IndexStore::open_in_memory().unwrap();
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![
                    make_sess(
                        "dev-a",
                        "s1",
                        ts(2026, 11, 10, 10),
                        ts(2026, 11, 10, 12),
                        1.0,
                    ),
                    make_sess(
                        "dev-b",
                        "s1",
                        ts(2026, 11, 10, 10),
                        ts(2026, 11, 10, 12),
                        5.0,
                    ),
                    make_sess(
                        "dev-b",
                        "s2",
                        ts(2026, 11, 10, 11),
                        ts(2026, 11, 10, 12),
                        4.0,
                    ),
                    make_sess(
                        "dev-b",
                        "old",
                        ts(2026, 10, 1, 10),
                        ts(2026, 10, 1, 11),
                        9.0,
                    ),
                    make_sess("dev-b", "undated", 0, 0, 2.0),
                ],
                turns: vec![
                    make_turn(
                        "dev-a:claude:s1",
                        "t1",
                        "claude-opus",
                        ts(2026, 11, 10, 10),
                        1.0,
                        Some("r1"),
                    ),
                    make_turn(
                        "dev-b:claude:s1",
                        "t1",
                        "claude-opus",
                        ts(2026, 11, 10, 10),
                        3.0,
                        Some("r1"),
                    ),
                    make_turn(
                        "dev-b:claude:s1",
                        "t2",
                        "claude-haiku",
                        ts(2026, 11, 10, 11),
                        2.0,
                        Some("r2"),
                    ),
                    // Duplicate request_key r1 in another session must be skipped.
                    make_turn(
                        "dev-b:claude:s2",
                        "t1",
                        "claude-opus",
                        ts(2026, 11, 10, 11),
                        3.0,
                        Some("r1"),
                    ),
                    make_turn(
                        "dev-b:claude:s2",
                        "t2",
                        "claude-opus",
                        ts(2026, 11, 10, 12),
                        1.0,
                        Some("r3"),
                    ),
                    make_turn(
                        "dev-b:claude:old",
                        "t1",
                        "claude-opus",
                        ts(2026, 10, 1, 10),
                        9.0,
                        None,
                    ),
                    make_turn("dev-b:claude:undated", "t1", "claude-opus", 0, 2.0, None),
                ],
                tool_calls: vec![
                    // upsert_parse_batch normalizes turn_id to request_key when set.
                    make_tc("dev-b:claude:s1", "r1", "c1"),
                    make_tc("dev-b:claude:s2", "r1", "c-dup"),
                ],
                ..Default::default()
            })
            .unwrap();

        let pricing = PricingResolver::from_models(BTreeMap::new());
        let rep = query_bloat(
            &store,
            &pricing,
            &QueryFilter {
                since: Some("2026-11-10".into()),
                until: Some("2026-11-10".into()),
                model: Some("OPUS".into()),
                ..QueryFilter::default()
            },
            10,
        )
        .unwrap();
        assert_eq!(rep.sessions_analyzed, 2);
        // dev-b:s1:t1 (3.0) + dev-b:s2:t2 (1.0); dup r1, haiku, old, undated excluded.
        assert!((rep.total_cost_usd - 4.0).abs() < 1e-6);
        assert!(rep.conservation_delta_usd < 1e-6);
        let shell_calls: usize = rep
            .by_category
            .iter()
            .filter(|c| c.category == "shell")
            .map(|c| c.calls)
            .sum();
        assert_eq!(shell_calls, 1);

        // include_undated pulls in the timestamp-0 opus turn (+2.0).
        let with_undated = query_bloat(
            &store,
            &pricing,
            &QueryFilter {
                since: Some("2026-11-10".into()),
                until: Some("2026-11-10".into()),
                model: Some("opus".into()),
                include_undated: true,
                ..QueryFilter::default()
            },
            10,
        )
        .unwrap();
        assert!((with_undated.total_cost_usd - 6.0).abs() < 1e-6);
    }
}
