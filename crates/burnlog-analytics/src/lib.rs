//! Rollups, billing blocks, active hours, tool profiling, causal bloat, ROI, insights, outcomes, and audit.

pub mod audit;
pub mod bloat;
pub mod cache;
pub mod distribution;
pub mod filter;
pub mod git;
pub mod hours;
pub mod insights;
pub mod labels;
pub mod messages;
pub mod models;
pub mod outcomes;
pub mod report;
pub mod roi;
pub mod rollups;
pub mod sessions;
pub mod shared;
pub mod tools;
pub mod workmode;

pub use audit::{AuditFinding, AuditReport, query_audit};
pub use bloat::{
    BloatCategoryRow, BloatReport, BloatSessionRow, query_bloat, query_bloat_with_rules,
};
pub use cache::{CacheEfficiency, query_cache};
pub use distribution::{CostDistribution, compute_distribution};
pub use filter::QueryFilter;
pub use git::{parse_pr_number_from_subject, scan_git_log};
pub use hours::{HoursReport, query_hours, query_hours_with_tz};
pub use insights::{
    ConcurrencyBreakdown, ContextTaxBreakdown, DeviceRow, HeatmapCell, InsightsReport,
    SubagentBreakdown, WasteBreakdown, query_insights, query_insights_with_rules,
};
pub use labels::{LabelRow, LabelsReport, query_labels};
pub use messages::{MessageCost, MessageCosts, cost_by_message};
pub use models::{ModelBreakdown, ModelRow, query_models};
pub use outcomes::{OutcomeItem, OutcomesReport, ProjectOutcomesRow, query_outcomes};
pub use report::{AttributionReport, AttributionRow, query_report};
pub use roi::{RoiReport, RoiRow, query_roi};
pub use rollups::{
    BillingBlock, PlanSummary, RollupReport, RollupRow, SourceSummary, StatuslineSnapshot,
    query_blocks, query_rollup, query_rollup_by_model, query_rollup_by_model_with_tz,
    query_rollup_with_tz, query_statusline, query_statusline_with_tz,
};
pub use sessions::{SessionsPage, SessionsQuery, TopSessionRow, query_sessions_page, query_top};
pub use shared::{filtered_deduped_sessions, session_matches_bounds};
pub use tools::{
    ToolCategoryRow, ToolsReport, TopToolCall, UnnamedProgramRow, WasteSessionRow, query_tools,
    query_tools_with_rules,
};
pub use workmode::{WORK_MODES, WorkModeRow, canonical_work_mode, classify_work_mode};
