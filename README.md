# token-cost

Aggregate local AI coding-agent token usage and API-equivalent USD cost across multiple devices, grouped by organization, product, and repository.

`ccusage` parses local agent logs and prices tokens, but it drops project paths on non-Claude sources and collapses multi-repo umbrella sessions into one row. `token-cost` keeps `ccusage` as the token-and-cost source of truth, joins each session to its real workspace across Claude Code, Codex, Antigravity, Gemini CLI, GitHub Copilot, and OpenCode, splits umbrella sessions per turn using tool-call paths, deduplicates sessions across machines, and reconciles every dollar back to `ccusage`.

## Requirements

- Python 3.11 or newer on the reporting machine (zero third-party dependencies).
- Python 3.9 or newer on any remote SSH machine (`collect_meta.py` and `collect_hours.py` use only the standard library so nothing needs installing remotely).
- `ccusage` available via `npx -y ccusage@latest` or `bunx ccusage@latest`.
- `zstd` in `PATH` (or `/opt/homebrew/bin/zstd`) to split compressed Codex `.jsonl.zst` rollouts.

## Quick start

Install locally (optional) with `uv tool install .` or `pipx install .`, or invoke `bin/token-cost` directly.

Bootstrap starter configs from your existing repositories:

```sh
bin/token-cost init --root ~/Projects
bin/token-cost doctor
bin/token-cost report --refresh --level product --min-cost 10
```

You can also copy `projects.example.toml` and `devices.example.toml` into `~/.config/token-cost/` (or `$XDG_CONFIG_HOME/token-cost/`) manually.

Subsequent runs reuse cached per-device JSON reports under `~/.cache/token-cost/reports/` (or `cache_dir` in `devices.toml` / `TOKEN_COST_CACHE`), printing cache ages in table mode:

```sh
bin/token-cost report --level repo --min-cost 25
bin/token-cost report --max-age 6h --level org
bin/token-cost report --since 2026-11-01 --until 2026-11-30 --level org
bin/token-cost report --device laptop --agent claude --level product
bin/token-cost report --format csv --level repo > report.csv
bin/token-cost report --format json --level repo > report.json
```

`./run.sh` remains as a thin wrapper for `bin/token-cost report`.

## Subcommands

- **`doctor [--offline] [--format table|json]`**: Check Python, `zstd`, `bunx`/`npx`, config files, SSH reachability, cache ages, and agent auto-delete retention settings (`cleanupPeriodDays`, Gemini CLI `sessionRetention`).
- **`init [--root ~/Projects] [--dry-run] [--force]`**: Scan org/repo directories and git `origin` remotes to generate starter `projects.toml` and `devices.toml`.
- **`group [--limit 25] [--dry-run]`**: Interactively triage the highest-cost `unmapped` paths into existing targets, new `org/product/repo` entries, `[umbrella]` roots, or `ignored`, showing a TOML preview before saving.
- **`report [...]`**: Aggregate deduplicated cost and tokens across all configured devices and reconcile every `(device, agent)` bucket back to `ccusage`.
- **`top [--limit 10] [--format table|json]`**: Show the most expensive sessions with their opening prompt or title (Claude Code, Codex, and Antigravity).
- **`hours [--refresh] [--max-age 6h] [--format table|json]`**: Run `collect_hours.py` across every configured local and SSH device and union 1-minute UTC epoch bins to report wall-clock active hours, concurrency, and USD/hour.
- **`tools [--device NAME] [--min-cost 25] [--max-sessions 400] [--format table|json]`**: Run `analyze_tools.py` on a local device for tool-call spend, duration, output bloat, and CI-polling share.

Coding agents can read [SKILL.md](SKILL.md) for the compact command contract and safety rules.

## How attribution works

Every session record runs through the same deterministic order:

1. **Cross-device deduplication:** Sessions are deduplicated across devices by `(agent, canonical_session_id)`. For Codex, the trailing UUID from `rollout-...-<uuid>` is used.
2. **Git remote precedence:** When a session has a discovered `origin` remote (from local repos or Codex `session_meta.payload.git.repository_url`), exact `owner/repo` matching wins over folder names. That separates shared repo names such as `website` or `homebrew-tap` across organizations.
3. **Path and worktree normalization:** Paths are case-folded for macOS, worktree wrappers under configured `worktree_roots` are stripped, and explicit aliases map renamed or archived folders onto their canonical `(org, product, repo)`.
4. **Subagent inheritance:** Child sessions without a specific repo path inherit their parent via Antigravity's `parent_conversation_id`, Codex's `thread_spawn_edges`, and OpenCode's `parent_id`. Nested Claude Code `subagents/*.jsonl` files are grouped under their parent session.
5. **Single-product multi-root workspaces:** Multi-root Antigravity workspaces that stay inside one product roll into that product with repo `multi-repo`.
6. **Per-turn umbrella splitting:** For Claude Code and Codex sessions started inside an `[umbrella]` directory, `collect_meta.py` walks the transcript with an active repo cursor updated from tool-call file paths and `cd`/`git -C` commands. Streaming Claude assistant lines sharing a `message.id` are merged so thinking and `tool_use` blocks share turn usage. Turns with no path signal stay visible in `<org>/unattributed` (or `unmapped` for cross-org umbrellas).
7. **Exact reconciliation:** Split bucket costs are normalized to each session's exact `ccusage` `totalCost`. Every report prints a per-`(device, agent)` reconciliation table and exits non-zero if any delta exceeds `$0.01`.

## Tool-call and CI-waste drill-down

`analyze_tools.py` measures direct spend, wall-clock execution time, call counts, and output size by tool category (`ci_polling`, `ci_log_reading`, `build_and_test`, `sleep_wait`, `git_and_pr`, `file_read_search`, `file_edit_write`, `subagent_and_skill`, `mcp_tools`, `images_and_screenshots`, `other_shell`, and `no_tool_turn`):

```sh
python3 analyze_tools.py \
  --ccusage ~/.cache/token-cost/reports/desktop-ccusage.json \
  --meta ~/.cache/token-cost/reports/desktop-meta.json \
  --manifest ~/.config/token-cost/projects.toml \
  --min-cost 25 \
  --max-sessions 400
```

Direct turn cost captures calls that invoke CI polling or log reads, while output megabytes highlight context bloat that raises cache-read cost on later turns.

## Active wall-clock hours

`collect_hours.py` extracts ISO-8601 UTC timestamps via byte regex (skipping `json.loads`) into 1-minute epoch bins across Claude Code (including subagents), Codex (`.jsonl` and `.jsonl.zst`), GitHub Copilot, Gemini CLI, and OpenCode. Pipe it over SSH to collect another machine without installing dependencies:

```sh
python3 collect_hours.py > desktop-hours.json
ssh laptop 'python3 -' < collect_hours.py > laptop-hours.json
```

Unioning the 1-minute bins across machines gives wall-clock active hours without double-counting parallel subagents, concurrent sessions, or overlapping work across devices.

## Data handling

Nothing leaves your machine unless you configure an SSH host in `devices.toml`, and SSH runs read-only commands (`python3 -`, `ccusage session --json --by-agent`) that return JSON reports rather than raw chat logs. `projects.toml`, `devices.toml`, CSVs, and JSON reports are ignored by `.gitignore`.

## Limitations

- `ccusage` reports `estimatedModels` and `unpricedModels` (priced at `$0`) directly in the reconciliation footer.
- LM Studio conversations are counted as `$0` local volume only and excluded from USD totals.
- `analyze_tools.py` currently scans Claude Code and Codex locally rather than over SSH.
- `collect_hours.py` does not decode Antigravity protobuf step timestamps.
