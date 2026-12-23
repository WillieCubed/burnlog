---
name: token-cost
description: >-
  Inspect multi-device AI coding-agent token usage, API-equivalent USD cost,
  most expensive sessions, active wall-clock hours, and CI/log tool waste via
  the `token-cost` CLI.
---

# token-cost

Use the unified CLI (`bin/token-cost` or `token-cost` if installed via `uv tool install .` / `pipx install .`). Prefer `--format json` when reading results programmatically.

## Commands

- **Check setup, SSH hosts, cache age, and auto-delete settings:**
  `token-cost doctor --format json`
- **Bootstrap configs on a new machine:**
  `token-cost init --root ~/Projects` (add `--dry-run` to preview without writing `~/.config/token-cost/`).
- **Org / product / repo spend (reconciled against `ccusage`):**
  `token-cost report --level product --format json`
  Add `--refresh` to re-collect, or `--max-age 6h` to refresh only stale caches. Filter with `--since`, `--until`, `--device`, `--agent`, and `--min-cost`.
- **Interactively assign top unmapped paths (human terminal):**
  `token-cost group` (add `--dry-run` to preview TOML additions).
- **Most expensive sessions and what they were about:**
  `token-cost top --limit 10 --format json`
- **Unioned wall-clock active hours, concurrency, and USD/hour across all devices:**
  `token-cost hours --format json`
- **Tool-call spend, execution time, output bloat, and CI-polling share (local device):**
  `token-cost tools --min-cost 25 --max-sessions 400 --format json`

## Rules

- Never modify or delete files inside `~/.claude`, `~/.codex`, `~/.gemini`, `~/.copilot`, or `~/.local/share/opencode`.
- Always report `reconciliation` deltas, `unmapped` totals, `estimated_models`, and `unpriced_models` from `report --format json`.
- Keep personal `projects.toml`, `devices.toml`, and cached reports outside the repository under `~/.config/token-cost/` and `~/.cache/token-cost/`.
