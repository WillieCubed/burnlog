//! Per-model spend breakdown and local-model offload metrics.

use std::collections::BTreeMap;

use anyhow::Result;
use burnlog_core::{IndexStore, TokenCounts};
use serde::Serialize;

use crate::filter::QueryFilter;
use crate::rollups::SqlTurnFilter;
use crate::shared::filtered_deduped_sessions;

/// Aggregated spend and usage for a single normalized model identifier.
#[derive(Debug, Clone, Serialize)]
pub struct ModelRow {
    pub model: String,
    pub cost_usd: f64,
    pub share_pct: f64,
    pub turns: usize,
    pub tokens: u64,
    /// The same tokens split by billing bucket.
    pub token_counts: TokenCounts,
    pub is_local: bool,
}

/// Full model spend breakdown plus local-model offload ratio.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ModelBreakdown {
    pub rows: Vec<ModelRow>,
    pub local_offload_share_pct: f64,
    pub local_turns: usize,
    pub total_turns: usize,
    pub total_tokens: u64,
    pub total_cost_usd: f64,
}

#[derive(Default)]
struct ModelAcc {
    cost_usd: f64,
    turns: usize,
    local_turns: usize,
    tokens: TokenCounts,
}

/// Single-pass accumulator shared between standalone queries and `query_insights`.
#[derive(Default)]
pub(crate) struct ModelAccumulator {
    by_model: BTreeMap<String, ModelAcc>,
    local_turns: usize,
    total_turns: usize,
    total_tokens: u64,
    total_cost_usd: f64,
}

impl ModelAccumulator {
    pub(crate) fn record(
        &mut self,
        model: &str,
        tokens: &TokenCounts,
        cost_usd: f64,
        is_local: bool,
    ) {
        let key = if model.trim().is_empty() {
            "unknown"
        } else {
            model
        };
        let entry = self.by_model.entry(key.to_string()).or_default();
        entry.cost_usd += cost_usd;
        entry.turns += 1;
        entry.tokens.add_assign(tokens);
        if is_local {
            entry.local_turns += 1;
            self.local_turns += 1;
        }
        self.total_turns += 1;
        self.total_tokens = self.total_tokens.saturating_add(tokens.total());
        self.total_cost_usd += cost_usd;
    }

    pub(crate) fn finish(self) -> ModelBreakdown {
        let denom = if self.total_cost_usd > 0.0 {
            self.total_cost_usd
        } else {
            1.0
        };
        let mut rows: Vec<ModelRow> = self
            .by_model
            .into_iter()
            .map(|(model, acc)| ModelRow {
                model,
                cost_usd: acc.cost_usd,
                share_pct: acc.cost_usd / denom * 100.0,
                turns: acc.turns,
                tokens: acc.tokens.total(),
                token_counts: acc.tokens,
                is_local: acc.turns > 0 && acc.local_turns == acc.turns,
            })
            .collect();
        rows.sort_by(|a, b| {
            b.cost_usd
                .partial_cmp(&a.cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.turns.cmp(&a.turns))
                .then_with(|| a.model.cmp(&b.model))
        });
        let local_offload_share_pct = if self.total_turns > 0 {
            self.local_turns as f64 / self.total_turns as f64 * 100.0
        } else {
            0.0
        };
        ModelBreakdown {
            rows,
            local_offload_share_pct,
            local_turns: self.local_turns,
            total_turns: self.total_turns,
            total_tokens: self.total_tokens,
            total_cost_usd: self.total_cost_usd,
        }
    }
}

/// Compute per-model spend breakdown and local-model offload metrics from SQLite.
pub fn query_models(store: &IndexStore, filter: &QueryFilter) -> Result<ModelBreakdown> {
    use std::collections::HashSet;

    let allowed: HashSet<String> = filtered_deduped_sessions(store, filter)?
        .into_iter()
        .map(|s| s.session_key)
        .collect();
    let tf = SqlTurnFilter::from_query(filter);
    let sql = format!(
        "SELECT t.session_key, s.source, s.is_local_model, t.model,
                t.input_tokens, t.output_tokens, t.cache_read_tokens,
                t.cache_write_5m_tokens, t.cache_write_1h_tokens, t.reasoning_tokens,
                t.cost_usd, t.request_key
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         {}
         ORDER BY t.timestamp_ms ASC, t.session_key ASC, t.turn_id ASC",
        tf.where_clause(false)
    );
    let mut stmt = store.conn().prepare(&sql)?;
    let mut seen_req_keys: HashSet<(String, String)> = HashSet::new();
    let mut acc = ModelAccumulator::default();
    for row in stmt.query_map(tf.params(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i32>(2)? != 0,
            r.get::<_, String>(3)?,
            TokenCounts {
                input: r.get::<_, i64>(4)?.max(0) as u64,
                output: r.get::<_, i64>(5)?.max(0) as u64,
                cache_read: r.get::<_, i64>(6)?.max(0) as u64,
                cache_write_5m: r.get::<_, i64>(7)?.max(0) as u64,
                cache_write_1h: r.get::<_, i64>(8)?.max(0) as u64,
                reasoning: r.get::<_, i64>(9)?.max(0) as u64,
            },
            r.get::<_, f64>(10)?,
            r.get::<_, Option<String>>(11)?,
        ))
    })? {
        let (sk, src, is_local, model, tokens, cost_usd, req_key) = row?;
        if !allowed.contains(&sk) {
            continue;
        }
        if let Some(ref rk) = req_key
            && !rk.is_empty()
            && !seen_req_keys.insert((src, rk.clone()))
        {
            continue;
        }
        acc.record(&model, &tokens, cost_usd, is_local);
    }
    Ok(acc.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::{ParseBatch, SessionRecord, TurnRecord};

    #[test]
    fn computes_model_shares_and_local_offload_ratio() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let make_sess = |dev: &str, src: &str, id: &str, is_local: bool, cost: f64| SessionRecord {
            session_key: format!("{dev}:{src}:{id}"),
            device_id: dev.into(),
            source: src.into(),
            native_id: id.into(),
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: None,
            org: None,
            project: None,
            repo: None,
            started_at_ms: 1_760_000_000_000,
            ended_at_ms: 1_760_000_060_000,
            duration_active_ms: 60_000,
            total_cost_usd: cost,
            is_local_model: is_local,
            raw_extra_json: None,
            work_mode: None,
            user_prompts: 1,
        };
        let make_turn =
            |sk: &str, tid: &str, model: &str, toks: u64, cost: f64, rk: Option<&str>| TurnRecord {
                session_key: sk.into(),
                turn_id: tid.into(),
                parent_turn_id: None,
                model: model.into(),
                timestamp_ms: 1_760_000_000_000,
                cwd: None,
                tokens: TokenCounts {
                    input: toks,
                    ..Default::default()
                },
                cost_usd: cost,
                is_unpriced: false,
                duration_ms: None,
                is_sidechain: false,
                request_key: rk.map(str::to_string),
            };
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![
                    make_sess("dev-a", "claude", "s1", false, 8.0),
                    make_sess("dev-a", "claude", "s2", false, 2.0),
                    make_sess("dev-a", "ollama", "l1", true, 0.0),
                ],
                turns: vec![
                    make_turn("dev-a:claude:s1", "t1", "model-a", 1_000, 8.0, Some("r1")),
                    // Duplicate request key must be dropped.
                    make_turn("dev-a:claude:s2", "t1", "model-a", 1_000, 8.0, Some("r1")),
                    make_turn("dev-a:claude:s2", "t2", "model-b", 500, 2.0, Some("r2")),
                    make_turn("dev-a:ollama:l1", "t1", "local-m1", 2_000, 0.0, None),
                    make_turn("dev-a:ollama:l1", "t2", "local-m1", 2_000, 0.0, None),
                ],
                ..Default::default()
            })
            .unwrap();

        let breakdown = query_models(&store, &QueryFilter::default()).unwrap();
        assert_eq!(breakdown.total_turns, 4);
        assert_eq!(breakdown.local_turns, 2);
        assert!((breakdown.local_offload_share_pct - 50.0).abs() < 1e-6);
        assert_eq!(breakdown.rows.len(), 3);
        assert_eq!(breakdown.rows[0].model, "model-a");
        assert!((breakdown.rows[0].share_pct - 80.0).abs() < 1e-6);
        assert!(!breakdown.rows[0].is_local);
        assert_eq!(breakdown.rows[1].model, "model-b");
        assert!((breakdown.rows[1].share_pct - 20.0).abs() < 1e-6);
        assert_eq!(breakdown.rows[2].model, "local-m1");
        assert!(breakdown.rows[2].is_local);
        assert_eq!(breakdown.rows[2].tokens, 4_000);
        assert_eq!(breakdown.rows[2].token_counts.input, 4_000);
        assert_eq!(breakdown.total_tokens, 5_500);
        let row_cost: f64 = breakdown.rows.iter().map(|r| r.cost_usd).sum();
        assert!((row_cost - breakdown.total_cost_usd).abs() < 1e-9);
    }
}
