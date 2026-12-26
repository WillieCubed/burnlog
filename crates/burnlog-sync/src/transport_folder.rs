//! Shared-folder push/pull transport for `burnlog-bundle-v1` archives.

use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::Result;
use burnlog_core::{IndexStore, SyncPeer, now_ms};

use crate::bundle::{
    BUNDLE_FORMAT, BUNDLE_SCHEMA_VERSION, ImportSummary, export_bundle_zstd, import_bundle_zstd,
};

/// Push an immutable zstd bundle + manifest into a shared folder (iCloud Drive, Syncthing, Dropbox, NFS).
pub fn push_folder(
    store: &IndexStore,
    dir: &Path,
    device_id: &str,
    since_cursor_ms: i64,
) -> Result<(String, String)> {
    let (bytes, hash) = export_bundle_zstd(store, device_id, since_cursor_ms)?;
    let dev_dir = dir.join(device_id);
    fs::create_dir_all(&dev_dir)?;
    let short_hash = &hash[..12.min(hash.len())];
    let fname = format!("{}-{short_hash}.burnlog.zst", now_ms());
    let dst = dev_dir.join(&fname);
    let mut tmp = tempfile::NamedTempFile::new_in(&dev_dir)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&dst)
        .map_err(|e| anyhow::anyhow!("failed to persist bundle: {}", e.error))?;

    let manifest_path = dev_dir.join("manifest.json");
    let manifest = serde_json::json!({
        "format": BUNDLE_FORMAT,
        "schema_version": BUNDLE_SCHEMA_VERSION,
        "device_id": device_id,
        "latest_bundle": fname,
        "blake3": hash,
        "updated_at_ms": now_ms(),
    });
    fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
    Ok((dst.to_string_lossy().to_string(), hash))
}

/// Pull all unseen `*.burnlog.zst` bundles from peers in a shared folder.
pub fn pull_folder(
    store: &mut IndexStore,
    dir: &Path,
    self_device_id: &str,
) -> Result<Vec<ImportSummary>> {
    if !dir.is_dir() {
        anyhow::bail!("shared sync folder does not exist: {}", dir.display());
    }
    let mut imported = Vec::new();
    for entry in fs::read_dir(dir)?.flatten() {
        let pdir = entry.path();
        if !pdir.is_dir() {
            continue;
        }
        let dev_name = entry.file_name().to_string_lossy().to_string();
        if dev_name == self_device_id {
            continue;
        }
        let mut files: Vec<_> = fs::read_dir(&pdir)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.to_string_lossy().ends_with(".burnlog.zst"))
            .collect();
        files.sort();
        for fpath in files {
            let mut buf = Vec::new();
            fs::File::open(&fpath)?.read_to_end(&mut buf)?;
            let summary = import_bundle_zstd(store, &buf)?;
            store.upsert_sync_peer(&SyncPeer {
                device_id: dev_name.clone(),
                transport: "folder".to_string(),
                endpoint: dir.to_string_lossy().to_string(),
                last_cursor: summary.max_cursor_ms,
                last_sync_ms: now_ms(),
                schema_version: BUNDLE_SCHEMA_VERSION,
                bundle_blake3: Some(summary.bundle_blake3.clone()),
            })?;
            imported.push(summary);
        }
    }
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::{ParseBatch, SessionRecord};

    #[test]
    fn shared_folder_push_and_pull_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mut src = IndexStore::open_in_memory().unwrap();
        src.upsert_parse_batch(&ParseBatch {
            sessions: vec![SessionRecord {
                session_key: "peer-1:codex:x1".into(),
                device_id: "peer-1".into(),
                source: "codex".into(),
                native_id: "x1".into(),
                parent_session_key: None,
                title_redacted: None,
                cwd_primary: None,
                org: None,
                project: None,
                repo: None,
                started_at_ms: 1000,
                ended_at_ms: 2000,
                duration_active_ms: 0,
                total_cost_usd: 2.0,
                is_local_model: false,
                raw_extra_json: None,
                work_mode: None,
                user_prompts: 0,
            }],
            ..Default::default()
        })
        .unwrap();
        let (_path, _hash) = push_folder(&src, dir.path(), "peer-1", 0).unwrap();
        let mut dst = IndexStore::open_in_memory().unwrap();
        let res = pull_folder(&mut dst, dir.path(), "self-dev").unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].sessions, 1);
        assert_eq!(dst.list_sync_peers().unwrap().len(), 1);
    }
}
