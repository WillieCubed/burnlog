//! Reads the messages a person typed into a session, straight from that session's log.
//!
//! Message text never enters the index. The index outlives agent logs and feeds sync bundles, so
//! callers read the text from the original log each time they need to display it.

use std::collections::HashSet;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::Result;
use burnlog_core::{IndexStore, UserMessage};
use regex::Regex;
use serde_json::Value;

use crate::classify::parse_timestamp_ms;
use crate::open_buffered_reader;

/// Longest message excerpt returned, in characters.
const MAX_MESSAGE_CHARS: usize = 600;

static SYSTEM_REMINDER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<system-reminder>.*?</system-reminder>").expect("valid SYSTEM_REMINDER_RE")
});
static COMMAND_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<command-name>(.*?)</command-name>").expect("valid COMMAND_NAME_RE")
});
static COMMAND_ARGS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<command-args>(.*?)</command-args>").expect("valid COMMAND_ARGS_RE")
});
static WAKE_MESSAGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<message trigger="true" from="human"[^>]*>(.*?)</message>"#)
        .expect("valid WAKE_MESSAGE_RE")
});
static MACHINE_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^<(?:[a-z]+(?:[-_][a-z]+)+|relay|wake)\b").expect("valid MACHINE_TAG_RE")
});
static ANTIGRAVITY_REQUEST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<USER_REQUEST>(.*?)</USER_REQUEST>").expect("valid ANTIGRAVITY_REQUEST_RE")
});

/// Read the messages a person sent in one session, oldest first.
///
/// Returns `None` when there is nothing to read: the session came from another device, its agent
/// deleted the log, or burnlog cannot read messages from that agent yet.
pub fn read_session_messages(
    store: &IndexStore,
    local_device: &str,
    session_key: &str,
) -> Result<Option<Vec<UserMessage>>> {
    let Some(session) = store.session_identity(session_key)? else {
        return Ok(None);
    };
    if session.device_id != local_device {
        return Ok(None);
    }
    let parse_line = match session.source.as_str() {
        "claude" => claude_message,
        "codex" => codex_message,
        "antigravity" => antigravity_message,
        _ => return Ok(None),
    };
    let indexed = store.indexed_paths_containing(&session.source, &session.native_id)?;
    let logs = message_logs(&session.source, &session.native_id, &indexed);
    if logs.is_empty() {
        return Ok(None);
    }

    let mut messages = Vec::new();
    // Claude Code writes a session to a second file when its folder moves, and copies the history.
    let mut seen = HashSet::new();
    for log in logs {
        for message in read_log(&log, parse_line)? {
            if seen.insert((message.timestamp_ms, message.text.clone())) {
                messages.push(message);
            }
        }
    }
    messages.sort_by_key(|m| m.timestamp_ms);
    Ok(Some(messages))
}

fn message_logs(source: &str, native_id: &str, indexed: &[String]) -> Vec<PathBuf> {
    let existing = |p: &PathBuf| p.is_file();
    match source {
        // Subagent logs sit under a folder with the session's name, and hold no typed messages.
        "claude" => indexed
            .iter()
            .map(PathBuf::from)
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.trim_end_matches(".zst") == format!("{native_id}.jsonl"))
            })
            .filter(existing)
            .collect(),
        "antigravity" => indexed
            .iter()
            .filter_map(|p| Path::new(p).parent()?.parent())
            .map(|root| {
                root.join("brain")
                    .join(native_id)
                    .join(".system_generated/logs/transcript.jsonl")
            })
            .filter(existing)
            .take(1)
            .collect(),
        _ => indexed.iter().map(PathBuf::from).filter(existing).collect(),
    }
}

fn read_log(path: &Path, parse_line: fn(&str) -> Option<UserMessage>) -> Result<Vec<UserMessage>> {
    let mut reader = open_buffered_reader(path, 0)?;
    let mut line = Vec::new();
    let mut messages = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(messages);
        }
        messages.extend(parse_line(&String::from_utf8_lossy(&line)));
    }
}

fn claude_message(line: &str) -> Option<UserMessage> {
    if !line.contains("\"user\"") || line.contains("\"tool_result\"") {
        return None;
    }
    let obj: Value = serde_json::from_str(line).ok()?;
    let flag = |name: &str| obj.get(name).and_then(Value::as_bool).unwrap_or(false);
    if obj.get("type")?.as_str()? != "user"
        || flag("isMeta")
        || flag("isSidechain")
        || flag("isCompactSummary")
    {
        return None;
    }
    // Recent Claude Code versions record who sent each entry. Older logs need the tag check below.
    let origin = obj
        .get("origin")
        .and_then(|o| o.get("kind"))
        .and_then(Value::as_str);
    if origin.is_some_and(|kind| kind != "human") {
        return None;
    }
    let text = claude_typed_text(&content_text(obj.get("message")?.get("content")?), origin)?;
    message(&obj, "timestamp", &text)
}

fn claude_typed_text(raw: &str, origin: Option<&str>) -> Option<String> {
    let text = SYSTEM_REMINDER_RE.replace_all(raw, "");
    let text = text.trim();
    if let Some(name) = COMMAND_NAME_RE.captures(text) {
        let args = COMMAND_ARGS_RE
            .captures(text)
            .map(|c| c[1].trim().to_string())
            .unwrap_or_default();
        return Some(format!("{} {args}", name[1].trim()).trim().to_string());
    }
    if text.starts_with("<wake") {
        return WAKE_MESSAGE_RE
            .captures(text)
            .map(|c| unescape_entities(&c[1]));
    }
    let is_shell_escape = text.starts_with("<bash-") || text.starts_with("<local-command-");
    if is_shell_escape
        || text.starts_with("[Request interrupted")
        || (origin.is_none() && MACHINE_TAG_RE.is_match(text))
    {
        return None;
    }
    Some(text.to_string())
}

fn codex_message(line: &str) -> Option<UserMessage> {
    // Codex moved typed messages from `user_message` events to completed `UserMessage` items.
    if !line.contains("\"user_message\"") && !line.contains("\"UserMessage\"") {
        return None;
    }
    let obj: Value = serde_json::from_str(line).ok()?;
    let payload = obj.get("payload")?;
    let text = match payload.get("type")?.as_str()? {
        "user_message" => payload.get("message")?.as_str()?.to_string(),
        "item_completed" => {
            let item = payload.get("item")?;
            if item.get("type")?.as_str()? != "UserMessage" {
                return None;
            }
            content_text(item.get("content")?)
        }
        _ => return None,
    };
    message(&obj, "timestamp", &text)
}

fn antigravity_message(line: &str) -> Option<UserMessage> {
    if !line.contains("USER_INPUT") {
        return None;
    }
    let obj: Value = serde_json::from_str(line).ok()?;
    if obj.get("type")?.as_str()? != "USER_INPUT" || obj.get("source")?.as_str()? != "USER_EXPLICIT"
    {
        return None;
    }
    let content = obj.get("content")?.as_str()?;
    let text = ANTIGRAVITY_REQUEST_RE
        .captures(content)
        .map_or(content, |c| c.get(1).map_or("", |m| m.as_str()));
    message(&obj, "created_at", text)
}

fn message(obj: &Value, time_field: &str, text: &str) -> Option<UserMessage> {
    let timestamp_ms = parse_timestamp_ms(obj.get(time_field));
    let text = excerpt(text);
    (timestamp_ms > 0 && !text.is_empty()).then_some(UserMessage { timestamp_ms, text })
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            let text: Vec<&str> = blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect();
            if text.is_empty() && !blocks.is_empty() {
                "(image)".to_string()
            } else {
                text.join("\n")
            }
        }
        _ => String::new(),
    }
}

fn excerpt(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(MAX_MESSAGE_CHARS) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_string(),
    }
}

fn unescape_entities(text: &str) -> String {
    // `&amp;` goes last so that an escaped entity such as `&amp;lt;` is unescaped only once.
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::{DiscoveryRoots, ParseBatch};
    use burnlog_pricing::PricingResolver;
    use std::collections::BTreeMap;

    fn texts(lines: &[&str], parse_line: fn(&str) -> Option<UserMessage>) -> Vec<String> {
        lines
            .iter()
            .filter_map(|l| parse_line(l))
            .map(|m| m.text)
            .collect()
    }

    #[test]
    fn claude_keeps_typed_messages_and_drops_machine_entries() {
        let lines = [
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"content":"fix the login"}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01Z","isMeta":true,"message":{"content":"meta"}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:02Z","isCompactSummary":true,"message":{"content":"summary"}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:03Z","origin":{"kind":"task-notification"},"message":{"content":"agent finished"}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:04Z","message":{"content":"<task-notification>done</task-notification>"}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:05Z","message":{"content":[{"type":"tool_result","content":"ok"}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:06Z","message":{"content":"[Request interrupted by user]"}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:07Z","message":{"content":"<command-name>/review</command-name><command-args>src</command-args>"}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:08Z","origin":{"kind":"human"},"message":{"content":[{"type":"text","text":"<system-reminder>note</system-reminder>ship it"},{"type":"image"}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:09Z","message":{"content":[{"type":"image"}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:10Z","origin":{"kind":"human"},"message":{"content":"<wake reason=\"mention\"><message trigger=\"true\" from=\"human\" id=\"m1\">that&#39;s &lt;done&gt;</message></wake>"}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:11Z","origin":{"kind":"human"},"message":{"content":"<wake reason=\"timer\"></wake>"}}"#,
        ];
        assert_eq!(
            texts(&lines, claude_message),
            [
                "fix the login",
                "/review src",
                "ship it",
                "(image)",
                "that's <done>"
            ]
        );
    }

    #[test]
    fn codex_reads_both_message_formats() {
        let lines = [
            r#"{"timestamp":"2026-01-01T00:00:00Z","type":"event_msg","payload":{"type":"user_message","message":"old format"}}"#,
            r#"{"timestamp":"2026-01-01T00:00:01Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"text","text":"new format"}]}}}"#,
            r#"{"timestamp":"2026-01-01T00:00:02Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","content":[{"type":"text","text":"mentions \"UserMessage\""}]}}}"#,
        ];
        assert_eq!(texts(&lines, codex_message), ["old format", "new format"]);
    }

    #[test]
    fn antigravity_reads_only_the_request() {
        let lines = [
            r#"{"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-01-01T00:00:00Z","content":"<USER_REQUEST>\nadd tests\n</USER_REQUEST>\n<ADDITIONAL_METADATA>time</ADDITIONAL_METADATA>"}"#,
            r#"{"source":"SYSTEM","type":"USER_INPUT","created_at":"2026-01-01T00:00:01Z","content":"injected"}"#,
        ];
        assert_eq!(texts(&lines, antigravity_message), ["add tests"]);
    }

    #[test]
    fn long_messages_are_cut_on_a_character_boundary() {
        let cut = excerpt(&"é".repeat(MAX_MESSAGE_CHARS + 5));
        assert_eq!(cut.chars().count(), MAX_MESSAGE_CHARS + 1);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn reads_an_indexed_session_and_keeps_its_text_out_of_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join(".claude/projects/-workspace-repo-a");
        std::fs::create_dir_all(&project).unwrap();
        let log = project.join("sess-1.jsonl");
        std::fs::write(
            &log,
            concat!(
                r#"{"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"content":"SENTINEL_MESSAGE"}}"#,
                "\n",
                r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01Z","message":{"id":"m1","model":"model-a","usage":{"input_tokens":10,"output_tokens":5},"content":[]}}"#,
                "\n",
                r#"{"type":"ai-title","aiTitle":"Fix the login","sessionId":"sess-1"}"#,
                "\n",
            ),
        )
        .unwrap();
        let index = dir.path().join("index.db");
        let mut store = IndexStore::open(&index).unwrap();
        let ctx = crate::AdapterContext {
            device_id: "dev".into(),
            local_home: dir.path().to_string_lossy().to_string(),
        };
        let pricing = PricingResolver::from_models(BTreeMap::new());
        crate::run_indexer(
            &mut store,
            &DiscoveryRoots::under(dir.path()),
            &pricing,
            &ctx,
        )
        .unwrap();

        let key = "dev:claude:sess-1";
        let read = |store: &IndexStore, device: &str| {
            read_session_messages(store, device, key)
                .unwrap()
                .map(|m| m.into_iter().map(|m| m.text).collect::<Vec<_>>())
        };
        assert_eq!(read(&store, "dev"), Some(vec!["SENTINEL_MESSAGE".into()]));
        assert_eq!(read(&store, "other-device"), None);
        assert_eq!(
            store.list_sessions(None).unwrap()[0]
                .title_redacted
                .as_deref(),
            Some("Fix the login")
        );

        std::fs::remove_file(&log).unwrap();
        assert_eq!(read(&store, "dev"), None);

        store.upsert_parse_batch(&ParseBatch::default()).unwrap();
        drop(store);
        for file in std::fs::read_dir(dir.path()).unwrap().flatten() {
            if file.path().is_file() {
                let bytes = std::fs::read(file.path()).unwrap();
                assert!(!bytes.windows(16).any(|w| w == b"SENTINEL_MESSAGE"));
            }
        }
    }
}
