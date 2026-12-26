//! Legacy Python v0.3.0 `ccusage.json` and `meta.json` importer.

use std::fs;
use std::path::Path;

use anyhow::Result;
use burnlog_core::{
    IndexStore, ParseBatch, SessionRecord, SyncPeer, TokenCounts, TurnRecord, now_ms,
};
use chrono::DateTime;

use crate::bundle::ImportSummary;

/// Import a legacy Python v0.3.0 `ccusage.json` + `meta.json` pair for offline peers.
pub fn import_legacy_v03(
    store: &mut IndexStore,
    device_id: &str,
    ccusage_path: &Path,
    meta_path: &Path,
) -> Result<ImportSummary> {
    let cc_raw: serde_json::Value = serde_json::from_str(&fs::read_to_string(ccusage_path)?)?;
    let meta_raw: serde_json::Value = serde_json::from_str(&fs::read_to_string(meta_path)?)?;
    let mut batch = ParseBatch::default();
    let mut summary = ImportSummary {
        device_id: device_id.to_string(),
        ..Default::default()
    };

    if let Some(rows) = cc_raw.get("session").and_then(|v| v.as_array()) {
        for r in rows {
            let source = r.get("agent").and_then(|v| v.as_str()).unwrap_or("unknown");
            let native_id = r
                .get("period")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let total_cost = r.get("totalCost").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let cwd = meta_raw
                .get(source)
                .and_then(|m| m.get(native_id))
                .and_then(|e| e.get("cwd").or_else(|| e.get("directory")))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let sk = burnlog_core::make_session_key(device_id, source, native_id);
            let stamp = r
                .get("metadata")
                .and_then(|m| m.get("lastActivity").or_else(|| m.get("firstActivity")))
                .and_then(|v| v.as_str())
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.timestamp_millis())
                .unwrap_or(0);
            summary.max_cursor_ms = summary.max_cursor_ms.max(stamp);
            summary.sessions += 1;
            batch.sessions.push(SessionRecord {
                session_key: sk.clone(),
                device_id: device_id.to_string(),
                source: source.to_string(),
                native_id: native_id.to_string(),
                parent_session_key: None,
                title_redacted: None,
                cwd_primary: cwd.clone(),
                org: None,
                project: None,
                repo: None,
                started_at_ms: stamp,
                ended_at_ms: stamp,
                duration_active_ms: 0,
                total_cost_usd: total_cost,
                is_local_model: false,
                raw_extra_json: None,
                work_mode: None,
                user_prompts: 0,
            });
            if let Some(bds) = r.get("modelBreakdowns").and_then(|v| v.as_array()) {
                for (i, bd) in bds.iter().enumerate() {
                    let model = bd
                        .get("modelName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                        .to_string();
                    let cost = bd.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    summary.turns += 1;
                    batch.turns.push(TurnRecord {
                        session_key: sk.clone(),
                        turn_id: format!("legacy-{i}-{model}"),
                        parent_turn_id: None,
                        model,
                        timestamp_ms: stamp,
                        cwd: cwd.clone(),
                        tokens: TokenCounts {
                            input: bd.get("inputTokens").and_then(|v| v.as_u64()).unwrap_or(0),
                            output: bd.get("outputTokens").and_then(|v| v.as_u64()).unwrap_or(0),
                            cache_read: bd
                                .get("cacheReadTokens")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0),
                            cache_write_5m: bd
                                .get("cacheCreationTokens")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0),
                            cache_write_1h: bd
                                .get("cacheCreation1hTokens")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0),
                            reasoning: 0,
                        },
                        cost_usd: cost,
                        is_unpriced: false,
                        duration_ms: None,
                        is_sidechain: false,
                        request_key: None,
                    });
                }
            }
        }
    }
    store.upsert_parse_batch(&batch)?;
    store.upsert_sync_peer(&SyncPeer {
        device_id: device_id.to_string(),
        transport: "legacy-v0.3".to_string(),
        endpoint: ccusage_path.to_string_lossy().to_string(),
        last_cursor: summary.max_cursor_ms,
        last_sync_ms: now_ms(),
        schema_version: 0,
        bundle_blake3: None,
    })?;
    Ok(summary)
}
