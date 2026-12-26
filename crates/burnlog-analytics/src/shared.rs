//! Shared session filtering and deduplication helpers for analytics queries.

use anyhow::Result;
use burnlog_attribution::dedupe_sessions;
use burnlog_core::{IndexStore, SessionRecord};

use crate::filter::QueryFilter;

/// Check whether a session overlaps `[since_ms, until_ms]`, respecting `include_undated`.
pub fn session_matches_bounds(
    s: &SessionRecord,
    since_ms: Option<i64>,
    until_ms: Option<i64>,
    include_undated: bool,
) -> bool {
    if since_ms.is_none() && until_ms.is_none() {
        return true;
    }
    if s.started_at_ms <= 0 {
        return include_undated;
    }
    let end = s.ended_at_ms.max(s.started_at_ms);
    if let Some(lo) = since_ms
        && end < lo
    {
        return false;
    }
    if let Some(hi) = until_ms
        && s.started_at_ms > hi
    {
        return false;
    }
    true
}

/// Filter by `device` before cross-device deduplication, then apply `source` and `bounds_ms`.
pub fn filtered_deduped_sessions(
    store: &IndexStore,
    filter: &QueryFilter,
) -> Result<Vec<SessionRecord>> {
    let raw = store.list_sessions(filter.device.as_deref())?;
    let (deduped, _) = dedupe_sessions(raw, filter.device.as_deref());
    let (since_ms, until_ms) = filter.bounds_ms();
    Ok(deduped
        .into_iter()
        .filter(|s| {
            filter
                .source
                .as_deref()
                .map(|src| s.source == src)
                .unwrap_or(true)
        })
        .filter(|s| session_matches_bounds(s, since_ms, until_ms, filter.include_undated))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::ParseBatch;
    use chrono::TimeZone;

    fn ts(y: i32, m: u32, d: u32) -> i64 {
        chrono::Utc
            .with_ymd_and_hms(y, m, d, 12, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis()
    }

    fn make_session(
        dev: &str,
        source: &str,
        id: &str,
        start: i64,
        end: i64,
        cost: f64,
    ) -> SessionRecord {
        SessionRecord {
            session_key: format!("{dev}:{source}:{id}"),
            device_id: dev.into(),
            source: source.into(),
            native_id: id.into(),
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: None,
            org: None,
            project: None,
            repo: None,
            started_at_ms: start,
            ended_at_ms: end,
            duration_active_ms: 0,
            total_cost_usd: cost,
            is_local_model: false,
            raw_extra_json: None,
            work_mode: None,
            user_prompts: 0,
        }
    }

    #[test]
    fn filters_device_before_dedupe_then_source_and_bounds() {
        let mut store = IndexStore::open_in_memory().unwrap();
        store
            .upsert_parse_batch(&ParseBatch {
                sessions: vec![
                    make_session(
                        "dev-a",
                        "claude",
                        "shared",
                        ts(2026, 11, 10),
                        ts(2026, 11, 10),
                        1.0,
                    ),
                    make_session(
                        "dev-b",
                        "claude",
                        "shared",
                        ts(2026, 11, 10),
                        ts(2026, 11, 10),
                        9.0,
                    ),
                    make_session(
                        "dev-a",
                        "codex",
                        "other",
                        ts(2026, 11, 10),
                        ts(2026, 11, 10),
                        2.0,
                    ),
                    make_session("dev-a", "claude", "undated", 0, 0, 3.0),
                ],
                ..Default::default()
            })
            .unwrap();

        // Device filter runs before dedupe so dev-a's lower-cost record survives.
        let dev_a = filtered_deduped_sessions(
            &store,
            &QueryFilter {
                device: Some("dev-a".into()),
                source: Some("claude".into()),
                since: Some("2026-11-09".into()),
                until: Some("2026-11-11".into()),
                ..QueryFilter::default()
            },
        )
        .unwrap();
        assert_eq!(dev_a.len(), 1);
        assert_eq!(dev_a[0].session_key, "dev-a:claude:shared");

        // include_undated surfaces the timestamp-0 session within bounds.
        let with_undated = filtered_deduped_sessions(
            &store,
            &QueryFilter {
                device: Some("dev-a".into()),
                source: Some("claude".into()),
                since: Some("2026-11-09".into()),
                until: Some("2026-11-11".into()),
                include_undated: true,
                ..QueryFilter::default()
            },
        )
        .unwrap();
        assert_eq!(with_undated.len(), 2);

        // Without device filter, dedupe picks the higher-cost dev-b copy.
        let all = filtered_deduped_sessions(
            &store,
            &QueryFilter {
                source: Some("claude".into()),
                since: Some("2026-11-09".into()),
                until: Some("2026-11-11".into()),
                ..QueryFilter::default()
            },
        )
        .unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].session_key, "dev-b:claude:shared");
    }
}
