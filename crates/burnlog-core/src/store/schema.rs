//! SQLite schema DDL and additive migrations.

use anyhow::{Context, Result};
use rusqlite::{Connection, params};

pub const SCHEMA_VERSION: u32 = 3;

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
    raw_extra_json     TEXT,
    work_mode          TEXT,
    user_prompts       INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_sessions_device_started ON sessions(device_id, started_at_ms);
CREATE INDEX IF NOT EXISTS idx_sessions_org_project    ON sessions(org, project);
CREATE INDEX IF NOT EXISTS idx_sessions_source_native  ON sessions(source, native_id);
CREATE INDEX IF NOT EXISTS idx_sessions_started        ON sessions(started_at_ms);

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
CREATE INDEX IF NOT EXISTS idx_turns_ts_model   ON turns(timestamp_ms, model);
CREATE INDEX IF NOT EXISTS idx_turns_session_ts ON turns(session_key, timestamp_ms);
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
    program             TEXT,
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
    repo_root       TEXT NOT NULL,
    commit_sha      TEXT NOT NULL,
    author_time_ms  INTEGER NOT NULL,
    insertions      INTEGER NOT NULL DEFAULT 0,
    deletions       INTEGER NOT NULL DEFAULT 0,
    files_changed   INTEGER NOT NULL DEFAULT 0,
    pr_number       INTEGER,
    pr_merged_at_ms INTEGER,
    ci_passed       INTEGER,
    PRIMARY KEY (repo_root, commit_sha)
);

CREATE TABLE IF NOT EXISTS outcomes (
    id          TEXT PRIMARY KEY,
    project_key TEXT NOT NULL,
    kind        TEXT NOT NULL,
    title       TEXT NOT NULL,
    occurred_ms INTEGER NOT NULL,
    count       INTEGER NOT NULL DEFAULT 1,
    source      TEXT NOT NULL,
    metadata    TEXT
);
CREATE INDEX IF NOT EXISTS idx_outcomes_project_ts ON outcomes(project_key, occurred_ms);
"#;

pub(crate) fn init_schema(conn: &Connection) -> Result<()> {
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
    migrate_v2(conn).context("failed to apply burnlog SQLite v2 migration")?;
    migrate_v3(conn).context("failed to apply burnlog SQLite v3 migration")?;
    // Opening a current index must not write to it, because the UI server treats any change to
    // the index file as new data and drops its cached responses.
    conn.execute(
        "INSERT INTO schema_meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value
         WHERE schema_meta.value IS NOT excluded.value",
        params![SCHEMA_VERSION.to_string()],
    )?;
    Ok(())
}

fn migrate_v2(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
    let cols: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !cols.iter().any(|c| c == "work_mode") {
        conn.execute("ALTER TABLE sessions ADD COLUMN work_mode TEXT", [])?;
    }
    if !cols.iter().any(|c| c == "user_prompts") {
        conn.execute(
            "ALTER TABLE sessions ADD COLUMN user_prompts INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_turns_session_ts ON turns(session_key, timestamp_ms);
         CREATE INDEX IF NOT EXISTS idx_sessions_started ON sessions(started_at_ms);
         CREATE TABLE IF NOT EXISTS outcomes (
             id          TEXT PRIMARY KEY,
             project_key TEXT NOT NULL,
             kind        TEXT NOT NULL,
             title       TEXT NOT NULL,
             occurred_ms INTEGER NOT NULL,
             count       INTEGER NOT NULL DEFAULT 1,
             source      TEXT NOT NULL,
             metadata    TEXT
         );
         CREATE INDEX IF NOT EXISTS idx_outcomes_project_ts ON outcomes(project_key, occurred_ms);",
    )?;
    Ok(())
}

fn migrate_v3(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("PRAGMA table_info(tool_calls)")?;
    let cols: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !cols.iter().any(|c| c == "program") {
        conn.execute("ALTER TABLE tool_calls ADD COLUMN program TEXT", [])?;
    }
    Ok(())
}
