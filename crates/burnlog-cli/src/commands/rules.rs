use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use anyhow::Result;
use burnlog_adapters::classify::{classify_bash, classify_claude_tool, extract_program};
use burnlog_analytics::{QueryFilter, query_tools_with_rules};
use burnlog_core::{BurnlogConfig, LabelRule, RulesConfig, RulesEngine};
use burnlog_pricing::PricingResolver;
use comfy_table::{CellAlignment, ContentArrangement, Table, presets::UTF8_BORDERS_ONLY};

use crate::cli::{FilterArgs, OutputFormat, RulesCmd};
use crate::commands::open_and_maybe_refresh;

pub(crate) fn run_rules(cfg: &BurnlogConfig, action: Option<RulesCmd>) -> Result<()> {
    match action.unwrap_or(RulesCmd::List {
        format: OutputFormat::Table,
    }) {
        RulesCmd::List { format } => run_rules_list(format),
        RulesCmd::Test { input, file } => run_rules_test(&input, file.as_ref()),
        RulesCmd::Preview { file, filter } => run_rules_preview(cfg, file.as_ref(), &filter),
        RulesCmd::Check { file, no_refresh } => run_rules_check(cfg, file.as_ref(), no_refresh),
    }
}

fn load_rules_engine(file: Option<&PathBuf>) -> Result<RulesEngine> {
    if let Some(path) = file {
        let cfg = RulesConfig::load(path)?;
        Ok(RulesEngine::new(cfg))
    } else {
        Ok(RulesEngine::load_default())
    }
}

fn run_rules_list(format: OutputFormat) -> Result<()> {
    let engine = RulesEngine::load_default();
    let rules = engine.describe_rules();
    match format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&rules)?),
        OutputFormat::Csv => {
            println!("source,category,waste,programs,tools");
            for r in &rules {
                println!(
                    "{},{},{},{},{}",
                    r.source,
                    r.category,
                    r.is_waste,
                    r.programs.join(" "),
                    r.tools.join(" ")
                );
            }
        }
        OutputFormat::Table => {
            let mut table = Table::new();
            table.load_preset(UTF8_BORDERS_ONLY);
            table.set_content_arrangement(ContentArrangement::Dynamic);
            table.set_header(vec!["Source", "Category", "Waste", "Programs / Tools"]);
            for r in &rules {
                let mut matchers = Vec::new();
                if !r.programs.is_empty() {
                    matchers.push(format!("programs: {}", r.programs.join(", ")));
                }
                if !r.tools.is_empty() {
                    matchers.push(format!("tools: {}", r.tools.join(", ")));
                }
                table.add_row(vec![
                    r.source.clone(),
                    r.category.clone(),
                    if r.is_waste { "yes" } else { "" }.to_string(),
                    matchers.join(" | "),
                ]);
            }
            println!("{table}");
            println!(
                "File: {} | idle_minutes: {} | timezone: {}",
                RulesConfig::default_path().display(),
                engine.idle_minutes(),
                if engine.use_local_tz() {
                    "local"
                } else {
                    "utc"
                }
            );
            if let Some(notice) = engine.skipped_notice() {
                println!("{notice}");
            }
        }
    }
    Ok(())
}

fn looks_like_tool_name(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.contains(' ') {
        return false;
    }
    trimmed.starts_with("mcp__")
        || matches!(
            trimmed,
            "Read"
                | "Glob"
                | "Grep"
                | "LS"
                | "Edit"
                | "MultiEdit"
                | "Write"
                | "NotebookEdit"
                | "WebFetch"
                | "WebSearch"
                | "Task"
                | "Agent"
                | "Skill"
                | "TaskOutput"
                | "TaskStop"
                | "view_image"
                | "read_file"
                | "search"
                | "web_search"
                | "web_fetch"
                | "search_web"
                | "fetch_url"
                | "apply_patch"
                | "manage_task"
        )
}

fn classify_test_input(
    engine: &RulesEngine,
    input: &str,
) -> (String, Option<String>, burnlog_core::CategoryMatch) {
    if looks_like_tool_name(input) {
        let cls = classify_claude_tool(input.trim(), None);
        let matched = engine.classify_call(
            input.trim(),
            None,
            &cls.category,
            cls.is_ci_poll || cls.is_ci_log || cls.is_sleep_wait,
        );
        (input.trim().to_string(), None, matched)
    } else {
        let cls = classify_bash(input);
        let program = extract_program(input);
        let matched = engine.classify_call(
            "Bash",
            program.as_deref(),
            &cls.category,
            cls.is_ci_poll || cls.is_ci_log || cls.is_sleep_wait,
        );
        ("Bash".to_string(), program, matched)
    }
}

fn run_rules_test(input: &str, file: Option<&PathBuf>) -> Result<()> {
    let engine = load_rules_engine(file)?;
    let (tool, program, matched) = classify_test_input(&engine, input);
    println!("tool:     {tool}");
    println!("program:  {}", program.as_deref().unwrap_or("(none)"));
    println!("category: {}", matched.category);
    println!(
        "rule:     {} ({})",
        matched.rule_name,
        if matched.is_user_rule {
            "user"
        } else {
            "builtin"
        }
    );
    println!("waste:    {}", if matched.is_waste { "yes" } else { "no" });
    Ok(())
}

fn run_rules_preview(
    cfg: &BurnlogConfig,
    file: Option<&PathBuf>,
    filter: &FilterArgs,
) -> Result<()> {
    let pricing = PricingResolver::load_default()?;
    let store = open_and_maybe_refresh(cfg, &pricing, !filter.no_refresh)?;
    let baseline_engine = RulesEngine::default();
    let candidate_engine = load_rules_engine(file)?;
    let qf: QueryFilter = filter.to_filter();
    let base = query_tools_with_rules(&store, &qf, &baseline_engine)?;
    let cand = query_tools_with_rules(&store, &qf, &candidate_engine)?;

    let mut by_cat: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for c in &base.categories {
        by_cat.entry(c.category.clone()).or_default().0 += c.cost_usd;
    }
    for c in &cand.categories {
        by_cat.entry(c.category.clone()).or_default().1 += c.cost_usd;
    }

    let mut table = Table::new();
    table.load_preset(UTF8_BORDERS_ONLY);
    table.set_content_arrangement(ContentArrangement::Dynamic);
    table.set_header(vec!["Category", "Default", "With rules", "Delta"]);
    for col in table.column_iter_mut().skip(1) {
        col.set_cell_alignment(CellAlignment::Right);
    }
    for (cat, (b, c)) in &by_cat {
        let delta = c - b;
        if delta.abs() < 0.005 && b.abs() < 0.005 && c.abs() < 0.005 {
            continue;
        }
        table.add_row(vec![
            cat.clone(),
            format!("${b:.2}"),
            format!("${c:.2}"),
            if delta >= 0.0 {
                format!("+${delta:.2}")
            } else {
                format!("-${:.2}", -delta)
            },
        ]);
    }
    println!("{table}");
    let total_delta = cand.total_cost_usd - base.total_cost_usd;
    println!(
        "Total spend change: ${:.2} (default ${:.2} -> with rules ${:.2})",
        total_delta, base.total_cost_usd, cand.total_cost_usd
    );
    Ok(())
}

fn run_rules_check(cfg: &BurnlogConfig, file: Option<&PathBuf>, no_refresh: bool) -> Result<()> {
    let path = file.cloned().unwrap_or_else(RulesConfig::default_path);
    let engine = if let Some(p) = file {
        RulesEngine::new(RulesConfig::load(p)?)
    } else if path.is_file() {
        RulesEngine::new(RulesConfig::load(&path)?)
    } else {
        println!(
            "no rules file at {}; built-in defaults are active",
            path.display()
        );
        return Ok(());
    };

    let mut issues = engine.validate();
    let pricing = PricingResolver::load_default()?;
    if cfg.index_path.is_file() || !no_refresh {
        let store = open_and_maybe_refresh(cfg, &pricing, !no_refresh)?;
        let tools = query_tools_with_rules(&store, &QueryFilter::default(), &engine)?;
        let mut cat_counts: HashMap<String, usize> = HashMap::new();
        for c in &tools.categories {
            *cat_counts.entry(c.category.clone()).or_default() += c.calls;
        }
        for rule in &engine.config().category {
            let name = rule.name.trim();
            if !name.is_empty() && cat_counts.get(name).copied().unwrap_or(0) == 0 {
                issues.push(format!("category rule '{name}' matched 0 tool calls"));
            }
        }
        let sessions = store.list_sessions(None)?;
        let mut label_counts: HashMap<String, usize> = HashMap::new();
        for s in &sessions {
            for label in engine.match_session_labels(s) {
                *label_counts.entry(label).or_default() += 1;
            }
        }
        for label in &engine.config().label {
            let name = label.name.trim();
            if !name.is_empty() && label_counts.get(name).copied().unwrap_or(0) == 0 {
                issues.push(format!("label '{name}' matched 0 sessions"));
            }
        }
    }

    if issues.is_empty() {
        println!("rules check: ok ({})", path.display());
    } else {
        for issue in &issues {
            println!("warning: {issue}");
        }
        println!("rules check: {} warning(s)", issues.len());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_label(
    name: Option<String>,
    folders: Vec<String>,
    titles: Vec<String>,
    sessions: Vec<String>,
    list: bool,
    remove: Option<String>,
    file: Option<PathBuf>,
) -> Result<()> {
    let path = file.unwrap_or_else(RulesConfig::default_path);
    let mut rules_cfg = if path.is_file() {
        RulesConfig::load(&path)?
    } else {
        RulesConfig::default()
    };

    if list || (name.is_none() && remove.is_none()) {
        if rules_cfg.label.is_empty() {
            println!("no labels defined in {}", path.display());
        } else {
            for l in &rules_cfg.label {
                let mut parts = Vec::new();
                if !l.folders.is_empty() {
                    parts.push(format!("folders={}", l.folders.join(",")));
                }
                if !l.titles.is_empty() {
                    parts.push(format!("titles={}", l.titles.join(",")));
                }
                if !l.sessions.is_empty() {
                    parts.push(format!("sessions={}", l.sessions.join(",")));
                }
                println!("{}  {}", l.name, parts.join("  "));
            }
        }
        return Ok(());
    }

    if let Some(target) = remove {
        let before = rules_cfg.label.len();
        rules_cfg.label.retain(|l| l.name != target);
        if rules_cfg.label.len() == before {
            anyhow::bail!("no label named '{target}' in {}", path.display());
        }
        rules_cfg.save(&path)?;
        println!("removed label '{target}' from {}", path.display());
        return Ok(());
    }

    let label_name = name.unwrap().trim().to_string();
    if label_name.is_empty() {
        anyhow::bail!("label name must not be empty");
    }
    if folders.is_empty() && titles.is_empty() && sessions.is_empty() {
        anyhow::bail!("provide at least one --folder, --title, or --session");
    }
    if let Some(existing) = rules_cfg.label.iter_mut().find(|l| l.name == label_name) {
        for f in folders {
            if !existing.folders.contains(&f) {
                existing.folders.push(f);
            }
        }
        for t in titles {
            if !existing.titles.contains(&t) {
                existing.titles.push(t);
            }
        }
        for s in sessions {
            if !existing.sessions.contains(&s) {
                existing.sessions.push(s);
            }
        }
    } else {
        rules_cfg.label.push(LabelRule {
            name: label_name.clone(),
            folders,
            titles,
            sessions,
        });
    }
    rules_cfg.save(&path)?;
    println!("saved label '{label_name}' in {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_test_classifies_shell_and_tools() {
        let cfg = RulesConfig {
            category: vec![burnlog_core::CategoryRule {
                name: "Drafting".into(),
                programs: vec!["pandoc".into()],
                tools: vec!["mcp__docs__*".into()],
                waste: false,
            }],
            ..Default::default()
        };
        let engine = RulesEngine::new(cfg);

        let (tool, prog, m) = classify_test_input(&engine, "pandoc draft.md -o out.pdf");
        assert_eq!(tool, "Bash");
        assert_eq!(prog.as_deref(), Some("pandoc"));
        assert_eq!(m.category, "Drafting");
        assert!(m.is_user_rule);

        let (tool2, prog2, m2) = classify_test_input(&engine, "mcp__docs__read_page");
        assert_eq!(tool2, "mcp__docs__read_page");
        assert_eq!(prog2, None);
        assert_eq!(m2.category, "Drafting");
        assert!(m2.is_user_rule);
    }

    #[test]
    fn label_add_list_and_remove_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "burnlog-rules-test-{}-{}",
            std::process::id(),
            burnlog_core::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rules.toml");
        run_label(
            Some("Manuscript".into()),
            vec!["~/Book".into()],
            vec![],
            vec![],
            false,
            None,
            Some(file.clone()),
        )
        .unwrap();
        let cfg = RulesConfig::load(&file).unwrap();
        assert_eq!(cfg.label.len(), 1);
        assert_eq!(cfg.label[0].name, "Manuscript");
        run_label(
            None,
            vec![],
            vec![],
            vec![],
            false,
            Some("Manuscript".into()),
            Some(file.clone()),
        )
        .unwrap();
        let cfg = RulesConfig::load(&file).unwrap();
        assert!(cfg.label.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
