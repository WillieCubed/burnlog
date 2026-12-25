# burnlog

`burnlog` is a single-binary Rust profiler and local web UI that tracks token spend, active wall-clock hours, causal context bloat, tool-call waste, and git/PR outcome ROI across AI coding agents. It indexes local agent logs in one incremental parallel pass into SQLite WAL storage and runs offline with no Python, Node, or Bun runtime requirement.

## Supported agents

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
burnlog report --level org
burnlog hours
burnlog tools
burnlog bloat
burnlog roi --with-prs
burnlog audit
burnlog statusline
burnlog ui
```

Run `burnlog group` to assign unmapped folders interactively into `~/.config/burnlog/projects.toml`. Copy `projects.example.toml`, `devices.example.toml`, and `pricing.example.toml` into `~/.config/burnlog/` to customize attribution, sync peers, model overrides, and flat-fee subscription plans (`--plan <name>`).

`burnlog` falls back to `~/.config/token-cost/` when `~/.config/burnlog/` does not exist.

## Multi-device sync

`burnlog-bundle-v1` exports zstd-compressed NDJSON containing only counters, timestamps, resolved identifiers, model names, tool categories, byte sizes, and durations. Raw prompts, responses, tool arguments, stdout, and image bytes never leave the source device.

```bash
# SSH pull from another machine running burnlog
burnlog sync pull --peer laptop.local

# Shared folder (iCloud Drive, Syncthing, Dropbox, NFS)
burnlog sync push --dir ~/Sync/burnlog
burnlog sync pull --dir ~/Sync/burnlog

# S3 or Cloudflare R2 (reads BURNLOG_S3_* or AWS_* credentials)
burnlog sync push --s3 s3://your-bucket/burnlog
burnlog sync pull --s3 s3://your-bucket/burnlog --peer-id laptop
```

## Pricing

`burnlog-pricing` bundles normalized LiteLLM and `models.dev` pricing snapshots (USD per 1 million tokens), supports long-context tiers (>200k and >272k tokens) and 5-minute versus 1-hour cache-write rates, and honors user overrides in `~/.config/burnlog/pricing.toml`. Run `burnlog pricing update` to refresh the local cache atomically.

## Local web UI

Run `burnlog ui` to start an `axum` server bound strictly to `127.0.0.1:4319` with the embedded Preact SPA (`Overview`, `Projects`, `Sessions`, `Bloat & Tools`, and `ROI & Devices`). Pass `--no-open` for headless or port-forwarded sessions.

## Privacy and license

All indexing and analytics run locally. Sync bundles strip all prompt and transcript text before compression. Released under the [MIT License](LICENSE).
