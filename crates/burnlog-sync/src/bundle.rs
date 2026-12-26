//! `burnlog-bundle-v1` zstd NDJSON archive serialization and import.

use std::io::{BufRead, BufReader, Write};

use anyhow::{Context, Result};
use burnlog_core::{
    IndexStore, ParseBatch, SessionRecord, TokenCounts, ToolCallRecord, TurnRecord, now_ms,
};
use serde::{Deserialize, Serialize};

pub const BUNDLE_SCHEMA_VERSION: u32 = 1;
pub const BUNDLE_FORMAT: &str = "burnlog-bundle-v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BundleLine {
    Header {
        format: String,
        schema_version: u32,
        device_id: String,
        exported_at_ms: i64,
        since_cursor_ms: i64,
    },
    Session {
        session_key: String,
        device_id: String,
        source: String,
        native_id: String,
        parent_session_key: Option<String>,
        cwd_primary: Option<String>,
        org: Option<String>,
        project: Option<String>,
        repo: Option<String>,
        started_at_ms: i64,
        ended_at_ms: i64,
        duration_active_ms: u64,
        total_cost_usd: f64,
        is_local_model: bool,
    },
    Turn {
        session_key: String,
        turn_id: String,
        parent_turn_id: Option<String>,
        model: String,
        timestamp_ms: i64,
        cwd: Option<String>,
        tokens: TokenCounts,
        cost_usd: f64,
        is_unpriced: bool,
        duration_ms: Option<u64>,
        is_sidechain: bool,
        request_key: Option<String>,
    },
    ToolCall {
        session_key: String,
        turn_id: String,
        call_id: String,
        tool_name: String,
        category: String,
        timestamp_ms: i64,
        duration_ms: Option<u64>,
        input_bytes: u64,
        output_bytes: u64,
        image_bytes: u64,
        est_injected_tokens: u64,
        is_error: bool,
        is_ci_poll: bool,
        is_ci_log: bool,
        is_sleep_wait: bool,
    },
}

/// Summary returned after importing a `burnlog-bundle-v1` archive.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportSummary {
    pub device_id: String,
    pub sessions: usize,
    pub turns: usize,
    pub tool_calls: usize,
    pub max_cursor_ms: i64,
    pub bundle_blake3: String,
}

/// Export structured counters (zero prompts, prose, arguments, stdout, or images)
/// into a zstd-compressed NDJSON `burnlog-bundle-v1` byte buffer.
pub fn export_bundle_zstd(
    store: &IndexStore,
    device_id: &str,
    since_cursor_ms: i64,
) -> Result<(Vec<u8>, String)> {
    let mut enc = zstd::stream::write::Encoder::new(Vec::new(), 3)?;
    let header = BundleLine::Header {
        format: BUNDLE_FORMAT.to_string(),
        schema_version: BUNDLE_SCHEMA_VERSION,
        device_id: device_id.to_string(),
        exported_at_ms: now_ms(),
        since_cursor_ms,
    };
    serde_json::to_writer(&mut enc, &header)?;
    enc.write_all(b"\n")?;

    let sessions = store.list_sessions(Some(device_id))?;
    for s in sessions {
        if s.ended_at_ms < since_cursor_ms && s.started_at_ms < since_cursor_ms {
            continue;
        }
        let line = BundleLine::Session {
            session_key: s.session_key.clone(),
            device_id: s.device_id,
            source: s.source,
            native_id: s.native_id,
            parent_session_key: s.parent_session_key,
            cwd_primary: s.cwd_primary,
            org: s.org,
            project: s.project,
            repo: s.repo,
            started_at_ms: s.started_at_ms,
            ended_at_ms: s.ended_at_ms,
            duration_active_ms: s.duration_active_ms,
            total_cost_usd: s.total_cost_usd,
            is_local_model: s.is_local_model,
        };
        serde_json::to_writer(&mut enc, &line)?;
        enc.write_all(b"\n")?;

        for t in store.list_turns_for_session(&s.session_key)? {
            let tline = BundleLine::Turn {
                session_key: t.session_key,
                turn_id: t.turn_id,
                parent_turn_id: t.parent_turn_id,
                model: t.model,
                timestamp_ms: t.timestamp_ms,
                cwd: t.cwd,
                tokens: t.tokens,
                cost_usd: t.cost_usd,
                is_unpriced: t.is_unpriced,
                duration_ms: t.duration_ms,
                is_sidechain: t.is_sidechain,
                request_key: t.request_key,
            };
            serde_json::to_writer(&mut enc, &tline)?;
            enc.write_all(b"\n")?;
        }
        for tc in store.list_tool_calls_for_session(&s.session_key)? {
            let cline = BundleLine::ToolCall {
                session_key: tc.session_key,
                turn_id: tc.turn_id,
                call_id: tc.call_id,
                tool_name: tc.tool_name,
                category: tc.category,
                timestamp_ms: tc.timestamp_ms,
                duration_ms: tc.duration_ms,
                input_bytes: tc.input_bytes,
                output_bytes: tc.output_bytes,
                image_bytes: tc.image_bytes,
                est_injected_tokens: tc.est_injected_tokens,
                is_error: tc.is_error,
                is_ci_poll: tc.is_ci_poll,
                is_ci_log: tc.is_ci_log,
                is_sleep_wait: tc.is_sleep_wait,
            };
            serde_json::to_writer(&mut enc, &cline)?;
            enc.write_all(b"\n")?;
        }
    }

    let compressed = enc.finish()?;
    let hash = blake3::hash(&compressed).to_hex().to_string();
    Ok((compressed, hash))
}

/// Import a zstd-compressed `burnlog-bundle-v1` archive into SQLite atomically.
pub fn import_bundle_zstd(store: &mut IndexStore, bytes: &[u8]) -> Result<ImportSummary> {
    let bundle_blake3 = blake3::hash(bytes).to_hex().to_string();
    let dec = zstd::stream::read::Decoder::new(bytes)?;
    let mut reader = BufReader::new(dec);
    let mut line = String::new();
    let mut summary = ImportSummary {
        bundle_blake3,
        ..Default::default()
    };
    let mut batch = ParseBatch::default();

    while reader.read_line(&mut line)? > 0 {
        if line.trim().is_empty() {
            line.clear();
            continue;
        }
        let rec: BundleLine =
            serde_json::from_str(&line).context("invalid record in burnlog-bundle-v1 archive")?;
        match rec {
            BundleLine::Header {
                format,
                schema_version,
                device_id,
                ..
            } => {
                if format != BUNDLE_FORMAT || schema_version != BUNDLE_SCHEMA_VERSION {
                    anyhow::bail!("unsupported bundle format {format} v{schema_version}");
                }
                summary.device_id = device_id;
            }
            BundleLine::Session {
                session_key,
                device_id,
                source,
                native_id,
                parent_session_key,
                cwd_primary,
                org,
                project,
                repo,
                started_at_ms,
                ended_at_ms,
                duration_active_ms,
                total_cost_usd,
                is_local_model,
            } => {
                summary.max_cursor_ms = summary.max_cursor_ms.max(ended_at_ms);
                summary.sessions += 1;
                batch.sessions.push(SessionRecord {
                    session_key,
                    device_id,
                    source,
                    native_id,
                    parent_session_key,
                    title_redacted: None,
                    cwd_primary,
                    org,
                    project,
                    repo,
                    started_at_ms,
                    ended_at_ms,
                    duration_active_ms,
                    total_cost_usd,
                    is_local_model,
                    raw_extra_json: None,
                    work_mode: None,
                    user_prompts: 0,
                });
            }
            BundleLine::Turn {
                session_key,
                turn_id,
                parent_turn_id,
                model,
                timestamp_ms,
                cwd,
                tokens,
                cost_usd,
                is_unpriced,
                duration_ms,
                is_sidechain,
                request_key,
            } => {
                summary.max_cursor_ms = summary.max_cursor_ms.max(timestamp_ms);
                summary.turns += 1;
                batch.turns.push(TurnRecord {
                    session_key,
                    turn_id,
                    parent_turn_id,
                    model,
                    timestamp_ms,
                    cwd,
                    tokens,
                    cost_usd,
                    is_unpriced,
                    duration_ms,
                    is_sidechain,
                    request_key,
                });
            }
            BundleLine::ToolCall {
                session_key,
                turn_id,
                call_id,
                tool_name,
                category,
                timestamp_ms,
                duration_ms,
                input_bytes,
                output_bytes,
                image_bytes,
                est_injected_tokens,
                is_error,
                is_ci_poll,
                is_ci_log,
                is_sleep_wait,
            } => {
                summary.tool_calls += 1;
                batch.tool_calls.push(ToolCallRecord {
                    session_key,
                    turn_id,
                    call_id,
                    tool_name,
                    category,
                    timestamp_ms,
                    duration_ms,
                    input_bytes,
                    output_bytes,
                    image_bytes,
                    est_injected_tokens,
                    is_error,
                    is_ci_poll,
                    is_ci_log,
                    is_sleep_wait,
                    git_commit_sha: None,
                });
            }
        }
        line.clear();
    }

    store.upsert_parse_batch(&batch)?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    #[test]
    fn bundle_roundtrip_strips_prompts_and_verifies_privacy() {
        let mut src = IndexStore::open_in_memory().unwrap();
        let secret = "TOP_SECRET_PROMPT_SENTINEL_9f8e7d";
        src.upsert_parse_batch(&ParseBatch {
            sessions: vec![SessionRecord {
                session_key: "dev-a:claude:s1".into(),
                device_id: "dev-a".into(),
                source: "claude".into(),
                native_id: "s1".into(),
                parent_session_key: None,
                title_redacted: Some(secret.into()),
                cwd_primary: Some("~/Projects/org-a/repo-a".into()),
                org: Some("org-a".into()),
                project: Some("repo-a".into()),
                repo: Some("repo-a".into()),
                started_at_ms: 1000,
                ended_at_ms: 5000,
                duration_active_ms: 4000,
                total_cost_usd: 1.25,
                is_local_model: false,
                raw_extra_json: Some(format!(r#"{{"prompt":"{secret}"}}"#)),
                work_mode: None,
                user_prompts: 0,
            }],
            turns: vec![TurnRecord {
                session_key: "dev-a:claude:s1".into(),
                turn_id: "t1".into(),
                parent_turn_id: None,
                model: "model-a".into(),
                timestamp_ms: 2000,
                cwd: Some("~/Projects/org-a/repo-a".into()),
                tokens: TokenCounts {
                    input: 100,
                    output: 50,
                    ..Default::default()
                },
                cost_usd: 1.25,
                is_unpriced: false,
                duration_ms: Some(900),
                is_sidechain: false,
                request_key: None,
            }],
            tool_calls: vec![ToolCallRecord {
                session_key: "dev-a:claude:s1".into(),
                turn_id: "t1".into(),
                call_id: "c1".into(),
                tool_name: "Bash".into(),
                category: "build_and_test".into(),
                timestamp_ms: 2100,
                duration_ms: Some(400),
                input_bytes: 20,
                output_bytes: 400,
                image_bytes: 0,
                est_injected_tokens: 100,
                is_error: false,
                is_ci_poll: false,
                is_ci_log: false,
                is_sleep_wait: false,
                git_commit_sha: None,
            }],
            ..Default::default()
        })
        .unwrap();

        let (compressed, _hash) = export_bundle_zstd(&src, "dev-a", 0).unwrap();
        let mut raw_text = String::new();
        zstd::stream::read::Decoder::new(&compressed[..])
            .unwrap()
            .read_to_string(&mut raw_text)
            .unwrap();
        assert!(
            !raw_text.contains(secret),
            "privacy sentinel leaked into bundle!"
        );

        let mut dst = IndexStore::open_in_memory().unwrap();
        let sum = import_bundle_zstd(&mut dst, &compressed).unwrap();
        assert_eq!(sum.sessions, 1);
        assert_eq!(sum.turns, 1);
        assert_eq!(sum.tool_calls, 1);
        assert_eq!(dst.list_sessions(Some("dev-a")).unwrap().len(), 1);
    }
}
