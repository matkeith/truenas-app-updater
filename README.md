# truenas-app-updater

Playback-aware automatic application updater for TrueNAS SCALE, written in Rust.
Uses the TrueNAS v27.0.0 JSON-RPC WebSocket API directly; no midclt, SSH, Python
or Docker socket required. Intended for TrueNAS-managed apps, including custom YAML apps.

**Development status:** experimental; do not schedule live upgrades until
compilation, offline tests, and read-only integration tests have passed.

## API compatibility

The updater explicitly targets stable TrueNAS API v27.0.0 (released December 8, 2026).
Use the exact WebSocket path `/api/v27.0.0`. The client rejects `/api/current`
and other API versions rather than silently changing API contracts on an OS upgrade.
Future TrueNAS releases can be supported once their API contracts have been reviewed
and tested. A server must expose the pinned version; no automatic fallback is attempted.
See [version-specific API documentation](https://api.truenas.com/v27.0/).

## Build and test

Install stable Rust on a development computer, then:
The committed Cargo.lock pins the resolved dependency versions; use --locked
for reproducible dependency resolution.

```sh
cargo test --locked
cargo build --release --locked
```

Unit tests and a local mock WebSocket server require no TrueNAS access.
Native TLS roots are loaded from the operating system. The binary is intended
to run on Linux or Windows; cross-platform compilation is subject to CI verification.

## Private configuration

```sh
(umask 077; cp -n config.example.toml config.toml)
chmod 600 config.toml
git check-ignore -v config.toml
```

On Windows copy the example to config.toml and restrict its NTFS permissions
to your account. Unix permissions are checked by the program; Windows ACLs
are not checked automatically.

Edit the private file locally. Set the TrueNAS management URL (for example
wss://nas.example.local/api/v27.0.0), username and API key associated with
that user. Set Plex/Jellyfin URLs, tokens and exact TrueNAS application IDs.
Use HTTPS for remote media APIs; plain HTTP sends their tokens without transport
encryption and should be limited to trusted local loopback connections.
The program accepts HTTP media URLs for compatibility. Never expose any of these
management APIs to the public internet.

TrueNAS authentication uses auth.login_ex with API_KEY_PLAIN over mandatory,
certificate-validated WSS. This supported mechanism sends the raw key inside
TLS; SCRAM-SHA-512 is not yet implemented. There is no insecure TLS override,
automatic authentication downgrade or plain ws:// production connection.
If using a private CA, install its root certificate in the client OS trust
store and use a hostname matching the TrueNAS certificate. Create a dedicated
account with the least privileges required (APPS_READ/APPS_WRITE as appropriate).
A raw API key created for that account is required, not precomputed SCRAM keys.

Only placeholders belong in config.example.toml. Never commit real credentials,
private URLs, logs containing credentials or secret key files. Git ignores
config.toml, config.local.toml, config.private.toml, secrets/, common key
extensions, and runtime lock files. Git ignore does not protect already
tracked or force-added files. Rotate any accidentally committed credentials.

## Logging

Normal INFO, WARN, and ERROR logs are enabled by default. To enable more verbose
diagnostics, set the following top-level key in your private config.toml (before
the [truenas] section):

```toml
debug_logging = true
```

Existing configurations without the key default to false. For a single
invocation, use `--debug`, for example `cargo run -- --debug --dry-run`.
Logs include UTC timestamps and severity and are written to stderr; the
application list remains on stdout. Debug logs include RPC method names,
request IDs, timings, session counts, app eligibility and health checks.
Third-party wire logging is disabled; API credentials, URLs, request parameters,
raw response bodies and playback titles are not logged by the logging code.

To retain cron output, append stdout and stderr to a protected local file:

```sh
umask 077; /mnt/POOL/scripts/truenas-app-updater --config /mnt/POOL/scripts/config.toml --apply >> /mnt/POOL/scripts/updater.log 2>&1
```

Use a directory writable only by the updater account. Logs may contain app names
and operational details; review before sharing. Configure log rotation separately
if retaining logs long-term. There is no built-in file writer or rotation.

## Read-only integration tests

```sh
cargo run -- --list-apps
cargo run -- --check-playback
cargo run -- --dry-run
```

List apps tests TrueNAS authentication and app.query. Playback testing
queries Plex and Jellyfin independently and exits nonzero if either is busy
or unverified. Test idle, playing and paused sessions. Dry run is the default
and never submits an upgrade. Set a conservative allowlist of exact app IDs.
Apps needing manual action and apps not in RUNNING state are skipped.

## Live upgrades (only after testing)

```sh
cargo run -- --apply
```

Catalog upgrades use app.upgrade; custom apps and image-only updates use
app.pull_images with redeploy enabled. TrueNAS 27 returns the final result
of the job on the original JSON-RPC request. The updater waits for that
result and then checks RUNNING state. Catalog upgrades may request host-path
snapshots; custom image pulls do not create backups automatically. No automatic
rollback is implemented. A pinned Docker tag will not be changed to a new tag.

Plex and Jellyfin are checked immediately before submission. Paused sessions
count as active. Failed authentication, malformed responses and unavailable
media APIs cause deferral. Configure shared_playback_dependencies to protect
apps such as reverse proxies that should wait until both servers are idle.
A new playback session may still start after the check.

An uncertain or failed upgrade stops the run. A timed-out job may continue on
TrueNAS; inspect Jobs before rerunning. The lock prevents overlapping processes
using the same configuration file on the same host, not on different computers.
Use exactly one scheduled updater per TrueNAS server. Do not run scheduled
upgrades during maintenance or while testing live upgrades from another host.

## Deployment

The updater can run from a separate computer or from a persistent directory
on TrueNAS. There is no need to install Rust on TrueNAS itself. Build a compatible
binary elsewhere, deploy it and its private configuration, and schedule:

```sh
/mnt/POOL/scripts/truenas-app-updater --config /mnt/POOL/scripts/config.toml --apply
```

Example cron schedule: 0 */4 * * *. Restrict the directory and configuration
to the account running the updater. A local root account is not necessary
for API authentication if a less privileged account can execute the binary
and read its configuration. Do not enable cron until real integration testing
has succeeded. Check the job and cron logs for failures.

## References

- [TrueNAS 27 API](https://api.truenas.com/v27.0/)
- [Authentication](https://api.truenas.com/v27.0/api_methods_auth.login_ex.html)
- [Job semantics](https://api.truenas.com/v27.0/jobs.html)
