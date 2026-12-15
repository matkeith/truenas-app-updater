# Changelog

Notable changes will be documented here. This project follows the general
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) structure and intends
to use [Semantic Versioning](https://semver.org/) for releases.

## [Unreleased]

### Added

- Native Rust JSON-RPC WebSocket client targeting TrueNAS v27.0.0.
- API-key authentication over certificate-validated WSS.
- Private TOML configuration template and ignored credential files.
- Dry-run mode, application listing, playback checks, and explicit apply mode.
- Plex and Jellyfin playback-aware upgrade deferral, including paused sessions.
- Configurable application allowlist and shared dependency protection.
- Sequential catalog upgrades and image updates with post-upgrade state checks.
- Local execution locking, timeouts, and fail-safe error handling.
- Timestamped operational logging and opt-in verbose debug diagnostics, with
  application-only log filtering and credential-safe API metadata.
- Offline unit tests and a mock WebSocket server.
- Linux and Windows build/test CI.
- Committed Cargo.lock and enforced locked dependency resolution in CI.
- Downloadable x86-64 Linux and Windows CI binaries, packaged with example
  configuration, documentation, license, and SHA-256 checksums after validation.
- Contribution, security, architecture, formatting, and agent guidance.

### Changed

- Replaced the original local middleware CLI design with direct WebSocket calls.
- Renamed application and TrueNAS client functions to describe their intent.

### Known limitations

- Windows builds receive automated CI checks but have not been personally tested
  by the maintainer against a live environment.

- Live authentication, playback detection, and actual upgrades remain unverified.
- SCRAM authentication, automated rollback, and custom-app snapshot automation
  are not implemented.
- Local locks do not coordinate separate updater hosts.
- A playback session may start between the safety check and an upgrade.
- Application state checks do not prove application-level service health.

The Cargo manifest currently declares version 0.1.0. No formal release is
claimed by this changelog.
