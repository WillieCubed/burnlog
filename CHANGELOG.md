# Changelog

## 0.2.0 - 2026-12-22

- Added unified `token-cost` CLI (`cli.py` and `bin/token-cost`) with `pyproject.toml` packaging for zero-dependency installation via `uv tool install .` or `pipx install .`.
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
