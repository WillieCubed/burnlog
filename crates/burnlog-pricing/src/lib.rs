//! Bundled LiteLLM and models.dev pricing snapshots, local overrides, cache-write tiers, and plan utilization.

mod aliases;
mod upstream;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use burnlog_core::{TokenCounts, cache_dir, config_dir};
use serde::{Deserialize, Serialize};

use aliases::candidate_keys;
pub use upstream::update_pricing_cache;

const BUNDLED_SNAPSHOT: &str = include_str!("../snapshots/pricing_snapshot.json");

#[derive(Debug, Clone)]
enum CachedLookup {
    Override(Arc<str>),
    Cache(Arc<str>),
    Bundled(Arc<str>),
}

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
#[derive(Debug)]
pub struct PricingResolver {
    bundled: BTreeMap<String, ModelPrice>,
    cached: BTreeMap<String, ModelPrice>,
    overrides: PricingOverrides,
    snapshot_source: String,
    lookup_cache: RwLock<HashMap<String, Option<CachedLookup>>>,
}

impl Clone for PricingResolver {
    fn clone(&self) -> Self {
        Self {
            bundled: self.bundled.clone(),
            cached: self.cached.clone(),
            overrides: self.overrides.clone(),
            snapshot_source: self.snapshot_source.clone(),
            lookup_cache: RwLock::new(HashMap::new()),
        }
    }
}

impl PricingResolver {
    /// Load bundled snapshot plus optional cached update and `pricing.toml` overrides.
    pub fn load_default() -> Result<Self> {
        Self::load_from_paths(&pricing_cache_path(), &pricing_overrides_path())
    }

    fn load_from_paths(cached_path: &Path, overrides_path: &Path) -> Result<Self> {
        let bundled: PricingSnapshot =
            serde_json::from_str(BUNDLED_SNAPSHOT).context("corrupt bundled pricing snapshot")?;
        let (cached, source) = if cached_path.is_file() {
            match fs::read_to_string(cached_path)
                .with_context(|| format!("failed to read pricing cache {}", cached_path.display()))
                .and_then(|s| {
                    serde_json::from_str::<PricingSnapshot>(&s).with_context(|| {
                        format!("failed to parse pricing cache {}", cached_path.display())
                    })
                }) {
                Ok(snap) => (snap.models, format!("cache ({})", snap.source)),
                Err(err) => {
                    eprintln!("warning: ignoring invalid pricing cache: {err:#}");
                    (BTreeMap::new(), format!("bundled ({})", bundled.source))
                }
            }
        } else {
            (BTreeMap::new(), format!("bundled ({})", bundled.source))
        };
        let overrides = match load_overrides(overrides_path) {
            Ok(o) => o,
            Err(err) => {
                eprintln!("warning: ignoring invalid pricing overrides: {err:#}");
                PricingOverrides::default()
            }
        };
        Ok(Self {
            bundled: bundled.models,
            cached,
            overrides,
            snapshot_source: source,
            lookup_cache: RwLock::new(HashMap::new()),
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
            lookup_cache: RwLock::new(HashMap::new()),
        }
    }

    #[cfg(test)]
    fn from_layers(
        bundled: BTreeMap<String, ModelPrice>,
        cached: BTreeMap<String, ModelPrice>,
        overrides: BTreeMap<String, ModelPrice>,
    ) -> Self {
        Self {
            bundled,
            cached,
            overrides: PricingOverrides {
                models: overrides,
                plans: BTreeMap::new(),
            },
            snapshot_source: "test".to_string(),
            lookup_cache: RwLock::new(HashMap::new()),
        }
    }

    pub fn snapshot_source(&self) -> &str {
        &self.snapshot_source
    }

    /// Count unique model keys across overrides, cached snapshot, and bundled snapshot.
    pub fn model_count(&self) -> usize {
        let mut keys: HashSet<&str> = HashSet::with_capacity(
            self.bundled.len().max(self.cached.len()) + self.overrides.models.len(),
        );
        keys.extend(self.bundled.keys().map(String::as_str));
        keys.extend(self.cached.keys().map(String::as_str));
        keys.extend(self.overrides.models.keys().map(String::as_str));
        keys.len()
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

    fn resolve_cached(&self, hit: CachedLookup) -> Option<(&ModelPrice, &'static str)> {
        match hit {
            CachedLookup::Override(k) => self
                .overrides
                .models
                .get(k.as_ref())
                .map(|p| (p, "override")),
            CachedLookup::Cache(k) => self.cached.get(k.as_ref()).map(|p| (p, "cache")),
            CachedLookup::Bundled(k) => self.bundled.get(k.as_ref()).map(|p| (p, "bundled")),
        }
    }

    /// Look up pricing using exact match, provider-prefix stripping, and date-suffix fallback.
    ///
    /// Results (including misses) are memoized by raw model string so repeated turns skip
    /// alias normalization and candidate allocation.
    pub fn lookup(&self, model: &str) -> Option<(&ModelPrice, &'static str)> {
        if let Ok(guard) = self.lookup_cache.read()
            && let Some(entry) = guard.get(model)
        {
            return entry.clone().and_then(|hit| self.resolve_cached(hit));
        }

        let cleaned = model.trim().to_ascii_lowercase();
        let resolved = if cleaned.is_empty() || cleaned == "unknown" || cleaned == "<synthetic>" {
            None
        } else {
            let mut found = None;
            for cand in candidate_keys(&cleaned) {
                if self.overrides.models.contains_key(&cand) {
                    found = Some(CachedLookup::Override(Arc::from(cand)));
                    break;
                }
                if self.cached.contains_key(&cand) {
                    found = Some(CachedLookup::Cache(Arc::from(cand)));
                    break;
                }
                if self.bundled.contains_key(&cand) {
                    found = Some(CachedLookup::Bundled(Arc::from(cand)));
                    break;
                }
            }
            found
        };

        if let Ok(mut guard) = self.lookup_cache.write() {
            guard.insert(model.to_string(), resolved.clone());
        }
        resolved.and_then(|hit| self.resolve_cached(hit))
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

    /// Recompute `(cost_usd, is_unpriced)` for an existing turn using current pricing rules.
    ///
    /// Returns `(usd, false)` when a price matches, or preserves `(fallback_cost_usd, true)`
    /// (defaulting to `0.0`) when the model remains unpriced.
    pub fn reprice_cost(
        &self,
        model: &str,
        tokens: &TokenCounts,
        context_window_hint: Option<u64>,
        fallback_cost_usd: Option<f64>,
    ) -> (f64, bool) {
        match self.cost(model, tokens, context_window_hint) {
            Some(usd) => (usd, false),
            None => (fallback_cost_usd.unwrap_or(0.0), true),
        }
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

/// Load a `pricing.toml` override file, returning an empty default only when absent.
pub fn load_overrides(path: &Path) -> Result<PricingOverrides> {
    if !path.is_file() {
        return Ok(PricingOverrides::default());
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read pricing overrides {}", path.display()))?;
    toml::from_str(&raw)
        .with_context(|| format!("failed to parse pricing overrides {}", path.display()))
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

    #[test]
    fn model_count_deduplicates_overlapping_layers() {
        let price = ModelPrice {
            input_per_m: Some(1.0),
            output_per_m: Some(2.0),
            ..Default::default()
        };
        let mut bundled = BTreeMap::new();
        bundled.insert("shared".into(), price.clone());
        bundled.insert("only-bundled".into(), price.clone());

        let mut cached = BTreeMap::new();
        cached.insert("shared".into(), price.clone());
        cached.insert("only-cached".into(), price.clone());

        let mut overrides = BTreeMap::new();
        overrides.insert("shared".into(), price.clone());
        overrides.insert("only-cached".into(), price.clone());
        overrides.insert("only-override".into(), price);

        let resolver = PricingResolver::from_layers(bundled, cached, overrides);
        assert_eq!(resolver.model_count(), 4);
    }

    #[test]
    fn lookup_is_memoized_and_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PricingResolver>();

        let mut models = BTreeMap::new();
        models.insert(
            "model-alpha".into(),
            ModelPrice {
                input_per_m: Some(4.0),
                output_per_m: Some(8.0),
                ..Default::default()
            },
        );
        let resolver = PricingResolver::from_models(models);
        assert_eq!(resolver.lookup_cache.read().unwrap().len(), 0);

        let first = resolver.lookup("anthropic/model-alpha-20260101").unwrap();
        assert_eq!(first.1, "override");
        assert_eq!(first.0.input_per_m, Some(4.0));
        assert_eq!(resolver.lookup_cache.read().unwrap().len(), 1);

        let second = resolver.lookup("anthropic/model-alpha-20260101").unwrap();
        assert_eq!(second.1, "override");
        assert_eq!(second.0.output_per_m, Some(8.0));
        assert_eq!(resolver.lookup_cache.read().unwrap().len(), 1);

        assert!(resolver.lookup("missing-model").is_none());
        assert_eq!(resolver.lookup_cache.read().unwrap().len(), 2);
        assert!(resolver.lookup("missing-model").is_none());
        assert_eq!(resolver.lookup_cache.read().unwrap().len(), 2);

        // Clone stays usable and preserves lookup behavior.
        let cloned = resolver.clone();
        assert!(cloned.lookup("anthropic/model-alpha-20260101").is_some());
    }

    #[test]
    fn cache_read_fallback_consistent_and_reprice_helper_works() {
        let mut models = BTreeMap::new();
        models.insert(
            "tier-model".into(),
            ModelPrice {
                input_per_m: Some(2.0),
                output_per_m: Some(10.0),
                tier_at: Some(100_000),
                tier_in: Some(4.0),
                tier_out: Some(20.0),
                ..Default::default()
            },
        );
        let resolver = PricingResolver::from_models(models);

        let below = TokenCounts {
            cache_read: 50_000,
            ..Default::default()
        };
        // Below tier: cache_read falls back to r_in * 0.1 = 0.2 per M.
        let cost_below = resolver.cost("tier-model", &below, None).unwrap();
        assert!((cost_below - (50_000.0 * 0.2 / 1_000_000.0)).abs() < 1e-12);

        let above = TokenCounts {
            input: 120_000,
            cache_read: 50_000,
            ..Default::default()
        };
        // Above tier: cache_read falls back to tier_in * 0.1 = 0.4 per M.
        let cost_above = resolver.cost("tier-model", &above, None).unwrap();
        let expected_above = (120_000.0 * 4.0 + 50_000.0 * 0.4) / 1_000_000.0;
        assert!((cost_above - expected_above).abs() < 1e-12);

        assert_eq!(
            resolver.reprice_cost("tier-model", &below, None, Some(9.9)),
            (cost_below, false)
        );
        assert_eq!(
            resolver.reprice_cost("unpriced-model", &below, None, Some(1.25)),
            (1.25, true)
        );
        assert_eq!(
            resolver.reprice_cost("unpriced-model", &below, None, None),
            (0.0, true)
        );
    }

    #[test]
    fn load_overrides_errors_on_malformed_toml_and_default_warns_safely() {
        let dir = std::env::temp_dir().join(format!("burnlog-pricing-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let bad_toml = dir.join("pricing.toml");
        fs::write(&bad_toml, "[models.bad\nin = nope").unwrap();

        let err = load_overrides(&bad_toml).unwrap_err();
        assert!(format!("{err:#}").contains("failed to parse pricing overrides"));

        let missing = dir.join("does-not-exist.toml");
        let empty = load_overrides(&missing).unwrap();
        assert!(empty.models.is_empty());

        let bad_cache = dir.join("pricing.json");
        fs::write(&bad_cache, "{not valid json").unwrap();
        let resolver = PricingResolver::load_from_paths(&bad_cache, &bad_toml).unwrap();
        assert!(resolver.model_count() > 1000);
        assert!(resolver.snapshot_source().starts_with("bundled ("));

        let _ = fs::remove_dir_all(&dir);
    }
}
