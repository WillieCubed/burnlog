# Changelog

## Unreleased

- Scoped cache refreshes on `report`, `top`, and `hours` to `--device` when passed so an unreachable host no longer blocks single-device queries.
- Made cache refreshes atomic (temp file, JSON/schema validation, `os.replace()`), added strict `ccusage` schema validation, added `config_hash` / `schema_version` invalidation so `projects.toml` edits refresh `meta.json` only, and parallelized collection across devices and collectors.
- Replaced POSIX `base64 -d` subshell config transport with URL-safe `--config-b64`, normalized collector and manifest paths to portable `~/...` strings across hosts, removed hardcoded repo basenames in favor of `ambiguous_repo_names`, honored `CODEX_HOME` in `resolve_actual_rollout()`, and replaced `hostname -s` calls with `socket.gethostname().split(".")[0]`.
- Merged nested Claude subagent splits directly into their parent session inside `collect_claude()` and stopped emitting dead `{parent_sid}::sub::{sid}` metadata entries.
- Keyed umbrella and tool-call splits by model (`splits_by_model`) and allocated each model's exact `ccusage` `modelBreakdowns` cost strictly across that model's turns, keeping legacy `splits`-only caches readable.
- Added Python 3.14 stdlib `compression.zstd` in-process decompression with `zstd -dc` fallback in `common.py`, `collect_meta.py`, and `collect_hours.py`, and updated `doctor` to recognize it.
- Fixed `collect_hours.py` year regex (`20\d\d`), 64-byte carry-over across 4 MB chunks, agent environment variable overrides, `open_sqlite_ro()`, and OpenCode `session` fallback.
- Fixed `--since`/`--until` filtering to exclude undated sessions by default (adding `--include-undated`), filtered `--device` before cross-device deduplication, added `alt_metas` fallback on `missing-meta`, and made exact cost ties deterministic by device name.
- Fixed `burnlog tools --device <remote>` to reject non-local devices, made `burnlog hours --refresh` refresh `ccusage` alongside hours, added Codex `token_usage_record` compaction handling in `tools.py`, and removed the stray untracked repo-root directory.

## 0.3.0 - 2026-12-22

- Renamed the project, repository, Python package (`src/burnlog/`), CLI entrypoint (`bin/burnlog`), and default config/cache paths from `token-cost` to `burnlog`.
- Kept automatic fallback read support for `~/.config/token-cost/` and `TOKEN_COST_CACHE` so existing local configs keep working.

## 0.2.0 - 2026-12-22

- Refactored monolithic root scripts into a `src/burnlog/` package (`common`, `manifest`, `resolve`, `cache`, `report`, `tools`, `hours`, `top`, `setup`, `cli`) with standalone Python 3.9+ SSH collectors under `src/burnlog/remote/`.
- Split `tests/` into module-aligned test files (`test_manifest.py`, `test_resolve.py`, `test_collectors.py`, `test_tools.py`, `test_cli.py`).
- Fixed CI to run automatically on `ubuntu-latest` (Python 3.11 and 3.13) plus `shellcheck`, moving `macos-latest` to manual `workflow_dispatch` to avoid 15-minute hosted-runner queue cancellations.
- Added unified `burnlog` CLI (`bin/burnlog`) with `pyproject.toml` packaging for zero-dependency installation via `uv tool install .` or `pipx install .`.
- Added `init` to auto-generate starter `projects.toml` and `devices.toml` from local repositories and git remotes.
- Added `group` to interactively assign top `unmapped` paths by USD cost descending, with `--dry-run` preview.
- Added `doctor` to check runtimes, configs, SSH connectivity, cache freshness, and Claude/Gemini auto-delete retention settings.
- Added `top` to list the most expensive sessions with their opening prompt or title.
- Added `hours` to orchestrate `collect_hours.py` across local and SSH devices and report unioned wall-clock active hours and USD/hour.
- Added `tools` and `--format json` output on `analyze_tools.py`.
- Added `--max-age` cache staleness checks and cache-age headers on `report`.
- Added `SKILL.md` for agent-friendly discovery.

## 0.1.0 - 2026-12-22

Initial public release:

- Added `token_cost.py` to join `ccusage session --json --by-agent` reports with a user-defined `projects.toml` manifest (`org -> product -> repo`), deduplicate sessions across devices, inherit subagent parents, roll up single-product Antigravity workspaces, and reconcile attributed cost against `ccusage`.
- Added `collect_meta.py` (Python 3.9+, zero dependencies, SSH-pipeable) to collect workspace metadata across Claude Code (including nested subagents), Codex (`.jsonl` and `.jsonl.zst` plus `session_meta.git.repository_url`), Antigravity, Gemini CLI, GitHub Copilot, OpenCode, and LM Studio counts, with per-turn cursor splitting for umbrella Claude and Codex sessions.
- Added `analyze_tools.py` to break down Claude Code and Codex spend, active wall-clock duration, and output size by tool category (including CI polling, CI/build log reading, builds/tests, sleeps, and image payloads).
- Added `collect_hours.py` to extract 1-minute UTC epoch activity bins across local and SSH hosts using byte-level regex scanning.
- Added `run.sh`, `projects.example.toml`, `devices.example.toml`, unit tests, and GitHub Actions CI.
