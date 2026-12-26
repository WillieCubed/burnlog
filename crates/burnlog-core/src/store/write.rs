//! Write operations on `IndexStore`.

use anyhow::Result;
use rusqlite::params;

use crate::model::{GitOutcome, OutcomeRecord, ParseBatch, SyncPeer};

use super::{IndexStore, now_ms};

impl IndexStore {
    /// Persist a batch of parsed records and its file cursor inside one transaction.
    pub fn upsert_parse_batch(&mut self, batch: &ParseBatch) -> Result<()> {
        let tx = self.conn.transaction()?;
        Self::apply_batch_in_tx(&tx, batch)?;
        tx.commit()?;
        Ok(())
    }

    /// Persist many parse batches in a single transaction for maximum indexing throughput.
    pub fn upsert_parse_batches(&mut self, batches: &[ParseBatch]) -> Result<()> {
        if batches.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        for batch in batches {
            Self::apply_batch_in_tx(&tx, batch)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn apply_batch_in_tx(tx: &rusqlite::Transaction<'_>, batch: &ParseBatch) -> Result<()> {
        if !batch.replace_sessions.is_empty() {
            let mut del_turns = tx.prepare_cached("DELETE FROM turns WHERE session_key = ?1")?;
            let mut del_tools =
                tx.prepare_cached("DELETE FROM tool_calls WHERE session_key = ?1")?;
            for sk in &batch.replace_sessions {
                del_turns.execute(params![sk])?;
                del_tools.execute(params![sk])?;
            }
        }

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
                    is_error, is_ci_poll, is_ci_log, is_sleep_wait, git_commit_sha
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
                ON CONFLICT(session_key, call_id) DO UPDATE SET
                    duration_ms = COALESCE(excluded.duration_ms, tool_calls.duration_ms),
                    input_bytes = MAX(excluded.input_bytes, tool_calls.input_bytes),
                    output_bytes = MAX(excluded.output_bytes, tool_calls.output_bytes),
                    image_bytes = MAX(excluded.image_bytes, tool_calls.image_bytes),
                    est_injected_tokens = MAX(excluded.est_injected_tokens, tool_calls.est_injected_tokens),
                    is_error = MAX(excluded.is_error, tool_calls.is_error),
                    git_commit_sha = COALESCE(excluded.git_commit_sha, tool_calls.git_commit_sha)",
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

    /// Recompute `sessions.total_cost_usd`, `started_at_ms`, and `ended_at_ms` from `turns`
    /// for sessions touched by incremental appends (e.g. Claude subagents folded into parent).
    pub fn recompute_session_rollups(&mut self, session_keys: &[String]) -> Result<()> {
        if session_keys.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        let mut stmt = tx.prepare_cached(
            "UPDATE sessions SET
                total_cost_usd = COALESCE((SELECT SUM(cost_usd) FROM turns WHERE session_key = ?1), total_cost_usd),
                started_at_ms = COALESCE(
                    (SELECT MIN(timestamp_ms) FROM turns WHERE session_key = ?1 AND timestamp_ms > 0),
                    started_at_ms
                ),
                ended_at_ms = COALESCE(
                    (SELECT MAX(timestamp_ms) FROM turns WHERE session_key = ?1 AND timestamp_ms > 0),
                    ended_at_ms
                )
             WHERE session_key = ?1",
        )?;
        for sk in session_keys {
            stmt.execute(params![sk])?;
        }
        drop(stmt);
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
                ci_passed = COALESCE(excluded.ci_passed, git_outcomes.ci_passed)",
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
}
