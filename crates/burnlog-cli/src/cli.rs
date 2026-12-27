use std::path::PathBuf;

use burnlog_analytics::QueryFilter;
use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum OutputFormat {
    Table,
    Json,
    Csv,
}

#[derive(Debug, Parser)]
#[command(
    name = "burnlog",
    version = burnlog_core::VERSION,
    about = "Token spend, active hours, context bloat, and ROI profiler for AI coding agents"
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Commands,
}

#[derive(Debug, Args, Clone)]
pub(crate) struct FilterArgs {
    /// Include sessions on or after this date (UTC, YYYY-MM-DD)
    #[arg(long)]
    pub(crate) since: Option<String>,
    /// Include sessions on or before this date (UTC, YYYY-MM-DD)
    #[arg(long)]
    pub(crate) until: Option<String>,
    /// Restrict query to a single device ID
    #[arg(long)]
    pub(crate) device: Option<String>,
    /// Restrict query to a single harness (e.g. claude, codex, antigravity, gemini, copilot, opencode, lmstudio)
    #[arg(long)]
    pub(crate) source: Option<String>,
    /// Filter turns by case-insensitive model substring
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Include legacy or malformed sessions that have no timestamp
    #[arg(long)]
    pub(crate) include_undated: bool,
    /// Skip incremental log refresh and query the existing SQLite index
    #[arg(long)]
    pub(crate) no_refresh: bool,
    /// Output format (table, json, or csv)
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub(crate) format: OutputFormat,
}

#[derive(Debug, Args, Clone)]
pub(crate) struct RollupArgs {
    /// Subscription plan name from pricing.toml for utilization tracking
    #[arg(long)]
    pub(crate) plan: Option<String>,
    /// Split every row by model
    #[arg(long)]
    pub(crate) breakdown: bool,
    #[command(flatten)]
    pub(crate) filter: FilterArgs,
}

impl FilterArgs {
    pub(crate) fn to_filter(&self) -> QueryFilter {
        QueryFilter {
            since: self.since.clone(),
            until: self.until.clone(),
            device: self.device.clone(),
            source: self.source.clone(),
            model: self.model.clone(),
            include_undated: self.include_undated,
        }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum Commands {
    /// Daily token spend and session rollup
    Daily(RollupArgs),
    /// ISO-week token spend and session rollup
    Weekly(RollupArgs),
    /// Monthly token spend and session rollup
    Monthly(RollupArgs),
    /// Per-session token spend ranked by cost
    Session(RollupArgs),
    /// Spend, tokens, and turns by model
    Models(FilterArgs),
    /// 5-hour billing window rollups and burn-rate projections
    Blocks(FilterArgs),
    /// Org, project (product), folder (repo), or label attribution report
    Report {
        /// Grouping level: org, project (or product), folder (or repo), or label
        #[arg(long, alias = "by", default_value = "org")]
        level: String,
        #[arg(long)]
        manifest: Option<PathBuf>,
        #[command(flatten)]
        filter: FilterArgs,
    },
    /// Top most expensive sessions with project attribution
    Top {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        manifest: Option<PathBuf>,
        #[command(flatten)]
        filter: FilterArgs,
    },
    /// Spend in one session, split by the messages you sent
    Messages {
        /// Session key from `burnlog top`, or the harness's own session ID
        session: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        no_refresh: bool,
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
    /// Active wall-clock hours, session-hours, concurrency, and $/hr
    Hours {
        /// Idle bridge gap in minutes (defaults to `time.idle_minutes` in rules.toml, or 15)
        #[arg(long)]
        gap_minutes: Option<i64>,
        #[command(flatten)]
        filter: FilterArgs,
    },
    /// Tool-call spend, errors, durations, payload sizes, and waste
    Tools {
        /// List the most expensive shell programs not matched by any rule
        #[arg(long)]
        other: bool,
        #[command(flatten)]
        filter: FilterArgs,
    },
    /// Cost of resending each tool's output on later turns
    Bloat {
        #[arg(long, default_value_t = 15)]
        limit: usize,
        #[command(flatten)]
        filter: FilterArgs,
    },
    /// Outcome-normalized spend joined with local git commits and optional merged PRs
    Roi {
        #[arg(long)]
        with_prs: bool,
        #[arg(long)]
        manifest: Option<PathBuf>,
        #[command(flatten)]
        filter: FilterArgs,
    },
    /// Detect CI polling loops, oversized images, unpriced models, and retention risks
    Audit {
        #[arg(long)]
        no_refresh: bool,
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
    /// Launch the embedded local web UI bound strictly to 127.0.0.1
    Ui {
        #[arg(long, default_value_t = 4319)]
        port: u16,
        #[arg(long)]
        no_open: bool,
    },
    /// Ultra-fast statusline summary read straight from SQLite
    Statusline {
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
    /// Force an incremental index refresh and print timing stats
    Refresh,
    /// Export zero-prompt burnlog-bundle-v1 zstd archive to stdout or a file
    Export {
        #[arg(long, default_value_t = 0)]
        since_cursor: i64,
        #[arg(long, default_value = "bundle")]
        format: String,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Multi-device sync over SSH, shared folders, or S3/R2
    Sync {
        #[command(subcommand)]
        action: SyncCmd,
    },
    /// Initialize starter projects.toml and devices.toml in the config directory
    Init {
        #[arg(long)]
        force: bool,
    },
    /// Interactively group unmapped folders into projects.toml
    Group {
        #[arg(long)]
        manifest: Option<PathBuf>,
        #[arg(long)]
        no_refresh: bool,
    },
    /// Inspect harness log folders, unpriced models, retention settings, peers, and SQLite health
    Doctor,
    /// Manage bundled/cached model pricing snapshots
    Pricing {
        #[command(subcommand)]
        action: PricingCmd,
    },
    /// Track local non-git deliverables and outcomes
    Outcome {
        #[command(subcommand)]
        action: OutcomeCmd,
    },
    /// Import non-coding AI exports (ChatGPT, Claude web/desktop, Ollama) without prompt text
    Import {
        #[arg(long, value_enum)]
        format: ImportFormat,
        #[arg(long)]
        path: PathBuf,
    },
    /// Inspect, test, preview, and validate grouping rules in rules.toml
    Rules {
        #[command(subcommand)]
        action: Option<RulesCmd>,
    },
    /// Attach, list, or remove custom labels stored in rules.toml
    Label {
        /// Label name to create or update
        name: Option<String>,
        /// Match sessions whose folder is inside this path
        #[arg(long = "folder")]
        folders: Vec<String>,
        /// Match sessions whose title contains this text
        #[arg(long = "title")]
        titles: Vec<String>,
        /// Match sessions by session key or native ID prefix
        #[arg(long = "session")]
        sessions: Vec<String>,
        /// List configured labels
        #[arg(long)]
        list: bool,
        /// Remove a label by name
        #[arg(long)]
        remove: Option<String>,
        /// Optional rules file path (defaults to ~/.config/burnlog/rules.toml)
        #[arg(long)]
        file: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum RulesCmd {
    /// List active user and built-in rules
    List {
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
    /// Show which category and rule match a shell command or tool name
    Test {
        /// Shell command or tool name to classify
        input: String,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Show spend gained or lost per category under rules.toml compared to defaults
    Preview {
        #[arg(long)]
        file: Option<PathBuf>,
        #[command(flatten)]
        filter: FilterArgs,
    },
    /// Report configuration issues, shadowed rules, and rules matching nothing in the index
    Check {
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        no_refresh: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum ImportFormat {
    Chatgpt,
    ClaudeExport,
    Ollama,
}

#[derive(Debug, Subcommand)]
pub(crate) enum OutcomeCmd {
    /// Record a local non-git deliverable or outcome for a project
    Add {
        /// Project key (typically org/repo)
        #[arg(long)]
        project: String,
        /// Outcome kind (e.g. doc, design, campaign, deck, memo)
        #[arg(long)]
        kind: String,
        /// Short deliverable title
        #[arg(long)]
        title: String,
        /// Number of deliverables represented by this entry
        #[arg(long, default_value_t = 1)]
        count: u64,
        /// Optional UTC date (YYYY-MM-DD); defaults to today
        #[arg(long)]
        date: Option<String>,
    },
    /// List recorded non-git deliverables and outcomes
    List {
        /// Filter to a single project key
        #[arg(long)]
        project: Option<String>,
        /// Include outcomes on or after this UTC date (YYYY-MM-DD)
        #[arg(long)]
        since: Option<String>,
        /// Include outcomes on or before this UTC date (YYYY-MM-DD)
        #[arg(long)]
        until: Option<String>,
        /// Output format (table, json, or csv)
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
    /// Remove a recorded outcome by its ID
    Remove {
        /// Outcome ID shown by `burnlog outcome list`
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum SyncCmd {
    /// Push local burnlog-bundle-v1 archive to a shared folder or S3/R2 bucket
    Push {
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        s3: Option<String>,
        #[arg(long, default_value_t = 0)]
        since_cursor: i64,
    },
    /// Pull peer archives from SSH, a shared folder, or S3/R2
    Pull {
        #[arg(long)]
        peer: Option<String>,
        #[arg(long)]
        remote_bin: Option<String>,
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        s3: Option<String>,
        #[arg(long)]
        peer_id: Option<String>,
        #[arg(long, default_value_t = 0)]
        since_cursor: i64,
    },
    /// Import legacy Python v0.3.0 ccusage.json and meta.json cache files
    ImportLegacy {
        #[arg(long)]
        device: String,
        #[arg(long)]
        ccusage: PathBuf,
        #[arg(long)]
        meta: PathBuf,
    },
    /// Show sync peer checkpoints
    Peers,
}

#[derive(Debug, Subcommand)]
pub(crate) enum PricingCmd {
    /// Fetch fresh LiteLLM and models.dev pricing snapshots into the local cache
    Update {
        /// Recompute stored turn costs and session rollups using the updated pricing cache
        #[arg(long)]
        reprice: bool,
    },
    /// List known model prices (optionally filtered by substring)
    List {
        #[arg(long)]
        filter: Option<String>,
        #[arg(long, default_value_t = 40)]
        limit: usize,
    },
    /// Show pricing details for a single model identifier
    Show { model: String },
}
