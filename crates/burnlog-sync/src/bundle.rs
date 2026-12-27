//! `burnlog-bundle-v1` zstd NDJSON archive serialization and import.

use std::collections::HashMap;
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

    let sessions: Vec<_> = store
        .list_sessions(Some(device_id))?
        .into_iter()
        .filter(|s| s.ended_at_ms >= since_cursor_ms || s.started_at_ms >= since_cursor_ms)
        .collect();

    let (mut turns_by_session, mut tools_by_session) = if sessions.is_empty() {
        (HashMap::new(), HashMap::new())
    } else {
        (
            load_turns_grouped(store, device_id, since_cursor_ms)?,
            load_tool_calls_grouped(store, device_id, since_cursor_ms)?,
        )
    };

    for s in sessions {
        let sk = s.session_key.clone();
        let line = BundleLine::Session {
            session_key: sk.clone(),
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

        if let Some(turns) = turns_by_session.remove(&sk) {
            for tline in turns {
                serde_json::to_writer(&mut enc, &tline)?;
                enc.write_all(b"\n")?;
            }
        }
        if let Some(calls) = tools_by_session.remove(&sk) {
            for cline in calls {
                serde_json::to_writer(&mut enc, &cline)?;
                enc.write_all(b"\n")?;
            }
        }
    }

    let compressed = enc.finish()?;
    let hash = blake3::hash(&compressed).to_hex().to_string();
    Ok((compressed, hash))
}

fn load_turns_grouped(
    store: &IndexStore,
    device_id: &str,
    since_cursor_ms: i64,
) -> Result<HashMap<String, Vec<BundleLine>>> {
    let mut stmt = store.conn().prepare(
        "SELECT t.session_key, t.turn_id, t.parent_turn_id, t.model, t.timestamp_ms, t.cwd,
                t.input_tokens, t.output_tokens, t.cache_read_tokens,
                t.cache_write_5m_tokens, t.cache_write_1h_tokens, t.reasoning_tokens,
                t.cost_usd, t.is_unpriced, t.duration_ms, t.is_sidechain, t.request_key
         FROM turns t
         INNER JOIN sessions s ON s.session_key = t.session_key
         WHERE s.device_id = ?1
           AND (s.ended_at_ms >= ?2 OR s.started_at_ms >= ?2)
         ORDER BY t.session_key ASC, t.timestamp_ms ASC, t.turn_id ASC",
    )?;
    let mut grouped: HashMap<String, Vec<BundleLine>> = HashMap::new();
    let rows = stmt.query_map((device_id, since_cursor_ms), |row| {
        let session_key: String = row.get(0)?;
        Ok(BundleLine::Turn {
            session_key,
            turn_id: row.get(1)?,
            parent_turn_id: row.get(2)?,
            model: row.get(3)?,
            timestamp_ms: row.get(4)?,
            cwd: row.get(5)?,
            tokens: TokenCounts {
                input: row.get::<_, i64>(6)?.max(0) as u64,
                output: row.get::<_, i64>(7)?.max(0) as u64,
                cache_read: row.get::<_, i64>(8)?.max(0) as u64,
                cache_write_5m: row.get::<_, i64>(9)?.max(0) as u64,
                cache_write_1h: row.get::<_, i64>(10)?.max(0) as u64,
                reasoning: row.get::<_, i64>(11)?.max(0) as u64,
            },
            cost_usd: row.get(12)?,
            is_unpriced: row.get::<_, i32>(13)? != 0,
            duration_ms: row.get::<_, Option<i64>>(14)?.map(|v| v.max(0) as u64),
            is_sidechain: row.get::<_, i32>(15)? != 0,
            request_key: row.get(16)?,
        })
    })?;
    for r in rows {
        let line = r?;
        if let BundleLine::Turn {
            ref session_key, ..
        } = line
        {
            grouped.entry(session_key.clone()).or_default().push(line);
        }
    }
    Ok(grouped)
}

fn load_tool_calls_grouped(
    store: &IndexStore,
    device_id: &str,
    since_cursor_ms: i64,
) -> Result<HashMap<String, Vec<BundleLine>>> {
    let mut stmt = store.conn().prepare(
        "SELECT tc.session_key, tc.turn_id, tc.call_id, tc.tool_name, tc.category, tc.timestamp_ms,
                tc.duration_ms, tc.input_bytes, tc.output_bytes, tc.image_bytes, tc.est_injected_tokens,
                tc.is_error, tc.is_ci_poll, tc.is_ci_log, tc.is_sleep_wait
         FROM tool_calls tc
         INNER JOIN sessions s ON s.session_key = tc.session_key
         WHERE s.device_id = ?1
           AND (s.ended_at_ms >= ?2 OR s.started_at_ms >= ?2)
         ORDER BY tc.session_key ASC, tc.timestamp_ms ASC, tc.call_id ASC",
    )?;
    let mut grouped: HashMap<String, Vec<BundleLine>> = HashMap::new();
    let rows = stmt.query_map((device_id, since_cursor_ms), |row| {
        let session_key: String = row.get(0)?;
        Ok(BundleLine::ToolCall {
            session_key,
            turn_id: row.get(1)?,
            call_id: row.get(2)?,
            tool_name: row.get(3)?,
            category: row.get(4)?,
            timestamp_ms: row.get(5)?,
            duration_ms: row.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u64),
            input_bytes: row.get::<_, i64>(7)?.max(0) as u64,
            output_bytes: row.get::<_, i64>(8)?.max(0) as u64,
            image_bytes: row.get::<_, i64>(9)?.max(0) as u64,
            est_injected_tokens: row.get::<_, i64>(10)?.max(0) as u64,
            is_error: row.get::<_, i32>(11)? != 0,
            is_ci_poll: row.get::<_, i32>(12)? != 0,
            is_ci_log: row.get::<_, i32>(13)? != 0,
            is_sleep_wait: row.get::<_, i32>(14)? != 0,
        })
    })?;
    for r in rows {
        let line = r?;
        if let BundleLine::ToolCall {
            ref session_key, ..
        } = line
        {
            grouped.entry(session_key.clone()).or_default().push(line);
        }
    }
    Ok(grouped)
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
                    // Program names stay out of sync bundles by default.
                    program: None,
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
                program: None,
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

    #[test]
    fn bulk_export_groups_multiple_sessions_and_filters_cursor_and_device() {
        let mut src = IndexStore::open_in_memory().unwrap();
        src.upsert_parse_batch(&ParseBatch {
            sessions: vec![
                SessionRecord {
                    session_key: "dev-a:claude:old".into(),
                    device_id: "dev-a".into(),
                    source: "claude".into(),
                    native_id: "old".into(),
                    parent_session_key: None,
                    title_redacted: None,
                    cwd_primary: None,
                    org: None,
                    project: None,
                    repo: None,
                    started_at_ms: 100,
                    ended_at_ms: 200,
                    duration_active_ms: 100,
                    total_cost_usd: 0.5,
                    is_local_model: false,
                    raw_extra_json: None,
                    work_mode: None,
                    user_prompts: 0,
                },
                SessionRecord {
                    session_key: "dev-a:claude:new".into(),
                    device_id: "dev-a".into(),
                    source: "claude".into(),
                    native_id: "new".into(),
                    parent_session_key: None,
                    title_redacted: None,
                    cwd_primary: None,
                    org: None,
                    project: None,
                    repo: None,
                    started_at_ms: 1000,
                    ended_at_ms: 2000,
                    duration_active_ms: 1000,
                    total_cost_usd: 1.0,
                    is_local_model: false,
                    raw_extra_json: None,
                    work_mode: None,
                    user_prompts: 0,
                },
                SessionRecord {
                    session_key: "dev-b:claude:other".into(),
                    device_id: "dev-b".into(),
                    source: "claude".into(),
                    native_id: "other".into(),
                    parent_session_key: None,
                    title_redacted: None,
                    cwd_primary: None,
                    org: None,
                    project: None,
                    repo: None,
                    started_at_ms: 1000,
                    ended_at_ms: 2000,
                    duration_active_ms: 1000,
                    total_cost_usd: 9.0,
                    is_local_model: false,
                    raw_extra_json: None,
                    work_mode: None,
                    user_prompts: 0,
                },
            ],
            turns: vec![
                TurnRecord {
                    session_key: "dev-a:claude:old".into(),
                    turn_id: "t-old".into(),
                    parent_turn_id: None,
                    model: "model-a".into(),
                    timestamp_ms: 150,
                    cwd: None,
                    tokens: TokenCounts::default(),
                    cost_usd: 0.5,
                    is_unpriced: false,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: None,
                },
                TurnRecord {
                    session_key: "dev-a:claude:new".into(),
                    turn_id: "t-new-1".into(),
                    parent_turn_id: None,
                    model: "model-a".into(),
                    timestamp_ms: 1100,
                    cwd: None,
                    tokens: TokenCounts::default(),
                    cost_usd: 0.4,
                    is_unpriced: false,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: None,
                },
                TurnRecord {
                    session_key: "dev-a:claude:new".into(),
                    turn_id: "t-new-2".into(),
                    parent_turn_id: None,
                    model: "model-a".into(),
                    timestamp_ms: 1200,
                    cwd: None,
                    tokens: TokenCounts::default(),
                    cost_usd: 0.6,
                    is_unpriced: false,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: None,
                },
            ],
            tool_calls: vec![ToolCallRecord {
                session_key: "dev-a:claude:new".into(),
                turn_id: "t-new-1".into(),
                call_id: "c1".into(),
                tool_name: "Read".into(),
                category: "read".into(),
                timestamp_ms: 1150,
                duration_ms: None,
                input_bytes: 10,
                output_bytes: 20,
                image_bytes: 0,
                est_injected_tokens: 5,
                is_error: false,
                is_ci_poll: false,
                is_ci_log: false,
                is_sleep_wait: false,
                git_commit_sha: None,
                program: None,
            }],
            ..Default::default()
        })
        .unwrap();

        let (compressed, _) = export_bundle_zstd(&src, "dev-a", 500).unwrap();
        let mut dst = IndexStore::open_in_memory().unwrap();
        let sum = import_bundle_zstd(&mut dst, &compressed).unwrap();
        assert_eq!(sum.sessions, 1);
        assert_eq!(sum.turns, 2);
        assert_eq!(sum.tool_calls, 1);
        assert!(dst.list_sessions(Some("dev-b")).unwrap().is_empty());
        let turns = dst.list_turns_for_session("dev-a:claude:new").unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].turn_id, "t-new-1");
        assert_eq!(turns[1].turn_id, "t-new-2");
    }
}
