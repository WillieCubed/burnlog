# Contributing

`token-cost` stays deliberately small and dependency-free so collectors run on stock macOS and Linux hosts with no package installation.

## Ground rules

- **Standard library only.** Keep `collect_meta.py` and `collect_hours.py` compatible with Python 3.9+, and keep `token_cost.py` and `analyze_tools.py` compatible with Python 3.11+ (`tomllib`).
- **Read-only access to agent stores.** Never mutate, delete, or rewrite `~/.claude`, `~/.codex`, `~/.gemini`, `~/.copilot`, or `~/.local/share/opencode`.
- **No personal data in the repository.** Keep real org names, repo paths, hostnames, and reports in `~/.config/token-cost/` and `~/.cache/token-cost/`.
- **Exact reconciliation.** Every change to splitting, deduplication, or attribution must keep per-`(device, agent)` attributed cost equal to `ccusage` within `$0.01`.

## Checks

Run the same checks CI runs:

```sh
python3 -m py_compile collect_meta.py collect_hours.py token_cost.py analyze_tools.py
python3 -m unittest discover -s tests -v
shellcheck run.sh
```

Tests run against temporary directories and synthetic manifests.
