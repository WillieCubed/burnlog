mod cli;
mod commands;
mod format;

use anyhow::Result;
use burnlog_core::BurnlogConfig;
use clap::Parser;

use cli::{Cli, Commands};

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = BurnlogConfig::from_env();

    match cli.command {
        Commands::Statusline { format } => commands::analytics::run_statusline(&cfg, format),
        Commands::Refresh => commands::ops::run_refresh(&cfg),
        Commands::Daily(args) => commands::analytics::run_rollup(&cfg, "daily", &args),
        Commands::Weekly(args) => commands::analytics::run_rollup(&cfg, "weekly", &args),
        Commands::Monthly(args) => commands::analytics::run_rollup(&cfg, "monthly", &args),
        Commands::Session(args) => commands::analytics::run_rollup(&cfg, "session", &args),
        Commands::Models(args) => commands::analytics::run_models(&cfg, &args),
        Commands::Blocks(args) => commands::analytics::run_blocks(&cfg, &args),
        Commands::Report {
            level,
            manifest,
            filter,
        } => commands::analytics::run_report(&cfg, &level, manifest.as_ref(), &filter),
        Commands::Top {
            limit,
            manifest,
            filter,
        } => commands::analytics::run_top(&cfg, limit, manifest.as_ref(), &filter),
        Commands::Messages {
            session,
            limit,
            no_refresh,
            format,
        } => commands::analytics::run_messages(&cfg, &session, limit, no_refresh, format),
        Commands::Hours {
            gap_minutes,
            filter,
        } => commands::analytics::run_hours(&cfg, gap_minutes, &filter),
        Commands::Tools { other, filter } => commands::analytics::run_tools(&cfg, other, &filter),
        Commands::Bloat { limit, filter } => commands::analytics::run_bloat(&cfg, limit, &filter),
        Commands::Roi {
            with_prs,
            manifest,
            filter,
        } => commands::analytics::run_roi(&cfg, with_prs, manifest.as_ref(), &filter),
        Commands::Audit { no_refresh, format } => {
            commands::analytics::run_audit(&cfg, no_refresh, format)
        }
        Commands::Ui { port, no_open } => commands::ops::run_ui(cfg, port, no_open),
        Commands::Export {
            since_cursor,
            format,
            out,
        } => commands::ops::run_export(&cfg, since_cursor, &format, out),
        Commands::Sync { action } => commands::ops::run_sync(&cfg, action),
        Commands::Init { force } => commands::ops::run_init(force),
        Commands::Group {
            manifest,
            no_refresh,
        } => commands::ops::run_group(&cfg, manifest.as_ref(), no_refresh),
        Commands::Doctor => commands::ops::run_doctor(&cfg),
        Commands::Pricing { action } => commands::ops::run_pricing(&cfg, action),
        Commands::Outcome { action } => commands::ops::run_outcome(&cfg, action),
        Commands::Import { format, path } => commands::ops::run_import(&cfg, format, &path),
        Commands::Rules { action } => commands::rules::run_rules(&cfg, action),
        Commands::Label {
            name,
            folders,
            titles,
            sessions,
            list,
            remove,
            file,
        } => commands::rules::run_label(name, folders, titles, sessions, list, remove, file),
    }
}
