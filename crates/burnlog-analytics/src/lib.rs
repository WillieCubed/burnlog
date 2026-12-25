//! Rollups, billing blocks, active hours, tool profiling, causal bloat, ROI, and audit.

pub mod rollups;

pub use rollups::{
    BillingBlock, PlanSummary, QueryFilter, RollupReport, RollupRow, SourceSummary,
    StatuslineSnapshot, query_blocks, query_rollup, query_statusline,
};
