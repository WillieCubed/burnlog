# Changelog

## Unreleased

## 1.3.0 - 2026-12-26

- Grouped web searches and page fetches under Web research and MCP calls by connector name, including on existing indexes.
- Stopped counting generic log reads and container logs as CI waste; CI lines now appear only when CI calls exist.
- Added `project` and `folder` level names alongside `product` and `repo`, and removed the fixed work-mode breakdown from Projects.
- Added cost per active hour and cost per message to `burnlog roi` and Outcomes for every project, hiding commit and PR views when no git repos match.
- Added `burnlog outcome list` and `burnlog outcome remove` to manage recorded non-git deliverables.
- Added schema v3 storing extracted shell program names (never arguments) and keeping them out of sync bundles by default.
- Added `~/.config/burnlog/rules.toml` for `[collect]` skips, `[time]` (`idle_minutes`, `timezone`), `[[label]]` rules, and `[[category]]` rules checked before built-in defaults.
- Added `burnlog rules`, `burnlog label`, `burnlog report --by label`, and `burnlog tools --other`.
- Updated the web UI with `[collect]` skip notices on Overview, a `Labels` view alongside `Spend map` on Projects, `custom` category badges and rule names on Context & Tools, an `Unnamed shell programs` table, and label pills and program names in Session details.
- Fit the `Cost by tool` table on narrow phone screens by moving `Payload` into each expanded category row.
- Added `scripts/setup-homebrew-bump.sh` to interactively configure automatic Homebrew formula updates on future stable tags.

## 1.2.1 - 2026-12-26

- You can bookmark, reload, and share a link to any page.
- The browser tab shows which page you are on.
- You can use the activity grid and tables with a keyboard or a screen reader.
- Fixed Sessions freezing on a phone.
- Pages load faster, especially for long sessions.
- Context no longer makes you wait for the log check before showing numbers.
- You can read the selected session in dark mode.
- burnlog stops animations if your device asks for less motion.

## 1.2.0 - 2026-12-26

- `burnlog models` shows spend, share, turns, and tokens for each model. `--breakdown` splits every row of `burnlog daily`, `weekly`, `monthly`, and `session` by model.
- The model table on the Overview page moved up to follow the daily chart, shows tokens, and can list every model.
- The spend map is taller, turns labels sideways in narrow boxes, and combines the smallest boxes into one that opens when you click it. It now draws at the screen's own size, so its labels are readable on a phone.
- Fixed Projects, Context & Tools, and Outcomes & Devices running off the right edge of a phone screen.
- Controls no longer wrap onto a second line on phones and tablets. The page tabs move into a menu, filters scroll sideways, and Refresh index becomes an icon on a phone.
- Pages use a narrower margin on phones, which leaves more room for cards and charts.
- Corners in the page menu, the spend map, and table search fields now fit the shapes around them.
- The Daily spend chart fills its card instead of leaving empty space above and below it.
- The Outcomes, activity, and session context charts draw at the screen's own size, so their labels are readable on a phone.
- Fixed the info buttons, which closed as soon as you tapped them on a phone.
- Expensive projects on the Outcomes chart are diamonds, and a legend above the chart says what each shape means.
- Info text says what each number means instead of how burnlog calculates it.
- Removed long explanations from the pages. The ones worth keeping are shorter and sit behind the info button next to each title.
- Claude Code, Codex, and the other tools burnlog reads are now called harnesses in the web app, `--help`, and the README.
- Tables show spend right after the name, so it is visible on a phone without scrolling.
- Renamed Bloat & Tools to Context & Tools, and "Tool bloat" to "Tool output". The amounts are the cost of resending tool output on later turns, which includes output the agent needed.
- `burnlog ui` stops working on a page as soon as you leave it, and two tabs that ask for the same data share the work. Before, abandoned pages kept running and could use many gigabytes of memory.
- Fixed Outcomes & Devices and Bloat & Tools taking minutes to load when sessions are long. `burnlog tools` and `burnlog bloat` are faster for the same reason.
- Fixed commit counts on Outcomes & Devices and in `burnlog roi` that changed from one run to the next for repositories with several worktrees. They now come from the repository's main checkout.

## 1.1.1 - 2026-12-26

- Fixed `burnlog top` and the session list still showing old spend for forked Codex sessions that hold only history copied from their parent.
- Fixed Codex sessions that continue in a second log. Reading either log again dropped the spend recorded in the other.
- The first refresh after updating reads every Codex log again, so it takes longer than usual.

## 1.1.0 - 2026-12-26

- Sessions show the title that Claude Code, Codex, or Antigravity saved for them, and the session filter matches it.
- The session page lists your messages with what each one cost. `burnlog messages <session>` prints the same list. The text is read from the agent's log each time and is never stored.
- Stopping a refresh partway no longer leaves session totals out of date.
- The session page fits a phone screen.

## 1.0.1 - 2026-12-26

- Fixed Codex totals that lost usage from forked sessions, counted history copied into a fork again, and could change between refreshes of the same logs.
- Fixed Codex and Claude totals that charged for reasoning tokens twice.
- The first refresh after updating corrects an existing index and reads every Codex log again, so it takes longer than usual.
- `burnlog ui` keeps computed responses in memory, so returning to a tab or filter shows its data at once until the index, `projects.toml`, or a refresh changes it.

## 1.0.0 - 2026-12-25

Rebuilt `burnlog` from a Python wrapper into a single-binary Rust profiler and embedded local web UI.

- Replaced multi-pass transcript scanning with a single parallel incremental indexer (`rayon` + `zstd` + bundled SQLite WAL) across Claude Code, Codex, Antigravity, Gemini CLI, GitHub Copilot CLI, OpenCode, and LM Studio, with automatic additive schema v2 migration on startup.
- Added `burnlog-pricing` with bundled LiteLLM and `models.dev` snapshots (2,401 public models), >200k/>272k context tiers, 5m/1h cache-write rates, `burnlog pricing update --reprice`, local `pricing.toml` overrides, and `--plan` flat-fee utilization reporting.
- Fixed Antigravity protobuf `cache_read_tokens` (`field 5`) decoding, Codex `token_count`/`token_usage_record` double-counting, Copilot dot-to-hyphen model aliases, OpenCode JSON model extraction, and cross-session Claude `request_key` deduplication.
- Added `burnlog-attribution` with longest-prefix `projects.toml` matching, git remote discovery, worktree stripping, per-turn umbrella splitting, non-coding project attribution rules, pre-dedup `--device` filtering, and legacy `token-cost` config directory fallback.
- Added `burnlog-sync` implementing zero-prompt `burnlog-bundle-v1` (zstd NDJSON) export and sync over SSH, shared folders, and S3/R2 SigV4, plus legacy `v0.3.0` cache import and zero-PII `burnlog import` support for ChatGPT, Claude web, and Ollama exports.
- Added single-pass SQLite commands: `daily`, `weekly`, `monthly`, `session`, `blocks`, `statusline`, `report`, `top`, `hours`, `tools`, compaction-aware causal `bloat` (exact cost conservation), git/PR `roi`, `outcome add`, `audit`, `init`, `group`, `doctor`, and `pricing`.
- Added embedded local web UI (`burnlog ui`) built with Preact, TypeScript, and Vite served by `axum` strictly on `127.0.0.1` with automatic light/dark mode across `Overview` (model breakdown, local-offload share, cache hit rate/savings, subagent share, and 7×24 UTC activity heatmap), `Projects` (nested spend map, full-screen `#/spend-map`, and work-mode classification), `Sessions` (server-side pagination, spend distribution strip, and docked/full-page detail), `Bloat & Tools` (>200K context, post-compaction, and error-loop/wait strip), and `Outcomes & Devices` (`Commits`, `Merged PRs`, `Active hours`, and `Deliverables` lenses plus `Per-device spend`).
- Removed the legacy Python package and tests (preserved under tag `v0.3.0`).
- Added cross-OS GitHub Actions release builds (`aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`), gated `WillieCubed/homebrew-tap` dispatch, and npm binary-downloader shim.

## 0.3.0 - 2026-12-22

Final Python release. Renamed the project, package, CLI entrypoint, and default config/cache paths from `token-cost` to `burnlog`, hardened atomic caching, added `splits_by_model` attribution, and scoped cache refreshes to `--device` when passed.

## 0.2.0 - 2026-12-22

Refactored Python scripts into `src/burnlog/`, added `init`, `group`, `doctor`, `top`, `hours`, `tools`, and `SKILL.md`.

## 0.1.0 - 2026-12-22

Initial public release.
