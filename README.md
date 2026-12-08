# truenas-app-updater
Playback-aware automatic application updater for TrueNAS SCALE, written in Rust.

## Private configuration

The repository contains `config.example.toml` with placeholder values only.
Create your private configuration on the computer running the updater:

```sh
(umask 077; cp -n config.example.toml config.toml)
chmod 600 config.toml
git check-ignore -v config.toml
```

Edit `config.toml` locally to enter your Plex token, Jellyfin API key,
server URLs and application allowlist. Never paste real credentials into
the example file, source code, issues, logs or CI workflow.

The planned CLI accepts `--config /absolute/path/to/config.toml`.
On TrueNAS keep the production configuration and executable in a persistent
root-controlled directory. The private file should be root-owned with mode
0600; the directory should not be writable by untrusted users.

`.gitignore` excludes local configuration, the `secrets/` directory,
environment files and common private key file extensions. These rules do not
protect secrets that are already tracked or that are force-added to Git.
If a secret is ever committed, revoke and rotate it promptly.

The initial updater design uses the local TrueNAS `midclt` client and
therefore does not need a TrueNAS API key. Native remote authentication
is planned; its credentials will also remain outside version control.
The application source and CI workflow have not yet been imported.
