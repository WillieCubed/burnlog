//! Active wall-clock hours, session-hours, concurrency factor, and cost per hour.

use std::collections::{BTreeMap, HashSet};

use anyhow::Result;
use burnlog_core::IndexStore;
use serde::Serialize;

use crate::rollups::{QueryFilter, SqlTurnFilter};
use crate::shared::filtered_deduped_sessions;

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
    query_hours_with_tz(store, filter, gap_minutes, false)
}

/// Merge 1-minute epoch buckets, parsing date filter bounds in local time when requested.
pub fn query_hours_with_tz(
    store: &IndexStore,
    filter: &QueryFilter,
    gap_minutes: i64,
    use_local_tz: bool,
) -> Result<HoursReport> {
    let allowed_sessions: HashSet<String> = filtered_deduped_sessions(store, filter)?
        .into_iter()
        .map(|s| s.session_key)
        .collect();
    let tf = SqlTurnFilter::from_query_in_tz(filter, use_local_tz);
    let sql = format!(
        "SELECT s.session_key, s.source, t.timestamp_ms, t.cost_usd, t.request_key
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         {}
         ORDER BY t.timestamp_ms ASC, t.session_key ASC, t.turn_id ASC",
        tf.where_clause(true)
    );
    let mut stmt = store.conn().prepare(&sql)?;

    let mut all_mins: Vec<i64> = Vec::new();
    let mut by_session: BTreeMap<String, (String, Vec<i64>)> = BTreeMap::new();
    let mut seen_req_keys: HashSet<(String, String)> = HashSet::new();
    let mut total_cost = 0.0f64;

    let rows = stmt.query_map(tf.params(), |r| {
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
            && !seen_req_keys.insert((src.clone(), rk.clone()))
        {
            continue;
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

    #[test]
    fn query_hours_filters_model_and_dedups_sessions_and_requests() {
        use burnlog_core::{ParseBatch, SessionRecord, TokenCounts, TurnRecord};

        let base = 1_760_000_040_000i64;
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
            started_at_ms: base,
            ended_at_ms: base + 120_000,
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
                    tokens: TokenCounts::default(),
                    cost_usd: cost,
                    is_unpriced: false,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: rk.map(str::to_string),
                }
            };

        let mut store = IndexStore::open_in_memory().unwrap();
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![
                    make_sess("dev-a", "s1", 1.0),
                    make_sess("dev-b", "s1", 4.0),
                    make_sess("dev-b", "s2", 2.0),
                ],
                turns: vec![
                    make_turn("dev-a:claude:s1", "t1", "opus", base, 1.0, Some("r1")),
                    make_turn("dev-b:claude:s1", "t1", "opus", base, 3.0, Some("r1")),
                    make_turn("dev-b:claude:s1", "t2", "haiku", base + 60_000, 1.0, None),
                    make_turn(
                        "dev-b:claude:s2",
                        "t1",
                        "opus",
                        base + 120_000,
                        3.0,
                        Some("r1"),
                    ),
                ],
                ..Default::default()
            })
            .unwrap();

        let rep = query_hours(
            &store,
            &QueryFilter {
                model: Some("opus".into()),
                ..QueryFilter::default()
            },
            15,
        )
        .unwrap();
        assert!((rep.total_cost_usd - 3.0).abs() < 1e-9);
        assert!((rep.wall_clock_hours - 1.0 / 60.0).abs() < 1e-9);
    }
}
