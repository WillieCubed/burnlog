//! Bundled LiteLLM and models.dev pricing snapshots, local overrides, cache-write tiers, and plan utilization.

mod aliases;
mod upstream;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use burnlog_core::{TokenCounts, cache_dir, config_dir};
use serde::{Deserialize, Serialize};

use aliases::candidate_keys;
pub use upstream::update_pricing_cache;

const BUNDLED_SNAPSHOT: &str = include_str!("../snapshots/pricing_snapshot.json");

/// Per-million-token pricing entry with optional long-context tier and 5m/1h cache writes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelPrice {
    #[serde(rename = "in", default)]
    pub input_per_m: Option<f64>,
    #[serde(rename = "out", default)]
    pub output_per_m: Option<f64>,
    #[serde(rename = "cr", default)]
    pub cache_read_per_m: Option<f64>,
    #[serde(rename = "cw5", default)]
    pub cache_write_5m_per_m: Option<f64>,
    #[serde(rename = "cw1", default)]
    pub cache_write_1h_per_m: Option<f64>,
    #[serde(rename = "reason", default)]
    pub reasoning_per_m: Option<f64>,
    #[serde(default)]
    pub tier_at: Option<u64>,
    #[serde(default)]
    pub tier_in: Option<f64>,
    #[serde(default)]
    pub tier_out: Option<f64>,
    #[serde(default)]
    pub tier_cr: Option<f64>,
    #[serde(default)]
    pub tier_cw5: Option<f64>,
    #[serde(default)]
    pub tier_cw1: Option<f64>,
}

/// On-disk JSON snapshot format stored in `snapshots/pricing_snapshot.json` and cache.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PricingSnapshot {
    pub schema_version: u32,
    pub source: String,
    pub unit: String,
    pub models: BTreeMap<String, ModelPrice>,
}

/// Flat-fee subscription plan definition in `pricing.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanConfig {
    pub monthly_usd: f64,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

/// User override file at `~/.config/burnlog/pricing.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PricingOverrides {
    #[serde(default)]
    pub models: BTreeMap<String, ModelPrice>,
    #[serde(default)]
    pub plans: BTreeMap<String, PlanConfig>,
}

/// Resolver applying precedence: `pricing.toml` -> cached update -> bundled snapshot.
#[derive(Debug, Clone)]
pub struct PricingResolver {
    bundled: BTreeMap<String, ModelPrice>,
    cached: BTreeMap<String, ModelPrice>,
    overrides: PricingOverrides,
    snapshot_source: String,
}

impl PricingResolver {
    /// Load bundled snapshot plus optional cached update and `pricing.toml` overrides.
    pub fn load_default() -> Result<Self> {
        let bundled: PricingSnapshot =
            serde_json::from_str(BUNDLED_SNAPSHOT).context("corrupt bundled pricing snapshot")?;
        let cached_path = pricing_cache_path();
        let (cached, source) = if cached_path.is_file() {
            match fs::read_to_string(&cached_path)
                .ok()
                .and_then(|s| serde_json::from_str::<PricingSnapshot>(&s).ok())
            {
                Some(snap) => (snap.models, format!("cache ({})", snap.source)),
                None => (BTreeMap::new(), format!("bundled ({})", bundled.source)),
            }
        } else {
            (BTreeMap::new(), format!("bundled ({})", bundled.source))
        };
        let overrides = load_overrides(&pricing_overrides_path());
        Ok(Self {
            bundled: bundled.models,
            cached,
            overrides,
            snapshot_source: source,
        })
    }

    /// Construct a resolver from explicit override models (for unit tests).
    pub fn from_models(models: BTreeMap<String, ModelPrice>) -> Self {
        Self {
            bundled: BTreeMap::new(),
            cached: BTreeMap::new(),
            overrides: PricingOverrides {
                models,
                plans: BTreeMap::new(),
            },
            snapshot_source: "test".to_string(),
        }
    }

    pub fn snapshot_source(&self) -> &str {
        &self.snapshot_source
    }

    pub fn model_count(&self) -> usize {
        self.bundled.len() + self.cached.len() + self.overrides.models.len()
    }

    pub fn plan(&self, name: &str) -> Option<&PlanConfig> {
        self.overrides.plans.get(name)
    }

    pub fn plans(&self) -> &BTreeMap<String, PlanConfig> {
        &self.overrides.plans
    }

    pub fn list_models(&self, filter: Option<&str>) -> Vec<(String, ModelPrice, &'static str)> {
        let needle = filter.map(|s| s.to_ascii_lowercase());
        let mut combined: BTreeMap<String, (ModelPrice, &'static str)> = BTreeMap::new();
        for (k, v) in &self.bundled {
            combined.insert(k.clone(), (v.clone(), "bundled"));
        }
        for (k, v) in &self.cached {
            combined.insert(k.clone(), (v.clone(), "cache"));
        }
        for (k, v) in &self.overrides.models {
            combined.insert(k.clone(), (v.clone(), "override"));
        }
        combined
            .into_iter()
            .filter(|(k, _)| needle.as_deref().map(|n| k.contains(n)).unwrap_or(true))
            .map(|(k, (v, src))| (k, v, src))
            .collect()
    }

    /// Look up pricing using exact match, provider-prefix stripping, and date-suffix fallback.
    pub fn lookup(&self, model: &str) -> Option<(&ModelPrice, &'static str)> {
        let cleaned = model.trim().to_ascii_lowercase();
        if cleaned.is_empty() || cleaned == "unknown" || cleaned == "<synthetic>" {
            return None;
        }
        for cand in candidate_keys(&cleaned) {
            if let Some(p) = self.overrides.models.get(&cand) {
                return Some((p, "override"));
            }
            if let Some(p) = self.cached.get(&cand) {
                return Some((p, "cache"));
            }
            if let Some(p) = self.bundled.get(&cand) {
                return Some((p, "bundled"));
            }
        }
        None
    }

    /// Compute USD cost for a turn, applying long-context tiers and 5m/1h cache-write rates.
    pub fn cost(
        &self,
        model: &str,
        tokens: &TokenCounts,
        context_window_hint: Option<u64>,
    ) -> Option<f64> {
        let (price, _src) = self.lookup(model)?;
        let ctx_tokens = context_window_hint.unwrap_or_else(|| tokens.context_tokens());
        let above_tier = price.tier_at.map(|thr| ctx_tokens > thr).unwrap_or(false);

        let r_in = if above_tier {
            price.tier_in.or(price.input_per_m).unwrap_or(0.0)
        } else {
            price.input_per_m.unwrap_or(0.0)
        };
        let r_out = if above_tier {
            price.tier_out.or(price.output_per_m).unwrap_or(0.0)
        } else {
            price.output_per_m.unwrap_or(0.0)
        };
        let r_cr = if above_tier {
            price
                .tier_cr
                .or(price.cache_read_per_m)
                .unwrap_or(r_in * 0.1)
        } else {
            price.cache_read_per_m.unwrap_or(0.0)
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
        let r_reason = price.reasoning_per_m.unwrap_or(r_out);

        let usd = (tokens.input as f64 * r_in
            + tokens.output as f64 * r_out
            + tokens.cache_read as f64 * r_cr
            + tokens.cache_write_5m as f64 * r_cw5
            + tokens.cache_write_1h as f64 * r_cw1
            + tokens.reasoning as f64 * r_reason)
            / 1_000_000.0;
        Some(usd)
    }

    /// Split a turn's cost into `(context_carry_usd, generation_usd)` using the same pricing rules.
    pub fn split_turn_cost(&self, model: &str, tokens: &TokenCounts) -> (f64, f64) {
        let ctx_only = TokenCounts {
            input: tokens.input,
            cache_read: tokens.cache_read,
            cache_write_5m: tokens.cache_write_5m,
            cache_write_1h: tokens.cache_write_1h,
            ..Default::default()
        };
        let gen_only = TokenCounts {
            output: tokens.output,
            reasoning: tokens.reasoning,
            ..Default::default()
        };
        let hint = Some(tokens.context_tokens());
        match (
            self.cost(model, &ctx_only, hint),
            self.cost(model, &gen_only, hint),
        ) {
            (Some(c), Some(g)) => (c, g),
            _ => (0.0, 0.0),
        }
    }
}

pub fn pricing_cache_path() -> PathBuf {
    cache_dir().join("pricing.json")
}

pub fn pricing_overrides_path() -> PathBuf {
    config_dir().join("pricing.toml")
}

fn load_overrides(path: &Path) -> PricingOverrides {
    if !path.is_file() {
        return PricingOverrides::default();
    }
    fs::read_to_string(path)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_snapshot_loads_and_prices_tiers_and_cache_writes() {
        let mut models = BTreeMap::new();
        models.insert(
            "model-a".to_string(),
            ModelPrice {
                input_per_m: Some(3.0),
                output_per_m: Some(15.0),
                cache_read_per_m: Some(0.3),
                cache_write_5m_per_m: Some(3.75),
                cache_write_1h_per_m: Some(6.0),
                tier_at: Some(200_000),
                tier_in: Some(6.0),
                tier_out: Some(22.5),
                tier_cr: Some(0.6),
                tier_cw5: Some(7.5),
                tier_cw1: Some(12.0),
                ..Default::default()
            },
        );
        let resolver = PricingResolver::from_models(models);
        let base = TokenCounts {
            input: 100_000,
            output: 10_000,
            cache_read: 50_000,
            cache_write_5m: 20_000,
            cache_write_1h: 10_000,
            reasoning: 0,
        };
        let cost_base = resolver
            .cost("anthropic/model-a-20260101", &base, None)
            .unwrap();
        let expected_base =
            (100_000.0 * 3.0 + 10_000.0 * 15.0 + 50_000.0 * 0.3 + 20_000.0 * 3.75 + 10_000.0 * 6.0)
                / 1_000_000.0;
        assert!((cost_base - expected_base).abs() < 1e-9);

        let high = TokenCounts {
            input: 250_000,
            output: 10_000,
            ..Default::default()
        };
        let cost_high = resolver.cost("model-a", &high, None).unwrap();
        let expected_high = (250_000.0 * 6.0 + 10_000.0 * 22.5) / 1_000_000.0;
        assert!((cost_high - expected_high).abs() < 1e-9);
        assert!(resolver.cost("unknown-model-xyz", &base, None).is_none());

        let bundled = PricingResolver::load_default().unwrap();
        assert!(bundled.model_count() > 1000);
    }

    #[test]
    fn resolves_dot_to_hyphen_and_effort_and_gemini_aliases() {
        let mut models = BTreeMap::new();
        models.insert(
            "model-a-4-6".to_string(),
            ModelPrice {
                input_per_m: Some(5.0),
                output_per_m: Some(25.0),
                ..Default::default()
            },
        );
        models.insert(
            "claude-model-b-5-5".to_string(),
            ModelPrice {
                input_per_m: Some(2.0),
                output_per_m: Some(10.0),
                ..Default::default()
            },
        );
        models.insert(
            "gemini-codename".to_string(),
            ModelPrice {
                input_per_m: Some(1.5),
                output_per_m: Some(7.5),
                ..Default::default()
            },
        );
        let resolver = PricingResolver::from_models(models);
        assert!(resolver.lookup("claude-model-b-5.5").is_some());
        assert!(resolver.lookup("claude-model-b-5-5-medium").is_some());
        assert!(resolver.lookup("claude-model-b-5-5-tiered-high").is_some());
        assert!(resolver.lookup("gemini-4-codename").is_some());
        assert!(resolver.lookup("gemini-codename-n").is_some());
        assert!(resolver.lookup("gemini-4-codename-control").is_some());
    }
}
