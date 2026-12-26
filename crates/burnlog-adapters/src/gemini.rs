//! Gemini CLI JSON/JSONL adapter handling `$set` patch lines.

use std::collections::HashMap;
use std::fs;
use std::io::BufRead;

use anyhow::Result;
use burnlog_core::{
    DiscoveryRoots, FileCursor, ParseBatch, SessionRecord, TokenCounts, TurnRecord,
    make_session_key, normalize_home_tilde,
};
use burnlog_pricing::PricingResolver;
use walkdir::WalkDir;

use crate::classify::{active_duration_ms, normalize_model, parse_timestamp_ms};
use crate::{AdapterContext, SourceAdapter, SourceTarget, check_file_cursor, open_buffered_reader};

pub const PARSER_VERSION: u32 = 2;

pub struct GeminiAdapter;

impl SourceAdapter for GeminiAdapter {
    fn id(&self) -> &'static str {
        "gemini"
    }

    fn discover(&self, roots: &DiscoveryRoots) -> Result<Vec<SourceTarget>> {
        if !roots.gemini_tmp.is_dir() {
            return Ok(Vec::new());
        }
        let mut targets = Vec::new();
        let Ok(rd) = fs::read_dir(&roots.gemini_tmp) else {
            return Ok(targets);
        };
        for proj in rd.flatten() {
            let pdir = proj.path();
            if !pdir.is_dir() {
                continue;
            }
            let pr = fs::read_to_string(pdir.join(".project_root"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let chats = pdir.join("chats");
            if !chats.is_dir() {
                continue;
            }
            for entry in WalkDir::new(chats).into_iter().filter_map(|e| e.ok()) {
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path();
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.ends_with(".json") || name.ends_with(".jsonl") {
                    targets.push(SourceTarget {
                        path: path.to_path_buf(),
                        extra_hint: pr.clone(),
                    });
                }
            }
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

        let cwd_primary = target
            .extra_hint
            .as_deref()
            .map(|p| normalize_home_tilde(p, Some(&ctx.local_home)));
        let fallback_sid = target
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let mut session_id = fallback_sid;
        let mut msgs_by_id: HashMap<String, serde_json::Value> = HashMap::new();
        let mut msg_order: Vec<String> = Vec::new();
        let mut fallback_ts = 0i64;

        let is_jsonl = target
            .path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e == "jsonl")
            .unwrap_or(false);

        if is_jsonl {
            let mut reader = open_buffered_reader(&target.path, 0)?;
            let mut line = String::new();
            let mut seq = 0u64;
            while reader.read_line(&mut line)? > 0 {
                let Ok(obj) = serde_json::from_str::<serde_json::Value>(&line) else {
                    line.clear();
                    continue;
                };
                if let Some(sid) = obj.get("sessionId").and_then(|v| v.as_str()) {
                    session_id = sid.to_string();
                }
                if let Some(patch) = obj.get("$set").and_then(|v| v.as_object()) {
                    if let Some(sid) = patch.get("sessionId").and_then(|v| v.as_str()) {
                        session_id = sid.to_string();
                    }
                    let t = parse_timestamp_ms(patch.get("lastUpdated"));
                    if t > fallback_ts {
                        fallback_ts = t;
                    }
                    if let Some(arr) = patch.get("messages").and_then(|v| v.as_array()) {
                        for m in arr {
                            upsert_msg(m, &mut msgs_by_id, &mut msg_order, &mut seq);
                        }
                    }
                } else if obj.get("type").is_some() || obj.get("tokens").is_some() {
                    upsert_msg(&obj, &mut msgs_by_id, &mut msg_order, &mut seq);
                }
                line.clear();
            }
        } else {
            let raw = fs::read_to_string(&target.path)?;
            let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
                return Ok(None);
            };
            if let Some(sid) = doc.get("sessionId").and_then(|v| v.as_str()) {
                session_id = sid.to_string();
            }
            fallback_ts = parse_timestamp_ms(doc.get("startTime"));
            let mut seq = 0u64;
            if let Some(arr) = doc.get("messages").and_then(|v| v.as_array()) {
                for m in arr {
                    upsert_msg(m, &mut msgs_by_id, &mut msg_order, &mut seq);
                }
            }
        }

        let session_key = make_session_key(&ctx.device_id, "gemini", &session_id);
        let mut turns = Vec::new();
        let mut timestamps = Vec::new();
        let mut user_prompts = 0u64;
        for (idx, mid) in msg_order.iter().enumerate() {
            let Some(m) = msgs_by_id.get(mid) else {
                continue;
            };
            if m.get("type").and_then(|v| v.as_str()) == Some("user") {
                user_prompts += 1;
            }
            let ts = parse_timestamp_ms(m.get("timestamp"));
            let eff_ts = if ts > 0 { ts } else { fallback_ts };
            if eff_ts > 0 {
                timestamps.push(eff_ts);
            }
            let Some(tok_obj) = m.get("tokens").and_then(|v| v.as_object()) else {
                continue;
            };
            let raw_inp = tok_obj.get("input").and_then(|v| v.as_u64()).unwrap_or(0);
            let cached = tok_obj.get("cached").and_then(|v| v.as_u64()).unwrap_or(0);
            let inp = raw_inp.saturating_sub(cached);
            let out = tok_obj.get("output").and_then(|v| v.as_u64()).unwrap_or(0);
            let thoughts = tok_obj
                .get("thoughts")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let tokens = TokenCounts {
                input: inp,
                output: out,
                cache_read: cached,
                cache_write_5m: 0,
                cache_write_1h: 0,
                reasoning: thoughts,
            };
            if tokens.total() == 0 {
                continue;
            }
            let model = normalize_model(m.get("model").and_then(|v| v.as_str()));
            let (cost, unpriced) = match pricing.cost(&model, &tokens, None) {
                Some(c) => (c, false),
                None => (0.0, true),
            };
            turns.push(TurnRecord {
                session_key: session_key.clone(),
                turn_id: format!("m-{idx}-{mid}"),
                parent_turn_id: None,
                model,
                timestamp_ms: eff_ts,
                cwd: cwd_primary.clone(),
                tokens,
                cost_usd: cost,
                is_unpriced: unpriced,
                duration_ms: None,
                is_sidechain: false,
                request_key: Some(mid.clone()),
            });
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
        let dur_ms = active_duration_ms(&mut timestamps, 900_000);

        let sessions = if !turns.is_empty() {
            vec![SessionRecord {
                session_key: session_key.clone(),
                device_id: ctx.device_id.clone(),
                source: "gemini".to_string(),
                native_id: session_id,
                parent_session_key: None,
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
                raw_extra_json: None,
                work_mode: None,
                user_prompts,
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

fn upsert_msg(
    m: &serde_json::Value,
    by_id: &mut HashMap<String, serde_json::Value>,
    order: &mut Vec<String>,
    seq: &mut u64,
) {
    let id = m
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            *seq += 1;
            format!("seq-{seq}")
        });
    if !by_id.contains_key(&id) {
        order.push(id.clone());
    }
    by_id.insert(id, m.clone());
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_pricing::ModelPrice;
    use std::collections::BTreeMap;

    #[test]
    fn parses_gemini_jsonl_with_set_patch() {
        let dir = tempfile::tempdir().unwrap();
        let fp = dir.path().join("chat-1.jsonl");
        std::fs::write(
            &fp,
            concat!(
                "{\"sessionId\":\"g-1\",\"id\":\"m1\",\"timestamp\":\"2026-01-01T00:00:01Z\",\"type\":\"gemini\",\"model\":\"model-a\",\"tokens\":{\"input\":1000,\"cached\":400,\"output\":50,\"thoughts\":10}}\n",
                "{\"$set\":{\"lastUpdated\":\"2026-01-01T00:00:05Z\",\"messages\":[{\"id\":\"m1\",\"timestamp\":\"2026-01-01T00:00:01Z\",\"type\":\"gemini\",\"model\":\"model-a\",\"tokens\":{\"input\":1200,\"cached\":400,\"output\":80,\"thoughts\":20}}]}}\n"
            ),
        )
        .unwrap();
        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(1.0),
                output_per_m: Some(4.0),
                cache_read_per_m: Some(0.1),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let b = GeminiAdapter
            .parse_incremental(
                &SourceTarget {
                    path: fp,
                    extra_hint: Some("/workspace/org-a/repo-a".into()),
                },
                None,
                &pricing,
                &ctx,
            )
            .unwrap()
            .unwrap();
        assert_eq!(b.turns.len(), 1);
        assert_eq!(b.turns[0].tokens.input, 800);
        assert_eq!(b.turns[0].tokens.cache_read, 400);
        assert_eq!(b.turns[0].tokens.output, 80);
        assert_eq!(b.turns[0].tokens.reasoning, 20);
    }
}
