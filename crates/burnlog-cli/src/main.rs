use anyhow::Result;
use burnlog_adapters::{AdapterContext, run_indexer};
use burnlog_analytics::{QueryFilter, query_blocks, query_rollup, query_statusline};
use burnlog_core::{BurnlogConfig, DiscoveryRoots, IndexStore, now_ms};
use burnlog_pricing::{PricingResolver, pricing_cache_path, update_pricing_cache};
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
    /// Ultra-fast statusline summary read straight from SQLite
    Statusline {
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
    /// Force an incremental index refresh and print timing stats
    Refresh,
    /// Manage bundled/cached model pricing snapshots
    Pricing {
        #[command(subcommand)]
        action: PricingCmd,
    },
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
