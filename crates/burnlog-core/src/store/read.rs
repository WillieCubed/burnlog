//! Read operations on `IndexStore`.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{OptionalExtension, params};

use crate::model::{
    FileCursor, OutcomeRecord, SessionIdentity, SessionRecord, SyncPeer, TokenCounts,
    ToolCallRecord, TurnRecord,
};

use super::IndexStore;

impl IndexStore {
    /// Look up the stored incremental cursor for `(source, path)`.
    pub fn get_cursor(&self, source: &str, path: &str) -> Result<Option<FileCursor>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT source, path, size_bytes, mtime_ns, byte_offset, parser_version, blake3_head
             FROM files_state WHERE source = ?1 AND path = ?2",
        )?;
        let mut rows = stmt.query(params![source, path])?;
        if let Some(row) = rows.next()? {
            let blob: Vec<u8> = row.get(6)?;
            let mut hash = [0u8; 32];
            if blob.len() == 32 {
                hash.copy_from_slice(&blob);
            }
            Ok(Some(FileCursor {
                source: row.get(0)?,
                path: row.get(1)?,
                size_bytes: row.get::<_, i64>(2)?.max(0) as u64,
                mtime_ns: row.get(3)?,
                byte_offset: row.get::<_, i64>(4)?.max(0) as u64,
                parser_version: row.get::<_, i64>(5)?.max(0) as u32,
                blake3_head: hash,
            }))
        } else {
            Ok(None)
        }
    }

    /// Load all cursors for a given adapter source into a map keyed by path.
    pub fn list_cursors(&self, source: &str) -> Result<HashMap<String, FileCursor>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT source, path, size_bytes, mtime_ns, byte_offset, parser_version, blake3_head
             FROM files_state WHERE source = ?1",
        )?;
        let mut map = HashMap::new();
        let rows = stmt.query_map(params![source], |row| {
            let blob: Vec<u8> = row.get(6)?;
            let mut hash = [0u8; 32];
            if blob.len() == 32 {
                hash.copy_from_slice(&blob);
            }
            Ok(FileCursor {
                source: row.get(0)?,
                path: row.get(1)?,
                size_bytes: row.get::<_, i64>(2)?.max(0) as u64,
                mtime_ns: row.get(3)?,
                byte_offset: row.get::<_, i64>(4)?.max(0) as u64,
                parser_version: row.get::<_, i64>(5)?.max(0) as u32,
                blake3_head: hash,
            })
        })?;
        for r in rows {
            let cur = r?;
            map.insert(cur.path.clone(), cur);
        }
        Ok(map)
    }

    /// List all recorded sync peers.
    pub fn list_sync_peers(&self) -> Result<Vec<SyncPeer>> {
        let mut stmt = self.conn.prepare(
            "SELECT device_id, transport, endpoint, last_cursor, last_sync_ms, schema_version, bundle_blake3
             FROM sync_peers ORDER BY device_id, transport",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(SyncPeer {
                device_id: row.get(0)?,
                transport: row.get(1)?,
                endpoint: row.get(2)?,
                last_cursor: row.get(3)?,
                last_sync_ms: row.get(4)?,
                schema_version: row.get::<_, i64>(5)? as u32,
                bundle_blake3: row.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Load previously discovered commit SHA to GitHub PR number mappings from `git_outcomes`.
    pub fn load_cached_pr_numbers(&self) -> Result<HashMap<String, u64>> {
        let mut stmt = self.conn.prepare(
            "SELECT commit_sha, pr_number FROM git_outcomes WHERE pr_number IS NOT NULL",
        )?;
        let mut out = HashMap::new();
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (sha, pr) = row?;
            if pr > 0 {
                out.insert(sha, pr as u64);
            }
        }
        Ok(out)
    }

    /// List tracked outcomes filtered by optional project key and millisecond bounds.
    pub fn list_outcomes(
        &self,
        project_key: Option<&str>,
        since_ms: Option<i64>,
        until_ms: Option<i64>,
    ) -> Result<Vec<OutcomeRecord>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, project_key, kind, title, occurred_ms, count, source, metadata
             FROM outcomes
             WHERE (?1 IS NULL OR project_key = ?1)
               AND (?2 IS NULL OR occurred_ms >= ?2)
               AND (?3 IS NULL OR occurred_ms <= ?3)
             ORDER BY occurred_ms DESC, id ASC",
        )?;
        let rows = stmt.query_map(params![project_key, since_ms, until_ms], |row| {
            Ok(OutcomeRecord {
                id: row.get(0)?,
                project_key: row.get(1)?,
                kind: row.get(2)?,
                title: row.get(3)?,
                occurred_ms: row.get(4)?,
                count: row.get::<_, i64>(5)?.max(0) as u64,
                source: row.get(6)?,
                metadata: row.get(7)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Fetch session records (optionally filtered by `device_id`).
    pub fn list_sessions(&self, device_filter: Option<&str>) -> Result<Vec<SessionRecord>> {
        let sql = if device_filter.is_some() {
            "SELECT session_key, device_id, source, native_id, parent_session_key, title_redacted,
                    cwd_primary, org, project, repo, started_at_ms, ended_at_ms,
                    duration_active_ms, total_cost_usd, is_local_model, raw_extra_json,
                    work_mode, user_prompts
             FROM sessions WHERE device_id = ?1 ORDER BY started_at_ms DESC"
        } else {
            "SELECT session_key, device_id, source, native_id, parent_session_key, title_redacted,
                    cwd_primary, org, project, repo, started_at_ms, ended_at_ms,
                    duration_active_ms, total_cost_usd, is_local_model, raw_extra_json,
                    work_mode, user_prompts
             FROM sessions ORDER BY started_at_ms DESC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let map_row = |row: &rusqlite::Row<'_>| {
            Ok(SessionRecord {
                session_key: row.get(0)?,
                device_id: row.get(1)?,
                source: row.get(2)?,
                native_id: row.get(3)?,
                parent_session_key: row.get(4)?,
                title_redacted: row.get(5)?,
                cwd_primary: row.get(6)?,
                org: row.get(7)?,
                project: row.get(8)?,
                repo: row.get(9)?,
                started_at_ms: row.get(10)?,
                ended_at_ms: row.get(11)?,
                duration_active_ms: row.get::<_, i64>(12)?.max(0) as u64,
                total_cost_usd: row.get(13)?,
                is_local_model: row.get::<_, i32>(14)? != 0,
                raw_extra_json: row.get(15)?,
                work_mode: row.get(16)?,
                user_prompts: row.get::<_, i64>(17)?.max(0) as u64,
            })
        };
        let rows = if let Some(dev) = device_filter {
            stmt.query_map(params![dev], map_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            stmt.query_map([], map_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(rows)
    }

    /// Look up the device, agent, native ID and title behind a session key.
    pub fn session_identity(&self, session_key: &str) -> Result<Option<SessionIdentity>> {
        self.conn
            .query_row(
                "SELECT device_id, source, native_id, title_redacted
                 FROM sessions WHERE session_key = ?1",
                params![session_key],
                |row| {
                    Ok(SessionIdentity {
                        device_id: row.get(0)?,
                        source: row.get(1)?,
                        native_id: row.get(2)?,
                        title: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// List session keys that equal `id` or whose agent-native ID does.
    pub fn session_keys_for_id(&self, id: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT session_key FROM sessions
             WHERE session_key = ?1 OR native_id = ?1 ORDER BY session_key",
        )?;
        let rows = stmt.query_map(params![id], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// List indexed log paths of `source` whose path contains `needle`.
    pub fn indexed_paths_containing(&self, source: &str, needle: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT path FROM files_state WHERE source = ?1 AND instr(path, ?2) > 0 ORDER BY path",
        )?;
        let rows = stmt.query_map(params![source, needle], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Fetch turns for a single session ordered by `timestamp_ms`.
    pub fn list_turns_for_session(&self, session_key: &str) -> Result<Vec<TurnRecord>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT session_key, turn_id, parent_turn_id, model, timestamp_ms, cwd,
                    input_tokens, output_tokens, cache_read_tokens,
                    cache_write_5m_tokens, cache_write_1h_tokens, reasoning_tokens,
                    cost_usd, is_unpriced, duration_ms, is_sidechain, request_key
             FROM turns WHERE session_key = ?1 ORDER BY timestamp_ms ASC, turn_id ASC",
        )?;
        let rows = stmt.query_map(params![session_key], |row| {
            Ok(TurnRecord {
                session_key: row.get(0)?,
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
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Fetch tool calls for a single session ordered by `timestamp_ms`.
    pub fn list_tool_calls_for_session(&self, session_key: &str) -> Result<Vec<ToolCallRecord>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT session_key, turn_id, call_id, tool_name, category, timestamp_ms,
                    duration_ms, input_bytes, output_bytes, image_bytes, est_injected_tokens,
                    is_error, is_ci_poll, is_ci_log, is_sleep_wait, git_commit_sha, program
             FROM tool_calls WHERE session_key = ?1 ORDER BY timestamp_ms ASC, call_id ASC",
        )?;
        let rows = stmt.query_map(params![session_key], |row| {
            Ok(ToolCallRecord {
                session_key: row.get(0)?,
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
                git_commit_sha: row.get(15)?,
                program: row.get(16)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}
