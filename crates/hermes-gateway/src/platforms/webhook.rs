//! Generic webhook platform adapter.
//!
//! Receives incoming HTTP webhooks with HMAC-SHA256 signature verification
//! and routes JSON payloads to the gateway. Outbound messages are queued
//! for the next poll from the external service.
//!
//! Every request carries `X-Signature` (or `X-Hub-Signature-256`): the hex
//! HMAC-SHA256 of the body with the shared secret, with or without `sha256=`.
//! The outbound poll signs its empty body.
//!
//! A posted body is delivered once per [`REPLAY_WINDOW`]: the same signature
//! again is answered `duplicate`.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use tokio::sync::{Notify, RwLock};
use tracing::{debug, info, warn};

use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};

use super::http_request::{read_request, respond};
use crate::adapter::BasePlatformAdapter;

/// Loopback unless the configuration names another address.
const DEFAULT_HOST: &str = "127.0.0.1";
/// The idempotency time of the reference webhook.
const REPLAY_WINDOW: Duration = Duration::from_secs(3600);

/// When each delivered body was seen, by its SHA-256.
type Seen = Arc<Mutex<HashMap<[u8; 32], Instant>>>;

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookConfig {
    #[serde(default = "default_webhook_port")]
    pub port: u16,
    #[serde(default = "default_webhook_path")]
    pub path: String,
    pub secret: String,
}

fn default_webhook_port() -> u16 {
    9000
}
fn default_webhook_path() -> String {
    "/webhook".to_string()
}

// ---------------------------------------------------------------------------
// Incoming payload
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookPayload {
    pub chat_id: String,
    pub user_id: Option<String>,
    pub text: String,
    #[serde(default)]
    pub metadata: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Outbound message queue
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct OutboundMessage {
    pub chat_id: String,
    pub text: String,
}

// ---------------------------------------------------------------------------
// WebhookAdapter
// ---------------------------------------------------------------------------

pub struct WebhookAdapter {
    base: BasePlatformAdapter,
    config: WebhookConfig,
    host: String,
    stop_signal: Arc<Notify>,
    shutdown_tx: RwLock<Option<tokio::sync::oneshot::Sender<()>>>,
    outbound_queue: Arc<RwLock<VecDeque<OutboundMessage>>>,
    inbound_tx: Arc<RwLock<Option<tokio::sync::mpsc::Sender<WebhookPayload>>>>,
}

impl WebhookAdapter {
    pub fn new(config: WebhookConfig) -> Self {
        let base = BasePlatformAdapter::new(&config.secret);
        Self {
            base,
            config,
            host: DEFAULT_HOST.to_string(),
            stop_signal: Arc::new(Notify::new()),
            shutdown_tx: RwLock::new(None),
            outbound_queue: Arc::new(RwLock::new(VecDeque::new())),
            inbound_tx: Arc::new(RwLock::new(None)),
        }
    }

    /// Listen on another address than loopback.
    pub fn with_host(mut self, host: impl Into<String>) -> Self {
        self.host = host.into();
        self
    }

    pub fn config(&self) -> &WebhookConfig {
        &self.config
    }

    /// Set a channel to forward inbound webhook payloads to.
    pub async fn set_inbound_sender(&self, tx: tokio::sync::mpsc::Sender<WebhookPayload>) {
        *self.inbound_tx.write().await = Some(tx);
    }

    /// Drain all queued outbound messages.
    pub async fn drain_outbound(&self) -> Vec<OutboundMessage> {
        let mut queue = self.outbound_queue.write().await;
        queue.drain(..).collect()
    }

    /// The hex HMAC-SHA256 of `body`, compared in constant time.
    fn verify_signature(secret: &str, body: &[u8], signature: &str) -> bool {
        let hex = signature.strip_prefix("sha256=").unwrap_or(signature);
        let claimed: Option<Vec<u8>> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
            .collect();
        let (Some(claimed), Ok(mut mac)) =
            (claimed, Hmac::<Sha256>::new_from_slice(secret.as_bytes()))
        else {
            return false;
        };
        mac.update(body);
        mac.verify_slice(&claimed).is_ok()
    }
}

#[async_trait]
impl PlatformAdapter for WebhookAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        if self.config.secret.trim().is_empty() {
            return Err(GatewayError::Auth(
                "webhook needs a `secret`: every request is checked against it".into(),
            ));
        }
        info!(
            "Webhook adapter starting on {}:{} at path {}",
            self.host, self.config.port, self.config.path
        );
        // Bound here, so a taken port fails the start.
        let listener = tokio::net::TcpListener::bind((self.host.as_str(), self.config.port))
            .await
            .map_err(|e| {
                GatewayError::ConnectionFailed(format!(
                    "webhook cannot listen on {}:{}: {e}",
                    self.host, self.config.port
                ))
            })?;

        let secret = self.config.secret.clone();
        let expected_path = self.config.path.clone();
        let outbound_queue = self.outbound_queue.clone();
        let inbound_tx = self.inbound_tx.clone();

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        *self.shutdown_tx.write().await = Some(shutdown_tx);

        let seen = Seen::default();
        tokio::spawn(async move {
            let mut shutdown_rx = shutdown_rx;

            loop {
                tokio::select! {
                    accept = listener.accept() => {
                        match accept {
                            Ok((stream, peer)) => {
                                let secret = secret.clone();
                                let expected_path = expected_path.clone();
                                let outbound_queue = outbound_queue.clone();
                                let inbound_tx = inbound_tx.clone();
                                let seen = seen.clone();
                                tokio::spawn(async move {
                                    if let Err(e) = handle_webhook_request(
                                        stream, peer, &secret, &expected_path,
                                        outbound_queue, inbound_tx, seen,
                                    ).await {
                                        debug!("Webhook connection error from {peer}: {e}");
                                    }
                                });
                            }
                            Err(e) => warn!("Webhook accept error: {e}"),
                        }
                    }
                    _ = &mut shutdown_rx => {
                        info!("Webhook server shutting down");
                        break;
                    }
                }
            }
        });

        self.base.mark_running();
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        info!("Webhook adapter stopping");
        if let Some(tx) = self.shutdown_tx.write().await.take() {
            let _ = tx.send(());
        }
        self.base.mark_stopped();
        self.stop_signal.notify_one();
        Ok(())
    }

    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        let mut queue = self.outbound_queue.write().await;
        queue.push_back(OutboundMessage {
            chat_id: chat_id.to_string(),
            text: text.to_string(),
        });
        Ok(())
    }

    async fn edit_message(
        &self,
        chat_id: &str,
        _message_id: &str,
        text: &str,
    ) -> Result<(), GatewayError> {
        self.send_message(chat_id, text, None).await
    }

    async fn send_file(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        let text = if let Some(cap) = caption {
            format!("[file:{}] {}", file_path, cap)
        } else {
            format!("[file:{}]", file_path)
        };
        self.send_message(chat_id, &text, None).await
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }
    fn platform_name(&self) -> &str {
        "webhook"
    }
}

// ---------------------------------------------------------------------------
// HTTP request handler
// ---------------------------------------------------------------------------

async fn handle_webhook_request(
    stream: tokio::net::TcpStream,
    _peer: SocketAddr,
    secret: &str,
    expected_path: &str,
    outbound_queue: Arc<RwLock<VecDeque<OutboundMessage>>>,
    inbound_tx: Arc<RwLock<Option<tokio::sync::mpsc::Sender<WebhookPayload>>>>,
    seen: Seen,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (mut reader, mut writer) = stream.into_split();
    let request = match read_request(&mut reader).await {
        Ok(request) => request,
        Err(status) => {
            respond(&mut writer, status, &json!({ "error": status })).await?;
            return Ok(());
        }
    };
    let is_post = request.method == "POST" && request.path == expected_path;
    let is_poll = request.method == "GET" && request.path == format!("{expected_path}/outbound");
    if !is_post && !is_poll {
        respond(
            &mut writer,
            "404 Not Found",
            &json!({ "error": "not found" }),
        )
        .await?;
        return Ok(());
    }

    let signature = request
        .header("x-signature")
        .or_else(|| request.header("x-hub-signature-256"))
        .unwrap_or_default();
    if !WebhookAdapter::verify_signature(secret, &request.body, signature) {
        let error = json!({ "error": "bad signature" });
        respond(&mut writer, "401 Unauthorized", &error).await?;
        return Ok(());
    }

    if is_poll {
        let messages = outbound_queue.write().await.drain(..).collect::<Vec<_>>();
        respond(&mut writer, "200 OK", &serde_json::to_value(&messages)?).await?;
        return Ok(());
    }
    match serde_json::from_slice::<WebhookPayload>(&request.body) {
        Ok(payload) => {
            // The body, not the header text: one signature can be written in many ways.
            let body = <Sha256 as sha2::Digest>::digest(&request.body).into();
            let replay = {
                let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
                seen.retain(|_, at| at.elapsed() < REPLAY_WINDOW);
                seen.insert(body, Instant::now()).is_some()
            };
            if replay {
                respond(&mut writer, "200 OK", &json!({ "status": "duplicate" })).await?;
                return Ok(());
            }
            if let Some(tx) = inbound_tx.read().await.as_ref() {
                let _ = tx.send(payload).await;
            }
            respond(&mut writer, "200 OK", &json!({ "status": "ok" })).await?;
        }
        Err(e) => {
            let error = json!({ "error": format!("invalid payload: {e}") });
            respond(&mut writer, "400 Bad Request", &error).await?;
        }
    }
    Ok(())
}
