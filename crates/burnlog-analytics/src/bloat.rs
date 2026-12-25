//! Compaction-aware causal context-bloat attribution engine with exact cost conservation.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use burnlog_core::{IndexStore, TokenCounts};
use burnlog_pricing::PricingResolver;
use serde::Serialize;

use crate::rollups::QueryFilter;

#[derive(Debug, Clone, Serialize)]
pub struct BloatCategoryRow {
    pub category: String,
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
    ts_ms: i64,
    tokens: TokenCounts,
    cost_usd: f64,
}

struct ToolLite {
    turn_id: String,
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
    let mut sess_src: HashMap<String, String> = HashMap::new();
    let mut s_stmt = store
        .conn()
        .prepare("SELECT session_key, source, device_id FROM sessions")?;
    for row in s_stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (sk, src, dev) = row?;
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
        sess_src.insert(sk, src);
    }

    let mut turns_by_sess: HashMap<String, Vec<TurnLite>> = HashMap::new();
    let mut t_stmt = store.conn().prepare(
        "SELECT session_key, turn_id, model, timestamp_ms,
                input_tokens, output_tokens, cache_read_tokens,
                cache_write_5m_tokens, cache_write_1h_tokens, reasoning_tokens, cost_usd
         FROM turns
         ORDER BY session_key ASC, timestamp_ms ASC, turn_id ASC",
    )?;
    for row in t_stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            TurnLite {
                turn_id: r.get(1)?,
                model: r.get(2)?,
                ts_ms: r.get(3)?,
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
        ))
    })? {
        let (sk, tl) = row?;
        if sess_src.contains_key(&sk) {
            turns_by_sess.entry(sk).or_default().push(tl);
        }
    }

    let mut tools_by_sess: HashMap<String, HashMap<String, Vec<ToolLite>>> = HashMap::new();
    let mut c_stmt = store.conn().prepare(
        "SELECT session_key, turn_id, category, output_bytes + image_bytes, est_injected_tokens
         FROM tool_calls",
    )?;
    for row in c_stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            ToolLite {
                turn_id: r.get(1)?,
                category: r.get(2)?,
                payload_bytes: r.get::<_, i64>(3)?.max(0) as u64,
                est_tokens: r.get::<_, i64>(4)?.max(0) as u64,
            },
        ))
    })? {
        let (sk, tc) = row?;
        if sess_src.contains_key(&sk) {
            tools_by_sess
                .entry(sk)
                .or_default()
                .entry(tc.turn_id.clone())
                .or_default()
                .push(tc);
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
        .map(
            |(category, (usd, calls, bytes, est_tok))| BloatCategoryRow {
                category,
                attributed_bloat_usd: usd,
                share_of_total_pct: usd / denom * 100.0,
                calls,
                injected_mb: bytes as f64 / 1e6,
                est_injected_tokens: est_tok,
                avg_bloat_per_call_usd: if calls > 0 { usd / calls as f64 } else { 0.0 },
            },
        )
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
        let _ = turn.ts_ms;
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
                ts_ms: 1000,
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
                ts_ms: 2000,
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
                ts_ms: 3000,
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
                turn_id: "t1".into(),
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
}
