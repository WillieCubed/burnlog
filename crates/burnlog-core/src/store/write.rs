//! Write operations on `IndexStore`.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::params;

use crate::model::{GitOutcome, OutcomeRecord, ParseBatch, SyncPeer, make_session_key};

use super::{IndexStore, now_ms};

impl IndexStore {
    /// Persist a batch of parsed records and its file cursor inside one transaction.
    pub fn upsert_parse_batch(&mut self, batch: &ParseBatch) -> Result<()> {
        self.upsert_parse_batches(std::slice::from_ref(batch))
    }

    /// Persist many parse batches in a single transaction for maximum indexing throughput.
    pub fn upsert_parse_batches(&mut self, batches: &[ParseBatch]) -> Result<()> {
        if batches.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        Self::clear_replaced_sessions(&tx, batches)?;
        for batch in batches {
            Self::apply_batch_in_tx(&tx, batch)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Clear every replaced session before anything is written. Two logs can hold one session, and
    /// clearing it between them would discard what the first log just wrote.
    fn clear_replaced_sessions(
        tx: &rusqlite::Transaction<'_>,
        batches: &[ParseBatch],
    ) -> Result<()> {
        let replaced: HashSet<&str> = batches
            .iter()
            .flat_map(|b| b.replace_sessions.iter().map(String::as_str))
            .collect();
        if replaced.is_empty() {
            return Ok(());
        }
        let parsed: HashSet<&str> = batches
            .iter()
            .flat_map(|b| b.sessions.iter().map(|s| s.session_key.as_str()))
            .collect();
        let mut del_turns = tx.prepare_cached("DELETE FROM turns WHERE session_key = ?1")?;
        let mut del_tools = tx.prepare_cached("DELETE FROM tool_calls WHERE session_key = ?1")?;
        let mut del_session = tx.prepare_cached("DELETE FROM sessions WHERE session_key = ?1")?;
        for sk in replaced {
            del_turns.execute(params![sk])?;
            del_tools.execute(params![sk])?;
            // A reparse that finds no work in the session would leave its old total behind.
            if !parsed.contains(sk) {
                del_session.execute(params![sk])?;
            }
        }
        Ok(())
    }

    fn apply_batch_in_tx(tx: &rusqlite::Transaction<'_>, batch: &ParseBatch) -> Result<()> {
        if !batch.turns.is_empty() {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO turns (
                    session_key, turn_id, parent_turn_id, model, timestamp_ms, cwd,
                    input_tokens, output_tokens, cache_read_tokens,
                    cache_write_5m_tokens, cache_write_1h_tokens, reasoning_tokens,
                    cost_usd, is_unpriced, duration_ms, is_sidechain, request_key
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)
                ON CONFLICT(session_key, turn_id) DO UPDATE SET
                    model = CASE WHEN excluded.model != 'unknown' THEN excluded.model ELSE turns.model END,
                    timestamp_ms = CASE WHEN excluded.timestamp_ms > 0 THEN excluded.timestamp_ms ELSE turns.timestamp_ms END,
                    cwd = COALESCE(excluded.cwd, turns.cwd),
                    input_tokens = MAX(excluded.input_tokens, turns.input_tokens),
                    output_tokens = MAX(excluded.output_tokens, turns.output_tokens),
                    cache_read_tokens = MAX(excluded.cache_read_tokens, turns.cache_read_tokens),
                    cache_write_5m_tokens = MAX(excluded.cache_write_5m_tokens, turns.cache_write_5m_tokens),
                    cache_write_1h_tokens = MAX(excluded.cache_write_1h_tokens, turns.cache_write_1h_tokens),
                    reasoning_tokens = MAX(excluded.reasoning_tokens, turns.reasoning_tokens),
                    cost_usd = MAX(excluded.cost_usd, turns.cost_usd),
                    is_unpriced = excluded.is_unpriced,
                    duration_ms = COALESCE(excluded.duration_ms, turns.duration_ms),
                    is_sidechain = excluded.is_sidechain,
                    request_key = COALESCE(excluded.request_key, turns.request_key)",
            )?;
            for t in &batch.turns {
                // Keep `turn_id` identical to `request_key` when present so streaming
                // chunk dedup and primary-key upserts can never diverge into SQLite 1555.
                let eff_turn_id = match t.request_key.as_deref() {
                    Some(rk) if !rk.is_empty() => rk,
                    _ => t.turn_id.as_str(),
                };
                stmt.execute(params![
                    t.session_key,
                    eff_turn_id,
                    t.parent_turn_id,
                    t.model,
                    t.timestamp_ms,
                    t.cwd,
                    t.tokens.input as i64,
                    t.tokens.output as i64,
                    t.tokens.cache_read as i64,
                    t.tokens.cache_write_5m as i64,
                    t.tokens.cache_write_1h as i64,
                    t.tokens.reasoning as i64,
                    t.cost_usd,
                    t.is_unpriced as i32,
                    t.duration_ms.map(|v| v as i64),
                    t.is_sidechain as i32,
                    t.request_key,
                ])?;
            }
        }

        if !batch.tool_calls.is_empty() {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO tool_calls (
                    session_key, turn_id, call_id, tool_name, category, timestamp_ms,
                    duration_ms, input_bytes, output_bytes, image_bytes, est_injected_tokens,
                    is_error, is_ci_poll, is_ci_log, is_sleep_wait, git_commit_sha, program
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)
                ON CONFLICT(session_key, call_id) DO UPDATE SET
                    turn_id = CASE WHEN excluded.turn_id != '' THEN excluded.turn_id ELSE tool_calls.turn_id END,
                    tool_name = CASE WHEN excluded.tool_name != '' THEN excluded.tool_name ELSE tool_calls.tool_name END,
                    category = CASE WHEN excluded.category != '' THEN excluded.category ELSE tool_calls.category END,
                    timestamp_ms = CASE
                        WHEN tool_calls.timestamp_ms > 0 AND excluded.tool_name = '' THEN tool_calls.timestamp_ms
                        WHEN excluded.timestamp_ms > 0 THEN excluded.timestamp_ms
                        ELSE tool_calls.timestamp_ms
                    END,
                    duration_ms = COALESCE(
                        excluded.duration_ms,
                        tool_calls.duration_ms,
                        CASE
                            WHEN excluded.tool_name = ''
                                 AND excluded.timestamp_ms > 0
                                 AND tool_calls.timestamp_ms > 0
                                 AND excluded.timestamp_ms >= tool_calls.timestamp_ms
                                 AND (excluded.timestamp_ms - tool_calls.timestamp_ms) <= 1800000
                            THEN excluded.timestamp_ms - tool_calls.timestamp_ms
                            ELSE NULL
                        END
                    ),
                    input_bytes = MAX(excluded.input_bytes, tool_calls.input_bytes),
                    output_bytes = MAX(excluded.output_bytes, tool_calls.output_bytes),
                    image_bytes = MAX(excluded.image_bytes, tool_calls.image_bytes),
                    est_injected_tokens = MAX(excluded.est_injected_tokens, tool_calls.est_injected_tokens),
                    is_error = MAX(excluded.is_error, tool_calls.is_error),
                    is_ci_poll = MAX(excluded.is_ci_poll, tool_calls.is_ci_poll),
                    is_ci_log = MAX(excluded.is_ci_log, tool_calls.is_ci_log),
                    is_sleep_wait = MAX(excluded.is_sleep_wait, tool_calls.is_sleep_wait),
                    git_commit_sha = COALESCE(excluded.git_commit_sha, tool_calls.git_commit_sha),
                    program = COALESCE(excluded.program, tool_calls.program)",
            )?;
            for tc in &batch.tool_calls {
                stmt.execute(params![
                    tc.session_key,
                    tc.turn_id,
                    tc.call_id,
                    tc.tool_name,
                    tc.category,
                    tc.timestamp_ms,
                    tc.duration_ms.map(|v| v as i64),
                    tc.input_bytes as i64,
                    tc.output_bytes as i64,
                    tc.image_bytes as i64,
                    tc.est_injected_tokens as i64,
                    tc.is_error as i32,
                    tc.is_ci_poll as i32,
                    tc.is_ci_log as i32,
                    tc.is_sleep_wait as i32,
                    tc.git_commit_sha,
                    tc.program,
                ])?;
            }
        }

        if !batch.sessions.is_empty() {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO sessions (
                    session_key, device_id, source, native_id, parent_session_key,
                    title_redacted, cwd_primary, org, project, repo,
                    started_at_ms, ended_at_ms, duration_active_ms,
                    total_cost_usd, is_local_model, raw_extra_json,
                    work_mode, user_prompts
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)
                ON CONFLICT(session_key) DO UPDATE SET
                    parent_session_key = COALESCE(excluded.parent_session_key, sessions.parent_session_key),
                    title_redacted = COALESCE(excluded.title_redacted, sessions.title_redacted),
                    cwd_primary = COALESCE(excluded.cwd_primary, sessions.cwd_primary),
                    org = COALESCE(excluded.org, sessions.org),
                    project = COALESCE(excluded.project, sessions.project),
                    repo = COALESCE(excluded.repo, sessions.repo),
                    started_at_ms = CASE
                        WHEN sessions.started_at_ms <= 0 THEN excluded.started_at_ms
                        WHEN excluded.started_at_ms > 0 THEN MIN(sessions.started_at_ms, excluded.started_at_ms)
                        ELSE sessions.started_at_ms
                    END,
                    ended_at_ms = MAX(sessions.ended_at_ms, excluded.ended_at_ms),
                    duration_active_ms = MAX(sessions.duration_active_ms, excluded.duration_active_ms),
                    total_cost_usd = MAX(sessions.total_cost_usd, excluded.total_cost_usd),
                    is_local_model = MAX(sessions.is_local_model, excluded.is_local_model),
                    raw_extra_json = COALESCE(excluded.raw_extra_json, sessions.raw_extra_json),
                    work_mode = COALESCE(excluded.work_mode, sessions.work_mode),
                    user_prompts = MAX(sessions.user_prompts, excluded.user_prompts)",
            )?;
            for s in &batch.sessions {
                stmt.execute(params![
                    s.session_key,
                    s.device_id,
                    s.source,
                    s.native_id,
                    s.parent_session_key,
                    s.title_redacted,
                    s.cwd_primary,
                    s.org,
                    s.project,
                    s.repo,
                    s.started_at_ms,
                    s.ended_at_ms,
                    s.duration_active_ms as i64,
                    s.total_cost_usd,
                    s.is_local_model as i32,
                    s.raw_extra_json,
                    s.work_mode,
                    s.user_prompts as i64,
                ])?;
            }
        }

        if let Some(cur) = &batch.cursor {
            tx.execute(
                "INSERT INTO files_state (
                    source, path, size_bytes, mtime_ns, byte_offset, parser_version, blake3_head, updated_at_ms
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
                ON CONFLICT(source, path) DO UPDATE SET
                    size_bytes = excluded.size_bytes,
                    mtime_ns = excluded.mtime_ns,
                    byte_offset = excluded.byte_offset,
                    parser_version = excluded.parser_version,
                    blake3_head = excluded.blake3_head,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    cur.source,
                    cur.path,
                    cur.size_bytes as i64,
                    cur.mtime_ns,
                    cur.byte_offset as i64,
                    cur.parser_version as i64,
                    cur.blake3_head.as_slice(),
                    now_ms(),
                ],
            )?;
        }
        Ok(())
    }

    /// Store titles, keyed by native session ID, for sessions already indexed on `device_id`.
    pub fn update_session_titles(
        &mut self,
        device_id: &str,
        source: &str,
        titles: &HashMap<String, String>,
    ) -> Result<()> {
        if titles.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            // Only touch rows whose title changed, because the UI server treats any change to the
            // index file as new data and drops its cached responses.
            let mut stmt = tx.prepare_cached(
                "UPDATE sessions SET title_redacted = ?2
                 WHERE session_key = ?1 AND title_redacted IS NOT ?2",
            )?;
            for (native_id, title) in titles {
                stmt.execute(params![
                    make_session_key(device_id, source, native_id),
                    title
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Recompute `sessions.total_cost_usd`, `started_at_ms`, `ended_at_ms`, and
    /// `duration_active_ms` from all `turns` for sessions touched by incremental appends
    /// (e.g. Claude subagents folded into parent).
    pub fn recompute_session_rollups(&mut self, session_keys: &[String]) -> Result<()> {
        if session_keys.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        let mut agg_stmt = tx.prepare_cached(
            "WITH ordered AS (
                SELECT
                    cost_usd,
                    timestamp_ms,
                    LAG(timestamp_ms) OVER (ORDER BY timestamp_ms ASC) AS prev_ts
                FROM turns
                WHERE session_key = ?1
            )
            SELECT
                COUNT(*),
                SUM(cost_usd),
                MIN(CASE WHEN timestamp_ms > 0 THEN timestamp_ms END),
                MAX(CASE WHEN timestamp_ms > 0 THEN timestamp_ms END),
                COALESCE(SUM(
                    CASE
                        WHEN prev_ts > 0 AND timestamp_ms > prev_ts AND (timestamp_ms - prev_ts) <= 900000
                        THEN timestamp_ms - prev_ts
                        ELSE 0
                    END
                ), 0)
            FROM ordered",
        )?;
        let mut upd_stmt = tx.prepare_cached(
            "UPDATE sessions SET
                total_cost_usd = ?2,
                started_at_ms = COALESCE(?3, started_at_ms),
                ended_at_ms = COALESCE(?4, ended_at_ms),
                duration_active_ms = MAX(duration_active_ms, ?5)
             WHERE session_key = ?1",
        )?;
        for sk in session_keys {
            let (count, sum_cost, min_ts, max_ts, active_ms): (
                i64,
                Option<f64>,
                Option<i64>,
                Option<i64>,
                i64,
            ) = agg_stmt.query_row(params![sk], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?;
            if count > 0 {
                upd_stmt.execute(params![
                    sk,
                    sum_cost.unwrap_or(0.0),
                    min_ts,
                    max_ts,
                    active_ms.max(0),
                ])?;
            }
        }
        drop(agg_stmt);
        drop(upd_stmt);
        tx.commit()?;
        Ok(())
    }

    /// Upsert a sync peer checkpoint.
    pub fn upsert_sync_peer(&self, peer: &SyncPeer) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sync_peers (device_id, transport, endpoint, last_cursor, last_sync_ms, schema_version, bundle_blake3)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(device_id, transport, endpoint) DO UPDATE SET
                last_cursor = MAX(sync_peers.last_cursor, excluded.last_cursor),
                last_sync_ms = excluded.last_sync_ms,
                schema_version = excluded.schema_version,
                bundle_blake3 = COALESCE(excluded.bundle_blake3, sync_peers.bundle_blake3)",
            params![
                peer.device_id,
                peer.transport,
                peer.endpoint,
                peer.last_cursor,
                peer.last_sync_ms,
                peer.schema_version as i64,
                peer.bundle_blake3,
            ],
        )?;
        Ok(())
    }

    /// Upsert git outcome records for `burnlog roi`.
    pub fn upsert_git_outcomes(&mut self, outcomes: &[GitOutcome]) -> Result<()> {
        if outcomes.is_empty() {
            return Ok(());
        }
        // Rescanning unchanged git history must leave the index file untouched, because the UI
        // server treats any change to it as new data and drops its cached responses.
        let tx = self.conn.transaction()?;
        let mut stmt = tx.prepare_cached(
            "INSERT INTO git_outcomes (
                repo_root, commit_sha, author_time_ms, insertions, deletions, files_changed,
                pr_number, pr_merged_at_ms, ci_passed
            ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
            ON CONFLICT(repo_root, commit_sha) DO UPDATE SET
                insertions = excluded.insertions,
                deletions = excluded.deletions,
                files_changed = excluded.files_changed,
                pr_number = COALESCE(excluded.pr_number, git_outcomes.pr_number),
                pr_merged_at_ms = COALESCE(excluded.pr_merged_at_ms, git_outcomes.pr_merged_at_ms),
                ci_passed = COALESCE(excluded.ci_passed, git_outcomes.ci_passed)
             WHERE git_outcomes.insertions IS NOT excluded.insertions
                OR git_outcomes.deletions IS NOT excluded.deletions
                OR git_outcomes.files_changed IS NOT excluded.files_changed
                OR git_outcomes.pr_number IS NOT COALESCE(excluded.pr_number, git_outcomes.pr_number)
                OR git_outcomes.pr_merged_at_ms IS NOT COALESCE(excluded.pr_merged_at_ms, git_outcomes.pr_merged_at_ms)
                OR git_outcomes.ci_passed IS NOT COALESCE(excluded.ci_passed, git_outcomes.ci_passed)",
        )?;
        for o in outcomes {
            stmt.execute(params![
                o.repo_root,
                o.commit_sha,
                o.author_time_ms,
                o.insertions as i64,
                o.deletions as i64,
                o.files_changed as i64,
                o.pr_number.map(|v| v as i64),
                o.pr_merged_at_ms,
                o.ci_passed.map(|b| b as i32),
            ])?;
        }
        drop(stmt);
        tx.commit()?;
        Ok(())
    }

    /// Insert or update a tracked outcome record in `outcomes`.
    pub fn insert_outcome(&self, outcome: &OutcomeRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO outcomes (
                id, project_key, kind, title, occurred_ms, count, source, metadata
            ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
            ON CONFLICT(id) DO UPDATE SET
                project_key = excluded.project_key,
                kind = excluded.kind,
                title = excluded.title,
                occurred_ms = excluded.occurred_ms,
                count = excluded.count,
                source = excluded.source,
                metadata = excluded.metadata",
            params![
                outcome.id,
                outcome.project_key,
                outcome.kind,
                outcome.title,
                outcome.occurred_ms,
                outcome.count as i64,
                outcome.source,
                outcome.metadata,
            ],
        )?;
        Ok(())
    }

    /// Delete a tracked outcome record by ID, returning whether a row was removed.
    pub fn delete_outcome(&self, id: &str) -> Result<bool> {
        let changed = self
            .conn
            .execute("DELETE FROM outcomes WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SessionRecord, TokenCounts, ToolCallRecord, TurnRecord};

    #[test]
    fn partial_tool_call_upsert_preserves_metadata_and_computes_duration() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let base = ParseBatch {
            cursor: None,
            sessions: vec![SessionRecord {
                session_key: "dev:claude:s1".into(),
                device_id: "dev".into(),
                source: "claude".into(),
                native_id: "s1".into(),
                parent_session_key: None,
                title_redacted: None,
                cwd_primary: None,
                org: None,
                project: None,
                repo: None,
                started_at_ms: 1000,
                ended_at_ms: 1000,
                duration_active_ms: 0,
                total_cost_usd: 0.1,
                is_local_model: false,
                raw_extra_json: None,
                work_mode: None,
                user_prompts: 1,
            }],
            turns: vec![],
            tool_calls: vec![ToolCallRecord {
                session_key: "dev:claude:s1".into(),
                turn_id: "m1".into(),
                call_id: "tu1".into(),
                tool_name: "Bash".into(),
                category: "ci_polling".into(),
                timestamp_ms: 1000,
                duration_ms: None,
                input_bytes: 20,
                output_bytes: 0,
                image_bytes: 0,
                est_injected_tokens: 0,
                is_error: false,
                is_ci_poll: true,
                is_ci_log: false,
                is_sleep_wait: false,
                git_commit_sha: None,
                program: None,
            }],
            replace_sessions: vec![],
        };
        let partial = ParseBatch {
            cursor: None,
            sessions: vec![],
            turns: vec![],
            tool_calls: vec![ToolCallRecord {
                session_key: "dev:claude:s1".into(),
                turn_id: String::new(),
                call_id: "tu1".into(),
                tool_name: String::new(),
                category: String::new(),
                timestamp_ms: 5500,
                duration_ms: None,
                input_bytes: 0,
                output_bytes: 128,
                image_bytes: 0,
                est_injected_tokens: 32,
                is_error: true,
                is_ci_poll: false,
                is_ci_log: false,
                is_sleep_wait: false,
                git_commit_sha: None,
                program: None,
            }],
            replace_sessions: vec![],
        };
        store.upsert_parse_batch(&base).unwrap();
        store.upsert_parse_batch(&partial).unwrap();

        let tcs = store.list_tool_calls_for_session("dev:claude:s1").unwrap();
        assert_eq!(tcs.len(), 1);
        assert_eq!(tcs[0].turn_id, "m1");
        assert_eq!(tcs[0].tool_name, "Bash");
        assert_eq!(tcs[0].category, "ci_polling");
        assert_eq!(tcs[0].timestamp_ms, 1000);
        assert_eq!(tcs[0].duration_ms, Some(4500));
        assert_eq!(tcs[0].input_bytes, 20);
        assert_eq!(tcs[0].output_bytes, 128);
        assert!(tcs[0].is_error);
        assert!(tcs[0].is_ci_poll);
    }

    #[test]
    fn replacing_a_session_removes_it_when_nothing_is_left() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let session = |id: &str| SessionRecord {
            session_key: format!("dev:codex:{id}"),
            device_id: "dev".into(),
            source: "codex".into(),
            native_id: id.into(),
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: None,
            org: None,
            project: None,
            repo: None,
            started_at_ms: 1000,
            ended_at_ms: 1000,
            duration_active_ms: 0,
            total_cost_usd: 2.0,
            is_local_model: false,
            raw_extra_json: None,
            work_mode: None,
            user_prompts: 0,
        };
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![session("empty"), session("kept")],
                ..Default::default()
            })
            .unwrap();
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![session("kept")],
                replace_sessions: vec!["dev:codex:empty".into(), "dev:codex:kept".into()],
                ..Default::default()
            })
            .unwrap();
        let left: String = store
            .conn()
            .query_row("SELECT group_concat(native_id) FROM sessions", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(left, "kept");
    }

    #[test]
    fn recompute_session_rollups_computes_cost_bounds_and_active_duration() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let make_turn = |tid: &str, ts: i64, cost: f64| TurnRecord {
            session_key: "dev:claude:s2".into(),
            turn_id: tid.into(),
            parent_turn_id: None,
            model: "model-a".into(),
            timestamp_ms: ts,
            cwd: None,
            tokens: TokenCounts {
                input: 10,
                output: 5,
                ..Default::default()
            },
            cost_usd: cost,
            is_unpriced: false,
            duration_ms: None,
            is_sidechain: false,
            request_key: None,
        };
        let batch = ParseBatch {
            cursor: None,
            sessions: vec![SessionRecord {
                session_key: "dev:claude:s2".into(),
                device_id: "dev".into(),
                source: "claude".into(),
                native_id: "s2".into(),
                parent_session_key: None,
                title_redacted: None,
                cwd_primary: None,
                org: None,
                project: None,
                repo: None,
                started_at_ms: 0,
                ended_at_ms: 0,
                duration_active_ms: 0,
                total_cost_usd: 0.0,
                is_local_model: false,
                raw_extra_json: None,
                work_mode: None,
                user_prompts: 0,
            }],
            // Gap between 60s and 2000s exceeds 900s cap, so active duration is 59s + 30s = 89s.
            turns: vec![
                make_turn("t0", 0, 0.1),
                make_turn("t1", 1_000, 0.2),
                make_turn("t2", 60_000, 0.3),
                make_turn("t3", 2_000_000, 0.4),
                make_turn("t4", 2_030_000, 0.5),
            ],
            tool_calls: vec![],
            replace_sessions: vec![],
        };
        store.upsert_parse_batch(&batch).unwrap();
        store
            .recompute_session_rollups(&["dev:claude:s2".into()])
            .unwrap();

        let s = store.list_sessions(Some("dev")).unwrap().remove(0);
        assert!((s.total_cost_usd - 1.5).abs() < 1e-9);
        assert_eq!(s.started_at_ms, 1_000);
        assert_eq!(s.ended_at_ms, 2_030_000);
        assert_eq!(s.duration_active_ms, 89_000);
    }
}
