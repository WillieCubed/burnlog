//! Core SQLite analytical queries: rollups, billing blocks, and ultra-fast statusline.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::Result;
use burnlog_core::{IndexStore, TokenCounts};
use burnlog_pricing::PricingResolver;
use chrono::{DateTime, Datelike, Local, TimeZone};
use serde::Serialize;

pub use crate::filter::QueryFilter;
use crate::models::{ModelAccumulator, ModelRow};
use crate::shared::filtered_deduped_sessions;

/// Escape `\`, `%`, and `_` and wrap in `%...%` for case-insensitive SQL `LIKE ... ESCAPE '\'`.
pub(crate) fn sql_like_contains_pattern(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len() + 2);
    out.push('%');
    for ch in needle.to_ascii_lowercase().chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out.push('%');
    out
}

/// Joins each tool call to its turn and session.
///
/// `CROSS JOIN` fixes the order in SQLite. Left to choose, it starts from `turns` and reads every
/// tool call in the session for each turn, which takes minutes when sessions are long.
pub(crate) const TOOL_CALL_JOIN: &str = "FROM tool_calls c
         CROSS JOIN turns t ON t.session_key = c.session_key AND t.turn_id = c.turn_id
         CROSS JOIN sessions s ON s.session_key = t.session_key";

/// Normalized `QueryFilter` predicates pushed directly into SQLite `WHERE` clauses.
pub(crate) struct SqlTurnFilter {
    pub(crate) since_ms: Option<i64>,
    pub(crate) until_ms: Option<i64>,
    pub(crate) device: Option<String>,
    pub(crate) source: Option<String>,
    pub(crate) model_like: Option<String>,
    pub(crate) include_undated: bool,
}

impl SqlTurnFilter {
    pub(crate) fn from_query(filter: &QueryFilter) -> Self {
        Self::from_query_in_tz(filter, false)
    }

    pub(crate) fn from_query_in_tz(filter: &QueryFilter, use_local_tz: bool) -> Self {
        let (since_ms, until_ms) = filter.bounds_ms_in_tz(use_local_tz);
        let model_like = filter
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(sql_like_contains_pattern);
        Self {
            since_ms,
            until_ms,
            device: filter.device.clone(),
            source: filter.source.clone(),
            model_like,
            include_undated: filter.include_undated,
        }
    }

    pub(crate) fn has_bounds(&self) -> bool {
        self.since_ms.is_some() || self.until_ms.is_some()
    }

    /// SQL `WHERE` predicate for `turns t JOIN sessions s ON s.session_key = t.session_key`.
    pub(crate) fn where_clause(&self, require_dated: bool) -> &'static str {
        if require_dated || (self.has_bounds() && !self.include_undated) {
            "WHERE t.timestamp_ms > 0
               AND (?1 IS NULL OR s.device_id = ?1)
               AND (?2 IS NULL OR s.source = ?2)
               AND (?3 IS NULL OR LOWER(t.model) LIKE ?3 ESCAPE '\\')
               AND (?4 IS NULL OR t.timestamp_ms >= ?4)
               AND (?5 IS NULL OR t.timestamp_ms <= ?5)"
        } else if self.has_bounds() {
            "WHERE (?1 IS NULL OR s.device_id = ?1)
               AND (?2 IS NULL OR s.source = ?2)
               AND (?3 IS NULL OR LOWER(t.model) LIKE ?3 ESCAPE '\\')
               AND (t.timestamp_ms <= 0
                    OR ((?4 IS NULL OR t.timestamp_ms >= ?4)
                        AND (?5 IS NULL OR t.timestamp_ms <= ?5)))"
        } else {
            "WHERE (?1 IS NULL OR s.device_id = ?1)
               AND (?2 IS NULL OR s.source = ?2)
               AND (?3 IS NULL OR LOWER(t.model) LIKE ?3 ESCAPE '\\')
               AND (?4 IS NULL OR t.timestamp_ms >= ?4)
               AND (?5 IS NULL OR t.timestamp_ms <= ?5)"
        }
    }

    pub(crate) fn params(&self) -> [&dyn rusqlite::ToSql; 5] {
        [
            &self.device,
            &self.source,
            &self.model_like,
            &self.since_ms,
            &self.until_ms,
        ]
    }
}

/// When `filter.model` is set, return summed cost per session from matching, deduplicated turns.
pub(crate) fn filtered_session_costs_by_model(
    store: &IndexStore,
    filter: &QueryFilter,
    allowed_sessions: &HashSet<String>,
) -> Result<Option<std::collections::HashMap<String, f64>>> {
    let tf = SqlTurnFilter::from_query(filter);
    if tf.model_like.is_none() {
        return Ok(None);
    }
    let sql = format!(
        "SELECT t.session_key, s.source, t.cost_usd, t.request_key
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         {}
         ORDER BY t.timestamp_ms ASC, t.session_key ASC, t.turn_id ASC",
        tf.where_clause(false)
    );
    let mut stmt = store.conn().prepare(&sql)?;
    let mut seen_req_keys: HashSet<(String, String)> = HashSet::new();
    let mut costs: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    let rows = stmt.query_map(tf.params(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    for row in rows {
        let (sk, src, cost, req_key) = row?;
        if !allowed_sessions.contains(&sk) {
            continue;
        }
        if let Some(ref rk) = req_key
            && !rk.is_empty()
            && !seen_req_keys.insert((src, rk.clone()))
        {
            continue;
        }
        *costs.entry(sk).or_default() += cost;
    }
    Ok(Some(costs))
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
    /// Spend per model in this row. Filled only by [`query_rollup_by_model`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub by_model: Vec<ModelRow>,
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
    by_model: ModelAccumulator,
}

/// Compute `daily`, `weekly`, `monthly`, or `session` rollup directly from SQLite.
pub fn query_rollup(
    store: &IndexStore,
    granularity: &str,
    filter: &QueryFilter,
    pricing: Option<&PricingResolver>,
    plan_name: Option<&str>,
) -> Result<RollupReport> {
    rollup(store, granularity, filter, pricing, plan_name, false, false)
}

/// Compute a rollup using local timezone day/week/month boundaries when `use_local_tz` is true.
pub fn query_rollup_with_tz(
    store: &IndexStore,
    granularity: &str,
    filter: &QueryFilter,
    pricing: Option<&PricingResolver>,
    plan_name: Option<&str>,
    use_local_tz: bool,
) -> Result<RollupReport> {
    rollup(
        store,
        granularity,
        filter,
        pricing,
        plan_name,
        false,
        use_local_tz,
    )
}

/// The same rollup as [`query_rollup`], with each row also split by model.
pub fn query_rollup_by_model(
    store: &IndexStore,
    granularity: &str,
    filter: &QueryFilter,
    pricing: Option<&PricingResolver>,
    plan_name: Option<&str>,
) -> Result<RollupReport> {
    rollup(store, granularity, filter, pricing, plan_name, true, false)
}

/// The same rollup as [`query_rollup_by_model`], honoring local timezone when requested.
pub fn query_rollup_by_model_with_tz(
    store: &IndexStore,
    granularity: &str,
    filter: &QueryFilter,
    pricing: Option<&PricingResolver>,
    plan_name: Option<&str>,
    use_local_tz: bool,
) -> Result<RollupReport> {
    rollup(
        store,
        granularity,
        filter,
        pricing,
        plan_name,
        true,
        use_local_tz,
    )
}

fn rollup(
    store: &IndexStore,
    granularity: &str,
    filter: &QueryFilter,
    pricing: Option<&PricingResolver>,
    plan_name: Option<&str>,
    by_model: bool,
    use_local_tz: bool,
) -> Result<RollupReport> {
    let deduped = filtered_deduped_sessions(store, filter)?;
    let allowed_sessions: HashSet<String> = deduped.into_iter().map(|s| s.session_key).collect();
    let tf = SqlTurnFilter::from_query_in_tz(filter, use_local_tz);
    let sql = format!(
        "SELECT s.session_key, s.source, s.native_id,
                t.model, t.timestamp_ms,
                t.input_tokens, t.output_tokens, t.cache_read_tokens,
                t.cache_write_5m_tokens, t.cache_write_1h_tokens, t.reasoning_tokens,
                t.cost_usd, t.is_unpriced, t.request_key, s.is_local_model
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         {}
         ORDER BY t.timestamp_ms ASC, t.session_key ASC, t.turn_id ASC",
        tf.where_clause(false)
    );
    let mut stmt = store.conn().prepare(&sql)?;

    let mut buckets: BTreeMap<String, Acc> = BTreeMap::new();
    let mut by_source: BTreeMap<String, (BTreeSet<String>, SourceSummary)> = BTreeMap::new();
    let mut all_sessions = BTreeSet::new();
    let mut seen_req_keys: HashSet<(String, String)> = HashSet::new();
    let mut total_turns = 0usize;
    let mut total_tokens = 0u64;
    let mut total_cost = 0.0f64;

    let rows = stmt.query_map(tf.params(), |r| {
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
            r.get::<_, i32>(14)? != 0,
        ))
    })?;

    for row in rows {
        let (
            sk,
            source,
            native_id,
            model,
            ts_ms,
            tokens,
            cost_usd,
            is_unpriced,
            request_key,
            is_local,
        ) = row?;
        if !allowed_sessions.contains(&sk) {
            continue;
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
            "daily" => format_date_bucket(ts_ms, "day", use_local_tz),
            "weekly" => format_date_bucket(ts_ms, "week", use_local_tz),
            "monthly" => format_date_bucket(ts_ms, "month", use_local_tz),
            "session" => dedup_id.clone(),
            _ => format_date_bucket(ts_ms, "day", use_local_tz),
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
        if by_model {
            acc.by_model.record(&model, &tokens, cost_usd, is_local);
        }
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
            by_model: acc.by_model.finish().rows,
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
    let deduped = filtered_deduped_sessions(store, filter)?;
    let allowed_sessions: HashSet<String> = deduped.into_iter().map(|s| s.session_key).collect();
    let tf = SqlTurnFilter::from_query(filter);
    let sql = format!(
        "SELECT s.session_key, s.source, t.model, t.timestamp_ms,
                t.input_tokens + t.output_tokens + t.cache_read_tokens + t.cache_write_5m_tokens + t.cache_write_1h_tokens + t.reasoning_tokens,
                t.cost_usd, t.request_key
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         {}
         ORDER BY t.timestamp_ms ASC, t.session_key ASC, t.turn_id ASC",
        tf.where_clause(true)
    );
    let mut stmt = store.conn().prepare(&sql)?;
    let mut blocks: BTreeMap<i64, (usize, u64, f64, BTreeSet<String>)> = BTreeMap::new();
    let mut seen_req_keys: HashSet<(String, String)> = HashSet::new();
    let rows = stmt.query_map(tf.params(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?.max(0) as u64,
            r.get::<_, f64>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;
    for row in rows {
        let (sk, src, model, ts, toks, cost, request_key) = row?;
        if !allowed_sessions.contains(&sk) {
            continue;
        }
        if let Some(ref rk) = request_key
            && !rk.is_empty()
            && !seen_req_keys.insert((src, rk.clone()))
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
    query_statusline_with_tz(store, now_ms, false)
}

/// Read-only statusline query using local midnight for `today_usd` when `use_local_tz` is true.
pub fn query_statusline_with_tz(
    store: &IndexStore,
    now_ms: i64,
    use_local_tz: bool,
) -> Result<StatuslineSnapshot> {
    const DAY_MS: i64 = 24 * 3600 * 1000;
    const BLOCK_MS: i64 = 5 * 3600 * 1000;
    let day_start = if use_local_tz {
        DateTime::from_timestamp_millis(now_ms)
            .map(|dt| {
                let d = dt.with_timezone(&Local).date_naive();
                d.and_hms_opt(0, 0, 0)
                    .and_then(|ndt| Local.from_local_datetime(&ndt).earliest())
                    .map(|ldt| ldt.timestamp_millis())
                    .unwrap_or((now_ms / DAY_MS) * DAY_MS)
            })
            .unwrap_or((now_ms / DAY_MS) * DAY_MS)
    } else {
        (now_ms / DAY_MS) * DAY_MS
    };
    let block_start = (now_ms / BLOCK_MS) * BLOCK_MS;

    let deduped = filtered_deduped_sessions(store, &QueryFilter::default())?;
    let total_sessions = deduped.len();
    let total_usd: f64 = deduped.iter().map(|s| s.total_cost_usd).sum();
    let allowed_sessions: HashSet<String> = deduped.into_iter().map(|s| s.session_key).collect();

    let min_ts = day_start.min(block_start);
    let mut stmt = store.conn().prepare(
        "SELECT t.session_key, s.source, t.timestamp_ms, t.cost_usd, t.request_key
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         WHERE t.timestamp_ms >= ?1
         ORDER BY t.timestamp_ms ASC, t.session_key ASC, t.turn_id ASC",
    )?;
    let mut seen_req_keys: HashSet<(String, String)> = HashSet::new();
    let mut today_usd = 0.0f64;
    let mut active_block_usd = 0.0f64;
    let mut active_block_turns = 0usize;
    let rows = stmt.query_map([min_ts], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, f64>(3)?,
            r.get::<_, Option<String>>(4)?,
        ))
    })?;
    for row in rows {
        let (sk, src, ts_ms, cost, request_key) = row?;
        if !allowed_sessions.contains(&sk) {
            continue;
        }
        if let Some(ref rk) = request_key
            && !rk.is_empty()
            && !seen_req_keys.insert((src, rk.clone()))
        {
            continue;
        }
        if ts_ms >= day_start {
            today_usd += cost;
        }
        if ts_ms >= block_start && ts_ms < block_start + BLOCK_MS {
            active_block_usd += cost;
            active_block_turns += 1;
        }
    }
    let elapsed_hr = ((now_ms - block_start).max(60_000) as f64) / 3_600_000.0;
    Ok(StatuslineSnapshot {
        today_usd,
        active_block_usd,
        burn_rate_usd_per_hr: active_block_usd / elapsed_hr,
        active_block_turns,
        total_sessions,
        total_usd,
    })
}

fn format_date_bucket(ts_ms: i64, mode: &str, use_local_tz: bool) -> String {
    if ts_ms <= 0 {
        return "undated".to_string();
    }
    let Some(dt) = DateTime::from_timestamp_millis(ts_ms) else {
        return "undated".to_string();
    };
    if use_local_tz {
        let ldt = dt.with_timezone(&Local);
        return match mode {
            "day" => ldt.format("%Y-%m-%d").to_string(),
            "week" => {
                let iso = ldt.iso_week();
                format!("{:04}-W{:02}", iso.year(), iso.week())
            }
            "month" => ldt.format("%Y-%m").to_string(),
            _ => ldt.format("%Y-%m-%d").to_string(),
        };
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    use burnlog_core::{ParseBatch, SessionRecord, TurnRecord};

    #[test]
    fn model_breakdown_adds_up_to_each_row() {
        const DAY_MS: i64 = 86_400_000;
        let start = 1_760_000_000_000i64;
        let mut store = IndexStore::open_in_memory().unwrap();
        let session = |id: &str| SessionRecord {
            session_key: format!("d:claude:{id}"),
            device_id: "d".into(),
            source: "claude".into(),
            native_id: id.into(),
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: None,
            org: None,
            project: None,
            repo: None,
            started_at_ms: start,
            ended_at_ms: start + DAY_MS,
            duration_active_ms: 60_000,
            total_cost_usd: 6.0,
            is_local_model: false,
            raw_extra_json: None,
            work_mode: None,
            user_prompts: 0,
        };
        let turn = |sess: &str, id: &str, model: &str, day: i64, cost: f64| TurnRecord {
            session_key: format!("d:claude:{sess}"),
            turn_id: id.into(),
            parent_turn_id: None,
            model: model.into(),
            timestamp_ms: start + day * DAY_MS,
            cwd: None,
            tokens: TokenCounts {
                input: 100,
                cache_read: 900,
                ..Default::default()
            },
            cost_usd: cost,
            is_unpriced: false,
            duration_ms: None,
            is_sidechain: false,
            request_key: Some(id.into()),
        };
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![session("s1"), session("s2")],
                turns: vec![
                    turn("s1", "r1", "model-a", 0, 3.0),
                    turn("s1", "r2", "model-b", 0, 1.0),
                    turn("s1", "r3", "model-b", 1, 2.0),
                    // The same request copied into a second session counts once.
                    turn("s2", "r1", "model-a", 0, 3.0),
                ],
                ..Default::default()
            })
            .unwrap();

        let filter = QueryFilter::default();
        let report = query_rollup_by_model(&store, "daily", &filter, None, None).unwrap();
        assert_eq!(report.rows.len(), 2);
        for row in &report.rows {
            let cost: f64 = row.by_model.iter().map(|m| m.cost_usd).sum();
            assert!((cost - row.cost_usd).abs() < 1e-9);
            assert_eq!(
                row.by_model.iter().map(|m| m.turns).sum::<usize>(),
                row.turns
            );
            assert_eq!(
                row.by_model.iter().map(|m| m.tokens).sum::<u64>(),
                row.total_tokens
            );
        }
        let first_day = &report.rows[1];
        assert_eq!(first_day.by_model[0].model, "model-a");
        assert!((first_day.by_model[0].share_pct - 75.0).abs() < 1e-9);

        let plain = query_rollup(&store, "daily", &filter, None, None).unwrap();
        assert!(plain.rows.iter().all(|r| r.by_model.is_empty()));
    }

    #[test]
    fn tool_call_join_looks_up_one_turn_per_call() {
        let store = IndexStore::open_in_memory().unwrap();
        let since = QueryFilter {
            since: Some("2026-01-01".into()),
            ..Default::default()
        };
        for filter in [QueryFilter::default(), since] {
            let tf = SqlTurnFilter::from_query(&filter);
            let sql = format!(
                "EXPLAIN QUERY PLAN SELECT c.category {TOOL_CALL_JOIN} {}",
                tf.where_clause(false)
            );
            let mut stmt = store.conn().prepare(&sql).unwrap();
            let plan: Vec<String> = stmt
                .query_map(tf.params(), |r| r.get(3))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert!(plan[0].starts_with("SCAN c"), "{plan:?}");
            assert!(plan[1].contains("session_key=? AND turn_id=?"), "{plan:?}");
        }
    }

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
                    work_mode: None,
                    user_prompts: 0,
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

    #[test]
    fn dedups_blocks_statusline_and_escapes_model_like_wildcards() {
        let mut store = IndexStore::open_in_memory().unwrap();
        // Choose now at 01:00 UTC so 5h block_start (00:00? no, 1760000000000 -> verify order)
        let day_ms = 24 * 3600 * 1000i64;
        let base_day = 20_402 * day_ms; // exact UTC midnight; 01:00 UTC falls in previous day's 5h block
        let now_ms = base_day + 3600 * 1000; // 01:00 UTC; 5h block starts before midnight!
        let block_start = (now_ms / (5 * 3600 * 1000)) * (5 * 3600 * 1000);
        assert!(block_start < base_day);

        let make_sess = |dev: &str, id: &str, cost: f64| SessionRecord {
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
            started_at_ms: block_start + 1000,
            ended_at_ms: base_day + 2000,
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
                        input: 100,
                        output: 50,
                        ..Default::default()
                    },
                    cost_usd: cost,
                    is_unpriced: false,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: rk.map(str::to_string),
                }
            };
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![
                    make_sess("dev-a", "s1", 1.0),
                    make_sess("dev-b", "s1", 5.0),
                    make_sess("dev-b", "s2", 3.0),
                ],
                turns: vec![
                    make_turn(
                        "dev-a:claude:s1",
                        "t1",
                        "model_a",
                        block_start + 1000,
                        1.0,
                        Some("r1"),
                    ),
                    make_turn(
                        "dev-b:claude:s1",
                        "t1",
                        "model_a",
                        block_start + 1000,
                        2.0,
                        Some("r1"),
                    ),
                    make_turn(
                        "dev-b:claude:s1",
                        "t2",
                        "modelxa",
                        base_day + 1000,
                        3.0,
                        Some("r2"),
                    ),
                    make_turn(
                        "dev-b:claude:s2",
                        "t1",
                        "model_a",
                        base_day + 2000,
                        2.0,
                        Some("r1"),
                    ),
                    make_turn(
                        "dev-b:claude:s2",
                        "t2",
                        "model_a",
                        base_day + 2000,
                        1.0,
                        Some("r3"),
                    ),
                ],
                ..Default::default()
            })
            .unwrap();

        let sl = query_statusline(&store, now_ms).unwrap();
        assert_eq!(sl.total_sessions, 2);
        assert!((sl.total_usd - 8.0).abs() < 1e-9);
        // Active block holds dev-b:s1:t1 (2.0) + t2 (3.0) + dev-b:s2:t2 (1.0); dup r1 dropped.
        assert!((sl.active_block_usd - 6.0).abs() < 1e-9);
        assert_eq!(sl.active_block_turns, 3);
        // Today only includes base_day+ turns: t2 (3.0) + s2:t2 (1.0).
        assert!((sl.today_usd - 4.0).abs() < 1e-9);

        // Literal underscore must not match 'x' in "modelxa".
        let blocks = query_blocks(
            &store,
            &QueryFilter {
                model: Some("model_a".into()),
                ..QueryFilter::default()
            },
            now_ms,
        )
        .unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].turns, 2);
        assert!((blocks[0].cost_usd - 3.0).abs() < 1e-9);
    }
}
