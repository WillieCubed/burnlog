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

pub const PARSER_VERSION: u32 = 3;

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
        let mut tool_models: Vec<Option<String>> = Vec::new();
        let mut active_model: Option<String> = None;
        let mut api_duration_ms = 0u64;
        let mut msg_seq = 0u64;
        let mut user_prompts = 0u64;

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
                "user.message" => {
                    user_prompts += 1;
                }
                "assistant.message" => {
                    msg_seq += 1;
                    let out = data
                        .get("outputTokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let model = normalize_model(data.get("model").and_then(|v| v.as_str()));
                    if model != "unknown" {
                        active_model = Some(model.clone());
                    }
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
                            program: cls.program,
                        });
                        tool_models.push(active_model.clone());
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
        let used_shutdown = shutdown_models.is_some();
        let turns: Vec<TurnRecord> = if let Some(metrics) = shutdown_models {
            let filtered: Vec<(String, TokenCounts)> = metrics
                .into_iter()
                .filter(|(_, tok)| tok.total() > 0)
                .collect();
            let single_model_dur = if filtered.len() == 1 && api_duration_ms > 0 {
                Some(api_duration_ms)
            } else {
                None
            };
            filtered
                .into_iter()
                .enumerate()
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
                        duration_ms: single_model_dur,
                        is_sidechain: false,
                        request_key: None,
                    }
                })
                .collect()
        } else {
            assistant_turns
        };

        // Remap tool calls so none dangle against discarded `a-N` turn IDs when shutdown
        // `mm-i-model` turns win (or when an assistant message had zero output tokens).
        if !turns.is_empty() {
            if used_shutdown {
                let by_model: HashMap<&str, &str> = turns
                    .iter()
                    .map(|t| (t.model.as_str(), t.turn_id.as_str()))
                    .collect();
                let fallback = turns[0].turn_id.as_str();
                for (i, tc) in tools.iter_mut().enumerate() {
                    let mapped = tool_models
                        .get(i)
                        .and_then(|m| m.as_deref())
                        .and_then(|m| by_model.get(m).copied())
                        .unwrap_or(fallback);
                    tc.turn_id = mapped.to_string();
                }
            } else {
                let valid_ids: std::collections::HashSet<&str> =
                    turns.iter().map(|t| t.turn_id.as_str()).collect();
                let fallback = turns.last().map(|t| t.turn_id.as_str()).unwrap_or("");
                for tc in &mut tools {
                    if !valid_ids.contains(tc.turn_id.as_str()) {
                        tc.turn_id = fallback.to_string();
                    }
                }
            }
        }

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

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_pricing::ModelPrice;
    use std::collections::BTreeMap;

    fn sample_pricing() -> PricingResolver {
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
        PricingResolver::from_models(models)
    }

    #[test]
    fn remaps_tool_calls_to_shutdown_model_metrics_turns() {
        let dir = tempfile::tempdir().unwrap();
        let cop_home = dir.path().join(".copilot");
        let sdir = cop_home.join("session-state/cp-1");
        std::fs::create_dir_all(&sdir).unwrap();
        {
            let conn = rusqlite::Connection::open(cop_home.join("session-store.db")).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT, cwd TEXT, repository TEXT);
                 INSERT INTO sessions VALUES ('cp-1', '/workspace/org-a/repo-a', 'org-a/repo-a');",
            )
            .unwrap();
        }
        std::fs::write(
            sdir.join("events.jsonl"),
            concat!(
                "{\"type\":\"user.message\",\"timestamp\":\"2026-01-01T00:00:01Z\",\"data\":{}}\n",
                "{\"type\":\"assistant.message\",\"timestamp\":\"2026-01-01T00:00:02Z\",\"data\":{\"model\":\"model-a\",\"outputTokens\":20}}\n",
                "{\"type\":\"tool.execution_start\",\"timestamp\":\"2026-01-01T00:00:03Z\",\"data\":{\"toolCallId\":\"tc-1\",\"toolName\":\"bash\",\"arguments\":{\"command\":\"gh run watch 1\"}}}\n",
                "{\"type\":\"tool.execution_complete\",\"timestamp\":\"2026-01-01T00:00:06Z\",\"data\":{\"toolCallId\":\"tc-1\",\"success\":true,\"result\":\"ok\"}}\n",
                "{\"type\":\"session.shutdown\",\"timestamp\":\"2026-01-01T00:00:10Z\",\"data\":{\"totalApiDurationMs\":4500,\"modelMetrics\":{\"model-a\":{\"usage\":{\"inputTokens\":1000,\"cacheReadTokens\":400,\"outputTokens\":120}}}}}\n"
            ),
        )
        .unwrap();

        let roots = DiscoveryRoots::under(dir.path());
        let adapter = CopilotAdapter;
        let targets = adapter.discover(&roots).unwrap();
        assert_eq!(targets.len(), 1);

        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let b = adapter
            .parse_incremental(&targets[0], None, &sample_pricing(), &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(b.turns.len(), 1);
        assert_eq!(b.turns[0].turn_id, "mm-0-model-a");
        assert_eq!(b.turns[0].duration_ms, Some(4500));
        assert_eq!(b.tool_calls.len(), 1);
        assert_eq!(b.tool_calls[0].turn_id, "mm-0-model-a");
        assert_eq!(b.tool_calls[0].duration_ms, Some(3000));
        assert!(b.tool_calls[0].is_ci_poll);
        assert_eq!(b.sessions[0].user_prompts, 1);
        assert_eq!(b.sessions[0].cwd_primary.as_deref(), Some("~/org-a/repo-a"));
    }

    #[test]
    fn remaps_tool_calls_without_shutdown_when_assistant_output_is_zero() {
        let dir = tempfile::tempdir().unwrap();
        let sdir = dir.path().join(".copilot/session-state/cp-2");
        std::fs::create_dir_all(&sdir).unwrap();
        let ev = sdir.join("events.jsonl");
        std::fs::write(
            &ev,
            concat!(
                "{\"type\":\"assistant.message\",\"timestamp\":\"2026-01-01T00:00:01Z\",\"data\":{\"model\":\"model-a\",\"outputTokens\":50}}\n",
                "{\"type\":\"assistant.message\",\"timestamp\":\"2026-01-01T00:00:02Z\",\"data\":{\"model\":\"model-a\",\"outputTokens\":0}}\n",
                "{\"type\":\"tool.execution_start\",\"timestamp\":\"2026-01-01T00:00:03Z\",\"data\":{\"toolCallId\":\"tc-2\",\"toolName\":\"shell\",\"arguments\":{\"cmd\":\"ls\"}}}\n",
                "{\"type\":\"tool.execution_complete\",\"timestamp\":\"2026-01-01T00:00:05Z\",\"data\":{\"toolCallId\":\"tc-2\",\"success\":false,\"result\":\"err\"}}\n"
            ),
        )
        .unwrap();

        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let b = CopilotAdapter
            .parse_incremental(
                &SourceTarget {
                    path: ev,
                    extra_hint: None,
                },
                None,
                &sample_pricing(),
                &ctx,
            )
            .unwrap()
            .unwrap();
        assert_eq!(b.turns.len(), 1);
        assert_eq!(b.turns[0].turn_id, "a-1");
        assert_eq!(b.tool_calls[0].turn_id, "a-1");
        assert!(b.tool_calls[0].is_error);
        assert_eq!(b.tool_calls[0].duration_ms, Some(2000));
    }
}
