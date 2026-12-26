//! Rollups, billing blocks, active hours, tool profiling, causal bloat, ROI, and audit.

pub mod audit;
pub mod bloat;
pub mod hours;
pub mod report;
pub mod roi;
pub mod rollups;
pub mod tools;

pub use audit::{AuditFinding, AuditReport, query_audit};
pub use bloat::{BloatCategoryRow, BloatReport, BloatSessionRow, query_bloat};
pub use hours::{HoursReport, query_hours};
pub use report::{
    AttributionReport, AttributionRow, SessionsPage, SessionsQuery, TopSessionRow, query_report,
    query_sessions_page, query_top,
};
pub use roi::{RoiReport, RoiRow, query_roi, scan_git_log};
pub use rollups::{
    BillingBlock, PlanSummary, QueryFilter, RollupReport, RollupRow, SourceSummary,
    StatuslineSnapshot, query_blocks, query_rollup, query_statusline,
};
pub use tools::{ToolCategoryRow, ToolsReport, TopToolCall, WasteSessionRow, query_tools};
