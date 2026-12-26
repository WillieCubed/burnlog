//! OpenCode SQLite adapter reading `session_v2` and legacy `session` tables.

use anyhow::Result;
use burnlog_core::{
    DiscoveryRoots, FileCursor, ParseBatch, SessionRecord, TokenCounts, TurnRecord,
    make_session_key, normalize_home_tilde, open_readonly_sqlite,
};
use burnlog_pricing::PricingResolver;

use crate::classify::normalize_model;
use crate::{AdapterContext, SourceAdapter, SourceTarget, check_sqlite_cursor};

pub const PARSER_VERSION: u32 = 1;

pub struct OpencodeAdapter;

impl SourceAdapter for OpencodeAdapter {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn discover(&self, roots: &DiscoveryRoots) -> Result<Vec<SourceTarget>> {
        let db = roots.opencode_dir.join("opencode.db");
        if db.is_file() {
            Ok(vec![SourceTarget {
                path: db,
                extra_hint: None,
            }])
        } else {
            Ok(Vec::new())
        }
    }

    fn parse_incremental(
        &self,
        target: &SourceTarget,
        cursor: Option<&FileCursor>,
        pricing: &PricingResolver,
        ctx: &AdapterContext,
    ) -> Result<Option<ParseBatch>> {
        let Some(state) = check_sqlite_cursor(self.id(), &target.path, cursor, PARSER_VERSION)?
        else {
            return Ok(None);
        };
        let Ok(conn) = open_readonly_sqlite(&target.path) else {
            return Ok(None);
        };

        let mut sessions = Vec::new();
        let mut turns = Vec::new();
        let mut replace_sessions = Vec::new();
        let mut seen_sids = std::collections::HashSet::new();

        for tbl in ["session_v2", "session"] {
            let query = format!(
                "SELECT id, directory, parent_id, model, cost,
                        tokens_input, tokens_output, tokens_reasoning,
                        tokens_cache_read, tokens_cache_write,
                        time_created, time_updated
                 FROM {tbl}"
            );
            let Ok(mut stmt) = conn.prepare(&query) else {
                continue;
            };
            let Ok(rows) = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1).unwrap_or_default(),
                    r.get::<_, Option<String>>(2).unwrap_or(None),
                    r.get::<_, Option<String>>(3).unwrap_or(None),
                    r.get::<_, f64>(4).unwrap_or(0.0),
                    r.get::<_, i64>(5).unwrap_or(0).max(0) as u64,
                    r.get::<_, i64>(6).unwrap_or(0).max(0) as u64,
                    r.get::<_, i64>(7).unwrap_or(0).max(0) as u64,
                    r.get::<_, i64>(8).unwrap_or(0).max(0) as u64,
                    r.get::<_, i64>(9).unwrap_or(0).max(0) as u64,
                    r.get::<_, i64>(10).unwrap_or(0),
                    r.get::<_, i64>(11).unwrap_or(0),
                ))
            }) else {
                continue;
            };
            for row in rows.flatten() {
                let (sid, dir, parent_id, model_raw, db_cost, ti, to, tr, tcr, tcw, tc, tu) = row;
                if !seen_sids.insert(sid.clone()) {
                    continue;
                }
                let tokens = TokenCounts {
                    input: ti,
                    output: to,
                    cache_read: tcr,
                    cache_write_5m: tcw,
                    cache_write_1h: 0,
                    reasoning: tr,
                };
                if tokens.total() == 0 && db_cost <= 0.0 {
                    continue;
                }
                let sk = make_session_key(&ctx.device_id, "opencode", &sid);
                let model = parse_opencode_model(model_raw.as_deref());
                let (cost, unpriced) = if db_cost > 0.0 {
                    (db_cost, false)
                } else {
                    match pricing.cost(&model, &tokens, None) {
                        Some(c) => (c, false),
                        None => (0.0, true),
                    }
                };
                let cwd = if dir.is_empty() {
                    None
                } else {
                    Some(normalize_home_tilde(&dir, Some(&ctx.local_home)))
                };
                let start_ms = if tc > 10_000_000_000 { tc } else { tc * 1000 };
                let end_ms = if tu > 10_000_000_000 { tu } else { tu * 1000 };
                let parent_sk = parent_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|p| make_session_key(&ctx.device_id, "opencode", p));

                if cursor.is_some() {
                    replace_sessions.push(sk.clone());
                }
                turns.push(TurnRecord {
                    session_key: sk.clone(),
                    turn_id: "summary".to_string(),
                    parent_turn_id: None,
                    model,
                    timestamp_ms: end_ms.max(start_ms),
                    cwd: cwd.clone(),
                    tokens,
                    cost_usd: cost,
                    is_unpriced: unpriced,
                    duration_ms: None,
                    is_sidechain: parent_sk.is_some(),
                    request_key: None,
                });
                sessions.push(SessionRecord {
                    session_key: sk,
                    device_id: ctx.device_id.clone(),
                    source: "opencode".to_string(),
                    native_id: sid,
                    parent_session_key: parent_sk,
                    title_redacted: None,
                    cwd_primary: cwd,
                    org: None,
                    project: None,
                    repo: None,
                    started_at_ms: start_ms,
                    ended_at_ms: end_ms.max(start_ms),
                    duration_active_ms: 0,
                    total_cost_usd: cost,
                    is_local_model: false,
                    raw_extra_json: None,
                    work_mode: None,
                    user_prompts: 0,
                });
            }
        }

        Ok(Some(ParseBatch {
            cursor: Some(FileCursor {
                source: self.id().to_string(),
                path: target.path.to_string_lossy().to_string(),
                size_bytes: state.size_bytes,
                mtime_ns: state.mtime_ns,
                byte_offset: state.size_bytes,
                parser_version: PARSER_VERSION,
                blake3_head: state.blake3_head,
            }),
            sessions,
            turns,
            tool_calls: Vec::new(),
            replace_sessions,
        }))
    }
}

fn parse_opencode_model(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "unknown".to_string();
    };
    if s.starts_with('{')
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(s)
        && let Some(id) = val.get("id").and_then(|v| v.as_str())
    {
        return normalize_model(Some(id));
    }
    normalize_model(Some(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_id_from_json_model_string() {
        assert_eq!(
            parse_opencode_model(Some(r#"{"id":"model-a/small","providerID":"local"}"#)),
            "model-a/small"
        );
        assert_eq!(parse_opencode_model(Some("model-b")), "model-b");
        assert_eq!(parse_opencode_model(Some("")), "unknown");
    }

    #[test]
    fn parses_session_v2_and_detects_wal_sibling_changes() {
        let dir = tempfile::tempdir().unwrap();
        let oc_dir = dir.path().join(".local/share/opencode");
        std::fs::create_dir_all(&oc_dir).unwrap();
        let db = oc_dir.join("opencode.db");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE session_v2 (
                    id TEXT, directory TEXT, parent_id TEXT, model TEXT, cost REAL,
                    tokens_input INTEGER, tokens_output INTEGER, tokens_reasoning INTEGER,
                    tokens_cache_read INTEGER, tokens_cache_write INTEGER,
                    time_created INTEGER, time_updated INTEGER
                );
                INSERT INTO session_v2 VALUES (
                    'oc-1', '/workspace/org-a/repo-a', NULL, 'model-a', 0.25,
                    1000, 200, 50, 300, 0, 1700000000000, 1700000010000
                );",
            )
            .unwrap();
        }

        let roots = DiscoveryRoots::under(dir.path());
        let adapter = OpencodeAdapter;
        let targets = adapter.discover(&roots).unwrap();
        assert_eq!(targets.len(), 1);
        let pricing = PricingResolver::from_models(std::collections::BTreeMap::new());
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };

        let b1 = adapter
            .parse_incremental(&targets[0], None, &pricing, &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(b1.sessions.len(), 1);
        assert_eq!(b1.turns.len(), 1);
        assert!((b1.turns[0].cost_usd - 0.25).abs() < 1e-9);
        let cur = b1.cursor.unwrap();
        assert!(
            adapter
                .parse_incremental(&targets[0], Some(&cur), &pricing, &ctx)
                .unwrap()
                .is_none()
        );

        std::fs::write(oc_dir.join("opencode.db-wal"), vec![2u8; 2048]).unwrap();
        let b2 = adapter
            .parse_incremental(&targets[0], Some(&cur), &pricing, &ctx)
            .unwrap();
        assert!(b2.is_some());
        assert_eq!(
            b2.unwrap().cursor.unwrap().size_bytes,
            cur.size_bytes + 2048
        );
    }
}
