---
name: burnlog
description: Profile AI coding agent token spend, active hours, causal context bloat, tool-call waste, and git/PR ROI locally with the burnlog Rust CLI.
---

# burnlog

Use the local `burnlog` binary to query indexed spend and diagnostics across Claude Code, Codex, Antigravity, Gemini CLI, GitHub Copilot CLI, OpenCode, and LM Studio.

## Common commands

- `burnlog refresh` — incrementally index local agent logs into SQLite WAL storage.
- `burnlog statusline` — print compact today / 5-hour block spend in under 20 ms without refreshing.
- `burnlog daily|weekly|monthly|session [--since YYYY-MM-DD] [--until YYYY-MM-DD] [--device NAME] [--source AGENT] [--plan NAME] [--format json|csv|table]` — roll up token usage and API-equivalent cost.
- `burnlog blocks` — inspect 5-hour billing windows and live burn-rate projections.
- `burnlog report --level org|product|repo [--format json]` — attribute spend across orgs, products, and repos with exact reconciliation (`delta=0.0000`).
- `burnlog top [--limit 20]` — list the most expensive sessions.
- `burnlog hours [--gap-minutes 15]` — report wall-clock hours, session-hours, concurrency ratio, and spend per hour.
- `burnlog tools [--format json]` — break down direct spend, error rate, duration, payload MB, and CI polling/log waste by tool category.
- `burnlog bloat [--format json]` — attribute downstream context-carry cost causally to prior tool outputs while conserving total session cost.
- `burnlog roi [--with-prs] [--format json]` — join session spend with local git commits and optional merged PRs.
- `burnlog audit [--format json]` — detect runaway CI poll loops, oversized screenshots, unpriced models, and retention settings.
- `burnlog sync push|pull` — sync zero-prompt `burnlog-bundle-v1` archives over SSH, shared folders, or S3/R2.
- `burnlog doctor` — verify agent roots, unpriced turn counts, retention settings, sync peers, and SQLite integrity.
- `burnlog ui [--port 4319] [--no-open]` — launch the embedded local web UI on `127.0.0.1`.

Pass `--no-refresh` when chaining multiple queries against an already-fresh index.
