mod truenas;

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use fs2::FileExt;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::{sleep, Instant};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    #[arg(long, default_value = "config.toml")]
    config: PathBuf,
    #[arg(long, conflicts_with_all = ["dry_run", "list_apps", "check_playback"])]
    apply: bool,
    #[arg(long, conflicts_with_all = ["list_apps", "check_playback"])]
    dry_run: bool,
    #[arg(long, conflicts_with = "check_playback")]
    list_apps: bool,
    #[arg(long)]
    check_playback: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    truenas: truenas::Settings,
    plex: Media,
    jellyfin: Media,
    allowlist: Vec<String>,
    shared_playback_dependencies: Vec<String>,
    snapshot_hostpaths: bool,
    http_timeout_seconds: u64,
    rpc_timeout_seconds: u64,
    job_timeout_seconds: u64,
    health_timeout_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Media {
    app: String,
    url: String,
    token: String,
}

#[derive(Clone, Copy)]
enum Server {
    Plex,
    Jellyfin,
}

impl Server {
    fn display_name(self) -> &'static str {
        match self {
            Self::Plex => "Plex",
            Self::Jellyfin => "Jellyfin",
        }
    }

    fn parse_active_playback_session_count(self, response: &Value) -> Result<u64> {
        match self {
            Self::Plex => {
                let container = response.get("MediaContainer").context("Missing MediaContainer")?;
                let size = container["size"].as_u64().context("Invalid Plex session count")?;
                if let Some(metadata) = container.get("Metadata") {
                    let entries = metadata.as_array().context("Invalid Plex Metadata")?;
                    if entries.len() as u64 != size {
                        bail!("Inconsistent Plex session count");
                    }
                } else if size != 0 {
                    bail!("Missing Plex session metadata");
                }
                Ok(size)
            }
            Self::Jellyfin => {
                let sessions = response.as_array().context("Expected Jellyfin session array")?;
                let mut count = 0;
                for session in sessions {
                    if !session.is_object() || !session["Id"].is_string() {
                        bail!("Invalid Jellyfin session");
                    }
                    match session.get("NowPlayingItem") {
                        None | Some(Value::Null) => {}
                        Some(Value::Object(_)) => count += 1,
                        _ => bail!("Invalid Jellyfin NowPlayingItem"),
                    }
                }
                Ok(count)
            }
        }
    }

    async fn fetch_active_playback_session_count(self, http: &reqwest::Client, media: &Media) -> Result<u64> {
        let name = self.display_name();
        if media.token.trim().is_empty() || media.token == "REPLACE_ME" {
            bail!("{name} token is not configured");
        }
        let base = reqwest::Url::parse(&media.url).map_err(|_| anyhow!("Invalid {name} URL"))?;
        if !matches!(base.scheme(), "https" | "http")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            bail!("Invalid {name} URL");
        }
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let endpoint = match self {
            Self::Plex => {
                let mut token = HeaderValue::from_str(&media.token)
                    .map_err(|_| anyhow!("Invalid Plex token"))?;
                token.set_sensitive(true);
                headers.insert("x-plex-token", token);
                "status/sessions"
            }
            Self::Jellyfin => {
                if !media.token.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    bail!("Invalid Jellyfin token format");
                }
                let mut token = HeaderValue::from_str(&format!(
                    "MediaBrowser Token=\"{}\"", media.token
                )).map_err(|_| anyhow!("Invalid Jellyfin token"))?;
                token.set_sensitive(true);
                headers.insert(AUTHORIZATION, token);
                "Sessions"
            }
        };
        let response = http
            .get(format!("{}/{endpoint}", media.url.trim_end_matches('/')))
            .headers(headers)
            .send()
            .await
            .map_err(|_| anyhow!("{name} API request failed"))?;
        if !response.status().is_success() {
            bail!("{name} API returned HTTP {}", response.status());
        }
        let json: Value = response.json().await
            .map_err(|_| anyhow!("Invalid {name} JSON response"))?;
        self.parse_active_playback_session_count(&json)
    }
}

fn load_and_validate_config(path: &Path) -> Result<Config> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path).context("Cannot inspect configuration file")?
            .permissions().mode();
        if mode & 0o077 != 0 {
            bail!("Private configuration permissions are too broad; use chmod 600");
        }
    }
    let raw = fs::read_to_string(path).context("Cannot read private configuration")?;
    // TOML parser errors can include the input line, which may contain credentials.
    let config: Config = toml::from_str(&raw)
        .map_err(|_| anyhow!("Invalid configuration; compare fields with config.example.toml"))?;
    if config.plex.app.is_empty() || config.jellyfin.app.is_empty()
        || config.plex.app == config.jellyfin.app
    {
        bail!("Plex and Jellyfin app IDs must be distinct and nonempty");
    }
    for seconds in [config.http_timeout_seconds, config.rpc_timeout_seconds,
        config.job_timeout_seconds, config.health_timeout_seconds]
    {
        if seconds == 0 || seconds > 86400 {
            bail!("Timeouts must be between 1 and 86400 seconds");
        }
    }
    Ok(config)
}

async fn confirm_media_server_is_idle(http: &reqwest::Client, server: Server, media: &Media) -> bool {
    match server.fetch_active_playback_session_count(http, media).await {
        Ok(count) => {
            println!("{}: {count} playback session(s)", server.display_name());
            count == 0
        }
        Err(error) => {
            eprintln!("{}: {error}; cannot confirm idle", server.display_name());
            false
        }
    }
}

async fn is_app_upgrade_safe_for_playback(config: &Config, http: &reqwest::Client, app: &truenas::App) -> bool {
    let shared = config.shared_playback_dependencies.contains(&app.id);
    if (shared || app.id == config.plex.app || app.id == "plex")
        && !confirm_media_server_is_idle(http, Server::Plex, &config.plex).await
    {
        return false;
    }
    if (shared || app.id == config.jellyfin.app || app.id == "jellyfin")
        && !confirm_media_server_is_idle(http, Server::Jellyfin, &config.jellyfin).await
    {
        return false;
    }
    true
}

async fn run_app_updater(args: Args) -> Result<()> {
    let path = fs::canonicalize(&args.config).context("Configuration file not found")?;
    let config = load_and_validate_config(&path)?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(config.http_timeout_seconds))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("Cannot initialize media API HTTP client")?;

    if args.check_playback {
        let plex = confirm_media_server_is_idle(&http, Server::Plex, &config.plex).await;
        let jellyfin = confirm_media_server_is_idle(&http, Server::Jellyfin, &config.jellyfin).await;
        if !plex || !jellyfin {
            bail!("At least one media server is busy or unverified");
        }
        return Ok(());
    }

    // Hold the lock for the lifetime of the invocation; do not truncate it.
    let lock_path = path.with_extension("toml.lock");
    let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(lock_path).context("Cannot open local updater lock")?;
    FileExt::try_lock_exclusive(&lock).context("Another local updater may already be running")?;

    let rpc_timeout = Duration::from_secs(config.rpc_timeout_seconds);
    let mut client = truenas::Client::connect_and_authenticate(&config.truenas, rpc_timeout).await?;
    let apps = client.fetch_installed_apps(rpc_timeout).await?;
    if args.list_apps {
        for app in apps {
            println!("{} ({}) state={} catalog_update={} image_update={} action_required={}",
                app.id, app.name, app.state, app.upgrade_available,
                app.image_updates_available, app.action_required);
        }
        return Ok(());
    }

    println!("{}", if args.apply { "LIVE update mode" } else { "DRY RUN (no changes)" });
    let mut updated = 0;
    let mut planned = 0;
    let mut deferred = 0;
    let mut skipped = 0;
    for candidate in apps {
        if !candidate.is_eligible_for_upgrade() || !config.allowlist.contains(&candidate.id) {
            skipped += 1;
            continue;
        }
        // Refresh state before making the playback check and submitting an upgrade.
        let Some(app) = client.fetch_installed_apps(rpc_timeout).await?.into_iter()
            .find(|app| app.id == candidate.id && app.is_eligible_for_upgrade()) else {
            skipped += 1;
            continue;
        };
        if !is_app_upgrade_safe_for_playback(&config, &http, &app).await {
            println!("Deferring {}", app.id);
            deferred += 1;
            continue;
        }
        let (method, _) = app.build_upgrade_request(config.snapshot_hostpaths);
        if !args.apply {
            println!("Would update {} via {method}", app.id);
            planned += 1;
            continue;
        }
        println!("Updating {} via {method}", app.id);
        // Abort the run on an ambiguous or failed upgrade. Never retry automatically.
        client.upgrade_app_and_wait_for_completion(&app, config.snapshot_hostpaths, Duration::from_secs(config.job_timeout_seconds))
            .await.with_context(|| format!("Upgrade of {} failed or is unconfirmed; inspect TrueNAS jobs", app.id))?;
        let deadline = Instant::now() + Duration::from_secs(config.health_timeout_seconds);
        loop {
            if Instant::now() >= deadline {
                bail!("{} did not return to RUNNING; inspect TrueNAS", app.id);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let healthy = client.fetch_installed_apps(rpc_timeout.min(remaining)).await?.iter()
                .any(|current| current.id == app.id && current.state == "RUNNING");
            if healthy {
                break;
            }
            sleep(Duration::from_secs(2).min(deadline.saturating_duration_since(Instant::now()))).await;
        }
        println!("{} updated; state RUNNING", app.id);
        updated += 1;
    }
    println!("Summary: updated={updated} planned={planned} deferred={deferred} skipped={skipped}");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    run_app_updater(Args::parse()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plex_session_count_handles_idle_paused_and_invalid_responses() {
        assert_eq!(Server::Plex.parse_active_playback_session_count(&json!({"MediaContainer":{"size":0}})).unwrap(), 0);
        assert_eq!(Server::Plex.parse_active_playback_session_count(&json!({"MediaContainer":{"size":1,"Metadata":[{"Player":{"state":"paused"}}]}})).unwrap(), 1);
        assert!(Server::Plex.parse_active_playback_session_count(&json!({"MediaContainer":{"size":0,"Metadata":[{}]}})).is_err());
        assert!(Server::Plex.parse_active_playback_session_count(&json!({})).is_err());
    }

    #[test]
    fn jellyfin_session_count_includes_paused_and_playing_but_excludes_idle_clients() {
        assert_eq!(Server::Jellyfin.parse_active_playback_session_count(&json!([
            {"Id":"a"}, {"Id":"b","NowPlayingItem":{"Id":"film"},"PlayState":{"IsPaused":true}},
            {"Id":"c","NowPlayingItem":{"Id":"show"}}
        ])).unwrap(), 2);
        assert_eq!(Server::Jellyfin.parse_active_playback_session_count(&json!([])).unwrap(), 0);
        assert!(Server::Jellyfin.parse_active_playback_session_count(&json!([{}])).is_err());
        assert!(Server::Jellyfin.parse_active_playback_session_count(&json!({"error":"unauthorized"})).is_err());
    }
}
