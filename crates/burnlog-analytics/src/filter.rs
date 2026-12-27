//! Common query filter parsing shared across CLI, analytics, and web API endpoints.

use chrono::{Local, TimeZone, Utc};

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
        self.bounds_ms_in_tz(false)
    }

    pub fn bounds_ms_in_tz(&self, use_local_tz: bool) -> (Option<i64>, Option<i64>) {
        let since_ms = self
            .since
            .as_deref()
            .and_then(|s| parse_date_start_ms(s, use_local_tz));
        let until_ms = self
            .until
            .as_deref()
            .and_then(|s| parse_date_end_ms(s, use_local_tz));
        (since_ms, until_ms)
    }
}

fn parse_date_start_ms(s: &str, use_local_tz: bool) -> Option<i64> {
    let parts: Vec<i32> = s.split('-').filter_map(|p| p.parse().ok()).collect();
    if parts.len() == 3 {
        if use_local_tz {
            Local
                .with_ymd_and_hms(parts[0], parts[1] as u32, parts[2] as u32, 0, 0, 0)
                .earliest()
                .map(|d| d.timestamp_millis())
        } else {
            Utc.with_ymd_and_hms(parts[0], parts[1] as u32, parts[2] as u32, 0, 0, 0)
                .single()
                .map(|d| d.timestamp_millis())
        }
    } else {
        None
    }
}

fn parse_date_end_ms(s: &str, use_local_tz: bool) -> Option<i64> {
    let parts: Vec<i32> = s.split('-').filter_map(|p| p.parse().ok()).collect();
    if parts.len() == 3 {
        if use_local_tz {
            Local
                .with_ymd_and_hms(parts[0], parts[1] as u32, parts[2] as u32, 23, 59, 59)
                .latest()
                .map(|d| d.timestamp_millis() + 999)
        } else {
            Utc.with_ymd_and_hms(parts[0], parts[1] as u32, parts[2] as u32, 23, 59, 59)
                .single()
                .map(|d| d.timestamp_millis() + 999)
        }
    } else {
        None
    }
}
