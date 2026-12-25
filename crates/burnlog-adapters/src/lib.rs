//! SourceAdapter trait, incremental cursor helpers, and parallel rayon indexer.

pub mod antigravity;
pub mod classify;
pub mod claude;
pub mod codex;
pub mod copilot;
pub mod gemini;
pub mod lmstudio;
pub mod opencode;
pub mod protobuf;

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use anyhow::Result;
use burnlog_core::{DiscoveryRoots, FileCursor, IndexStore, ParseBatch};
use burnlog_pricing::PricingResolver;
use rayon::prelude::*;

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
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);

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
    pub sessions_touched: usize,
    pub turns_written: usize,
    pub tool_calls_written: usize,
    pub elapsed_ms: u64,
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
    let t0 = Instant::now();
    let profile = std::env::var("BURNLOG_PROFILE").is_ok();
    let only = std::env::var("BURNLOG_ADAPTER").ok();
    let adapters = default_adapters();
    let mut stats = IndexStats::default();
    let mut touched_sessions = std::collections::HashSet::new();

    for adapter in &adapters {
        if let Some(ref f) = only
            && f != adapter.id()
        {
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
        let batches: Vec<ParseBatch> = targets
            .par_iter()
            .filter_map(|target| {
                let key = target.path.to_string_lossy();
                let cur = cursors.get(key.as_ref());
                match adapter.parse_incremental(target, cur, pricing, ctx) {
                    Ok(Some(b)) => Some(b),
                    Ok(None) | Err(_) => None,
                }
            })
            .collect();
        let parse_ms = parse_t0.elapsed().as_millis();

        let write_t0 = Instant::now();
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
        }
        if profile {
            eprintln!(
                "[profile] {:<12} files={:>6} updated={:>6} parse={}ms write={}ms total={}ms",
                adapter.id(),
                targets.len(),
                batches.len(),
                parse_ms,
                write_t0.elapsed().as_millis(),
                a0.elapsed().as_millis()
            );
        }
    }

    let touched_vec: Vec<String> = touched_sessions.into_iter().collect();
    stats.sessions_touched = touched_vec.len();
    if !touched_vec.is_empty() {
        store.recompute_session_rollups(&touched_vec)?;
    }
    stats.elapsed_ms = t0.elapsed().as_millis() as u64;
    Ok(stats)
}
