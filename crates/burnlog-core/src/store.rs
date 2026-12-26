//! SQLite WAL index store and safe read-only opener for external agent databases.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, params};

use crate::model::{
    FileCursor, GitOutcome, ParseBatch, SessionRecord, SyncPeer, TokenCounts, ToolCallRecord,
    TurnRecord,
};
use crate::paths::ensure_parent_dir;

pub const SCHEMA_VERSION: u32 = 1;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS schema_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS files_state (
    source         TEXT NOT NULL,
    path           TEXT NOT NULL,
    size_bytes     INTEGER NOT NULL,
    mtime_ns       INTEGER NOT NULL,
    byte_offset    INTEGER NOT NULL,
    parser_version INTEGER NOT NULL,
    blake3_head    BLOB NOT NULL,
    updated_at_ms  INTEGER NOT NULL,
    PRIMARY KEY (source, path)
);

CREATE TABLE IF NOT EXISTS sessions (
    session_key        TEXT PRIMARY KEY,
    device_id          TEXT NOT NULL,
    source             TEXT NOT NULL,
    native_id          TEXT NOT NULL,
    parent_session_key TEXT,
    title_redacted     TEXT,
    cwd_primary        TEXT,
    org                TEXT,
    project            TEXT,
    repo               TEXT,
    started_at_ms      INTEGER NOT NULL,
    ended_at_ms        INTEGER NOT NULL,
    duration_active_ms INTEGER NOT NULL DEFAULT 0,
    total_cost_usd     REAL NOT NULL DEFAULT 0.0,
    is_local_model     INTEGER NOT NULL DEFAULT 0,
    raw_extra_json     TEXT
);
CREATE INDEX IF NOT EXISTS idx_sessions_device_started ON sessions(device_id, started_at_ms);
CREATE INDEX IF NOT EXISTS idx_sessions_org_project    ON sessions(org, project);
CREATE INDEX IF NOT EXISTS idx_sessions_source_native  ON sessions(source, native_id);

CREATE TABLE IF NOT EXISTS turns (
    session_key           TEXT NOT NULL,
    turn_id               TEXT NOT NULL,
    parent_turn_id        TEXT,
    model                 TEXT NOT NULL,
    timestamp_ms          INTEGER NOT NULL,
    cwd                   TEXT,
    input_tokens          INTEGER NOT NULL DEFAULT 0,
    output_tokens         INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens     INTEGER NOT NULL DEFAULT 0,
    cache_write_5m_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_1h_tokens INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens      INTEGER NOT NULL DEFAULT 0,
    cost_usd              REAL NOT NULL DEFAULT 0.0,
    is_unpriced           INTEGER NOT NULL DEFAULT 0,
    duration_ms           INTEGER,
    is_sidechain          INTEGER NOT NULL DEFAULT 0,
    request_key           TEXT,
    PRIMARY KEY (session_key, turn_id)
);
CREATE INDEX IF NOT EXISTS idx_turns_ts_model ON turns(timestamp_ms, model);
CREATE UNIQUE INDEX IF NOT EXISTS idx_turns_req_key
    ON turns(session_key, request_key)
    WHERE request_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS tool_calls (
    session_key         TEXT NOT NULL,
    turn_id             TEXT NOT NULL,
    call_id             TEXT NOT NULL,
    tool_name           TEXT NOT NULL,
    category            TEXT NOT NULL,
    timestamp_ms        INTEGER NOT NULL,
    duration_ms         INTEGER,
    input_bytes         INTEGER NOT NULL DEFAULT 0,
    output_bytes        INTEGER NOT NULL DEFAULT 0,
    image_bytes         INTEGER NOT NULL DEFAULT 0,
    est_injected_tokens INTEGER NOT NULL DEFAULT 0,
    is_error            INTEGER NOT NULL DEFAULT 0,
    is_ci_poll          INTEGER NOT NULL DEFAULT 0,
    is_ci_log           INTEGER NOT NULL DEFAULT 0,
    is_sleep_wait       INTEGER NOT NULL DEFAULT 0,
    git_commit_sha      TEXT,
    PRIMARY KEY (session_key, call_id)
);
CREATE INDEX IF NOT EXISTS idx_tool_calls_session_ts ON tool_calls(session_key, timestamp_ms);
CREATE INDEX IF NOT EXISTS idx_tool_calls_category   ON tool_calls(category);

CREATE TABLE IF NOT EXISTS sync_peers (
    device_id      TEXT NOT NULL,
    transport      TEXT NOT NULL,
    endpoint       TEXT NOT NULL,
    last_cursor    INTEGER NOT NULL DEFAULT 0,
    last_sync_ms   INTEGER NOT NULL DEFAULT 0,
    schema_version INTEGER NOT NULL DEFAULT 1,
    bundle_blake3  TEXT,
    PRIMARY KEY (device_id, transport, endpoint)
);

CREATE TABLE IF NOT EXISTS git_outcomes (
    repo_root      TEXT NOT NULL,
    commit_sha     TEXT NOT NULL,
    author_time_ms INTEGER NOT NULL,
    insertions     INTEGER NOT NULL DEFAULT 0,
    deletions      INTEGER NOT NULL DEFAULT 0,
    files_changed  INTEGER NOT NULL DEFAULT 0,
    pr_number      INTEGER,
    pr_merged_at_ms INTEGER,
    ci_passed      INTEGER,
    PRIMARY KEY (repo_root, commit_sha)
);
"#;

/// Current UTC timestamp in milliseconds since Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Open an external agent SQLite DB strictly read-only, falling back to immutable URI mode
/// so live IDEs and CLIs holding locks do not block indexing.
pub fn open_readonly_sqlite(path: &Path) -> Result<Connection> {
    let ro_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if let Ok(conn) = Connection::open_with_flags(path, ro_flags) {
        let _ = conn.busy_timeout(std::time::Duration::from_millis(500));
        if conn
            .query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))
            .is_ok()
        {
            return Ok(conn);
        }
    }
    let encoded = path
        .to_string_lossy()
        .replace('%', "%25")
        .replace('?', "%3F");
    let uri = format!("file:{encoded}?mode=ro&immutable=1");
    let uri_flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(uri, uri_flags).with_context(|| {
        format!(
            "failed to open external SQLite DB read-only: {}",
            path.display()
        )
    })
}

/// WAL-backed local SQLite index owned by `burnlog`.
pub struct IndexStore {
    conn: Connection,
}

impl IndexStore {
    /// Open or create the SQLite index at `path` in WAL mode.
    pub fn open(path: &Path) -> Result<Self> {
        ensure_parent_dir(path)
            .with_context(|| format!("failed to create parent directory for {}", path.display()))?;
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open index DB {}", path.display()))?;
        Self::init_conn(conn)
    }

    /// Open an in-memory SQLite index (for unit tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("failed to open in-memory index DB")?;
        Self::init_conn(conn)
    }

    /// Open an existing index strictly read-only for ultra-fast `statusline` queries.
    pub fn open_readonly(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("failed to open index DB read-only: {}", path.display()))?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(2000));
        Ok(Self { conn })
    }

    fn init_conn(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;
             PRAGMA temp_store=MEMORY;
             PRAGMA foreign_keys=OFF;",
        )
        .context("failed to apply SQLite WAL pragmas")?;
        conn.execute_batch(SCHEMA_SQL)
            .context("failed to initialize burnlog SQLite schema")?;
        conn.execute(
            "INSERT INTO schema_meta (key, value) VALUES ('schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SCHEMA_VERSION.to_string()],
        )?;
        Ok(Self { conn })
    }

    /// Access the underlying `rusqlite::Connection` for analytical queries.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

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
    pub fn list_cursors(
        &self,
        source: &str,
    ) -> Result<std::collections::HashMap<String, FileCursor>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT source, path, size_bytes, mtime_ns, byte_offset, parser_version, blake3_head
             FROM files_state WHERE source = ?1",
        )?;
        let mut map = std::collections::HashMap::new();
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
                    total_cost_usd, is_local_model, raw_extra_json
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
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
                    raw_extra_json = COALESCE(excluded.raw_extra_json, sessions.raw_extra_json)",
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

    /// Load previously discovered commit SHA to GitHub PR number mappings from `git_outcomes`.
    pub fn load_cached_pr_numbers(&self) -> Result<std::collections::HashMap<String, u64>> {
        let mut stmt = self.conn.prepare(
            "SELECT commit_sha, pr_number FROM git_outcomes WHERE pr_number IS NOT NULL",
        )?;
        let mut out = std::collections::HashMap::new();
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

    /// Fetch session records (optionally filtered by `device_id`).
    pub fn list_sessions(&self, device_filter: Option<&str>) -> Result<Vec<SessionRecord>> {
        let sql = if device_filter.is_some() {
            "SELECT session_key, device_id, source, native_id, parent_session_key, title_redacted,
                    cwd_primary, org, project, repo, started_at_ms, ended_at_ms,
                    duration_active_ms, total_cost_usd, is_local_model, raw_extra_json
             FROM sessions WHERE device_id = ?1 ORDER BY started_at_ms DESC"
        } else {
            "SELECT session_key, device_id, source, native_id, parent_session_key, title_redacted,
                    cwd_primary, org, project, repo, started_at_ms, ended_at_ms,
                    duration_active_ms, total_cost_usd, is_local_model, raw_extra_json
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
                    is_error, is_ci_poll, is_ci_log, is_sleep_wait, git_commit_sha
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
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Run `PRAGMA integrity_check` and return the result string.
    pub fn integrity_check(&self) -> Result<String> {
        let msg: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_roundtrip_and_dedup_request_key() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let batch = ParseBatch {
            cursor: Some(FileCursor {
                source: "claude".into(),
                path: "/workspace/org-a/repo-a/log.jsonl".into(),
                size_bytes: 120,
                mtime_ns: 42,
                byte_offset: 120,
                parser_version: 1,
                blake3_head: [7u8; 32],
            }),
            sessions: vec![SessionRecord {
                session_key: "dev:claude:s1".into(),
                device_id: "dev".into(),
                source: "claude".into(),
                native_id: "s1".into(),
                parent_session_key: None,
                title_redacted: None,
                cwd_primary: Some("~/Projects/org-a/repo-a".into()),
                org: None,
                project: None,
                repo: None,
                started_at_ms: 1000,
                ended_at_ms: 2000,
                duration_active_ms: 1000,
                total_cost_usd: 1.5,
                is_local_model: false,
                raw_extra_json: None,
            }],
            turns: vec![
                TurnRecord {
                    session_key: "dev:claude:s1".into(),
                    turn_id: "t1".into(),
                    parent_turn_id: None,
                    model: "model-a".into(),
                    timestamp_ms: 1000,
                    cwd: Some("~/Projects/org-a/repo-a".into()),
                    tokens: TokenCounts {
                        input: 100,
                        output: 50,
                        ..Default::default()
                    },
                    cost_usd: 0.5,
                    is_unpriced: false,
                    duration_ms: Some(1200),
                    is_sidechain: false,
                    request_key: Some("req-1".into()),
                },
                TurnRecord {
                    session_key: "dev:claude:s1".into(),
                    turn_id: "t1-stream-2".into(),
                    parent_turn_id: None,
                    model: "model-a".into(),
                    timestamp_ms: 1000,
                    cwd: Some("~/Projects/org-a/repo-a".into()),
                    tokens: TokenCounts {
                        input: 100,
                        output: 200,
                        ..Default::default()
                    },
                    cost_usd: 1.5,
                    is_unpriced: false,
                    duration_ms: Some(1200),
                    is_sidechain: false,
                    request_key: Some("req-1".into()),
                },
            ],
            tool_calls: vec![],
            replace_sessions: vec![],
        };
        store.upsert_parse_batch(&batch).unwrap();
        let turns = store.list_turns_for_session("dev:claude:s1").unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].tokens.output, 200);
        assert!((turns[0].cost_usd - 1.5).abs() < 1e-9);
        assert!(
            store
                .get_cursor("claude", "/workspace/org-a/repo-a/log.jsonl")
                .unwrap()
                .is_some()
        );
        assert_eq!(store.integrity_check().unwrap(), "ok");
    }
}
