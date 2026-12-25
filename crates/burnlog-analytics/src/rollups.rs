//! Core SQLite analytical queries: rollups, billing blocks, and ultra-fast statusline.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use burnlog_core::{IndexStore, TokenCounts};
use burnlog_pricing::PricingResolver;
use chrono::{DateTime, Datelike, TimeZone, Utc};
use serde::Serialize;

/// Common query filters shared across CLI and web API endpoints.
#[derive(Debug, Clone, Default)]
pub struct QueryFilter {
    pub since: Option<String>,
    pub until: Option<String>,
    pub device: Option<String>,
    pub source: Option<String>,
    pub model: Option<String>,
    pub include_undated: bool,
}

impl QueryFilter {
    pub fn bounds_ms(&self) -> (Option<i64>, Option<i64>) {
        let since_ms = self.since.as_deref().and_then(parse_date_start_ms);
        let until_ms = self.until.as_deref().and_then(parse_date_end_ms);
        (since_ms, until_ms)
    }
}

/// Aggregated spend and token row for `daily`, `weekly`, `monthly`, or `session`.
#[derive(Debug, Clone, Serialize)]
pub struct RollupRow {
    pub key: String,
    pub sessions: usize,
    pub turns: usize,
    pub tokens: TokenCounts,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub unpriced_turns: usize,
    pub sources: Vec<String>,
    pub models: Vec<String>,
}

/// Full rollup payload with grand totals and optional flat-fee plan summary.
#[derive(Debug, Clone, Serialize)]
pub struct RollupReport {
    pub granularity: String,
    pub rows: Vec<RollupRow>,
    pub total_sessions: usize,
    pub total_turns: usize,
    pub total_tokens: u64,
    pub total_cost_usd: f64,
    pub by_source: BTreeMap<String, SourceSummary>,
    pub plan_utilization: Option<PlanSummary>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SourceSummary {
    pub sessions: usize,
    pub turns: usize,
    pub tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanSummary {
    pub name: String,
    pub monthly_usd: f64,
    pub api_equivalent_usd: f64,
    pub utilization_pct: f64,
    pub effective_usd_per_m_tokens: f64,
}

/// 5-hour billing window row for `burnlog blocks`.
#[derive(Debug, Clone, Serialize)]
pub struct BillingBlock {
    pub block_start_iso: String,
    pub block_end_iso: String,
    pub is_active: bool,
    pub turns: usize,
    pub tokens: u64,
    pub cost_usd: f64,
    pub burn_rate_usd_per_hour: f64,
    pub projected_usd: f64,
    pub models: Vec<String>,
}

/// Compact output for `burnlog statusline`.
#[derive(Debug, Clone, Serialize)]
pub struct StatuslineSnapshot {
    pub today_usd: f64,
    pub active_block_usd: f64,
    pub burn_rate_usd_per_hr: f64,
    pub active_block_turns: usize,
    pub total_sessions: usize,
    pub total_usd: f64,
}

#[derive(Default)]
struct Acc {
    sessions: BTreeSet<String>,
    turns: usize,
    tokens: TokenCounts,
    cost: f64,
    unpriced: usize,
    sources: BTreeSet<String>,
    models: BTreeSet<String>,
}

/// Compute `daily`, `weekly`, `monthly`, or `session` rollup directly from SQLite.
pub fn query_rollup(
    store: &IndexStore,
    granularity: &str,
    filter: &QueryFilter,
    pricing: Option<&PricingResolver>,
    plan_name: Option<&str>,
) -> Result<RollupReport> {
    let (since_ms, until_ms) = filter.bounds_ms();
    let has_bounds = since_ms.is_some() || until_ms.is_some();

    let mut stmt = store.conn().prepare(
        "SELECT s.session_key, s.source, s.native_id, s.device_id,
                t.model, t.timestamp_ms,
                t.input_tokens, t.output_tokens, t.cache_read_tokens,
                t.cache_write_5m_tokens, t.cache_write_1h_tokens, t.reasoning_tokens,
                t.cost_usd, t.is_unpriced, t.request_key
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key",
    )?;

    let mut buckets: BTreeMap<String, Acc> = BTreeMap::new();
    let mut by_source: BTreeMap<String, (BTreeSet<String>, SourceSummary)> = BTreeMap::new();
    let mut all_sessions = BTreeSet::new();
    let mut seen_req_keys: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();
    let mut total_turns = 0usize;
    let mut total_tokens = 0u64;
    let mut total_cost = 0.0f64;

    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
            TokenCounts {
                input: r.get::<_, i64>(6)?.max(0) as u64,
                output: r.get::<_, i64>(7)?.max(0) as u64,
                cache_read: r.get::<_, i64>(8)?.max(0) as u64,
                cache_write_5m: r.get::<_, i64>(9)?.max(0) as u64,
                cache_write_1h: r.get::<_, i64>(10)?.max(0) as u64,
                reasoning: r.get::<_, i64>(11)?.max(0) as u64,
            },
            r.get::<_, f64>(12)?,
            r.get::<_, i32>(13)? != 0,
            r.get::<_, Option<String>>(14)?,
        ))
    })?;

    for row in rows {
        let (
            _sk,
            source,
            native_id,
            device_id,
            model,
            ts_ms,
            tokens,
            cost_usd,
            is_unpriced,
            request_key,
        ) = row?;
        if let Some(dev) = filter.device.as_deref()
            && device_id != dev
        {
            continue;
        }
        if let Some(src) = filter.source.as_deref()
            && source != src
        {
            continue;
        }
        if let Some(mf) = filter.model.as_deref()
            && !model
                .to_ascii_lowercase()
                .contains(&mf.to_ascii_lowercase())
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
        // Deduplicate forked/resumed transcripts sharing the same provider request_key.
        if let Some(ref rk) = request_key
            && !rk.is_empty()
            && !seen_req_keys.insert((source.clone(), rk.clone()))
        {
            continue;
        }

        let dedup_id = format!("{source}:{native_id}");
        let bucket_key = match granularity {
            "daily" => format_date_bucket(ts_ms, "day"),
            "weekly" => format_date_bucket(ts_ms, "week"),
            "monthly" => format_date_bucket(ts_ms, "month"),
            "session" => dedup_id.clone(),
            _ => format_date_bucket(ts_ms, "day"),
        };

        let acc = buckets.entry(bucket_key).or_default();
        acc.sessions.insert(dedup_id.clone());
        acc.turns += 1;
        acc.tokens.add_assign(&tokens);
        acc.cost += cost_usd;
        if is_unpriced {
            acc.unpriced += 1;
        }
        acc.sources.insert(source.clone());
        acc.models.insert(model);

        let (sset, ssum) = by_source.entry(source).or_default();
        sset.insert(dedup_id.clone());
        ssum.turns += 1;
        ssum.tokens += tokens.total();
        ssum.cost_usd += cost_usd;

        all_sessions.insert(dedup_id);
        total_turns += 1;
        total_tokens += tokens.total();
        total_cost += cost_usd;
    }

    let mut out_rows: Vec<RollupRow> = buckets
        .into_iter()
        .map(|(key, acc)| RollupRow {
            key,
            sessions: acc.sessions.len(),
            turns: acc.turns,
            total_tokens: acc.tokens.total(),
            tokens: acc.tokens,
            cost_usd: acc.cost,
            unpriced_turns: acc.unpriced,
            sources: acc.sources.into_iter().collect(),
            models: acc.models.into_iter().collect(),
        })
        .collect();

    if granularity == "session" {
        out_rows.sort_by(|a, b| {
            b.cost_usd
                .partial_cmp(&a.cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    } else {
        out_rows.sort_by(|a, b| b.key.cmp(&a.key));
    }

    let source_map = by_source
        .into_iter()
        .map(|(k, (sset, mut sum))| {
            sum.sessions = sset.len();
            (k, sum)
        })
        .collect();

    let plan_utilization = plan_name.and_then(|pname| {
        let p = pricing?.plan(pname)?;
        let api_eq = if let Some(psrc) = p.source.as_deref() {
            source_map_cost(&source_map, psrc)
        } else {
            total_cost
        };
        let util = if p.monthly_usd > 0.0 {
            api_eq / p.monthly_usd * 100.0
        } else {
            0.0
        };
        let eff = if total_tokens > 0 {
            p.monthly_usd / (total_tokens as f64 / 1_000_000.0)
        } else {
            0.0
        };
        Some(PlanSummary {
            name: p.label.clone().unwrap_or_else(|| pname.to_string()),
            monthly_usd: p.monthly_usd,
            api_equivalent_usd: api_eq,
            utilization_pct: util,
            effective_usd_per_m_tokens: eff,
        })
    });

    Ok(RollupReport {
        granularity: granularity.to_string(),
        rows: out_rows,
        total_sessions: all_sessions.len(),
        total_turns,
        total_tokens,
        total_cost_usd: total_cost,
        by_source: source_map,
        plan_utilization,
    })
}

fn source_map_cost(map: &BTreeMap<String, SourceSummary>, src: &str) -> f64 {
    map.get(src).map(|s| s.cost_usd).unwrap_or(0.0)
}

/// Group turns into 5-hour billing windows with burn-rate projection on active blocks.
pub fn query_blocks(
    store: &IndexStore,
    filter: &QueryFilter,
    now_ms: i64,
) -> Result<Vec<BillingBlock>> {
    const BLOCK_MS: i64 = 5 * 3600 * 1000;
    let (since_ms, until_ms) = filter.bounds_ms();
    let mut stmt = store.conn().prepare(
        "SELECT s.device_id, s.source, t.model, t.timestamp_ms,
                t.input_tokens + t.output_tokens + t.cache_read_tokens + t.cache_write_5m_tokens + t.cache_write_1h_tokens + t.reasoning_tokens,
                t.cost_usd
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         WHERE t.timestamp_ms > 0
         ORDER BY t.timestamp_ms ASC",
    )?;
    let mut blocks: BTreeMap<i64, (usize, u64, f64, BTreeSet<String>)> = BTreeMap::new();
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?.max(0) as u64,
            r.get::<_, f64>(5)?,
        ))
    })?;
    for row in rows {
        let (dev, src, model, ts, toks, cost) = row?;
        if let Some(d) = filter.device.as_deref()
            && dev != d
        {
            continue;
        }
        if let Some(s) = filter.source.as_deref()
            && src != s
        {
            continue;
        }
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
        let start = (ts / BLOCK_MS) * BLOCK_MS;
        let entry = blocks.entry(start).or_default();
        entry.0 += 1;
        entry.1 += toks;
        entry.2 += cost;
        entry.3.insert(model);
    }

    let mut out = Vec::with_capacity(blocks.len());
    for (start, (turns, tokens, cost, models)) in blocks.into_iter().rev() {
        let end = start + BLOCK_MS;
        let is_active = now_ms >= start && now_ms < end;
        let elapsed_hr = if is_active {
            ((now_ms - start).max(60_000) as f64) / 3_600_000.0
        } else {
            5.0
        };
        let burn = cost / elapsed_hr;
        let projected = if is_active { burn * 5.0 } else { cost };
        out.push(BillingBlock {
            block_start_iso: format_iso(start),
            block_end_iso: format_iso(end),
            is_active,
            turns,
            tokens,
            cost_usd: cost,
            burn_rate_usd_per_hour: burn,
            projected_usd: projected,
            models: models.into_iter().collect(),
        });
    }
    Ok(out)
}

/// Read-only sub-20ms query backing `burnlog statusline`.
pub fn query_statusline(store: &IndexStore, now_ms: i64) -> Result<StatuslineSnapshot> {
    const DAY_MS: i64 = 24 * 3600 * 1000;
    const BLOCK_MS: i64 = 5 * 3600 * 1000;
    let day_start = (now_ms / DAY_MS) * DAY_MS;
    let block_start = (now_ms / BLOCK_MS) * BLOCK_MS;

    let today_usd: f64 = store.conn().query_row(
        "SELECT COALESCE(SUM(cost_usd), 0.0) FROM turns WHERE timestamp_ms >= ?1",
        [day_start],
        |r| r.get(0),
    )?;
    let (active_block_usd, active_block_turns): (f64, i64) = store.conn().query_row(
        "SELECT COALESCE(SUM(cost_usd), 0.0), COUNT(*) FROM turns WHERE timestamp_ms >= ?1 AND timestamp_ms < ?2",
        [block_start, block_start + BLOCK_MS],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (total_sessions, total_usd): (i64, f64) = store.conn().query_row(
        "SELECT COUNT(*), COALESCE(SUM(total_cost_usd), 0.0) FROM sessions",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let elapsed_hr = ((now_ms - block_start).max(60_000) as f64) / 3_600_000.0;
    Ok(StatuslineSnapshot {
        today_usd,
        active_block_usd,
        burn_rate_usd_per_hr: active_block_usd / elapsed_hr,
        active_block_turns: active_block_turns.max(0) as usize,
        total_sessions: total_sessions.max(0) as usize,
        total_usd,
    })
}

fn format_date_bucket(ts_ms: i64, mode: &str) -> String {
    if ts_ms <= 0 {
        return "undated".to_string();
    }
    let Some(dt) = DateTime::from_timestamp_millis(ts_ms) else {
        return "undated".to_string();
    };
    match mode {
        "day" => dt.format("%Y-%m-%d").to_string(),
        "week" => {
            let iso = dt.iso_week();
            format!("{:04}-W{:02}", iso.year(), iso.week())
        }
        "month" => dt.format("%Y-%m").to_string(),
        _ => dt.format("%Y-%m-%d").to_string(),
    }
}

fn format_iso(ts_ms: i64) -> String {
    DateTime::from_timestamp_millis(ts_ms)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn parse_date_start_ms(s: &str) -> Option<i64> {
    let parts: Vec<i32> = s.split('-').filter_map(|p| p.parse().ok()).collect();
    if parts.len() == 3 {
        Utc.with_ymd_and_hms(parts[0], parts[1] as u32, parts[2] as u32, 0, 0, 0)
            .single()
            .map(|d| d.timestamp_millis())
    } else {
        None
    }
}

fn parse_date_end_ms(s: &str) -> Option<i64> {
    let parts: Vec<i32> = s.split('-').filter_map(|p| p.parse().ok()).collect();
    if parts.len() == 3 {
        Utc.with_ymd_and_hms(parts[0], parts[1] as u32, parts[2] as u32, 23, 59, 59)
            .single()
            .map(|d| d.timestamp_millis() + 999)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::{ParseBatch, SessionRecord, TurnRecord};

    #[test]
    fn computes_blocks_rollup_and_statusline() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let now = 1_760_000_000_000i64;
        let block_start = (now / (5 * 3600 * 1000)) * (5 * 3600 * 1000);
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![SessionRecord {
                    session_key: "d:claude:s1".into(),
                    device_id: "d".into(),
                    source: "claude".into(),
                    native_id: "s1".into(),
                    parent_session_key: None,
                    title_redacted: None,
                    cwd_primary: None,
                    org: None,
                    project: None,
                    repo: None,
                    started_at_ms: block_start + 1000,
                    ended_at_ms: block_start + 61_000,
                    duration_active_ms: 60_000,
                    total_cost_usd: 2.5,
                    is_local_model: false,
                    raw_extra_json: None,
                }],
                turns: vec![TurnRecord {
                    session_key: "d:claude:s1".into(),
                    turn_id: "t1".into(),
                    parent_turn_id: None,
                    model: "model-a".into(),
                    timestamp_ms: block_start + 1000,
                    cwd: None,
                    tokens: TokenCounts {
                        input: 1000,
                        output: 500,
                        ..Default::default()
                    },
                    cost_usd: 2.5,
                    is_unpriced: false,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: None,
                }],
                ..Default::default()
            })
            .unwrap();

        let sl = query_statusline(&store, block_start + 3_600_000).unwrap();
        assert!((sl.active_block_usd - 2.5).abs() < 1e-9);
        assert!((sl.burn_rate_usd_per_hr - 2.5).abs() < 1e-9);
        assert_eq!(sl.active_block_turns, 1);

        let blocks =
            query_blocks(&store, &QueryFilter::default(), block_start + 3_600_000).unwrap();
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].is_active);
        assert!((blocks[0].projected_usd - 12.5).abs() < 1e-9);

        let rep = query_rollup(&store, "daily", &QueryFilter::default(), None, None).unwrap();
        assert_eq!(rep.total_sessions, 1);
        assert!((rep.total_cost_usd - 2.5).abs() < 1e-9);
    }
}
