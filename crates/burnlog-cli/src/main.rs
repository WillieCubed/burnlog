use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};
use burnlog_adapters::{AdapterContext, run_indexer};
use burnlog_analytics::{
    QueryFilter, query_audit, query_bloat, query_blocks, query_hours, query_report, query_roi,
    query_rollup, query_statusline, query_tools, query_top,
};
use burnlog_attribution::ManifestResolver;
use burnlog_core::{
    BurnlogConfig, DevicesConfig, DiscoveryRoots, IndexStore, ProjectsManifest, config_dir, now_ms,
};
use burnlog_pricing::{PricingResolver, pricing_cache_path, update_pricing_cache};
use burnlog_sync::{
    export_bundle_zstd, import_legacy_v03, pull_folder, pull_s3_peer, pull_ssh, push_folder,
    push_s3,
};
use clap::{Args, Parser, Subcommand, ValueEnum};
use comfy_table::{Cell, ContentArrangement, Table, presets::UTF8_BORDERS_ONLY};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OutputFormat {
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
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Args, Clone)]
struct FilterArgs {
    #[arg(long)]
    since: Option<String>,
    #[arg(long)]
    until: Option<String>,
    #[arg(long)]
    device: Option<String>,
    #[arg(long)]
    source: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    include_undated: bool,
    #[arg(long)]
    plan: Option<String>,
    #[arg(long)]
    no_refresh: bool,
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    format: OutputFormat,
}

impl FilterArgs {
    fn to_filter(&self) -> QueryFilter {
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
enum Commands {
    /// Daily token spend and session rollup
    Daily(FilterArgs),
    /// ISO-week token spend and session rollup
    Weekly(FilterArgs),
    /// Monthly token spend and session rollup
    Monthly(FilterArgs),
    /// Per-session token spend ranked by cost
    Session(FilterArgs),
    /// 5-hour billing window rollups and burn-rate projections
    Blocks(FilterArgs),
    /// Org, product, or repo attribution report with reconciliation check
    Report {
        #[arg(long, default_value = "org")]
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
    /// Active wall-clock hours, session-hours, concurrency, and $/hr
    Hours {
        #[arg(long, default_value_t = 15)]
        gap_minutes: i64,
        #[command(flatten)]
        filter: FilterArgs,
    },
    /// Tool-call spend, errors, durations, payload sizes, and CI waste
    Tools(FilterArgs),
    /// Compaction-aware causal context-bloat attribution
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
    /// Inspect agent roots, unpriced models, retention settings, peers, and SQLite health
    Doctor,
    /// Manage bundled/cached model pricing snapshots
    Pricing {
        #[command(subcommand)]
        action: PricingCmd,
    },
}

#[derive(Debug, Subcommand)]
enum SyncCmd {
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
enum PricingCmd {
    /// Fetch fresh LiteLLM and models.dev pricing snapshots into the local cache
    Update,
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

fn open_and_maybe_refresh(
    cfg: &BurnlogConfig,
    pricing: &PricingResolver,
    refresh: bool,
) -> Result<IndexStore> {
    let mut store = IndexStore::open(&cfg.index_path)?;
    if refresh {
        let roots = DiscoveryRoots::from_env();
        let ctx = AdapterContext {
            device_id: cfg.device_id.clone(),
            local_home: burnlog_core::local_home(),
        };
        let _stats = run_indexer(&mut store, &roots, pricing, &ctx)?;
    }
    Ok(store)
}

fn load_resolver(manifest_path: Option<&PathBuf>) -> ManifestResolver {
    let manifest = if let Some(p) = manifest_path {
        ProjectsManifest::load(p).unwrap_or_default()
    } else {
        ProjectsManifest::load_default()
            .map(|(_, m)| m)
            .unwrap_or_default()
    };
    let mut resolver = ManifestResolver::new(manifest);
    resolver.discover_local_git_remotes();
    resolver
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = BurnlogConfig::from_env();

    match cli.command {
        Commands::Statusline { format } => {
            let store = match IndexStore::open_readonly(&cfg.index_path) {
                Ok(s) => s,
                Err(_) => {
                    println!("burnlog: no index");
                    return Ok(());
                }
            };
            let snap = query_statusline(&store, now_ms())?;
            match format {
                OutputFormat::Json => println!("{}", serde_json::to_string(&snap)?),
                OutputFormat::Csv => println!(
                    "today_usd,active_block_usd,burn_rate_usd_per_hr,active_block_turns,total_sessions,total_usd\n{:.4},{:.4},{:.4},{},{},{:.4}",
                    snap.today_usd,
                    snap.active_block_usd,
                    snap.burn_rate_usd_per_hr,
                    snap.active_block_turns,
                    snap.total_sessions,
                    snap.total_usd
                ),
                OutputFormat::Table => println!(
                    "today ${:.2} | 5h ${:.2} (${:.2}/hr, {} turns) | total ${:.2}",
                    snap.today_usd,
                    snap.active_block_usd,
                    snap.burn_rate_usd_per_hr,
                    snap.active_block_turns,
                    snap.total_usd
                ),
            }
        }
        Commands::Refresh => {
            let pricing = PricingResolver::load_default()?;
            let mut store = IndexStore::open(&cfg.index_path)?;
            let roots = DiscoveryRoots::from_env();
            let ctx = AdapterContext {
                device_id: cfg.device_id.clone(),
                local_home: burnlog_core::local_home(),
            };
            let stats = run_indexer(&mut store, &roots, &pricing, &ctx)?;
            println!(
                "indexed {} updated / {} discovered files ({} sessions, {} turns, {} tool calls) in {} ms",
                stats.files_updated,
                stats.files_discovered,
                stats.sessions_touched,
                stats.turns_written,
                stats.tool_calls_written,
                stats.elapsed_ms
            );
        }
        Commands::Daily(args) => run_rollup(&cfg, "daily", &args)?,
        Commands::Weekly(args) => run_rollup(&cfg, "weekly", &args)?,
        Commands::Monthly(args) => run_rollup(&cfg, "monthly", &args)?,
        Commands::Session(args) => run_rollup(&cfg, "session", &args)?,
        Commands::Blocks(args) => {
            let pricing = PricingResolver::load_default()?;
            let store = open_and_maybe_refresh(&cfg, &pricing, !args.no_refresh)?;
            let blocks = query_blocks(&store, &args.to_filter(), now_ms())?;
            match args.format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&blocks)?),
                OutputFormat::Csv => {
                    println!(
                        "block_start,block_end,active,turns,tokens,cost_usd,burn_rate_hr,projected_usd"
                    );
                    for b in &blocks {
                        println!(
                            "{},{},{},{},{},{:.4},{:.4},{:.4}",
                            b.block_start_iso,
                            b.block_end_iso,
                            b.is_active,
                            b.turns,
                            b.tokens,
                            b.cost_usd,
                            b.burn_rate_usd_per_hour,
                            b.projected_usd
                        );
                    }
                }
                OutputFormat::Table => {
                    let mut table = Table::new();
                    table.load_preset(UTF8_BORDERS_ONLY);
                    table.set_content_arrangement(ContentArrangement::Dynamic);
                    table.set_header(vec![
                        "Start (UTC)",
                        "Active",
                        "Turns",
                        "Tokens",
                        "Cost",
                        "$/hr",
                        "Projected",
                    ]);
                    for b in blocks.iter().take(25) {
                        table.add_row(vec![
                            b.block_start_iso.clone(),
                            if b.is_active { "yes" } else { "" }.to_string(),
                            b.turns.to_string(),
                            fmt_tokens(b.tokens),
                            format!("${:.2}", b.cost_usd),
                            format!("${:.2}", b.burn_rate_usd_per_hour),
                            format!("${:.2}", b.projected_usd),
                        ]);
                    }
                    println!("{table}");
                }
            }
        }
        Commands::Report {
            level,
            manifest,
            filter,
        } => {
            let pricing = PricingResolver::load_default()?;
            let store = open_and_maybe_refresh(&cfg, &pricing, !filter.no_refresh)?;
            let resolver = load_resolver(manifest.as_ref());
            let rep = query_report(&store, &resolver, &level, &filter.to_filter())?;
            match filter.format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
                OutputFormat::Csv => {
                    println!("key,label,sessions,turns,tokens,cost_usd,share_pct");
                    for r in &rep.rows {
                        println!(
                            "{},{},{},{},{},{:.6},{:.2}",
                            r.key, r.label, r.sessions, r.turns, r.tokens, r.cost_usd, r.share_pct
                        );
                    }
                }
                OutputFormat::Table => {
                    let mut table = Table::new();
                    table.load_preset(UTF8_BORDERS_ONLY);
                    table.set_content_arrangement(ContentArrangement::Dynamic);
                    table.set_header(vec!["Key", "Sessions", "Turns", "Tokens", "Cost", "Share"]);
                    for r in &rep.rows {
                        table.add_row(vec![
                            r.label.clone(),
                            r.sessions.to_string(),
                            r.turns.to_string(),
                            fmt_tokens(r.tokens),
                            format!("${:.2}", r.cost_usd),
                            format!("{:.1}%", r.share_pct),
                        ]);
                    }
                    println!("{table}");
                    println!(
                        "Total: ${:.2} | {} sessions | {} dupes dropped | delta={:.4}",
                        rep.total_cost_usd,
                        rep.total_sessions,
                        rep.duplicate_sessions_dropped,
                        rep.reconciliation_delta_usd
                    );
                }
            }
        }
        Commands::Top {
            limit,
            manifest,
            filter,
        } => {
            let pricing = PricingResolver::load_default()?;
            let store = open_and_maybe_refresh(&cfg, &pricing, !filter.no_refresh)?;
            let resolver = load_resolver(manifest.as_ref());
            let rows = query_top(&store, &resolver, &filter.to_filter(), limit)?;
            match filter.format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rows)?),
                OutputFormat::Csv => {
                    println!("session_key,source,device,org,product,repo,cost_usd,active_sec");
                    for r in &rows {
                        println!(
                            "{},{},{},{},{},{},{:.4},{}",
                            r.session_key,
                            r.source,
                            r.device_id,
                            r.org,
                            r.product,
                            r.repo,
                            r.cost_usd,
                            r.duration_active_ms / 1000
                        );
                    }
                }
                OutputFormat::Table => {
                    let mut table = Table::new();
                    table.load_preset(UTF8_BORDERS_ONLY);
                    table.set_content_arrangement(ContentArrangement::Dynamic);
                    table.set_header(vec!["Cost", "Source", "Org/Product", "Active", "Session"]);
                    for r in &rows {
                        table.add_row(vec![
                            format!("${:.2}", r.cost_usd),
                            r.source.clone(),
                            format!("{}/{}", r.org, r.product),
                            format!("{:.1}h", r.duration_active_ms as f64 / 3_600_000.0),
                            r.session_key.clone(),
                        ]);
                    }
                    println!("{table}");
                }
            }
        }
        Commands::Hours {
            gap_minutes,
            filter,
        } => {
            let pricing = PricingResolver::load_default()?;
            let store = open_and_maybe_refresh(&cfg, &pricing, !filter.no_refresh)?;
            let rep = query_hours(&store, &filter.to_filter(), gap_minutes)?;
            match filter.format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
                OutputFormat::Csv => {
                    println!(
                        "wall_clock_hours,session_hours,avg_concurrency,total_cost_usd,usd_per_wall_hour"
                    );
                    println!(
                        "{:.2},{:.2},{:.2},{:.2},{:.2}",
                        rep.wall_clock_hours,
                        rep.session_hours,
                        rep.avg_concurrency,
                        rep.total_cost_usd,
                        rep.usd_per_wall_hour
                    );
                }
                OutputFormat::Table => {
                    println!(
                        "Active wall-clock hours (gap <= {}m): {:.1} h",
                        rep.gap_minutes, rep.wall_clock_hours
                    );
                    println!(
                        "Total session-hours:                  {:.1} h",
                        rep.session_hours
                    );
                    println!(
                        "Average concurrency:                  {:.2}x",
                        rep.avg_concurrency
                    );
                    println!(
                        "Spend per wall-clock hour:            ${:.2}/hr",
                        rep.usd_per_wall_hour
                    );
                    println!(
                        "Spend per session-hour:               ${:.2}/hr",
                        rep.usd_per_session_hour
                    );
                }
            }
        }
        Commands::Tools(args) => {
            let pricing = PricingResolver::load_default()?;
            let store = open_and_maybe_refresh(&cfg, &pricing, !args.no_refresh)?;
            let rep = query_tools(&store, &args.to_filter())?;
            match args.format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
                OutputFormat::Csv => {
                    println!(
                        "category,cost_usd,share_pct,calls,error_rate_pct,duration_hours,output_mb,image_mb"
                    );
                    for c in &rep.categories {
                        println!(
                            "{},{:.4},{:.2},{},{:.2},{:.2},{:.2},{:.2}",
                            c.category,
                            c.cost_usd,
                            c.share_pct,
                            c.calls,
                            c.error_rate_pct,
                            c.duration_hours,
                            c.output_mb,
                            c.image_mb
                        );
                    }
                }
                OutputFormat::Table => {
                    let mut table = Table::new();
                    table.load_preset(UTF8_BORDERS_ONLY);
                    table.set_content_arrangement(ContentArrangement::Dynamic);
                    table.set_header(vec![
                        "Category", "Cost", "Share", "Calls", "Err%", "Hours", "Out MB", "Img MB",
                    ]);
                    for c in &rep.categories {
                        table.add_row(vec![
                            c.category.clone(),
                            format!("${:.2}", c.cost_usd),
                            format!("{:.1}%", c.share_pct),
                            c.calls.to_string(),
                            format!("{:.1}%", c.error_rate_pct),
                            format!("{:.1}", c.duration_hours),
                            format!("{:.1}", c.output_mb),
                            format!("{:.1}", c.image_mb),
                        ]);
                    }
                    println!("{table}");
                    println!(
                        "Pure CI/poll/log/sleep: ${:.2} ({:.1}%) | Including build/test: ${:.2} ({:.1}%)",
                        rep.ci_waste_usd,
                        rep.ci_waste_share_pct,
                        rep.ci_plus_build_usd,
                        rep.ci_plus_build_share_pct
                    );
                }
            }
        }
        Commands::Bloat { limit, filter } => {
            let pricing = PricingResolver::load_default()?;
            let store = open_and_maybe_refresh(&cfg, &pricing, !filter.no_refresh)?;
            let rep = query_bloat(&store, &pricing, &filter.to_filter(), limit)?;
            match filter.format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
                OutputFormat::Csv => {
                    println!(
                        "category,attributed_bloat_usd,share_of_total_pct,calls,injected_mb,avg_bloat_per_call_usd"
                    );
                    for c in &rep.by_category {
                        println!(
                            "{},{:.4},{:.2},{},{:.2},{:.4}",
                            c.category,
                            c.attributed_bloat_usd,
                            c.share_of_total_pct,
                            c.calls,
                            c.injected_mb,
                            c.avg_bloat_per_call_usd
                        );
                    }
                }
                OutputFormat::Table => {
                    let mut table = Table::new();
                    table.load_preset(UTF8_BORDERS_ONLY);
                    table.set_content_arrangement(ContentArrangement::Dynamic);
                    table.set_header(vec![
                        "Category",
                        "Causal Bloat",
                        "Share",
                        "Calls",
                        "Injected MB",
                        "$/Call",
                    ]);
                    for c in &rep.by_category {
                        table.add_row(vec![
                            c.category.clone(),
                            format!("${:.2}", c.attributed_bloat_usd),
                            format!("{:.1}%", c.share_of_total_pct),
                            c.calls.to_string(),
                            format!("{:.1}", c.injected_mb),
                            format!("${:.3}", c.avg_bloat_per_call_usd),
                        ]);
                    }
                    println!("{table}");
                    println!(
                        "Analyzed {} sessions | gen=${:.2} + base_ctx=${:.2} + tool_bloat=${:.2} == ${:.2} (delta={:.2e})",
                        rep.sessions_analyzed,
                        rep.direct_gen_usd,
                        rep.baseline_ctx_usd,
                        rep.attributed_tool_bloat_usd,
                        rep.total_cost_usd,
                        rep.conservation_delta_usd
                    );
                }
            }
        }
        Commands::Roi {
            with_prs,
            manifest,
            filter,
        } => {
            let pricing = PricingResolver::load_default()?;
            let mut store = open_and_maybe_refresh(&cfg, &pricing, !filter.no_refresh)?;
            let resolver = load_resolver(manifest.as_ref());
            let rep = query_roi(&mut store, &resolver, &filter.to_filter(), with_prs)?;
            match filter.format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
                OutputFormat::Csv => {
                    println!(
                        "repo,sessions,spend_usd,commits,merged_prs,net_loc,cost_per_commit,cost_per_100_loc"
                    );
                    for r in rep.rows.iter().filter(|r| r.is_git_repo) {
                        println!(
                            "{},{},{:.2},{},{},{},{},{}",
                            r.repo_label,
                            r.sessions,
                            r.spend_usd,
                            r.commits,
                            r.merged_prs,
                            r.net_loc,
                            r.cost_per_commit
                                .map(|v| format!("{v:.2}"))
                                .unwrap_or_default(),
                            r.cost_per_100_loc
                                .map(|v| format!("{v:.2}"))
                                .unwrap_or_default()
                        );
                    }
                }
                OutputFormat::Table => {
                    let mut table = Table::new();
                    table.load_preset(UTF8_BORDERS_ONLY);
                    table.set_content_arrangement(ContentArrangement::Dynamic);
                    table.set_header(vec![
                        "Repo",
                        "Spend",
                        "Commits",
                        "PRs",
                        "$/Commit",
                        "$/100 LOC",
                    ]);
                    for r in rep.rows.iter().filter(|r| r.is_git_repo).take(25) {
                        table.add_row(vec![
                            r.repo_label.clone(),
                            format!("${:.2}", r.spend_usd),
                            r.commits.to_string(),
                            r.merged_prs.to_string(),
                            r.cost_per_commit
                                .map(|v| format!("${v:.2}"))
                                .unwrap_or_else(|| "-".into()),
                            r.cost_per_100_loc
                                .map(|v| format!("${v:.2}"))
                                .unwrap_or_else(|| "-".into()),
                        ]);
                    }
                    println!("{table}");
                    println!(
                        "Scanned {} repos | {} commits | {} merged PRs | ${:.2} total spend",
                        rep.repos_scanned,
                        rep.total_commits,
                        rep.total_merged_prs,
                        rep.total_spend_usd
                    );
                }
            }
        }
        Commands::Audit { no_refresh, format } => {
            let pricing = PricingResolver::load_default()?;
            let store = open_and_maybe_refresh(&cfg, &pricing, !no_refresh)?;
            let roots = DiscoveryRoots::from_env();
            let rep = query_audit(&store, &roots)?;
            match format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
                OutputFormat::Csv => {
                    println!("severity,kind,summary,detail");
                    for f in &rep.findings {
                        println!("{},{},{:?},{:?}", f.severity, f.kind, f.summary, f.detail);
                    }
                }
                OutputFormat::Table => {
                    if rep.findings.is_empty() {
                        println!("burnlog audit: no findings");
                    } else {
                        for f in &rep.findings {
                            println!(
                                "[{:^8}] {:<20} {} ({})",
                                f.severity.to_uppercase(),
                                f.kind,
                                f.summary,
                                f.detail
                            );
                        }
                    }
                }
            }
        }
        Commands::Ui { port, no_open } => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(burnlog_ui::serve(cfg, port, !no_open))?;
        }
        Commands::Export {
            since_cursor,
            format,
            out,
        } => {
            if format != "bundle" {
                anyhow::bail!("unsupported export format '{format}' (expected 'bundle')");
            }
            let store = IndexStore::open_readonly(&cfg.index_path)?;
            let (bytes, hash) = export_bundle_zstd(&store, &cfg.device_id, since_cursor)?;
            if let Some(path) = out {
                std::fs::write(&path, &bytes)?;
                eprintln!(
                    "exported {} bytes (blake3 {}) to {}",
                    bytes.len(),
                    &hash[..12],
                    path.display()
                );
            } else {
                io::stdout().write_all(&bytes)?;
            }
        }
        Commands::Sync { action } => match action {
            SyncCmd::Push {
                dir,
                s3,
                since_cursor,
            } => {
                let store = IndexStore::open_readonly(&cfg.index_path)?;
                let dev_cfg = DevicesConfig::load_default()
                    .map(|(_, c)| c)
                    .unwrap_or_default();
                let eff_dir = dir.or_else(|| dev_cfg.sync.folder.map(PathBuf::from));
                let eff_s3 = s3.or(dev_cfg.sync.s3_uri);
                if let Some(d) = eff_dir {
                    let (dst, hash) = push_folder(&store, &d, &cfg.device_id, since_cursor)?;
                    println!("pushed folder bundle {dst} (blake3 {})", &hash[..12]);
                } else if let Some(uri) = eff_s3 {
                    let hash = push_s3(&store, &uri, &cfg.device_id, since_cursor)?;
                    println!("pushed S3 bundle to {uri} (blake3 {})", &hash[..12]);
                } else {
                    anyhow::bail!("specify --dir <path> or --s3 s3://<bucket>/<prefix>");
                }
            }
            SyncCmd::Pull {
                peer,
                remote_bin,
                dir,
                s3,
                peer_id,
                since_cursor,
            } => {
                let mut store = IndexStore::open(&cfg.index_path)?;
                if let Some(host) = peer {
                    let bin = remote_bin.unwrap_or_else(|| "burnlog".to_string());
                    match pull_ssh(&mut store, &host, &bin, since_cursor) {
                        Ok(s) => println!(
                            "pulled {} sessions, {} turns, {} tool calls from ssh:{host}",
                            s.sessions, s.turns, s.tool_calls
                        ),
                        Err(e) => {
                            eprintln!("warning: {e} (keeping previously cached peer data intact)")
                        }
                    }
                } else if let Some(d) = dir {
                    let list = pull_folder(&mut store, &d, &cfg.device_id)?;
                    println!("pulled {} bundle(s) from {}", list.len(), d.display());
                } else if let Some(uri) = s3 {
                    let pid = peer_id.context("--peer-id is required with --s3")?;
                    let s = pull_s3_peer(&mut store, &uri, &pid)?;
                    println!(
                        "pulled {} sessions, {} turns from s3:{pid}",
                        s.sessions, s.turns
                    );
                } else {
                    anyhow::bail!(
                        "specify --peer <host>, --dir <path>, or --s3 s3://<bucket>/<prefix>"
                    );
                }
            }
            SyncCmd::ImportLegacy {
                device,
                ccusage,
                meta,
            } => {
                let mut store = IndexStore::open(&cfg.index_path)?;
                let s = import_legacy_v03(&mut store, &device, &ccusage, &meta)?;
                println!(
                    "imported legacy v0.3 cache for {device}: {} sessions, {} breakdowns",
                    s.sessions, s.turns
                );
            }
            SyncCmd::Peers => {
                let store = IndexStore::open_readonly(&cfg.index_path)?;
                let peers = store.list_sync_peers()?;
                if peers.is_empty() {
                    println!("no sync peers recorded yet");
                } else {
                    let mut table = Table::new();
                    table.load_preset(UTF8_BORDERS_ONLY);
                    table.set_header(vec!["Device", "Transport", "Endpoint", "Cursor", "Schema"]);
                    for p in peers {
                        table.add_row(vec![
                            p.device_id,
                            p.transport,
                            p.endpoint,
                            p.last_cursor.to_string(),
                            format!("v{}", p.schema_version),
                        ]);
                    }
                    println!("{table}");
                }
            }
        },
        Commands::Init { force } => {
            let cdir = config_dir();
            std::fs::create_dir_all(&cdir)?;
            let proj = cdir.join("projects.toml");
            if !proj.exists() || force {
                std::fs::write(
                    &proj,
                    "# Map folders and remotes to orgs/products/repos.\n[orgs]\n[discovery]\norg_dirs = [\"~/Projects\"]\n",
                )?;
                println!("wrote {}", proj.display());
            } else {
                println!("exists  {} (use --force to overwrite)", proj.display());
            }
            let dev = cdir.join("devices.toml");
            if !dev.exists() || force {
                std::fs::write(
                    &dev,
                    "# Configure SSH peers, shared folder, or S3/R2 bucket.\n[sync]\n",
                )?;
                println!("wrote {}", dev.display());
            } else {
                println!("exists  {} (use --force to overwrite)", dev.display());
            }
        }
        Commands::Group {
            manifest,
            no_refresh,
        } => {
            let pricing = PricingResolver::load_default()?;
            let store = open_and_maybe_refresh(&cfg, &pricing, !no_refresh)?;
            let target_path = manifest
                .clone()
                .unwrap_or_else(|| config_dir().join("projects.toml"));
            let mut m = if target_path.is_file() {
                ProjectsManifest::load(&target_path)?
            } else {
                ProjectsManifest::default()
            };
            let resolver = ManifestResolver::new(m.clone());
            let rep = query_report(&store, &resolver, "repo", &QueryFilter::default())?;
            if rep.unmapped_paths.is_empty() {
                println!("no unmapped folders found");
                return Ok(());
            }
            let stdin = io::stdin();
            let mut added = 0usize;
            for (path, cost) in rep.unmapped_paths.iter().take(15) {
                if path == "(no cwd)" {
                    continue;
                }
                print!(
                    "\nUnmapped: {path} (${cost:.2})\nAssign org/product/repo (blank to skip, 'q' to quit): "
                );
                io::stdout().flush()?;
                let mut line = String::new();
                stdin.lock().read_line(&mut line)?;
                let trimmed = line.trim();
                if trimmed.eq_ignore_ascii_case("q") {
                    break;
                }
                if trimmed.is_empty() {
                    continue;
                }
                let parts: Vec<&str> = trimmed.split('/').collect();
                if parts.len() < 2 {
                    println!("expected org/product or org/product/repo, skipping");
                    continue;
                }
                let org = parts[0].to_string();
                let product = parts[1].to_string();
                let repo = parts.get(2).copied().unwrap_or(parts[1]).to_string();
                m.repos.push(burnlog_core::config::RepoEntry {
                    org,
                    product,
                    repo,
                    remotes: Vec::new(),
                    paths: vec![path.clone()],
                    names: Vec::new(),
                });
                added += 1;
            }
            if added > 0 {
                m.save(&target_path)?;
                println!("saved {added} new mapping(s) to {}", target_path.display());
            }
        }
        Commands::Doctor => run_doctor(&cfg)?,
        Commands::Pricing { action } => match action {
            PricingCmd::Update => {
                let snap = update_pricing_cache()?;
                println!(
                    "updated pricing cache ({} models) at {}",
                    snap.models.len(),
                    pricing_cache_path().display()
                );
            }
            PricingCmd::List { filter, limit } => {
                let pricing = PricingResolver::load_default()?;
                println!(
                    "source: {} ({} entries)",
                    pricing.snapshot_source(),
                    pricing.model_count()
                );
                let mut table = Table::new();
                table.load_preset(UTF8_BORDERS_ONLY);
                table.set_header(vec![
                    "Model", "In $/1M", "Out $/1M", "CR $/1M", "CW5 $/1M", "CW1 $/1M", "Origin",
                ]);
                for (name, p, src) in pricing
                    .list_models(filter.as_deref())
                    .into_iter()
                    .take(limit)
                {
                    table.add_row(vec![
                        Cell::new(name),
                        Cell::new(fmt_opt(p.input_per_m)),
                        Cell::new(fmt_opt(p.output_per_m)),
                        Cell::new(fmt_opt(p.cache_read_per_m)),
                        Cell::new(fmt_opt(p.cache_write_5m_per_m)),
                        Cell::new(fmt_opt(p.cache_write_1h_per_m)),
                        Cell::new(src),
                    ]);
                }
                println!("{table}");
            }
            PricingCmd::Show { model } => {
                let pricing = PricingResolver::load_default()?;
                match pricing.lookup(&model) {
                    Some((p, src)) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "model": model,
                                "origin": src,
                                "price_usd_per_1m": p
                            }))?
                        );
                    }
                    None => anyhow::bail!("no pricing entry found for model '{model}'"),
                }
            }
        },
    }
    Ok(())
}

fn run_doctor(cfg: &BurnlogConfig) -> Result<()> {
    let roots = DiscoveryRoots::from_env();
    let checks = [
        ("claude", &roots.claude_projects),
        ("codex", &roots.codex_home),
        ("antigravity", &roots.antigravity_dir),
        ("gemini", &roots.gemini_tmp),
        ("copilot", &roots.copilot_home),
        ("opencode", &roots.opencode_dir),
        ("lmstudio", &roots.lmstudio_conversations),
    ];
    println!("burnlog doctor (device: {})", cfg.device_id);
    for (name, path) in checks {
        let state = if path.exists() { "ok" } else { "missing" };
        println!("  root {:<12} {:<8} {}", name, state, path.display());
    }
    let claude_settings = roots.home.join(".claude").join("settings.json");
    if let Ok(raw) = std::fs::read_to_string(&claude_settings)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(days) = val.get("cleanupPeriodDays").and_then(|v| v.as_u64())
    {
        println!("  warning: Claude cleanupPeriodDays={days} (auto-deletes old transcripts)");
    }
    if cfg.index_path.is_file() {
        let store = IndexStore::open_readonly(&cfg.index_path)?;
        let integ = store.integrity_check()?;
        let unpriced: i64 = store.conn().query_row(
            "SELECT COUNT(*) FROM turns WHERE is_unpriced != 0",
            [],
            |r| r.get(0),
        )?;
        let peers = store.list_sync_peers()?;
        println!(
            "  index {} ({integ}) | unpriced turns: {unpriced} | sync peers: {}",
            cfg.index_path.display(),
            peers.len()
        );
    } else {
        println!(
            "  index {} (not created yet; run `burnlog refresh`)",
            cfg.index_path.display()
        );
    }
    Ok(())
}

fn run_rollup(cfg: &BurnlogConfig, gran: &str, args: &FilterArgs) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let store = open_and_maybe_refresh(cfg, &pricing, !args.no_refresh)?;
    let report = query_rollup(
        &store,
        gran,
        &args.to_filter(),
        Some(&pricing),
        args.plan.as_deref(),
    )?;
    match args.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
        OutputFormat::Csv => {
            println!(
                "key,sessions,turns,input,output,cache_read,cache_write_5m,cache_write_1h,reasoning,total_tokens,cost_usd"
            );
            for r in &report.rows {
                println!(
                    "{},{},{},{},{},{},{},{},{},{},{:.6}",
                    r.key,
                    r.sessions,
                    r.turns,
                    r.tokens.input,
                    r.tokens.output,
                    r.tokens.cache_read,
                    r.tokens.cache_write_5m,
                    r.tokens.cache_write_1h,
                    r.tokens.reasoning,
                    r.total_tokens,
                    r.cost_usd
                );
            }
        }
        OutputFormat::Table => {
            let mut table = Table::new();
            table.load_preset(UTF8_BORDERS_ONLY);
            table.set_content_arrangement(ContentArrangement::Dynamic);
            table.set_header(vec![
                "Key", "Sessions", "Turns", "Tokens", "Cost", "Sources",
            ]);
            let limit = if gran == "session" { 30 } else { 60 };
            for r in report.rows.iter().take(limit) {
                table.add_row(vec![
                    r.key.clone(),
                    r.sessions.to_string(),
                    r.turns.to_string(),
                    fmt_tokens(r.total_tokens),
                    format!("${:.2}", r.cost_usd),
                    r.sources.join(","),
                ]);
            }
            println!("{table}");
            println!(
                "Total: {} sessions | {} turns | {} tokens | ${:.2}",
                report.total_sessions,
                report.total_turns,
                fmt_tokens(report.total_tokens),
                report.total_cost_usd
            );
            for (src, s) in &report.by_source {
                println!(
                    "  {src:<12} {:>5} sessions  {:>8} turns  {:>9} tok  ${:>10.2}",
                    s.sessions,
                    s.turns,
                    fmt_tokens(s.tokens),
                    s.cost_usd
                );
            }
            if let Some(p) = &report.plan_utilization {
                println!(
                    "Plan {} (${:.2}/mo): {:.1}% utilized (${:.2} API eq, ${:.4}/1M tok)",
                    p.name,
                    p.monthly_usd,
                    p.utilization_pct,
                    p.api_equivalent_usd,
                    p.effective_usd_per_m_tokens
                );
            }
        }
    }
    Ok(())
}

fn fmt_opt(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.3}"))
        .unwrap_or_else(|| "-".to_string())
}

fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.2}B", n as f64 / 1e9)
    } else if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}
