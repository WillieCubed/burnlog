//! Common query filter parsing shared across CLI, analytics, and web API endpoints.

use chrono::{TimeZone, Utc};

/// Common query filters shared across CLI and web API endpoints.
#[derive(Debug, Clone, Default)]
pub struct QueryFilter {
    pub since: Option<String>,
    pub until: Option<String>,
    pub device: Option<String>,
    pub source: Option<String>,
    pub model: Option<String>,
    pub include_undated: bool,
}

impl QueryFilter {
    pub fn bounds_ms(&self) -> (Option<i64>, Option<i64>) {
        let since_ms = self.since.as_deref().and_then(parse_date_start_ms);
        let until_ms = self.until.as_deref().and_then(parse_date_end_ms);
        (since_ms, until_ms)
    }
}

fn parse_date_start_ms(s: &str) -> Option<i64> {
    let parts: Vec<i32> = s.split('-').filter_map(|p| p.parse().ok()).collect();
    if parts.len() == 3 {
        Utc.with_ymd_and_hms(parts[0], parts[1] as u32, parts[2] as u32, 0, 0, 0)
            .single()
            .map(|d| d.timestamp_millis())
    } else {
        None
    }
}

fn parse_date_end_ms(s: &str) -> Option<i64> {
    let parts: Vec<i32> = s.split('-').filter_map(|p| p.parse().ok()).collect();
    if parts.len() == 3 {
        Utc.with_ymd_and_hms(parts[0], parts[1] as u32, parts[2] as u32, 23, 59, 59)
            .single()
            .map(|d| d.timestamp_millis() + 999)
    } else {
        None
    }
}
