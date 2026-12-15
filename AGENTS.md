# Development instructions for coding agents

These instructions apply to the entire repository.

## Readability

- Follow [CONTRIBUTING.md](CONTRIBUTING.md) and consult [ARCHITECTURE.md](ARCHITECTURE.md).
- Prefer human-readable, intent-revealing function, variable, struct, and enum names.
- Use Rust naming conventions. Distinguish fetching, parsing, validation, and mutation.
- Use descriptive predicates for booleans, and include units where useful.
- Retain familiar technical abbreviations (API, RPC, HTTP, URL, TLS).
- Avoid unnecessary verbosity and keep changes focused on the requested task.
- When renaming a symbol, update all call sites, tests, and relevant documentation.

## Safety and security

- Preserve dry-run as the default and require explicit opt-in for upgrades.
- Never intentionally interrupt active or paused playback.
- Defer protected updates if playback cannot be verified.
- Keep sequential upgrades, local locking, and post-upgrade verification intact.
- Stop on failed or uncertain upgrades rather than retrying blindly.
- Target the pinned TrueNAS v27.0.0 JSON-RPC WebSocket API; do not silently fall back.
- Do not add middleware CLI, SSH, or Docker socket dependencies.
- Keep certificate validation enabled and never log or commit credentials.
- Use placeholder credentials and synthetic data only in repository files and CI.
- Do not read, transmit, or modify private runtime configuration unless explicitly
  authorized and necessary; never include its contents in commits or diagnostics.
- Never perform live upgrades or connect to a real server during automated testing.

## Validation and changes

- Prefer focused changes and meaningful commit messages.
- Add or update relevant offline tests when changing behavior.
- Run `cargo fmt`, `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`,
  `cargo test --locked`, and `cargo build --release --locked` when available.
- Keep Linux and Windows compatibility in mind.
- Report the actual validation results and clearly state checks that were not run.
- Never claim live integration testing or successful CI without evidence.
- Update public documentation and the Unreleased changelog when behavior,
  configuration, compatibility, or security expectations change.
- Do not introduce unrelated refactors or dependencies without a clear reason.
