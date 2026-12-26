//! SSH pull transport for `burnlog-bundle-v1` archives.

use std::process::Command;

use anyhow::{Context, Result};
use burnlog_core::{IndexStore, SyncPeer, now_ms};

use crate::bundle::{BUNDLE_SCHEMA_VERSION, ImportSummary, import_bundle_zstd};

/// Single-quote a POSIX shell argument so metacharacters cannot execute on the remote host.
pub(crate) fn shell_escape_posix(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Build SSH command arguments with `--` before the host and a shell-escaped remote binary.
pub(crate) fn build_ssh_args(host: &str, remote_bin: &str, since_cursor_ms: i64) -> Vec<String> {
    let escaped_bin = shell_escape_posix(remote_bin);
    vec![
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "--".to_string(),
        host.to_string(),
        format!("{escaped_bin} export --since-cursor {since_cursor_ms} --format bundle"),
    ]
}

/// Pull a zstd bundle from a remote peer over SSH.
pub fn pull_ssh(
    store: &mut IndexStore,
    host: &str,
    remote_bin: &str,
    since_cursor_ms: i64,
) -> Result<ImportSummary> {
    let args = build_ssh_args(host, remote_bin, since_cursor_ms);
    let out = Command::new("ssh")
        .args(&args)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_args_terminate_options_before_host_and_escape_remote_bin() {
        let args = build_ssh_args("-oProxyCommand=bad", "/opt/my'bin/$(id)/burnlog", 4200);
        let dash_pos = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[dash_pos + 1], "-oProxyCommand=bad");
        assert_eq!(
            args[dash_pos + 2],
            "'/opt/my'\\''bin/$(id)/burnlog' export --since-cursor 4200 --format bundle"
        );
    }

    #[test]
    fn shell_escape_handles_semicolons_spaces_and_quotes() {
        assert_eq!(shell_escape_posix("burnlog"), "'burnlog'");
        assert_eq!(
            shell_escape_posix("burnlog; touch /tmp/x"),
            "'burnlog; touch /tmp/x'"
        );
        assert_eq!(shell_escape_posix("a'b'c"), "'a'\\''b'\\''c'");
    }
}
