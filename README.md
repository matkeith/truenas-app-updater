# truenas-app-updater

Playback-aware automatic application updater for TrueNAS SCALE, written in Rust.
Uses the TrueNAS v27.0.0 JSON-RPC WebSocket API directly; no midclt, SSH, Python
or Docker socket required. Intended for TrueNAS-managed apps, including custom YAML apps.

**Development status:** experimental; do not schedule live upgrades until
compilation, offline tests, and read-only integration tests have passed.

## Known limitation with TrueNAS catalog upgrades

> [!WARNING]
> TrueNAS 27.0.0 can stop a catalog app such as Immich before downloading
> the images for the new version. If the download fails, TrueNAS may show
> the new version while the app remains stopped.

**For unattended runs**, keep catalog apps out of the updater's `allowlist`.
Include only the custom apps you want to update automatically. On builds that
support `allow_catalog_upgrades`, leave it at its default of `false`. Those
builds skip catalog apps even when allowlisted, including image-only updates.

The updater cannot guarantee that TrueNAS has downloaded all images for the
target version before shutdown. Pulling images for the installed version
can miss new tags or services introduced by the upgrade.

In the TrueNAS community feature request
[Low Bandwidth App Download Timeout](https://forums.truenas.com/t/low-bandwidth-app-download-timeout/62315/2),
the author suggests pulling the new images before starting the update to
reduce downtime. This is a community proposal. The updater skips catalog
apps by default on builds with `allow_catalog_upgrades` instead of relying
on TrueNAS to preload images.

**For a manual upgrade**, verify your backups and use the TrueNAS UI during
a maintenance window. Check the upgrade job in **Jobs**, confirm the app is
running, and open it to verify that it works. If the job fails, inspect the
error and resolve any registry or download issue before retrying. The updater
does not automatically roll back a failed upgrade.

## API compatibility

The updater explicitly targets stable TrueNAS API v27.0.0 (released December 8, 2026).
Use the exact WebSocket path `/api/v27.0.0`. The client rejects `/api/current`
and other API versions rather than silently changing API contracts on an OS upgrade.
Future TrueNAS releases can be supported once their API contracts have been reviewed
and tested. A server must expose the pinned version; no automatic fallback is attempted.
See [version-specific API documentation](https://api.truenas.com/v27.0/).

## Download a CI build

Every successful main-branch CI run publishes development binaries for x86-64
Linux and Windows after both platform builds/tests and the code-quality job pass.
Open the [GitHub Actions page](https://github.com/matkeith/truenas-app-updater/actions/workflows/ci.yml),
select a successful main-branch run, and scroll to **Artifacts**. Sign in to GitHub
if required and download the package for your operating system:

| Artifact | Executable |
| --- | --- |
| truenas-app-updater-linux-x86_64 | truenas-app-updater |
| truenas-app-updater-windows-x86_64 | truenas-app-updater.exe |

> **Windows testing status:** The Windows build is compiled and tested through
> automated GitHub Actions checks, but has not been personally tested by the
> maintainer. Real-world Windows integration and operation remain unverified.
> Treat Windows support as experimental and begin with read-only testing.

These are ZIP downloads containing the executable, README, MIT license, example
configuration, and SHA256SUMS.txt (a checksum of the executable). They are retained
for 30 days, subject to repository retention settings. Ignore short-lived
staging-* artifacts, which are used internally by the workflow. CI builds are
experimental snapshots, not versioned GitHub Releases.

Extract the ZIP into a private directory. On Linux:

```sh
sha256sum -c SHA256SUMS.txt
chmod +x truenas-app-updater
(umask 077; cp -n config.example.toml config.toml)
chmod 600 config.toml
./truenas-app-updater --version
```

On Windows (PowerShell):

```powershell
Get-FileHash .\truenas-app-updater.exe -Algorithm SHA256
Get-Content .\SHA256SUMS.txt
Copy-Item .\config.example.toml .\config.toml -NoClobber
.\truenas-app-updater.exe --version
```

Compare the Windows hash with SHA256SUMS.txt and restrict the configuration's NTFS
permissions to your account. Edit the private configuration locally, then use
--list-apps, --check-playback, and --debug --dry-run before any live upgrade.

Linux builds use the GitHub-hosted Ubuntu runner's native glibc toolchain. Every
Linux CI build must pass an offline runtime smoke test in a minimal Debian 13
container (`debian:13-slim`) before binaries can be published. This verifies
startup, shared-library compatibility, `--version`, and `--help`, but does not
replace live TrueNAS integration testing. Older Linux distributions may still
require a local build. No ARM or macOS binaries are
currently produced. Rust is not required to run the downloaded executable.

## Build and test

Install stable Rust on a development computer. The committed Cargo.lock pins
resolved dependency versions; use --locked for reproducible dependency resolution:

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

## Running on TrueNAS with a separate TCP connection address

Some TrueNAS hosts resolve their management hostname to `127.0.0.1` through
a generated `/etc/hosts` entry while the HTTPS management service listens only
on a specific LAN interface. In that configuration, a WebSocket URL such as
`wss://truenas.example.local/api/v27.0.0` may fail with "connection refused"
when the updater runs **on TrueNAS**, even though the same URL works from
another machine.

The optional `connect_address` setting connects the **TCP socket** to a
literal IPv4 or IPv6 address while retaining the hostname and port from `url`
for the WebSocket request and TLS SNI/certificate verification:

```toml
[truenas]
url = "wss://truenas.example.local/api/v27.0.0"
connect_address = "192.168.1.21"
username = "app-updater"
api_key = "REPLACE_ME"
```

The example IP is illustrative; use the actual management-interface address.
Both `192.168.1.21` and `::1` are valid forms. This setting accepts **IP
literals only**, not hostnames, and the URL remains mandatory. The URL's port
is used (normally 443, or a port explicitly specified in the URL).
Omit `connect_address` to retain the previous standard DNS-resolution behavior.

This is useful when a host's local name resolution maps the management hostname
to an interface where nothing listens. It does **not** disable TLS verification,
change the certificate's hostname requirements, or configure TrueNAS's GUI
listeners. A trusted certificate valid for the URL hostname is still required.
Do not change the system hostname, edit TrueNAS-generated `/etc/hosts`, or
bind the GUI to all interfaces merely to work around this issue; doing so can
conflict with other services (including Docker-hosted HTTPS listeners).
The address override is a deployment-specific workaround, not required for
normal remote clients.

Before setting the override, verify the TCP endpoint and certificate, replacing
the example values with those of your TrueNAS installation:

```sh
curl -v --resolve truenas.example.local:443:192.168.1.21 \
  https://truenas.example.local/api/v27.0.0 -o /dev/null
```

A response such as HTTP 400 can be expected from an ordinary HTTP request to a
WebSocket-only API. What matters for this check is successful connection and
certificate verification. Then run `--debug --dry-run` before any live upgrade.

## Logging

Normal INFO, WARN, and ERROR logs are enabled by default. To enable more verbose
diagnostics, set the following top-level key in your private config.toml (before
the [truenas] section):

```toml
debug_logging = true
```

Existing configurations without the key default to false. For a single
invocation, use `--debug`, for example `./truenas-app-updater --debug --dry-run`
on Linux, `.\truenas-app-updater.exe --debug --dry-run` on Windows, or
`cargo run --locked -- --debug --dry-run` when developing from source.
Logs include UTC timestamps and severity and are written to stderr; the
application list remains on stdout. Debug logs include RPC method names,
request IDs, timings, session counts, app eligibility, job IDs and states,
and health checks.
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

From the extracted executable directory on Linux:

```sh
./truenas-app-updater --list-apps
./truenas-app-updater --check-playback
./truenas-app-updater --dry-run
```

On Windows (PowerShell):

```powershell
.\truenas-app-updater.exe --list-apps
.\truenas-app-updater.exe --check-playback
.\truenas-app-updater.exe --dry-run
```

When developing from source with Cargo:

```sh
cargo run --locked -- --list-apps
cargo run --locked -- --check-playback
cargo run --locked -- --dry-run
```

List apps tests TrueNAS authentication and app.query. Playback testing
queries Plex and Jellyfin independently and exits nonzero if either is busy
or unverified. Test idle, playing and paused sessions. Dry run is the default
and never submits an upgrade. Set a conservative allowlist of exact app IDs.
Apps needing manual action and apps not in RUNNING state are skipped.
Catalog applications are also skipped by default, even if allowlisted.

## Live upgrades (only after testing)

From the extracted executable directory on Linux:

```sh
./truenas-app-updater --apply
```

On Windows (PowerShell):

```powershell
.\truenas-app-updater.exe --apply
```

When developing from source with Cargo:

```sh
cargo run --locked -- --apply
```

These commands use config.toml in the current working directory by default.
Use --config followed by the configuration path if it is stored elsewhere.

### Catalog upgrade safety

The top-level setting `allow_catalog_upgrades` defaults to `false`, including
when omitted from an existing configuration. With this setting disabled, all
non-custom applications are skipped in both dry-run and live modes, even if
allowlisted or reporting only image updates. The app type is checked again
when eligibility is refreshed immediately before the playback check.
Custom application upgrades are unaffected.

TrueNAS 27.0.0 can stop a catalog application before pulling its target images.
A registry failure can leave the application stopped despite the catalog version
being updated. Keep catalog upgrades disabled for unattended runs
(`allow_catalog_upgrades = false`). For a supervised catalog upgrade, explicitly
set `allow_catalog_upgrades = true` in a separate private configuration, use a
narrow allowlist, verify backups, and run a dry run before applying. The setting
does not override the allowlist, eligibility or playback protection.

Catalog version upgrades use app.upgrade; custom apps and opted-in catalog
image-only updates use app.pull_images with redeploy enabled. The updater uses the default TrueNAS
job-ID acknowledgement and polls core.get_jobs over the same authenticated
WebSocket. It verifies the job ID, originating request ID, and method, waits
for SUCCESS, validates the completed result, and then checks RUNNING state.
The configured job timeout covers submission and monitoring; individual RPCs
are bounded by the RPC timeout. Catalog upgrades may request host-path
snapshots; custom image pulls do not create backups automatically. No automatic
rollback is implemented. A pinned Docker tag will not be changed to a new tag.

Immediately before submission, check Plex for a Plex upgrade, Jellyfin for a
Jellyfin upgrade and both for a configured shared dependency. Unrelated apps
require no playback check. Paused sessions
count as active. Failed authentication, malformed responses and unavailable
media APIs cause deferral. A new playback session may still start after the check.

### Upgrade shared playback dependencies last

If both servers rely on Nginx, set the top-level entry in your private
configuration to the exact TrueNAS app ID shown by `--list-apps`. For example,

```toml
shared_playback_dependencies = ["nginx"]
```

Both dry runs and live runs process regular apps first and shared dependencies
last. Each group keeps the order returned by TrueNAS. An empty list leaves
the order unchanged. Listing an app here does not add it to the allowlist.

Before upgrading a shared dependency, the updater checks playback again.
Both Plex and Jellyfin must be confirmed idle. If either is busy or cannot
be checked, the updater defers the dependency.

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
