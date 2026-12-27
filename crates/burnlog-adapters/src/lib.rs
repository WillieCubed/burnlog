//! SourceAdapter trait, incremental cursor helpers, and parallel rayon indexer.

pub mod antigravity;
pub mod classify;
pub mod claude;
pub mod codex;
pub mod copilot;
pub mod gemini;
pub mod lmstudio;
pub mod messages;
pub mod opencode;
pub mod protobuf;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use anyhow::Result;
use burnlog_core::{DiscoveryRoots, FileCursor, IndexStore, ParseBatch, RulesEngine, TokenCounts};
use burnlog_pricing::PricingResolver;
use rayon::prelude::*;

pub use messages::read_session_messages;

/// One discovered log file or SQLite DB target.
#[derive(Debug, Clone)]
pub struct SourceTarget {
    pub path: PathBuf,
    pub extra_hint: Option<String>,
}

/// Shared runtime metadata passed to adapters.
#[derive(Debug, Clone)]
pub struct AdapterContext {
    pub device_id: String,
    pub local_home: String,
}

/// Common trait implemented by all supported coding-agent log adapters.
pub trait SourceAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn discover(&self, roots: &DiscoveryRoots) -> Result<Vec<SourceTarget>>;
    fn parse_incremental(
        &self,
        target: &SourceTarget,
        cursor: Option<&FileCursor>,
        pricing: &PricingResolver,
        ctx: &AdapterContext,
    ) -> Result<Option<ParseBatch>>;

    /// Names the session a log belongs to, for agents that can split one session across logs.
    /// Rereading one of those logs replaces the session, so the indexer rereads the others too.
    fn session_group(&self, _target: &SourceTarget) -> Option<String> {
        None
    }

    /// Session titles keyed by native ID, for agents that keep titles outside their session logs.
    fn session_titles(&self, _roots: &DiscoveryRoots) -> HashMap<String, String> {
        HashMap::new()
    }
}

/// Title Claude Code gives every session it starts from a project, so it names nothing.
const PLACEHOLDER_TITLE: &str = "Local session (from a project)";

/// Collapse whitespace in a title the agent app saved, and drop titles that carry no name.
pub(crate) fn clean_title(raw: &str) -> Option<String> {
    let title = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!title.is_empty() && title != PLACEHOLDER_TITLE).then_some(title)
}

/// Load `(native ID, title)` rows from an agent's own SQLite file. Titles are optional, so an
/// absent file or an older schema yields none.
pub(crate) fn load_titles(db_path: &Path, sql: &str) -> HashMap<String, String> {
    let read = || -> Result<HashMap<String, String>> {
        let conn = burnlog_core::open_readonly_sqlite(db_path)?;
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        Ok(rows
            .flatten()
            .filter_map(|(id, raw)| Some((id, clean_title(&raw)?)))
            .collect())
    };
    if db_path.is_file() {
        read().unwrap_or_default()
    } else {
        HashMap::new()
    }
}

/// Metadata check outcome determining whether to skip, append, or reparse a target.
#[derive(Debug, Clone)]
pub struct FileCheck {
    pub size_bytes: u64,
    pub mtime_ns: i64,
    pub blake3_head: [u8; 32],
    pub append_from: u64,
}

/// Check file metadata and head BLAKE3 hash against `cursor`.
/// Returns `Ok(None)` when the file is completely unchanged since the last run.
pub fn check_file_cursor(
    _source: &str,
    path: &Path,
    cursor: Option<&FileCursor>,
    parser_version: u32,
) -> Result<Option<FileCheck>> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return Ok(None),
    };
    let size_bytes = meta.len();
    let mtime_ns = meta_mtime_ns(&meta);

    if let Some(cur) = cursor
        && cur.parser_version == parser_version
        && cur.size_bytes == size_bytes
        && cur.mtime_ns == mtime_ns
    {
        return Ok(None);
    }

    let head = blake3_head(path)?;
    let append_from = match cursor {
        Some(cur)
            if cur.parser_version == parser_version
                && size_bytes > cur.size_bytes
                && cur.byte_offset > 0
                && cur.byte_offset <= size_bytes
                && cur.blake3_head == head =>
        {
            cur.byte_offset
        }
        _ => 0,
    };
    Ok(Some(FileCheck {
        size_bytes,
        mtime_ns,
        blake3_head: head,
        append_from,
    }))
}

fn meta_mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

fn wal_sibling_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

/// Check SQLite DB metadata including its `-wal` sibling so WAL-mode writes trigger
/// reparsing before a checkpoint updates the main database file.
pub fn check_sqlite_cursor(
    _source: &str,
    path: &Path,
    cursor: Option<&FileCursor>,
    parser_version: u32,
) -> Result<Option<FileCheck>> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return Ok(None),
    };
    let mut size_bytes = meta.len();
    let mut mtime_ns = meta_mtime_ns(&meta);
    if let Ok(wal_meta) = std::fs::metadata(wal_sibling_path(path)) {
        size_bytes = size_bytes.saturating_add(wal_meta.len());
        mtime_ns = mtime_ns.max(meta_mtime_ns(&wal_meta));
    }

    if let Some(cur) = cursor
        && cur.parser_version == parser_version
        && cur.size_bytes == size_bytes
        && cur.mtime_ns == mtime_ns
    {
        return Ok(None);
    }

    let head = blake3_head(path)?;
    Ok(Some(FileCheck {
        size_bytes,
        mtime_ns,
        blake3_head: head,
        append_from: 0,
    }))
}

fn blake3_head(path: &Path) -> Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut buf = [0u8; 4096];
    let n = file.read(&mut buf)?;
    Ok(*blake3::hash(&buf[..n]).as_bytes())
}

/// Open a plain or `.zst`-compressed file as a buffered reader starting at `offset` (plain only).
pub fn open_buffered_reader(path: &Path, offset: u64) -> Result<Box<dyn std::io::BufRead>> {
    let mut file = File::open(path)?;
    if path.to_string_lossy().ends_with(".zst") {
        let dec = zstd::stream::read::Decoder::new(file)?;
        Ok(Box::new(BufReader::with_capacity(64 * 1024, dec)))
    } else {
        if offset > 0 {
            file.seek(SeekFrom::Start(offset))?;
        }
        Ok(Box::new(BufReader::with_capacity(64 * 1024, file)))
    }
}

/// Summary statistics emitted by `run_indexer`.
#[derive(Debug, Clone, Default)]
pub struct IndexStats {
    pub files_discovered: usize,
    pub files_updated: usize,
    pub files_errored: usize,
    pub sessions_touched: usize,
    pub turns_written: usize,
    pub tool_calls_written: usize,
    pub elapsed_ms: u64,
}

/// Logs that were skipped as unchanged but share a session with a log that was just reread.
fn unread_logs_of_replaced_sessions<'a>(
    adapter: &dyn SourceAdapter,
    targets: &'a [SourceTarget],
    batches: &[ParseBatch],
) -> Vec<&'a SourceTarget> {
    let read: HashSet<&str> = batches
        .iter()
        .filter_map(|b| b.cursor.as_ref().map(|c| c.path.as_str()))
        .collect();
    let is_read = |t: &SourceTarget| read.contains(t.path.to_string_lossy().as_ref());
    let groups: HashSet<String> = targets
        .iter()
        .filter(|t| is_read(t))
        .filter_map(|t| adapter.session_group(t))
        .collect();
    if groups.is_empty() {
        return Vec::new();
    }
    targets
        .iter()
        .filter(|t| {
            !is_read(t)
                && adapter
                    .session_group(t)
                    .is_some_and(|g| groups.contains(&g))
        })
        .collect()
}

/// Instantiate all seven v1.0 adapters.
pub fn default_adapters() -> Vec<Box<dyn SourceAdapter>> {
    vec![
        Box::new(claude::ClaudeAdapter),
        Box::new(codex::CodexAdapter),
        Box::new(antigravity::AntigravityAdapter),
        Box::new(gemini::GeminiAdapter),
        Box::new(copilot::CopilotAdapter),
        Box::new(opencode::OpencodeAdapter),
        Box::new(lmstudio::LmStudioAdapter),
    ]
}

/// Run incremental parallel discovery and parsing across all adapters into `store`.
pub fn run_indexer(
    store: &mut IndexStore,
    roots: &DiscoveryRoots,
    pricing: &PricingResolver,
    ctx: &AdapterContext,
) -> Result<IndexStats> {
    let adapters = default_adapters();
    run_indexer_with_adapters(store, roots, pricing, ctx, &adapters, None)
}

/// Run incremental parallel discovery while honoring `[collect]` skips from `rules`.
pub fn run_indexer_with_rules(
    store: &mut IndexStore,
    roots: &DiscoveryRoots,
    pricing: &PricingResolver,
    ctx: &AdapterContext,
    rules: &RulesEngine,
) -> Result<IndexStats> {
    let adapters = default_adapters();
    run_indexer_with_adapters(store, roots, pricing, ctx, &adapters, Some(rules))
}

fn run_indexer_with_adapters(
    store: &mut IndexStore,
    roots: &DiscoveryRoots,
    pricing: &PricingResolver,
    ctx: &AdapterContext,
    adapters: &[Box<dyn SourceAdapter>],
    rules: Option<&RulesEngine>,
) -> Result<IndexStats> {
    let t0 = Instant::now();
    let profile = std::env::var("BURNLOG_PROFILE").is_ok();
    let only = std::env::var("BURNLOG_ADAPTER").ok();
    let mut stats = IndexStats::default();
    separate_reasoning_tokens(store, pricing)?;

    for adapter in adapters {
        if let Some(ref f) = only
            && f != adapter.id()
        {
            continue;
        }
        if rules.is_some_and(|r| r.should_skip_agent(adapter.id())) {
            continue;
        }
        let a0 = Instant::now();
        let mut targets = adapter.discover(roots)?;
        stats.files_discovered += targets.len();
        if targets.is_empty() {
            continue;
        }
        let cursors = store.list_cursors(adapter.id())?;
        // Only stat-sort largest-first on cold/mostly-new passes; sorting 10k+ cached
        // files on warm refreshes adds ~1s of redundant syscalls.
        if cursors.len() * 2 < targets.len() {
            targets.sort_by_cached_key(|t| {
                std::cmp::Reverse(std::fs::metadata(&t.path).map(|m| m.len()).unwrap_or(0))
            });
        }
        let parse_t0 = Instant::now();
        let errored = std::sync::atomic::AtomicUsize::new(0);
        let parse = |target: &SourceTarget, cur: Option<&FileCursor>| {
            adapter
                .parse_incremental(target, cur, pricing, ctx)
                .unwrap_or_else(|err| {
                    errored.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    eprintln!(
                        "[warn] {} failed to parse {}: {err:#}",
                        adapter.id(),
                        target.path.display()
                    );
                    None
                })
        };
        let mut batches: Vec<ParseBatch> = targets
            .par_iter()
            .filter_map(|target| parse(target, cursors.get(target.path.to_string_lossy().as_ref())))
            .collect();
        let unread = unread_logs_of_replaced_sessions(adapter.as_ref(), &targets, &batches);
        batches.par_extend(unread.par_iter().filter_map(|target| {
            // No parser has version 0, so the log is read again even though it has not changed.
            let mut cur = cursors.get(target.path.to_string_lossy().as_ref())?.clone();
            cur.parser_version = 0;
            parse(target, Some(&cur))
        }));
        if let Some(r) = rules
            && !r.skip_folders().is_empty()
        {
            for batch in &mut batches {
                let skipped: HashSet<String> = batch
                    .sessions
                    .iter()
                    .filter(|s| r.should_skip_folder(s.cwd_primary.as_deref()))
                    .map(|s| s.session_key.clone())
                    .collect();
                if !skipped.is_empty() {
                    batch.sessions.retain(|s| !skipped.contains(&s.session_key));
                    batch.turns.retain(|t| !skipped.contains(&t.session_key));
                    batch
                        .tool_calls
                        .retain(|tc| !skipped.contains(&tc.session_key));
                }
            }
        }
        let err_count = errored.into_inner();
        stats.files_errored += err_count;
        let parse_ms = parse_t0.elapsed().as_millis();

        let write_t0 = Instant::now();
        let mut touched_sessions = HashSet::new();
        if !batches.is_empty() {
            stats.files_updated += batches.len();
            for b in &batches {
                stats.turns_written += b.turns.len();
                stats.tool_calls_written += b.tool_calls.len();
                for s in &b.sessions {
                    touched_sessions.insert(s.session_key.clone());
                }
            }
            store.upsert_parse_batches(&batches)?;
            // Session totals are recomputed per agent. An interrupted refresh would otherwise
            // leave stale totals behind cursors that already say the logs are read.
            let touched: Vec<String> = touched_sessions.into_iter().collect();
            stats.sessions_touched += touched.len();
            store.recompute_session_rollups(&touched)?;
        }
        store.update_session_titles(
            &ctx.device_id,
            adapter.id(),
            &adapter.session_titles(roots),
        )?;
        if profile {
            eprintln!(
                "[profile] {:<12} files={:>6} updated={:>6} errored={:>4} parse={}ms write={}ms total={}ms",
                adapter.id(),
                targets.len(),
                batches.len(),
                err_count,
                parse_ms,
                write_t0.elapsed().as_millis(),
                a0.elapsed().as_millis()
            );
        }
    }

    stats.elapsed_ms = t0.elapsed().as_millis() as u64;
    Ok(stats)
}

/// Correct turns that an earlier version stored with reasoning tokens inside `output_tokens`,
/// which charged for them twice.
///
/// Claude Code deletes old transcripts, so reparsing cannot reach every affected turn. The
/// marker commits together with the corrected rows, so the correction applies exactly once.
fn separate_reasoning_tokens(store: &IndexStore, pricing: &PricingResolver) -> Result<()> {
    const MARKER: &str = "output_excludes_reasoning";
    let tx = store.conn().unchecked_transaction()?;
    // Writing the marker first takes the write lock before any row is read.
    let is_first_run = tx.execute(
        "INSERT INTO schema_meta (key, value) VALUES (?1, '1') ON CONFLICT(key) DO NOTHING",
        [MARKER],
    )? > 0;
    if !is_first_run {
        return Ok(());
    }
    {
        let mut select = tx.prepare(
            "SELECT t.rowid, t.model, t.input_tokens, t.output_tokens, t.cache_read_tokens,
                    t.cache_write_5m_tokens, t.cache_write_1h_tokens, t.reasoning_tokens,
                    t.cost_usd
             FROM turns t JOIN sessions s ON s.session_key = t.session_key
             WHERE s.source IN ('claude', 'codex')
               AND t.reasoning_tokens > 0 AND t.output_tokens >= t.reasoning_tokens",
        )?;
        let affected = select
            .query_map([], |r| {
                let count = |i| r.get::<_, i64>(i).map(|n| n.max(0) as u64);
                let reasoning = count(7)?;
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    TokenCounts {
                        input: count(2)?,
                        output: count(3)? - reasoning,
                        cache_read: count(4)?,
                        cache_write_5m: count(5)?,
                        cache_write_1h: count(6)?,
                        reasoning,
                    },
                    r.get::<_, f64>(8)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut update = tx.prepare(
            "UPDATE turns SET output_tokens = ?2, cost_usd = ?3, is_unpriced = ?4 WHERE rowid = ?1",
        )?;
        for (rowid, model, tokens, old_cost) in &affected {
            let (cost, unpriced) = pricing.reprice_cost(model, tokens, None, Some(*old_cost));
            update.execute((rowid, tokens.output as i64, cost, unpriced))?;
        }
    }
    tx.execute(
        "UPDATE sessions SET total_cost_usd =
             (SELECT SUM(cost_usd) FROM turns WHERE turns.session_key = sessions.session_key)
         WHERE source IN ('claude', 'codex')
           AND EXISTS (SELECT 1 FROM turns WHERE turns.session_key = sessions.session_key)",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::{SessionRecord, TokenCounts, TurnRecord, make_session_key};
    use burnlog_pricing::ModelPrice;
    use std::collections::BTreeMap;

    struct FailingAdapter;

    impl SourceAdapter for FailingAdapter {
        fn id(&self) -> &'static str {
            "failing-mock"
        }

        fn discover(&self, roots: &DiscoveryRoots) -> Result<Vec<SourceTarget>> {
            Ok(vec![SourceTarget {
                path: roots.home.join("broken.jsonl"),
                extra_hint: None,
            }])
        }

        fn parse_incremental(
            &self,
            _target: &SourceTarget,
            _cursor: Option<&FileCursor>,
            _pricing: &PricingResolver,
            _ctx: &AdapterContext,
        ) -> Result<Option<ParseBatch>> {
            anyhow::bail!("simulated parse failure")
        }
    }

    struct SingleSessionAdapter;

    impl SourceAdapter for SingleSessionAdapter {
        fn id(&self) -> &'static str {
            "single-mock"
        }

        fn discover(&self, roots: &DiscoveryRoots) -> Result<Vec<SourceTarget>> {
            Ok(vec![SourceTarget {
                path: roots.home.join("ok.jsonl"),
                extra_hint: None,
            }])
        }

        fn parse_incremental(
            &self,
            target: &SourceTarget,
            cursor: Option<&FileCursor>,
            _pricing: &PricingResolver,
            ctx: &AdapterContext,
        ) -> Result<Option<ParseBatch>> {
            if cursor.is_some() {
                return Ok(None);
            }
            let sk = make_session_key(&ctx.device_id, "single-mock", "s1");
            Ok(Some(ParseBatch {
                cursor: Some(FileCursor {
                    source: self.id().to_string(),
                    path: target.path.to_string_lossy().to_string(),
                    size_bytes: 10,
                    mtime_ns: 100,
                    byte_offset: 10,
                    parser_version: 1,
                    blake3_head: [0u8; 32],
                }),
                sessions: vec![SessionRecord {
                    session_key: sk.clone(),
                    device_id: ctx.device_id.clone(),
                    source: "single-mock".into(),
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
                    total_cost_usd: 0.5,
                    is_local_model: false,
                    raw_extra_json: None,
                    work_mode: None,
                    user_prompts: 1,
                }],
                turns: vec![TurnRecord {
                    session_key: sk,
                    turn_id: "t1".into(),
                    parent_turn_id: None,
                    model: "model-a".into(),
                    timestamp_ms: 1000,
                    cwd: None,
                    tokens: TokenCounts {
                        input: 10,
                        output: 5,
                        ..Default::default()
                    },
                    cost_usd: 0.5,
                    is_unpriced: false,
                    duration_ms: None,
                    is_sidechain: false,
                    request_key: None,
                }],
                tool_calls: Vec::new(),
                replace_sessions: Vec::new(),
            }))
        }
    }

    #[test]
    fn separates_reasoning_tokens_from_stored_turns_exactly_once() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };
        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(2.0),
                output_per_m: Some(10.0),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let target = SourceTarget {
            path: "/workspace/ok.jsonl".into(),
            extra_hint: None,
        };
        for source in ["claude", "gemini"] {
            let mut batch = SingleSessionAdapter
                .parse_incremental(&target, None, &pricing, &ctx)
                .unwrap()
                .unwrap();
            let key = make_session_key("dev", source, "s1");
            batch.sessions[0].session_key = key.clone();
            batch.sessions[0].source = source.into();
            batch.turns[0].session_key = key;
            batch.turns[0].tokens.output = 100;
            batch.turns[0].tokens.reasoning = 60;
            store.upsert_parse_batch(&batch).unwrap();
        }

        for _ in 0..2 {
            separate_reasoning_tokens(&store, &pricing).unwrap();
            let read = |key: &str| -> (i64, f64, f64) {
                store
                    .conn()
                    .query_row(
                        "SELECT t.output_tokens, t.cost_usd, s.total_cost_usd FROM turns t
                         JOIN sessions s ON s.session_key = t.session_key
                         WHERE t.session_key = ?1",
                        [key],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap()
            };
            let (output, cost, total) = read("dev:claude:s1");
            assert_eq!(output, 40);
            assert!((cost - 0.00102).abs() < 1e-12);
            assert_eq!(total, cost);
            assert_eq!(read("dev:gemini:s1"), (100, 0.5, 0.5));
        }
    }

    #[test]
    fn run_indexer_indexes_files_and_skips_unchanged_on_second_pass() {
        let dir = tempfile::tempdir().unwrap();
        let lm_dir = dir.path().join(".lmstudio/conversations");
        std::fs::create_dir_all(&lm_dir).unwrap();
        std::fs::write(
            lm_dir.join("chat-1.conversation.json"),
            r#"{"createdAt":1700000000000,"assistantLastMessagedAt":1700000005000,"tokenCount":500,"lastUsedModel":{"indexedModelIdentifier":"local-m1"},"messages":[{"role":"user"}]}"#,
        )
        .unwrap();

        let roots = DiscoveryRoots::under(dir.path());
        let mut store = IndexStore::open_in_memory().unwrap();
        let pricing = PricingResolver::from_models(BTreeMap::<String, ModelPrice>::new());
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: dir.path().to_string_lossy().to_string(),
        };

        let first = run_indexer(&mut store, &roots, &pricing, &ctx).unwrap();
        assert_eq!(first.files_discovered, 1);
        assert_eq!(first.files_updated, 1);
        assert_eq!(first.files_errored, 0);
        assert_eq!(first.sessions_touched, 1);
        assert_eq!(first.turns_written, 1);

        let second = run_indexer(&mut store, &roots, &pricing, &ctx).unwrap();
        assert_eq!(second.files_discovered, 1);
        assert_eq!(second.files_updated, 0);
        assert_eq!(second.files_errored, 0);
        assert_eq!(second.sessions_touched, 0);
    }

    #[test]
    fn titles_follow_renames_and_skip_placeholders() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join(".claude/projects/-workspace-repo-a");
        std::fs::create_dir_all(&project).unwrap();
        let log = project.join("s1.jsonl");
        let turn = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01Z","message":{"id":"m1","model":"model-a","usage":{"input_tokens":10,"output_tokens":5},"content":[]}}"#;
        // Pad past the 4 KiB head hash so the later writes are read as appends.
        let padding = format!(
            "{{\"type\":\"progress\",\"note\":\"{}\"}}",
            "x".repeat(4200)
        );
        let mut text =
            format!("{turn}\n{padding}\n{{\"type\":\"ai-title\",\"aiTitle\":\"First  name\"}}\n");
        std::fs::write(&log, &text).unwrap();

        let codex = dir.path().join(".codex");
        std::fs::create_dir_all(codex.join("sessions")).unwrap();
        let id = "00000000-0000-4000-8000-000000000001";
        std::fs::write(
            codex.join(format!("sessions/rollout-{id}.jsonl")),
            concat!(
                r#"{"timestamp":"2026-01-01T00:00:00Z","type":"turn_context","payload":{"model":"model-b"}}"#,
                "\n",
                r#"{"timestamp":"2026-01-01T00:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":10,"output_tokens":5},"last_token_usage":{"input_tokens":10,"output_tokens":5}}}}"#,
                "\n"
            ),
        )
        .unwrap();
        let state = rusqlite::Connection::open(codex.join("state_5.sqlite")).unwrap();
        state
            .execute_batch(&format!(
                "CREATE TABLE threads (id TEXT, name TEXT);
                 INSERT INTO threads VALUES ('{id}', 'Codex name'), ('other', NULL);"
            ))
            .unwrap();

        let roots = DiscoveryRoots::under(dir.path());
        let mut store = IndexStore::open_in_memory().unwrap();
        let pricing = PricingResolver::from_models(BTreeMap::new());
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: dir.path().to_string_lossy().to_string(),
        };
        let mut titles_after_refresh = || {
            run_indexer(&mut store, &roots, &pricing, &ctx).unwrap();
            let title = |key: &str| store.session_identity(key).unwrap().unwrap().title;
            (
                title("dev:claude:s1"),
                title(&format!("dev:codex:{id}")).unwrap(),
            )
        };
        let expect = |name: &str| (Some(name.to_string()), "Codex name".to_string());
        assert_eq!(titles_after_refresh(), expect("First name"));

        text.push_str("{\"type\":\"custom-title\",\"customTitle\":\"Renamed\"}\n");
        std::fs::write(&log, &text).unwrap();
        assert_eq!(titles_after_refresh(), expect("Renamed"));

        text.push_str(&format!(
            "{{\"type\":\"ai-title\",\"aiTitle\":\"{PLACEHOLDER_TITLE}\"}}\n"
        ));
        std::fs::write(&log, &text).unwrap();
        assert_eq!(titles_after_refresh(), expect("Renamed"));
    }

    #[test]
    fn run_indexer_tracks_adapter_errors_without_dropping_other_batches() {
        let dir = tempfile::tempdir().unwrap();
        let roots = DiscoveryRoots::under(dir.path());
        let mut store = IndexStore::open_in_memory().unwrap();
        let pricing = PricingResolver::from_models(BTreeMap::new());
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: dir.path().to_string_lossy().to_string(),
        };
        let adapters: Vec<Box<dyn SourceAdapter>> =
            vec![Box::new(FailingAdapter), Box::new(SingleSessionAdapter)];

        let stats =
            run_indexer_with_adapters(&mut store, &roots, &pricing, &ctx, &adapters, None).unwrap();
        assert_eq!(stats.files_discovered, 2);
        assert_eq!(stats.files_updated, 1);
        assert_eq!(stats.files_errored, 1);
        assert_eq!(stats.sessions_touched, 1);
        assert_eq!(stats.turns_written, 1);
    }
}
