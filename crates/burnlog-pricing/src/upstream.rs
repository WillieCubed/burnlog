//! Upstream LiteLLM and `models.dev` pricing snapshot fetcher and normalizer.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use burnlog_core::ensure_parent_dir;

use crate::{ModelPrice, PricingSnapshot, pricing_cache_path};

const LITELLM_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const MODELS_DEV_URL: &str = "https://models.dev/api.json";

/// Fetch fresh LiteLLM and `models.dev` JSON, normalize, validate, and atomically write cache.
pub fn update_pricing_cache() -> Result<PricingSnapshot> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let ll: serde_json::Value = client
        .get(LITELLM_URL)
        .send()
        .context("failed to fetch LiteLLM pricing JSON")?
        .error_for_status()?
        .json()
        .context("failed to parse LiteLLM pricing JSON")?;
    let md: serde_json::Value = client
        .get(MODELS_DEV_URL)
        .send()
        .context("failed to fetch models.dev pricing JSON")?
        .error_for_status()?
        .json()
        .context("failed to parse models.dev pricing JSON")?;

    let models = merge_upstream_snapshots(&ll, &md);
    if models.is_empty() {
        anyhow::bail!("fetched pricing snapshots contained zero usable model entries");
    }
    let snap = PricingSnapshot {
        schema_version: 1,
        source: "litellm+models.dev".to_string(),
        unit: "usd_per_1m_tokens".to_string(),
        models,
    };
    let target = pricing_cache_path();
    ensure_parent_dir(&target)?;
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    let bytes = serde_json::to_vec(&snap)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&target)
        .map_err(|e| anyhow::anyhow!("failed to persist pricing cache: {}", e.error))?;
    Ok(snap)
}

fn per_m(v: Option<&serde_json::Value>) -> Option<f64> {
    let n = v?.as_f64()?;
    if n >= 0.0 {
        Some((n * 1_000_000.0 * 1_000_000.0).round() / 1_000_000.0)
    } else {
        None
    }
}

fn merge_upstream_snapshots(
    ll: &serde_json::Value,
    md: &serde_json::Value,
) -> BTreeMap<String, ModelPrice> {
    let mut map: BTreeMap<String, ModelPrice> = BTreeMap::new();
    if let Some(obj) = ll.as_object() {
        for (k, v) in obj {
            if k == "sample_spec" {
                continue;
            }
            let Some(m) = v.as_object() else { continue };
            if let Some(mode) = m.get("mode").and_then(|x| x.as_str())
                && !matches!(mode, "chat" | "completion" | "responses" | "reasoning")
            {
                continue;
            }
            let inp = per_m(m.get("input_cost_per_token"));
            let out_c = per_m(m.get("output_cost_per_token"));
            if inp.is_none() && out_c.is_none() {
                continue;
            }
            let (tier_at, t_in, t_out, t_cr, t_cw5, t_cw1) = {
                let i200 = per_m(m.get("input_cost_per_token_above_200k_tokens"));
                let o200 = per_m(m.get("output_cost_per_token_above_200k_tokens"));
                let cr200 = per_m(m.get("cache_read_input_token_cost_above_200k_tokens"));
                let cw200 = per_m(m.get("cache_creation_input_token_cost_above_200k_tokens"));
                let cw1_200 =
                    per_m(m.get("cache_creation_input_token_cost_above_200k_tokens_above_1hr"));
                if i200.is_some() || o200.is_some() || cr200.is_some() || cw200.is_some() {
                    (Some(200_000), i200, o200, cr200, cw200, cw1_200)
                } else {
                    let i272 = per_m(m.get("input_cost_per_token_above_272k_tokens"));
                    let o272 = per_m(m.get("output_cost_per_token_above_272k_tokens"));
                    let cr272 = per_m(m.get("cache_read_input_token_cost_above_272k_tokens"));
                    let cw272 = per_m(m.get("cache_creation_input_token_cost_above_272k_tokens"));
                    if i272.is_some() || o272.is_some() || cr272.is_some() || cw272.is_some() {
                        (Some(272_000), i272, o272, cr272, cw272, None)
                    } else {
                        (None, None, None, None, None, None)
                    }
                }
            };
            map.insert(
                k.to_ascii_lowercase(),
                ModelPrice {
                    input_per_m: inp,
                    output_per_m: out_c,
                    cache_read_per_m: per_m(m.get("cache_read_input_token_cost")),
                    cache_write_5m_per_m: per_m(m.get("cache_creation_input_token_cost")),
                    cache_write_1h_per_m: per_m(m.get("cache_creation_input_token_cost_above_1hr")),
                    reasoning_per_m: per_m(m.get("reasoning_cost_per_token")),
                    tier_at,
                    tier_in: t_in,
                    tier_out: t_out,
                    tier_cr: t_cr,
                    tier_cw5: t_cw5,
                    tier_cw1: t_cw1,
                },
            );
        }
    }
    for prov in [
        "anthropic",
        "openai",
        "google",
        "github-copilot",
        "deepseek",
        "xai",
        "mistral",
        "moonshotai",
        "zhipu",
        "qwen",
        "meta",
    ] {
        let Some(models) = md
            .get(prov)
            .and_then(|p| p.get("models"))
            .and_then(|m| m.as_object())
        else {
            continue;
        };
        for (mid, mval) in models {
            let Some(cost) = mval.get("cost").and_then(|c| c.as_object()) else {
                continue;
            };
            let inp = cost.get("input").and_then(|x| x.as_f64());
            let out_c = cost.get("output").and_then(|x| x.as_f64());
            if inp.is_none() && out_c.is_none() {
                continue;
            }
            let entry = ModelPrice {
                input_per_m: inp,
                output_per_m: out_c,
                cache_read_per_m: cost.get("cache_read").and_then(|x| x.as_f64()),
                cache_write_5m_per_m: cost.get("cache_write").and_then(|x| x.as_f64()),
                cache_write_1h_per_m: cost.get("cache_write_1h").and_then(|x| x.as_f64()),
                reasoning_per_m: cost.get("reasoning").and_then(|x| x.as_f64()),
                ..Default::default()
            };
            let low = mid.to_ascii_lowercase();
            map.entry(format!("{prov}/{low}"))
                .or_insert_with(|| entry.clone());
            map.entry(low).or_insert(entry);
        }
    }
    map
}
