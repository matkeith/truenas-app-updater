# TrueNAS App Updater glossary

These terms describe the [updater’s current behavior](../src/main.rs). See [ADR 0001](adr/0001-playback-aware-truenas-upgrades.md) for the design rationale.

## Apps and selection

| Term | Meaning |
| --- | --- |
| App ID | Exact identifier returned by TrueNAS. Use `--list-apps` to find it. |
| Allowlist | App IDs the updater may consider. Inclusion alone never authorizes an upgrade. |
| Custom app | An app TrueNAS reports with `custom_app = true`. The catalog restriction does not apply. |
| Catalog app | An app reported with `custom_app = false`. The updater skips it unless `allow_catalog_upgrades` is enabled, even for an image-only update. |
| Image-only update | TrueNAS reports `image_updates_available` without `upgrade_available`. A container image can change while the app version stays the same. |
| Upgrade candidate | An app being evaluated. The updater checks its allowlist membership, running state, available updates, manual action requirements and catalog policy before proceeding. |

## Playback protection

**Idle** means the media server confirms there are no active sessions. Paused sessions count as active. An unavailable API or an unreadable response leaves playback **unverified**.

**Shared playback dependency** means an app listed in `shared_playback_dependencies`, such as Nginx when it proxies both servers. These apps run last in both modes. Listing an ID here does not add it to the allowlist.

| Upgrade target | Required idle confirmation in the current code |
| --- | --- |
| Shared playback dependency | Both Plex and Jellyfin |
| Plex alone | Plex |
| Jellyfin alone | Jellyfin |
| Unrelated app | None |

**Open policy question.** ADR 0001 calls for both servers to be idle before every submission. The table describes the narrower checks implemented in `is_app_upgrade_safe_for_playback`.

**Fail-safe behavior** means withholding an upgrade when a required playback check cannot confirm idle status. If an upgrade job fails or its outcome is uncertain, the updater stops the run. A timeout does not prove the job stopped on TrueNAS.

## Run modes and results

- **Dry run** is the default. The updater evaluates candidates without submitting upgrade jobs.
- **Apply** (`--apply`) permits live submissions after the applicable checks pass.
- **Skipped** means the app did not qualify, for example because catalog upgrades were disabled.
- **Deferred** means active or unverified playback blocked an otherwise eligible upgrade. A later run can evaluate it again.
- **Planned** means a dry run would have submitted the upgrade at the time of the check.
- **Updated** means the updater counted the live upgrade as successful.
