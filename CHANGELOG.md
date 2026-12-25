# Changelog

## Unreleased (1.0.0-alpha.1)

Rebuilt `burnlog` from a Python wrapper into a single-binary Rust profiler and embedded local web UI.

- Replaced multi-pass transcript scanning with a single parallel incremental indexer (`rayon` + `zstd` + bundled SQLite WAL) across Claude Code, Codex, Antigravity, Gemini CLI, GitHub Copilot CLI, OpenCode, and LM Studio.
- Added `burnlog-pricing` with bundled LiteLLM and `models.dev` snapshots (2,401 public models), >200k/>272k context tiers, 5m/1h cache-write rates, `burnlog pricing update`, local `pricing.toml` overrides, and `--plan` flat-fee utilization reporting.
- Fixed Antigravity protobuf `cache_read_tokens` (`field 5`) decoding, Codex `token_count`/`token_usage_record` double-counting, Copilot dot-to-hyphen model aliases, OpenCode JSON model extraction, and cross-session Claude `request_key` deduplication.
- Added `burnlog-attribution` with longest-prefix `projects.toml` matching, git remote discovery, worktree stripping, per-turn umbrella splitting, pre-dedup `--device` filtering, and legacy `token-cost` config directory fallback.
- Added `burnlog-sync` implementing zero-prompt `burnlog-bundle-v1` (zstd NDJSON) export and sync over SSH, shared folders, and S3/R2 SigV4, plus legacy `v0.3.0` cache import.
- Added single-pass SQLite commands: `daily`, `weekly`, `monthly`, `session`, `blocks`, `statusline`, `report`, `top`, `hours`, `tools`, compaction-aware causal `bloat` (exact cost conservation), git/PR `roi`, `audit`, `init`, `group`, `doctor`, and `pricing`.
- Added embedded local web UI (`burnlog ui`) built with Preact, TypeScript, and Vite served by `axum` strictly on `127.0.0.1` (`Overview`, `Projects`, `Sessions` waterfall drawer, `Bloat & Tools`, and `ROI & Devices`).
- Removed the legacy Python package and tests (preserved under tag `v0.3.0`).
- Added cross-OS GitHub Actions release builds (`aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`), gated `WillieCubed/homebrew-tap` dispatch, and npm binary-downloader shim.

## 0.3.0 - 2026-12-22

Final Python release. Renamed the project, package, CLI entrypoint, and default config/cache paths from `token-cost` to `burnlog`, hardened atomic caching, added `splits_by_model` attribution, and scoped cache refreshes to `--device` when passed.

## 0.2.0 - 2026-12-22

Refactored Python scripts into `src/burnlog/`, added `init`, `group`, `doctor`, `top`, `hours`, `tools`, and `SKILL.md`.

## 0.1.0 - 2026-12-22

Initial public release.
