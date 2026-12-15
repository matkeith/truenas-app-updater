# Contributing to TrueNAS App Updater

Thank you for your interest in contributing! This project aims to provide a reliable, secure, and playback-aware application updater for TrueNAS.

## 1. Development philosophy

- Prioritize readability over brevity.
- Favor maintainability over unnecessary complexity.
- Prefer native Rust implementations over external command-line dependencies.
- Fail safely when unexpected conditions occur.
- Protect running services and active media sessions.
- Maintain cross-platform compatibility wherever practical.

## 2. Coding standards

### Naming conventions

Use descriptive, human-readable names that clearly communicate intent.

| Type | Convention | Example |
| --- | --- | --- |
| Functions | `snake_case` | `fetch_installed_apps` |
| Variables | `snake_case` | `active_session_count` |
| Structs | `PascalCase` | `TrueNasApiClient` |
| Enums | `PascalCase` | `MediaServerType` |
| Constants | `SCREAMING_SNAKE_CASE` | `API_VERSION` |
| Boolean variables | Descriptive predicates | `is_application_running` |

Avoid ambiguous names and unnecessary abbreviations. Common technical abbreviations such as API, HTTP, RPC, URL, and TLS are acceptable. Use appropriate units in names, such as `timeout_seconds`. Avoid excessive verbosity when context already makes the meaning clear.

### Function design

- Give each function a clear responsibility and name it according to its behavior.
- Distinguish fetching, parsing, validating, and modifying data.
- Use prefixes such as `is_`, `has_`, or `can_` for predicates where appropriate.
- Use Rust's native async/await syntax for asynchronous operations.

### Comments and documentation

- Explain why a decision was made rather than restating what the code does.
- Document public interfaces using Rust documentation comments.
- Document assumptions, limitations, and important safety considerations.
- Keep documentation current when behavior changes.

### Error handling

- Use `Result` for recoverable errors and provide meaningful context.
- Avoid `unwrap()` and `expect()` in production code.
- Never silently ignore errors that could compromise application safety.
- Never expose sensitive information in errors or logs.

## 3. TrueNAS API compatibility

The project explicitly targets the TrueNAS v27.0.0 JSON-RPC WebSocket API.

- Use documented API methods and response schemas.
- Do not rely on the TrueNAS middleware CLI or undocumented dependencies.
- Validate compatibility before supporting newer API versions.
- Never silently fall back to an untested API version.

## 4. Security requirements

- Never commit API keys, tokens, passwords, or private configuration.
- Store sensitive information outside version control.
- Require encrypted WebSocket connections to TrueNAS and validate TLS certificates.
- Prefer least-privilege API permissions.
- Never log authentication credentials or introduce insecure authentication fallbacks.
- Use placeholders in examples and simulated credentials in tests.

See [SECURITY.md](SECURITY.md) for vulnerability reporting.

## 5. Application safety

Application availability takes priority over automatic upgrades.

- Never intentionally interrupt active Plex or Jellyfin playback.
- Treat paused playback sessions as active.
- Defer protected upgrades when playback status cannot be verified.
- Prevent overlapping local updater executions.
- Perform upgrades sequentially.
- Verify application state following an upgrade.
- Stop when an upgrade fails or its outcome cannot be confirmed.
- Preserve dry-run mode as the default behavior.

Changes affecting application safety must include appropriate tests.

## 6. Testing requirements

New functionality and bug fixes should include automated tests where practical.
Cover successful operations, expected failures, invalid API responses, authentication
failures, network failures and timeouts, upgrade eligibility, and playback protection
as relevant to the change.

Unit tests must not require access to real TrueNAS, Plex, or Jellyfin servers.
Live integration tests must be explicitly initiated and begin with read-only operations.
Never run live upgrades as part of public CI.

## 7. Formatting and validation

Before submitting changes, run:

```sh
cargo fmt
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

All GitHub Actions checks must pass before merging. Formatting and Clippy are
mandatory CI checks: a formatting violation or any Clippy warning fails the
workflow. Resolve both before submitting or merging changes.

Linux CI also requires the release executable to pass an offline Debian 13
compatibility smoke test in `debian:13-slim`, with networking disabled and the
executable mounted read-only. A failure blocks binary publication. This check
verifies runtime startup and library compatibility, not live TrueNAS API behavior.

## 8. Dependencies

Commit Cargo.lock with Cargo.toml. Use locked dependency resolution for builds
and CI; update the lockfile deliberately with Cargo when changing dependencies.

- Prefer actively maintained libraries.
- Evaluate security and licensing implications.
- Avoid unnecessary dependencies and preserve cross-platform compatibility.
- Explain why new dependencies are needed.

## 9. Commit messages

Use concise, descriptive messages that explain the purpose of the change.
Keep unrelated changes separate where practical.

Examples:

- Add Plex playback session validation
- Improve TrueNAS authentication error handling
- Refactor application upgrade eligibility checks
- Fix Jellyfin playback detection during paused sessions

## 10. Pull requests

Include a description and rationale, relevant testing, compatibility or security
implications, and documentation updates when needed. Avoid combining unrelated
features and refactoring in a single pull request.

## 11. Reporting bugs

Include the TrueNAS and updater versions, operating system, reproduction steps,
expected and actual behavior, and relevant sanitized error messages.
Remove credentials and private information before submitting an issue.

Report suspected security vulnerabilities privately as described in
[SECURITY.md](SECURITY.md).

## 12. License

By contributing to this project, you agree that your contributions will be
distributed under the project's MIT license.
