//! S3/R2 SigV4 push/pull transport for `burnlog-bundle-v1` archives.

use std::time::Duration;

use anyhow::{Context, Result};
use burnlog_core::{IndexStore, SyncPeer, now_ms};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::bundle::{BUNDLE_SCHEMA_VERSION, ImportSummary, export_bundle_zstd, import_bundle_zstd};

const S3_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const S3_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

fn build_s3_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .connect_timeout(S3_CONNECT_TIMEOUT)
        .timeout(S3_REQUEST_TIMEOUT)
        .build()
        .context("failed to build S3 HTTP client")
}

/// Format the HTTP `Host` header, preserving any non-default port.
pub(crate) fn host_header_for_url(parsed: &url::Url) -> Result<String> {
    let host = parsed.host_str().context("S3 endpoint missing host")?;
    Ok(match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// Percent-encode an S3 canonical URI path per AWS SigV4 (preserving `/` separators).
pub(crate) fn encode_s3_uri_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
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
    let host = host_header_for_url(&parsed_ep)?;
    let canonical_uri = encode_s3_uri_path(&format!("/{bucket}/{key}"));
    let target_url = format!("{}{canonical_uri}", cfg.endpoint);
    let (auth, amz_date, payload_hash) =
        sigv4_auth_header(&cfg, "PUT", &host, &canonical_uri, "", &bytes, Utc::now());

    build_s3_client()?
        .put(&target_url)
        .header("Host", &host)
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
    let host = host_header_for_url(&parsed_ep)?;
    let canonical_uri = encode_s3_uri_path(&format!("/{bucket}/{key}"));
    let target_url = format!("{}{canonical_uri}", cfg.endpoint);
    let (auth, amz_date, payload_hash) =
        sigv4_auth_header(&cfg, "GET", &host, &canonical_uri, "", &[], Utc::now());

    let bytes = build_s3_client()?
        .get(&target_url)
        .header("Host", &host)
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

    #[test]
    fn host_header_preserves_non_default_ports() {
        let custom = url::Url::parse("http://127.0.0.1:9000").unwrap();
        assert_eq!(host_header_for_url(&custom).unwrap(), "127.0.0.1:9000");
        let default_https = url::Url::parse("https://s3.amazonaws.com:443").unwrap();
        assert_eq!(
            host_header_for_url(&default_https).unwrap(),
            "s3.amazonaws.com"
        );
        let default_http = url::Url::parse("http://minio.local:80").unwrap();
        assert_eq!(host_header_for_url(&default_http).unwrap(), "minio.local");
    }

    #[test]
    fn canonical_uri_percent_encodes_segments_without_encoding_slashes() {
        assert_eq!(
            encode_s3_uri_path("/my-bucket/pre fix/dev+1#a/latest.burnlog.zst"),
            "/my-bucket/pre%20fix/dev%2B1%23a/latest.burnlog.zst"
        );
        assert_eq!(
            encode_s3_uri_path("/bucket/a-z_0.9~ok/file.zst"),
            "/bucket/a-z_0.9~ok/file.zst"
        );
    }
}
