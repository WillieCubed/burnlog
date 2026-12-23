# Contributing

`token-cost` stays deliberately small and dependency-free so collectors run on stock macOS and Linux hosts with no package installation.

## Layout

- `src/token_cost/` holds the Python 3.11+ package (`cli.py`, `common.py`, `manifest.py`, `resolve.py`, `cache.py`, `report.py`, `tools.py`, `hours.py`, `top.py`, `setup.py`).
- `src/token_cost/remote/` holds standalone Python 3.9+ scripts (`collect_meta.py`, `collect_hours.py`) piped directly over SSH with zero remote imports.
- `tests/` mirrors module boundaries using stdlib `unittest`.

## Ground rules

- **Standard library only.** Keep `src/token_cost/remote/*.py` compatible with Python 3.9+, and keep the package compatible with Python 3.11+ (`tomllib`).
- **Read-only access to agent stores.** Never mutate, delete, or rewrite `~/.claude`, `~/.codex`, `~/.gemini`, `~/.copilot`, or `~/.local/share/opencode`.
- **No personal data in the repository.** Keep real org names, repo paths, hostnames, and reports in `~/.config/token-cost/` and `~/.cache/token-cost/`.
- **Exact reconciliation.** Every change to splitting, deduplication, or attribution must keep per-`(device, agent)` attributed cost equal to `ccusage` within `$0.01`.

## Checks

Run the same checks CI runs:

```sh
python3 -m compileall -q src tests
PYTHONPATH=src python3 -m unittest discover -s tests -v
shellcheck run.sh bin/token-cost
```
