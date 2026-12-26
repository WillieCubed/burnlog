# Contributing

Thank you for contributing to `burnlog`.

## Prerequisites

- Rust stable (`edition = "2024"`) with `rustfmt` and `clippy`
- Node.js 22+ and `npm` (for building the embedded web UI under `web/`)

## Checks before opening a pull request

```bash
cd web && npm ci && npm run typecheck && npm test && npm run build
cd ..
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Public repository hygiene

Fixtures, tests, snapshots, commit messages, and documentation must contain only generic placeholders (such as `model-a`, `model-b`, `org-a`, `repo-a`, and `/workspace/org-a/repo-a`). Never commit local usernames, hostnames, private org/repo names, transcripts, or real spend totals.

## Commit conventions

Use Conventional Commits with scopes declared in `commit-scopes.conf`. Use `dx` for CI, documentation, test, and repository tooling changes (do not use `ci` as a scope).
