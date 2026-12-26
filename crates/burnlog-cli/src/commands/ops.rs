use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};
use burnlog_adapters::{AdapterContext, run_indexer};
use burnlog_analytics::{QueryFilter, query_report};
use burnlog_attribution::ManifestResolver;
use burnlog_core::{
    BurnlogConfig, DevicesConfig, DiscoveryRoots, IndexStore, ProjectsManifest, config_dir,
};
use burnlog_pricing::{PricingResolver, pricing_cache_path, update_pricing_cache};
use burnlog_sync::{
    export_bundle_zstd, import_legacy_v03, pull_folder, pull_s3_peer, pull_ssh, push_folder,
    push_s3,
};
use comfy_table::{Cell, Table, presets::UTF8_BORDERS_ONLY};

use crate::cli::{PricingCmd, SyncCmd};
use crate::commands::open_and_maybe_refresh;
use crate::format::fmt_opt;

pub(crate) fn run_refresh(cfg: &BurnlogConfig) -> Result<()> {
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

pub(crate) fn run_pricing(action: PricingCmd) -> Result<()> {
    match action {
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
    }
    Ok(())
}
