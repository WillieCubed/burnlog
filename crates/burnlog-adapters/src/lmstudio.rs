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

pub const PARSER_VERSION: u32 = 1;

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
            user_prompts: 0,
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
