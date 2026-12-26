//! SSH pull transport for `burnlog-bundle-v1` archives.

use std::process::Command;

use anyhow::{Context, Result};
use burnlog_core::{IndexStore, SyncPeer, now_ms};

use crate::bundle::{BUNDLE_SCHEMA_VERSION, ImportSummary, import_bundle_zstd};

/// Pull a zstd bundle from a remote peer over SSH.
pub fn pull_ssh(
    store: &mut IndexStore,
    host: &str,
    remote_bin: &str,
    since_cursor_ms: i64,
) -> Result<ImportSummary> {
    let out = Command::new("ssh")
        .args([
            "-o",
            "ConnectTimeout=10",
            "-o",
            "BatchMode=yes",
            host,
            &format!("{remote_bin} export --since-cursor {since_cursor_ms} --format bundle"),
        ])
        .output()
        .with_context(|| format!("failed to invoke ssh for peer {host}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("ssh peer {host} unreachable or failed: {}", stderr.trim());
    }
    let summary = import_bundle_zstd(store, &out.stdout)?;
    store.upsert_sync_peer(&SyncPeer {
        device_id: if summary.device_id.is_empty() {
            host.to_string()
        } else {
            summary.device_id.clone()
        },
        transport: "ssh".to_string(),
        endpoint: host.to_string(),
        last_cursor: summary.max_cursor_ms,
        last_sync_ms: now_ms(),
        schema_version: BUNDLE_SCHEMA_VERSION,
        bundle_blake3: Some(summary.bundle_blake3.clone()),
    })?;
    Ok(summary)
}
