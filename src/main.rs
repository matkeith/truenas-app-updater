mod truenas;

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use fs2::FileExt;
use log::{debug, error, info, warn, LevelFilter};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};
use tokio::time::{sleep, Instant};

#[derive(Parser)]
#[command(version, about)]
struct CliArguments {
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
    /// Enable verbose diagnostics for this invocation.
    #[arg(long)]
    debug: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdaterConfig {
    #[serde(default)]
    debug_logging: bool,
    truenas: truenas::TrueNasConnectionConfig,
    plex: MediaServerConfig,
    jellyfin: MediaServerConfig,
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
struct MediaServerConfig {
    app: String,
    url: String,
    token: String,
}

#[derive(Clone, Copy)]
enum MediaServerType {
    Plex,
    Jellyfin,
}

impl MediaServerType {
    fn display_name(self) -> &'static str {
        match self {
            Self::Plex => "Plex",
            Self::Jellyfin => "Jellyfin",
        }
    }

    fn parse_active_playback_session_count(self, session_response_json: &Value) -> Result<u64> {
        match self {
            Self::Plex => {
                let media_container = session_response_json
                    .get("MediaContainer")
                    .context("Missing MediaContainer")?;
                let reported_session_count = media_container["size"]
                    .as_u64()
                    .context("Invalid Plex session count")?;
                if let Some(session_metadata) = media_container.get("Metadata") {
                    let session_entries = session_metadata
                        .as_array()
                        .context("Invalid Plex Metadata")?;
                    if session_entries.len() as u64 != reported_session_count {
                        bail!("Inconsistent Plex session count");
                    }
                } else if reported_session_count != 0 {
                    bail!("Missing Plex session metadata");
                }
                Ok(reported_session_count)
            }
            Self::Jellyfin => {
                let playback_sessions = session_response_json
                    .as_array()
                    .context("Expected Jellyfin session array")?;
                let mut active_session_count = 0;
                for playback_session in playback_sessions {
                    if !playback_session.is_object() || !playback_session["Id"].is_string() {
                        bail!("Invalid Jellyfin session");
                    }
                    match playback_session.get("NowPlayingItem") {
                        None | Some(Value::Null) => {}
                        Some(Value::Object(_)) => active_session_count += 1,
                        _ => bail!("Invalid Jellyfin NowPlayingItem"),
                    }
                }
                Ok(active_session_count)
            }
        }
    }

    async fn fetch_active_playback_session_count(
        self,
        http_client: &reqwest::Client,
        media_server_config: &MediaServerConfig,
    ) -> Result<u64> {
        let media_server_name = self.display_name();
        let request_started = Instant::now();
        debug!("{media_server_name}: preparing playback session request");
        if media_server_config.token.trim().is_empty() || media_server_config.token == "REPLACE_ME"
        {
            bail!("{media_server_name} token is not configured");
        }
        let media_server_url = reqwest::Url::parse(&media_server_config.url)
            .map_err(|_| anyhow!("Invalid {media_server_name} URL"))?;
        if !matches!(media_server_url.scheme(), "https" | "http")
            || media_server_url.host_str().is_none()
            || !media_server_url.username().is_empty()
            || media_server_url.password().is_some()
            || media_server_url.query().is_some()
            || media_server_url.fragment().is_some()
        {
            bail!("Invalid {media_server_name} URL");
        }
        let mut request_headers = HeaderMap::new();
        request_headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let sessions_endpoint = match self {
            Self::Plex => {
                let mut authorization_header = HeaderValue::from_str(&media_server_config.token)
                    .map_err(|_| anyhow!("Invalid Plex token"))?;
                authorization_header.set_sensitive(true);
                request_headers.insert("x-plex-token", authorization_header);
                "status/sessions"
            }
            Self::Jellyfin => {
                if !media_server_config
                    .token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric())
                {
                    bail!("Invalid Jellyfin token format");
                }
                let mut authorization_header = HeaderValue::from_str(&format!(
                    "MediaBrowser Token=\"{}\"",
                    media_server_config.token
                ))
                .map_err(|_| anyhow!("Invalid Jellyfin token"))?;
                authorization_header.set_sensitive(true);
                request_headers.insert(AUTHORIZATION, authorization_header);
                "Sessions"
            }
        };
        debug!("{media_server_name}: GET {sessions_endpoint}");
        let http_response = http_client
            .get(format!(
                "{}/{sessions_endpoint}",
                media_server_config.url.trim_end_matches('/')
            ))
            .headers(request_headers)
            .send()
            .await
            .map_err(|_| anyhow!("{media_server_name} API request failed"))?;
        debug!(
            "{media_server_name}: HTTP status={} elapsed_ms={}",
            http_response.status(),
            request_started.elapsed().as_millis()
        );
        if !http_response.status().is_success() {
            bail!(
                "{media_server_name} API returned HTTP {}",
                http_response.status()
            );
        }
        let session_response_json: Value = http_response
            .json()
            .await
            .map_err(|_| anyhow!("Invalid {media_server_name} JSON response"))?;
        let active_session_count =
            self.parse_active_playback_session_count(&session_response_json)?;
        debug!("{media_server_name}: session response validated");
        Ok(active_session_count)
    }
}

fn load_and_validate_config(config_path: &Path) -> Result<UpdaterConfig> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_permissions = fs::metadata(config_path)
            .context("Cannot inspect configuration file")?
            .permissions()
            .mode();
        if file_permissions & 0o077 != 0 {
            bail!("Private configuration permissions are too broad; use chmod 600");
        }
    }
    let config_file_contents =
        fs::read_to_string(config_path).context("Cannot read private configuration")?;
    // TOML parser errors can include the input line, which may contain credentials.
    let updater_config: UpdaterConfig = toml::from_str(&config_file_contents)
        .map_err(|_| anyhow!("Invalid configuration; compare fields with config.example.toml"))?;
    if updater_config.plex.app.is_empty()
        || updater_config.jellyfin.app.is_empty()
        || updater_config.plex.app == updater_config.jellyfin.app
    {
        bail!("Plex and Jellyfin app IDs must be distinct and nonempty");
    }
    for timeout_seconds in [
        updater_config.http_timeout_seconds,
        updater_config.rpc_timeout_seconds,
        updater_config.job_timeout_seconds,
        updater_config.health_timeout_seconds,
    ] {
        if timeout_seconds == 0 || timeout_seconds > 86400 {
            bail!("Timeouts must be between 1 and 86400 seconds");
        }
    }
    Ok(updater_config)
}

async fn confirm_media_server_is_idle(
    http_client: &reqwest::Client,
    media_server_type: MediaServerType,
    media_server_config: &MediaServerConfig,
) -> bool {
    match media_server_type
        .fetch_active_playback_session_count(http_client, media_server_config)
        .await
    {
        Ok(active_session_count) => {
            info!(
                "{}: {active_session_count} playback session(s)",
                media_server_type.display_name()
            );
            active_session_count == 0
        }
        Err(error) => {
            warn!(
                "{}: {error}; cannot confirm idle",
                media_server_type.display_name()
            );
            false
        }
    }
}

async fn is_app_upgrade_safe_for_playback(
    updater_config: &UpdaterConfig,
    http_client: &reqwest::Client,
    application: &truenas::TrueNasApplication,
) -> bool {
    let is_shared_dependency = updater_config
        .shared_playback_dependencies
        .contains(&application.id);
    debug!(
        "Checking playback protection for app {:?}; shared_dependency={is_shared_dependency}",
        application.id
    );
    if (is_shared_dependency
        || application.id == updater_config.plex.app
        || application.id == "plex")
        && !confirm_media_server_is_idle(http_client, MediaServerType::Plex, &updater_config.plex)
            .await
    {
        return false;
    }
    if (is_shared_dependency
        || application.id == updater_config.jellyfin.app
        || application.id == "jellyfin")
        && !confirm_media_server_is_idle(
            http_client,
            MediaServerType::Jellyfin,
            &updater_config.jellyfin,
        )
        .await
    {
        return false;
    }
    true
}

fn initialize_logging(debug_logging: bool) -> Result<()> {
    let log_level = if debug_logging {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    };
    // Do not inherit RUST_LOG or enable dependency logs: wire diagnostics may contain secrets.
    env_logger::Builder::new()
        .filter_level(LevelFilter::Off)
        .filter_module(env!("CARGO_CRATE_NAME"), log_level)
        .format_timestamp_millis()
        .format_target(false)
        .write_style(env_logger::WriteStyle::Never)
        .target(env_logger::Target::Stderr)
        .try_init()
        .map_err(|_| anyhow!("Cannot initialize updater logging"))?;
    Ok(())
}

async fn run_app_updater(cli_arguments: CliArguments) -> Result<()> {
    let config_path =
        fs::canonicalize(&cli_arguments.config).context("Configuration file not found")?;
    let updater_config = load_and_validate_config(&config_path)?;
    initialize_logging(updater_config.debug_logging || cli_arguments.debug)?;
    info!(
        "Starting TrueNAS App Updater v{}",
        env!("CARGO_PKG_VERSION")
    );
    debug!(
        "Configuration validated: allowlisted_apps={} shared_dependencies={} http_timeout_s={} rpc_timeout_s={} job_timeout_s={} health_timeout_s={}",
        updater_config.allowlist.len(),
        updater_config.shared_playback_dependencies.len(),
        updater_config.http_timeout_seconds,
        updater_config.rpc_timeout_seconds,
        updater_config.job_timeout_seconds,
        updater_config.health_timeout_seconds
    );
    let http_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(updater_config.http_timeout_seconds))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("Cannot initialize media API HTTP client")?;

    if cli_arguments.check_playback {
        info!("Checking media playback (read-only)");
        let is_plex_idle =
            confirm_media_server_is_idle(&http_client, MediaServerType::Plex, &updater_config.plex)
                .await;
        let is_jellyfin_idle = confirm_media_server_is_idle(
            &http_client,
            MediaServerType::Jellyfin,
            &updater_config.jellyfin,
        )
        .await;
        if !is_plex_idle || !is_jellyfin_idle {
            bail!("At least one media server is busy or unverified");
        }
        return Ok(());
    }

    // Hold the lock for the lifetime of the invocation; do not truncate it.
    debug!("Acquiring local execution lock");
    let execution_lock_path = config_path.with_extension("toml.lock");
    let execution_lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(execution_lock_path)
        .context("Cannot open local updater lock")?;
    FileExt::try_lock_exclusive(&execution_lock)
        .context("Another local updater may already be running")?;
    debug!("Local execution lock acquired");

    let rpc_timeout = Duration::from_secs(updater_config.rpc_timeout_seconds);
    let mut truenas_client =
        truenas::TrueNasApiClient::connect_and_authenticate(&updater_config.truenas, rpc_timeout)
            .await?;
    let installed_apps = truenas_client.fetch_installed_apps(rpc_timeout).await?;
    info!("Discovered {} installed applications", installed_apps.len());
    if cli_arguments.list_apps {
        for application in installed_apps {
            println!(
                "{} ({}) state={} catalog_update={} image_update={} action_required={}",
                application.id,
                application.name,
                application.state,
                application.upgrade_available,
                application.image_updates_available,
                application.action_required
            );
        }
        return Ok(());
    }

    info!(
        "{}",
        if cli_arguments.apply {
            "LIVE update mode"
        } else {
            "DRY RUN (no changes)"
        }
    );
    let mut updated_app_count = 0;
    let mut planned_upgrade_count = 0;
    let mut deferred_app_count = 0;
    let mut skipped_app_count = 0;
    for upgrade_candidate in installed_apps {
        let is_allowlisted = updater_config.allowlist.contains(&upgrade_candidate.id);
        let is_eligible = upgrade_candidate.is_eligible_for_upgrade();
        debug!(
            "Evaluating app {:?}: state={:?} custom_app={} catalog_update={} image_update={} action_required={} allowlisted={} eligible={}",
            upgrade_candidate.id,
            upgrade_candidate.state,
            upgrade_candidate.custom_app,
            upgrade_candidate.upgrade_available,
            upgrade_candidate.image_updates_available,
            upgrade_candidate.action_required,
            is_allowlisted,
            is_eligible
        );
        if !is_eligible || !is_allowlisted {
            skipped_app_count += 1;
            continue;
        }
        debug!(
            "Refreshing upgrade eligibility for app {:?}",
            upgrade_candidate.id
        );
        // Refresh state before making the playback check and submitting an upgrade.
        let Some(application) = truenas_client
            .fetch_installed_apps(rpc_timeout)
            .await?
            .into_iter()
            .find(|application| {
                application.id == upgrade_candidate.id && application.is_eligible_for_upgrade()
            })
        else {
            debug!(
                "Skipping app {:?}: no longer eligible or present",
                upgrade_candidate.id
            );
            skipped_app_count += 1;
            continue;
        };
        if !is_app_upgrade_safe_for_playback(&updater_config, &http_client, &application).await {
            info!(
                "Deferring {}: active or unverified playback",
                application.id
            );
            deferred_app_count += 1;
            continue;
        }
        let (rpc_method, _) = application.build_upgrade_request(updater_config.snapshot_hostpaths);
        if !cli_arguments.apply {
            info!("Would update {} via {rpc_method}", application.id);
            planned_upgrade_count += 1;
            continue;
        }
        info!("Updating {} via {rpc_method}", application.id);
        // Abort the run on an ambiguous or failed upgrade. Never retry automatically.
        truenas_client
            .upgrade_app_and_wait_for_completion(
                &application,
                updater_config.snapshot_hostpaths,
                Duration::from_secs(updater_config.job_timeout_seconds),
            )
            .await
            .with_context(|| {
                format!(
                    "Upgrade of {} failed or is unconfirmed; inspect TrueNAS jobs",
                    application.id
                )
            })?;
        debug!(
            "Upgrade RPC completed; verifying state for app {:?}",
            application.id
        );
        let health_check_deadline =
            Instant::now() + Duration::from_secs(updater_config.health_timeout_seconds);
        loop {
            if Instant::now() >= health_check_deadline {
                bail!(
                    "{} did not return to RUNNING; inspect TrueNAS",
                    application.id
                );
            }
            let remaining_health_check_time =
                health_check_deadline.saturating_duration_since(Instant::now());
            let is_application_running = truenas_client
                .fetch_installed_apps(rpc_timeout.min(remaining_health_check_time))
                .await?
                .iter()
                .any(|current_application| {
                    current_application.id == application.id
                        && current_application.state == "RUNNING"
                });
            debug!(
                "Health check app {:?}: running={} remaining_s={}",
                application.id,
                is_application_running,
                remaining_health_check_time.as_secs()
            );
            if is_application_running {
                break;
            }
            sleep(
                Duration::from_secs(2)
                    .min(health_check_deadline.saturating_duration_since(Instant::now())),
            )
            .await;
        }
        info!("{} updated; state RUNNING", application.id);
        updated_app_count += 1;
    }
    info!("Summary: updated={updated_app_count} planned={planned_upgrade_count} deferred={deferred_app_count} skipped={skipped_app_count}");
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run_app_updater(CliArguments::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(updater_error) => {
            // Configuration errors can occur before logging is initialized.
            if log::log_enabled!(log::Level::Error) {
                error!("{updater_error:#}");
            } else {
                eprintln!("ERROR: {updater_error:#}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn debug_logging_is_optional_and_disabled_by_default() {
        let example_config = include_str!("../config.example.toml");
        let default_config: UpdaterConfig = toml::from_str(example_config).unwrap();
        assert!(!default_config.debug_logging);

        let previous_config = example_config.replace("debug_logging = false\n", "");
        let previous_config: UpdaterConfig = toml::from_str(&previous_config).unwrap();
        assert!(!previous_config.debug_logging);

        let verbose_config =
            example_config.replace("debug_logging = false", "debug_logging = true");
        let verbose_config: UpdaterConfig = toml::from_str(&verbose_config).unwrap();
        assert!(verbose_config.debug_logging);
    }

    #[test]
    fn debug_cli_flag_enables_verbose_logging_for_one_run() {
        let cli_arguments =
            CliArguments::try_parse_from(["updater", "--debug", "--dry-run"]).unwrap();
        assert!(cli_arguments.debug);
        assert!(!cli_arguments.apply);
    }

    #[test]
    fn plex_session_count_handles_idle_paused_and_invalid_responses() {
        assert_eq!(
            MediaServerType::Plex
                .parse_active_playback_session_count(&json!({"MediaContainer":{"size":0}}))
                .unwrap(),
            0
        );
        assert_eq!(
            MediaServerType::Plex
                .parse_active_playback_session_count(
                    &json!({"MediaContainer":{"size":1,"Metadata":[{"Player":{"state":"paused"}}]}})
                )
                .unwrap(),
            1
        );
        assert!(MediaServerType::Plex
            .parse_active_playback_session_count(
                &json!({"MediaContainer":{"size":0,"Metadata":[{}]}})
            )
            .is_err());
        assert!(MediaServerType::Plex
            .parse_active_playback_session_count(&json!({}))
            .is_err());
    }

    #[test]
    fn jellyfin_session_count_includes_paused_and_playing_but_excludes_idle_clients() {
        assert_eq!(MediaServerType::Jellyfin.parse_active_playback_session_count(&json!([
            {"Id":"a"}, {"Id":"b","NowPlayingItem":{"Id":"film"},"PlayState":{"IsPaused":true}},
            {"Id":"c","NowPlayingItem":{"Id":"show"}}
        ])).unwrap(), 2);
        assert_eq!(
            MediaServerType::Jellyfin
                .parse_active_playback_session_count(&json!([]))
                .unwrap(),
            0
        );
        assert!(MediaServerType::Jellyfin
            .parse_active_playback_session_count(&json!([{}]))
            .is_err());
        assert!(MediaServerType::Jellyfin
            .parse_active_playback_session_count(&json!({"error":"unauthorized"}))
            .is_err());
    }
}
