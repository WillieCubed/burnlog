use std::path::PathBuf;

use anyhow::{Result, bail};
use burnlog_adapters::read_session_messages;
use burnlog_analytics::{
    ModelRow, cost_by_message, query_audit, query_bloat_with_rules, query_blocks,
    query_hours_with_tz, query_labels, query_models, query_report, query_roi,
    query_rollup_by_model_with_tz, query_rollup_with_tz, query_statusline_with_tz,
    query_tools_with_rules, query_top,
};
use burnlog_core::{BurnlogConfig, DiscoveryRoots, IndexStore, RulesEngine, now_ms};
use burnlog_pricing::PricingResolver;
use comfy_table::{CellAlignment, ContentArrangement, Table, presets::UTF8_BORDERS_ONLY};

use crate::cli::{FilterArgs, OutputFormat, RollupArgs};
use crate::commands::{load_resolver, open_and_maybe_refresh};
use crate::format::{csv_escape, fmt_tokens};

pub(crate) fn run_statusline(cfg: &BurnlogConfig, format: OutputFormat) -> Result<()> {
    let store = match IndexStore::open_readonly(&cfg.index_path) {
        Ok(s) => s,
        Err(_) => {
            match format {
                OutputFormat::Json => {
                    println!(
                        "{}",
                        serde_json::json!({
                            "error": "no index",
                            "today_usd": 0.0,
                            "active_block_usd": 0.0,
                            "burn_rate_usd_per_hr": 0.0,
                            "active_block_turns": 0,
                            "total_sessions": 0,
                            "total_usd": 0.0,
                        })
                    );
                }
                OutputFormat::Csv => {
                    println!(
                        "today_usd,active_block_usd,burn_rate_usd_per_hr,active_block_turns,total_sessions,total_usd\n0.0000,0.0000,0.0000,0,0,0.0000"
                    );
                }
                OutputFormat::Table => println!("burnlog: no index"),
            }
            return Ok(());
        }
    };
    let rules = RulesEngine::load_default();
    let snap = query_statusline_with_tz(&store, now_ms(), rules.use_local_tz())?;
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
    Ok(())
}

const MODEL_CSV_COLUMNS: &str =
    "turns,input,output,cache_read,cache_write_5m,cache_write_1h,reasoning,total_tokens,cost_usd";

/// One model's values in the order of [`MODEL_CSV_COLUMNS`].
fn model_csv_values(m: &ModelRow) -> String {
    let t = &m.token_counts;
    format!(
        "{},{},{},{},{},{},{},{},{:.6}",
        m.turns,
        t.input,
        t.output,
        t.cache_read,
        t.cache_write_5m,
        t.cache_write_1h,
        t.reasoning,
        m.tokens,
        m.cost_usd
    )
}

pub(crate) fn run_models(cfg: &BurnlogConfig, args: &FilterArgs) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let store = open_and_maybe_refresh(cfg, &pricing, !args.no_refresh)?;
    let report = query_models(&store, &args.to_filter())?;
    match args.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
        OutputFormat::Csv => {
            println!("model,{MODEL_CSV_COLUMNS},share_pct");
            for m in &report.rows {
                println!(
                    "{},{},{:.4}",
                    csv_escape(&m.model),
                    model_csv_values(m),
                    m.share_pct
                );
            }
        }
        OutputFormat::Table => {
            let mut table = Table::new();
            table.load_preset(UTF8_BORDERS_ONLY);
            table.set_content_arrangement(ContentArrangement::Dynamic);
            table.set_header(vec![
                "Model",
                "Cost",
                "Share",
                "Turns",
                "Input",
                "Output",
                "Cache read",
                "Cache write",
                "Tokens",
            ]);
            for column in table.column_iter_mut().skip(1) {
                column.set_cell_alignment(CellAlignment::Right);
            }
            for m in &report.rows {
                let t = &m.token_counts;
                table.add_row(vec![
                    m.model.clone(),
                    format!("${:.2}", m.cost_usd),
                    format!("{:.1}%", m.share_pct),
                    m.turns.to_string(),
                    fmt_tokens(t.input),
                    fmt_tokens(t.output + t.reasoning),
                    fmt_tokens(t.cache_read),
                    fmt_tokens(t.cache_write_5m + t.cache_write_1h),
                    fmt_tokens(m.tokens),
                ]);
            }
            println!("{table}");
            println!(
                "Total: {} models | {} turns | {} tokens | ${:.2}",
                report.rows.len(),
                report.total_turns,
                fmt_tokens(report.total_tokens),
                report.total_cost_usd
            );
        }
    }
    Ok(())
}

pub(crate) fn run_rollup(cfg: &BurnlogConfig, gran: &str, args: &RollupArgs) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let rules = RulesEngine::load_default();
    let store = open_and_maybe_refresh(cfg, &pricing, !args.filter.no_refresh)?;
    let report = if args.breakdown {
        query_rollup_by_model_with_tz(
            &store,
            gran,
            &args.filter.to_filter(),
            Some(&pricing),
            args.plan.as_deref(),
            rules.use_local_tz(),
        )?
    } else {
        query_rollup_with_tz(
            &store,
            gran,
            &args.filter.to_filter(),
            Some(&pricing),
            args.plan.as_deref(),
            rules.use_local_tz(),
        )?
    };
    match args.filter.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
        OutputFormat::Csv if args.breakdown => {
            println!("key,model,{MODEL_CSV_COLUMNS}");
            for r in &report.rows {
                for m in &r.by_model {
                    println!(
                        "{},{},{}",
                        csv_escape(&r.key),
                        csv_escape(&m.model),
                        model_csv_values(m)
                    );
                }
            }
        }
        OutputFormat::Csv => {
            println!(
                "key,sessions,turns,input,output,cache_read,cache_write_5m,cache_write_1h,reasoning,total_tokens,cost_usd"
            );
            for r in &report.rows {
                println!(
                    "{},{},{},{},{},{},{},{},{},{},{:.6}",
                    csv_escape(&r.key),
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
                for m in &r.by_model {
                    table.add_row(vec![
                        format!("  {}", m.model),
                        String::new(),
                        m.turns.to_string(),
                        fmt_tokens(m.tokens),
                        format!("${:.2}", m.cost_usd),
                    ]);
                }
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

pub(crate) fn run_blocks(cfg: &BurnlogConfig, args: &FilterArgs) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let store = open_and_maybe_refresh(cfg, &pricing, !args.no_refresh)?;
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
                    csv_escape(&b.block_start_iso),
                    csv_escape(&b.block_end_iso),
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
    Ok(())
}

pub(crate) fn run_report(
    cfg: &BurnlogConfig,
    level: &str,
    manifest: Option<&PathBuf>,
    filter: &FilterArgs,
) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let rules = RulesEngine::load_default();
    let store = open_and_maybe_refresh(cfg, &pricing, !filter.no_refresh)?;
    if level.eq_ignore_ascii_case("label") || level.eq_ignore_ascii_case("labels") {
        let rep = query_labels(&store, &rules, &filter.to_filter())?;
        match filter.format {
            OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
            OutputFormat::Csv => {
                println!(
                    "label,is_user_label,sessions,turns,tokens,messages,active_hours,spend_usd,context_cost_usd,share_pct"
                );
                for r in &rep.rows {
                    println!(
                        "{},{},{},{},{},{},{:.2},{:.6},{:.6},{:.2}",
                        csv_escape(&r.label),
                        r.is_user_label,
                        r.sessions,
                        r.turns,
                        r.tokens,
                        r.messages,
                        r.active_hours,
                        r.spend_usd,
                        r.context_cost_usd,
                        r.share_pct
                    );
                }
            }
            OutputFormat::Table => {
                let mut table = Table::new();
                table.load_preset(UTF8_BORDERS_ONLY);
                table.set_content_arrangement(ContentArrangement::Dynamic);
                table.set_header(vec![
                    "Label / Folder",
                    "Sessions",
                    "Active hrs",
                    "Messages",
                    "Context",
                    "Spend",
                    "Share",
                ]);
                for r in &rep.rows {
                    table.add_row(vec![
                        r.label.clone(),
                        r.sessions.to_string(),
                        format!("{:.1}", r.active_hours),
                        r.messages.to_string(),
                        format!("${:.2}", r.context_cost_usd),
                        format!("${:.2}", r.spend_usd),
                        format!("{:.1}%", r.share_pct),
                    ]);
                }
                println!("{table}");
                println!(
                    "Total: ${:.2} | {} sessions | {:.1} active hrs | {} messages{}",
                    rep.total_cost_usd,
                    rep.total_sessions,
                    rep.total_active_hours,
                    rep.total_messages,
                    if rep.overlapping {
                        " (labels overlap; each session counted once in total)"
                    } else {
                        ""
                    }
                );
                if let Some(notice) = rep.skipped_notice {
                    eprintln!("{notice}");
                }
            }
        }
        return Ok(());
    }
    let resolver = load_resolver(manifest)?;
    let rep = query_report(&store, &resolver, level, &filter.to_filter())?;
    match filter.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
        OutputFormat::Csv => {
            println!("key,label,sessions,turns,tokens,cost_usd,share_pct");
            for r in &rep.rows {
                println!(
                    "{},{},{},{},{},{:.6},{:.2}",
                    csv_escape(&r.key),
                    csv_escape(&r.label),
                    r.sessions,
                    r.turns,
                    r.tokens,
                    r.cost_usd,
                    r.share_pct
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
    Ok(())
}

pub(crate) fn run_top(
    cfg: &BurnlogConfig,
    limit: usize,
    manifest: Option<&PathBuf>,
    filter: &FilterArgs,
) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let store = open_and_maybe_refresh(cfg, &pricing, !filter.no_refresh)?;
    let resolver = load_resolver(manifest)?;
    let rows = query_top(&store, &resolver, &filter.to_filter(), limit)?;
    match filter.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rows)?),
        OutputFormat::Csv => {
            println!("session_key,source,device,org,product,repo,cost_usd,active_sec,title");
            for r in &rows {
                println!(
                    "{},{},{},{},{},{},{:.4},{},{}",
                    csv_escape(&r.session_key),
                    csv_escape(&r.source),
                    csv_escape(&r.device_id),
                    csv_escape(&r.org),
                    csv_escape(&r.product),
                    csv_escape(&r.repo),
                    r.cost_usd,
                    r.duration_active_ms / 1000,
                    csv_escape(r.title.as_deref().unwrap_or_default())
                );
            }
        }
        OutputFormat::Table => {
            let mut table = Table::new();
            table.load_preset(UTF8_BORDERS_ONLY);
            table.set_content_arrangement(ContentArrangement::Dynamic);
            table.set_header(vec![
                "Cost",
                "Title",
                "Source",
                "Org/Product",
                "Active",
                "Session",
            ]);
            for r in &rows {
                table.add_row(vec![
                    format!("${:.2}", r.cost_usd),
                    r.title.clone().unwrap_or_default(),
                    r.source.clone(),
                    format!("{}/{}", r.org, r.product),
                    format!("{:.1}h", r.duration_active_ms as f64 / 3_600_000.0),
                    r.session_key.clone(),
                ]);
            }
            println!("{table}");
        }
    }
    Ok(())
}

pub(crate) fn run_messages(
    cfg: &BurnlogConfig,
    session: &str,
    limit: usize,
    no_refresh: bool,
    format: OutputFormat,
) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let store = open_and_maybe_refresh(cfg, &pricing, !no_refresh)?;
    let keys = store.session_keys_for_id(session)?;
    let key = match keys.as_slice() {
        [key] => key,
        [] => bail!("no session matches {session}. `burnlog top` lists session keys."),
        _ => bail!(
            "{session} matches more than one session. Use one of these keys:\n{}",
            keys.join("\n")
        ),
    };
    let Some(messages) = read_session_messages(&store, &cfg.device_id, key)? else {
        bail!(
            "no messages to read for {key}. Its log must be a Claude, Codex or Antigravity log on \
             this device."
        );
    };
    let mut costs = cost_by_message(&messages, &store.list_turns_for_session(key)?);
    let no_messages = costs.messages.is_empty();
    costs
        .messages
        .sort_by(|a, b| b.cost_usd.total_cmp(&a.cost_usd));
    costs.messages.truncate(limit);

    match format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&costs)?),
        OutputFormat::Csv => {
            println!("sent_at_ms,cost_usd,turns,message");
            for m in &costs.messages {
                println!(
                    "{},{:.4},{},{}",
                    m.timestamp_ms,
                    m.cost_usd,
                    m.turns,
                    csv_escape(&m.text)
                );
            }
        }
        OutputFormat::Table if no_messages => println!("burnlog messages: no messages"),
        OutputFormat::Table => {
            let mut table = Table::new();
            table.load_preset(UTF8_BORDERS_ONLY);
            table.set_content_arrangement(ContentArrangement::Dynamic);
            table.set_header(vec!["Cost", "Message"]);
            for m in &costs.messages {
                table.add_row(vec![format!("${:.2}", m.cost_usd), one_line(&m.text, 160)]);
            }
            if costs.turns_before_first > 0 {
                table.add_row(vec![
                    format!("${:.2}", costs.cost_before_first_usd),
                    "(before the first message)".to_string(),
                ]);
            }
            println!("{table}");
        }
    }
    Ok(())
}

/// Collapse a message to one line of at most `max` characters for a table cell.
fn one_line(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

pub(crate) fn run_hours(
    cfg: &BurnlogConfig,
    gap_minutes: Option<i64>,
    filter: &FilterArgs,
) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let rules = RulesEngine::load_default();
    let eff_gap = gap_minutes.unwrap_or_else(|| rules.idle_minutes());
    let store = open_and_maybe_refresh(cfg, &pricing, !filter.no_refresh)?;
    let rep = query_hours_with_tz(&store, &filter.to_filter(), eff_gap, rules.use_local_tz())?;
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
    Ok(())
}

pub(crate) fn run_tools(cfg: &BurnlogConfig, other: bool, args: &FilterArgs) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let rules = RulesEngine::load_default();
    let store = open_and_maybe_refresh(cfg, &pricing, !args.no_refresh)?;
    let rep = query_tools_with_rules(&store, &args.to_filter(), &rules)?;
    if other {
        match args.format {
            OutputFormat::Json => {
                println!("{}", serde_json::to_string_pretty(&rep.other_programs)?)
            }
            OutputFormat::Csv => {
                println!("program,cost_usd,share_pct,calls");
                for p in &rep.other_programs {
                    println!(
                        "{},{:.4},{:.2},{}",
                        csv_escape(&p.program),
                        p.cost_usd,
                        p.share_pct,
                        p.calls
                    );
                }
            }
            OutputFormat::Table => {
                if rep.other_programs.is_empty() {
                    println!(
                        "no unnamed shell programs recorded yet (run `burnlog refresh` first)"
                    );
                } else {
                    let mut table = Table::new();
                    table.load_preset(UTF8_BORDERS_ONLY);
                    table.set_content_arrangement(ContentArrangement::Dynamic);
                    table.set_header(vec!["Program", "Cost", "Share", "Calls"]);
                    for p in &rep.other_programs {
                        table.add_row(vec![
                            p.program.clone(),
                            format!("${:.2}", p.cost_usd),
                            format!("{:.1}%", p.share_pct),
                            p.calls.to_string(),
                        ]);
                    }
                    println!("{table}");
                }
            }
        }
        return Ok(());
    }
    match args.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
        OutputFormat::Csv => {
            println!(
                "category,cost_usd,share_pct,calls,error_rate_pct,duration_hours,output_mb,image_mb"
            );
            for c in &rep.categories {
                println!(
                    "{},{:.4},{:.2},{},{:.2},{:.2},{:.2},{:.2}",
                    csv_escape(&c.category),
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
                "Waiting: ${:.2} ({:.1}%) | Errors: ${:.2} ({:.1}%)",
                rep.sleep_wait_usd, rep.sleep_wait_share_pct, rep.error_usd, rep.error_share_pct
            );
            if rep.ci_calls > 0 || rep.ci_waste_usd > 0.0 {
                println!(
                    "CI waits & logs: ${:.2} ({:.1}%) | Including build/test: ${:.2} ({:.1}%)",
                    rep.ci_waste_usd,
                    rep.ci_waste_share_pct,
                    rep.ci_plus_build_usd,
                    rep.ci_plus_build_share_pct
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn run_bloat(cfg: &BurnlogConfig, limit: usize, filter: &FilterArgs) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let rules = RulesEngine::load_default();
    let store = open_and_maybe_refresh(cfg, &pricing, !filter.no_refresh)?;
    let rep = query_bloat_with_rules(&store, &pricing, &filter.to_filter(), limit, &rules)?;
    match filter.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
        OutputFormat::Csv => {
            println!(
                "category,attributed_bloat_usd,share_of_total_pct,calls,injected_mb,avg_bloat_per_call_usd"
            );
            for c in &rep.by_category {
                println!(
                    "{},{:.4},{:.2},{},{:.2},{:.4}",
                    csv_escape(&c.category),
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
                "Cost",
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
                "Analyzed {} sessions | gen=${:.2} + base_ctx=${:.2} + tool_output=${:.2} == ${:.2} (delta={:.2e})",
                rep.sessions_analyzed,
                rep.direct_gen_usd,
                rep.baseline_ctx_usd,
                rep.attributed_tool_bloat_usd,
                rep.total_cost_usd,
                rep.conservation_delta_usd
            );
        }
    }
    Ok(())
}

pub(crate) fn run_roi(
    cfg: &BurnlogConfig,
    with_prs: bool,
    manifest: Option<&PathBuf>,
    filter: &FilterArgs,
) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let mut store = open_and_maybe_refresh(cfg, &pricing, !filter.no_refresh)?;
    let resolver = load_resolver(manifest)?;
    let rep = query_roi(&mut store, &resolver, &filter.to_filter(), with_prs)?;
    match filter.format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
        OutputFormat::Csv => {
            if rep.repos_scanned > 0 {
                println!(
                    "project,is_git_repo,sessions,messages,spend_usd,active_hours,cost_per_hour,cost_per_message,commits,merged_prs,net_loc,cost_per_commit,cost_per_100_loc"
                );
            } else {
                println!(
                    "project,sessions,messages,spend_usd,active_hours,cost_per_hour,cost_per_message"
                );
            }
            for r in &rep.rows {
                let cph = r
                    .cost_per_hour
                    .map(|v| format!("{v:.2}"))
                    .unwrap_or_default();
                let cpm = r
                    .cost_per_message
                    .map(|v| format!("{v:.2}"))
                    .unwrap_or_default();
                if rep.repos_scanned > 0 {
                    println!(
                        "{},{},{},{},{:.2},{:.2},{},{},{},{},{},{},{}",
                        csv_escape(&r.repo_label),
                        r.is_git_repo,
                        r.sessions,
                        r.messages,
                        r.spend_usd,
                        r.active_hours,
                        cph,
                        cpm,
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
                } else {
                    println!(
                        "{},{},{},{:.2},{:.2},{},{}",
                        csv_escape(&r.repo_label),
                        r.sessions,
                        r.messages,
                        r.spend_usd,
                        r.active_hours,
                        cph,
                        cpm
                    );
                }
            }
        }
        OutputFormat::Table => {
            let mut table = Table::new();
            table.load_preset(UTF8_BORDERS_ONLY);
            table.set_content_arrangement(ContentArrangement::Dynamic);
            if rep.repos_scanned > 0 {
                table.set_header(vec![
                    "Project",
                    "Spend",
                    "Active hrs",
                    "$/Hr",
                    "Messages",
                    "$/Msg",
                    "Commits",
                    "PRs",
                    "$/Commit",
                ]);
                for r in rep.rows.iter().take(25) {
                    table.add_row(vec![
                        r.repo_label.clone(),
                        format!("${:.2}", r.spend_usd),
                        format!("{:.1}", r.active_hours),
                        r.cost_per_hour
                            .map(|v| format!("${v:.2}"))
                            .unwrap_or_else(|| "-".into()),
                        r.messages.to_string(),
                        r.cost_per_message
                            .map(|v| format!("${v:.2}"))
                            .unwrap_or_else(|| "-".into()),
                        if r.is_git_repo {
                            r.commits.to_string()
                        } else {
                            "-".into()
                        },
                        if r.is_git_repo {
                            r.merged_prs.to_string()
                        } else {
                            "-".into()
                        },
                        r.cost_per_commit
                            .map(|v| format!("${v:.2}"))
                            .unwrap_or_else(|| "-".into()),
                    ]);
                }
                println!("{table}");
                println!(
                    "{} projects ({} git) | {:.1} active hrs | {} messages | {} commits | {} merged PRs | ${:.2} total spend",
                    rep.projects_total,
                    rep.repos_scanned,
                    rep.total_active_hours,
                    rep.total_messages,
                    rep.total_commits,
                    rep.total_merged_prs,
                    rep.total_all_spend_usd
                );
            } else {
                table.set_header(vec![
                    "Project",
                    "Spend",
                    "Active hrs",
                    "$/Hr",
                    "Messages",
                    "$/Msg",
                ]);
                for r in rep.rows.iter().take(25) {
                    table.add_row(vec![
                        r.repo_label.clone(),
                        format!("${:.2}", r.spend_usd),
                        format!("{:.1}", r.active_hours),
                        r.cost_per_hour
                            .map(|v| format!("${v:.2}"))
                            .unwrap_or_else(|| "-".into()),
                        r.messages.to_string(),
                        r.cost_per_message
                            .map(|v| format!("${v:.2}"))
                            .unwrap_or_else(|| "-".into()),
                    ]);
                }
                println!("{table}");
                println!(
                    "{} projects | {:.1} active hrs | {} messages | ${:.2} total spend",
                    rep.projects_total,
                    rep.total_active_hours,
                    rep.total_messages,
                    rep.total_all_spend_usd
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn run_audit(cfg: &BurnlogConfig, no_refresh: bool, format: OutputFormat) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let store = open_and_maybe_refresh(cfg, &pricing, !no_refresh)?;
    let roots = DiscoveryRoots::from_env();
    let rep = query_audit(&store, &roots)?;
    match format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rep)?),
        OutputFormat::Csv => {
            println!("severity,kind,summary,detail");
            for f in &rep.findings {
                println!(
                    "{},{},{},{}",
                    csv_escape(&f.severity),
                    csv_escape(&f.kind),
                    csv_escape(&f.summary),
                    csv_escape(&f.detail)
                );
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
    Ok(())
}
