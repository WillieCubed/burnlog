//! Prompt-cache efficiency metrics, savings, and write-penalty estimates.

use std::collections::HashSet;

use anyhow::Result;
use burnlog_core::{IndexStore, TokenCounts};
use burnlog_pricing::PricingResolver;
use serde::Serialize;

use crate::filter::QueryFilter;
use crate::rollups::SqlTurnFilter;
use crate::shared::filtered_deduped_sessions;

/// Aggregated prompt-cache hit rate, token buckets, and USD delta estimates.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CacheEfficiency {
    pub cache_hit_rate_pct: f64,
    pub cache_read_tokens: u64,
    pub cache_write_5m_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub input_tokens: u64,
    pub est_cache_savings_usd: f64,
    pub est_cache_write_penalty_usd: f64,
}

/// Single-pass accumulator shared between standalone queries and `query_insights`.
#[derive(Default)]
pub(crate) struct CacheAccumulator {
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_write_5m_tokens: u64,
    cache_write_1h_tokens: u64,
    est_cache_savings_usd: f64,
    est_cache_write_penalty_usd: f64,
}

impl CacheAccumulator {
    pub(crate) fn record(&mut self, model: &str, tokens: &TokenCounts, pricing: &PricingResolver) {
        self.input_tokens = self.input_tokens.saturating_add(tokens.input);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(tokens.cache_read);
        self.cache_write_5m_tokens = self
            .cache_write_5m_tokens
            .saturating_add(tokens.cache_write_5m);
        self.cache_write_1h_tokens = self
            .cache_write_1h_tokens
            .saturating_add(tokens.cache_write_1h);

        let Some((price, _)) = pricing.lookup(model) else {
            return;
        };
        let ctx_tokens = tokens.context_tokens();
        let above_tier = price.tier_at.map(|thr| ctx_tokens > thr).unwrap_or(false);
        let r_in = if above_tier {
            price.tier_in.or(price.input_per_m).unwrap_or(0.0)
        } else {
            price.input_per_m.unwrap_or(0.0)
        };
        let r_cr = if above_tier {
            price
                .tier_cr
                .or(price.cache_read_per_m)
                .unwrap_or(r_in * 0.1)
        } else {
            price.cache_read_per_m.unwrap_or(r_in * 0.1)
        };
        let r_cw5 = if above_tier {
            price
                .tier_cw5
                .or(price.cache_write_5m_per_m)
                .unwrap_or(r_in * 1.25)
        } else {
            price.cache_write_5m_per_m.unwrap_or(r_in * 1.25)
        };
        let r_cw1 = if above_tier {
            price
                .tier_cw1
                .or(price.cache_write_1h_per_m)
                .unwrap_or(r_in * 2.0)
        } else {
            price.cache_write_1h_per_m.unwrap_or(r_in * 2.0)
        };

        self.est_cache_savings_usd +=
            tokens.cache_read as f64 * (r_in - r_cr).max(0.0) / 1_000_000.0;
        self.est_cache_write_penalty_usd += (tokens.cache_write_5m as f64
            * (r_cw5 - r_in).max(0.0)
            + tokens.cache_write_1h as f64 * (r_cw1 - r_in).max(0.0))
            / 1_000_000.0;
    }

    pub(crate) fn finish(self) -> CacheEfficiency {
        let prompt_tokens = self
            .input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_5m_tokens)
            .saturating_add(self.cache_write_1h_tokens);
        let cache_hit_rate_pct = if prompt_tokens > 0 {
            self.cache_read_tokens as f64 / prompt_tokens as f64 * 100.0
        } else {
            0.0
        };
        CacheEfficiency {
            cache_hit_rate_pct,
            cache_read_tokens: self.cache_read_tokens,
            cache_write_5m_tokens: self.cache_write_5m_tokens,
            cache_write_1h_tokens: self.cache_write_1h_tokens,
            input_tokens: self.input_tokens,
            est_cache_savings_usd: self.est_cache_savings_usd,
            est_cache_write_penalty_usd: self.est_cache_write_penalty_usd,
        }
    }
}

/// Compute prompt-cache efficiency metrics across deduplicated turns matching `filter`.
pub fn query_cache(
    store: &IndexStore,
    pricing: &PricingResolver,
    filter: &QueryFilter,
) -> Result<CacheEfficiency> {
    let allowed: HashSet<String> = filtered_deduped_sessions(store, filter)?
        .into_iter()
        .map(|s| s.session_key)
        .collect();
    let tf = SqlTurnFilter::from_query(filter);
    let sql = format!(
        "SELECT t.session_key, s.source, t.model,
                t.input_tokens, t.output_tokens, t.cache_read_tokens,
                t.cache_write_5m_tokens, t.cache_write_1h_tokens, t.reasoning_tokens,
                t.request_key
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         {}
         ORDER BY t.timestamp_ms ASC, t.session_key ASC, t.turn_id ASC",
        tf.where_clause(false)
    );
    let mut stmt = store.conn().prepare(&sql)?;
    let mut seen_req_keys: HashSet<(String, String)> = HashSet::new();
    let mut acc = CacheAccumulator::default();
    for row in stmt.query_map(tf.params(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            TokenCounts {
                input: r.get::<_, i64>(3)?.max(0) as u64,
                output: r.get::<_, i64>(4)?.max(0) as u64,
                cache_read: r.get::<_, i64>(5)?.max(0) as u64,
                cache_write_5m: r.get::<_, i64>(6)?.max(0) as u64,
                cache_write_1h: r.get::<_, i64>(7)?.max(0) as u64,
                reasoning: r.get::<_, i64>(8)?.max(0) as u64,
            },
            r.get::<_, Option<String>>(9)?,
        ))
    })? {
        let (sk, src, model, tokens, req_key) = row?;
        if !allowed.contains(&sk) {
            continue;
        }
        if let Some(ref rk) = req_key
            && !rk.is_empty()
            && !seen_req_keys.insert((src, rk.clone()))
        {
            continue;
        }
        acc.record(&model, &tokens, pricing);
    }
    Ok(acc.finish())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use burnlog_pricing::ModelPrice;

    #[test]
    fn computes_hit_rate_savings_and_write_penalties_with_tiers() {
        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(4.0),
                output_per_m: Some(20.0),
                cache_read_per_m: Some(0.4),
                cache_write_5m_per_m: Some(5.0),
                cache_write_1h_per_m: Some(8.0),
                tier_at: Some(200_000),
                tier_in: Some(8.0),
                tier_cr: Some(0.8),
                tier_cw5: Some(10.0),
                tier_cw1: Some(16.0),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let mut acc = CacheAccumulator::default();
        // Base tier: 100k ctx total -> 70k cache read, 10k input, 10k cw5, 10k cw1
        acc.record(
            "model-a",
            &TokenCounts {
                input: 10_000,
                cache_read: 70_000,
                cache_write_5m: 10_000,
                cache_write_1h: 10_000,
                ..Default::default()
            },
            &pricing,
        );
        // Long-context tier: 250k ctx -> 200k cache read, 50k input
        acc.record(
            "model-a",
            &TokenCounts {
                input: 50_000,
                cache_read: 200_000,
                ..Default::default()
            },
            &pricing,
        );
        let eff = acc.finish();
        assert_eq!(eff.input_tokens, 60_000);
        assert_eq!(eff.cache_read_tokens, 270_000);
        assert_eq!(eff.cache_write_5m_tokens, 10_000);
        assert_eq!(eff.cache_write_1h_tokens, 10_000);
        // 270k / 350k
        assert!((eff.cache_hit_rate_pct - (270_000.0 / 350_000.0 * 100.0)).abs() < 1e-6);
        let expected_savings = (70_000.0 * 3.6 + 200_000.0 * 7.2) / 1_000_000.0;
        let expected_penalty = (10_000.0 * 1.0 + 10_000.0 * 4.0) / 1_000_000.0;
        assert!((eff.est_cache_savings_usd - expected_savings).abs() < 1e-9);
        assert!((eff.est_cache_write_penalty_usd - expected_penalty).abs() < 1e-9);
    }

    #[test]
    fn handles_empty_and_unpriced_turns() {
        let pricing = PricingResolver::from_models(BTreeMap::new());
        let mut acc = CacheAccumulator::default();
        acc.record(
            "unknown-model",
            &TokenCounts {
                input: 1_000,
                cache_read: 1_000,
                ..Default::default()
            },
            &pricing,
        );
        let eff = acc.finish();
        assert!((eff.cache_hit_rate_pct - 50.0).abs() < 1e-6);
        assert_eq!(eff.est_cache_savings_usd, 0.0);
        assert_eq!(eff.est_cache_write_penalty_usd, 0.0);
    }
}
