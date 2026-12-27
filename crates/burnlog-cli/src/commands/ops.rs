use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use burnlog_adapters::{AdapterContext, run_indexer_with_rules};
use burnlog_analytics::{QueryFilter, query_report};
use burnlog_attribution::ManifestResolver;
use burnlog_core::{
    BurnlogConfig, DevicesConfig, DiscoveryRoots, IndexStore, OutcomeRecord, ProjectsManifest,
    RulesEngine, TokenCounts, config_dir, now_ms,
};
use burnlog_pricing::{PricingResolver, pricing_cache_path, update_pricing_cache};
use burnlog_sync::{
    export_bundle_zstd, import_chatgpt_export, import_claude_web_export, import_legacy_v03,
    import_ollama_export, pull_folder, pull_s3_peer, pull_ssh, push_folder, push_s3,
};
use comfy_table::{Cell, Table, presets::UTF8_BORDERS_ONLY};

use crate::cli::{ImportFormat, OutcomeCmd, OutputFormat, PricingCmd, SyncCmd};
use crate::commands::open_and_maybe_refresh;
use crate::format::{csv_escape, fmt_opt};

pub(crate) fn run_refresh(cfg: &BurnlogConfig) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let mut store = IndexStore::open(&cfg.index_path)?;
    let roots = DiscoveryRoots::from_env();
    let rules = RulesEngine::load_default();
    let ctx = AdapterContext {
        device_id: cfg.device_id.clone(),
        local_home: burnlog_core::local_home(),
    };
    let stats = run_indexer_with_rules(&mut store, &roots, &pricing, &ctx, &rules)?;
    println!(
        "indexed {} updated / {} discovered files ({} sessions, {} turns, {} tool calls) in {} ms",
        stats.files_updated,
        stats.files_discovered,
        stats.sessions_touched,
        stats.turns_written,
        stats.tool_calls_written,
        stats.elapsed_ms
    );
    if let Some(notice) = rules.skipped_notice() {
        eprintln!("{notice}");
    }
    if stats.files_errored > 0 {
        eprintln!(
            "warning: {} file(s) failed to parse (see warnings above)",
            stats.files_errored
        );
    }
    Ok(())
}

pub(crate) fn run_ui(cfg: BurnlogConfig, port: u16, no_open: bool) -> Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(burnlog_ui::serve(cfg, port, !no_open))?;
    Ok(())
}

pub(crate) fn run_export(
    cfg: &BurnlogConfig,
    since_cursor: i64,
    format: &str,
    out: Option<PathBuf>,
) -> Result<()> {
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
    Ok(())
}

fn expand_sync_path(path: PathBuf) -> PathBuf {
    PathBuf::from(burnlog_core::expand_home(&path.to_string_lossy(), None))
}

fn pull_ssh_with_warning(store: &mut IndexStore, host: &str, remote_bin: &str, since_cursor: i64) {
    match pull_ssh(store, host, remote_bin, since_cursor) {
        Ok(s) => println!(
            "pulled {} sessions, {} turns, {} tool calls from ssh:{host}",
            s.sessions, s.turns, s.tool_calls
        ),
        Err(e) => {
            eprintln!("warning: {e} (keeping previously cached peer data intact)")
        }
    }
}

pub(crate) fn run_sync(cfg: &BurnlogConfig, action: SyncCmd) -> Result<()> {
    match action {
        SyncCmd::Push {
            dir,
            s3,
            since_cursor,
        } => {
            let store = IndexStore::open_readonly(&cfg.index_path)?;
            let dev_cfg = DevicesConfig::load_default()
                .map(|(_, c)| c)
                .unwrap_or_default();
            let eff_dir = dir
                .or_else(|| dev_cfg.sync.folder.map(PathBuf::from))
                .map(expand_sync_path);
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
            let dev_cfg = DevicesConfig::load_default()
                .map(|(_, c)| c)
                .unwrap_or_default();
            if let Some(host) = peer {
                let bin = remote_bin
                    .or_else(|| {
                        dev_cfg
                            .devices
                            .iter()
                            .find(|d| d.name == host || d.ssh.as_deref() == Some(host.as_str()))
                            .and_then(|d| d.burnlog_bin.clone())
                    })
                    .unwrap_or_else(|| "burnlog".to_string());
                pull_ssh_with_warning(&mut store, &host, &bin, since_cursor);
            } else if let Some(d) = dir.map(expand_sync_path) {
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
                let mut did_any = false;
                for dev in &dev_cfg.devices {
                    if dev.local || dev.name == cfg.device_id {
                        continue;
                    }
                    if let Some(host) = dev.ssh.as_deref().filter(|s| !s.is_empty()) {
                        let bin = dev.burnlog_bin.as_deref().unwrap_or("burnlog");
                        pull_ssh_with_warning(&mut store, host, bin, since_cursor);
                        did_any = true;
                    }
                }
                if let Some(folder) = dev_cfg.sync.folder.filter(|s| !s.is_empty()) {
                    let d = expand_sync_path(PathBuf::from(folder));
                    let list = pull_folder(&mut store, &d, &cfg.device_id)?;
                    println!("pulled {} bundle(s) from {}", list.len(), d.display());
                    did_any = true;
                }
                if let Some(uri) = dev_cfg.sync.s3_uri.filter(|s| !s.is_empty()) {
                    if let Some(pid) = peer_id {
                        let s = pull_s3_peer(&mut store, &uri, &pid)?;
                        println!(
                            "pulled {} sessions, {} turns from s3:{pid}",
                            s.sessions, s.turns
                        );
                        did_any = true;
                    } else {
                        for dev in &dev_cfg.devices {
                            if dev.local || dev.name == cfg.device_id {
                                continue;
                            }
                            match pull_s3_peer(&mut store, &uri, &dev.name) {
                                Ok(s) => println!(
                                    "pulled {} sessions, {} turns from s3:{}",
                                    s.sessions, s.turns, dev.name
                                ),
                                Err(e) => eprintln!(
                                    "warning: {e} (keeping previously cached peer data intact)"
                                ),
                            }
                            did_any = true;
                        }
                    }
                }
                if !did_any {
                    anyhow::bail!(
                        "specify --peer <host>, --dir <path>, or --s3 s3://<bucket>/<prefix>"
                    );
                }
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
    }
    Ok(())
}

pub(crate) fn run_init(force: bool) -> Result<()> {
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
    Ok(())
}

pub(crate) fn run_group(
    cfg: &BurnlogConfig,
    manifest: Option<&PathBuf>,
    no_refresh: bool,
) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let store = open_and_maybe_refresh(cfg, &pricing, !no_refresh)?;
    let target_path = manifest
        .cloned()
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
    Ok(())
}

pub(crate) fn run_doctor(cfg: &BurnlogConfig) -> Result<()> {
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
    let claude_dir = roots
        .claude_projects
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| roots.home.join(".claude"));
    let claude_settings = claude_dir.join("settings.json");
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

pub(crate) fn run_pricing(cfg: &BurnlogConfig, action: PricingCmd) -> Result<()> {
    match action {
        PricingCmd::Update { reprice } => {
            let snap = update_pricing_cache()?;
            println!(
                "updated pricing cache ({} models) at {}",
                snap.models.len(),
                pricing_cache_path().display()
            );
            if reprice {
                if !cfg.index_path.is_file() {
                    println!(
                        "no index found at {} (skipping reprice)",
                        cfg.index_path.display()
                    );
                    return Ok(());
                }
                let pricing = PricingResolver::load_default()?;
                let mut store = IndexStore::open(&cfg.index_path)?;
                let stats = reprice_store(&mut store, &pricing)?;
                println!(
                    "repriced {} / {} non-local turns across {} sessions ({} newly priced, {} still unpriced)",
                    stats.turns_updated,
                    stats.turns_scanned,
                    stats.sessions_touched,
                    stats.newly_priced,
                    stats.still_unpriced
                );
            }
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
    }
    Ok(())
}

struct RepriceStats {
    turns_scanned: usize,
    turns_updated: usize,
    sessions_touched: usize,
    newly_priced: usize,
    still_unpriced: usize,
}

fn reprice_store(store: &mut IndexStore, pricing: &PricingResolver) -> Result<RepriceStats> {
    let mut stats = RepriceStats {
        turns_scanned: 0,
        turns_updated: 0,
        sessions_touched: 0,
        newly_priced: 0,
        still_unpriced: 0,
    };
    let mut updates: Vec<(String, String, f64, bool)> = Vec::new();
    let mut touched_set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    {
        let mut stmt = store.conn().prepare(
            "SELECT t.session_key, t.turn_id, t.model,
                    t.input_tokens, t.output_tokens, t.cache_read_tokens,
                    t.cache_write_5m_tokens, t.cache_write_1h_tokens, t.reasoning_tokens,
                    t.cost_usd, t.is_unpriced
             FROM turns t
             LEFT JOIN sessions s ON s.session_key = t.session_key
             WHERE COALESCE(s.is_local_model, 0) = 0",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                TokenCounts {
                    input: r.get::<_, i64>(3)?.max(0) as u64,
                    output: r.get::<_, i64>(4)?.max(0) as u64,
                    cache_read: r.get::<_, i64>(5)?.max(0) as u64,
                    cache_write_5m: r.get::<_, i64>(6)?.max(0) as u64,
                    cache_write_1h: r.get::<_, i64>(7)?.max(0) as u64,
                    reasoning: r.get::<_, i64>(8)?.max(0) as u64,
                },
                r.get::<_, f64>(9)?,
                r.get::<_, i32>(10)? != 0,
            ))
        })?;
        for row in rows {
            let (sk, tid, model, tokens, old_cost, old_unpriced) = row?;
            stats.turns_scanned += 1;
            let (new_cost, new_unpriced) =
                pricing.reprice_cost(&model, &tokens, None, Some(old_cost));
            if new_unpriced {
                stats.still_unpriced += 1;
            } else if old_unpriced {
                stats.newly_priced += 1;
            }
            if (new_cost - old_cost).abs() > 1e-12 || new_unpriced != old_unpriced {
                touched_set.insert(sk.clone());
                updates.push((sk, tid, new_cost, new_unpriced));
            }
        }
    }

    if !updates.is_empty() {
        let conn = store.conn();
        let tx = conn.unchecked_transaction()?;
        {
            let mut upd = tx.prepare_cached(
                "UPDATE turns SET cost_usd = ?1, is_unpriced = ?2 WHERE session_key = ?3 AND turn_id = ?4",
            )?;
            for (sk, tid, cost, unpriced) in &updates {
                upd.execute((*cost, *unpriced as i32, sk.as_str(), tid.as_str()))?;
            }
        }
        tx.commit()?;
        stats.turns_updated = updates.len();
    }

    let touched: Vec<String> = touched_set.into_iter().collect();
    stats.sessions_touched = touched.len();
    if !touched.is_empty() {
        store.recompute_session_rollups(&touched)?;
    }
    Ok(stats)
}

pub(crate) fn run_outcome(cfg: &BurnlogConfig, action: OutcomeCmd) -> Result<()> {
    match action {
        OutcomeCmd::Add {
            project,
            kind,
            title,
            count,
            date,
        } => {
            let project_key = project.trim();
            let kind_val = kind.trim();
            let title_val = title.trim();
            if project_key.is_empty() {
                anyhow::bail!("--project must not be empty");
            }
            if kind_val.is_empty() {
                anyhow::bail!("--kind must not be empty");
            }
            if title_val.is_empty() {
                anyhow::bail!("--title must not be empty");
            }
            let occurred_ms = match date.as_deref() {
                Some(raw) => parse_outcome_date_ms(raw)?,
                None => now_ms(),
            };
            let id = make_outcome_id(project_key, kind_val, title_val, occurred_ms, count);
            let record = OutcomeRecord {
                id: id.clone(),
                project_key: project_key.to_string(),
                kind: kind_val.to_string(),
                title: title_val.to_string(),
                occurred_ms,
                count,
                source: "manual".to_string(),
                metadata: None,
            };
            let store = IndexStore::open(&cfg.index_path)?;
            store.insert_outcome(&record)?;
            println!("recorded outcome {id}: {project_key} [{kind_val}] x{count} ({title_val})");
        }
        OutcomeCmd::List {
            project,
            since,
            until,
            format,
        } => {
            let since_ms = since.as_deref().map(parse_outcome_date_ms).transpose()?;
            let until_ms = until
                .as_deref()
                .map(|raw| parse_outcome_date_ms(raw).map(|ms| ms + 43_199_999))
                .transpose()?;
            let since_start_ms = since_ms.map(|ms| ms - 43_200_000);
            let store = IndexStore::open_readonly(&cfg.index_path)?;
            let items = store.list_outcomes(project.as_deref(), since_start_ms, until_ms)?;
            match format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&items)?),
                OutputFormat::Csv => {
                    println!("id,project_key,kind,count,occurred_ms,source,title");
                    for o in &items {
                        println!(
                            "{},{},{},{},{},{},{}",
                            csv_escape(&o.id),
                            csv_escape(&o.project_key),
                            csv_escape(&o.kind),
                            o.count,
                            o.occurred_ms,
                            csv_escape(&o.source),
                            csv_escape(&o.title)
                        );
                    }
                }
                OutputFormat::Table => {
                    if items.is_empty() {
                        println!("no outcomes recorded");
                    } else {
                        let mut table = Table::new();
                        table.load_preset(UTF8_BORDERS_ONLY);
                        table.set_header(vec!["ID", "Date", "Project", "Kind", "Count", "Title"]);
                        for o in &items {
                            let date = format_utc_date(o.occurred_ms);
                            table.add_row(vec![
                                o.id.clone(),
                                date,
                                o.project_key.clone(),
                                o.kind.clone(),
                                o.count.to_string(),
                                o.title.clone(),
                            ]);
                        }
                        println!("{table}");
                    }
                }
            }
        }
        OutcomeCmd::Remove { id } => {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                anyhow::bail!("outcome id must not be empty");
            }
            let store = IndexStore::open(&cfg.index_path)?;
            if store.delete_outcome(trimmed)? {
                println!("removed outcome {trimmed}");
            } else {
                anyhow::bail!("no outcome found with id '{trimmed}'");
            }
        }
    }
    Ok(())
}

fn parse_outcome_date_ms(raw: &str) -> Result<i64> {
    let parts: Vec<&str> = raw.trim().split('-').collect();
    if parts.len() != 3 {
        anyhow::bail!("invalid --date '{raw}' (expected YYYY-MM-DD)");
    }
    let y: i64 = parts[0]
        .parse()
        .with_context(|| format!("invalid year in --date '{raw}'"))?;
    let m: i64 = parts[1]
        .parse()
        .with_context(|| format!("invalid month in --date '{raw}'"))?;
    let d: i64 = parts[2]
        .parse()
        .with_context(|| format!("invalid day in --date '{raw}'"))?;
    if !(1..=12).contains(&m) {
        anyhow::bail!("invalid month in --date '{raw}'");
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    let max_day = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => unreachable!(),
    };
    if !(1..=max_day).contains(&d) {
        anyhow::bail!("invalid calendar date in --date '{raw}'");
    }
    // Howard Hinnant's civil-to-days conversion (UTC noon so the date sits inside [00:00, 23:59]).
    let y_adj = y - i64::from(m <= 2);
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Ok(days * 86_400_000 + 43_200_000)
}

/// Format UTC epoch milliseconds as `YYYY-MM-DD` (Howard Hinnant's civil_from_days).
fn format_utc_date(ms: i64) -> String {
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

fn make_outcome_id(
    project_key: &str,
    kind: &str,
    title: &str,
    occurred_ms: i64,
    count: u64,
) -> String {
    let mut h = DefaultHasher::new();
    project_key.hash(&mut h);
    kind.hash(&mut h);
    title.hash(&mut h);
    occurred_ms.hash(&mut h);
    count.hash(&mut h);
    format!("manual-{occurred_ms}-{:016x}", h.finish())
}

pub(crate) fn run_import(cfg: &BurnlogConfig, format: ImportFormat, path: &Path) -> Result<()> {
    let mut store = IndexStore::open(&cfg.index_path)?;
    let (label, summary) = match format {
        ImportFormat::Chatgpt => (
            "chatgpt",
            import_chatgpt_export(&mut store, &cfg.device_id, path)?,
        ),
        ImportFormat::ClaudeExport => (
            "claude-export",
            import_claude_web_export(&mut store, &cfg.device_id, path)?,
        ),
        ImportFormat::Ollama => (
            "ollama",
            import_ollama_export(&mut store, &cfg.device_id, path)?,
        ),
    };
    println!(
        "imported {label} export from {}: {} sessions, {} turns",
        path.display(),
        summary.sessions,
        summary.turns
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use burnlog_core::{ParseBatch, SessionRecord, TurnRecord};
    use burnlog_pricing::ModelPrice;

    #[test]
    fn outcome_date_parser_validates_format() {
        let ms = parse_outcome_date_ms("2026-11-10").unwrap();
        assert_eq!(format_utc_date(ms), "2026-11-10");
        assert!(parse_outcome_date_ms("2026-13-01").is_err());
        assert!(parse_outcome_date_ms("not-a-date").is_err());
    }

    #[test]
    fn load_resolver_propagates_explicit_manifest_error() {
        let missing = PathBuf::from("/tmp/definitely-missing-burnlog-manifest-xyz.toml");
        assert!(crate::commands::load_resolver(Some(&missing)).is_err());
    }

    #[test]
    fn reprice_store_updates_non_local_turns_and_skips_local_models() {
        let mut store = IndexStore::open_in_memory().unwrap();
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![
                    SessionRecord {
                        session_key: "dev-a:claude:s1".into(),
                        device_id: "dev-a".into(),
                        source: "claude".into(),
                        native_id: "s1".into(),
                        parent_session_key: None,
                        title_redacted: None,
                        cwd_primary: None,
                        org: None,
                        project: None,
                        repo: None,
                        started_at_ms: 1000,
                        ended_at_ms: 2000,
                        duration_active_ms: 1000,
                        total_cost_usd: 0.0,
                        is_local_model: false,
                        raw_extra_json: None,
                        work_mode: None,
                        user_prompts: 1,
                    },
                    SessionRecord {
                        session_key: "dev-a:ollama:l1".into(),
                        device_id: "dev-a".into(),
                        source: "ollama".into(),
                        native_id: "l1".into(),
                        parent_session_key: None,
                        title_redacted: None,
                        cwd_primary: None,
                        org: None,
                        project: None,
                        repo: None,
                        started_at_ms: 1000,
                        ended_at_ms: 2000,
                        duration_active_ms: 1000,
                        total_cost_usd: 0.0,
                        is_local_model: true,
                        raw_extra_json: None,
                        work_mode: None,
                        user_prompts: 1,
                    },
                ],
                turns: vec![
                    TurnRecord {
                        session_key: "dev-a:claude:s1".into(),
                        turn_id: "t1".into(),
                        parent_turn_id: None,
                        model: "model-a".into(),
                        timestamp_ms: 1000,
                        cwd: None,
                        tokens: TokenCounts {
                            input: 1_000_000,
                            output: 0,
                            ..Default::default()
                        },
                        cost_usd: 0.0,
                        is_unpriced: true,
                        duration_ms: None,
                        is_sidechain: false,
                        request_key: None,
                    },
                    TurnRecord {
                        session_key: "dev-a:ollama:l1".into(),
                        turn_id: "t1".into(),
                        parent_turn_id: None,
                        model: "local-m1".into(),
                        timestamp_ms: 1000,
                        cwd: None,
                        tokens: TokenCounts {
                            input: 5_000,
                            ..Default::default()
                        },
                        cost_usd: 0.0,
                        is_unpriced: false,
                        duration_ms: None,
                        is_sidechain: false,
                        request_key: None,
                    },
                ],
                ..Default::default()
            })
            .unwrap();

        let mut models = BTreeMap::new();
        models.insert(
            "model-a".into(),
            ModelPrice {
                input_per_m: Some(4.0),
                output_per_m: Some(12.0),
                ..Default::default()
            },
        );
        let pricing = PricingResolver::from_models(models);
        let stats = reprice_store(&mut store, &pricing).unwrap();
        assert_eq!(stats.turns_scanned, 1);
        assert_eq!(stats.turns_updated, 1);
        assert_eq!(stats.newly_priced, 1);
        assert_eq!(stats.still_unpriced, 0);

        let cloud_turns = store.list_turns_for_session("dev-a:claude:s1").unwrap();
        assert!((cloud_turns[0].cost_usd - 4.0).abs() < 1e-9);
        assert!(!cloud_turns[0].is_unpriced);
        let local_turns = store.list_turns_for_session("dev-a:ollama:l1").unwrap();
        assert!(!local_turns[0].is_unpriced);
        let sessions = store.list_sessions(None).unwrap();
        let cloud_sess = sessions
            .iter()
            .find(|s| s.session_key == "dev-a:claude:s1")
            .unwrap();
        assert!((cloud_sess.total_cost_usd - 4.0).abs() < 1e-9);
    }
}
