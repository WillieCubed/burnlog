//! Codex CLI/app JSONL(.zst) + state_5.sqlite adapter.

use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::Result;
use burnlog_core::{
    DiscoveryRoots, FileCursor, ParseBatch, SessionRecord, TokenCounts, ToolCallRecord, TurnRecord,
    make_session_key, normalize_home_tilde, open_readonly_sqlite,
};
use burnlog_pricing::PricingResolver;
use regex::Regex;
use walkdir::WalkDir;

use crate::classify::{
    active_duration_ms, classify_codex_tool, estimate_injected_tokens, measure_payload_bytes,
    normalize_model, parse_timestamp_ms,
};
use crate::{
    AdapterContext, SourceAdapter, SourceTarget, check_file_cursor, load_titles,
    open_buffered_reader,
};

pub const PARSER_VERSION: u32 = 5;

// A forked session's log opens with its parent's history, written out in one burst.
// The gap before the fork's own first record is the only marker every Codex version
// leaves: `subagent_history_start_ordinal` is wrong in logs rewritten by an upgrade.
const COPIED_HISTORY_MAX_GAP_MS: i64 = 2_000;

static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
        .expect("valid UUID_RE")
});

pub struct CodexAdapter;

impl SourceAdapter for CodexAdapter {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn discover(&self, roots: &DiscoveryRoots) -> Result<Vec<SourceTarget>> {
        if !roots.codex_home.is_dir() {
            return Ok(Vec::new());
        }
        // Build thread parent map and cwd hints from state_5.sqlite when available.
        let mut parent_by_id: HashMap<String, String> = HashMap::new();
        let state_db = roots.codex_home.join("state_5.sqlite");
        if state_db.is_file()
            && let Ok(conn) = open_readonly_sqlite(&state_db)
            && let Ok(mut stmt) =
                conn.prepare("SELECT parent_thread_id, child_thread_id FROM thread_spawn_edges")
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (parent, child) in rows.flatten() {
                parent_by_id.insert(child.to_ascii_lowercase(), parent);
            }
        }

        // Prefer uncompressed .jsonl when both .jsonl and .jsonl.zst exist for the same UUID.
        let mut by_uuid: HashMap<String, PathBuf> = HashMap::new();
        let mut extras: Vec<PathBuf> = Vec::new();
        for sub in ["sessions", "archived_sessions"] {
            let root = roots.codex_home.join(sub);
            if !root.is_dir() {
                continue;
            }
            for entry in WalkDir::new(root)
                .follow_links(true)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path();
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !name.ends_with(".jsonl") && !name.ends_with(".jsonl.zst") {
                    continue;
                }
                if let Some(m) = UUID_RE.find_iter(name).last() {
                    let uid = m.as_str().to_ascii_lowercase();
                    let replace = match by_uuid.get(&uid) {
                        None => true,
                        Some(prev) => {
                            prev.to_string_lossy().ends_with(".zst") && !name.ends_with(".zst")
                        }
                    };
                    if replace {
                        by_uuid.insert(uid, path.to_path_buf());
                    }
                } else {
                    extras.push(path.to_path_buf());
                }
            }
        }

        let mut targets = Vec::with_capacity(by_uuid.len() + extras.len());
        for (uid, path) in by_uuid {
            let hint = parent_by_id.get(&uid).cloned();
            targets.push(SourceTarget {
                path,
                extra_hint: hint,
            });
        }
        for path in extras {
            targets.push(SourceTarget {
                path,
                extra_hint: None,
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

        let is_zst = target.path.to_string_lossy().ends_with(".zst");
        // Reparse Codex logs from byte 0 on change because `total_token_usage` deltas
        // and `turn_context` model/cwd state depend on preceding lines.
        let mut reader = open_buffered_reader(&target.path, 0)?;
        let mut line = String::new();
        let mut native_id = native_id_from_filename(&target.path);
        let mut active_model = "unknown".to_string();
        let mut active_cwd: Option<String> = None;
        let mut cwd_primary: Option<String> = None;
        let mut git_url: Option<String> = None;
        let mut prev_total: Option<[u64; 5]> = None;
        let mut seen_response_ids: HashSet<String> = HashSet::new();
        let mut pending_tools: HashMap<String, (i64, usize)> = HashMap::new();
        let mut all_tools: Vec<ToolCallRecord> = Vec::new();
        // Track each tool call's candidate turn index in both turn streams so we only
        // assign `turn_id` after final turn selection and avoid orphaned `tool_calls`.
        let mut tool_bindings: Vec<(Option<usize>, Option<usize>)> = Vec::new();
        let mut unassigned_token_tools: Vec<usize> = Vec::new();
        let mut unassigned_usage_tools: Vec<usize> = Vec::new();
        let mut token_count_turns: Vec<TurnRecord> = Vec::new();
        let mut usage_record_turns: Vec<TurnRecord> = Vec::new();
        let mut timestamps: Vec<i64> = Vec::new();
        let mut turn_seq = 0u64;
        let mut event_user_prompts = 0u64;
        let mut response_user_prompts = 0u64;
        let mut bytes_read = 0u64;
        let mut session_key = make_session_key(&ctx.device_id, "codex", &native_id);
        let mut seen_session_meta = false;
        let mut copied_history_ts: Option<i64> = None;

        loop {
            line.clear();
            let n = reader.read_line(&mut line)?;
            if n == 0 {
                break;
            }
            if !line.ends_with('\n') && !is_zst {
                break;
            }
            bytes_read += n as u64;
            if line.trim().is_empty() {
                continue;
            }
            // Fast byte prefilter to skip bulky non-metric lines without JSON DOM allocation.
            let is_metric = line.contains("\"token_count\"")
                || line.contains("\"token_usage_record\"")
                || line.contains("\"turn_context\"")
                || line.contains("\"session_meta\"");
            let is_tool = line.contains("\"function_call")
                || line.contains("\"custom_tool_call")
                || line.contains("\"local_shell_call\"");
            let is_user = line.contains("\"user_message\"")
                || line.contains("\"role\":\"user\"")
                || line.contains("\"role\": \"user\"");
            if !is_metric && !is_tool && !is_user {
                continue;
            }
            // Avoid allocating multi-MB JSON DOM trees solely to measure giant tool outputs
            // or embedded base64 screenshots.
            if !is_metric && line.len() > 64 * 1024 && line.contains("_output\"") {
                let raw_len = line.len() as u64;
                let is_img = line.contains("data:image/") || line.contains("\"input_image\"");
                if let Some(pos) = line.find("\"call_id\":\"") {
                    let rest = &line[pos + 11..];
                    if let Some(end) = rest.find('"') {
                        let cid = &rest[..end];
                        if let Some((_t0, idx)) = pending_tools.remove(cid)
                            && let Some(tc) = all_tools.get_mut(idx)
                        {
                            if is_img {
                                tc.image_bytes = tc.image_bytes.saturating_add(raw_len);
                            } else {
                                tc.output_bytes = tc.output_bytes.saturating_add(raw_len);
                            }
                            tc.est_injected_tokens =
                                estimate_injected_tokens(tc.output_bytes, tc.image_bytes);
                        }
                    }
                }
                continue;
            }
            let Ok(obj) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let ts = parse_timestamp_ms(obj.get("timestamp"));
            if let Some(prev_ts) = copied_history_ts {
                copied_history_ts = (ts - prev_ts <= COPIED_HISTORY_MAX_GAP_MS).then_some(ts);
            }
            let is_copied = copied_history_ts.is_some();
            if ts > 0 {
                timestamps.push(ts);
            }
            let ev_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let payload = obj.get("payload").unwrap_or(&serde_json::Value::Null);

            match ev_type {
                // Later `session_meta` lines describe the parent that a fork copied. Taking
                // their ID files the fork under its parent, where the two overwrite each other.
                "session_meta" if seen_session_meta => {}
                "session_meta" => {
                    seen_session_meta = true;
                    if payload
                        .get("forked_from_id")
                        .and_then(|v| v.as_str())
                        .is_some_and(|id| !id.is_empty())
                    {
                        copied_history_ts = Some(ts);
                    }
                    if let Some(id) = payload.get("id").and_then(|v| v.as_str())
                        && !id.is_empty()
                    {
                        native_id = id.to_string();
                        session_key = make_session_key(&ctx.device_id, "codex", &native_id);
                    }
                    if let Some(m) = payload.get("model").and_then(|v| v.as_str()) {
                        let nm = normalize_model(Some(m));
                        if nm != "unknown" {
                            active_model = nm;
                        }
                    }
                    if let Some(c) = payload.get("cwd").and_then(|v| v.as_str()) {
                        let norm = normalize_home_tilde(c, Some(&ctx.local_home));
                        if cwd_primary.is_none() {
                            cwd_primary = Some(norm.clone());
                        }
                        active_cwd = Some(norm);
                    }
                    if let Some(u) = payload
                        .get("git")
                        .and_then(|g| g.get("repository_url"))
                        .and_then(|v| v.as_str())
                    {
                        git_url = Some(u.to_string());
                    }
                }
                "turn_context" => {
                    if let Some(m) = payload.get("model").and_then(|v| v.as_str()) {
                        let nm = normalize_model(Some(m));
                        if nm != "unknown" {
                            active_model = nm;
                        }
                    }
                    if let Some(c) = payload.get("cwd").and_then(|v| v.as_str()) {
                        let norm = normalize_home_tilde(c, Some(&ctx.local_home));
                        if cwd_primary.is_none() {
                            cwd_primary = Some(norm.clone());
                        }
                        active_cwd = Some(norm);
                    }
                }
                "response_item" if is_copied => {}
                "response_item" => {
                    let pt = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match pt {
                        "message"
                            if payload.get("role").and_then(|v| v.as_str()) == Some("user") =>
                        {
                            response_user_prompts += 1;
                        }
                        "function_call" | "custom_tool_call" | "local_shell_call" => {
                            let name = payload.get("name").and_then(|v| v.as_str()).unwrap_or(pt);
                            let raw_arg = payload
                                .get("arguments")
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                                .or_else(|| {
                                    payload
                                        .get("input")
                                        .and_then(|v| v.as_str())
                                        .map(str::to_string)
                                })
                                .or_else(|| {
                                    payload
                                        .get("action")
                                        .map(|v| serde_json::to_string(v).unwrap_or_default())
                                })
                                .unwrap_or_default();
                            let cls = classify_codex_tool(name, &raw_arg);
                            let call_id = payload
                                .get("call_id")
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("c-{}-{}", turn_seq, all_tools.len()));
                            let idx = all_tools.len();
                            pending_tools.insert(call_id.clone(), (ts, idx));
                            all_tools.push(ToolCallRecord {
                                session_key: session_key.clone(),
                                turn_id: format!("pending:{turn_seq}"),
                                call_id,
                                tool_name: name.to_string(),
                                category: cls.category.to_string(),
                                timestamp_ms: ts,
                                duration_ms: None,
                                input_bytes: raw_arg.len() as u64,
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
                            tool_bindings.push((None, None));
                            unassigned_token_tools.push(idx);
                            unassigned_usage_tools.push(idx);
                        }
                        "function_call_output" | "custom_tool_call_output" => {
                            if let Some(cid) = payload.get("call_id").and_then(|v| v.as_str())
                                && let Some((t0, idx)) = pending_tools.remove(cid)
                            {
                                let (out_b, img_b) = payload
                                    .get("output")
                                    .map(measure_payload_bytes)
                                    .unwrap_or((0, 0));
                                if let Some(tc) = all_tools.get_mut(idx) {
                                    tc.output_bytes = tc.output_bytes.saturating_add(out_b);
                                    tc.image_bytes = tc.image_bytes.saturating_add(img_b);
                                    tc.est_injected_tokens =
                                        estimate_injected_tokens(tc.output_bytes, tc.image_bytes);
                                    if ts > 0 && t0 > 0 && ts >= t0 && (ts - t0) <= 1_800_000 {
                                        tc.duration_ms = Some((ts - t0) as u64);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                "event_msg" => {
                    let et = payload.get("type").and_then(|v| v.as_str());
                    if et == Some("user_message") {
                        if !is_copied {
                            event_user_prompts += 1;
                        }
                    } else if et == Some("token_count") {
                        let info = payload.get("info").unwrap_or(&serde_json::Value::Null);
                        if let Some(m) = info.get("model").and_then(|v| v.as_str()) {
                            let nm = normalize_model(Some(m));
                            if nm != "unknown" {
                                active_model = nm;
                            }
                        }
                        let last = info.get("last_token_usage").filter(|v| !v.is_null());
                        let tot = info.get("total_token_usage").filter(|v| !v.is_null());
                        // Codex repeats `last_token_usage` on heartbeat/rate-limit events where
                        // `total_token_usage` has not advanced; skip those duplicates.
                        let delta_arr = if let Some(t) = tot {
                            let cur = read_codex_arr(t);
                            if prev_total.is_some_and(|prev| prev == cur) {
                                None
                            } else {
                                let prev = prev_total;
                                prev_total = Some(cur);
                                if let Some(l) = last {
                                    Some(read_codex_arr(l))
                                } else if let Some(prev) = prev {
                                    Some([
                                        cur[0].saturating_sub(prev[0]),
                                        cur[1].saturating_sub(prev[1]),
                                        cur[2].saturating_sub(prev[2]),
                                        cur[3].saturating_sub(prev[3]),
                                        cur[4].saturating_sub(prev[4]),
                                    ])
                                } else {
                                    Some(cur)
                                }
                            }
                        } else {
                            last.map(read_codex_arr)
                        };
                        if let Some(d) = delta_arr.filter(|_| !is_copied) {
                            let tokens = codex_arr_to_tokens(d);
                            if tokens.total() > 0 {
                                turn_seq += 1;
                                let tid = format!("t-{turn_seq}");
                                let t_idx = token_count_turns.len();
                                for idx in unassigned_token_tools.drain(..) {
                                    tool_bindings[idx].0 = Some(t_idx);
                                }
                                let (cost, unpriced) =
                                    match pricing.cost(&active_model, &tokens, None) {
                                        Some(c) => (c, false),
                                        None => (0.0, true),
                                    };
                                token_count_turns.push(TurnRecord {
                                    session_key: session_key.clone(),
                                    turn_id: tid,
                                    parent_turn_id: None,
                                    model: active_model.clone(),
                                    timestamp_ms: ts,
                                    cwd: active_cwd.clone(),
                                    tokens,
                                    cost_usd: cost,
                                    is_unpriced: unpriced,
                                    duration_ms: None,
                                    is_sidechain: false,
                                    request_key: None,
                                });
                            }
                        }
                    }
                }
                "token_usage_record" if is_copied => {}
                "token_usage_record" => {
                    if let Some(rid) = payload.get("response_id").and_then(|v| v.as_str()) {
                        if seen_response_ids.contains(rid) {
                            continue;
                        }
                        seen_response_ids.insert(rid.to_string());
                    }
                    let rec_model = payload
                        .get("model")
                        .and_then(|v| v.as_str())
                        .map(|m| normalize_model(Some(m)))
                        .filter(|m| m != "unknown")
                        .unwrap_or_else(|| active_model.clone());
                    let u = payload.get("usage").unwrap_or(&serde_json::Value::Null);
                    let tokens = codex_arr_to_tokens(read_codex_arr(u));
                    if tokens.total() > 0 || !unassigned_usage_tools.is_empty() {
                        turn_seq += 1;
                        let tid = format!("u-{turn_seq}");
                        let u_idx = usage_record_turns.len();
                        for idx in unassigned_usage_tools.drain(..) {
                            tool_bindings[idx].1 = Some(u_idx);
                        }
                        let (cost, unpriced) = match pricing.cost(&rec_model, &tokens, None) {
                            Some(c) => (c, false),
                            None => (0.0, true),
                        };
                        usage_record_turns.push(TurnRecord {
                            session_key: session_key.clone(),
                            turn_id: tid,
                            parent_turn_id: None,
                            model: rec_model,
                            timestamp_ms: ts,
                            cwd: active_cwd.clone(),
                            tokens,
                            cost_usd: cost,
                            is_unpriced: unpriced,
                            duration_ms: None,
                            is_sidechain: false,
                            request_key: payload
                                .get("response_id")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                        });
                    }
                }
                _ => {}
            }
        }

        // Codex emits BOTH `event_msg.token_count` and `token_usage_record` for the same API
        // calls. Prefer `token_count` when present (matches cumulative totals with zero gaps)
        // and fall back to `token_usage_record` only for sessions without `token_count`.
        let use_token_count = !token_count_turns.is_empty();
        let mut turns = if use_token_count {
            token_count_turns
        } else {
            usage_record_turns
        };

        // Codex can continue a session in a second log, which numbers its turns from 1 again.
        let log_id = native_id_from_filename(&target.path);
        if log_id != native_id {
            for t in &mut turns {
                t.turn_id = format!("{log_id}:{}", t.turn_id);
            }
        }

        // Remap every tool call to the surviving turn's effective ID (request_key when present,
        // matching `IndexStore::apply_batch_in_tx`), attaching trailing calls to the last turn.
        let last_eff_turn_id = turns.last().map(effective_turn_id);
        for (i, tc) in all_tools.iter_mut().enumerate() {
            let bound = if use_token_count {
                tool_bindings[i].0
            } else {
                tool_bindings[i].1
            };
            if let Some(ti) = bound.filter(|&ti| ti < turns.len()) {
                tc.turn_id = effective_turn_id(&turns[ti]).to_string();
            } else if let Some(last_tid) = last_eff_turn_id {
                tc.turn_id = last_tid.to_string();
            } else {
                tc.turn_id = format!("t-tail-{}", turn_seq + 1);
            }
        }

        let user_prompts = if event_user_prompts > 0 {
            event_user_prompts
        } else {
            response_user_prompts
        };

        let total_cost: f64 = turns.iter().map(|t| t.cost_usd).sum();
        let started_at_ms = turns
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
        let ended_at_ms = turns
            .iter()
            .map(|t| t.timestamp_ms)
            .max()
            .unwrap_or_else(|| timestamps.iter().copied().max().unwrap_or(0));
        let dur_ms = active_duration_ms(&mut timestamps, 900_000);
        let parent_session_key = target
            .extra_hint
            .as_deref()
            .map(|pid| make_session_key(&ctx.device_id, "codex", pid));
        let raw_extra_json = git_url
            .as_deref()
            .map(|u| serde_json::json!({ "git_url": u }).to_string());

        let sessions = if !turns.is_empty() || !all_tools.is_empty() {
            vec![SessionRecord {
                session_key: session_key.clone(),
                device_id: ctx.device_id.clone(),
                source: "codex".to_string(),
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
                user_prompts,
            }]
        } else {
            Vec::new()
        };

        let replace_sessions = if cursor.is_some() {
            vec![session_key]
        } else {
            Vec::new()
        };

        Ok(Some(ParseBatch {
            cursor: Some(FileCursor {
                source: self.id().to_string(),
                path: target.path.to_string_lossy().to_string(),
                size_bytes: state.size_bytes,
                mtime_ns: state.mtime_ns,
                byte_offset: if is_zst { state.size_bytes } else { bytes_read },
                parser_version: PARSER_VERSION,
                blake3_head: state.blake3_head,
            }),
            sessions,
            turns,
            tool_calls: all_tools,
            replace_sessions,
        }))
    }

    fn session_group(&self, target: &SourceTarget) -> Option<String> {
        // A continued session's log is named `rollout-<time>-<session ID>_<log ID>`.
        let name = target.path.file_name()?.to_str()?;
        UUID_RE.find(name).map(|m| m.as_str().to_ascii_lowercase())
    }

    fn session_titles(&self, roots: &DiscoveryRoots) -> HashMap<String, String> {
        // `threads.title` holds the first message verbatim. Only `threads.name` is a title.
        load_titles(
            &roots.codex_home.join("state_5.sqlite"),
            "SELECT id, name FROM threads WHERE name IS NOT NULL",
        )
    }
}

fn effective_turn_id(t: &TurnRecord) -> &str {
    match t.request_key.as_deref() {
        Some(rk) if !rk.is_empty() => rk,
        _ => t.turn_id.as_str(),
    }
}

fn read_codex_arr(v: &serde_json::Value) -> [u64; 5] {
    [
        v.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
        v.get("cached_input_tokens")
            .and_then(|x| x.as_u64())
            .unwrap_or(0),
        v.get("cache_write_input_tokens")
            .and_then(|x| x.as_u64())
            .unwrap_or(0),
        v.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
        v.get("reasoning_output_tokens")
            .and_then(|x| x.as_u64())
            .unwrap_or(0),
    ]
}

fn codex_arr_to_tokens(a: [u64; 5]) -> TokenCounts {
    let [raw_inp, cr, cw, out, reason] = a;
    let inp = if raw_inp >= cr {
        raw_inp.saturating_sub(cr).saturating_sub(cw)
    } else {
        raw_inp
    };
    TokenCounts {
        input: inp,
        // `output_tokens` already includes the reasoning tokens.
        output: out.saturating_sub(reason),
        cache_read: cr,
        cache_write_5m: cw,
        cache_write_1h: 0,
        reasoning: reason,
    }
}

fn native_id_from_filename(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown");
    if let Some(m) = UUID_RE.find_iter(name).last() {
        m.as_str().to_ascii_lowercase()
    } else {
        name.strip_suffix(".jsonl.zst")
            .or_else(|| name.strip_suffix(".jsonl"))
            .unwrap_or(name)
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_pricing::ModelPrice;
    use std::collections::BTreeMap;

    #[test]
    fn parses_codex_deltas_and_subtracts_cached_input() {
        let dir = tempfile::tempdir().unwrap();
        let fp = dir
            .path()
            .join("rollout-2026-01-01T00-00-00-11111111-2222-3333-4444-555555555555.jsonl");
        std::fs::write(
            &fp,
            concat!(
                "{\"type\":\"session_meta\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"payload\":{\"id\":\"11111111-2222-3333-4444-555555555555\",\"cwd\":\"/workspace/org-a/repo-a\",\"model\":\"model-a\"}}\n",
                "{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T00:00:05Z\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":100,\"reasoning_output_tokens\":20}}}}\n",
                "{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T00:00:10Z\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1500,\"cached_input_tokens\":900,\"output_tokens\":150,\"reasoning_output_tokens\":30}}}}\n"
            ),
        )
        .unwrap();
        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(2.0),
                output_per_m: Some(10.0),
                cache_read_per_m: Some(0.2),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let batch = CodexAdapter
            .parse_incremental(
                &SourceTarget {
                    path: fp,
                    extra_hint: None,
                },
                None,
                &pricing,
                &ctx,
            )
            .unwrap()
            .unwrap();
        assert_eq!(batch.turns.len(), 2);
        assert_eq!(batch.turns[0].tokens.input, 400);
        assert_eq!(batch.turns[0].tokens.cache_read, 600);
        assert_eq!(batch.turns[1].tokens.input, 200);
        assert_eq!(batch.turns[1].tokens.cache_read, 300);
        assert_eq!(batch.turns[1].tokens.output, 40);
        assert_eq!(batch.turns[1].tokens.reasoning, 10);
        assert!((batch.turns[1].cost_usd - 0.00096).abs() < 1e-12);
    }

    #[test]
    fn fork_keeps_its_own_id_and_skips_history_copied_from_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        let fp = dir
            .path()
            .join("rollout-fork-11111111-2222-3333-4444-888888888888.jsonl");
        std::fs::write(
            &fp,
            concat!(
                "{\"type\":\"session_meta\",\"timestamp\":\"2026-01-01T01:00:00.000Z\",\"payload\":{\"id\":\"11111111-2222-3333-4444-888888888888\",\"forked_from_id\":\"11111111-2222-3333-4444-999999999999\",\"cwd\":\"/workspace/org-a/repo-a\",\"model\":\"model-a\"}}\n",
                "{\"type\":\"session_meta\",\"timestamp\":\"2026-01-01T01:00:00.010Z\",\"payload\":{\"id\":\"11111111-2222-3333-4444-999999999999\",\"cwd\":\"/workspace/org-a/repo-b\"}}\n",
                "{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T01:00:00.020Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"do work\"}}\n",
                "{\"type\":\"response_item\",\"timestamp\":\"2026-01-01T01:00:00.020Z\",\"payload\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"shell\",\"arguments\":\"{}\"}}\n",
                "{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T01:00:00.030Z\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":0,\"output_tokens\":100}}}}\n",
                "{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T01:00:08.000Z\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1300,\"cached_input_tokens\":0,\"output_tokens\":120}}}}\n",
                "{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T01:00:08.500Z\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1400,\"cached_input_tokens\":0,\"output_tokens\":130}}}}\n"
            ),
        )
        .unwrap();
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let batch = CodexAdapter
            .parse_incremental(
                &SourceTarget {
                    path: fp,
                    extra_hint: None,
                },
                None,
                &PricingResolver::from_models(BTreeMap::new()),
                &ctx,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            batch.sessions[0].native_id,
            "11111111-2222-3333-4444-888888888888"
        );
        assert_eq!(batch.sessions[0].user_prompts, 0);
        assert!(batch.tool_calls.is_empty());
        let input: Vec<u64> = batch.turns.iter().map(|t| t.tokens.input).collect();
        assert_eq!(input, [300, 100]);
    }

    #[test]
    fn session_split_across_two_logs_keeps_both_when_one_changes() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let id = "11111111-2222-3333-4444-555555555555";
        let log = |hour: u32, input: &[u64]| {
            let mut out = format!(
                "{{\"type\":\"session_meta\",\"timestamp\":\"2026-01-01T{hour:02}:00:00Z\",\"payload\":{{\"id\":\"{id}\"}}}}\n"
            );
            for (i, n) in input.iter().enumerate() {
                out += &format!(
                    "{{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T{hour:02}:00:{:02}Z\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"input_tokens\":{n}}}}}}}}}\n",
                    (i + 1) * 5
                );
            }
            out
        };
        let first = sessions.join(format!("rollout-a-{id}.jsonl"));
        let second = sessions.join(format!(
            "rollout-b-{id}_66666666-7777-8888-9999-000000000000.jsonl"
        ));
        std::fs::write(&first, log(1, &[100])).unwrap();
        std::fs::write(&second, log(2, &[1000])).unwrap();

        let roots = DiscoveryRoots {
            codex_home: dir.path().to_path_buf(),
            ..DiscoveryRoots::under(dir.path())
        };
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let pricing = PricingResolver::from_models(BTreeMap::new());
        let mut store = burnlog_core::IndexStore::open_in_memory().unwrap();
        let mut refreshed_input = || {
            crate::run_indexer_with_adapters(
                &mut store,
                &roots,
                &pricing,
                &ctx,
                &[Box::new(CodexAdapter) as Box<dyn SourceAdapter>],
                None,
            )
            .unwrap();
            store
                .conn()
                .query_row("SELECT SUM(input_tokens) FROM turns", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        assert_eq!(refreshed_input(), 1100);
        std::fs::write(&second, log(2, &[1000, 1500])).unwrap();
        assert_eq!(refreshed_input(), 1600);
        std::fs::write(&first, log(1, &[100, 300])).unwrap();
        assert_eq!(refreshed_input(), 1800);
    }

    #[test]
    fn prefers_token_count_over_duplicate_token_usage_record() {
        let dir = tempfile::tempdir().unwrap();
        let fp = dir
            .path()
            .join("rollout-dup-11111111-2222-3333-4444-666666666666.jsonl");
        std::fs::write(
            &fp,
            concat!(
                "{\"type\":\"session_meta\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"payload\":{\"id\":\"11111111-2222-3333-4444-666666666666\",\"cwd\":\"/workspace/org-a/repo-a\",\"model\":\"model-a\"}}\n",
                "{\"type\":\"token_usage_record\",\"timestamp\":\"2026-01-01T00:00:05Z\",\"payload\":{\"response_id\":\"r1\",\"model\":\"model-a\",\"usage\":{\"input_tokens\":1000,\"cached_input_tokens\":500,\"output_tokens\":100}}}\n",
                "{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T00:00:05Z\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":500,\"output_tokens\":100}}}}\n"
            ),
        )
        .unwrap();
        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(2.0),
                output_per_m: Some(10.0),
                cache_read_per_m: Some(0.2),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let batch = CodexAdapter
            .parse_incremental(
                &SourceTarget {
                    path: fp,
                    extra_hint: None,
                },
                None,
                &pricing,
                &ctx,
            )
            .unwrap()
            .unwrap();
        assert_eq!(batch.turns.len(), 1);
    }

    #[test]
    fn binds_tool_calls_to_surviving_turn_and_guards_stale_last_token_usage() {
        let dir = tempfile::tempdir().unwrap();
        let fp = dir
            .path()
            .join("rollout-tools-11111111-2222-3333-4444-777777777777.jsonl");
        std::fs::write(
            &fp,
            concat!(
                "{\"type\":\"session_meta\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"payload\":{\"id\":\"11111111-2222-3333-4444-777777777777\",\"cwd\":\"/workspace/org-a/repo-a\",\"model\":\"model-a\"}}\n",
                "{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T00:00:01Z\",\"payload\":{\"type\":\"user_message\",\"message\":\"do work\"}}\n",
                "{\"type\":\"response_item\",\"timestamp\":\"2026-01-01T00:00:01Z\",\"payload\":{\"type\":\"message\",\"role\":\"user\"}}\n",
                "{\"type\":\"response_item\",\"timestamp\":\"2026-01-01T00:00:02Z\",\"payload\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"shell\",\"arguments\":\"{\\\"cmd\\\":\\\"cargo test\\\"}\"}}\n",
                "{\"type\":\"token_usage_record\",\"timestamp\":\"2026-01-01T00:00:03Z\",\"payload\":{\"response_id\":\"resp-1\",\"model\":\"model-a\",\"usage\":{\"input_tokens\":500,\"cached_input_tokens\":100,\"output_tokens\":50}}}\n",
                "{\"type\":\"response_item\",\"timestamp\":\"2026-01-01T00:00:04Z\",\"payload\":{\"type\":\"function_call_output\",\"call_id\":\"c1\",\"output\":\"ok\"}}\n",
                "{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T00:00:05Z\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":500,\"cached_input_tokens\":100,\"output_tokens\":50},\"total_token_usage\":{\"input_tokens\":500,\"cached_input_tokens\":100,\"output_tokens\":50}}}}\n",
                "{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T00:00:06Z\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":500,\"cached_input_tokens\":100,\"output_tokens\":50},\"total_token_usage\":{\"input_tokens\":500,\"cached_input_tokens\":100,\"output_tokens\":50}}}}\n"
            ),
        )
        .unwrap();
        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(2.0),
                output_per_m: Some(10.0),
                cache_read_per_m: Some(0.2),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let b = CodexAdapter
            .parse_incremental(
                &SourceTarget {
                    path: fp,
                    extra_hint: None,
                },
                None,
                &pricing,
                &ctx,
            )
            .unwrap()
            .unwrap();
        // Second token_count has identical total_token_usage, so it must be ignored.
        assert_eq!(b.turns.len(), 1);
        assert_eq!(b.tool_calls.len(), 1);
        assert_eq!(b.tool_calls[0].turn_id, b.turns[0].turn_id);
        assert_eq!(b.tool_calls[0].duration_ms, Some(2000));
        assert_eq!(b.sessions[0].user_prompts, 1);
    }

    #[test]
    fn remaps_tool_calls_to_request_key_when_only_usage_records_exist() {
        let dir = tempfile::tempdir().unwrap();
        let fp = dir
            .path()
            .join("rollout-usage-11111111-2222-3333-4444-888888888888.jsonl");
        std::fs::write(
            &fp,
            concat!(
                "{\"type\":\"session_meta\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"payload\":{\"id\":\"11111111-2222-3333-4444-888888888888\",\"cwd\":\"/workspace/org-a/repo-a\",\"model\":\"model-a\"}}\n",
                "{\"type\":\"response_item\",\"timestamp\":\"2026-01-01T00:00:02Z\",\"payload\":{\"type\":\"function_call\",\"call_id\":\"c2\",\"name\":\"shell\",\"arguments\":\"{\\\"cmd\\\":\\\"git status\\\"}\"}}\n",
                "{\"type\":\"token_usage_record\",\"timestamp\":\"2026-01-01T00:00:03Z\",\"payload\":{\"response_id\":\"resp-only-1\",\"model\":\"model-a\",\"usage\":{\"input_tokens\":300,\"output_tokens\":20}}}\n"
            ),
        )
        .unwrap();
        let pricing = PricingResolver::from_models(BTreeMap::new());
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let b = CodexAdapter
            .parse_incremental(
                &SourceTarget {
                    path: fp,
                    extra_hint: None,
                },
                None,
                &pricing,
                &ctx,
            )
            .unwrap()
            .unwrap();
        assert_eq!(b.turns.len(), 1);
        assert_eq!(b.turns[0].request_key.as_deref(), Some("resp-only-1"));
        assert_eq!(b.tool_calls[0].turn_id, "resp-only-1");
    }
}
