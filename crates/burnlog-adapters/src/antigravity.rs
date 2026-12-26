//! Antigravity SQLite adapter decoding `gen_metadata` protobuf usage records.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use burnlog_core::{
    DiscoveryRoots, FileCursor, ParseBatch, SessionRecord, TokenCounts, TurnRecord,
    make_session_key, normalize_home_tilde, open_readonly_sqlite,
};
use burnlog_pricing::PricingResolver;
use walkdir::WalkDir;

use crate::classify::{active_duration_ms, normalize_model, parse_timestamp_str};
use crate::protobuf::{parse_gen_metadata, parse_step_timestamp_ms};
use crate::{AdapterContext, SourceAdapter, SourceTarget, check_sqlite_cursor, load_titles};

pub const PARSER_VERSION: u32 = 2;

pub struct AntigravityAdapter;

impl SourceAdapter for AntigravityAdapter {
    fn id(&self) -> &'static str {
        "antigravity"
    }

    fn discover(&self, roots: &DiscoveryRoots) -> Result<Vec<SourceTarget>> {
        let conv_dir = roots.antigravity_dir.join("conversations");
        if !conv_dir.is_dir() {
            return Ok(Vec::new());
        }
        let summary_map =
            load_summary_hints(&roots.antigravity_dir.join("conversation_summaries.db"));
        let mut targets = Vec::new();
        for entry in WalkDir::new(&conv_dir)
            .max_depth(1)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("db") {
                continue;
            }
            let cid = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let hint = summary_map.get(&cid).cloned();
            targets.push(SourceTarget {
                path: path.to_path_buf(),
                extra_hint: hint,
            });
        }
        Ok(targets)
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

        let native_id = target
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let session_key = make_session_key(&ctx.device_id, "antigravity", &native_id);
        let hint: Option<SummaryHint> = target
            .extra_hint
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());

        let Ok(conn) = open_readonly_sqlite(&target.path) else {
            return Ok(None);
        };

        // Load step timestamps by idx so gen_metadata entries get accurate timestamps.
        let mut step_ts: HashMap<i64, i64> = HashMap::new();
        let mut all_ts = Vec::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT idx, metadata FROM steps WHERE metadata IS NOT NULL")
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))
        {
            for (idx, blob) in rows.flatten() {
                let ts = parse_step_timestamp_ms(&blob);
                if ts > 0 {
                    step_ts.insert(idx, ts);
                    all_ts.push(ts);
                }
            }
        }

        let fallback_ts = hint
            .as_ref()
            .map(|h| parse_timestamp_str(&h.last_modified_time))
            .unwrap_or(0);
        let cwd_primary = hint
            .as_ref()
            .and_then(|h| h.workspace_uris.first())
            .map(|u| normalize_home_tilde(u, Some(&ctx.local_home)));

        let mut turns = Vec::new();
        if let Ok(mut stmt) = conn.prepare("SELECT idx, data FROM gen_metadata ORDER BY idx ASC")
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))
        {
            for (idx, blob) in rows.flatten() {
                let Some(meta) = parse_gen_metadata(&blob) else {
                    continue;
                };
                let model = normalize_model(meta.model.as_deref());
                // `output_tokens` (field 3) is total output; when reasoning (field 9) +
                // text_output (field 10) are present, store them cleanly without double-counting.
                let (out_tok, reason_tok) =
                    if meta.text_output_tokens > 0 || meta.reasoning_tokens > 0 {
                        (
                            if meta.text_output_tokens > 0 {
                                meta.text_output_tokens
                            } else {
                                meta.output_tokens.saturating_sub(meta.reasoning_tokens)
                            },
                            meta.reasoning_tokens,
                        )
                    } else {
                        (meta.output_tokens, 0)
                    };
                let tokens = TokenCounts {
                    input: meta.input_tokens,
                    output: out_tok,
                    cache_read: meta.cache_read_tokens,
                    cache_write_5m: meta.cache_write_tokens,
                    cache_write_1h: 0,
                    reasoning: reason_tok,
                };
                if tokens.total() == 0 {
                    continue;
                }
                let ts = meta
                    .step_index
                    .and_then(|si| step_ts.get(&si).copied())
                    .or_else(|| step_ts.get(&idx).copied())
                    .unwrap_or(fallback_ts);
                let (cost, unpriced) = match pricing.cost(&model, &tokens, None) {
                    Some(c) => (c, false),
                    None => (0.0, true),
                };
                turns.push(TurnRecord {
                    session_key: session_key.clone(),
                    turn_id: format!("g-{idx}"),
                    parent_turn_id: None,
                    model,
                    timestamp_ms: ts,
                    cwd: cwd_primary.clone(),
                    tokens,
                    cost_usd: cost,
                    is_unpriced: unpriced,
                    duration_ms: meta.duration_ms,
                    is_sidechain: false,
                    request_key: meta.request_id,
                });
            }
        }

        let total_cost: f64 = turns.iter().map(|t| t.cost_usd).sum();
        let started_at_ms = turns
            .iter()
            .map(|t| t.timestamp_ms)
            .filter(|t| *t > 0)
            .min()
            .unwrap_or(fallback_ts);
        let ended_at_ms = turns
            .iter()
            .map(|t| t.timestamp_ms)
            .max()
            .unwrap_or(fallback_ts);
        let dur_ms = active_duration_ms(&mut all_ts, 900_000);
        let parent_session_key = hint
            .as_ref()
            .and_then(|h| h.parent_id.as_deref())
            .filter(|s| !s.is_empty())
            .map(|pid| make_session_key(&ctx.device_id, "antigravity", pid));
        let raw_extra_json = hint
            .as_ref()
            .filter(|h| h.workspace_uris.len() > 1)
            .map(|h| {
                let norm: Vec<String> = h
                    .workspace_uris
                    .iter()
                    .map(|u| normalize_home_tilde(u, Some(&ctx.local_home)))
                    .collect();
                serde_json::json!({ "workspace_uris": norm }).to_string()
            });

        let sessions = if !turns.is_empty() {
            vec![SessionRecord {
                session_key: session_key.clone(),
                device_id: ctx.device_id.clone(),
                source: "antigravity".to_string(),
                native_id,
                parent_session_key,
                title_redacted: None,
                cwd_primary,
                org: None,
                project: None,
                repo: None,
                started_at_ms,
                ended_at_ms,
                duration_active_ms: dur_ms,
                total_cost_usd: total_cost,
                is_local_model: false,
                raw_extra_json,
                work_mode: None,
                user_prompts: 0,
            }]
        } else {
            Vec::new()
        };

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
            replace_sessions: if cursor.is_some() {
                vec![session_key]
            } else {
                Vec::new()
            },
        }))
    }

    fn session_titles(&self, roots: &DiscoveryRoots) -> HashMap<String, String> {
        load_titles(
            &roots.antigravity_dir.join("conversation_summaries.db"),
            "SELECT conversation_id, title FROM conversation_summaries",
        )
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SummaryHint {
    workspace_uris: Vec<String>,
    parent_id: Option<String>,
    last_modified_time: String,
}

fn load_summary_hints(db_path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if !db_path.is_file() {
        return map;
    }
    let Ok(conn) = open_readonly_sqlite(db_path) else {
        return map;
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, workspace_uris, parent_conversation_id, last_modified_time
         FROM conversation_summaries",
    ) else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1).unwrap_or_default(),
            r.get::<_, String>(2).unwrap_or_default(),
            r.get::<_, String>(3).unwrap_or_default(),
        ))
    }) else {
        return map;
    };
    for (cid, uris_json, parent_id, last_mod) in rows.flatten() {
        let uris: Vec<String> = serde_json::from_str(&uris_json).unwrap_or_default();
        let hint = SummaryHint {
            workspace_uris: uris,
            parent_id: if parent_id.is_empty() {
                None
            } else {
                Some(parent_id)
            },
            last_modified_time: last_mod,
        };
        if let Ok(encoded) = serde_json::to_string(&hint) {
            map.insert(cid, encoded);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_pricing::ModelPrice;
    use rusqlite::Connection;
    use std::collections::BTreeMap;

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn encode_field_varint(num: u32, v: u64, out: &mut Vec<u8>) {
        encode_varint((num as u64) << 3, out);
        encode_varint(v, out);
    }

    fn encode_field_bytes(num: u32, data: &[u8], out: &mut Vec<u8>) {
        encode_varint(((num as u64) << 3) | 2, out);
        encode_varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }

    struct GenMetaFixture<'a> {
        model: &'a str,
        inp: u64,
        out_total: u64,
        reason: u64,
        text: u64,
        cr: u64,
        req_id: &'a str,
        step_idx: i64,
    }

    fn make_gen_meta_blob(f: GenMetaFixture<'_>) -> Vec<u8> {
        let mut usage = Vec::new();
        encode_field_varint(2, f.inp, &mut usage);
        encode_field_varint(3, f.out_total, &mut usage);
        encode_field_varint(5, f.cr, &mut usage);
        encode_field_varint(9, f.reason, &mut usage);
        encode_field_varint(10, f.text, &mut usage);

        let mut dur = Vec::new();
        encode_field_varint(1, 1, &mut dur);
        encode_field_varint(2, 500_000_000, &mut dur);

        let mut kv_req = Vec::new();
        encode_field_bytes(1, b"request_id", &mut kv_req);
        encode_field_bytes(2, f.req_id.as_bytes(), &mut kv_req);

        let mut kv_step = Vec::new();
        encode_field_bytes(1, b"last_step_index", &mut kv_step);
        encode_field_bytes(2, f.step_idx.to_string().as_bytes(), &mut kv_step);

        let mut inner = Vec::new();
        encode_field_bytes(4, &usage, &mut inner);
        encode_field_bytes(11, &dur, &mut inner);
        encode_field_bytes(19, f.model.as_bytes(), &mut inner);
        encode_field_bytes(20, &kv_req, &mut inner);
        encode_field_bytes(20, &kv_step, &mut inner);

        let mut top = Vec::new();
        encode_field_bytes(1, &inner, &mut top);
        top
    }

    fn make_step_meta_blob(secs: u64) -> Vec<u8> {
        let mut ts = Vec::new();
        encode_field_varint(1, secs, &mut ts);
        let mut meta = Vec::new();
        encode_field_bytes(1, &ts, &mut meta);
        meta
    }

    #[test]
    fn discovers_parses_and_detects_wal_sibling_changes() {
        let dir = tempfile::tempdir().unwrap();
        let ag_dir = dir.path().join(".gemini/antigravity");
        let conv_dir = ag_dir.join("conversations");
        std::fs::create_dir_all(&conv_dir).unwrap();

        let sum_db = ag_dir.join("conversation_summaries.db");
        {
            let conn = Connection::open(&sum_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT,
                    workspace_uris TEXT,
                    parent_conversation_id TEXT,
                    last_modified_time TEXT
                );
                INSERT INTO conversation_summaries VALUES (
                    'conv-1',
                    '[\"file:///workspace/org-a/repo-a\"]',
                    'parent-1',
                    '2026-01-01T00:00:10Z'
                );",
            )
            .unwrap();
        }

        let conv_db = conv_dir.join("conv-1.db");
        {
            let conn = Connection::open(&conv_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE steps (idx INTEGER, metadata BLOB);
                 CREATE TABLE gen_metadata (idx INTEGER, data BLOB);",
            )
            .unwrap();
            let step_blob = make_step_meta_blob(1_767_225_605);
            let gen_blob = make_gen_meta_blob(GenMetaFixture {
                model: "model-a",
                inp: 1000,
                out_total: 300,
                reason: 100,
                text: 200,
                cr: 500,
                req_id: "req-1",
                step_idx: 0,
            });
            conn.execute("INSERT INTO steps VALUES (0, ?1)", [step_blob])
                .unwrap();
            conn.execute("INSERT INTO gen_metadata VALUES (0, ?1)", [gen_blob])
                .unwrap();
        }

        let roots = DiscoveryRoots::under(dir.path());
        let adapter = AntigravityAdapter;
        let targets = adapter.discover(&roots).unwrap();
        assert_eq!(targets.len(), 1);
        assert!(targets[0].extra_hint.is_some());

        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(1.0),
                output_per_m: Some(2.0),
                cache_read_per_m: Some(0.1),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };

        let b1 = adapter
            .parse_incremental(&targets[0], None, &pricing, &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(b1.turns.len(), 1);
        assert_eq!(b1.turns[0].tokens.input, 1000);
        assert_eq!(b1.turns[0].tokens.output, 200);
        assert_eq!(b1.turns[0].tokens.reasoning, 100);
        assert_eq!(b1.turns[0].tokens.cache_read, 500);
        assert_eq!(b1.turns[0].duration_ms, Some(1500));
        assert_eq!(b1.turns[0].timestamp_ms, 1_767_225_605_000);
        assert_eq!(
            b1.sessions[0].parent_session_key.as_deref(),
            Some("dev:antigravity:parent-1")
        );
        assert_eq!(
            b1.sessions[0].cwd_primary.as_deref(),
            Some("~/org-a/repo-a")
        );

        let cur = b1.cursor.unwrap();
        // Unchanged DB + no WAL should skip.
        assert!(
            adapter
                .parse_incremental(&targets[0], Some(&cur), &pricing, &ctx)
                .unwrap()
                .is_none()
        );

        // Creating/growing `-wal` without touching the main `.db` must trigger a reparse.
        std::fs::write(conv_dir.join("conv-1.db-wal"), vec![1u8; 4096]).unwrap();
        let b2 = adapter
            .parse_incremental(&targets[0], Some(&cur), &pricing, &ctx)
            .unwrap();
        assert!(b2.is_some());
        assert_eq!(
            b2.unwrap().cursor.unwrap().size_bytes,
            cur.size_bytes + 4096
        );
    }
}
