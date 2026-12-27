//! Claude Code JSONL(.zst) adapter with streaming message merge and subagent folding.

use std::collections::HashMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};

use anyhow::Result;
use burnlog_core::{
    DiscoveryRoots, FileCursor, ParseBatch, SessionRecord, TokenCounts, ToolCallRecord, TurnRecord,
    make_session_key, normalize_home_tilde,
};
use burnlog_pricing::PricingResolver;
use walkdir::WalkDir;

use crate::classify::{
    active_duration_ms, classify_claude_tool, estimate_injected_tokens, measure_payload_bytes,
    normalize_model, parse_timestamp_ms,
};
use crate::{
    AdapterContext, SourceAdapter, SourceTarget, check_file_cursor, clean_title,
    open_buffered_reader,
};

pub const PARSER_VERSION: u32 = 4;

pub struct ClaudeAdapter;

impl SourceAdapter for ClaudeAdapter {
    fn id(&self) -> &'static str {
        "claude"
    }

    fn discover(&self, roots: &DiscoveryRoots) -> Result<Vec<SourceTarget>> {
        use rayon::prelude::*;
        if !roots.claude_projects.is_dir() {
            return Ok(Vec::new());
        }
        let entries: Vec<PathBuf> = std::fs::read_dir(&roots.claude_projects)?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .collect();
        let targets: Vec<SourceTarget> = entries
            .par_iter()
            .flat_map_iter(|p| {
                if p.is_file() {
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if name.ends_with(".jsonl") || name.ends_with(".jsonl.zst") {
                        return vec![SourceTarget {
                            path: p.clone(),
                            extra_hint: None,
                        }];
                    }
                    return Vec::new();
                }
                WalkDir::new(p)
                    .follow_links(false)
                    .into_iter()
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_type().is_file())
                    .filter_map(|e| {
                        let path = e.path();
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        if name.ends_with(".jsonl") || name.ends_with(".jsonl.zst") {
                            Some(SourceTarget {
                                path: path.to_path_buf(),
                                extra_hint: None,
                            })
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .collect();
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

        let (parent_sid, is_subagent) = session_identity_from_path(&target.path);
        let session_key = make_session_key(&ctx.device_id, "claude", &parent_sid);
        let start_offset =
            if state.append_from > 0 && !target.path.to_string_lossy().ends_with(".zst") {
                state.append_from
            } else {
                0
            };

        let reader = open_buffered_reader(&target.path, start_offset)?;
        let mut bytes_read = start_offset;
        let mut turns: HashMap<String, TurnRecord> = HashMap::new();
        let mut tool_calls: HashMap<String, ToolCallRecord> = HashMap::new();
        let mut pending_tools: HashMap<String, (i64, String)> = HashMap::new();
        let mut timestamps = Vec::new();
        let mut cwd_primary: Option<String> = None;
        let mut last_cwd: Option<String> = None;
        let mut user_prompts = 0u64;
        let mut title: Option<String> = None;
        let mut line = String::new();
        let mut line_idx = 0u64;
        let mut reader = reader;
        let file_tag = target
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("main");

        loop {
            line.clear();
            let n = reader.read_line(&mut line)?;
            if n == 0 {
                break;
            }
            // Do not advance byte offset past an unterminated trailing line.
            if !line.ends_with('\n') && !target.path.to_string_lossy().ends_with(".zst") {
                break;
            }
            bytes_read += n as u64;
            line_idx += 1;
            if line.trim().is_empty() {
                continue;
            }
            // Fast byte prefilter: skip progress, snapshot, and queue lines
            // without allocating a serde_json DOM tree.
            let has_assistant = line.contains("\"assistant\"");
            let has_tool_result = line.contains("\"tool_result\"");
            let has_user = !is_subagent
                && (line.contains("\"type\":\"user\"") || line.contains("\"type\": \"user\""));
            if !has_assistant && !has_tool_result && !has_user {
                if !is_subagent && let Some(saved) = parse_title_line(&line) {
                    title = Some(saved);
                    continue;
                }
                if cwd_primary.is_none()
                    && let Some(pos) = line.find("\"cwd\":\"")
                {
                    let rest = &line[pos + 7..];
                    if let Some(end) = rest.find('"') {
                        let norm = normalize_home_tilde(&rest[..end], Some(&ctx.local_home));
                        cwd_primary = Some(norm.clone());
                        last_cwd = Some(norm);
                    }
                }
                continue;
            }
            let Ok(obj) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let ts = parse_timestamp_ms(obj.get("timestamp"));
            if ts > 0 {
                timestamps.push(ts);
            }
            if let Some(c) = obj.get("cwd").and_then(|v| v.as_str()) {
                let norm = normalize_home_tilde(c, Some(&ctx.local_home));
                if cwd_primary.is_none() {
                    cwd_primary = Some(norm.clone());
                }
                last_cwd = Some(norm);
            }

            let entry_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let msg = obj.get("message");
            if entry_type == "assistant"
                && let Some(m) = msg
            {
                let mid = m
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{file_tag}:{start_offset}:{line_idx}"));
                let model = normalize_model(m.get("model").and_then(|v| v.as_str()));
                let usage = m.get("usage");
                let tokens = parse_claude_usage(usage);
                let req_key = if is_subagent {
                    Some(format!("sub:{file_tag}:{mid}"))
                } else {
                    Some(mid.clone())
                };

                let entry = turns.entry(mid.clone()).or_insert_with(|| TurnRecord {
                    session_key: session_key.clone(),
                    turn_id: if is_subagent {
                        format!("sub:{file_tag}:{mid}")
                    } else {
                        mid.clone()
                    },
                    parent_turn_id: None,
                    model: model.clone(),
                    timestamp_ms: ts,
                    cwd: last_cwd.clone(),
                    tokens: TokenCounts::default(),
                    cost_usd: 0.0,
                    is_unpriced: false,
                    duration_ms: None,
                    is_sidechain: is_subagent
                        || obj
                            .get("isSidechain")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                    request_key: req_key,
                });

                if entry.model == "unknown" && model != "unknown" {
                    entry.model = model;
                }
                if entry.timestamp_ms <= 0 && ts > 0 {
                    entry.timestamp_ms = ts;
                }
                if entry.cwd.is_none() {
                    entry.cwd = last_cwd.clone();
                }
                if tokens.total() >= entry.tokens.total() {
                    entry.tokens = tokens;
                    if entry.model != "unknown" && entry.tokens.total() > 0 {
                        match pricing.cost(&entry.model, &entry.tokens, None) {
                            Some(usd) => {
                                entry.cost_usd = usd;
                                entry.is_unpriced = false;
                            }
                            None => {
                                entry.cost_usd = 0.0;
                                entry.is_unpriced = true;
                            }
                        }
                    }
                }

                if let Some(content) = m.get("content").and_then(|v| v.as_array()) {
                    for blk in content {
                        if blk.get("type").and_then(|v| v.as_str()) != Some("tool_use") {
                            continue;
                        }
                        let name = blk.get("name").and_then(|v| v.as_str()).unwrap_or("tool");
                        let call_id = blk
                            .get("id")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("{mid}:tc:{}", tool_calls.len()));
                        let inp = blk.get("input");
                        let cls = classify_claude_tool(name, inp);
                        let input_bytes = inp
                            .map(|v| {
                                serde_json::to_string(v)
                                    .map(|s| s.len() as u64)
                                    .unwrap_or(0)
                            })
                            .unwrap_or(0);
                        pending_tools.insert(call_id.clone(), (ts, call_id.clone()));
                        tool_calls.insert(
                            call_id.clone(),
                            ToolCallRecord {
                                session_key: session_key.clone(),
                                turn_id: entry.turn_id.clone(),
                                call_id,
                                tool_name: name.to_string(),
                                category: cls.category.to_string(),
                                timestamp_ms: ts,
                                duration_ms: None,
                                input_bytes,
                                output_bytes: 0,
                                image_bytes: 0,
                                est_injected_tokens: 0,
                                is_error: false,
                                is_ci_poll: cls.is_ci_poll,
                                is_ci_log: cls.is_ci_log,
                                is_sleep_wait: cls.is_sleep_wait,
                                git_commit_sha: None,
                                program: cls.program,
                            },
                        );
                    }
                }
            } else if entry_type == "user" {
                let mut saw_tool_result = false;
                if let Some(content) = msg
                    .and_then(|m| m.get("content"))
                    .and_then(|v| v.as_array())
                {
                    for blk in content {
                        if blk.get("type").and_then(|v| v.as_str()) != Some("tool_result") {
                            continue;
                        }
                        saw_tool_result = true;
                        let Some(tool_id) = blk.get("tool_use_id").and_then(|v| v.as_str()) else {
                            continue;
                        };
                        let (out_b, img_b) = blk
                            .get("content")
                            .map(measure_payload_bytes)
                            .unwrap_or((0, 0));
                        let is_err = blk
                            .get("is_error")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        if let Some((t0, key)) = pending_tools.remove(tool_id)
                            && let Some(tc) = tool_calls.get_mut(&key)
                        {
                            tc.output_bytes = tc.output_bytes.saturating_add(out_b);
                            tc.image_bytes = tc.image_bytes.saturating_add(img_b);
                            tc.est_injected_tokens =
                                estimate_injected_tokens(tc.output_bytes, tc.image_bytes);
                            tc.is_error = tc.is_error || is_err;
                            if ts > 0 && t0 > 0 && ts >= t0 && (ts - t0) <= 1_800_000 {
                                tc.duration_ms = Some((ts - t0) as u64);
                            }
                        } else if let Some(tc) = tool_calls.get_mut(tool_id) {
                            tc.output_bytes = tc.output_bytes.saturating_add(out_b);
                            tc.image_bytes = tc.image_bytes.saturating_add(img_b);
                            tc.est_injected_tokens =
                                estimate_injected_tokens(tc.output_bytes, tc.image_bytes);
                            tc.is_error = tc.is_error || is_err;
                        } else if start_offset > 0 {
                            // Cross-chunk `tool_result`: emit a partial update keyed by
                            // `(session_key, call_id)` so `store/write.rs` merges it into
                            // the existing `tool_calls` row without clobbering metadata.
                            tool_calls.insert(
                                tool_id.to_string(),
                                ToolCallRecord {
                                    session_key: session_key.clone(),
                                    turn_id: String::new(),
                                    call_id: tool_id.to_string(),
                                    tool_name: String::new(),
                                    category: String::new(),
                                    timestamp_ms: ts,
                                    duration_ms: None,
                                    input_bytes: 0,
                                    output_bytes: out_b,
                                    image_bytes: img_b,
                                    est_injected_tokens: estimate_injected_tokens(out_b, img_b),
                                    is_error: is_err,
                                    is_ci_poll: false,
                                    is_ci_log: false,
                                    is_sleep_wait: false,
                                    git_commit_sha: None,
                                    program: None,
                                },
                            );
                        }
                    }
                }
                if !saw_tool_result && !is_subagent && is_claude_user_prompt(&obj) {
                    user_prompts += 1;
                }
            }
        }

        let turn_list: Vec<TurnRecord> = turns
            .into_values()
            .filter(|t| t.tokens.total() > 0)
            .collect();
        let tool_list: Vec<ToolCallRecord> = tool_calls.into_values().collect();
        let total_cost: f64 = turn_list.iter().map(|t| t.cost_usd).sum();
        let started_at_ms = turn_list
            .iter()
            .map(|t| t.timestamp_ms)
            .filter(|t| *t > 0)
            .min()
            .unwrap_or_else(|| {
                timestamps
                    .iter()
                    .copied()
                    .filter(|t| *t > 0)
                    .min()
                    .unwrap_or(0)
            });
        let ended_at_ms = turn_list
            .iter()
            .map(|t| t.timestamp_ms)
            .max()
            .unwrap_or_else(|| timestamps.iter().copied().max().unwrap_or(0));
        let dur_ms = active_duration_ms(&mut timestamps, 900_000);

        // A title can arrive on its own after the last turn. Only an append may emit a session for
        // it, because a log with a title and no usage is not a session worth listing.
        let renamed = start_offset > 0 && title.is_some();
        let session = if !turn_list.is_empty() || !tool_list.is_empty() || renamed {
            vec![SessionRecord {
                session_key: session_key.clone(),
                device_id: ctx.device_id.clone(),
                source: "claude".to_string(),
                native_id: parent_sid,
                parent_session_key: None,
                title_redacted: title,
                cwd_primary: if is_subagent { None } else { cwd_primary },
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

        let next_offset = if target.path.to_string_lossy().ends_with(".zst") {
            state.size_bytes
        } else {
            bytes_read
        };

        Ok(Some(ParseBatch {
            cursor: Some(FileCursor {
                source: self.id().to_string(),
                path: target.path.to_string_lossy().to_string(),
                size_bytes: state.size_bytes,
                mtime_ns: state.mtime_ns,
                byte_offset: next_offset,
                parser_version: PARSER_VERSION,
                blake3_head: state.blake3_head,
            }),
            sessions: session,
            turns: turn_list,
            tool_calls: tool_list,
            replace_sessions: Vec::new(),
        }))
    }
}

/// Read the title from an `ai-title` or `custom-title` line. Claude Code repeats these lines as a
/// session grows, and the last one is current.
fn parse_title_line(line: &str) -> Option<String> {
    if !line.contains("-title\"") {
        return None;
    }
    let obj: serde_json::Value = serde_json::from_str(line).ok()?;
    let field = match obj.get("type")?.as_str()? {
        "ai-title" => "aiTitle",
        "custom-title" => "customTitle",
        _ => return None,
    };
    clean_title(obj.get(field)?.as_str()?)
}

fn session_identity_from_path(path: &Path) -> (String, bool) {
    let comps: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    if let Some(sub_pos) = comps.iter().position(|c| c == "subagents")
        && sub_pos >= 1
    {
        return (comps[sub_pos - 1].clone(), true);
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let sid = name
        .strip_suffix(".jsonl.zst")
        .or_else(|| name.strip_suffix(".jsonl"))
        .unwrap_or(name);
    (sid.to_string(), false)
}

fn parse_claude_usage(usage: Option<&serde_json::Value>) -> TokenCounts {
    let Some(u) = usage else {
        return TokenCounts::default();
    };
    let input = u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let out_base = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let thinking = u
        .get("output_tokens_details")
        .and_then(|d| d.get("thinking_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_read = u
        .get("cache_read_input_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cc = u.get("cache_creation");
    let cw5_explicit = cc
        .and_then(|c| c.get("ephemeral_5m_input_tokens"))
        .and_then(|v| v.as_u64());
    let cw1_explicit = cc
        .and_then(|c| c.get("ephemeral_1h_input_tokens"))
        .and_then(|v| v.as_u64());
    let (cw5, cw1) = match (cw5_explicit, cw1_explicit) {
        (Some(a), Some(b)) => (a, b),
        (Some(a), None) => (a, 0),
        (None, Some(b)) => (0, b),
        (None, None) => (
            u.get("cache_creation_input_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            0,
        ),
    };
    TokenCounts {
        input,
        // `output_tokens` already includes the thinking tokens.
        output: out_base.saturating_sub(thinking),
        cache_read,
        cache_write_5m: cw5,
        cache_write_1h: cw1,
        reasoning: thinking,
    }
}

fn is_claude_user_prompt(obj: &serde_json::Value) -> bool {
    if obj.get("isMeta").and_then(|v| v.as_bool()).unwrap_or(false)
        || obj
            .get("isSidechain")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        return false;
    }
    let Some(content) = obj.get("message").and_then(|m| m.get("content")) else {
        return false;
    };
    match content {
        serde_json::Value::String(s) => !s.trim().is_empty(),
        serde_json::Value::Array(items) => {
            !items.is_empty()
                && items
                    .iter()
                    .all(|b| b.get("type").and_then(|v| v.as_str()) != Some("tool_result"))
                && items.iter().any(|b| {
                    matches!(
                        b.get("type").and_then(|v| v.as_str()),
                        Some("text") | Some("image")
                    )
                })
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_pricing::ModelPrice;
    use std::collections::BTreeMap;

    #[test]
    fn merges_streaming_chunks_and_folds_subagent() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join(".claude/projects/-workspace-org-a-repo-a");
        let sub = proj.join("sess-1/subagents");
        std::fs::create_dir_all(&sub).unwrap();
        let main_log = proj.join("sess-1.jsonl");
        let sub_log = sub.join("agent-1.jsonl");
        std::fs::write(
            &main_log,
            concat!(
                "{\"type\":\"assistant\",\"timestamp\":\"2026-01-01T00:00:01Z\",\"cwd\":\"/workspace/org-a/repo-a\",\"message\":{\"id\":\"m1\",\"model\":\"model-a\",\"usage\":{\"input_tokens\":100,\"output_tokens\":5,\"cache_creation\":{\"ephemeral_5m_input_tokens\":20,\"ephemeral_1h_input_tokens\":10},\"cache_read_input_tokens\":50},\"content\":[{\"type\":\"tool_use\",\"id\":\"tu1\",\"name\":\"Bash\",\"input\":{\"command\":\"gh run watch 1\"}}]}}\n",
                "{\"type\":\"assistant\",\"timestamp\":\"2026-01-01T00:00:02Z\",\"cwd\":\"/workspace/org-a/repo-a\",\"message\":{\"id\":\"m1\",\"model\":\"model-a\",\"usage\":{\"input_tokens\":100,\"output_tokens\":25,\"cache_creation\":{\"ephemeral_5m_input_tokens\":20,\"ephemeral_1h_input_tokens\":10},\"cache_read_input_tokens\":50},\"content\":[]}}\n",
                "{\"type\":\"user\",\"timestamp\":\"2026-01-01T00:00:06Z\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"tu1\",\"content\":\"done ok\"}]}}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            &sub_log,
            "{\"type\":\"assistant\",\"timestamp\":\"2026-01-01T00:00:03Z\",\"cwd\":\"/workspace/org-a/repo-a\",\"message\":{\"id\":\"sm1\",\"model\":\"model-b\",\"usage\":{\"input_tokens\":40,\"output_tokens\":10},\"content\":[]}}\n",
        )
        .unwrap();

        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(1.0),
                output_per_m: Some(2.0),
                cache_read_per_m: Some(0.1),
                cache_write_5m_per_m: Some(1.25),
                cache_write_1h_per_m: Some(2.0),
                ..Default::default()
            },
        );
        models.insert(
            "model-b".into(),
            ModelPrice {
                input_per_m: Some(1.0),
                output_per_m: Some(2.0),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let adapter = ClaudeAdapter;
        let b1 = adapter
            .parse_incremental(
                &SourceTarget {
                    path: main_log,
                    extra_hint: None,
                },
                None,
                &pricing,
                &ctx,
            )
            .unwrap()
            .unwrap();
        assert_eq!(b1.turns.len(), 1);
        assert_eq!(b1.turns[0].tokens.output, 25);
        assert_eq!(b1.turns[0].tokens.cache_write_5m, 20);
        assert_eq!(b1.turns[0].tokens.cache_write_1h, 10);
        assert_eq!(b1.tool_calls.len(), 1);
        assert!(b1.tool_calls[0].is_ci_poll);
        assert_eq!(b1.tool_calls[0].duration_ms, Some(5000));

        let b2 = adapter
            .parse_incremental(
                &SourceTarget {
                    path: sub_log,
                    extra_hint: None,
                },
                None,
                &pricing,
                &ctx,
            )
            .unwrap()
            .unwrap();
        assert_eq!(b2.sessions[0].native_id, "sess-1");
        assert!(b2.turns[0].is_sidechain);
    }

    #[test]
    fn incremental_append_emits_partial_tool_result_and_merges_in_store() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join(".claude/projects/-workspace-org-a-repo-a");
        std::fs::create_dir_all(&proj).unwrap();
        let log = proj.join("sess-inc.jsonl");
        // Pad chunk 1 past the 4 KiB head-hash window so appending chunk 2 uses `start_offset > 0`.
        let mut chunk1 = concat!(
            "{\"type\":\"user\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"message\":{\"content\":\"run tests\"}}\n",
            "{\"type\":\"user\",\"isMeta\":true,\"timestamp\":\"2026-01-01T00:00:00Z\",\"message\":{\"content\":\"meta\"}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2026-01-01T00:00:01Z\",\"cwd\":\"/workspace/org-a/repo-a\",\"message\":{\"id\":\"m1\",\"model\":\"model-a\",\"usage\":{\"input_tokens\":100,\"output_tokens\":20},\"content\":[{\"type\":\"tool_use\",\"id\":\"tu-cross\",\"name\":\"Bash\",\"input\":{\"command\":\"cargo test\"}}]}}\n"
        )
        .to_string();
        while chunk1.len() < 4200 {
            chunk1.push_str("{\"type\":\"progress\",\"note\":\"padding past head hash window\"}\n");
        }
        std::fs::write(&log, &chunk1).unwrap();

        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(1.0),
                output_per_m: Some(2.0),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let adapter = ClaudeAdapter;
        let target = SourceTarget {
            path: log.clone(),
            extra_hint: None,
        };
        let mut store = burnlog_core::IndexStore::open_in_memory().unwrap();

        let b1 = adapter
            .parse_incremental(&target, None, &pricing, &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(b1.sessions[0].user_prompts, 1);
        assert_eq!(b1.tool_calls[0].output_bytes, 0);
        let cur1 = b1.cursor.clone().unwrap();
        store.upsert_parse_batch(&b1).unwrap();

        // Append chunk 2 with cross-chunk tool_result + second turn 10s later.
        let chunk2 = concat!(
            "{\"type\":\"user\",\"timestamp\":\"2026-01-01T00:00:05Z\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"tu-cross\",\"is_error\":true,\"content\":\"test failed\"}]}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2026-01-01T00:00:11Z\",\"cwd\":\"/workspace/org-a/repo-a\",\"message\":{\"id\":\"m2\",\"model\":\"model-a\",\"usage\":{\"input_tokens\":120,\"output_tokens\":30},\"content\":[]}}\n"
        );
        let mut combined = chunk1;
        combined.push_str(chunk2);
        std::fs::write(&log, combined).unwrap();

        let b2 = adapter
            .parse_incremental(&target, Some(&cur1), &pricing, &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(b2.tool_calls.len(), 1);
        assert!(b2.tool_calls[0].tool_name.is_empty());
        assert!(b2.tool_calls[0].is_error);
        store.upsert_parse_batch(&b2).unwrap();
        let sk = b1.sessions[0].session_key.clone();
        store
            .recompute_session_rollups(std::slice::from_ref(&sk))
            .unwrap();

        let tcs = store.list_tool_calls_for_session(&sk).unwrap();
        assert_eq!(tcs.len(), 1);
        assert_eq!(tcs[0].turn_id, "m1");
        assert_eq!(tcs[0].tool_name, "Bash");
        assert_eq!(tcs[0].category, "build_and_test");
        assert_eq!(tcs[0].output_bytes, "test failed".len() as u64);
        assert!(tcs[0].is_error);
        assert_eq!(tcs[0].duration_ms, Some(4000));

        let sessions = store.list_sessions(Some("dev")).unwrap();
        assert_eq!(sessions[0].duration_active_ms, 10_000);
    }
}
