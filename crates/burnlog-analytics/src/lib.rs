//! Rollups, billing blocks, active hours, tool profiling, causal bloat, ROI, and audit.

pub mod hours;
pub mod report;
pub mod rollups;

pub use hours::{HoursReport, query_hours};
pub use report::{AttributionReport, AttributionRow, TopSessionRow, query_report, query_top};
pub use rollups::{
    BillingBlock, PlanSummary, QueryFilter, RollupReport, RollupRow, SourceSummary,
    StatuslineSnapshot, query_blocks, query_rollup, query_statusline,
};
