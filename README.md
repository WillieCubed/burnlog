# burnlog

`burnlog` is a single-binary Rust profiler and local web UI that tracks token spend, active wall-clock hours, causal context bloat, tool-call waste, and git/PR outcome ROI across AI coding agents. It indexes local harness logs in one incremental parallel pass into SQLite WAL storage and runs offline with no Python, Node, or Bun runtime requirement.

## Supported harnesses

- Claude Code (`~/.claude/projects/**/*.jsonl(.zst)`, streaming merge and subagent folding)
- Codex (`~/.codex/state_5.sqlite`, `sessions/`, and `archived_sessions/`)
- Antigravity (`~/.gemini/antigravity/conversation_summaries.db` and `conversations/*.db`)
- Gemini CLI (`~/.gemini/tmp/*/chats/*.json(l)`, including `$set` patches)
- GitHub Copilot CLI (`~/.copilot/session-store.db` and `session-state/*/events.jsonl`)
- OpenCode (`~/.local/share/opencode/opencode.db`)
- LM Studio (`~/.lmstudio/conversations/*.conversation.json`, tracked as local `$0.00` usage)

## Build and install

Build the embedded web UI first, then compile the Rust binary:

```bash
cd web && npm ci && npm run build
cd .. && cargo build --release --locked -p burnlog-cli
```

Release archives for `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, and `x86_64-pc-windows-msvc` are published on GitHub Releases with SHA256 checksums. Once a stable release is tagged, Homebrew installation (`brew install WillieCubed/tap/burnlog`) is updated via [WillieCubed/homebrew-tap](https://github.com/WillieCubed/homebrew-tap) when `HOMEBREW_BUMP=true` and `HOMEBREW_TAP_TOKEN` are configured. The `npx`/`bunx` wrapper template lives in `packaging/npm/`.

## Quick start

```bash
burnlog init
burnlog refresh
burnlog daily
burnlog blocks
burnlog report --level org
burnlog top --limit 20
burnlog hours
burnlog tools
burnlog bloat
burnlog roi --with-prs
burnlog audit
burnlog statusline
burnlog doctor
burnlog ui
```

Run `burnlog group` to assign unmapped folders interactively into `~/.config/burnlog/projects.toml`. Copy `projects.example.toml`, `devices.example.toml`, and `pricing.example.toml` into `~/.config/burnlog/` to customize attribution, sync peers, model overrides, and flat-fee subscription plans (`--plan <name>` on rollup commands).

`burnlog` falls back to `~/.config/token-cost/` when `~/.config/burnlog/` does not exist.

## CLI commands

Query commands accept shared filters `--since YYYY-MM-DD`, `--until YYYY-MM-DD`, `--device <id>`, `--source <harness>`, `--model <substr>`, `--include-undated`, `--no-refresh`, and `--format table|json|csv`.

- `burnlog daily|weekly|monthly|session [--breakdown] [--plan <name>]` — token spend and session rollups. `--breakdown` splits every row by model, and `--plan` adds flat-fee plan utilization.
- `burnlog models` — spend, share, turns, and tokens for each model.
- `burnlog blocks` — 5-hour billing window rollups and burn-rate projections.
- `burnlog report --level org|product|repo [--manifest <path>]` — attributed spend report with reconciliation delta.
- `burnlog top [--limit 20] [--manifest <path>]` — top most expensive sessions with their titles and project attribution.
- `burnlog messages <session> [--limit 20]` — spend in one session split by the messages you sent. burnlog reads the text from the harness's log on this device each time and never stores it.
- `burnlog hours [--gap-minutes 15]` — active wall-clock hours, session-hours, concurrency, and spend per hour.
- `burnlog tools` — direct spend, error rate, duration, payload sizes, and CI waste by tool category.
- `burnlog bloat [--limit 15]` — compaction-aware causal context-bloat attribution.
- `burnlog roi [--with-prs] [--manifest <path>]` — outcome-normalized spend joined with local git commits, optional merged PRs, and active hours.
- `burnlog audit [--no-refresh] [--format table|json|csv]` — detect CI polling loops, oversized images, unpriced models, and retention risks.
- `burnlog statusline [--format table|json|csv]` — fast summary read straight from SQLite (returns valid JSON with `"error": "no index"` when no index exists yet).
- `burnlog refresh` — force an incremental index refresh and print timing stats.
- `burnlog export [--since-cursor <ms>] [--format bundle] [--out <path>]` — export a zero-prompt `burnlog-bundle-v1` zstd archive to stdout or a file.
- `burnlog sync push [--dir <path> | --s3 <uri>] [--since-cursor <ms>]` — push a bundle to a shared folder or S3/R2 bucket.
- `burnlog sync pull [--peer <host> [--remote-bin <bin>] | --dir <path> | --s3 <uri> --peer-id <id>] [--since-cursor <ms>]` — pull peer bundles over SSH, a shared folder, or S3/R2.
- `burnlog sync import-legacy --device <id> --ccusage <path> --meta <path>` — import legacy Python v0.3.0 cache files.
- `burnlog sync peers` — show recorded sync peer checkpoints.
- `burnlog init [--force]` — write starter `projects.toml` and `devices.toml` in the config directory.
- `burnlog group [--manifest <path>] [--no-refresh]` — interactively map unmapped folders into `projects.toml`.
- `burnlog doctor` — inspect harness log folders, unpriced turn counts, Claude retention settings, sync peers, and SQLite integrity.
- `burnlog pricing update` — refresh the local LiteLLM and `models.dev` pricing cache atomically.
- `burnlog pricing list [--filter <substr>] [--limit 40]` — list known model prices.
- `burnlog pricing show <model>` — print pricing JSON for a single model identifier.
- `burnlog ui [--port 4319] [--no-open]` — launch the embedded local web UI bound strictly to `127.0.0.1`.

## Multi-device sync

`burnlog-bundle-v1` exports zstd-compressed NDJSON containing only counters, timestamps, resolved identifiers, model names, tool categories, byte sizes, and durations. Raw prompts, responses, tool arguments, stdout, and image bytes never leave the source device.

```bash
# SSH pull from another machine running burnlog
burnlog sync pull --peer host.local

# Shared folder (iCloud Drive, Syncthing, Dropbox, NFS)
burnlog sync push --dir ~/Sync/burnlog
burnlog sync pull --dir ~/Sync/burnlog

# S3 or Cloudflare R2 (reads BURNLOG_S3_* or AWS_* credentials)
burnlog sync push --s3 s3://your-bucket/burnlog
burnlog sync pull --s3 s3://your-bucket/burnlog --peer-id peer-a
```

## Pricing

`burnlog-pricing` bundles normalized LiteLLM and `models.dev` pricing snapshots (USD per 1 million tokens), supports long-context tiers (>200k and >272k tokens) and 5-minute versus 1-hour cache-write rates, and honors user overrides in `~/.config/burnlog/pricing.toml`. Run `burnlog pricing update` to refresh the local cache atomically, or `burnlog pricing list` / `burnlog pricing show <model>` to inspect active rates.

## Local web UI

Run `burnlog ui` to start an `axum` server bound strictly to `127.0.0.1:4319` with the embedded Preact SPA (`Overview`, `Projects`, `Sessions`, `Context & Tools`, and `Outcomes & Devices`). Pass `--no-open` for headless or port-forwarded sessions.

- **Immersive Spend Map**: Expand the Spend Map from `Overview` or `Projects` into a full-screen treemap with breadcrumb drill-down, a date-range switcher, hover token/cost readouts, and `Esc` to exit.
- **Multi-lens ROI**: Switch `ROI & Devices` between `Commits`, `Merged PRs`, and `Active hours` to compare projects against median-relative efficiency across coding and non-coding work.

## Environment variables

| Variable | Purpose |
| --- | --- |
| `BURNLOG_DEVICE_ID` | Override device identifier (defaults to `HOSTNAME` short name or `hostname -s`). |
| `BURNLOG_CONFIG_DIR` | Override config directory (defaults to `$XDG_CONFIG_HOME/burnlog` or `~/.config/burnlog`, with legacy fallback to `~/.config/token-cost`). |
| `BURNLOG_CACHE_DIR` | Override cache directory (defaults to `$XDG_CACHE_HOME/burnlog` or `~/.cache/burnlog`). |
| `BURNLOG_INDEX_PATH` | Override SQLite index file path (defaults to `<cache_dir>/index.db`). |
| `BURNLOG_ADAPTER` | Restrict indexing to a single named adapter (for debugging or profiling). |
| `BURNLOG_PROFILE` | When set, enable per-adapter indexing timing output. |
| `BURNLOG_S3_ENDPOINT` | S3/R2 endpoint URL (falls back to `AWS_ENDPOINT_URL`, default `https://s3.amazonaws.com`). |
| `BURNLOG_S3_REGION` | S3/R2 signing region (falls back to `AWS_REGION`, default `auto`). |
| `BURNLOG_S3_ACCESS_KEY_ID` | S3/R2 access key ID (falls back to `AWS_ACCESS_KEY_ID`). |
| `BURNLOG_S3_SECRET_ACCESS_KEY` | S3/R2 secret access key (falls back to `AWS_SECRET_ACCESS_KEY`). |
| `CLAUDE_CONFIG_DIR` | Override `~/.claude` (adapter scans `<dir>/projects`). |
| `CODEX_HOME` | Override `~/.codex`. |
| `GEMINI_DATA_DIR` | Override `~/.gemini/tmp`. |
| `COPILOT_HOME` | Override `~/.copilot`. |
| `OPENCODE_DATA_DIR` | Override `~/.local/share/opencode`. |

## Privacy and license

All indexing and analytics run locally. Sync bundles strip all prompt and transcript text before compression. Released under the [MIT License](LICENSE).
