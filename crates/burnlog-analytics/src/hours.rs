//! Active wall-clock hours, session-hours, concurrency factor, and cost per hour.

use std::collections::BTreeMap;

use anyhow::Result;
use burnlog_core::IndexStore;
use serde::Serialize;

use crate::rollups::QueryFilter;

#[derive(Debug, Clone, Serialize)]
pub struct HoursReport {
    pub gap_minutes: i64,
    pub wall_clock_hours: f64,
    pub session_hours: f64,
    pub avg_concurrency: f64,
    pub total_cost_usd: f64,
    pub usd_per_wall_hour: f64,
    pub usd_per_session_hour: f64,
    pub by_source: BTreeMap<String, f64>,
}

/// Merge 1-minute epoch buckets across concurrent sessions using `gap_minutes` bridging.
pub fn query_hours(
    store: &IndexStore,
    filter: &QueryFilter,
    gap_minutes: i64,
) -> Result<HoursReport> {
    let (since_ms, until_ms) = filter.bounds_ms();
    let has_bounds = since_ms.is_some() || until_ms.is_some();
    let mut stmt = store.conn().prepare(
        "SELECT s.session_key, s.source, s.device_id, t.timestamp_ms, t.cost_usd
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         WHERE t.timestamp_ms > 0",
    )?;

    let mut all_mins: Vec<i64> = Vec::new();
    let mut by_session: BTreeMap<String, (String, Vec<i64>)> = BTreeMap::new();
    let mut total_cost = 0.0f64;

    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, f64>(4)?,
        ))
    })?;
    for row in rows {
        let (sk, src, dev, ts_ms, cost) = row?;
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
        if has_bounds {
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
        let min_bucket = ts_ms / 60_000;
        all_mins.push(min_bucket);
        let entry = by_session.entry(sk).or_insert_with(|| (src, Vec::new()));
        entry.1.push(min_bucket);
        total_cost += cost;
    }

    let wall_mins = bridged_minutes(&mut all_mins, gap_minutes);
    let mut session_mins = 0i64;
    let mut by_source_mins: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for (src, mut mins) in by_session.into_values() {
        let m = bridged_minutes(&mut mins, gap_minutes);
        session_mins += m;
        by_source_mins.entry(src).or_default().extend(mins);
    }

    let wall_hr = wall_mins as f64 / 60.0;
    let sess_hr = session_mins as f64 / 60.0;
    let avg_conc = if wall_hr > 0.0 {
        sess_hr / wall_hr
    } else {
        0.0
    };
    let by_source = by_source_mins
        .into_iter()
        .map(|(k, mut v)| (k, bridged_minutes(&mut v, gap_minutes) as f64 / 60.0))
        .collect();

    Ok(HoursReport {
        gap_minutes,
        wall_clock_hours: wall_hr,
        session_hours: sess_hr,
        avg_concurrency: avg_conc,
        total_cost_usd: total_cost,
        usd_per_wall_hour: if wall_hr > 0.0 {
            total_cost / wall_hr
        } else {
            0.0
        },
        usd_per_session_hour: if sess_hr > 0.0 {
            total_cost / sess_hr
        } else {
            0.0
        },
        by_source,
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

    #[test]
    fn bridges_adjacent_minutes_and_splits_large_gaps() {
        let mut mins = vec![10, 12, 12, 20, 100, 105];
        // 10..20 = 1 + 2 + 8 = 11; gap to 100 (>15) = +1; 100..105 = +5 => 17
        assert_eq!(bridged_minutes(&mut mins, 15), 17);
    }
}
