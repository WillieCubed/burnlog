//! LM Studio local conversation JSON adapter (tracks local token usage at $0.00).

use std::fs;

use anyhow::Result;
use burnlog_core::{
    DiscoveryRoots, FileCursor, ParseBatch, SessionRecord, TokenCounts, TurnRecord,
    make_session_key,
};
use burnlog_pricing::PricingResolver;
use walkdir::WalkDir;

use crate::classify::{normalize_model, parse_timestamp_ms};
use crate::{AdapterContext, SourceAdapter, SourceTarget, check_file_cursor};

pub const PARSER_VERSION: u32 = 2;

pub struct LmStudioAdapter;

impl SourceAdapter for LmStudioAdapter {
    fn id(&self) -> &'static str {
        "lmstudio"
    }

    fn discover(&self, roots: &DiscoveryRoots) -> Result<Vec<SourceTarget>> {
        if !roots.lmstudio_conversations.is_dir() {
            return Ok(Vec::new());
        }
        let mut targets = Vec::new();
        for entry in WalkDir::new(&roots.lmstudio_conversations)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let name = entry.file_name().to_str().unwrap_or("");
            if name.ends_with(".conversation.json") || name.ends_with(".json") {
                targets.push(SourceTarget {
                    path: entry.path().to_path_buf(),
                    extra_hint: None,
                });
            }
        }
        Ok(targets)
    }

    fn parse_incremental(
        &self,
        target: &SourceTarget,
        cursor: Option<&FileCursor>,
        _pricing: &PricingResolver,
        ctx: &AdapterContext,
    ) -> Result<Option<ParseBatch>> {
        let Some(state) = check_file_cursor(self.id(), &target.path, cursor, PARSER_VERSION)?
        else {
            return Ok(None);
        };
        let Ok(raw) = fs::read_to_string(&target.path) else {
            return Ok(None);
        };
        let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return Ok(None);
        };
        let native_id = target
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| {
                n.strip_suffix(".conversation.json")
                    .or_else(|| n.strip_suffix(".json"))
                    .unwrap_or(n)
                    .to_string()
            })
            .unwrap_or_else(|| "unknown".to_string());
        let sk = make_session_key(&ctx.device_id, "lmstudio", &native_id);
        let started_at_ms = parse_timestamp_ms(doc.get("createdAt"));
        let ended_at_ms = parse_timestamp_ms(doc.get("assistantLastMessagedAt"))
            .max(parse_timestamp_ms(doc.get("userLastMessagedAt")))
            .max(started_at_ms);
        let total_toks = doc.get("tokenCount").and_then(|v| v.as_u64()).unwrap_or(0);
        let user_prompts = doc
            .get("messages")
            .and_then(|v| v.as_array())
            .map(|msgs| {
                msgs.iter()
                    .filter(|m| {
                        if let Some(r) = m.get("role").and_then(|v| v.as_str()) {
                            return r == "user";
                        }
                        let idx = m
                            .get("currentlySelected")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0) as usize;
                        m.get("versions")
                            .and_then(|v| v.as_array())
                            .and_then(|vs| vs.get(idx))
                            .and_then(|ver| ver.get("role"))
                            .and_then(|v| v.as_str())
                            == Some("user")
                    })
                    .count() as u64
            })
            .unwrap_or(0);
        let model = normalize_model(doc.get("lastUsedModel").and_then(|m| {
            m.as_str()
                .or_else(|| m.get("indexedModelIdentifier").and_then(|v| v.as_str()))
                .or_else(|| m.get("identifier").and_then(|v| v.as_str()))
        }));

        let turns = if total_toks > 0 {
            vec![TurnRecord {
                session_key: sk.clone(),
                turn_id: "local-summary".to_string(),
                parent_turn_id: None,
                model,
                timestamp_ms: ended_at_ms,
                cwd: None,
                tokens: TokenCounts {
                    input: total_toks,
                    ..Default::default()
                },
                cost_usd: 0.0,
                is_unpriced: false,
                duration_ms: None,
                is_sidechain: false,
                request_key: None,
            }]
        } else {
            Vec::new()
        };

        let sessions = vec![SessionRecord {
            session_key: sk.clone(),
            device_id: ctx.device_id.clone(),
            source: "lmstudio".to_string(),
            native_id,
            parent_session_key: None,
            title_redacted: None,
            cwd_primary: None,
            org: None,
            project: None,
            repo: None,
            started_at_ms,
            ended_at_ms,
            duration_active_ms: 0,
            total_cost_usd: 0.0,
            is_local_model: true,
            raw_extra_json: None,
            work_mode: None,
            user_prompts,
        }];

        Ok(Some(ParseBatch {
            cursor: Some(FileCursor {
                source: self.id().to_string(),
                path: target.path.to_string_lossy().to_string(),
                size_bytes: state.size_bytes,
                mtime_ns: state.mtime_ns,
                byte_offset: state.size_bytes,
                parser_version: PARSER_VERSION,
                blake3_head: state.blake3_head,
            }),
            sessions,
            turns,
            tool_calls: Vec::new(),
            replace_sessions: if cursor.is_some() {
                vec![sk]
            } else {
                Vec::new()
            },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn discovers_and_parses_local_conversation_json() {
        let dir = tempfile::tempdir().unwrap();
        let conv_dir = dir.path().join(".lmstudio/conversations");
        std::fs::create_dir_all(&conv_dir).unwrap();
        std::fs::write(
            conv_dir.join("local-1.conversation.json"),
            r#"{
                "createdAt": 1700000000000,
                "assistantLastMessagedAt": 1700000020000,
                "tokenCount": 1234,
                "lastUsedModel": { "indexedModelIdentifier": "local/qwen-test" },
                "messages": [
                    { "role": "user", "content": "hi" },
                    { "role": "assistant", "content": "hello" },
                    { "currentlySelected": 0, "versions": [{ "role": "user" }] }
                ]
            }"#,
        )
        .unwrap();

        let roots = DiscoveryRoots::under(dir.path());
        let adapter = LmStudioAdapter;
        let targets = adapter.discover(&roots).unwrap();
        assert_eq!(targets.len(), 1);
        let pricing = PricingResolver::from_models(BTreeMap::new());
        let ctx = AdapterContext {
            device_id: "dev".into(),
            local_home: "/workspace".into(),
        };

        let b = adapter
            .parse_incremental(&targets[0], None, &pricing, &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(b.sessions.len(), 1);
        assert!(b.sessions[0].is_local_model);
        assert_eq!(b.sessions[0].total_cost_usd, 0.0);
        assert_eq!(b.sessions[0].user_prompts, 2);
        assert_eq!(b.sessions[0].started_at_ms, 1_700_000_000_000);
        assert_eq!(b.sessions[0].ended_at_ms, 1_700_000_020_000);
        assert_eq!(b.turns.len(), 1);
        assert_eq!(b.turns[0].model, "local/qwen-test");
        assert_eq!(b.turns[0].tokens.input, 1234);

        let cur = b.cursor.unwrap();
        assert!(
            adapter
                .parse_incremental(&targets[0], Some(&cur), &pricing, &ctx)
                .unwrap()
                .is_none()
        );
    }
}
