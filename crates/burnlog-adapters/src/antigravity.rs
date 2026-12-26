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
use crate::{AdapterContext, SourceAdapter, SourceTarget, check_file_cursor};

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
        let Some(state) = check_file_cursor(self.id(), &target.path, cursor, PARSER_VERSION)?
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
