//! Core types, configuration, path normalization, and SQLite WAL storage.

pub mod config;
pub mod model;
pub mod paths;
pub mod rules;
pub mod store;

pub use config::{BurnlogConfig, DeviceConfig, DevicesConfig, ProjectsManifest};
pub use model::{
    FileCursor, GitOutcome, OutcomeRecord, ParseBatch, SessionIdentity, SessionRecord, SyncPeer,
    TokenCounts, ToolCallRecord, TurnRecord, UserMessage, canonical_dedup_key, make_session_key,
    mcp_category,
};
pub use paths::{
    DiscoveryRoots, cache_dir, config_dir, ensure_parent_dir, expand_home, index_db_path,
    local_device_id, local_home, normalize_home_tilde,
};
pub use rules::{
    CategoryMatch, CategoryRule, CollectRules, DEFAULT_IDLE_MINUTES, LabelRule, RuleDescriptor,
    RulesConfig, RulesEngine, TimeRules, builtin_category_rules,
};
pub use store::{IndexStore, SCHEMA_VERSION, now_ms, open_readonly_sqlite};

/// Crate version shared across the workspace.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_populated() {
        assert!(!VERSION.is_empty());
    }
}
