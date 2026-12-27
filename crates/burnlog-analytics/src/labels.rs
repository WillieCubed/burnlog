//! User-defined label reporting with overlapping-row support and deduplicated totals.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use burnlog_core::{IndexStore, RulesEngine, SessionRecord};
use serde::Serialize;

use crate::filter::QueryFilter;
use crate::rollups::{SqlTurnFilter, filtered_session_costs_by_model};
use crate::shared::filtered_deduped_sessions;

#[derive(Debug, Clone, Serialize)]
pub struct LabelRow {
    pub label: String,
    pub is_user_label: bool,
    pub sessions: usize,
    pub turns: usize,
    pub tokens: u64,
    pub messages: u64,
    pub active_hours: f64,
    pub spend_usd: f64,
    pub context_cost_usd: f64,
    pub share_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LabelsReport {
    pub total_sessions: usize,
    pub total_turns: usize,
    pub total_tokens: u64,
    pub total_messages: u64,
    pub total_active_hours: f64,
    pub total_cost_usd: f64,
    /// True when at least one session matched more than one label, so rows can overlap.
    pub overlapping: bool,
    pub skipped_notice: Option<String>,
    pub rows: Vec<LabelRow>,
}

#[derive(Default)]
struct LabelAcc {
    is_user_label: bool,
    sessions: HashSet<String>,
    turns: usize,
    tokens: u64,
    messages: u64,
    active_ms: u64,
    cost_usd: f64,
    context_cost_usd: f64,
}

/// Group spend, active time, messages, and context cost by user-defined labels.
/// Sessions with no matching label fall back to their folder (`cwd_primary` or `"(no cwd)"`).
/// Sessions matching multiple labels appear under each, while grand totals count each session once.
pub fn query_labels(
    store: &IndexStore,
    rules: &RulesEngine,
    filter: &QueryFilter,
) -> Result<LabelsReport> {
    let mut sessions = filtered_deduped_sessions(store, filter)?;
    let allowed: HashSet<String> = sessions.iter().map(|s| s.session_key.clone()).collect();
    if let Some(model_costs) = filtered_session_costs_by_model(store, filter, &allowed)? {
        sessions.retain_mut(|s| {
            let Some(&c) = model_costs.get(&s.session_key) else {
                return false;
            };
            s.total_cost_usd = c;
            true
        });
    }

    let tf = SqlTurnFilter::from_query_in_tz(filter, rules.use_local_tz());
    let t_sql = format!(
        "SELECT t.session_key, s.source, t.cost_usd,
                t.input_tokens + t.output_tokens + t.cache_read_tokens + t.cache_write_5m_tokens + t.cache_write_1h_tokens + t.reasoning_tokens,
                t.input_tokens + t.cache_read_tokens + t.cache_write_5m_tokens + t.cache_write_1h_tokens,
                t.request_key
         FROM turns t
         JOIN sessions s ON s.session_key = t.session_key
         {}
         ORDER BY t.timestamp_ms ASC, t.session_key ASC, t.turn_id ASC",
        tf.where_clause(false)
    );
    let mut stmt = store.conn().prepare(&t_sql)?;
    let mut seen_req: HashSet<(String, String)> = HashSet::new();
    let mut sess_stats: HashMap<String, (usize, u64, f64, f64)> = HashMap::new();
    let mut total_turns = 0usize;
    let mut total_tokens = 0u64;

    for row in stmt.query_map(tf.params(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, i64>(3)?.max(0) as u64,
            r.get::<_, i64>(4)?.max(0) as u64,
            r.get::<_, Option<String>>(5)?,
        ))
    })? {
        let (sk, src, cost, total_tok, ctx_tok, req_key) = row?;
        if !allowed.contains(&sk) {
            continue;
        }
        if let Some(ref rk) = req_key
            && !rk.is_empty()
            && !seen_req.insert((src, rk.clone()))
        {
            continue;
        }
        let ctx_share = if total_tok > 0 {
            cost * (ctx_tok as f64 / total_tok as f64)
        } else {
            0.0
        };
        let entry = sess_stats.entry(sk).or_default();
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(total_tok);
        entry.2 += cost;
        entry.3 += ctx_share;
        total_turns += 1;
        total_tokens = total_tokens.saturating_add(total_tok);
    }

    let mut buckets: BTreeMap<String, LabelAcc> = BTreeMap::new();
    let mut total_sessions = 0usize;
    let mut total_messages = 0u64;
    let mut total_active_ms = 0u64;
    let mut total_cost = 0.0f64;
    let mut overlapping = false;

    for s in &sessions {
        let (turns, tokens, cost, ctx_cost) =
            sess_stats
                .get(&s.session_key)
                .copied()
                .unwrap_or((0, 0, s.total_cost_usd, 0.0));
        if tf.has_bounds() && turns == 0 {
            continue;
        }
        total_sessions += 1;
        total_messages = total_messages.saturating_add(s.user_prompts);
        total_active_ms = total_active_ms.saturating_add(s.duration_active_ms);
        total_cost += cost;

        let matched = rules.match_session_labels(s);
        let targets: Vec<(String, bool)> = if matched.is_empty() {
            vec![(folder_fallback(s), false)]
        } else {
            if matched.len() > 1 {
                overlapping = true;
            }
            matched.into_iter().map(|n| (n, true)).collect()
        };

        for (label, is_user) in targets {
            let acc = buckets.entry(label).or_default();
            acc.is_user_label |= is_user;
            if acc.sessions.insert(s.session_key.clone()) {
                acc.turns += turns;
                acc.tokens = acc.tokens.saturating_add(tokens);
                acc.messages = acc.messages.saturating_add(s.user_prompts);
                acc.active_ms = acc.active_ms.saturating_add(s.duration_active_ms);
                acc.cost_usd += cost;
                acc.context_cost_usd += ctx_cost;
            }
        }
    }

    let denom = if total_cost > 0.0 { total_cost } else { 1.0 };
    let mut rows: Vec<LabelRow> = buckets
        .into_iter()
        .map(|(label, acc)| LabelRow {
            label,
            is_user_label: acc.is_user_label,
            sessions: acc.sessions.len(),
            turns: acc.turns,
            tokens: acc.tokens,
            messages: acc.messages,
            active_hours: acc.active_ms as f64 / 3_600_000.0,
            spend_usd: acc.cost_usd,
            context_cost_usd: acc.context_cost_usd,
            share_pct: acc.cost_usd / denom * 100.0,
        })
        .collect();
    rows.sort_by(|a, b| {
        b.spend_usd
            .partial_cmp(&a.spend_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.label.cmp(&b.label))
    });

    Ok(LabelsReport {
        total_sessions,
        total_turns,
        total_tokens,
        total_messages,
        total_active_hours: total_active_ms as f64 / 3_600_000.0,
        total_cost_usd: total_cost,
        overlapping,
        skipped_notice: rules.skipped_notice(),
        rows,
    })
}

fn folder_fallback(session: &SessionRecord) -> String {
    session
        .cwd_primary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("(no cwd)")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::{ParseBatch, RulesConfig, TokenCounts, TurnRecord};

    #[test]
    fn overlapping_labels_count_grand_total_once() {
        let mut store = IndexStore::open_in_memory().unwrap();
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![
                    SessionRecord {
                        session_key: "d:claude:s1".into(),
                        device_id: "d".into(),
                        source: "claude".into(),
                        native_id: "s1".into(),
                        parent_session_key: None,
                        title_redacted: Some("Draft review".into()),
                        cwd_primary: Some("~/Grants".into()),
                        org: None,
                        project: None,
                        repo: None,
                        started_at_ms: 1000,
                        ended_at_ms: 2000,
                        duration_active_ms: 3_600_000,
                        total_cost_usd: 10.0,
                        is_local_model: false,
                        raw_extra_json: None,
                        work_mode: None,
                        user_prompts: 2,
                    },
                    SessionRecord {
                        session_key: "d:claude:s2".into(),
                        device_id: "d".into(),
                        source: "claude".into(),
                        native_id: "s2".into(),
                        parent_session_key: None,
                        title_redacted: None,
                        cwd_primary: Some("~/Notes".into()),
                        org: None,
                        project: None,
                        repo: None,
                        started_at_ms: 3000,
                        ended_at_ms: 4000,
                        duration_active_ms: 1_800_000,
                        total_cost_usd: 5.0,
                        is_local_model: false,
                        raw_extra_json: None,
                        work_mode: None,
                        user_prompts: 1,
                    },
                ],
                turns: vec![
                    TurnRecord {
                        session_key: "d:claude:s1".into(),
                        turn_id: "t1".into(),
                        parent_turn_id: None,
                        model: "model-a".into(),
                        timestamp_ms: 1000,
                        cwd: None,
                        tokens: TokenCounts {
                            input: 800,
                            output: 200,
                            ..Default::default()
                        },
                        cost_usd: 10.0,
                        is_unpriced: false,
                        duration_ms: None,
                        is_sidechain: false,
                        request_key: None,
                    },
                    TurnRecord {
                        session_key: "d:claude:s2".into(),
                        turn_id: "t1".into(),
                        parent_turn_id: None,
                        model: "model-a".into(),
                        timestamp_ms: 3000,
                        cwd: None,
                        tokens: TokenCounts {
                            input: 400,
                            output: 100,
                            ..Default::default()
                        },
                        cost_usd: 5.0,
                        is_unpriced: false,
                        duration_ms: None,
                        is_sidechain: false,
                        request_key: None,
                    },
                ],
                ..Default::default()
            })
            .unwrap();

        let cfg = RulesConfig {
            label: vec![
                burnlog_core::LabelRule {
                    name: "Grants".into(),
                    folders: vec!["~/Grants".into()],
                    titles: vec![],
                    sessions: vec![],
                },
                burnlog_core::LabelRule {
                    name: "Reviews".into(),
                    folders: vec![],
                    titles: vec!["review".into()],
                    sessions: vec![],
                },
            ],
            ..Default::default()
        };
        let engine = RulesEngine::with_home(cfg, "/home/user".into());
        let rep = query_labels(&store, &engine, &QueryFilter::default()).unwrap();
        assert!(rep.overlapping);
        assert_eq!(rep.total_sessions, 2);
        assert!((rep.total_cost_usd - 15.0).abs() < 1e-9);
        assert_eq!(rep.rows.len(), 3);
        let notes = rep.rows.iter().find(|r| r.label == "~/Notes").unwrap();
        assert!(!notes.is_user_label);
        assert!((notes.spend_usd - 5.0).abs() < 1e-9);
    }
}
