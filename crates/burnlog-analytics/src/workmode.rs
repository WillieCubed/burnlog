//! Tool-signal work-mode classifier returning one of six canonical buckets.

use serde::Serialize;

/// Canonical work modes returned by [`classify_work_mode`].
pub const WORK_MODES: [&str; 6] = ["code", "writing", "research", "design", "ops", "general"];

/// Aggregated spend and session counts for one work mode.
#[derive(Debug, Clone, Serialize)]
pub struct WorkModeRow {
    pub work_mode: String,
    pub sessions: usize,
    pub turns: usize,
    pub tokens: u64,
    pub cost_usd: f64,
    pub share_pct: f64,
}

/// Return `Some(mode)` if `raw` is already one of the six canonical work modes.
pub fn canonical_work_mode(raw: Option<&str>) -> Option<&'static str> {
    let s = raw?.trim().to_ascii_lowercase();
    WORK_MODES.iter().copied().find(|m| *m == s)
}

/// Classify a session into `"code" | "writing" | "research" | "design" | "ops" | "general"`
/// from its `(tool_name, category)` tool-call signals.
pub fn classify_work_mode<'a, I>(tools: I) -> &'static str
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut code: usize = 0;
    let mut writing: usize = 0;
    let mut research: usize = 0;
    let mut design: usize = 0;
    let mut ops: usize = 0;

    for (raw_name, raw_cat) in tools {
        let name = raw_name.to_ascii_lowercase();
        let cat = raw_cat.to_ascii_lowercase();

        if cat == "images_and_screenshots"
            || contains_any(
                &name,
                &[
                    "figma",
                    "penpot",
                    "sketch",
                    "canvas",
                    "storybook",
                    "generate_image",
                    "image_gen",
                    "view_image",
                    "screenshot",
                ],
            )
        {
            design += 3;
            continue;
        }

        if matches!(cat.as_str(), "ci_polling" | "ci_log_reading" | "sleep_wait")
            || contains_any(
                &name,
                &[
                    "docker",
                    "kubectl",
                    "terraform",
                    "ansible",
                    "helm",
                    "deploy",
                    "cloudflare",
                    "launchctl",
                    "systemd",
                    "ssh",
                ],
            )
        {
            ops += 3;
            continue;
        }

        if contains_any(
            &name,
            &[
                "notion",
                "gdoc",
                "google_doc",
                "obsidian",
                "confluence",
                "latex",
                "grammar",
                "slides",
                "presentation",
                "spreadsheet",
                "gmail",
                "send_email",
                "email",
                "draft_doc",
                "blog",
            ],
        ) {
            writing += 3;
            continue;
        }

        if contains_any(
            &name,
            &[
                "webfetch",
                "websearch",
                "web_search",
                "search_web",
                "web_fetch",
                "fetch_url",
                "query-docs",
                "resolve-library-id",
                "read_resource",
                "list_resources",
                "arxiv",
                "scholar",
                "context7",
            ],
        ) {
            research += 3;
            continue;
        }

        match cat.as_str() {
            "build_and_test" => code += 4,
            "file_edit_write" => code += 3,
            "git_and_pr" => code += 2,
            "other_shell" => {}
            "file_read_search" => research += 1,
            "mcp_tools" => {
                if contains_any(&name, &["design", "image", "browser", "devtools"]) {
                    design += 2;
                } else if contains_any(&name, &["docs", "search", "wiki"]) {
                    research += 2;
                } else if contains_any(&name, &["write", "doc", "mail", "note"]) {
                    writing += 2;
                } else if contains_any(&name, &["github", "ci", "ops", "k8s", "aws", "gcloud"]) {
                    ops += 2;
                }
            }
            _ => {}
        }
    }

    let scores = [
        ("code", code),
        ("writing", writing),
        ("research", research),
        ("design", design),
        ("ops", ops),
    ];
    let mut best_mode = "general";
    let mut best_score = 0usize;
    for (mode, score) in scores {
        if score > best_score {
            best_score = score;
            best_mode = mode;
        }
    }
    best_mode
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_all_six_work_modes() {
        assert_eq!(
            classify_work_mode([
                ("Edit", "file_edit_write"),
                ("Bash", "build_and_test"),
                ("Read", "file_read_search"),
            ]),
            "code"
        );
        assert_eq!(
            classify_work_mode([
                ("mcp__notion__create_page", "mcp_tools"),
                ("mcp__gmail__draft", "mcp_tools"),
            ]),
            "writing"
        );
        assert_eq!(
            classify_work_mode([
                ("WebSearch", "file_read_search"),
                ("WebFetch", "file_read_search"),
                ("Read", "file_read_search"),
            ]),
            "research"
        );
        assert_eq!(
            classify_work_mode([
                ("view_image", "images_and_screenshots"),
                ("mcp__figma__get_node", "mcp_tools"),
            ]),
            "design"
        );
        assert_eq!(
            classify_work_mode([
                ("Bash", "ci_polling"),
                ("Bash", "ci_log_reading"),
                ("Bash", "git_and_pr"),
            ]),
            "ops"
        );
        assert_eq!(classify_work_mode([]), "general");
        assert_eq!(classify_work_mode([("unknown", "other_tool")]), "general");
    }

    #[test]
    fn realistic_coding_session_with_shell_and_git_classifies_as_code() {
        let mut tools = vec![("Bash", "other_shell"); 25];
        tools.extend(vec![("Read", "file_read_search"); 18]);
        tools.extend(vec![("Bash", "git_and_pr"); 7]);
        tools.extend(vec![("Edit", "file_edit_write"); 6]);
        tools.extend(vec![("Bash", "build_and_test"); 5]);
        assert_eq!(classify_work_mode(tools), "code");

        assert_eq!(
            classify_work_mode([
                ("Bash", "ci_polling"),
                ("Bash", "ci_log_reading"),
                ("Bash", "deploy_script"),
                ("Bash", "docker compose up"),
            ]),
            "ops"
        );
    }

    #[test]
    fn canonical_work_mode_rejects_non_canonical_values() {
        assert_eq!(canonical_work_mode(Some("code")), Some("code"));
        assert_eq!(canonical_work_mode(Some("OPS")), Some("ops"));
        assert_eq!(canonical_work_mode(Some("interactive")), None);
        assert_eq!(canonical_work_mode(None), None);
    }
}
