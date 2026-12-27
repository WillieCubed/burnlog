//! Configuration and waste audit diagnostics (loops, large screenshots, unpriced models, retention).

use std::collections::HashMap;

use anyhow::Result;
use burnlog_core::{DiscoveryRoots, IndexStore};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct AuditFinding {
    pub severity: String,
    pub kind: String,
    pub summary: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditReport {
    pub unpriced_turns: usize,
    pub unpriced_models: Vec<(String, usize)>,
    pub runaway_poll_loops: usize,
    pub oversized_images: usize,
    pub max_image_mb: f64,
    pub findings: Vec<AuditFinding>,
}

/// Inspect SQLite index and local agent settings for actionable waste and retention risks.
pub fn query_audit(store: &IndexStore, roots: &DiscoveryRoots) -> Result<AuditReport> {
    let mut findings = Vec::new();

    // 1. Unpriced models.
    let unpriced_turns = store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM turns WHERE is_unpriced != 0",
            [],
            |r| r.get::<_, i64>(0),
        )?
        .max(0) as usize;
    let mut unpriced_models = Vec::new();
    {
        let mut stmt = store.conn().prepare(
            "SELECT model, COUNT(*) FROM turns WHERE is_unpriced != 0 GROUP BY model ORDER BY COUNT(*) DESC LIMIT 20",
        )?;
        for row in stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
        })? {
            unpriced_models.push(row?);
        }
    }
    if unpriced_turns > 0 {
        findings.push(AuditFinding {
            severity: "warning".to_string(),
            kind: "unpriced_models".to_string(),
            summary: format!("{unpriced_turns} turns used unpriced models"),
            detail: unpriced_models
                .iter()
                .take(5)
                .map(|(m, c)| format!("{m} ({c})"))
                .collect::<Vec<_>>()
                .join(", "),
        });
    }

    // 2. Oversized screenshots (>1 MB).
    let (oversized_images, max_img_bytes): (i64, i64) = store.conn().query_row(
        "SELECT COUNT(*), COALESCE(MAX(image_bytes), 0) FROM tool_calls WHERE image_bytes >= 1000000",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if oversized_images > 0 {
        findings.push(AuditFinding {
            severity: "warning".to_string(),
            kind: "oversized_images".to_string(),
            summary: format!(
                "{oversized_images} tool results contain images >= 1 MB (largest {:.1} MB)",
                max_img_bytes as f64 / 1e6
            ),
            detail: "Downscale screenshots before passing them back into model context."
                .to_string(),
        });
    }

    // 3. Runaway CI polling / sleep loops (>=3 consecutive polling/sleep calls in a session).
    let mut streak_by_sess: HashMap<String, usize> = HashMap::new();
    let mut loop_sessions: std::collections::HashSet<String> = std::collections::HashSet::new();
    {
        let mut stmt = store.conn().prepare(
            "SELECT session_key, is_ci_poll, is_sleep_wait FROM tool_calls ORDER BY session_key, timestamp_ms",
        )?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i32>(1)? != 0,
                r.get::<_, i32>(2)? != 0,
            ))
        })? {
            let (sk, is_poll, is_sleep) = row?;
            if is_poll || is_sleep {
                let s = streak_by_sess.entry(sk.clone()).or_default();
                *s += 1;
                if *s >= 3 {
                    loop_sessions.insert(sk);
                }
            } else {
                streak_by_sess.insert(sk, 0);
            }
        }
    }
    let runaway_poll_loops = loop_sessions.len();
    if runaway_poll_loops > 0 {
        findings.push(AuditFinding {
            severity: "warning".to_string(),
            kind: "runaway_poll_loops".to_string(),
            summary: format!(
                "{runaway_poll_loops} sessions hit 3+ consecutive CI poll or sleep calls"
            ),
            detail: "Replace polling loops with event listeners or background task notifications."
                .to_string(),
        });
    }

    // 4. Claude retention / auto-delete setting.
    let claude_dir = roots
        .claude_projects
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| roots.home.join(".claude"));
    let claude_settings = claude_dir.join("settings.json");
    if let Ok(raw) = std::fs::read_to_string(&claude_settings)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(days) = val.get("cleanupPeriodDays").and_then(|v| v.as_u64())
    {
        findings.push(AuditFinding {
            severity: if days <= 90 { "critical" } else { "info" }.to_string(),
            kind: "retention_policy".to_string(),
            summary: format!("Claude cleanupPeriodDays is set to {days} days"),
            detail: format!("Configured in {}", claude_settings.display()),
        });
    }

    Ok(AuditReport {
        unpriced_turns,
        unpriced_models,
        runaway_poll_loops,
        oversized_images: oversized_images.max(0) as usize,
        max_image_mb: max_img_bytes.max(0) as f64 / 1e6,
        findings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::{ParseBatch, ToolCallRecord};

    #[test]
    fn detects_poll_loops_and_oversized_images() {
        let mut store = IndexStore::open_in_memory().unwrap();
        let make_tc = |id: &str, poll: bool, img: u64, ts: i64| ToolCallRecord {
            session_key: "d:claude:s1".into(),
            turn_id: "t1".into(),
            call_id: id.into(),
            tool_name: "Bash".into(),
            category: if poll {
                "ci_polling"
            } else {
                "images_and_screenshots"
            }
            .into(),
            timestamp_ms: ts,
            duration_ms: None,
            input_bytes: 0,
            output_bytes: 0,
            image_bytes: img,
            est_injected_tokens: 0,
            is_error: false,
            is_ci_poll: poll,
            is_ci_log: false,
            is_sleep_wait: false,
            git_commit_sha: None,
            program: None,
        };
        store
            .upsert_parse_batch(&ParseBatch {
                tool_calls: vec![
                    make_tc("c1", true, 0, 1),
                    make_tc("c2", true, 0, 2),
                    make_tc("c3", true, 0, 3),
                    make_tc("c4", false, 2_500_000, 4),
                ],
                ..Default::default()
            })
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let rep = query_audit(&store, &DiscoveryRoots::under(dir.path())).unwrap();
        assert_eq!(rep.runaway_poll_loops, 1);
        assert_eq!(rep.oversized_images, 1);
        assert!((rep.max_image_mb - 2.5).abs() < 1e-6);
    }

    #[test]
    fn counts_all_unpriced_turns_and_uses_claude_projects_parent() {
        use burnlog_core::{TokenCounts, TurnRecord};

        let mut store = IndexStore::open_in_memory().unwrap();
        let turns: Vec<TurnRecord> = (0..25)
            .map(|i| TurnRecord {
                session_key: "d:claude:s1".into(),
                turn_id: format!("t{i}"),
                parent_turn_id: None,
                model: format!("unpriced-model-{i:02}"),
                timestamp_ms: i as i64 + 1,
                cwd: None,
                tokens: TokenCounts::default(),
                cost_usd: 0.0,
                is_unpriced: true,
                duration_ms: None,
                is_sidechain: false,
                request_key: None,
            })
            .collect();
        store
            .upsert_parse_batch(&ParseBatch {
                turns,
                ..Default::default()
            })
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let custom_claude_dir = dir.path().join("custom-claude-config");
        let custom_projects = custom_claude_dir.join("projects");
        std::fs::create_dir_all(&custom_projects).unwrap();
        std::fs::write(
            custom_claude_dir.join("settings.json"),
            r#"{"cleanupPeriodDays": 30}"#,
        )
        .unwrap();

        let mut roots = DiscoveryRoots::under(dir.path());
        roots.claude_projects = custom_projects;
        let rep = query_audit(&store, &roots).unwrap();
        assert_eq!(rep.unpriced_turns, 25);
        assert_eq!(rep.unpriced_models.len(), 20);
        let retention = rep
            .findings
            .iter()
            .find(|f| f.kind == "retention_policy")
            .expect("retention finding from custom CLAUDE_CONFIG_DIR");
        assert_eq!(retention.severity, "critical");
    }
}
