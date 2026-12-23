# token-cost

Aggregate local AI coding-agent token usage and API-equivalent USD cost across multiple devices, grouped by organization, product, and repository.

`ccusage` parses local agent logs and prices tokens, but it drops project paths on non-Claude sources and collapses multi-repo umbrella sessions into one row. `token-cost` keeps `ccusage` as the token-and-cost source of truth, joins each session to its real workspace across Claude Code, Codex, Antigravity, Gemini CLI, GitHub Copilot, and OpenCode, splits umbrella sessions per turn using tool-call paths, deduplicates sessions across machines, and reconciles every dollar back to `ccusage`.

## Requirements

- Python 3.11 or newer on the reporting machine (zero third-party dependencies).
- Python 3.9 or newer on any remote SSH machine (`collect_meta.py` and `collect_hours.py` use only the standard library so nothing needs installing remotely).
- `ccusage` available via `npx -y ccusage@latest` or `bunx ccusage@latest`.
- `zstd` in `PATH` (or `/opt/homebrew/bin/zstd`) to split compressed Codex `.jsonl.zst` rollouts.

## Quick start

Copy the example configs into `~/.config/token-cost/` (or `$XDG_CONFIG_HOME/token-cost/`):

```sh
mkdir -p ~/.config/token-cost
cp projects.example.toml ~/.config/token-cost/projects.toml
cp devices.example.toml ~/.config/token-cost/devices.toml
```

Edit both files with your own organizations, repository paths, git remotes, umbrella directories, and SSH hosts. Run the pipeline:

```sh
./run.sh --refresh --level product --min-cost 10
```

Subsequent runs reuse cached per-device JSON reports under `~/.cache/token-cost/reports/` (or `cache_dir` in `devices.toml` / `TOKEN_COST_CACHE`):

```sh
./run.sh --level repo --min-cost 25
./run.sh --since 2026-11-01 --until 2026-11-30 --level org
./run.sh --device laptop --agent claude --level product
./run.sh --format csv --level repo > report.csv
./run.sh --format json --level repo > report.json
```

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
