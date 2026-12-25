//! Zero-prompt `burnlog-bundle-v1` archive and SSH, shared-folder, and S3/R2 sync transports.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use burnlog_core::{
    IndexStore, ParseBatch, SessionRecord, SyncPeer, TokenCounts, ToolCallRecord, TurnRecord,
    now_ms,
};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const BUNDLE_SCHEMA_VERSION: u32 = 1;
pub const BUNDLE_FORMAT: &str = "burnlog-bundle-v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BundleLine {
    Header {
        format: String,
        schema_version: u32,
        device_id: String,
        exported_at_ms: i64,
        since_cursor_ms: i64,
    },
    Session {
        session_key: String,
        device_id: String,
        source: String,
        native_id: String,
        parent_session_key: Option<String>,
        cwd_primary: Option<String>,
        org: Option<String>,
        project: Option<String>,
        repo: Option<String>,
        started_at_ms: i64,
        ended_at_ms: i64,
        duration_active_ms: u64,
        total_cost_usd: f64,
        is_local_model: bool,
    },
    Turn {
        session_key: String,
        turn_id: String,
        parent_turn_id: Option<String>,
        model: String,
        timestamp_ms: i64,
        cwd: Option<String>,
        tokens: TokenCounts,
        cost_usd: f64,
        is_unpriced: bool,
        duration_ms: Option<u64>,
        is_sidechain: bool,
        request_key: Option<String>,
    },
    ToolCall {
        session_key: String,
        turn_id: String,
        call_id: String,
        tool_name: String,
        category: String,
        timestamp_ms: i64,
        duration_ms: Option<u64>,
        input_bytes: u64,
        output_bytes: u64,
        image_bytes: u64,
        est_injected_tokens: u64,
        is_error: bool,
        is_ci_poll: bool,
        is_ci_log: bool,
        is_sleep_wait: bool,
    },
}

/// Summary returned after importing a `burnlog-bundle-v1` archive.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportSummary {
    pub device_id: String,
    pub sessions: usize,
    pub turns: usize,
    pub tool_calls: usize,
    pub max_cursor_ms: i64,
    pub bundle_blake3: String,
}

/// Export structured counters (zero prompts, prose, arguments, stdout, or images)
/// into a zstd-compressed NDJSON `burnlog-bundle-v1` byte buffer.
pub fn export_bundle_zstd(
    store: &IndexStore,
    device_id: &str,
    since_cursor_ms: i64,
) -> Result<(Vec<u8>, String)> {
    let mut enc = zstd::stream::write::Encoder::new(Vec::new(), 3)?;
    let header = BundleLine::Header {
        format: BUNDLE_FORMAT.to_string(),
        schema_version: BUNDLE_SCHEMA_VERSION,
        device_id: device_id.to_string(),
        exported_at_ms: now_ms(),
        since_cursor_ms,
    };
    serde_json::to_writer(&mut enc, &header)?;
    enc.write_all(b"\n")?;

    let sessions = store.list_sessions(Some(device_id))?;
    for s in sessions {
        if s.ended_at_ms < since_cursor_ms && s.started_at_ms < since_cursor_ms {
            continue;
        }
        let line = BundleLine::Session {
            session_key: s.session_key.clone(),
            device_id: s.device_id,
            source: s.source,
            native_id: s.native_id,
            parent_session_key: s.parent_session_key,
            cwd_primary: s.cwd_primary,
            org: s.org,
            project: s.project,
            repo: s.repo,
            started_at_ms: s.started_at_ms,
            ended_at_ms: s.ended_at_ms,
            duration_active_ms: s.duration_active_ms,
            total_cost_usd: s.total_cost_usd,
            is_local_model: s.is_local_model,
        };
        serde_json::to_writer(&mut enc, &line)?;
        enc.write_all(b"\n")?;

        for t in store.list_turns_for_session(&s.session_key)? {
            let tline = BundleLine::Turn {
                session_key: t.session_key,
                turn_id: t.turn_id,
                parent_turn_id: t.parent_turn_id,
                model: t.model,
                timestamp_ms: t.timestamp_ms,
                cwd: t.cwd,
                tokens: t.tokens,
                cost_usd: t.cost_usd,
                is_unpriced: t.is_unpriced,
                duration_ms: t.duration_ms,
                is_sidechain: t.is_sidechain,
                request_key: t.request_key,
            };
            serde_json::to_writer(&mut enc, &tline)?;
            enc.write_all(b"\n")?;
        }
        for tc in store.list_tool_calls_for_session(&s.session_key)? {
            let cline = BundleLine::ToolCall {
                session_key: tc.session_key,
                turn_id: tc.turn_id,
                call_id: tc.call_id,
                tool_name: tc.tool_name,
                category: tc.category,
                timestamp_ms: tc.timestamp_ms,
                duration_ms: tc.duration_ms,
                input_bytes: tc.input_bytes,
                output_bytes: tc.output_bytes,
                image_bytes: tc.image_bytes,
                est_injected_tokens: tc.est_injected_tokens,
                is_error: tc.is_error,
                is_ci_poll: tc.is_ci_poll,
                is_ci_log: tc.is_ci_log,
                is_sleep_wait: tc.is_sleep_wait,
            };
            serde_json::to_writer(&mut enc, &cline)?;
            enc.write_all(b"\n")?;
        }
    }

    let compressed = enc.finish()?;
    let hash = blake3::hash(&compressed).to_hex().to_string();
    Ok((compressed, hash))
}

/// Import a zstd-compressed `burnlog-bundle-v1` archive into SQLite atomically.
pub fn import_bundle_zstd(store: &mut IndexStore, bytes: &[u8]) -> Result<ImportSummary> {
    let bundle_blake3 = blake3::hash(bytes).to_hex().to_string();
    let dec = zstd::stream::read::Decoder::new(bytes)?;
    let mut reader = BufReader::new(dec);
    let mut line = String::new();
    let mut summary = ImportSummary {
        bundle_blake3,
        ..Default::default()
    };
    let mut batch = ParseBatch::default();

    while reader.read_line(&mut line)? > 0 {
        if line.trim().is_empty() {
            line.clear();
            continue;
        }
        let rec: BundleLine =
            serde_json::from_str(&line).context("invalid record in burnlog-bundle-v1 archive")?;
        match rec {
            BundleLine::Header {
                format,
                schema_version,
                device_id,
                ..
            } => {
                if format != BUNDLE_FORMAT || schema_version != BUNDLE_SCHEMA_VERSION {
                    anyhow::bail!("unsupported bundle format {format} v{schema_version}");
                }
                summary.device_id = device_id;
            }
            BundleLine::Session {
                session_key,
                device_id,
                source,
                native_id,
                parent_session_key,
                cwd_primary,
                org,
                project,
                repo,
                started_at_ms,
                ended_at_ms,
                duration_active_ms,
                total_cost_usd,
                is_local_model,
            } => {
                summary.max_cursor_ms = summary.max_cursor_ms.max(ended_at_ms);
                summary.sessions += 1;
                batch.sessions.push(SessionRecord {
                    session_key,
                    device_id,
                    source,
                    native_id,
                    parent_session_key,
                    title_redacted: None,
                    cwd_primary,
                    org,
                    project,
                    repo,
                    started_at_ms,
                    ended_at_ms,
                    duration_active_ms,
                    total_cost_usd,
                    is_local_model,
                    raw_extra_json: None,
                });
            }
            BundleLine::Turn {
                session_key,
                turn_id,
                parent_turn_id,
                model,
                timestamp_ms,
                cwd,
                tokens,
                cost_usd,
                is_unpriced,
                duration_ms,
                is_sidechain,
                request_key,
            } => {
                summary.max_cursor_ms = summary.max_cursor_ms.max(timestamp_ms);
                summary.turns += 1;
                batch.turns.push(TurnRecord {
                    session_key,
                    turn_id,
                    parent_turn_id,
                    model,
                    timestamp_ms,
                    cwd,
                    tokens,
                    cost_usd,
                    is_unpriced,
                    duration_ms,
                    is_sidechain,
                    request_key,
                });
            }
            BundleLine::ToolCall {
                session_key,
                turn_id,
                call_id,
                tool_name,
                category,
                timestamp_ms,
                duration_ms,
                input_bytes,
                output_bytes,
                image_bytes,
                est_injected_tokens,
                is_error,
                is_ci_poll,
                is_ci_log,
                is_sleep_wait,
            } => {
                summary.tool_calls += 1;
                batch.tool_calls.push(ToolCallRecord {
                    session_key,
                    turn_id,
                    call_id,
                    tool_name,
                    category,
                    timestamp_ms,
                    duration_ms,
                    input_bytes,
                    output_bytes,
                    image_bytes,
                    est_injected_tokens,
                    is_error,
                    is_ci_poll,
                    is_ci_log,
                    is_sleep_wait,
                    git_commit_sha: None,
                });
            }
        }
        line.clear();
    }

    store.upsert_parse_batch(&batch)?;
    Ok(summary)
}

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

/// Minimal S3/R2 SigV4 credentials resolved from `BURNLOG_S3_*` or `AWS_*` env vars.
#[derive(Debug, Clone)]
pub struct S3Config {
    pub endpoint: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
}

impl S3Config {
    pub fn from_env() -> Result<Self> {
        let endpoint = std::env::var("BURNLOG_S3_ENDPOINT")
            .or_else(|_| std::env::var("AWS_ENDPOINT_URL"))
            .unwrap_or_else(|_| "https://s3.amazonaws.com".to_string());
        let region = std::env::var("BURNLOG_S3_REGION")
            .or_else(|_| std::env::var("AWS_REGION"))
            .unwrap_or_else(|_| "auto".to_string());
        let access_key = std::env::var("BURNLOG_S3_ACCESS_KEY_ID")
            .or_else(|_| std::env::var("AWS_ACCESS_KEY_ID"))
            .context("missing BURNLOG_S3_ACCESS_KEY_ID / AWS_ACCESS_KEY_ID")?;
        let secret_key = std::env::var("BURNLOG_S3_SECRET_ACCESS_KEY")
            .or_else(|_| std::env::var("AWS_SECRET_ACCESS_KEY"))
            .context("missing BURNLOG_S3_SECRET_ACCESS_KEY / AWS_SECRET_ACCESS_KEY")?;
        Ok(Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            region,
            access_key,
            secret_key,
        })
    }
}

/// Sign an HTTP request using AWS Signature Version 4 (zero cloud SDK dependency).
pub fn sigv4_auth_header(
    cfg: &S3Config,
    method: &str,
    host: &str,
    canonical_uri: &str,
    canonical_query: &str,
    payload: &[u8],
    now: DateTime<Utc>,
) -> (String, String, String) {
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let payload_hash = sha256_hex(payload);
    let canonical_headers =
        format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_req = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let scope = format!("{date_stamp}/{}/s3/aws4_request", cfg.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_req.as_bytes())
    );
    let k_date = hmac_sha256(
        format!("AWS4{}", cfg.secret_key).as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, cfg.region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let sig = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));
    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}",
        cfg.access_key
    );
    (auth, amz_date, payload_hash)
}

/// Push a `burnlog-bundle-v1` object to `s3://<bucket>/<prefix>/<device_id>/latest.burnlog.zst`.
pub fn push_s3(
    store: &IndexStore,
    s3_uri: &str,
    device_id: &str,
    since_cursor_ms: i64,
) -> Result<String> {
    let (bucket, prefix) = parse_s3_uri(s3_uri)?;
    let cfg = S3Config::from_env()?;
    let (bytes, hash) = export_bundle_zstd(store, device_id, since_cursor_ms)?;
    let key = if prefix.is_empty() {
        format!("{device_id}/latest.burnlog.zst")
    } else {
        format!("{prefix}/{device_id}/latest.burnlog.zst")
    };
    let parsed_ep = url::Url::parse(&cfg.endpoint)?;
    let host = parsed_ep.host_str().context("S3 endpoint missing host")?;
    let canonical_uri = format!("/{bucket}/{key}");
    let target_url = format!("{}{canonical_uri}", cfg.endpoint);
    let (auth, amz_date, payload_hash) =
        sigv4_auth_header(&cfg, "PUT", host, &canonical_uri, "", &bytes, Utc::now());

    reqwest::blocking::Client::new()
        .put(&target_url)
        .header("Host", host)
        .header("x-amz-date", amz_date)
        .header("x-amz-content-sha256", payload_hash)
        .header("Authorization", auth)
        .body(bytes)
        .send()
        .context("S3/R2 PUT failed")?
        .error_for_status()
        .context("S3/R2 PUT returned error status")?;
    Ok(hash)
}

/// Pull a specific peer's `latest.burnlog.zst` object from `s3://<bucket>/<prefix>/<peer>/latest.burnlog.zst`.
pub fn pull_s3_peer(
    store: &mut IndexStore,
    s3_uri: &str,
    peer_device_id: &str,
) -> Result<ImportSummary> {
    let (bucket, prefix) = parse_s3_uri(s3_uri)?;
    let cfg = S3Config::from_env()?;
    let key = if prefix.is_empty() {
        format!("{peer_device_id}/latest.burnlog.zst")
    } else {
        format!("{prefix}/{peer_device_id}/latest.burnlog.zst")
    };
    let parsed_ep = url::Url::parse(&cfg.endpoint)?;
    let host = parsed_ep.host_str().context("S3 endpoint missing host")?;
    let canonical_uri = format!("/{bucket}/{key}");
    let target_url = format!("{}{canonical_uri}", cfg.endpoint);
    let (auth, amz_date, payload_hash) =
        sigv4_auth_header(&cfg, "GET", host, &canonical_uri, "", &[], Utc::now());

    let bytes = reqwest::blocking::Client::new()
        .get(&target_url)
        .header("Host", host)
        .header("x-amz-date", amz_date)
        .header("x-amz-content-sha256", payload_hash)
        .header("Authorization", auth)
        .send()
        .context("S3/R2 GET failed")?
        .error_for_status()
        .context("S3/R2 GET returned error status")?
        .bytes()?;

    let summary = import_bundle_zstd(store, &bytes)?;
    store.upsert_sync_peer(&SyncPeer {
        device_id: peer_device_id.to_string(),
        transport: "s3".to_string(),
        endpoint: s3_uri.to_string(),
        last_cursor: summary.max_cursor_ms,
        last_sync_ms: now_ms(),
        schema_version: BUNDLE_SCHEMA_VERSION,
        bundle_blake3: Some(summary.bundle_blake3.clone()),
    })?;
    Ok(summary)
}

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

fn parse_s3_uri(uri: &str) -> Result<(String, String)> {
    let rest = uri
        .strip_prefix("s3://")
        .context("S3 URI must start with s3://")?;
    let (bucket, prefix) = match rest.split_once('/') {
        Some((b, p)) => (b.to_string(), p.trim_matches('/').to_string()),
        None => (rest.to_string(), String::new()),
    };
    if bucket.is_empty() {
        anyhow::bail!("S3 URI is missing bucket name");
    }
    Ok((bucket, prefix))
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC key");
    mac.update(msg);
    mac.finalize().into_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_roundtrip_strips_prompts_and_verifies_privacy() {
        let mut src = IndexStore::open_in_memory().unwrap();
        let secret = "TOP_SECRET_PROMPT_SENTINEL_9f8e7d";
        src.upsert_parse_batch(&ParseBatch {
            sessions: vec![SessionRecord {
                session_key: "dev-a:claude:s1".into(),
                device_id: "dev-a".into(),
                source: "claude".into(),
                native_id: "s1".into(),
                parent_session_key: None,
                title_redacted: Some(secret.into()),
                cwd_primary: Some("~/Projects/org-a/repo-a".into()),
                org: Some("org-a".into()),
                project: Some("repo-a".into()),
                repo: Some("repo-a".into()),
                started_at_ms: 1000,
                ended_at_ms: 5000,
                duration_active_ms: 4000,
                total_cost_usd: 1.25,
                is_local_model: false,
                raw_extra_json: Some(format!(r#"{{"prompt":"{secret}"}}"#)),
            }],
            turns: vec![TurnRecord {
                session_key: "dev-a:claude:s1".into(),
                turn_id: "t1".into(),
                parent_turn_id: None,
                model: "model-a".into(),
                timestamp_ms: 2000,
                cwd: Some("~/Projects/org-a/repo-a".into()),
                tokens: TokenCounts {
                    input: 100,
                    output: 50,
                    ..Default::default()
                },
                cost_usd: 1.25,
                is_unpriced: false,
                duration_ms: Some(900),
                is_sidechain: false,
                request_key: None,
            }],
            tool_calls: vec![ToolCallRecord {
                session_key: "dev-a:claude:s1".into(),
                turn_id: "t1".into(),
                call_id: "c1".into(),
                tool_name: "Bash".into(),
                category: "build_and_test".into(),
                timestamp_ms: 2100,
                duration_ms: Some(400),
                input_bytes: 20,
                output_bytes: 400,
                image_bytes: 0,
                est_injected_tokens: 100,
                is_error: false,
                is_ci_poll: false,
                is_ci_log: false,
                is_sleep_wait: false,
                git_commit_sha: None,
            }],
            ..Default::default()
        })
        .unwrap();

        let (compressed, _hash) = export_bundle_zstd(&src, "dev-a", 0).unwrap();
        let mut raw_text = String::new();
        zstd::stream::read::Decoder::new(&compressed[..])
            .unwrap()
            .read_to_string(&mut raw_text)
            .unwrap();
        assert!(
            !raw_text.contains(secret),
            "privacy sentinel leaked into bundle!"
        );

        let mut dst = IndexStore::open_in_memory().unwrap();
        let sum = import_bundle_zstd(&mut dst, &compressed).unwrap();
        assert_eq!(sum.sessions, 1);
        assert_eq!(sum.turns, 1);
        assert_eq!(sum.tool_calls, 1);
        assert_eq!(dst.list_sessions(Some("dev-a")).unwrap().len(), 1);
    }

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

    #[test]
    fn sigv4_produces_well_formed_header() {
        let cfg = S3Config {
            endpoint: "https://example.r2.cloudflarestorage.com".into(),
            region: "auto".into(),
            access_key: "AKIAEXAMPLE".into(),
            secret_key: "SECRETEXAMPLE".into(),
        };
        let dt = DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z")
            .unwrap()
            .with_timezone(&Utc);
        let (auth, amz_date, hash) = sigv4_auth_header(
            &cfg,
            "PUT",
            "example.r2.cloudflarestorage.com",
            "/bucket/dev/latest.burnlog.zst",
            "",
            b"abc",
            dt,
        );
        assert_eq!(amz_date, "20260102T030405Z");
        assert!(
            auth.starts_with(
                "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/20260102/auto/s3/aws4_request"
            )
        );
        assert_eq!(hash.len(), 64);
    }
}
