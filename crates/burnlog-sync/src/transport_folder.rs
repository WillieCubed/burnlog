//! Shared-folder push/pull transport for `burnlog-bundle-v1` archives.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::Result;
use burnlog_core::{IndexStore, SyncPeer, now_ms};

use crate::bundle::{
    BUNDLE_FORMAT, BUNDLE_SCHEMA_VERSION, ImportSummary, export_bundle_zstd, import_bundle_zstd,
};

fn write_atomic(dir: &Path, dst: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dst)
        .map_err(|e| anyhow::anyhow!("failed to persist {}: {}", dst.display(), e.error))?;
    Ok(())
}

fn is_timestamped_bundle_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".burnlog.zst") else {
        return false;
    };
    let Some((ts, hash)) = stem.split_once('-') else {
        return false;
    };
    !ts.is_empty()
        && ts.bytes().all(|b| b.is_ascii_digit())
        && !hash.is_empty()
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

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
    write_atomic(&dev_dir, &dst, &bytes)?;

    let manifest_path = dev_dir.join("manifest.json");
    let manifest = serde_json::json!({
        "format": BUNDLE_FORMAT,
        "schema_version": BUNDLE_SCHEMA_VERSION,
        "device_id": device_id,
        "latest_bundle": fname,
        "blake3": hash,
        "updated_at_ms": now_ms(),
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    write_atomic(&dev_dir, &manifest_path, &manifest_bytes)?;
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
    let endpoint = dir.to_string_lossy().to_string();
    let known_hashes: HashMap<String, String> = store
        .list_sync_peers()?
        .into_iter()
        .filter(|p| p.transport == "folder" && p.endpoint == endpoint)
        .filter_map(|p| p.bundle_blake3.map(|h| (p.device_id, h)))
        .collect();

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
        let prev_hash = known_hashes.get(&dev_name).map(String::as_str);

        let mut loaded: Vec<(std::path::PathBuf, Vec<u8>, String)> =
            Vec::with_capacity(files.len());
        for fpath in files {
            let mut buf = Vec::new();
            fs::File::open(&fpath)?.read_to_end(&mut buf)?;
            let hash = blake3::hash(&buf).to_hex().to_string();
            loaded.push((fpath, buf, hash));
        }

        // For timestamp-prefixed bundles written by `push_folder`, treat everything up through
        // the recorded `bundle_blake3` as already ingested so earlier archives are not re-read.
        let skip_through = prev_hash.and_then(|recorded| {
            let idx = loaded.iter().rposition(|(_, _, h)| h == recorded)?;
            if loaded[..=idx]
                .iter()
                .all(|(p, _, _)| is_timestamped_bundle_name(p))
            {
                Some(idx)
            } else {
                None
            }
        });

        for (i, (_fpath, buf, hash)) in loaded.into_iter().enumerate() {
            if let Some(last_seen) = skip_through
                && i <= last_seen
            {
                continue;
            }
            if prev_hash == Some(hash.as_str()) {
                continue;
            }
            let summary = import_bundle_zstd(store, &buf)?;
            store.upsert_sync_peer(&SyncPeer {
                device_id: dev_name.clone(),
                transport: "folder".to_string(),
                endpoint: endpoint.clone(),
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

    fn sample_session(key: &str, started_at_ms: i64, ended_at_ms: i64) -> SessionRecord {
        SessionRecord {
            session_key: key.into(),
            device_id: "peer-1".into(),
            source: "codex".into(),
            native_id: key.into(),
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: None,
            org: None,
            project: None,
            repo: None,
            started_at_ms,
            ended_at_ms,
            duration_active_ms: 0,
            total_cost_usd: 2.0,
            is_local_model: false,
            raw_extra_json: None,
            work_mode: None,
            user_prompts: 0,
        }
    }

    #[test]
    fn shared_folder_push_and_pull_roundtrip_and_dedup() {
        let dir = tempfile::tempdir().unwrap();
        let mut src = IndexStore::open_in_memory().unwrap();
        src.upsert_parse_batch(&ParseBatch {
            sessions: vec![sample_session("peer-1:codex:x1", 1000, 2000)],
            ..Default::default()
        })
        .unwrap();
        let (_path1, hash1) = push_folder(&src, dir.path(), "peer-1", 0).unwrap();
        let manifest_path = dir.path().join("peer-1").join("manifest.json");
        assert!(manifest_path.is_file());
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(manifest["blake3"].as_str(), Some(hash1.as_str()));

        let mut dst = IndexStore::open_in_memory().unwrap();
        let res = pull_folder(&mut dst, dir.path(), "self-dev").unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].sessions, 1);
        assert_eq!(dst.list_sync_peers().unwrap().len(), 1);

        // Pulling again skips the already-imported bundle matching `bundle_blake3`.
        let res_dup = pull_folder(&mut dst, dir.path(), "self-dev").unwrap();
        assert!(res_dup.is_empty());

        // Push a newer bundle; ensure timestamp advances by at least 1 ms so ordering is distinct.
        std::thread::sleep(std::time::Duration::from_millis(2));
        src.upsert_parse_batch(&ParseBatch {
            sessions: vec![sample_session("peer-1:codex:x2", 3000, 4000)],
            ..Default::default()
        })
        .unwrap();
        let (_path2, hash2) = push_folder(&src, dir.path(), "peer-1", 0).unwrap();
        assert_ne!(hash1, hash2);

        let res_new = pull_folder(&mut dst, dir.path(), "self-dev").unwrap();
        assert_eq!(res_new.len(), 1);
        assert_eq!(res_new[0].bundle_blake3, hash2);
        assert_eq!(dst.list_sessions(Some("peer-1")).unwrap().len(), 2);

        // Pulling again skips both the earlier and latest bundles.
        let res_dup2 = pull_folder(&mut dst, dir.path(), "self-dev").unwrap();
        assert!(res_dup2.is_empty());
    }
}
