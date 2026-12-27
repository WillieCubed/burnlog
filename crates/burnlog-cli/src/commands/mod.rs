pub(crate) mod analytics;
pub(crate) mod ops;
pub(crate) mod rules;

use std::path::PathBuf;

use anyhow::Result;
use burnlog_adapters::{AdapterContext, run_indexer_with_rules};
use burnlog_attribution::ManifestResolver;
use burnlog_core::{BurnlogConfig, DiscoveryRoots, IndexStore, ProjectsManifest, RulesEngine};
use burnlog_pricing::PricingResolver;

pub(crate) fn open_and_maybe_refresh(
    cfg: &BurnlogConfig,
    pricing: &PricingResolver,
    refresh: bool,
) -> Result<IndexStore> {
    let mut store = IndexStore::open(&cfg.index_path)?;
    if refresh {
        let roots = DiscoveryRoots::from_env();
        let rules = RulesEngine::load_default();
        let ctx = AdapterContext {
            device_id: cfg.device_id.clone(),
            local_home: burnlog_core::local_home(),
        };
        let stats = run_indexer_with_rules(&mut store, &roots, pricing, &ctx, &rules)?;
        if stats.files_errored > 0 {
            eprintln!(
                "warning: {} file(s) failed to parse during refresh",
                stats.files_errored
            );
        }
    }
    Ok(store)
}

pub(crate) fn load_resolver(manifest_path: Option<&PathBuf>) -> Result<ManifestResolver> {
    let manifest = if let Some(p) = manifest_path {
        ProjectsManifest::load(p)?
    } else {
        ProjectsManifest::load_default()
            .map(|(_, m)| m)
            .unwrap_or_default()
    };
    let mut resolver = ManifestResolver::new(manifest);
    resolver.discover_local_git_remotes();
    Ok(resolver)
}
