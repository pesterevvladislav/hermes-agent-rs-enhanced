//! OpenAI-compatible HTTP API server platform adapter.
//!
//! Exposes `/v1/chat/completions` (streaming SSE + non-streaming) and
//! `/v1/responses` endpoints, allowing any OpenAI-compatible client to
//! interact with the Hermes Agent gateway.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Notify, RwLock};
use tracing::{debug, info, warn};

use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};
use hermes_core::Message;

use super::http_request::{read_request, respond};
use crate::adapter::BasePlatformAdapter;
use crate::gateway::Gateway;

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_token: Option<String>,
}

/// Loopback unless the configuration names another address.
fn default_host() -> String {
    "127.0.0.1".to_string()
}
fn default_port() -> u16 {
    8090
}

impl Default for ApiServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            auth_token: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Request / Response types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ChatCompletionRequest {
    pub model: Option<String>,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub stream: bool,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Serialize)]
pub struct ChatCompletionResponse {
    pub id: String,
    pub object: String,
    pub created: i64,
    pub model: String,
    pub choices: Vec<ChatChoice>,
    pub usage: UsageInfo,
}

#[derive(Debug, Serialize)]
pub struct ChatChoice {
    pub index: u32,
    pub message: ChatMessage,
    pub finish_reason: String,
}

#[derive(Debug, Serialize)]
pub struct UsageInfo {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

#[derive(Debug, Serialize)]
pub struct StreamChunkResponse {
    pub id: String,
    pub object: String,
    pub created: i64,
    pub model: String,
    pub choices: Vec<StreamChoice>,
}

#[derive(Debug, Serialize)]
pub struct StreamChoice {
    pub index: u32,
    pub delta: StreamDelta,
    pub finish_reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct StreamDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    pub error: ApiError,
}

#[derive(Debug, Serialize)]
pub struct ApiError {
    pub message: String,
    pub r#type: String,
    pub code: String,
}

// ---------------------------------------------------------------------------
// Pending response mailbox
// ---------------------------------------------------------------------------

/// Holds pending responses that will be sent back to HTTP callers.
#[derive(Default)]
struct ResponseMailbox {
    pending: HashMap<String, mpsc::Sender<String>>,
}

// ---------------------------------------------------------------------------
// ApiServerAdapter
// ---------------------------------------------------------------------------

pub struct ApiServerAdapter {
    base: BasePlatformAdapter,
    config: ApiServerConfig,
    stop_signal: Arc<Notify>,
    shutdown_tx: RwLock<Option<tokio::sync::oneshot::Sender<()>>>,
    mailbox: Arc<RwLock<ResponseMailbox>>,
    gateway: Weak<Gateway>,
}

impl ApiServerAdapter {
    /// The gateway whose message handler answers the requests.
    pub fn with_gateway(mut self, gateway: Weak<Gateway>) -> Self {
        self.gateway = gateway;
        self
    }

    pub fn new(config: ApiServerConfig) -> Self {
        let token = config.auth_token.clone().unwrap_or_default();
        let base = BasePlatformAdapter::new(if token.is_empty() {
            "api-server"
        } else {
            &token
        });
        Self {
            base,
            config,
            stop_signal: Arc::new(Notify::new()),
            shutdown_tx: RwLock::new(None),
            mailbox: Arc::new(RwLock::new(ResponseMailbox::default())),
            gateway: Weak::new(),
        }
    }

    pub fn config(&self) -> &ApiServerConfig {
        &self.config
    }

    fn make_completion_id() -> String {
        format!(
            "chatcmpl-{}",
            &uuid::Uuid::new_v4().to_string().replace('-', "")[..24]
        )
    }

    fn make_non_streaming_response(
        request_id: &str,
        model: &str,
        content: &str,
    ) -> ChatCompletionResponse {
        let prompt_tokens = 0_u32;
        let completion_tokens = content.len() as u32 / 4;
        ChatCompletionResponse {
            id: request_id.to_string(),
            object: "chat.completion".to_string(),
            created: chrono::Utc::now().timestamp(),
            model: model.to_string(),
            choices: vec![ChatChoice {
                index: 0,
                message: ChatMessage {
                    role: "assistant".to_string(),
                    content: content.to_string(),
                },
                finish_reason: "stop".to_string(),
            }],
            usage: UsageInfo {
                prompt_tokens,
                completion_tokens,
                total_tokens: prompt_tokens + completion_tokens,
            },
        }
    }

    fn make_stream_chunk(
        request_id: &str,
        model: &str,
        content: Option<&str>,
        finish: bool,
    ) -> StreamChunkResponse {
        StreamChunkResponse {
            id: request_id.to_string(),
            object: "chat.completion.chunk".to_string(),
            created: chrono::Utc::now().timestamp(),
            model: model.to_string(),
            choices: vec![StreamChoice {
                index: 0,
                delta: StreamDelta {
                    role: if content.is_none() && !finish {
                        Some("assistant".to_string())
                    } else {
                        None
                    },
                    content: content.map(|s| s.to_string()),
                },
                finish_reason: if finish {
                    Some("stop".to_string())
                } else {
                    None
                },
            }],
        }
    }
}

#[async_trait]
impl PlatformAdapter for ApiServerAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        let auth_token = self.config.auth_token.clone().unwrap_or_default();
        if auth_token.trim().is_empty() {
            return Err(GatewayError::Auth(
                "api_server needs an `auth_token`: every request must carry it".into(),
            ));
        }
        info!(
            "API server adapter starting on {}:{}",
            self.config.host, self.config.port
        );
        // Bound here, so a taken port fails the start.
        let listener = tokio::net::TcpListener::bind((self.config.host.as_str(), self.config.port))
            .await
            .map_err(|e| {
                GatewayError::ConnectionFailed(format!(
                    "api_server cannot listen on {}:{}: {e}",
                    self.config.host, self.config.port
                ))
            })?;

        let gateway = self.gateway.clone();

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        *self.shutdown_tx.write().await = Some(shutdown_tx);

        tokio::spawn(async move {
            let mut shutdown_rx = shutdown_rx;

            loop {
                tokio::select! {
                    accept = listener.accept() => {
                        match accept {
                            Ok((stream, peer)) => {
                                let gateway = gateway.clone();
                                let auth_token = auth_token.clone();
                                tokio::spawn(async move {
                                    if let Err(e) = handle_connection(stream, gateway, &auth_token).await {
                                        debug!("API connection error from {peer}: {e}");
                                    }
                                });
                            }
                            Err(e) => {
                                warn!("API server accept error: {e}");
                            }
                        }
                    }
                    _ = &mut shutdown_rx => {
                        info!("API server shutting down");
                        break;
                    }
                }
            }
        });

        self.base.mark_running();
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        info!("API server adapter stopping");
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
        let mailbox = self.mailbox.read().await;
        if let Some(tx) = mailbox.pending.get(chat_id) {
            let _ = tx.send(text.to_string()).await;
        } else {
            debug!(chat_id = chat_id, "No pending API request for chat_id");
        }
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
        let msg = if let Some(cap) = caption {
            format!("[File: {}] {}", file_path, cap)
        } else {
            format!("[File: {}]", file_path)
        };
        self.send_message(chat_id, &msg, None).await
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }
    fn platform_name(&self) -> &str {
        "api-server"
    }
}

// ---------------------------------------------------------------------------
// Connection handler (minimal HTTP/1.1 without axum dep for compilation)
// ---------------------------------------------------------------------------

fn error_body(message: &str, kind: &str, status: &str) -> serde_json::Value {
    let code = status.split_whitespace().next().unwrap_or_default();
    serde_json::json!({"error":{"message":message,"type":kind,"code":code}})
}

async fn handle_connection(
    stream: tokio::net::TcpStream,
    gateway: Weak<Gateway>,
    auth_token: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (mut reader, mut writer) = stream.into_split();
    let request = match read_request(&mut reader).await {
        Ok(request) => request,
        Err(status) => {
            let body = error_body(status, "invalid_request_error", status);
            return Ok(respond(&mut writer, status, &body).await?);
        }
    };

    // Digests, so that the time of the comparison tells nothing about the token.
    let given = request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "));
    if given.map(Sha256::digest) != Some(Sha256::digest(auth_token)) {
        let status = "401 Unauthorized";
        let body = error_body("Unauthorized", "auth_error", status);
        return Ok(respond(&mut writer, status, &body).await?);
    }

    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/v1/chat/completions" | "/v1/responses") => {
            let req: ChatCompletionRequest = match serde_json::from_slice(&request.body) {
                Ok(req) => req,
                Err(e) => {
                    let status = "400 Bad Request";
                    let message = format!("Invalid request: {e}");
                    let body = error_body(&message, "invalid_request_error", status);
                    return Ok(respond(&mut writer, status, &body).await?);
                }
            };
            let messages = req
                .messages
                .iter()
                .map(|m| match m.role.as_str() {
                    "system" => Message::system(&m.content),
                    "assistant" => Message::assistant(&m.content),
                    _ => Message::user(&m.content),
                })
                .collect();
            let answer = match gateway.upgrade() {
                Some(gateway) => gateway.complete(messages).await.map_err(|e| e.to_string()),
                None => Err("the gateway has stopped".to_string()),
            };
            let reply = match answer {
                Ok(reply) => reply,
                Err(message) => {
                    warn!("API request failed: {message}");
                    let status = "500 Internal Server Error";
                    let body = error_body(&message, "server_error", status);
                    return Ok(respond(&mut writer, status, &body).await?);
                }
            };

            let request_id = ApiServerAdapter::make_completion_id();
            let model = req.model.as_deref().unwrap_or("hermes");
            if !req.stream {
                let response =
                    ApiServerAdapter::make_non_streaming_response(&request_id, model, &reply);
                let body = serde_json::to_value(&response)?;
                return Ok(respond(&mut writer, "200 OK", &body).await?);
            }

            let mut events = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n".to_string();
            // The role, the whole answer, the end.
            for (content, finished) in [(None, false), (Some(reply.as_str()), false), (None, true)]
            {
                let chunk =
                    ApiServerAdapter::make_stream_chunk(&request_id, model, content, finished);
                events.push_str(&format!("data: {}\n\n", serde_json::to_string(&chunk)?));
            }
            events.push_str("data: [DONE]\n\n");
            writer.write_all(events.as_bytes()).await?;
            writer.shutdown().await?;
        }
        ("GET", "/health" | "/") => {
            let body = serde_json::json!({"status":"ok","adapter":"api-server"});
            respond(&mut writer, "200 OK", &body).await?;
        }
        _ => {
            let status = "404 Not Found";
            let body = error_body("Not found", "not_found", status);
            respond(&mut writer, status, &body).await?;
        }
    }

    Ok(())
}
