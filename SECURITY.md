# Security policy

## Supported versions

The updater is experimental and has not yet completed live integration testing.
Security fixes will be prioritized on the current development branch. The
current target is the TrueNAS v27.0.0 WebSocket API. No long-term support or
response-time guarantee is established.

## Reporting a vulnerability

Report suspected vulnerabilities privately. If GitHub private vulnerability
reporting is enabled, use the repository's [Security advisories page](https://github.com/matkeith/truenas-app-updater/security/advisories)
and select **Report a vulnerability**. Otherwise, contact the maintainer
privately using a contact method available on their [GitHub profile](https://github.com/matkeith).
If no private contact method is available, open a minimal issue requesting
a private reporting channel without revealing vulnerability details.

Include the affected version or commit, impact, reproduction steps, and any
sanitized diagnostic information. Do not publicly disclose exploitable details
or post real credentials, private server addresses, or user playback data.

Coordinate disclosure with the maintainer and allow a reasonable opportunity
to investigate and release a fix.

## Safe operation

- Keep real configuration and credentials out of Git; rotate exposed secrets.
- Use certificate-validated WSS for TrueNAS and HTTPS for remote media APIs.
- Grant API accounts the minimum required privileges.
- Use dry-run and read-only testing before enabling live upgrades.
- If a job fails or its outcome is uncertain, inspect TrueNAS before retrying.
- Run only one scheduled updater per server; local locking is not distributed.

Do not bypass playback protection, TLS validation, or the pinned API contract
to make a failing upgrade succeed.
