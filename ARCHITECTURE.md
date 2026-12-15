# Architecture

## Overview

TrueNAS App Updater is a standalone Rust CLI for TrueNAS-managed applications.
It runs locally or on a separate computer. It uses a native asynchronous
WebSocket connection to TrueNAS and HTTP(S) requests to Plex and Jellyfin.
No middleware CLI, SSH, Python runtime, or Docker socket is required.

```mermaid
flowchart TD
    CLI[CLI and private TOML configuration] --> Updater[Upgrade orchestration]
    Updater --> Lock[Local execution lock]
    Updater --> NAS[TrueNAS API client]
    Updater --> Media[Playback checks]
    NAS -->|WSS JSON-RPC v27.0.0| TrueNAS[TrueNAS server]
    Media -->|HTTP or HTTPS| Plex[Plex sessions API]
    Media -->|HTTP or HTTPS| Jellyfin[Jellyfin sessions API]
```

## Components

| Component | Responsibility |
| --- | --- |
| `src/main.rs` | CLI arguments, configuration validation, HTTP playback checks, local locking, upgrade orchestration, and reporting |
| `src/truenas.rs` | Versioned endpoint validation, authentication, JSON-RPC request correlation, application queries, and upgrade requests |
| `config.example.toml` | Public configuration template with placeholder credentials |
| `config.toml` | Private runtime configuration; ignored by Git |
| `.github/workflows/ci.yml` | Offline compilation, testing, linting, and validated binary packaging on Linux and Windows |

## Upgrade lifecycle

1. Load and validate the private configuration; default to dry-run.
2. Acquire the local execution lock for app operations.
3. Connect to the pinned WebSocket endpoint and authenticate.
4. Fetch installed applications using `app.query`.
5. Select running, allowlisted applications with updates and no required manual action.
6. Refresh the candidate's state and confirm applicable playback servers are idle.
7. In dry-run mode, report the intended action without modifying applications.
8. In apply mode, submit the appropriate upgrade request and await its final result.
9. Poll TrueNAS until the application returns to RUNNING or the health timeout expires.
10. Report the outcome; stop on an uncertain or failed upgrade.

The separate playback-check mode queries media servers without connecting to TrueNAS.
Application listing queries TrueNAS without performing upgrades.

## TrueNAS API contract

The endpoint is pinned to `/api/v27.0.0`. Authentication uses `auth.login_ex`
with `API_KEY_PLAIN` inside validated TLS. The client correlates response IDs,
ignores unrelated notifications, and applies timeouts.

Catalog upgrades use `app.upgrade`; custom apps and image-only updates use
`app.pull_images` with redeployment. The current implementation expects final
job results on the original JSON-RPC request. This contract must be verified
against a live server before production use. No automatic version fallback
or insecure connection downgrade is supported.

## Playback safety

Plex uses `/status/sessions`; Jellyfin uses `/Sessions` and checks
`NowPlayingItem`. Paused sessions count as active. Unreachable or invalid
responses defer the protected upgrade. Shared dependencies may require
both servers to be idle.

Playback can begin after the check; the implementation cannot guarantee
an interruption-free restart. The lock is local to a configuration file
and host, not a distributed lock. RUNNING state is not equivalent to an
application-level health probe. No automatic rollback is implemented.

## Logging

The updater initializes an application-only env_logger backend from the
optional debug_logging configuration flag or the --debug command-line flag.
Logs go to stderr with UTC timestamps; the app list remains on stdout.
Diagnostics report RPC metadata and upgrade decisions, not credentials or raw
wire payloads. Dependency logs are disabled to avoid leaking authentication data.
Cron or an external log manager can retain and rotate output.

## Testing

Pure parsing and decision tests use simulated data. A local mock WebSocket
server exercises request/response handling. Public CI does not use real
credentials or contact production systems. Live read-only tests and controlled
upgrade tests must be performed separately.

Successful main-branch runs stage native x86-64 release executables after
unit tests and a version smoke test. The publishing job requires both platform
jobs and code-quality checks to succeed. It packages each validated executable
with documentation, placeholder configuration, license, and a SHA-256 checksum.
CI artifacts expire after 30 days and are not formal GitHub Releases.

See [CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md)
for implementation and safety requirements.
