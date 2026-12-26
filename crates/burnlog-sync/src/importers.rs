//! Zero-PII importers for non-coding AI exports (ChatGPT, Claude.ai/Desktop, Ollama).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use burnlog_core::{
    IndexStore, ParseBatch, SessionRecord, TokenCounts, TurnRecord, make_session_key,
};
use chrono::DateTime;
use serde_json::Value;

use crate::bundle::ImportSummary;

fn infer_work_mode(user_prompts: u64, turn_count: usize) -> Option<String> {
    if user_prompts > 0 && turn_count > 0 {
        Some("interactive".to_string())
    } else {
        None
    }
}

fn parse_epoch_ms(v: Option<&Value>) -> Option<i64> {
    let val = v?;
    if let Some(f) = val.as_f64() {
        if !f.is_finite() || f <= 0.0 {
            return None;
        }
        // Heuristic: values below 1e11 are Unix seconds; larger values are already milliseconds.
        let ms = if f < 1e11 { f * 1000.0 } else { f };
        return Some(ms as i64);
    }
    if let Some(s) = val.as_str() {
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return Some(dt.timestamp_millis());
        }
        if let Ok(num) = s.parse::<f64>()
            && num.is_finite()
            && num > 0.0
        {
            let ms = if num < 1e11 { num * 1000.0 } else { num };
            return Some(ms as i64);
        }
    }
    None
}

fn conversation_list(root: &Value) -> Vec<&Value> {
    if let Some(arr) = root.as_array() {
        return arr.iter().collect();
    }
    if let Some(arr) = root.get("conversations").and_then(Value::as_array) {
        return arr.iter().collect();
    }
    if root.is_object() {
        return vec![root];
    }
    Vec::new()
}

fn persist_batch(
    store: &mut IndexStore,
    device_id: &str,
    batch: &ParseBatch,
) -> Result<ImportSummary> {
    store.upsert_parse_batch(batch)?;
    let max_cursor_ms = batch
        .sessions
        .iter()
        .map(|s| s.ended_at_ms)
        .chain(batch.turns.iter().map(|t| t.timestamp_ms))
        .max()
        .unwrap_or(0);
    Ok(ImportSummary {
        device_id: device_id.to_string(),
        sessions: batch.sessions.len(),
        turns: batch.turns.len(),
        tool_calls: batch.tool_calls.len(),
        max_cursor_ms,
        bundle_blake3: String::new(),
    })
}

/// Parse a ChatGPT `conversations.json` export into structured records without copying prompts,
/// titles, message bodies, or user profile fields.
pub fn parse_chatgpt_export(device_id: &str, raw_json: &str) -> Result<ParseBatch> {
    let root: Value =
        serde_json::from_str(raw_json).context("invalid JSON in ChatGPT conversations export")?;
    let mut batch = ParseBatch::default();

    for (idx, conv) in conversation_list(&root).into_iter().enumerate() {
        let Some(obj) = conv.as_object() else {
            continue;
        };
        let fallback_id = format!("chatgpt-{idx}");
        let native_id = obj
            .get("id")
            .or_else(|| obj.get("conversation_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&fallback_id);
        let session_key = make_session_key(device_id, "chatgpt", native_id);
        let default_model = obj
            .get("default_model_slug")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown");
        let conv_start = parse_epoch_ms(obj.get("create_time")).unwrap_or(0);
        let conv_end = parse_epoch_ms(obj.get("update_time")).unwrap_or(conv_start);

        let mut min_ts = if conv_start > 0 { conv_start } else { i64::MAX };
        let mut max_ts = conv_end;
        let mut user_prompts: u64 = 0;
        let mut turns = Vec::new();

        if let Some(mapping) = obj.get("mapping").and_then(Value::as_object) {
            for (node_id, node) in mapping {
                let Some(msg) = node.get("message").and_then(Value::as_object) else {
                    continue;
                };
                let role = msg
                    .get("author")
                    .and_then(|a| a.get("role"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let ts_ms = parse_epoch_ms(msg.get("create_time")).unwrap_or(conv_start);
                if ts_ms > 0 {
                    min_ts = min_ts.min(ts_ms);
                    max_ts = max_ts.max(ts_ms);
                }
                if role == "user" {
                    user_prompts = user_prompts.saturating_add(1);
                    continue;
                }
                if role != "assistant" {
                    continue;
                }
                let turn_id = msg
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(node_id)
                    .to_string();
                let parent_turn_id = node
                    .get("parent")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let metadata = msg.get("metadata").and_then(Value::as_object);
                let model = metadata
                    .and_then(|m| m.get("model_slug"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(default_model)
                    .to_string();
                let usage = metadata.and_then(|m| m.get("usage"));
                let tokens = TokenCounts {
                    input: usage
                        .and_then(|u| u.get("prompt_tokens").or_else(|| u.get("input_tokens")))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    output: usage
                        .and_then(|u| {
                            u.get("completion_tokens")
                                .or_else(|| u.get("output_tokens"))
                        })
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    ..Default::default()
                };
                turns.push(TurnRecord {
                    session_key: session_key.clone(),
                    turn_id,
                    parent_turn_id,
                    model,
                    timestamp_ms: ts_ms,
                    cwd: None,
                    tokens,
                    cost_usd: 0.0,
                    is_unpriced: true,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: None,
                });
            }
        }

        turns.sort_by(|a, b| {
            a.timestamp_ms
                .cmp(&b.timestamp_ms)
                .then(a.turn_id.cmp(&b.turn_id))
        });
        let started_at_ms = if min_ts == i64::MAX { 0 } else { min_ts };
        let ended_at_ms = max_ts.max(started_at_ms);
        let duration_active_ms = ended_at_ms.saturating_sub(started_at_ms) as u64;
        let work_mode = infer_work_mode(user_prompts, turns.len());

        batch.sessions.push(SessionRecord {
            session_key,
            device_id: device_id.to_string(),
            source: "chatgpt".to_string(),
            native_id: native_id.to_string(),
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: None,
            org: None,
            project: None,
            repo: None,
            started_at_ms,
            ended_at_ms,
            duration_active_ms,
            total_cost_usd: 0.0,
            is_local_model: false,
            raw_extra_json: None,
            work_mode,
            user_prompts,
        });
        batch.turns.extend(turns);
    }

    Ok(batch)
}

/// Import a ChatGPT `conversations.json` file into SQLite.
pub fn import_chatgpt_export(
    store: &mut IndexStore,
    device_id: &str,
    path: &Path,
) -> Result<ImportSummary> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read ChatGPT export {}", path.display()))?;
    let batch = parse_chatgpt_export(device_id, &raw)?;
    persist_batch(store, device_id, &batch)
}

/// Parse a Claude.ai or Claude Desktop JSON export into structured records without copying names,
/// summaries, message text, attachments, or account data.
pub fn parse_claude_web_export(device_id: &str, raw_json: &str) -> Result<ParseBatch> {
    let root: Value =
        serde_json::from_str(raw_json).context("invalid JSON in Claude web/desktop export")?;
    let mut batch = ParseBatch::default();

    for (idx, conv) in conversation_list(&root).into_iter().enumerate() {
        let Some(obj) = conv.as_object() else {
            continue;
        };
        let fallback_id = format!("claude-web-{idx}");
        let native_id = obj
            .get("uuid")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&fallback_id);
        let session_key = make_session_key(device_id, "claude-web", native_id);
        let default_model = obj
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown");
        let conv_start = parse_epoch_ms(obj.get("created_at")).unwrap_or(0);
        let conv_end = parse_epoch_ms(obj.get("updated_at")).unwrap_or(conv_start);

        let mut min_ts = if conv_start > 0 { conv_start } else { i64::MAX };
        let mut max_ts = conv_end;
        let mut user_prompts: u64 = 0;
        let mut turns = Vec::new();

        if let Some(messages) = obj.get("chat_messages").and_then(Value::as_array) {
            for (midx, msg_val) in messages.iter().enumerate() {
                let Some(msg) = msg_val.as_object() else {
                    continue;
                };
                let sender = msg
                    .get("sender")
                    .or_else(|| msg.get("role"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let ts_ms = parse_epoch_ms(msg.get("created_at"))
                    .or_else(|| parse_epoch_ms(msg.get("updated_at")))
                    .unwrap_or(conv_start);
                if ts_ms > 0 {
                    min_ts = min_ts.min(ts_ms);
                    max_ts = max_ts.max(ts_ms);
                }
                if sender == "human" || sender == "user" {
                    user_prompts = user_prompts.saturating_add(1);
                    continue;
                }
                if sender != "assistant" {
                    continue;
                }
                let fallback_turn = format!("msg-{midx}");
                let turn_id = msg
                    .get("uuid")
                    .or_else(|| msg.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&fallback_turn)
                    .to_string();
                let model = msg
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(default_model)
                    .to_string();
                let usage = msg.get("usage");
                let tokens = TokenCounts {
                    input: usage
                        .and_then(|u| u.get("input_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    output: usage
                        .and_then(|u| u.get("output_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cache_read: usage
                        .and_then(|u| u.get("cache_read_input_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cache_write_5m: usage
                        .and_then(|u| u.get("cache_creation_input_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    ..Default::default()
                };
                turns.push(TurnRecord {
                    session_key: session_key.clone(),
                    turn_id,
                    parent_turn_id: None,
                    model,
                    timestamp_ms: ts_ms,
                    cwd: None,
                    tokens,
                    cost_usd: 0.0,
                    is_unpriced: true,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: None,
                });
            }
        }

        turns.sort_by(|a, b| {
            a.timestamp_ms
                .cmp(&b.timestamp_ms)
                .then(a.turn_id.cmp(&b.turn_id))
        });
        let started_at_ms = if min_ts == i64::MAX { 0 } else { min_ts };
        let ended_at_ms = max_ts.max(started_at_ms);
        let duration_active_ms = ended_at_ms.saturating_sub(started_at_ms) as u64;
        let work_mode = infer_work_mode(user_prompts, turns.len());

        batch.sessions.push(SessionRecord {
            session_key,
            device_id: device_id.to_string(),
            source: "claude-web".to_string(),
            native_id: native_id.to_string(),
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: None,
            org: None,
            project: None,
            repo: None,
            started_at_ms,
            ended_at_ms,
            duration_active_ms,
            total_cost_usd: 0.0,
            is_local_model: false,
            raw_extra_json: None,
            work_mode,
            user_prompts,
        });
        batch.turns.extend(turns);
    }

    Ok(batch)
}

/// Import a Claude.ai or Claude Desktop JSON export file into SQLite.
pub fn import_claude_web_export(
    store: &mut IndexStore,
    device_id: &str,
    path: &Path,
) -> Result<ImportSummary> {
    let raw = fs::read_to_string(path).with_context(|| {
        format!(
            "failed to read Claude web/desktop export {}",
            path.display()
        )
    })?;
    let batch = parse_claude_web_export(device_id, &raw)?;
    persist_batch(store, device_id, &batch)
}

fn ollama_session_id(obj: &serde_json::Map<String, Value>, model: &str, ts_ms: i64) -> String {
    if let Some(id) = obj
        .get("session_id")
        .or_else(|| obj.get("conversation_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return id.to_string();
    }
    if ts_ms > 0
        && let Some(dt) = DateTime::from_timestamp_millis(ts_ms)
    {
        return format!("{model}:{}", dt.format("%Y-%m-%d"));
    }
    format!("{model}:undated")
}

/// Parse Ollama JSONL or log exports (`/api/generate` and `/api/chat` NDJSON records) into
/// structured local-model records without copying prompts, responses, or thinking text.
pub fn parse_ollama_export(device_id: &str, raw_text: &str) -> Result<ParseBatch> {
    let mut sessions: BTreeMap<String, (SessionRecord, Vec<TurnRecord>)> = BTreeMap::new();

    for (idx, line) in raw_text.lines().enumerate() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(obj) = val.as_object() else {
            continue;
        };
        let has_ollama_metric = obj.contains_key("eval_count")
            || obj.contains_key("prompt_eval_count")
            || obj.contains_key("total_duration")
            || obj.contains_key("done")
            || obj.contains_key("session_id")
            || obj.contains_key("conversation_id");
        if !has_ollama_metric {
            continue;
        }
        // Skip intermediate streaming chunks so token totals are not double-counted.
        if obj.get("done").and_then(Value::as_bool) == Some(false) {
            continue;
        }

        let model = obj
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .to_string();
        let ts_ms = parse_epoch_ms(
            obj.get("created_at")
                .or_else(|| obj.get("timestamp"))
                .or_else(|| obj.get("ts")),
        )
        .unwrap_or(0);
        let native_id = ollama_session_id(obj, &model, ts_ms);
        let session_key = make_session_key(device_id, "ollama", &native_id);
        let duration_ms = obj
            .get("total_duration")
            .and_then(Value::as_u64)
            .map(|ns| ns / 1_000_000)
            .or_else(|| obj.get("duration_ms").and_then(Value::as_u64));
        let turn_id = obj
            .get("id")
            .or_else(|| obj.get("request_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("ollama-{idx}"));
        let tokens = TokenCounts {
            input: obj
                .get("prompt_eval_count")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            output: obj.get("eval_count").and_then(Value::as_u64).unwrap_or(0),
            ..Default::default()
        };

        let entry = sessions.entry(native_id.clone()).or_insert_with(|| {
            (
                SessionRecord {
                    session_key: session_key.clone(),
                    device_id: device_id.to_string(),
                    source: "ollama".to_string(),
                    native_id: native_id.clone(),
                    parent_session_key: None,
                    title_redacted: None,
                    cwd_primary: None,
                    org: None,
                    project: None,
                    repo: None,
                    started_at_ms: ts_ms,
                    ended_at_ms: ts_ms,
                    duration_active_ms: 0,
                    total_cost_usd: 0.0,
                    is_local_model: true,
                    raw_extra_json: None,
                    work_mode: None,
                    user_prompts: 0,
                },
                Vec::new(),
            )
        });
        if ts_ms > 0 {
            entry.0.started_at_ms = if entry.0.started_at_ms <= 0 {
                ts_ms
            } else {
                entry.0.started_at_ms.min(ts_ms)
            };
            entry.0.ended_at_ms = entry.0.ended_at_ms.max(ts_ms);
        }
        entry.0.duration_active_ms = entry
            .0
            .duration_active_ms
            .saturating_add(duration_ms.unwrap_or(0));
        entry.0.user_prompts = entry.0.user_prompts.saturating_add(1);
        entry.1.push(TurnRecord {
            session_key,
            turn_id,
            parent_turn_id: None,
            model,
            timestamp_ms: ts_ms,
            cwd: None,
            tokens,
            cost_usd: 0.0,
            is_unpriced: false,
            duration_ms,
            is_sidechain: false,
            request_key: None,
        });
    }

    let mut batch = ParseBatch::default();
    for (_native_id, (mut session, mut turns)) in sessions {
        turns.sort_by(|a, b| {
            a.timestamp_ms
                .cmp(&b.timestamp_ms)
                .then(a.turn_id.cmp(&b.turn_id))
        });
        session.work_mode = infer_work_mode(session.user_prompts, turns.len());
        batch.sessions.push(session);
        batch.turns.extend(turns);
    }
    Ok(batch)
}

/// Import an Ollama JSONL or log export file into SQLite.
pub fn import_ollama_export(
    store: &mut IndexStore,
    device_id: &str,
    path: &Path,
) -> Result<ImportSummary> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read Ollama export {}", path.display()))?;
    let batch = parse_ollama_export(device_id, &raw)?;
    persist_batch(store, device_id, &batch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chatgpt_export_parses_turns_and_strips_pii() {
        let sentinel = "PRIVATE_CHATGPT_BODY_12345";
        let raw = format!(
            r#"[
              {{
                "id": "conv-1",
                "title": "{sentinel}",
                "create_time": 1735689600.0,
                "update_time": 1735689660.5,
                "default_model_slug": "gpt-4o",
                "mapping": {{
                  "n1": {{
                    "id": "n1",
                    "parent": null,
                    "message": {{
                      "id": "m1",
                      "author": {{ "role": "user", "name": "{sentinel}" }},
                      "create_time": 1735689601.0,
                      "content": {{ "parts": ["{sentinel}"] }}
                    }}
                  }},
                  "n2": {{
                    "id": "n2",
                    "parent": "n1",
                    "message": {{
                      "id": "m2",
                      "author": {{ "role": "assistant" }},
                      "create_time": 1735689610.0,
                      "content": {{ "parts": ["{sentinel}"] }},
                      "metadata": {{ "model_slug": "gpt-4o-mini" }}
                    }}
                  }},
                  "n3": {{ "id": "n3", "message": null }}
                }}
              }},
              {{ "id": "conv-empty" }}
            ]"#
        );

        let batch = parse_chatgpt_export("dev-a", &raw).unwrap();
        assert_eq!(batch.sessions.len(), 2);
        let s1 = batch
            .sessions
            .iter()
            .find(|s| s.native_id == "conv-1")
            .unwrap();
        assert_eq!(s1.source, "chatgpt");
        assert_eq!(s1.user_prompts, 1);
        assert_eq!(s1.work_mode.as_deref(), Some("interactive"));
        assert_eq!(s1.duration_active_ms, 60_500);
        assert!(s1.title_redacted.is_none());
        assert!(s1.raw_extra_json.is_none());

        assert_eq!(batch.turns.len(), 1);
        assert_eq!(batch.turns[0].model, "gpt-4o-mini");
        assert_eq!(batch.turns[0].turn_id, "m2");
        assert_eq!(batch.turns[0].parent_turn_id.as_deref(), Some("n1"));

        let s2 = batch
            .sessions
            .iter()
            .find(|s| s.native_id == "conv-empty")
            .unwrap();
        assert_eq!(s2.work_mode, None);
        assert_eq!(s2.user_prompts, 0);

        let serialized = serde_json::to_string(&batch.sessions).unwrap()
            + &serde_json::to_string(&batch.turns).unwrap();
        assert!(!serialized.contains(sentinel));
    }

    #[test]
    fn claude_web_export_parses_messages_and_handles_missing_fields() {
        let sentinel = "PRIVATE_CLAUDE_WEB_67890";
        let raw = format!(
            r#"[
              {{
                "uuid": "cw-1",
                "name": "{sentinel}",
                "summary": "{sentinel}",
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:05:00Z",
                "model": "claude-sonnet-4",
                "chat_messages": [
                  {{
                    "uuid": "u1",
                    "sender": "human",
                    "text": "{sentinel}",
                    "created_at": "2026-01-01T00:00:10Z"
                  }},
                  {{
                    "uuid": "a1",
                    "sender": "assistant",
                    "text": "{sentinel}",
                    "created_at": "2026-01-01T00:00:20Z",
                    "usage": {{ "input_tokens": 120, "output_tokens": 45 }}
                  }},
                  {{ "sender": "system" }}
                ]
              }},
              {{ "created_at": "not-a-date" }}
            ]"#
        );

        let batch = parse_claude_web_export("dev-a", &raw).unwrap();
        assert_eq!(batch.sessions.len(), 2);
        let s1 = &batch.sessions[0];
        assert_eq!(s1.source, "claude-web");
        assert_eq!(s1.user_prompts, 1);
        assert_eq!(s1.work_mode.as_deref(), Some("interactive"));
        assert!(s1.title_redacted.is_none());

        assert_eq!(batch.turns.len(), 1);
        assert_eq!(batch.turns[0].model, "claude-sonnet-4");
        assert_eq!(batch.turns[0].tokens.input, 120);
        assert_eq!(batch.turns[0].tokens.output, 45);

        let s2 = &batch.sessions[1];
        assert_eq!(s2.started_at_ms, 0);
        assert_eq!(s2.work_mode, None);

        let serialized = serde_json::to_string(&batch.sessions).unwrap()
            + &serde_json::to_string(&batch.turns).unwrap();
        assert!(!serialized.contains(sentinel));
    }

    #[test]
    fn ollama_export_skips_streaming_chunks_and_strips_content() {
        let sentinel = "PRIVATE_OLLAMA_PROMPT_24680";
        let raw = format!(
            concat!(
                "INFO starting ollama server\n",
                "{{\"model\":\"llama3.2\",\"done\":false,\"response\":\"{sentinel}\"}}\n",
                "{{\"model\":\"llama3.2\",\"created_at\":\"2026-01-02T12:00:00Z\",\"done\":true,\"prompt_eval_count\":80,\"eval_count\":32,\"total_duration\":250000000,\"prompt\":\"{sentinel}\",\"response\":\"{sentinel}\"}}\n",
                "{{\"model\":\"llama3.2\",\"created_at\":\"2026-01-02T12:01:00Z\",\"session_id\":\"sess-9\",\"done\":true,\"prompt_eval_count\":10,\"eval_count\":20,\"duration_ms\":120,\"message\":{{\"role\":\"assistant\",\"content\":\"{sentinel}\"}}}}\n",
                "not json at all\n",
                "{{\"unrelated\":\"object\"}}\n"
            ),
            sentinel = sentinel
        );

        let batch = parse_ollama_export("dev-a", &raw).unwrap();
        assert_eq!(batch.sessions.len(), 2);
        assert_eq!(batch.turns.len(), 2);

        let s_day = batch
            .sessions
            .iter()
            .find(|s| s.native_id == "llama3.2:2026-01-02")
            .unwrap();
        assert!(s_day.is_local_model);
        assert_eq!(s_day.source, "ollama");
        assert_eq!(s_day.duration_active_ms, 250);
        assert_eq!(s_day.work_mode.as_deref(), Some("interactive"));
        assert_eq!(s_day.user_prompts, 1);

        let s_explicit = batch
            .sessions
            .iter()
            .find(|s| s.native_id == "sess-9")
            .unwrap();
        assert_eq!(s_explicit.duration_active_ms, 120);

        let t_day = batch
            .turns
            .iter()
            .find(|t| t.session_key == s_day.session_key)
            .unwrap();
        assert_eq!(t_day.tokens.input, 80);
        assert_eq!(t_day.tokens.output, 32);
        assert_eq!(t_day.duration_ms, Some(250));
        assert!(!t_day.is_unpriced);
        assert_eq!(t_day.cost_usd, 0.0);

        let serialized = serde_json::to_string(&batch.sessions).unwrap()
            + &serde_json::to_string(&batch.turns).unwrap();
        assert!(!serialized.contains(sentinel));
    }
}
