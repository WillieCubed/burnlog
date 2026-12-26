//! Model identifier normalization and alias candidate generation.

pub(crate) fn candidate_keys(model: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let push = |keys: &mut Vec<String>, s: String| {
        if !s.is_empty() && !keys.contains(&s) {
            keys.push(s);
        }
    };
    push(&mut keys, model.to_string());
    // Strip known provider prefixes.
    for prefix in [
        "anthropic/",
        "openai/",
        "google/",
        "vertex_ai/",
        "bedrock/",
        "github-copilot/",
        "copilot/",
        "deepseek/",
        "xai/",
    ] {
        if let Some(rest) = model.strip_prefix(prefix) {
            push(&mut keys, rest.to_string());
        }
    }
    // Also strip generic single slash prefix if present.
    if let Some((_prov, rest)) = model.split_once('/') {
        push(&mut keys, rest.to_string());
    }
    // Strip `-YYYYMMDD` / `-YYYY-MM-DD`, `-latest`, and harness effort/control suffixes.
    let base_list = keys.clone();
    for k in base_list {
        if let Some(stripped) = strip_date_suffix(&k) {
            push(&mut keys, stripped.to_string());
        }
        if let Some(stripped) = k.strip_suffix("-latest") {
            push(&mut keys, stripped.to_string());
        }
        for suffix in [
            "-tiered-xhigh",
            "-tiered-high",
            "-tiered-medium",
            "-tiered-low",
            "-control",
            "-xhigh",
            "-high",
            "-medium",
            "-low",
            "-n",
        ] {
            if let Some(stripped) = k.strip_suffix(suffix) {
                push(&mut keys, stripped.to_string());
            }
        }
        // `models.dev` omits the major version on some Gemini codenames (e.g. `gemini-4-X` -> `gemini-X`).
        if let Some(rest) = k.strip_prefix("gemini-4-") {
            push(&mut keys, format!("gemini-{rest}"));
        }
        // Copilot reports `claude-opus-4.6` while LiteLLM uses `claude-opus-4-6`.
        if k.starts_with("claude-") && k.contains('.') {
            push(&mut keys, k.replace('.', "-"));
        }
    }
    let second_pass = keys.clone();
    for k in second_pass {
        if let Some(rest) = k.strip_prefix("gemini-4-") {
            push(&mut keys, format!("gemini-{rest}"));
        }
        if k.starts_with("claude-") && k.contains('.') {
            push(&mut keys, k.replace('.', "-"));
        }
        if let Some(stripped) = strip_date_suffix(&k) {
            push(&mut keys, stripped.to_string());
        }
    }
    keys
}

fn strip_date_suffix(s: &str) -> Option<&str> {
    // Matches -YYYYMMDD (9 chars) or -YYYY-MM-DD (11 chars).
    if s.len() > 9 {
        let tail = &s[s.len() - 9..];
        if tail.starts_with('-') && tail[1..].bytes().all(|b| b.is_ascii_digit()) {
            return Some(&s[..s.len() - 9]);
        }
    }
    if s.len() > 11 {
        let tail = &s[s.len() - 11..];
        let b = tail.as_bytes();
        if b[0] == b'-'
            && b[5] == b'-'
            && b[8] == b'-'
            && b[1..5].iter().all(|c| c.is_ascii_digit())
            && b[6..8].iter().all(|c| c.is_ascii_digit())
            && b[9..11].iter().all(|c| c.is_ascii_digit())
        {
            return Some(&s[..s.len() - 11]);
        }
    }
    None
}
