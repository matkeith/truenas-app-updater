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
    #[serde(default)]
    allow_catalog_upgrades: bool,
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

fn uses_plaintext_network_http(address: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(address) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    if url.scheme() != "http" || host.eq_ignore_ascii_case("localhost") {
        return false;
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    !host
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback())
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
    for (service, config) in [
        ("Plex", &updater_config.plex),
        ("Jellyfin", &updater_config.jellyfin),
    ] {
        if uses_plaintext_network_http(&config.url) {
            warn!(
                "{service} uses unencrypted HTTP. Anyone who can intercept playback checks can read the token. Use HTTPS or a local tunnel."
            );
        }
    }
    debug!(
        "Configuration validated: allowlisted_apps={} shared_dependencies={} allow_catalog_upgrades={} http_timeout_s={} rpc_timeout_s={} job_timeout_s={} health_timeout_s={}",
        updater_config.allowlist.len(),
        updater_config.shared_playback_dependencies.len(),
        updater_config.allow_catalog_upgrades,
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

    let _execution_lock = acquire_execution_lock(&config_path)?;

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

    run_upgrade_workflow(
        &updater_config,
        &http_client,
        &mut truenas_client,
        installed_apps,
        cli_arguments.apply,
    )
    .await
}

fn acquire_execution_lock(config_path: &Path) -> Result<fs::File> {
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

    Ok(execution_lock)
}

fn schedule_shared_dependencies_last(
    applications: &mut [truenas::TrueNasApplication],
    shared_dependencies: &[String],
) {
    // Stable sorting preserves TrueNAS order within each group.
    applications.sort_by_key(|application| shared_dependencies.contains(&application.id));
}

async fn run_upgrade_workflow<Transport>(
    updater_config: &UpdaterConfig,
    http_client: &reqwest::Client,
    truenas_client: &mut truenas::TrueNasApiClient<Transport>,
    mut installed_apps: Vec<truenas::TrueNasApplication>,
    apply: bool,
) -> Result<()>
where
    Transport: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let rpc_timeout = Duration::from_secs(updater_config.rpc_timeout_seconds);
    info!(
        "{}",
        if apply {
            "LIVE update mode"
        } else {
            "DRY RUN (no changes)"
        }
    );
    let mut updated_app_count = 0;
    let mut planned_upgrade_count = 0;
    let mut deferred_app_count = 0;
    let mut skipped_app_count = 0;
    schedule_shared_dependencies_last(
        &mut installed_apps,
        &updater_config.shared_playback_dependencies,
    );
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
        if !upgrade_candidate.custom_app && !updater_config.allow_catalog_upgrades {
            info!(
                "Skipping {}: catalog application upgrades disabled",
                upgrade_candidate.id
            );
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
        if !application.custom_app && !updater_config.allow_catalog_upgrades {
            info!(
                "Skipping {}: catalog application upgrades disabled after refresh",
                application.id
            );
            skipped_app_count += 1;
            continue;
        }
        if !is_app_upgrade_safe_for_playback(updater_config, http_client, &application).await {
            info!(
                "Deferring {}: active or unverified playback",
                application.id
            );
            deferred_app_count += 1;
            continue;
        }
        let (rpc_method, _) = application.build_upgrade_request(updater_config.snapshot_hostpaths);
        if !apply {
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
                rpc_timeout,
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
    fn plaintext_warning_applies_only_to_nonlocal_http() {
        for url in [
            "http://192.168.1.21:32400",
            "http://[fd00::1]:8096",
            "http://media.local",
            "http://localhost.example.org",
        ] {
            assert!(uses_plaintext_network_http(url));
        }
        for url in [
            "https://media.local",
            "http://localhost:8096",
            "http://127.0.0.1:32400",
            "http://127.0.0.2",
            "http://[::1]:8096",
        ] {
            assert!(!uses_plaintext_network_http(url));
        }
    }

    fn ordered_ids(dependencies: &[&str]) -> Vec<String> {
        let mut apps = ["proxy", "plex", "gateway", "jellyfin"].map(|id| {
            truenas::TrueNasApplication {
                id: id.into(),
                name: "display name".into(),
                state: "RUNNING".into(),
                custom_app: true,
                upgrade_available: true,
                image_updates_available: false,
                action_required: false,
            }
        });
        let ids: Vec<String> = dependencies.iter().map(|id| id.to_string()).collect();
        schedule_shared_dependencies_last(&mut apps, &ids);
        apps.map(|app| app.id).into()
    }

    #[test]
    fn configured_dependencies_follow_regular_apps_in_stable_order() {
        assert_eq!(
            ordered_ids(&["gateway", "proxy"]),
            ["plex", "jellyfin", "proxy", "gateway"]
        );
        assert_eq!(
            ordered_ids(&["proxy"]),
            ["plex", "gateway", "jellyfin", "proxy"]
        );
    }

    #[test]
    fn empty_or_unmatched_dependencies_preserve_order() {
        let original = ["proxy", "plex", "gateway", "jellyfin"];
        assert_eq!(ordered_ids(&[]), original);
        assert_eq!(ordered_ids(&["missing"]), original);
    }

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
    fn catalog_upgrades_require_explicit_opt_in() {
        let example_config = include_str!("../config.example.toml");
        let default_config: UpdaterConfig = toml::from_str(example_config).unwrap();
        assert!(!default_config.allow_catalog_upgrades);

        let previous_config = example_config.replace("allow_catalog_upgrades = false\n", "");
        let previous_config: UpdaterConfig = toml::from_str(&previous_config).unwrap();
        assert!(!previous_config.allow_catalog_upgrades);

        let opted_in_config = example_config.replace(
            "allow_catalog_upgrades = false",
            "allow_catalog_upgrades = true",
        );
        let opted_in_config: UpdaterConfig = toml::from_str(&opted_in_config).unwrap();
        assert!(opted_in_config.allow_catalog_upgrades);

        let invalid_config = example_config.replace(
            "allow_catalog_upgrades = false",
            "allow_catalog_upgrades = 1",
        );
        assert!(toml::from_str::<UpdaterConfig>(&invalid_config).is_err());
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

#[cfg(test)]
mod playback_protection_tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        task::JoinHandle,
        time::timeout,
    };

    #[derive(Clone, Copy, Debug)]
    enum MockPlayback {
        Idle,
        Playing,
        Paused,
        Disconnect,
        Unauthorized,
        InvalidJson,
        InvalidSchema,
    }

    struct MockMediaServer {
        url: String,
        request_received: Arc<AtomicBool>,
        task: JoinHandle<()>,
    }

    impl MockMediaServer {
        async fn start(server_type: MediaServerType, playback: MockPlayback) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let request_received = Arc::new(AtomicBool::new(false));
            let received = Arc::clone(&request_received);
            let task = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                received.store(true, Ordering::SeqCst);
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let bytes_read = stream.read(&mut buffer).await.unwrap();
                    assert!(bytes_read > 0);
                    request.extend_from_slice(&buffer[..bytes_read]);
                    assert!(request.len() <= 16 * 1024);
                }
                let request = std::str::from_utf8(&request).unwrap();
                let (expected_path, expected_authentication) = match server_type {
                    MediaServerType::Plex => (
                        "GET /media/status/sessions HTTP/1.1",
                        "x-plex-token: testtoken",
                    ),
                    MediaServerType::Jellyfin => (
                        "GET /media/Sessions HTTP/1.1",
                        "authorization: MediaBrowser Token=\"testtoken\"",
                    ),
                };
                assert_eq!(request.lines().next(), Some(expected_path));
                assert!(request
                    .lines()
                    .any(|line| line.eq_ignore_ascii_case(expected_authentication)));

                if matches!(playback, MockPlayback::Disconnect) {
                    return;
                }
                let status = if matches!(playback, MockPlayback::Unauthorized) {
                    "401 Unauthorized"
                } else {
                    "200 OK"
                };
                let body = match (server_type, playback) {
                    (_, MockPlayback::InvalidJson) => "not JSON",
                    (_, MockPlayback::InvalidSchema) => "{}",
                    (MediaServerType::Plex, MockPlayback::Playing) => {
                        r#"{"MediaContainer":{"size":1,"Metadata":[{"Player":{"state":"playing"}}]}}"#
                    }
                    (MediaServerType::Plex, MockPlayback::Paused) => {
                        r#"{"MediaContainer":{"size":1,"Metadata":[{"Player":{"state":"paused"}}]}}"#
                    }
                    (MediaServerType::Plex, _) => r#"{"MediaContainer":{"size":0}}"#,
                    (MediaServerType::Jellyfin, MockPlayback::Playing) => {
                        r#"[{"Id":"session","NowPlayingItem":{"Id":"film"},"PlayState":{"IsPaused":false}}]"#
                    }
                    (MediaServerType::Jellyfin, MockPlayback::Paused) => {
                        r#"[{"Id":"session","NowPlayingItem":{"Id":"film"},"PlayState":{"IsPaused":true}}]"#
                    }
                    (MediaServerType::Jellyfin, _) => "[]",
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });
            Self {
                url: format!("http://{address}/media/"),
                request_received,
                task,
            }
        }

        async fn assert_requested(self, expected: bool) {
            if expected {
                timeout(Duration::from_secs(5), self.task)
                    .await
                    .expect("Expected a request to the mock media server")
                    .expect("Mock media server failed");
            } else {
                assert!(!self.request_received.load(Ordering::SeqCst));
                self.task.abort();
            }
        }
    }

    async fn assert_playback_decision(
        app_id: &str,
        plex_playback: MockPlayback,
        jellyfin_playback: MockPlayback,
        expected_safe: bool,
        expected_requests: (bool, bool),
    ) {
        let plex_server = MockMediaServer::start(MediaServerType::Plex, plex_playback).await;
        let jellyfin_server =
            MockMediaServer::start(MediaServerType::Jellyfin, jellyfin_playback).await;
        let mut config: UpdaterConfig =
            toml::from_str(include_str!("../config.example.toml")).unwrap();
        config.plex.app = "plex-custom".into();
        config.plex.url = plex_server.url.clone();
        config.plex.token = "testtoken".into();
        config.jellyfin.app = "jellyfin-custom".into();
        config.jellyfin.url = jellyfin_server.url.clone();
        config.jellyfin.token = "testtoken".into();
        config.shared_playback_dependencies = vec!["shared-proxy".into()];
        let application = truenas::TrueNasApplication {
            id: app_id.into(),
            name: app_id.into(),
            state: "RUNNING".into(),
            custom_app: true,
            upgrade_available: true,
            image_updates_available: true,
            action_required: false,
        };
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let is_safe = is_app_upgrade_safe_for_playback(&config, &client, &application).await;
        assert_eq!(
            is_safe, expected_safe,
            "{app_id}: Plex {plex_playback:?}, Jellyfin {jellyfin_playback:?}"
        );
        plex_server.assert_requested(expected_requests.0).await;
        jellyfin_server.assert_requested(expected_requests.1).await;
    }

    #[tokio::test]
    async fn shared_dependency_requires_both_servers_to_be_verified_idle() {
        use MockPlayback::*;
        for (plex, jellyfin, safe, requests) in [
            (Idle, Idle, true, (true, true)),
            (Playing, Idle, false, (true, false)),
            (Paused, Idle, false, (true, false)),
            (Idle, Playing, false, (true, true)),
            (Idle, Paused, false, (true, true)),
            (Playing, Playing, false, (true, false)),
            (Disconnect, Idle, false, (true, false)),
            (Idle, Disconnect, false, (true, true)),
            (Unauthorized, Idle, false, (true, false)),
            (Idle, Unauthorized, false, (true, true)),
            (InvalidJson, Idle, false, (true, false)),
            (Idle, InvalidJson, false, (true, true)),
            (InvalidSchema, Idle, false, (true, false)),
            (Idle, InvalidSchema, false, (true, true)),
        ] {
            assert_playback_decision("shared-proxy", plex, jellyfin, safe, requests).await;
        }
    }

    #[tokio::test]
    async fn plex_upgrade_depends_only_on_plex_playback() {
        use MockPlayback::*;
        for app_id in ["plex-custom", "plex"] {
            assert_playback_decision(app_id, Idle, Playing, true, (true, false)).await;
            for playback in [
                Playing,
                Paused,
                Disconnect,
                Unauthorized,
                InvalidJson,
                InvalidSchema,
            ] {
                assert_playback_decision(app_id, playback, Idle, false, (true, false)).await;
            }
        }
    }

    #[tokio::test]
    async fn jellyfin_upgrade_depends_only_on_jellyfin_playback() {
        use MockPlayback::*;
        for app_id in ["jellyfin-custom", "jellyfin"] {
            assert_playback_decision(app_id, Playing, Idle, true, (false, true)).await;
            for playback in [
                Playing,
                Paused,
                Disconnect,
                Unauthorized,
                InvalidJson,
                InvalidSchema,
            ] {
                assert_playback_decision(app_id, Idle, playback, false, (false, true)).await;
            }
        }
    }

    #[tokio::test]
    async fn unrelated_application_does_not_require_media_server_access() {
        use MockPlayback::*;
        for (plex, jellyfin) in [(Playing, Playing), (Disconnect, Disconnect)] {
            assert_playback_decision("unrelated-app", plex, jellyfin, true, (false, false)).await;
        }
    }
}
