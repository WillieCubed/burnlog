//! SQLite WAL index store and safe read-only opener for external agent databases.

mod read;
mod schema;
mod write;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};

use crate::paths::ensure_parent_dir;

pub use schema::SCHEMA_VERSION;

/// Current UTC timestamp in milliseconds since Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Build an immutable read-only SQLite URI with RFC 3986 escaping for URI delimiters.
pub(crate) fn sqlite_immutable_uri(path: &Path) -> String {
    let encoded = path
        .to_string_lossy()
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    format!("file:{encoded}?mode=ro&immutable=1")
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
    let uri = sqlite_immutable_uri(path);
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
    pub(crate) conn: Connection,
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
        schema::init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Make every query on this store fail with `SQLITE_INTERRUPT` once `cancelled` is set.
    ///
    /// SQLite's own interrupt only stops statements that are already running. A report runs several
    /// in a row, so the flag has to stop the later ones as well.
    pub fn stop_when(&self, cancelled: Arc<AtomicBool>) {
        // About a millisecond of SQLite work between checks.
        const OPS_BETWEEN_CHECKS: i32 = 10_000;
        self.conn.progress_handler(
            OPS_BETWEEN_CHECKS,
            Some(move || cancelled.load(Ordering::Relaxed)),
        );
    }

    /// Access the underlying `rusqlite::Connection` for analytical queries.
    pub fn conn(&self) -> &Connection {
        &self.conn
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
    use crate::model::{
        FileCursor, GitOutcome, OutcomeRecord, ParseBatch, SessionRecord, TokenCounts, TurnRecord,
    };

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
                work_mode: Some("interactive".into()),
                user_prompts: 4,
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
        let sessions = store.list_sessions(Some("dev")).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].work_mode.as_deref(), Some("interactive"));
        assert_eq!(sessions[0].user_prompts, 4);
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

    #[test]
    fn v1_to_v2_migration_is_idempotent_and_outcomes_roundtrip() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "burnlog-v1-v2-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let db_path = tmp_dir.join("v1.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO schema_meta (key, value) VALUES ('schema_version', '1');
                 CREATE TABLE sessions (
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
                 CREATE TABLE turns (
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
                 INSERT INTO sessions (
                     session_key, device_id, source, native_id, started_at_ms, ended_at_ms
                 ) VALUES ('dev:claude:legacy', 'dev', 'claude', 'legacy', 1000, 2000);",
            )
            .unwrap();
        }

        // Open twice to prove migration is idempotent.
        {
            let store = IndexStore::open(&db_path).unwrap();
            let version: String = store
                .conn()
                .query_row(
                    "SELECT value FROM schema_meta WHERE key = 'schema_version'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(version, "3");
            let sessions = store.list_sessions(None).unwrap();
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].work_mode, None);
            assert_eq!(sessions[0].user_prompts, 0);
            let mut stmt = store
                .conn()
                .prepare("PRAGMA table_info(tool_calls)")
                .unwrap();
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert!(cols.iter().any(|c| c == "program"));
        }

        let store = IndexStore::open(&db_path).unwrap();
        let outcome = OutcomeRecord {
            id: "out-1".into(),
            project_key: "org-a/app".into(),
            kind: "pr_merged".into(),
            title: "Ship schema v2".into(),
            occurred_ms: 5000,
            count: 2,
            source: "manual".into(),
            metadata: Some(r#"{"ref":"1"}"#.into()),
        };
        store.insert_outcome(&outcome).unwrap();
        // Upsert with updated title and count.
        let updated = OutcomeRecord {
            title: "Ship schema v2 final".into(),
            count: 3,
            ..outcome.clone()
        };
        store.insert_outcome(&updated).unwrap();

        let all = store.list_outcomes(None, None, None).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0], updated);
        assert_eq!(
            store
                .list_outcomes(Some("org-a/app"), Some(4000), Some(6000))
                .unwrap()
                .len(),
            1
        );
        assert!(
            store
                .list_outcomes(Some("org-b/other"), None, None)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .list_outcomes(Some("org-a/app"), Some(6000), None)
                .unwrap()
                .is_empty()
        );
        assert!(store.delete_outcome("out-1").unwrap());
        assert!(!store.delete_outcome("out-1").unwrap());
        assert!(store.list_outcomes(None, None, None).unwrap().is_empty());
        drop(store);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn sqlite_immutable_uri_escapes_hash_question_and_percent() {
        let path = Path::new("/tmp/dir #1/query?100%.db");
        assert_eq!(
            sqlite_immutable_uri(path),
            "file:/tmp/dir %231/query%3F100%25.db?mode=ro&immutable=1"
        );
    }

    #[test]
    fn open_readonly_sqlite_handles_hash_in_filename() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "burnlog-uri-hash-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let db_path = tmp_dir.join("agent#1?v%2.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (7);")
                .unwrap();
        }
        let uri = sqlite_immutable_uri(&db_path);
        let conn = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        let val: i64 = conn.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(val, 7);
        drop(conn);
        let ro = open_readonly_sqlite(&db_path).unwrap();
        let val2: i64 = ro.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(val2, 7);
        drop(ro);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn reopening_and_rescanning_unchanged_git_history_does_not_write_the_index() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "burnlog-noop-write-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let db_path = tmp_dir.join("index.db");
        let mut outcome = GitOutcome {
            repo_root: "/workspace/org-a/repo-a".into(),
            commit_sha: "abc123".into(),
            author_time_ms: 1_000,
            insertions: 5,
            deletions: 2,
            files_changed: 1,
            pr_number: Some(7),
            pr_merged_at_ms: None,
            ci_passed: None,
        };
        let mut first = IndexStore::open(&db_path).unwrap();
        first
            .upsert_git_outcomes(std::slice::from_ref(&outcome))
            .unwrap();
        // SQLite changes this value for one connection only when another connection commits.
        let version = |store: &IndexStore| -> i64 {
            store
                .conn()
                .query_row("PRAGMA data_version", [], |r| r.get(0))
                .unwrap()
        };
        let before = version(&first);

        let mut second = IndexStore::open(&db_path).unwrap();
        // A plain rescan does not know the PR number, and the stored one must survive it.
        outcome.pr_number = None;
        second
            .upsert_git_outcomes(std::slice::from_ref(&outcome))
            .unwrap();
        assert_eq!(version(&first), before);

        outcome.insertions = 6;
        second.upsert_git_outcomes(&[outcome]).unwrap();
        assert_ne!(version(&first), before);
        assert_eq!(
            first.load_cached_pr_numbers().unwrap().get("abc123"),
            Some(&7)
        );

        drop(first);
        drop(second);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
