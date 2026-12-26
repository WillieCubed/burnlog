//! GitHub Copilot CLI adapter reading `session-store.db` and `session-state/*/events.jsonl`.

use std::collections::HashMap;
use std::fs;
use std::io::BufRead;
use std::path::Path;

use anyhow::Result;
use burnlog_core::{
    DiscoveryRoots, FileCursor, ParseBatch, SessionRecord, TokenCounts, ToolCallRecord, TurnRecord,
    make_session_key, normalize_home_tilde, open_readonly_sqlite,
};
use burnlog_pricing::PricingResolver;

use crate::classify::{active_duration_ms, classify_bash, normalize_model, parse_timestamp_ms};
use crate::{AdapterContext, SourceAdapter, SourceTarget, check_file_cursor, open_buffered_reader};

pub const PARSER_VERSION: u32 = 1;

pub struct CopilotAdapter;

impl SourceAdapter for CopilotAdapter {
    fn id(&self) -> &'static str {
        "copilot"
    }

    fn discover(&self, roots: &DiscoveryRoots) -> Result<Vec<SourceTarget>> {
        let sroot = roots.copilot_home.join("session-state");
        if !sroot.is_dir() {
            return Ok(Vec::new());
        }
        let store_hints = load_store_hints(&roots.copilot_home.join("session-store.db"));
        let mut targets = Vec::new();
        let Ok(rd) = fs::read_dir(sroot) else {
            return Ok(targets);
        };
        for entry in rd.flatten() {
            let sid = entry.file_name().to_string_lossy().to_string();
            let ev = entry.path().join("events.jsonl");
            if ev.is_file() {
                targets.push(SourceTarget {
                    path: ev,
                    extra_hint: store_hints.get(&sid).cloned(),
                });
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
        let sid = target
            .path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();
        let session_key = make_session_key(&ctx.device_id, "copilot", &sid);
        let hint: Option<StoreHint> = target
            .extra_hint
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        let mut cwd_primary = hint
            .as_ref()
            .and_then(|h| h.cwd.as_deref())
            .map(|c| normalize_home_tilde(c, Some(&ctx.local_home)));
        let repo_hint = hint.as_ref().and_then(|h| h.repository.clone());

        let mut reader = open_buffered_reader(&target.path, 0)?;
        let mut line = String::new();
        let mut timestamps = Vec::new();
        let mut shutdown_models: Option<Vec<(String, TokenCounts)>> = None;
        let mut assistant_turns: Vec<TurnRecord> = Vec::new();
        let mut pending_tools: HashMap<String, (i64, String)> = HashMap::new();
        let mut tools: Vec<ToolCallRecord> = Vec::new();
        let mut api_duration_ms = 0u64;
        let mut msg_seq = 0u64;

        while reader.read_line(&mut line)? > 0 {
            let Ok(obj) = serde_json::from_str::<serde_json::Value>(&line) else {
                line.clear();
                continue;
            };
            let ts = parse_timestamp_ms(obj.get("timestamp"));
            if ts > 0 {
                timestamps.push(ts);
            }
            let ev_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let data = obj.get("data").unwrap_or(&serde_json::Value::Null);
            match ev_type {
                "session.start" => {
                    if cwd_primary.is_none()
                        && let Some(c) = data
                            .get("context")
                            .and_then(|x| x.get("cwd"))
                            .and_then(|v| v.as_str())
                    {
                        cwd_primary = Some(normalize_home_tilde(c, Some(&ctx.local_home)));
                    }
                }
                "assistant.message" => {
                    msg_seq += 1;
                    let out = data
                        .get("outputTokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let model = normalize_model(data.get("model").and_then(|v| v.as_str()));
                    if out > 0 {
                        let tokens = TokenCounts {
                            output: out,
                            ..Default::default()
                        };
                        let (cost, unpriced) = match pricing.cost(&model, &tokens, None) {
                            Some(c) => (c, false),
                            None => (0.0, true),
                        };
                        assistant_turns.push(TurnRecord {
                            session_key: session_key.clone(),
                            turn_id: format!("a-{msg_seq}"),
                            parent_turn_id: None,
                            model,
                            timestamp_ms: ts,
                            cwd: cwd_primary.clone(),
                            tokens,
                            cost_usd: cost,
                            is_unpriced: unpriced,
                            duration_ms: None,
                            is_sidechain: false,
                            request_key: None,
                        });
                    }
                }
                "tool.execution_start" => {
                    let cid = data
                        .get("toolCallId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = data
                        .get("toolName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool");
                    let args_str = data
                        .get("arguments")
                        .map(|v| serde_json::to_string(v).unwrap_or_default())
                        .unwrap_or_default();
                    let cls = if name.eq_ignore_ascii_case("bash")
                        || name.eq_ignore_ascii_case("shell")
                    {
                        classify_bash(&args_str)
                    } else {
                        crate::classify::ToolClass::new("other_tool")
                    };
                    if !cid.is_empty() {
                        pending_tools.insert(cid.clone(), (ts, cid.clone()));
                        tools.push(ToolCallRecord {
                            session_key: session_key.clone(),
                            turn_id: format!("a-{}", msg_seq.max(1)),
                            call_id: cid,
                            tool_name: name.to_string(),
                            category: cls.category.to_string(),
                            timestamp_ms: ts,
                            duration_ms: None,
                            input_bytes: args_str.len() as u64,
                            output_bytes: 0,
                            image_bytes: 0,
                            est_injected_tokens: 0,
                            is_error: false,
                            is_ci_poll: cls.is_ci_poll,
                            is_ci_log: cls.is_ci_log,
                            is_sleep_wait: cls.is_sleep_wait,
                            git_commit_sha: None,
                        });
                    }
                }
                "tool.execution_complete" => {
                    if let Some(cid) = data.get("toolCallId").and_then(|v| v.as_str())
                        && let Some((t0, _)) = pending_tools.remove(cid)
                        && let Some(tc) = tools.iter_mut().rev().find(|t| t.call_id == cid)
                    {
                        if ts > 0 && t0 > 0 && ts >= t0 && (ts - t0) <= 1_800_000 {
                            tc.duration_ms = Some((ts - t0) as u64);
                        }
                        tc.is_error = !data
                            .get("success")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true);
                        if let Some(res) = data.get("result") {
                            let (out_b, img_b) = crate::classify::measure_payload_bytes(res);
                            tc.output_bytes = out_b;
                            tc.image_bytes = img_b;
                            tc.est_injected_tokens =
                                crate::classify::estimate_injected_tokens(out_b, img_b);
                        }
                    }
                }
                "session.shutdown" => {
                    if let Some(d) = data.get("totalApiDurationMs").and_then(|v| v.as_u64()) {
                        api_duration_ms = d;
                    }
                    if let Some(metrics) = data.get("modelMetrics").and_then(|v| v.as_object()) {
                        let mut list = Vec::new();
                        for (mname, mval) in metrics {
                            let Some(u) = mval.get("usage").and_then(|v| v.as_object()) else {
                                continue;
                            };
                            let raw_inp =
                                u.get("inputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
                            let cr = u
                                .get("cacheReadTokens")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0);
                            let cw = u
                                .get("cacheWriteTokens")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0);
                            let out = u.get("outputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
                            let inp = if raw_inp >= cr {
                                raw_inp.saturating_sub(cr).saturating_sub(cw)
                            } else {
                                raw_inp
                            };
                            list.push((
                                normalize_model(Some(mname)),
                                TokenCounts {
                                    input: inp,
                                    output: out,
                                    cache_read: cr,
                                    cache_write_5m: cw,
                                    cache_write_1h: 0,
                                    reasoning: 0,
                                },
                            ));
                        }
                        if !list.is_empty() {
                            shutdown_models = Some(list);
                        }
                    }
                }
                _ => {}
            }
            line.clear();
        }

        let started_at_ms = timestamps
            .iter()
            .copied()
            .filter(|t| *t > 0)
            .min()
            .unwrap_or(0);
        let ended_at_ms = timestamps.iter().copied().max().unwrap_or(0);
        let dur_ms = active_duration_ms(&mut timestamps, 900_000).max(api_duration_ms);

        // Prefer authoritative `session.shutdown.modelMetrics` over partial per-message outputTokens.
        let turns: Vec<TurnRecord> = if let Some(metrics) = shutdown_models {
            metrics
                .into_iter()
                .enumerate()
                .filter(|(_, (_, tok))| tok.total() > 0)
                .map(|(i, (model, tokens))| {
                    let (cost, unpriced) = match pricing.cost(&model, &tokens, None) {
                        Some(c) => (c, false),
                        None => (0.0, true),
                    };
                    TurnRecord {
                        session_key: session_key.clone(),
                        turn_id: format!("mm-{i}-{model}"),
                        parent_turn_id: None,
                        model,
                        timestamp_ms: if ended_at_ms > 0 {
                            ended_at_ms
                        } else {
                            started_at_ms
                        },
                        cwd: cwd_primary.clone(),
                        tokens,
                        cost_usd: cost,
                        is_unpriced: unpriced,
                        duration_ms: None,
                        is_sidechain: false,
                        request_key: None,
                    }
                })
                .collect()
        } else {
            assistant_turns
        };

        let total_cost: f64 = turns.iter().map(|t| t.cost_usd).sum();
        let raw_extra_json = repo_hint
            .as_deref()
            .map(|r| serde_json::json!({ "repository": r }).to_string());

        let sessions = if !turns.is_empty() {
            vec![SessionRecord {
                session_key: session_key.clone(),
                device_id: ctx.device_id.clone(),
                source: "copilot".to_string(),
                native_id: sid,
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
            tool_calls: tools,
            replace_sessions: if cursor.is_some() {
                vec![session_key]
            } else {
                Vec::new()
            },
        }))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoreHint {
    cwd: Option<String>,
    repository: Option<String>,
}

fn load_store_hints(db_path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if !db_path.is_file() {
        return map;
    }
    let Ok(conn) = open_readonly_sqlite(db_path) else {
        return map;
    };
    let Ok(mut stmt) = conn.prepare("SELECT id, cwd, repository FROM sessions") else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    }) else {
        return map;
    };
    for (id, cwd, repo) in rows.flatten() {
        if let Ok(json) = serde_json::to_string(&StoreHint {
            cwd,
            repository: repo,
        }) {
            map.insert(id, json);
        }
    }
    map
}
