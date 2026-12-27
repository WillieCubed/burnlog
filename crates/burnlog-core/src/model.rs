//! Canonical record types shared across indexing, analytics, sync, and UI.

use serde::{Deserialize, Serialize};

/// Token counts for a single model turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    pub input: u64,
    /// Excludes `reasoning`, which is priced separately.
    pub output: u64,
    pub cache_read: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
    pub reasoning: u64,
}

impl TokenCounts {
    /// Total tokens across all billing buckets.
    pub fn total(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write_5m)
            .saturating_add(self.cache_write_1h)
            .saturating_add(self.reasoning)
    }

    /// Context window tokens carried into this turn (input plus cache buckets).
    pub fn context_tokens(&self) -> u64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write_5m)
            .saturating_add(self.cache_write_1h)
    }

    /// Accumulate another turn's counts into this struct.
    pub fn add_assign(&mut self, other: &TokenCounts) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_write_5m = self.cache_write_5m.saturating_add(other.cache_write_5m);
        self.cache_write_1h = self.cache_write_1h.saturating_add(other.cache_write_1h);
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
    }

    /// Heuristic weight for proportional splitting when exact prices are unavailable.
    pub fn weight(&self) -> f64 {
        self.input as f64
            + self.output as f64 * 5.0
            + self.reasoning as f64 * 5.0
            + self.cache_write_5m as f64 * 1.25
            + self.cache_write_1h as f64 * 2.0
            + self.cache_read as f64 * 0.1
    }
}

/// Incremental file parsing cursor stored in `files_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileCursor {
    pub source: String,
    pub path: String,
    pub size_bytes: u64,
    pub mtime_ns: i64,
    pub byte_offset: u64,
    pub parser_version: u32,
    pub blake3_head: [u8; 32],
}

/// Normalized session metadata stored in `sessions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub session_key: String,
    pub device_id: String,
    pub source: String,
    pub native_id: String,
    pub parent_session_key: Option<String>,
    pub title_redacted: Option<String>,
    pub cwd_primary: Option<String>,
    pub org: Option<String>,
    pub project: Option<String>,
    pub repo: Option<String>,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub duration_active_ms: u64,
    pub total_cost_usd: f64,
    pub is_local_model: bool,
    pub raw_extra_json: Option<String>,
    #[serde(default)]
    pub work_mode: Option<String>,
    #[serde(default)]
    pub user_prompts: u64,
}

/// Normalized per-turn usage record stored in `turns`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnRecord {
    pub session_key: String,
    pub turn_id: String,
    pub parent_turn_id: Option<String>,
    pub model: String,
    pub timestamp_ms: i64,
    pub cwd: Option<String>,
    pub tokens: TokenCounts,
    pub cost_usd: f64,
    pub is_unpriced: bool,
    pub duration_ms: Option<u64>,
    pub is_sidechain: bool,
    pub request_key: Option<String>,
}

/// What a session key stands for, plus the title the agent app saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIdentity {
    pub device_id: String,
    pub source: String,
    pub native_id: String,
    pub title: Option<String>,
}

/// A message a person typed into a session. Read from the agent's log on demand, never stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserMessage {
    pub timestamp_ms: i64,
    pub text: String,
}

/// Normalized tool invocation stored in `tool_calls`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub session_key: String,
    pub turn_id: String,
    pub call_id: String,
    pub tool_name: String,
    pub category: String,
    pub timestamp_ms: i64,
    pub duration_ms: Option<u64>,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub image_bytes: u64,
    pub est_injected_tokens: u64,
    pub is_error: bool,
    pub is_ci_poll: bool,
    pub is_ci_log: bool,
    pub is_sleep_wait: bool,
    pub git_commit_sha: Option<String>,
    /// Extracted program name (and subcommand for allowlisted CLIs); never arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
}

/// Sync peer checkpoint stored in `sync_peers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPeer {
    pub device_id: String,
    pub transport: String,
    pub endpoint: String,
    pub last_cursor: i64,
    pub last_sync_ms: i64,
    pub schema_version: u32,
    pub bundle_blake3: Option<String>,
}

/// Git commit or merged PR outcome stored in `git_outcomes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitOutcome {
    pub repo_root: String,
    pub commit_sha: String,
    pub author_time_ms: i64,
    pub insertions: u64,
    pub deletions: u64,
    pub files_changed: u64,
    pub pr_number: Option<u64>,
    pub pr_merged_at_ms: Option<i64>,
    pub ci_passed: Option<bool>,
}

/// Generic tracked outcome record stored in `outcomes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeRecord {
    pub id: String,
    pub project_key: String,
    pub kind: String,
    pub title: String,
    pub occurred_ms: i64,
    pub count: u64,
    pub source: String,
    pub metadata: Option<String>,
}

/// Atomic batch emitted by a `SourceAdapter` for one file or DB target.
#[derive(Debug, Clone, Default)]
pub struct ParseBatch {
    pub cursor: Option<FileCursor>,
    pub sessions: Vec<SessionRecord>,
    pub turns: Vec<TurnRecord>,
    pub tool_calls: Vec<ToolCallRecord>,
    /// Optional session keys whose previous turns/tool_calls must be replaced on full reparse.
    pub replace_sessions: Vec<String>,
}

/// Canonical session key combining source and native ID without user PII.
pub fn make_session_key(device_id: &str, source: &str, native_id: &str) -> String {
    format!("{device_id}:{source}:{native_id}")
}

/// Cross-device deduplication key independent of device ID.
pub fn canonical_dedup_key(source: &str, native_id: &str) -> (String, String) {
    (source.to_string(), native_id.to_string())
}

/// Group an MCP tool call under its connector server name (`mcp:<server>`).
pub fn mcp_category(tool_name: &str) -> Option<String> {
    let rest = tool_name.strip_prefix("mcp__")?;
    let server = rest
        .split("__")
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if server.is_empty() {
        None
    } else {
        Some(format!("mcp:{server}"))
    }
}
