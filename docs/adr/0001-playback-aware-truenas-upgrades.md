# ADR 0001 — When may the TrueNAS updater submit an upgrade?

**Recorded** 2026-12-17 · **Status** Accepted design, recorded retrospectively  
**Project** [TrueNAS App Updater](https://github.com/matkeith/truenas-app-updater)

## Context

The updater runs unattended on a schedule. A clock cannot tell us whether someone is watching Plex or Jellyfin. Both services may also be reachable only through Nginx. Restarting the proxy early could interrupt a stream and make later checks impossible.

During Immich testing, a catalog upgrade left the app offline. Immich recovered with its data intact. TrueNAS 27 can stop a catalog app before it finishes fetching replacement images. An available update alone is therefore insufficient evidence that an unattended upgrade is safe.

## Decision

Keep TrueNAS responsible for executing upgrades. The Rust client decides **whether and when** to submit each job through the pinned JSON-RPC WebSocket endpoint `/api/v27.0.0`. Keep credentials in private configuration outside Git.

1. Default to dry run. Require `--apply` for submission. Limit unattended operation to explicitly allowlisted, running apps with an available update and no required manual action.
2. Skip catalog apps, including image-only updates, even when allowlisted, unless `allow_catalog_upgrades` is explicitly enabled. Keep Immich on manual maintenance.
3. Process ordinary candidates before configured `shared_playback_dependencies` in both modes. Preserve TrueNAS order within each group. Dependency membership never grants permission to upgrade.
4. Immediately before each submission, require affirmative idle results from both Plex and Jellyfin. Playing, paused or unverifiable playback means defer. Check again before Nginx, even if earlier checks passed.
5. Stop on a failed or uncertain upgrade. A timeout may leave a job running. Inspect TrueNAS Jobs before retrying.

## Alternatives considered

| Alternative | Reason for declining |
| --- | --- |
| Shell script invoking midclt | Couples execution to the host environment. The direct API lets the same client run remotely and supports mock-server tests. |
| Check once at startup or upgrade Nginx first | Playback can start during a run. Restarting the proxy can also remove the path used to verify playback. |
| Pre-pull currently deployed images and allow catalog upgrades | The next catalog version may introduce new tags or services. Pulling the current set cannot establish readiness. |

## Consequences

We accept delayed updates when a media service is unreachable. A session can still start between the final check and submission. There is no automatic rollback. Pinning the API requires deliberate compatibility testing when TrueNAS changes versions.

Direct local playback endpoints remain an option to investigate. They could remove the proxy from the check path while viewers could still depend on it. Revisit ordering only after evaluating both paths.

## Regression examples

- With eligible Nginx returned first and an ordinary eligible app second, plan the ordinary app first. If Jellyfin pauses before the final check, defer Nginx.
- With only Nginx in the dependency list and no allowlist entry for it, never submit it.
- With Immich allowlisted and the catalog setting omitted, skip Immich.
- If a submitted job times out, submit no further jobs in that run.

These examples describe expected behavior. Live scheduling remains contingent on successful integration testing. See the [README](https://github.com/matkeith/truenas-app-updater/blob/main/README.md) for operating instructions.
