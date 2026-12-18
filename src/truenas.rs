use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use log::{debug, info};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    time::{timeout, Instant},
};
use tokio_tungstenite::{
    client_async_tls_with_config, connect_async, tungstenite::Message, MaybeTlsStream,
    WebSocketStream,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrueNasConnectionConfig {
    pub url: String,
    /// Optional TCP destination; the URL hostname still controls TLS SNI and certificate verification.
    #[serde(default)]
    pub connect_address: Option<IpAddr>,
    pub username: String,
    pub api_key: String,
}

#[derive(Deserialize, Debug)]
pub struct TrueNasApplication {
    pub id: String,
    pub name: String,
    pub state: String,
    pub custom_app: bool,
    pub upgrade_available: bool,
    pub image_updates_available: bool,
    pub action_required: bool,
}

impl TrueNasApplication {
    pub fn is_eligible_for_upgrade(&self) -> bool {
        self.state == "RUNNING"
            && !self.action_required
            && (self.upgrade_available || self.image_updates_available)
    }

    pub fn build_upgrade_request(&self, snapshot_hostpaths: bool) -> (&'static str, Value) {
        if self.custom_app || !self.upgrade_available {
            ("app.pull_images", json!([self.id, {"redeploy": true}]))
        } else {
            (
                "app.upgrade",
                json!([self.id, {"app_version": "latest", "snapshot_hostpaths": snapshot_hostpaths}]),
            )
        }
    }
}

pub struct TrueNasApiClient<Transport = MaybeTlsStream<TcpStream>> {
    websocket_connection: WebSocketStream<Transport>,
    next_request_id: u64,
}

const API_PATH: &str = "/api/v27.0.0";

fn validate_api_endpoint_url(endpoint_url: &str) -> Result<()> {
    let parsed_endpoint_url =
        reqwest::Url::parse(endpoint_url).map_err(|_| anyhow!("Invalid TrueNAS URL"))?;
    if parsed_endpoint_url.scheme() != "wss"
        || parsed_endpoint_url.host_str().is_none()
        || !parsed_endpoint_url.username().is_empty()
        || parsed_endpoint_url.password().is_some()
        || parsed_endpoint_url.query().is_some()
        || parsed_endpoint_url.fragment().is_some()
    {
        bail!("TrueNAS requires a wss:// URL without embedded credentials");
    }
    if parsed_endpoint_url.path() != API_PATH {
        bail!("Unsupported TrueNAS API endpoint; use {API_PATH} (no automatic version fallback)");
    }
    Ok(())
}

impl TrueNasApiClient {
    pub async fn connect_and_authenticate(
        connection_config: &TrueNasConnectionConfig,
        request_timeout: Duration,
    ) -> Result<Self> {
        validate_api_endpoint_url(&connection_config.url)?;
        debug!("Validated TrueNAS WSS endpoint and pinned API path {API_PATH}");
        if connection_config.username.trim().is_empty()
            || connection_config.api_key.trim().is_empty()
            || connection_config.api_key == "REPLACE_ME"
        {
            bail!("Configure the TrueNAS username and API key first");
        }
        // The rustls native roots feature validates the certificate and hostname.
        let connection_started = Instant::now();
        debug!(
            "Opening TrueNAS WebSocket; timeout_s={}",
            request_timeout.as_secs()
        );
        let websocket_connection = timeout(request_timeout, async {
            if let Some(connection_ip) = connection_config.connect_address {
                // Connect to the requested IP, but give tungstenite the original URL.
                // rustls then uses that URL's hostname for SNI and certificate validation.
                let endpoint = reqwest::Url::parse(&connection_config.url)
                    .map_err(|_| anyhow!("Invalid TrueNAS URL"))?;
                let port = endpoint
                    .port_or_known_default()
                    .context("Missing TrueNAS WebSocket port")?;
                let socket_address = SocketAddr::new(connection_ip, port);
                debug!("Using configured TrueNAS TCP address override");
                let tcp_stream = TcpStream::connect(socket_address)
                    .await
                    .map_err(|_| anyhow!("TrueNAS TCP connection failed"))?;
                let (websocket, _) = client_async_tls_with_config(
                    connection_config.url.as_str(),
                    tcp_stream,
                    None,
                    None,
                )
                .await
                .map_err(|_| anyhow!("TrueNAS TLS/WebSocket handshake failed"))?;
                Ok::<_, anyhow::Error>(websocket)
            } else {
                let (websocket, _) = connect_async(connection_config.url.as_str())
                    .await
                    .map_err(|_| anyhow!("TrueNAS WebSocket connection failed"))?;
                Ok(websocket)
            }
        })
        .await
        .map_err(|_| anyhow!("TrueNAS connection timed out"))??;
        debug!(
            "TrueNAS TLS/WebSocket handshake completed; elapsed_ms={}",
            connection_started.elapsed().as_millis()
        );
        let mut truenas_client = Self {
            websocket_connection,
            next_request_id: 0,
        };
        let authentication_result = truenas_client
            .send_rpc_request_and_wait_for_response(
                "auth.login_ex",
                json!([{
                    "mechanism": "API_KEY_PLAIN",
                    "username": connection_config.username,
                    "api_key": connection_config.api_key,
                    "login_options": {"user_info": false, "reconnect_token": false}
                }]),
                request_timeout,
            )
            .await?;
        if authentication_result["response_type"].as_str() != Some("SUCCESS") {
            bail!(
                "TrueNAS authentication rejected; check account, API key and authentication policy"
            );
        }
        info!("TrueNAS WebSocket authenticated successfully");
        Ok(truenas_client)
    }
}

impl<Transport> TrueNasApiClient<Transport>
where
    Transport: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    pub async fn send_rpc_request_and_wait_for_response(
        &mut self,
        rpc_method: &str,
        rpc_parameters: Value,
        request_timeout: Duration,
    ) -> Result<Value> {
        self.next_request_id += 1;
        let request_id = self.next_request_id;
        let rpc_request = json!({"jsonrpc": "2.0", "id": request_id, "method": rpc_method, "params": rpc_parameters});
        // Never print requests, parameters, payloads or raw response errors.
        let request_started = Instant::now();
        debug!(
            "RPC request id={request_id} method={rpc_method} timeout_s={}",
            request_timeout.as_secs()
        );
        timeout(request_timeout, async {
            self.websocket_connection
                .send(Message::Text(rpc_request.to_string().into()))
                .await
                .map_err(|_| anyhow!("WebSocket send failed"))?;
            while let Some(websocket_frame) = self.websocket_connection.next().await {
                match websocket_frame.map_err(|_| anyhow!("WebSocket receive failed"))? {
                    Message::Text(response_text) => {
                        let rpc_response: Value = serde_json::from_str(response_text.as_ref())
                            .map_err(|_| anyhow!("Invalid JSON-RPC response"))?;
                        if rpc_response.get("id") != Some(&json!(request_id)) {
                            // Includes asynchronous job progress notifications.
                            debug!("RPC id={request_id}: ignoring unrelated message");
                            continue;
                        }
                        if rpc_response["jsonrpc"].as_str() != Some("2.0") {
                            bail!("Invalid JSON-RPC version");
                        }
                        if let Some(rpc_error) = rpc_response.get("error") {
                            bail!(
                                "TrueNAS {rpc_method} failed (RPC code {})",
                                rpc_error["code"].as_i64().unwrap_or(-1)
                            );
                        }
                        debug!(
                            "RPC response id={request_id} method={rpc_method} elapsed_ms={}",
                            request_started.elapsed().as_millis()
                        );
                        return rpc_response
                            .get("result")
                            .cloned()
                            .context("Missing RPC result");
                    }
                    Message::Ping(_) => {
                        // Tungstenite queues the automatic Pong; flush it promptly.
                        self.websocket_connection
                            .flush()
                            .await
                            .map_err(|_| anyhow!("WebSocket pong failed"))?;
                    }
                    Message::Close(_) => bail!("TrueNAS closed the connection"),
                    _ => {}
                }
            }
            bail!("TrueNAS connection ended before a response")
        })
        .await
        .map_err(|_| {
            anyhow!("TrueNAS {rpc_method} timed out; a submitted job may still be running")
        })?
    }

    pub async fn fetch_installed_apps(
        &mut self,
        request_timeout: Duration,
    ) -> Result<Vec<TrueNasApplication>> {
        let rpc_result = self
            .send_rpc_request_and_wait_for_response("app.query", json!([]), request_timeout)
            .await?;
        serde_json::from_value(rpc_result)
            .map_err(|_| anyhow!("Unexpected app.query response schema"))
    }

    pub async fn upgrade_app_and_wait_for_completion(
        &mut self,
        application: &TrueNasApplication,
        snapshot_hostpaths: bool,
        rpc_timeout: Duration,
        job_timeout: Duration,
    ) -> Result<()> {
        let (rpc_method, rpc_parameters) = application.build_upgrade_request(snapshot_hostpaths);
        let job_deadline = Instant::now() + job_timeout;
        let request_id = self.next_request_id + 1;
        // The default job-ID response is an acknowledgement, not job completion.
        let submission_result = self
            .send_rpc_request_and_wait_for_response(
                rpc_method,
                rpc_parameters,
                rpc_timeout.min(job_timeout),
            )
            .await?;
        let job_id = submission_result
            .as_u64()
            .filter(|id| *id > 0)
            .context("Unexpected upgrade acknowledgement; expected a positive job ID")?;
        info!("{}: submitted TrueNAS job {job_id}", application.id);
        let job_result = self
            .wait_for_upgrade_job(job_id, request_id, rpc_method, rpc_timeout, job_deadline)
            .await?;
        match rpc_method {
            "app.pull_images" if job_result.is_null() => Ok(()),
            "app.upgrade" if job_result["id"].as_str() == Some(application.id.as_str()) => Ok(()),
            _ => bail!("Unexpected completed job result; inspect TrueNAS job {job_id}"),
        }
    }

    async fn wait_for_upgrade_job(
        &mut self,
        job_id: u64,
        submission_request_id: u64,
        rpc_method: &str,
        rpc_timeout: Duration,
        job_deadline: Instant,
    ) -> Result<Value> {
        loop {
            let remaining_time = job_deadline.saturating_duration_since(Instant::now());
            if remaining_time.is_zero() {
                bail!("TrueNAS job {job_id} timed out; it may still be running");
            }
            // Limit returned fields and never log raw job contents or errors.
            let jobs = self
                .send_rpc_request_and_wait_for_response(
                    "core.get_jobs",
                    json!([[["id", "=", job_id]], {
                        "select": ["id", "message_ids", "method", "state", "result", "error"]
                    }]),
                    rpc_timeout.min(remaining_time),
                )
                .await
                .with_context(|| format!("Cannot verify TrueNAS job {job_id}"))?;
            let matching_jobs = jobs
                .as_array()
                .filter(|entries| entries.len() == 1)
                .with_context(|| format!("Expected exactly one record for TrueNAS job {job_id}"))?;
            let job = &matching_jobs[0];
            if job["id"].as_u64() != Some(job_id)
                || job["method"].as_str() != Some(rpc_method)
                || !job["message_ids"]
                    .as_array()
                    .is_some_and(|ids| ids.contains(&json!(submission_request_id)))
            {
                bail!("TrueNAS job {job_id} does not match the submitted upgrade");
            }
            match job["state"].as_str() {
                Some("WAITING" | "RUNNING") => {
                    debug!("TrueNAS job {job_id}: state={}", job["state"]);
                }
                Some("SUCCESS") => {
                    if job.get("error") != Some(&Value::Null) {
                        bail!("TrueNAS job {job_id} reported an unexpected error on success");
                    }
                    let result = job
                        .get("result")
                        .cloned()
                        .with_context(|| format!("TrueNAS job {job_id} has no result"))?;
                    info!("TrueNAS job {job_id}: SUCCESS");
                    return Ok(result);
                }
                Some("FAILED") => bail!("TrueNAS job {job_id}: FAILED; inspect TrueNAS Jobs"),
                Some("ABORTED") => bail!("TrueNAS job {job_id}: ABORTED; inspect TrueNAS Jobs"),
                _ => bail!("TrueNAS job {job_id} returned an unknown state"),
            }
            tokio::time::sleep(
                Duration::from_secs(2).min(job_deadline.saturating_duration_since(Instant::now())),
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    #[test]
    fn api_endpoint_requires_tls_and_supported_version_without_credentials() {
        assert!(validate_api_endpoint_url("wss://nas.example/api/v27.0.0").is_ok());
        assert!(validate_api_endpoint_url("wss://nas.example:443/api/v27.0.0").is_ok());
        assert!(validate_api_endpoint_url("wss://nas.example/api/current").is_err());
        assert!(validate_api_endpoint_url("wss://nas.example/api/v27.1.0").is_err());
        assert!(validate_api_endpoint_url("wss://nas.example/api/v28.0.0").is_err());
        assert!(validate_api_endpoint_url("ws://nas.example/api/v27.0.0").is_err());
        assert!(validate_api_endpoint_url("wss://user:secret@nas.example/api/v27.0.0").is_err());
        assert!(validate_api_endpoint_url("wss://nas.example/api/v27.0.0?token=secret").is_err());
    }

    #[test]
    fn tcp_override_accepts_ipv4_ipv6_and_remains_optional() {
        fn parse_config(extra: &str) -> Result<TrueNasConnectionConfig, toml::de::Error> {
            toml::from_str(&format!(
                "url = \"wss://truenas.example:8443/api/v27.0.0\"\\nusername = \"updater\"\\napi_key = \"test-key\"\\n{extra}"
            ).replace("\\n", "\n"))
        }

        assert_eq!(parse_config("").unwrap().connect_address, None);
        assert_eq!(
            parse_config("connect_address = \"192.168.1.21\"")
                .unwrap()
                .connect_address,
            Some("192.168.1.21".parse().unwrap())
        );
        assert_eq!(
            parse_config("connect_address = \"::1\"")
                .unwrap()
                .connect_address,
            Some("::1".parse().unwrap())
        );
        assert!(parse_config("connect_address = \"not-an-ip\"").is_err());
        assert!(parse_config("connect_address = \"truenas.example\"").is_err());
    }

    #[test]
    fn override_preserves_original_hostname_and_configured_port() {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;

        let url = "wss://truenas.example:8443/api/v27.0.0";
        validate_api_endpoint_url(url).unwrap();
        let request = url.into_client_request().unwrap();
        assert_eq!(request.uri().host(), Some("truenas.example"));
        assert_eq!(request.uri().port_u16(), Some(8443));
        let endpoint = reqwest::Url::parse(url).unwrap();
        let address = SocketAddr::new(
            "192.168.1.21".parse().unwrap(),
            endpoint.port_or_known_default().unwrap(),
        );
        assert_eq!(address.to_string(), "192.168.1.21:8443");
        // The TCP destination is deliberately separate from the original WSS URI.
        assert_eq!(request.uri().to_string(), url);
    }

    #[test]
    fn selects_upgrade_method_and_checks_app_eligibility() {
        let mut application = TrueNasApplication {
            id: "plex".into(),
            name: "plex".into(),
            state: "RUNNING".into(),
            custom_app: true,
            upgrade_available: true,
            image_updates_available: true,
            action_required: false,
        };
        assert_eq!(application.build_upgrade_request(true).0, "app.pull_images");
        application.custom_app = false;
        assert_eq!(application.build_upgrade_request(true).0, "app.upgrade");
        assert!(application.is_eligible_for_upgrade());
        application.action_required = true;
        assert!(!application.is_eligible_for_upgrade());
    }

    #[tokio::test]
    async fn rpc_request_ignores_notifications_and_waits_for_matching_response() {
        let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_server_address = mock_listener.local_addr().unwrap();
        let mock_server_task = tokio::spawn(async move {
            let (tcp_stream, _) = mock_listener.accept().await.unwrap();
            let mut websocket_connection = accept_async(tcp_stream).await.unwrap();
            let request_text = websocket_connection
                .next()
                .await
                .unwrap()
                .unwrap()
                .into_text()
                .unwrap();
            let rpc_request: Value = serde_json::from_str(request_text.as_ref()).unwrap();
            assert_eq!(rpc_request["method"], "app.pull_images");
            for mock_response in [
                json!({"jsonrpc":"2.0","method":"collection_update","params":{"msg":"added"}}),
                json!({"jsonrpc":"2.0","id":999,"result":false}),
                json!({"jsonrpc":"2.0","id":rpc_request["id"],"result":2569}),
            ] {
                websocket_connection
                    .send(Message::Text(mock_response.to_string().into()))
                    .await
                    .unwrap();
            }
        });
        // Local mock only; production connect_and_authenticate() enforces WSS.
        let (websocket_connection, _) = connect_async(format!("ws://{mock_server_address}"))
            .await
            .unwrap();
        let mut truenas_client = TrueNasApiClient {
            websocket_connection,
            next_request_id: 0,
        };
        let rpc_result = truenas_client
            .send_rpc_request_and_wait_for_response(
                "app.pull_images",
                json!(["plex",{"redeploy":true}]),
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert_eq!(rpc_result, json!(2569));
        mock_server_task.await.unwrap();
    }
}

#[cfg(test)]
mod workflow_tests {
    use super::*;
    use crate::{acquire_execution_lock, run_upgrade_workflow, CliArguments, UpdaterConfig};
    use clap::Parser;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    struct RpcStep {
        method: &'static str,
        parameters: Value,
        response: Option<Value>,
    }

    impl RpcStep {
        fn query(applications: Value) -> Self {
            Self {
                method: "app.query",
                parameters: json!([]),
                response: Some(json!({"result": applications})),
            }
        }

        fn pull_images(app_id: &str, response: Option<Value>) -> Self {
            Self {
                method: "app.pull_images",
                parameters: json!([app_id, {"redeploy": true}]),
                response,
            }
        }

        fn catalog_upgrade(app_id: &str) -> Self {
            Self {
                method: "app.upgrade",
                parameters: json!([app_id, {"app_version": "latest", "snapshot_hostpaths": true}]),
                response: Some(json!({"result": 2569})),
            }
        }

        fn job(method: &str, state: &str, result: Value) -> Self {
            Self {
                method: "core.get_jobs",
                parameters: json!([[["id", "=", 2569]], {
                    "select": ["id", "message_ids", "method", "state", "result", "error"]
                }]),
                response: Some(json!({"result": [{
                    "id": 2569, "message_ids": [], "method": method,
                    "state": state, "result": result, "error": null
                }]})),
            }
        }
    }

    fn application(app_id: &str) -> Value {
        json!({
            "id": app_id,
            "name": app_id,
            "state": "RUNNING",
            "custom_app": true,
            "upgrade_available": true,
            "image_updates_available": true,
            "action_required": false
        })
    }

    async fn run_mock_workflow(
        initial_apps: Value,
        allowlist: &[&str],
        apply: bool,
        steps: Vec<RpcStep>,
        health_timeout_seconds: u64,
    ) -> Result<()> {
        run_mock_workflow_with_catalog_policy(
            initial_apps,
            allowlist,
            apply,
            steps,
            health_timeout_seconds,
            false,
        )
        .await
    }

    async fn run_mock_workflow_with_catalog_policy(
        initial_apps: Value,
        allowlist: &[&str],
        apply: bool,
        steps: Vec<RpcStep>,
        health_timeout_seconds: u64,
        allow_catalog_upgrades: bool,
    ) -> Result<()> {
        run_configured_workflow(
            initial_apps,
            allowlist,
            apply,
            steps,
            health_timeout_seconds,
            |config| config.allow_catalog_upgrades = allow_catalog_upgrades,
        )
        .await
    }

    async fn run_configured_workflow(
        initial_apps: Value,
        allowlist: &[&str],
        apply: bool,
        steps: Vec<RpcStep>,
        health_timeout_seconds: u64,
        configure: impl FnOnce(&mut UpdaterConfig),
    ) -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mock_server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut websocket = accept_async(stream).await.unwrap();
            let mut upgrade_request_id = Value::Null;
            for step in std::iter::once(RpcStep::query(initial_apps)).chain(steps) {
                let request = websocket
                    .next()
                    .await
                    .unwrap()
                    .unwrap()
                    .into_text()
                    .unwrap();
                let request: Value = serde_json::from_str(request.as_ref()).unwrap();
                assert_eq!(request["method"], step.method, "Unexpected RPC method");
                assert_eq!(
                    request["params"], step.parameters,
                    "Unexpected RPC parameters"
                );
                assert_eq!(request["jsonrpc"], "2.0");
                if matches!(step.method, "app.pull_images" | "app.upgrade") {
                    upgrade_request_id = request["id"].clone();
                }
                if let Some(mut response) = step.response {
                    if response["disconnect"] == json!(true) {
                        websocket.close(None).await.unwrap();
                        return;
                    }
                    if step.method == "core.get_jobs" {
                        if let Some(job) = response["result"].get_mut(0) {
                            if job["message_ids"] == json!([]) {
                                job["message_ids"] = json!([upgrade_request_id]);
                            }
                        }
                    }
                    response["jsonrpc"] = json!("2.0");
                    response["id"] = request["id"].clone();
                    websocket
                        .send(Message::Text(response.to_string().into()))
                        .await
                        .unwrap();
                }
            }
            // A dry run or aborted upgrade must not issue any additional RPCs.
            if let Some(Ok(frame)) = websocket.next().await {
                assert!(frame.is_close(), "Unexpected extra RPC: {frame:?}");
            }
        });
        // Only the test transport uses ws://. Production authentication still requires WSS.
        let (websocket_connection, _) = connect_async(format!("ws://{address}")).await.unwrap();
        let mut client = TrueNasApiClient {
            websocket_connection,
            next_request_id: 0,
        };
        let mut config: UpdaterConfig =
            toml::from_str(include_str!("../config.example.toml")).unwrap();
        config.allowlist = allowlist.iter().map(|app| (*app).to_owned()).collect();
        config.rpc_timeout_seconds = 3;
        config.job_timeout_seconds = 8;
        config.health_timeout_seconds = health_timeout_seconds;
        config.snapshot_hostpaths = true;
        configure(&mut config);
        let http_client = reqwest::Client::builder().no_proxy().build().unwrap();
        let installed_apps = client
            .fetch_installed_apps(Duration::from_secs(3))
            .await
            .unwrap();
        let result = timeout(
            Duration::from_secs(15),
            run_upgrade_workflow(&config, &http_client, &mut client, installed_apps, apply),
        )
        .await
        .expect("Upgrade workflow exceeded test deadline");
        drop(client);
        timeout(Duration::from_secs(5), mock_server)
            .await
            .expect("Mock TrueNAS server did not finish")
            .expect("Mock TrueNAS server received unexpected RPCs");
        result
    }

    async fn run_playback_workflow(
        ids: &[&str],
        allowlist: &[&str],
        apply: bool,
        steps: Vec<RpcStep>,
        responses: Vec<(&'static str, &'static str)>,
    ) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let playback = tokio::spawn(async move {
            for (path, body) in responses {
                let (stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert_eq!(line, format!("GET /{path} HTTP/1.1\r\n"));
                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                reader
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
        });
        let apps = Value::Array(ids.iter().map(|id| application(id)).collect());
        run_configured_workflow(apps, allowlist, apply, steps, 3, |config| {
            config.shared_playback_dependencies = vec!["nginx".into()];
            config.plex.token = "testtoken".into();
            config.jellyfin.token = "testtoken".into();
            config.plex.url = format!("http://{address}/");
            config.jellyfin.url = config.plex.url.clone();
        })
        .await
        .unwrap();
        timeout(Duration::from_secs(3), playback)
            .await
            .expect("Missing playback check")
            .unwrap();
    }

    #[tokio::test]
    async fn busy_plex_defers_plex_and_proxy_but_allows_jellyfin_and_unrelated_app() {
        let ids = ["nginx", "plex", "jellyfin", "sonarr"];
        let apps = Value::Array(ids.iter().map(|id| application(id)).collect());
        let playing =
            r#"{"MediaContainer":{"size":1,"Metadata":[{"Player":{"state":"playing"}}]}}"#;
        let mut steps = vec![RpcStep::query(apps.clone())];
        for id in ["jellyfin", "sonarr"] {
            steps.push(RpcStep::query(apps.clone()));
            steps.push(RpcStep::pull_images(id, Some(json!({"result": 2569}))));
            steps.push(RpcStep::job("app.pull_images", "SUCCESS", Value::Null));
            steps.push(RpcStep::query(apps.clone()));
        }
        steps.push(RpcStep::query(apps));
        run_playback_workflow(
            &ids,
            &ids,
            true,
            steps,
            vec![
                ("status/sessions", playing),
                ("Sessions", "[]"),
                ("status/sessions", playing),
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn proxy_checks_playback_again_after_jellyfin_becomes_busy() {
        let ids = ["nginx", "jellyfin"];
        let apps = json!([application("nginx"), application("jellyfin")]);
        let paused = r#"[{"Id":"a","NowPlayingItem":{"Id":"film"},"PlayState":{"IsPaused":true}}]"#;
        for apply in [false, true] {
            let mut steps = vec![RpcStep::query(apps.clone())];
            if apply {
                let result = Some(json!({"result": 2569}));
                steps.push(RpcStep::pull_images("jellyfin", result));
                steps.push(RpcStep::job("app.pull_images", "SUCCESS", Value::Null));
                steps.push(RpcStep::query(apps.clone()));
            }
            steps.push(RpcStep::query(apps.clone()));
            run_playback_workflow(
                &ids,
                &ids,
                apply,
                steps,
                vec![
                    ("Sessions", "[]"),
                    ("status/sessions", r#"{"MediaContainer":{"size":0}}"#),
                    ("Sessions", paused),
                ],
            )
            .await;
        }
    }

    #[tokio::test]
    async fn shared_dependency_membership_does_not_grant_upgrade_permission() {
        run_playback_workflow(&["nginx"], &["sonarr"], true, vec![], vec![]).await;
    }

    #[tokio::test]
    async fn allowlist_excludes_otherwise_eligible_applications_in_live_mode() {
        let allowed = application("allowed-app");
        let excluded = application("allowed-app-extra");
        let apps = json!([excluded, allowed]);
        run_mock_workflow(
            apps.clone(),
            &["allowed-app"],
            true,
            vec![
                RpcStep::query(apps.clone()),
                RpcStep::pull_images("allowed-app", Some(json!({"result": 2569}))),
                RpcStep::job("app.pull_images", "SUCCESS", Value::Null),
                RpcStep::query(apps),
            ],
            3,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn default_and_explicit_dry_run_never_submit_upgrade_rpc_requests() {
        let custom = application("custom-app");
        let mut catalog = application("catalog-app");
        catalog["custom_app"] = json!(false);
        let apps = json!([custom, catalog]);
        for args in [vec!["updater"], vec!["updater", "--dry-run"]] {
            let cli = CliArguments::try_parse_from(args).unwrap();
            assert!(!cli.apply);
            run_mock_workflow_with_catalog_policy(
                apps.clone(),
                &["custom-app", "catalog-app"],
                cli.apply,
                vec![RpcStep::query(apps.clone()), RpcStep::query(apps.clone())],
                3,
                true,
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn disabled_catalog_policy_skips_catalog_and_image_only_updates() {
        let mut catalog = application("catalog-app");
        catalog["custom_app"] = json!(false);
        let mut image_only = application("catalog-image-only");
        image_only["custom_app"] = json!(false);
        image_only["upgrade_available"] = json!(false);
        let apps = json!([catalog, image_only, application("custom-app")]);
        for apply in [false, true] {
            let mut steps = vec![RpcStep::query(apps.clone())];
            if apply {
                steps.extend([
                    RpcStep::pull_images("custom-app", Some(json!({"result": 2569}))),
                    RpcStep::job("app.pull_images", "SUCCESS", Value::Null),
                    RpcStep::query(apps.clone()),
                ]);
            }
            run_mock_workflow(
                apps.clone(),
                &["catalog-app", "catalog-image-only", "custom-app"],
                apply,
                steps,
                3,
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn disabled_catalog_policy_rechecks_refreshed_application_type() {
        let original = application("changed-app");
        let mut catalog = original.clone();
        catalog["custom_app"] = json!(false);
        for apply in [false, true] {
            run_mock_workflow(
                json!([original.clone()]),
                &["changed-app"],
                apply,
                vec![RpcStep::query(json!([catalog.clone()]))],
                3,
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn opted_in_catalog_policy_still_requires_allowlist() {
        let mut catalog = application("catalog-app");
        catalog["custom_app"] = json!(false);
        run_mock_workflow_with_catalog_policy(
            json!([catalog]),
            &["other-app"],
            true,
            vec![],
            3,
            true,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn opted_in_catalog_image_only_update_uses_pull_images() {
        let mut catalog = application("catalog-app");
        catalog["custom_app"] = json!(false);
        catalog["upgrade_available"] = json!(false);
        let apps = json!([catalog]);
        run_mock_workflow_with_catalog_policy(
            apps.clone(),
            &["catalog-app"],
            true,
            vec![
                RpcStep::query(apps.clone()),
                RpcStep::pull_images("catalog-app", Some(json!({"result": 2569}))),
                RpcStep::job("app.pull_images", "SUCCESS", Value::Null),
                RpcStep::query(apps),
            ],
            3,
            true,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn skips_apps_that_become_ineligible_or_disappear_before_upgrade() {
        let original = application("changed-app");
        let mut stopped = original.clone();
        stopped["state"] = json!("STOPPED");
        let mut action_required = original.clone();
        action_required["action_required"] = json!(true);
        let mut no_updates = original.clone();
        no_updates["upgrade_available"] = json!(false);
        no_updates["image_updates_available"] = json!(false);
        for refreshed_apps in [
            json!([]),
            json!([stopped]),
            json!([action_required]),
            json!([no_updates]),
        ] {
            run_mock_workflow(
                json!([original.clone()]),
                &["changed-app"],
                true,
                vec![RpcStep::query(refreshed_apps)],
                3,
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn initially_ineligible_applications_never_trigger_upgrade_requests() {
        let mut stopped = application("stopped-app");
        stopped["state"] = json!("STOPPED");
        let mut action_required = application("manual-app");
        action_required["action_required"] = json!(true);
        let mut no_updates = application("current-app");
        no_updates["upgrade_available"] = json!(false);
        no_updates["image_updates_available"] = json!(false);
        run_mock_workflow(
            json!([stopped, action_required, no_updates]),
            &["stopped-app", "manual-app", "current-app"],
            true,
            vec![],
            3,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn failed_or_unconfirmed_upgrade_aborts_before_next_application() {
        let apps = json!([application("first-app"), application("second-app")]);
        for response in [
            Some(json!({"error": {"code": -32000, "message": "mock failure"}})),
            Some(json!({"result": null})),
            Some(json!({"result": -1})),
            None,
        ] {
            let error = run_mock_workflow(
                apps.clone(),
                &["first-app", "second-app"],
                true,
                vec![
                    RpcStep::query(apps.clone()),
                    RpcStep::pull_images("first-app", response),
                ],
                3,
            )
            .await
            .unwrap_err();
            assert!(error.to_string().contains("Upgrade of first-app failed"));
        }
    }

    #[tokio::test]
    async fn waits_for_running_state_before_upgrading_next_application() {
        let first = application("first-app");
        let mut second = application("catalog-app");
        second["custom_app"] = json!(false);
        let apps = json!([first, second]);
        let mut restarting = apps.clone();
        restarting[0]["state"] = json!("DEPLOYING");
        run_mock_workflow_with_catalog_policy(
            apps.clone(),
            &["first-app", "catalog-app"],
            true,
            vec![
                RpcStep::query(apps.clone()),
                RpcStep::pull_images("first-app", Some(json!({"result": 2569}))),
                RpcStep::job("app.pull_images", "WAITING", Value::Null),
                RpcStep::job("app.pull_images", "RUNNING", Value::Null),
                RpcStep::job("app.pull_images", "SUCCESS", Value::Null),
                RpcStep::query(restarting),
                RpcStep::query(apps.clone()),
                RpcStep::query(apps.clone()),
                RpcStep::catalog_upgrade("catalog-app"),
                RpcStep::job("app.upgrade", "SUCCESS", json!({"id": "catalog-app"})),
                RpcStep::query(apps),
            ],
            8,
            true,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn health_check_timeout_aborts_before_next_application() {
        let apps = json!([application("first-app"), application("second-app")]);
        let mut restarting = apps.clone();
        restarting[0]["state"] = json!("DEPLOYING");
        let error = run_mock_workflow(
            apps.clone(),
            &["first-app", "second-app"],
            true,
            vec![
                RpcStep::query(apps),
                RpcStep::pull_images("first-app", Some(json!({"result": 2569}))),
                RpcStep::job("app.pull_images", "SUCCESS", Value::Null),
                RpcStep::query(restarting),
            ],
            1,
        )
        .await
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("first-app did not return to RUNNING"));
    }

    #[tokio::test]
    async fn health_check_rpc_failure_aborts_before_next_application() {
        let apps = json!([application("first-app"), application("second-app")]);
        let error = run_mock_workflow(
            apps.clone(),
            &["first-app", "second-app"],
            true,
            vec![
                RpcStep::query(apps),
                RpcStep::pull_images("first-app", Some(json!({"result": 2569}))),
                RpcStep::job("app.pull_images", "SUCCESS", Value::Null),
                RpcStep {
                    method: "app.query",
                    parameters: json!([]),
                    response: Some(json!({"error": {"code": -32000, "message": "mock failure"}})),
                },
            ],
            3,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("TrueNAS app.query failed"));
    }

    #[tokio::test]
    async fn unsuccessful_or_malformed_jobs_abort_before_next_application() {
        let apps = json!([application("first-app"), application("second-app")]);
        let mut bad_steps = vec![
            RpcStep::job("app.pull_images", "FAILED", Value::Null),
            RpcStep::job("app.pull_images", "ABORTED", Value::Null),
            RpcStep::job("app.pull_images", "UNKNOWN", Value::Null),
            RpcStep::job("app.upgrade", "SUCCESS", Value::Null),
            RpcStep::job("app.pull_images", "SUCCESS", json!(true)),
        ];
        let mut missing_job = RpcStep::job("app.pull_images", "SUCCESS", Value::Null);
        missing_job.response = Some(json!({"result": []}));
        bad_steps.push(missing_job);
        let mut wrong_id = RpcStep::job("app.pull_images", "SUCCESS", Value::Null);
        wrong_id.response.as_mut().unwrap()["result"][0]["id"] = json!(9999);
        bad_steps.push(wrong_id);
        let mut wrong_request = RpcStep::job("app.pull_images", "SUCCESS", Value::Null);
        wrong_request.response.as_mut().unwrap()["result"][0]["message_ids"] = json!([9999]);
        bad_steps.push(wrong_request);
        let mut missing_result = RpcStep::job("app.pull_images", "SUCCESS", Value::Null);
        missing_result.response.as_mut().unwrap()["result"][0]
            .as_object_mut()
            .unwrap()
            .remove("result");
        bad_steps.push(missing_result);
        let mut rpc_failure = RpcStep::job("app.pull_images", "RUNNING", Value::Null);
        rpc_failure.response = Some(json!({"error": {"code": -32000}}));
        bad_steps.push(rpc_failure);
        let mut inconsistent_success = RpcStep::job("app.pull_images", "SUCCESS", Value::Null);
        inconsistent_success.response.as_mut().unwrap()["result"][0]["error"] = json!("failed");
        bad_steps.push(inconsistent_success);
        let mut disconnected = RpcStep::job("app.pull_images", "RUNNING", Value::Null);
        disconnected.response = Some(json!({"disconnect": true}));
        bad_steps.push(disconnected);
        let mut unresponsive = RpcStep::job("app.pull_images", "RUNNING", Value::Null);
        unresponsive.response = None;
        bad_steps.push(unresponsive);
        for step in bad_steps {
            let error = run_mock_workflow(
                apps.clone(),
                &["first-app", "second-app"],
                true,
                vec![
                    RpcStep::query(apps.clone()),
                    RpcStep::pull_images("first-app", Some(json!({"result": 2569}))),
                    step,
                ],
                3,
            )
            .await
            .unwrap_err();
            assert!(error.to_string().contains("Upgrade of first-app failed"));
        }
    }

    #[tokio::test]
    async fn running_job_timeout_aborts_before_next_application() {
        let apps = json!([application("first-app"), application("second-app")]);
        let error = run_mock_workflow(
            apps.clone(),
            &["first-app", "second-app"],
            true,
            vec![
                RpcStep::query(apps),
                RpcStep::pull_images("first-app", Some(json!({"result": 2569}))),
                RpcStep::job("app.pull_images", "RUNNING", Value::Null),
                RpcStep::job("app.pull_images", "RUNNING", Value::Null),
                RpcStep::job("app.pull_images", "RUNNING", Value::Null),
                RpcStep::job("app.pull_images", "RUNNING", Value::Null),
            ],
            3,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("job 2569 timed out"));
    }

    #[test]
    fn execution_lock_rejects_overlapping_acquisitions_and_can_be_reacquired() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "truenas-app-updater-lock-test-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        let config_path = directory.join("config.toml");
        let first_lock = acquire_execution_lock(&config_path).unwrap();
        let error = acquire_execution_lock(&config_path).unwrap_err();
        assert!(error.to_string().contains("Another local updater"));
        drop(first_lock);
        let next_lock = acquire_execution_lock(&config_path).unwrap();
        drop(next_lock);
        fs::remove_dir_all(directory).unwrap();
    }
}
