use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub url: String,
    pub username: String,
    pub api_key: String,
}

#[derive(Deserialize, Debug)]
pub struct App {
    pub id: String,
    pub name: String,
    pub state: String,
    pub custom_app: bool,
    pub upgrade_available: bool,
    pub image_updates_available: bool,
    pub action_required: bool,
}

impl App {
    pub fn is_eligible_for_upgrade(&self) -> bool {
        self.state == "RUNNING"
            && !self.action_required
            && (self.upgrade_available || self.image_updates_available)
    }

    pub fn build_upgrade_request(&self, snapshot: bool) -> (&'static str, Value) {
        if self.custom_app || !self.upgrade_available {
            ("app.pull_images", json!([self.id, {"redeploy": true}]))
        } else {
            (
                "app.upgrade",
                json!([self.id, {"app_version": "latest", "snapshot_hostpaths": snapshot}]),
            )
        }
    }
}

pub struct Client<S = MaybeTlsStream<TcpStream>> {
    socket: WebSocketStream<S>,
    next_id: u64,
}

const API_PATH: &str = "/api/v27.0.0";

fn validate_api_endpoint_url(url: &str) -> Result<()> {
    let url = reqwest::Url::parse(url).map_err(|_| anyhow!("Invalid TrueNAS URL"))?;
    if url.scheme() != "wss"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("TrueNAS requires a wss:// URL without embedded credentials");
    }
    if url.path() != API_PATH {
        bail!("Unsupported TrueNAS API endpoint; use {API_PATH} (no automatic version fallback)");
    }
    Ok(())
}

impl Client {
    pub async fn connect_and_authenticate(settings: &Settings, deadline: Duration) -> Result<Self> {
        validate_api_endpoint_url(&settings.url)?;
        if settings.username.trim().is_empty()
            || settings.api_key.trim().is_empty()
            || settings.api_key == "REPLACE_ME"
        {
            bail!("Configure the TrueNAS username and API key first");
        }
        // The rustls native roots feature validates the certificate and hostname.
        let (socket, _) = timeout(deadline, connect_async(settings.url.as_str()))
            .await
            .map_err(|_| anyhow!("TrueNAS connection timed out"))?
            .map_err(|_| anyhow!("TrueNAS WebSocket connection failed (check URL, network and TLS trust)"))?;
        let mut client = Self { socket, next_id: 0 };
        let result = client.send_rpc_request_and_wait_for_response(
            "auth.login_ex",
            json!([{
                "mechanism": "API_KEY_PLAIN",
                "username": settings.username,
                "api_key": settings.api_key,
                "login_options": {"user_info": false, "reconnect_token": false}
            }]),
            deadline,
        ).await?;
        if result["response_type"].as_str() != Some("SUCCESS") {
            bail!("TrueNAS authentication rejected; check account, API key and authentication policy");
        }
        Ok(client)
    }
}

impl<S> Client<S>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    pub async fn send_rpc_request_and_wait_for_response(&mut self, method: &str, params: Value, deadline: Duration) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        // Never print requests or raw response errors: they may contain credentials.
        timeout(deadline, async {
            self.socket.send(Message::Text(request.to_string().into())).await
                .map_err(|_| anyhow!("WebSocket send failed"))?;
            while let Some(frame) = self.socket.next().await {
                match frame.map_err(|_| anyhow!("WebSocket receive failed"))? {
                    Message::Text(text) => {
                        let response: Value = serde_json::from_str(text.as_ref())
                            .map_err(|_| anyhow!("Invalid JSON-RPC response"))?;
                        if response.get("id") != Some(&json!(id)) {
                            // Includes asynchronous job progress notifications.
                            continue;
                        }
                        if response["jsonrpc"].as_str() != Some("2.0") {
                            bail!("Invalid JSON-RPC version");
                        }
                        if let Some(error) = response.get("error") {
                            bail!("TrueNAS {method} failed (RPC code {})",
                                error["code"].as_i64().unwrap_or(-1));
                        }
                        return response.get("result").cloned().context("Missing RPC result");
                    }
                    Message::Ping(_) => {
                        // Tungstenite queues the automatic Pong; flush it promptly.
                        self.socket.flush().await.map_err(|_| anyhow!("WebSocket pong failed"))?;
                    }
                    Message::Close(_) => bail!("TrueNAS closed the connection"),
                    _ => {}
                }
            }
            bail!("TrueNAS connection ended before a response")
        }).await.map_err(|_| anyhow!("TrueNAS {method} timed out; a submitted job may still be running"))?
    }

    pub async fn fetch_installed_apps(&mut self, deadline: Duration) -> Result<Vec<App>> {
        let result = self.send_rpc_request_and_wait_for_response("app.query", json!([]), deadline).await?;
        serde_json::from_value(result).map_err(|_| anyhow!("Unexpected app.query response schema"))
    }

    pub async fn upgrade_app_and_wait_for_completion(&mut self, app: &App, snapshot: bool, deadline: Duration) -> Result<()> {
        let (method, params) = app.build_upgrade_request(snapshot);
        // TrueNAS 27 sends the final method result after a job completes,
        // not the legacy immediate integer job ID.
        let result = self.send_rpc_request_and_wait_for_response(method, params, deadline).await?;
        match method {
            "app.pull_images" if result.is_null() => Ok(()),
            "app.upgrade" if result["id"].as_str() == Some(app.id.as_str()) => Ok(()),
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
        let mut app = App {
            id: "plex".into(), name: "plex".into(), state: "RUNNING".into(),
            custom_app: true, upgrade_available: true, image_updates_available: true,
            action_required: false,
        };
        assert_eq!(app.build_upgrade_request(true).0, "app.pull_images");
        app.custom_app = false;
        assert_eq!(app.build_upgrade_request(true).0, "app.upgrade");
        assert!(app.is_eligible_for_upgrade());
        app.action_required = true;
        assert!(!app.is_eligible_for_upgrade());
    }

    #[tokio::test]
    async fn rpc_request_ignores_notifications_and_waits_for_matching_response() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            let request = socket.next().await.unwrap().unwrap().into_text().unwrap();
            let request: Value = serde_json::from_str(request.as_ref()).unwrap();
            assert_eq!(request["method"], "app.pull_images");
            for reply in [
                json!({"jsonrpc":"2.0","method":"collection_update","params":{"msg":"added"}}),
                json!({"jsonrpc":"2.0","id":999,"result":false}),
                json!({"jsonrpc":"2.0","id":request["id"],"result":null}),
            ] {
                socket.send(Message::Text(reply.to_string().into())).await.unwrap();
            }
        });
        // Local mock only; production connect_and_authenticate() enforces WSS.
        let (socket, _) = connect_async(format!("ws://{addr}")).await.unwrap();
        let mut client = Client {socket, next_id:0};
        let result = client.send_rpc_request_and_wait_for_response("app.pull_images", json!(["plex",{"redeploy":true}]), Duration::from_secs(5)).await.unwrap();
        assert!(result.is_null());
        server.await.unwrap();
    }
}
