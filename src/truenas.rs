use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use log::{debug, info};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{
    net::TcpStream,
    time::{timeout, Instant},
};
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrueNasConnectionConfig {
    pub url: String,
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
        let (websocket_connection, _) = timeout(
            request_timeout,
            connect_async(connection_config.url.as_str()),
        )
        .await
        .map_err(|_| anyhow!("TrueNAS connection timed out"))?
        .map_err(|_| {
            anyhow!("TrueNAS WebSocket connection failed (check URL, network and TLS trust)")
        })?;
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
        request_timeout: Duration,
    ) -> Result<()> {
        let (rpc_method, rpc_parameters) = application.build_upgrade_request(snapshot_hostpaths);
        // TrueNAS 27 sends the final method result after a job completes,
        // not the legacy immediate integer job ID.
        let rpc_result = self
            .send_rpc_request_and_wait_for_response(rpc_method, rpc_parameters, request_timeout)
            .await?;
        debug!(
            "Upgrade RPC returned for app {:?}; validating result",
            application.id
        );
        match rpc_method {
            "app.pull_images" if rpc_result.is_null() => Ok(()),
            "app.upgrade" if rpc_result["id"].as_str() == Some(application.id.as_str()) => Ok(()),
            _ => bail!("Unexpected upgrade result; verify the job in TrueNAS before retrying"),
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
                json!({"jsonrpc":"2.0","id":rpc_request["id"],"result":null}),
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
        assert!(rpc_result.is_null());
        mock_server_task.await.unwrap();
    }
}
