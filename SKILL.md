---
name: burnlog
description: Profile AI coding agent token spend, active hours, causal context bloat, tool-call waste, and git/PR ROI locally with the burnlog Rust CLI.
---

# burnlog

Use the local `burnlog` binary to query indexed spend and diagnostics across Claude Code, Codex, Antigravity, Gemini CLI, GitHub Copilot CLI, OpenCode, and LM Studio.

## Common commands

Query commands share `--since YYYY-MM-DD`, `--until YYYY-MM-DD`, `--device ID`, `--source AGENT`, `--model SUBSTR`, `--include-undated`, `--no-refresh`, and `--format table|json|csv`.

- `burnlog init [--force]` — write starter `projects.toml` and `devices.toml` in the config directory.
- `burnlog group [--manifest PATH] [--no-refresh]` — interactively map unmapped folders into `projects.toml`.
- `burnlog refresh` — incrementally index local agent logs into SQLite WAL storage.
- `burnlog statusline [--format table|json|csv]` — print compact today / 5-hour block spend from SQLite without refreshing (returns JSON with `"error": "no index"` if the index is missing).
- `burnlog daily|weekly|monthly|session [--plan NAME]` — roll up token usage and API-equivalent cost (`--plan` is accepted only on these rollup commands).
- `burnlog blocks` — inspect 5-hour billing windows and live burn-rate projections.
- `burnlog report --level org|product|repo [--manifest PATH]` — attribute spend across orgs, products, and repos with exact reconciliation (`delta=0.0000`).
- `burnlog top [--limit 20] [--manifest PATH]` — list the most expensive sessions with project attribution.
- `burnlog hours [--gap-minutes 15]` — report wall-clock hours, session-hours, concurrency ratio, and spend per hour.
- `burnlog tools` — break down direct spend, error rate, duration, payload MB, and CI polling/log waste by tool category.
- `burnlog bloat [--limit 15]` — attribute downstream context-carry cost causally to prior tool outputs while conserving total session cost.
- `burnlog roi [--with-prs] [--manifest PATH]` — join session spend with local git commits, optional merged PRs, and active hours.
- `burnlog audit [--no-refresh] [--format table|json|csv]` — detect runaway CI poll loops, oversized screenshots, unpriced models, and retention settings.
- `burnlog export [--since-cursor MS] [--format bundle] [--out PATH]` — export a zero-prompt `burnlog-bundle-v1` zstd archive.
- `burnlog sync push [--dir PATH | --s3 URI] [--since-cursor MS]` — push local sync bundles to a shared folder or S3/R2 bucket.
- `burnlog sync pull [--peer HOST [--remote-bin BIN] | --dir PATH | --s3 URI --peer-id ID] [--since-cursor MS]` — pull peer bundles over SSH, a shared folder, or S3/R2.
- `burnlog sync import-legacy --device ID --ccusage PATH --meta PATH` — import legacy Python v0.3.0 cache files.
- `burnlog sync peers` — show recorded sync peer checkpoints.
- `burnlog pricing update` — refresh local LiteLLM and `models.dev` pricing caches.
- `burnlog pricing list [--filter SUBSTR] [--limit 40]` — list known model prices.
- `burnlog pricing show MODEL` — show pricing JSON for a single model identifier.
- `burnlog doctor` — verify agent roots, unpriced turn counts, retention settings, sync peers, and SQLite integrity.
- `burnlog ui [--port 4319] [--no-open]` — launch the embedded local web UI on `127.0.0.1` (`Overview`, `Projects`, `Sessions`, `Bloat & Tools`, `ROI & Devices`), including the full-screen **Spend Map** (expand from `Overview` or `Projects`, `Esc` to exit) and multi-lens **ROI** (`Commits`, `Merged PRs`, `Active hours`).

Pass `--no-refresh` when chaining multiple queries against an already-fresh index.

## Environment variables

- `BURNLOG_DEVICE_ID`, `BURNLOG_CONFIG_DIR`, `BURNLOG_CACHE_DIR`, `BURNLOG_INDEX_PATH` — override device identity, config/cache dirs, and SQLite index path.
- `BURNLOG_ADAPTER`, `BURNLOG_PROFILE` — restrict indexing to one adapter or enable per-adapter timing output.
- `BURNLOG_S3_ENDPOINT`, `BURNLOG_S3_REGION`, `BURNLOG_S3_ACCESS_KEY_ID`, `BURNLOG_S3_SECRET_ACCESS_KEY` — S3/R2 sync credentials (fall back to `AWS_ENDPOINT_URL`, `AWS_REGION`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`).
- `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GEMINI_DATA_DIR`, `COPILOT_HOME`, `OPENCODE_DATA_DIR` — override default agent log roots.
