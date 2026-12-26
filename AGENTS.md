# AGENTS.md

Instructions for automated coding agents working in `burnlog`.

## Workspace layout

- `crates/burnlog-core` — shared config, path normalization, discovery roots, domain models, and SQLite WAL store.
- `crates/burnlog-pricing` — bundled LiteLLM / `models.dev` pricing snapshots, cache-write tiers, overrides, and plan utilization.
- `crates/burnlog-adapters` — parallel incremental log adapters for Claude Code, Codex, Antigravity, Gemini CLI, GitHub Copilot CLI, OpenCode, and LM Studio.
- `crates/burnlog-attribution` — `projects.toml` manifest matching, git remote discovery, and cross-device session deduplication.
- `crates/burnlog-analytics` — rollups, 5-hour billing blocks, active hours, tool profiling, causal context bloat, ROI, and waste audit.
- `crates/burnlog-sync` — `burnlog-bundle-v1` zstd export and SSH, folder, S3/R2, and legacy v0.3 sync transports.
- `crates/burnlog-ui` — `axum` local HTTP server bound to `127.0.0.1` embedding `crates/burnlog-ui/dist/` via `rust-embed`.
- `crates/burnlog-cli` — `burnlog` binary and CLI subcommands.
- `web/` — Preact + TypeScript SPA built into `crates/burnlog-ui/dist/`.
- `packaging/` — npm/bunx wrapper template and distribution assets.

## Build and verification

Build the embedded web UI before compiling or testing Rust crates, because `burnlog-ui` embeds `crates/burnlog-ui/dist/` at compile time:

```bash
cd web && npm ci && npm run typecheck && npm test && npm run build
cd ..
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

For targeted CLI iteration after `crates/burnlog-ui/dist/` exists:

```bash
cargo clippy -p burnlog-cli --all-targets -- -D warnings
cargo test -p burnlog-cli
```

## Commits and staging

- Use Conventional Commits with scopes declared in `commit-scopes.conf` (`manifest`, `collector`, `pricing`, `analytics`, `report`, `tools`, `hours`, `sync`, `ui`, `dx`). Omit the scope when a change spans the whole repository.
- Never use `ci` or `perf` as a commit type or scope; use `dx` for docs, tests, CI, and repo tooling.
- Stage and commit atomically in a single command chain:

```bash
git restore --staged . && git add <paths...> && git commit -F <message-file>
```

## Public repository hygiene

Fixtures, snapshots, tests, documentation, commit messages, and pull requests must contain only generic placeholders (such as `model-a`, `org-a`, `repo-a`, and `/workspace/org-a/repo-a`). Never commit local usernames, hostnames, private org or repo names, raw transcripts, or real spend totals.
