//! Single-pass SQLite tool-call spend, duration, payload bloat, and CI-waste profiler.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use burnlog_core::{IndexStore, RulesEngine};
use serde::Serialize;

use crate::rollups::{QueryFilter, SqlTurnFilter, TOOL_CALL_JOIN};
use crate::shared::filtered_deduped_sessions;

#[derive(Debug, Clone, Serialize)]
pub struct ToolCategoryRow {
    pub category: String,
    pub rule_name: String,
    pub is_user_rule: bool,
    pub is_waste: bool,
    pub cost_usd: f64,
    pub share_pct: f64,
    pub calls: usize,
    pub error_calls: usize,
    pub error_rate_pct: f64,
    pub duration_hours: f64,
    pub avg_duration_sec: f64,
    pub output_mb: f64,
    pub image_mb: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnnamedProgramRow {
    pub program: String,
    pub cost_usd: f64,
    pub share_pct: f64,
    pub calls: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct TopToolCall {
    pub session_key: String,
    pub source: String,
    pub tool_name: String,
    pub program: Option<String>,
    pub category: String,
    pub rule_name: String,
    pub is_user_rule: bool,
    pub cost_usd: f64,
    pub duration_sec: f64,
    pub output_kb: f64,
    pub image_kb: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WasteSessionRow {
    pub session_key: String,
    pub source: String,
    pub waste_usd: f64,
    pub session_usd: f64,
    pub waste_share_pct: f64,
    pub poll_calls: usize,
    pub log_mb: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolsReport {
    pub total_cost_usd: f64,
    pub sleep_wait_usd: f64,
    pub sleep_wait_share_pct: f64,
    pub error_usd: f64,
    pub error_share_pct: f64,
    pub ci_waste_usd: f64,
    pub ci_waste_share_pct: f64,
    pub ci_calls: usize,
    pub ci_plus_build_usd: f64,
    pub ci_plus_build_share_pct: f64,
    pub categories: Vec<ToolCategoryRow>,
    pub other_programs: Vec<UnnamedProgramRow>,
    pub top_calls: Vec<TopToolCall>,
    pub top_waste_sessions: Vec<WasteSessionRow>,
}

#[derive(Default)]
struct CatAcc {
    rule_name: String,
    is_user_rule: bool,
    is_waste: bool,
    cost: f64,
    calls: usize,
    errors: usize,
    dur_ms: u64,
    out_bytes: u64,
    img_bytes: u64,
}

/// Analyze tool-call spend, errors, durations, payload sizes, and waste using default rules.
pub fn query_tools(store: &IndexStore, filter: &QueryFilter) -> Result<ToolsReport> {
    query_tools_with_rules(store, filter, &RulesEngine::default())
}

/// Analyze tool-call spend, errors, durations, payload sizes, and waste through `rules`.
pub fn query_tools_with_rules(
    store: &IndexStore,
    filter: &QueryFilter,
    rules: &RulesEngine,
) -> Result<ToolsReport> {
    let allowed_sessions: HashSet<String> = filtered_deduped_sessions(store, filter)?
        .into_iter()
        .map(|s| s.session_key)
        .collect();
    let tf = SqlTurnFilter::from_query_in_tz(filter, rules.use_local_tz());

    // Load turn cost map and count tool calls per `(session_key, turn_id)` so each turn's
    // direct cost splits cleanly without double-counting multi-tool turns.
    let mut turn_meta: HashMap<(String, String), (String, f64)> = HashMap::new();
    let mut sess_cost: HashMap<String, (String, f64)> = HashMap::new();
    let mut seen_req_keys: HashSet<(String, String)> = HashSet::new();
    let t_sql = format!(
        "SELECT t.session_key, t.turn_id, s.source, t.cost_usd, t.request_key
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         {}
         ORDER BY t.timestamp_ms ASC, t.session_key ASC, t.turn_id ASC",
        tf.where_clause(false)
    );
    let mut t_stmt = store.conn().prepare(&t_sql)?;
    let t_rows = t_stmt.query_map(tf.params(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, f64>(3)?,
            r.get::<_, Option<String>>(4)?,
        ))
    })?;
    for row in t_rows {
        let (sk, tid, src, cost, request_key) = row?;
        if !allowed_sessions.contains(&sk) {
            continue;
        }
        if let Some(ref rk) = request_key
            && !rk.is_empty()
            && !seen_req_keys.insert((src.clone(), rk.clone()))
        {
            continue;
        }
        let sc = sess_cost
            .entry(sk.clone())
            .or_insert_with(|| (src.clone(), 0.0));
        sc.1 += cost;
        turn_meta.insert((sk, tid), (src, cost));
    }

    let mut tc_counts: HashMap<(String, String), usize> = HashMap::new();
    let c_sql = format!(
        "SELECT c.session_key, c.turn_id, c.tool_name, c.category, c.duration_ms,
                c.output_bytes, c.image_bytes, c.is_error, c.is_ci_poll, c.is_ci_log, c.is_sleep_wait, c.program
         {TOOL_CALL_JOIN}
         {}",
        tf.where_clause(false)
    );
    let mut c_stmt = store.conn().prepare(&c_sql)?;
    struct TcRow {
        sk: String,
        tid: String,
        tool_name: String,
        category: String,
        dur_ms: u64,
        out_bytes: u64,
        img_bytes: u64,
        is_error: bool,
        is_ci_poll: bool,
        is_ci_log: bool,
        is_sleep_wait: bool,
        program: Option<String>,
    }
    let mut calls = Vec::new();
    let c_rows = c_stmt.query_map(tf.params(), |r| {
        Ok(TcRow {
            sk: r.get(0)?,
            tid: r.get(1)?,
            tool_name: r.get(2)?,
            category: r.get(3)?,
            dur_ms: r.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as u64,
            out_bytes: r.get::<_, i64>(5)?.max(0) as u64,
            img_bytes: r.get::<_, i64>(6)?.max(0) as u64,
            is_error: r.get::<_, i32>(7)? != 0,
            is_ci_poll: r.get::<_, i32>(8)? != 0,
            is_ci_log: r.get::<_, i32>(9)? != 0,
            is_sleep_wait: r.get::<_, i32>(10)? != 0,
            program: r.get(11)?,
        })
    })?;
    for row in c_rows {
        let tc = row?;
        let key = (tc.sk.clone(), tc.tid.clone());
        if turn_meta.contains_key(&key) {
            *tc_counts.entry(key).or_default() += 1;
            calls.push(tc);
        }
    }

    let mut cats: BTreeMap<String, CatAcc> = BTreeMap::new();
    let mut top_calls = Vec::new();
    let mut waste_by_session: HashMap<String, (String, f64, usize, u64)> = HashMap::new();
    let mut total_cost = 0.0f64;

    for ((sk, tid), (_, cost)) in &turn_meta {
        total_cost += *cost;
        if !tc_counts.contains_key(&(sk.clone(), tid.clone())) {
            let acc = cats.entry("no_tool_turn".to_string()).or_default();
            if acc.rule_name.is_empty() {
                acc.rule_name = "builtin:no_tool_turn".to_string();
            }
            acc.cost += *cost;
            acc.calls += 1;
        }
    }

    let mut sleep_wait_usd = 0.0f64;
    let mut error_usd = 0.0f64;
    let mut ci_calls = 0usize;
    let mut other_programs_acc: HashMap<String, (f64, usize)> = HashMap::new();
    for tc in calls {
        let key = (tc.sk.clone(), tc.tid.clone());
        let (src, t_cost) = &turn_meta[&key];
        let denom = tc_counts[&key].max(1) as f64;
        let share = *t_cost / denom;
        let stored_waste = tc.is_ci_poll || tc.is_ci_log || tc.is_sleep_wait;
        let matched = rules.classify_call(
            &tc.tool_name,
            tc.program.as_deref(),
            &tc.category,
            stored_waste,
        );
        let eff_category = matched.category;
        let acc = cats.entry(eff_category.clone()).or_default();
        if acc.rule_name.is_empty() {
            acc.rule_name = matched.rule_name.clone();
            acc.is_user_rule = matched.is_user_rule;
            acc.is_waste = matched.is_waste;
        }
        acc.cost += share;
        acc.calls += 1;
        if tc.is_error {
            acc.errors += 1;
            error_usd += share;
        }
        if tc.is_sleep_wait || eff_category == "sleep_wait" {
            sleep_wait_usd += share;
        }
        if tc.is_ci_poll || tc.is_ci_log {
            ci_calls += 1;
        }
        if eff_category == "other_shell"
            && let Some(ref prog) = tc.program
            && !prog.is_empty()
        {
            let p = other_programs_acc.entry(prog.clone()).or_default();
            p.0 += share;
            p.1 += 1;
        }
        acc.dur_ms = acc.dur_ms.saturating_add(tc.dur_ms);
        acc.out_bytes = acc.out_bytes.saturating_add(tc.out_bytes);
        acc.img_bytes = acc.img_bytes.saturating_add(tc.img_bytes);

        if matched.is_waste || stored_waste {
            let w = waste_by_session
                .entry(tc.sk.clone())
                .or_insert_with(|| (src.clone(), 0.0, 0, 0));
            w.1 += share;
            if tc.is_ci_poll {
                w.2 += 1;
            }
            if tc.is_ci_log {
                w.3 += tc.out_bytes;
            }
        }
        if share >= 1.0 {
            top_calls.push(TopToolCall {
                session_key: tc.sk,
                source: src.clone(),
                tool_name: tc.tool_name,
                program: tc.program,
                category: eff_category,
                rule_name: matched.rule_name,
                is_user_rule: matched.is_user_rule,
                cost_usd: share,
                duration_sec: tc.dur_ms as f64 / 1000.0,
                output_kb: tc.out_bytes as f64 / 1000.0,
                image_kb: tc.img_bytes as f64 / 1000.0,
            });
        }
    }

    let denom_cost = if total_cost > 0.0 { total_cost } else { 1.0 };
    let ci_waste_usd: f64 = ["ci_polling", "ci_log_reading", "sleep_wait"]
        .iter()
        .filter_map(|k| cats.get(*k))
        .map(|a| a.cost)
        .sum();
    let build_usd = cats.get("build_and_test").map(|a| a.cost).unwrap_or(0.0);

    let mut categories: Vec<ToolCategoryRow> = cats
        .into_iter()
        .map(|(category, a)| ToolCategoryRow {
            category,
            rule_name: a.rule_name,
            is_user_rule: a.is_user_rule,
            is_waste: a.is_waste,
            cost_usd: a.cost,
            share_pct: a.cost / denom_cost * 100.0,
            calls: a.calls,
            error_calls: a.errors,
            error_rate_pct: if a.calls > 0 {
                a.errors as f64 / a.calls as f64 * 100.0
            } else {
                0.0
            },
            duration_hours: a.dur_ms as f64 / 3_600_000.0,
            avg_duration_sec: if a.calls > 0 {
                a.dur_ms as f64 / 1000.0 / a.calls as f64
            } else {
                0.0
            },
            output_mb: a.out_bytes as f64 / 1e6,
            image_mb: a.img_bytes as f64 / 1e6,
        })
        .collect();
    categories.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut other_programs: Vec<UnnamedProgramRow> = other_programs_acc
        .into_iter()
        .map(|(program, (cost_usd, calls))| UnnamedProgramRow {
            program,
            cost_usd,
            share_pct: cost_usd / denom_cost * 100.0,
            calls,
        })
        .collect();
    other_programs.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    other_programs.truncate(50);

    top_calls.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    top_calls.truncate(20);

    let mut top_waste_sessions: Vec<WasteSessionRow> = waste_by_session
        .into_iter()
        .filter_map(|(sk, (src, w_usd, polls, log_b))| {
            let s_usd = sess_cost.get(&sk).map(|x| x.1).unwrap_or(0.0);
            if w_usd < 1.0 {
                return None;
            }
            Some(WasteSessionRow {
                session_key: sk,
                source: src,
                waste_usd: w_usd,
                session_usd: s_usd,
                waste_share_pct: if s_usd > 0.0 {
                    w_usd / s_usd * 100.0
                } else {
                    0.0
                },
                poll_calls: polls,
                log_mb: log_b as f64 / 1e6,
            })
        })
        .collect();
    top_waste_sessions.sort_by(|a, b| {
        b.waste_usd
            .partial_cmp(&a.waste_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    top_waste_sessions.truncate(15);

    Ok(ToolsReport {
        total_cost_usd: total_cost,
        sleep_wait_usd,
        sleep_wait_share_pct: sleep_wait_usd / denom_cost * 100.0,
        error_usd,
        error_share_pct: error_usd / denom_cost * 100.0,
        ci_waste_usd,
        ci_waste_share_pct: ci_waste_usd / denom_cost * 100.0,
        ci_calls,
        ci_plus_build_usd: ci_waste_usd + build_usd,
        ci_plus_build_share_pct: (ci_waste_usd + build_usd) / denom_cost * 100.0,
        categories,
        other_programs,
        top_calls,
        top_waste_sessions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::{ParseBatch, SessionRecord, TokenCounts, ToolCallRecord, TurnRecord};
    use chrono::TimeZone;

    fn ts(y: i32, m: u32, d: u32, h: u32) -> i64 {
        chrono::Utc
            .with_ymd_and_hms(y, m, d, h, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn splits_multi_tool_turns_tracks_ci_waste_and_dedups() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let make_sess = |dev: &str, id: &str, start: i64, end: i64, cost: f64| SessionRecord {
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
            started_at_ms: start,
            ended_at_ms: end,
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
        let make_tc =
            |sk: &str, tid: &str, cid: &str, cat: &str, poll: bool, err: bool| ToolCallRecord {
                session_key: sk.into(),
                turn_id: tid.into(),
                call_id: cid.into(),
                tool_name: "Bash".into(),
                category: cat.into(),
                timestamp_ms: 0,
                duration_ms: Some(2_000),
                input_bytes: 0,
                output_bytes: 1_000,
                image_bytes: 0,
                est_injected_tokens: 250,
                is_error: err,
                is_ci_poll: poll,
                is_ci_log: false,
                is_sleep_wait: false,
                git_commit_sha: None,
                program: None,
            };

        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![
                    make_sess(
                        "dev-a",
                        "s1",
                        ts(2026, 11, 10, 10),
                        ts(2026, 11, 10, 12),
                        1.0,
                    ),
                    make_sess(
                        "dev-b",
                        "s1",
                        ts(2026, 11, 10, 10),
                        ts(2026, 11, 10, 12),
                        6.0,
                    ),
                    make_sess(
                        "dev-b",
                        "s2",
                        ts(2026, 11, 10, 11),
                        ts(2026, 11, 10, 12),
                        4.0,
                    ),
                    make_sess("dev-b", "undated", 0, 0, 2.0),
                ],
                turns: vec![
                    make_turn(
                        "dev-a:claude:s1",
                        "t1",
                        "opus",
                        ts(2026, 11, 10, 10),
                        1.0,
                        Some("r1"),
                    ),
                    make_turn(
                        "dev-b:claude:s1",
                        "t1",
                        "opus",
                        ts(2026, 11, 10, 10),
                        4.0,
                        Some("r1"),
                    ),
                    make_turn(
                        "dev-b:claude:s1",
                        "t2",
                        "opus",
                        ts(2026, 11, 10, 11),
                        2.0,
                        Some("r2"),
                    ),
                    make_turn(
                        "dev-b:claude:s1",
                        "t3",
                        "haiku",
                        ts(2026, 11, 10, 12),
                        3.0,
                        Some("r3"),
                    ),
                    make_turn(
                        "dev-b:claude:s2",
                        "t1",
                        "opus",
                        ts(2026, 11, 10, 11),
                        4.0,
                        Some("r1"),
                    ),
                    make_turn("dev-b:claude:undated", "t1", "opus", 0, 2.0, None),
                ],
                tool_calls: vec![
                    // upsert_parse_batch normalizes turn_id to request_key when set.
                    make_tc("dev-b:claude:s1", "r1", "c1", "ci_polling", true, false),
                    make_tc("dev-b:claude:s1", "r1", "c2", "build_and_test", false, true),
                    make_tc("dev-b:claude:s2", "r1", "c-dup", "ci_polling", true, false),
                ],
                ..Default::default()
            })
            .unwrap();

        let rep = query_tools(
            &store,
            &QueryFilter {
                since: Some("2026-11-10".into()),
                until: Some("2026-11-10".into()),
                model: Some("opus".into()),
                ..QueryFilter::default()
            },
        )
        .unwrap();

        // dev-b:s1:t1 (4.0 split 2.0/2.0) + dev-b:s1:t2 (2.0 no_tool_turn) = 6.0.
        assert!((rep.total_cost_usd - 6.0).abs() < 1e-6);
        assert!((rep.ci_waste_usd - 2.0).abs() < 1e-6);
        assert!((rep.ci_plus_build_usd - 4.0).abs() < 1e-6);
        let build = rep
            .categories
            .iter()
            .find(|c| c.category == "build_and_test")
            .unwrap();
        assert_eq!(build.calls, 1);
        assert_eq!(build.error_calls, 1);
        let no_tool = rep
            .categories
            .iter()
            .find(|c| c.category == "no_tool_turn")
            .unwrap();
        assert!((no_tool.cost_usd - 2.0).abs() < 1e-6);
        assert_eq!(rep.top_waste_sessions.len(), 1);
        assert_eq!(rep.top_waste_sessions[0].poll_calls, 1);
        assert_eq!(rep.top_calls.len(), 2);

        // include_undated adds dev-b:undated:t1 (2.0).
        let with_undated = query_tools(
            &store,
            &QueryFilter {
                since: Some("2026-11-10".into()),
                until: Some("2026-11-10".into()),
                model: Some("opus".into()),
                include_undated: true,
                ..QueryFilter::default()
            },
        )
        .unwrap();
        assert!((with_undated.total_cost_usd - 8.0).abs() < 1e-6);
    }
}
