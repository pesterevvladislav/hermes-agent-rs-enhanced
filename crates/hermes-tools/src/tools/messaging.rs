//! Messaging tool: send messages across platforms.
//!
//! This module provides the `send_message` tool that the LLM invokes to
//! deliver messages to users on any supported platform (Telegram, Discord,
//! Slack, WhatsApp, Signal, Email, SMS, etc.).
//!
//! Architecture:
//! ```text
//!   LLM → send_message tool → MessagingBackend trait → GatewayMessagingBackend
//!                                                          ↓
//!                                                    DeliveryRouter
//!                                                    ↓         ↓
//!                                              Telegram    Discord  ...
//! ```
//!
//! The tool handler resolves channel references (aliases, platform prefixes,
//! bare IDs), splits long messages at safe markdown boundaries, handles
//! media attachments, and implements retry with fallback.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use hermes_core::session_topic::SessionChat;
use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

use crate::agent_label::{agent_label, with_label};
use crate::credential_guard::CredentialGuard;
use crate::topic_store::{self, Sent};

// ---------------------------------------------------------------------------
// Channel resolution
// ---------------------------------------------------------------------------

/// A resolved channel target.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedChannel {
    /// Platform name (e.g. "telegram", "discord", "slack").
    pub platform: String,
    /// Chat/channel/user ID on that platform.
    pub chat_id: String,
    /// Human-readable display name (if known).
    pub display_name: Option<String>,
}

/// Parse a channel reference string into a `ResolvedChannel`.
///
/// Supported formats:
/// - `"telegram:12345"` — explicit platform:id
/// - `"discord:channel_id"` — explicit platform:id
/// - `"email:user@example.com"` — email address
/// - `"sms:+1234567890"` — phone number
/// - `"12345"` — bare ID (requires `default_platform`)
/// - `"@username"` — platform-specific username (requires `default_platform`)
pub fn resolve_channel(
    channel_ref: &str,
    default_platform: Option<&str>,
) -> Result<ResolvedChannel, ToolError> {
    let trimmed = channel_ref.trim();
    if trimmed.is_empty() {
        return Err(ToolError::InvalidParams("Empty channel reference".into()));
    }

    // Try platform:id format
    if let Some((platform, id)) = trimmed.split_once(':') {
        let platform = platform.trim().to_lowercase();
        let id = id.trim();
        if !id.is_empty() && is_known_platform(&platform) {
            return Ok(ResolvedChannel {
                platform,
                chat_id: id.to_string(),
                display_name: None,
            });
        }
    }

    // Email detection
    if trimmed.contains('@') && trimmed.contains('.') && !trimmed.starts_with('@') {
        return Ok(ResolvedChannel {
            platform: "email".into(),
            chat_id: trimmed.to_string(),
            display_name: None,
        });
    }

    // Phone number detection
    if trimmed.starts_with('+')
        && trimmed[1..]
            .chars()
            .all(|c| c.is_ascii_digit() || c == '-' || c == ' ')
    {
        return Ok(ResolvedChannel {
            platform: "sms".into(),
            chat_id: trimmed.to_string(),
            display_name: None,
        });
    }

    // Bare ID or @username — use default platform
    if let Some(platform) = default_platform {
        return Ok(ResolvedChannel {
            platform: platform.to_lowercase(),
            chat_id: trimmed.to_string(),
            display_name: None,
        });
    }

    Err(ToolError::InvalidParams(format!(
        "Cannot resolve channel '{}': no platform prefix and no default platform configured. \
         Use format 'platform:id' (e.g. 'telegram:12345', 'discord:channel_id').",
        trimmed
    )))
}

fn is_known_platform(name: &str) -> bool {
    matches!(
        name,
        "telegram"
            | "discord"
            | "slack"
            | "whatsapp"
            | "signal"
            | "email"
            | "sms"
            | "matrix"
            | "mattermost"
            | "weixin"
            | "wechat"
            | "wecom"
            | "dingtalk"
            | "feishu"
            | "qqbot"
            | "bluebubbles"
            | "homeassistant"
            | "webhook"
            | "api"
    )
}

// ---------------------------------------------------------------------------
// MessagingBackend trait
// ---------------------------------------------------------------------------

/// Delivery result for a single message send.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryResult {
    pub platform: String,
    pub chat_id: String,
    pub status: DeliveryStatus,
    /// Number of message chunks sent (for split messages).
    pub chunks_sent: usize,
    /// The ids of the sent messages, when the backend gives them.
    #[serde(default)]
    pub message_ids: Vec<i64>,
    /// Error message if failed.
    pub error: Option<String>,
}

/// The `message_ids` in the answer of a backend.
fn message_ids(answer: &str) -> Vec<i64> {
    let answer: Value = serde_json::from_str(answer).unwrap_or_default();
    let ids = answer["message_ids"].as_array();
    ids.into_iter()
        .flatten()
        .filter_map(|id| id.as_i64().or_else(|| id.as_str()?.parse().ok()))
        .collect()
}

/// Save the Telegram messages of an agent, so that a reply to one of them finds the agent.
/// The message is in the chat already: a failed save is a log line, not an error of the send.
fn remember_sent(
    chat: &SessionChat,
    author: &str,
    address: &str,
    message_ids: Vec<i64>,
    text: String,
) {
    if message_ids.is_empty() {
        return;
    }
    let sent = Sent {
        address: address.to_string(),
        author: author.to_string(),
        message_ids,
        text,
    };
    match topic_store::record(chat, &sent) {
        Ok(true) => {}
        Ok(false) => {
            tracing::info!(address = %sent.address, "a reply in this topic does not reach the chat");
        }
        Err(e) => tracing::warn!("cannot save a sent Telegram message: {e}"),
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    Delivered,
    Queued,
    Failed,
    PartiallyDelivered,
}

/// Backend for sending messages across platforms.
///
/// The gateway layer provides a real implementation backed by `DeliveryRouter`
/// and platform adapters. The tool layer only sees this trait.
#[async_trait]
pub trait MessagingBackend: Send + Sync {
    async fn create_topic(&self, _chat: &str, _name: &str) -> Result<String, ToolError> {
        Err(ToolError::ExecutionFailed("Telegram is unavailable".into()))
    }

    /// Send a text message to a recipient on a platform.
    async fn send(
        &self,
        platform: &str,
        recipient: &str,
        message: &str,
    ) -> Result<String, ToolError>;

    /// Send a text message with full delivery tracking.
    async fn send_tracked(
        &self,
        channel: &ResolvedChannel,
        message: &str,
        _split_long: bool,
        _max_chunk_size: usize,
    ) -> Result<DeliveryResult, ToolError> {
        // Default implementation: delegate to simple send
        let result = self
            .send(&channel.platform, &channel.chat_id, message)
            .await?;
        let status = if result.contains("\"status\":\"pending\"") {
            DeliveryStatus::Queued
        } else {
            DeliveryStatus::Delivered
        };
        Ok(DeliveryResult {
            platform: channel.platform.clone(),
            chat_id: channel.chat_id.clone(),
            status,
            chunks_sent: 1,
            message_ids: message_ids(&result),
            error: None,
        })
    }

    /// Send a file/media attachment.
    async fn send_file(
        &self,
        platform: &str,
        _recipient: &str,
        _file_path: &str,
        _caption: Option<&str>,
    ) -> Result<String, ToolError> {
        // Default: not supported
        Err(ToolError::ExecutionFailed(format!(
            "File sending not supported for platform '{platform}'"
        )))
    }

    /// Send several files; the caption goes with the first one. A backend with albums
    /// overrides this.
    async fn send_files(
        &self,
        platform: &str,
        recipient: &str,
        file_paths: &[String],
        caption: Option<&str>,
    ) -> Result<String, ToolError> {
        let mut caption = caption;
        let mut last = String::new();
        for path in file_paths {
            last = self
                .send_file(platform, recipient, path, caption.take())
                .await?;
        }
        Ok(last)
    }

    /// List available/registered platforms.
    async fn available_platforms(&self) -> Vec<String> {
        vec![]
    }
}

// ---------------------------------------------------------------------------
// Message splitting helper
// ---------------------------------------------------------------------------

/// Platform-specific message length limits.
fn platform_max_length(platform: &str) -> usize {
    match platform {
        "telegram" => 4096,
        "discord" => 2000,
        "slack" => 40000,
        "whatsapp" => 65536,
        "signal" => 65536,
        "email" => 1_000_000,
        "sms" => 1600,
        "matrix" => 65536,
        "mattermost" => 16383,
        _ => 4096, // conservative default
    }
}

/// Simple markdown-safe split. For the full implementation, see
/// `hermes_gateway::markdown_split::split_markdown`.
fn split_message(text: &str, max_len: usize) -> Vec<String> {
    if text.len() <= max_len {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut remaining = text;

    while !remaining.is_empty() {
        if remaining.len() <= max_len {
            chunks.push(remaining.to_string());
            break;
        }

        // Find a safe split point, never inside a multi-byte letter
        let limit = remaining.floor_char_boundary(max_len.min(remaining.len()));
        let search = &remaining[..limit];
        let split_at = search
            .rfind("\n\n")
            .map(|p| p + 1)
            .or_else(|| search.rfind('\n').map(|p| p + 1))
            .or_else(|| search.rfind(' ').map(|p| p + 1))
            .unwrap_or(limit);
        // One letter is wider than the limit: take it whole so the loop advances.
        let split_at = if split_at == 0 {
            remaining
                .chars()
                .next()
                .map_or(remaining.len(), char::len_utf8)
        } else {
            split_at
        };

        let (chunk, rest) = remaining.split_at(split_at);
        chunks.push(chunk.to_string());
        remaining = rest;
    }

    chunks
}

// ---------------------------------------------------------------------------
// SendMessageHandler — the tool the LLM invokes
// ---------------------------------------------------------------------------

/// Configuration for the send_message tool.
#[derive(Debug, Clone)]
pub struct SendMessageConfig {
    /// Default platform when recipient has no prefix.
    pub default_platform: Option<String>,
    /// Fallback platform if primary delivery fails.
    pub fallback_platform: Option<String>,
    /// Maximum retry attempts per delivery.
    pub max_retries: u32,
    /// Delay between retries.
    pub retry_delay: Duration,
    /// Whether to auto-split long messages.
    pub auto_split: bool,
}

impl Default for SendMessageConfig {
    fn default() -> Self {
        Self {
            default_platform: None,
            fallback_platform: None,
            max_retries: 2,
            retry_delay: Duration::from_secs(1),
            auto_split: true,
        }
    }
}

/// Tool for sending messages across platforms.
pub struct SendMessageHandler {
    private_chat: Option<String>,
    backend: Arc<dyn MessagingBackend>,
    config: SendMessageConfig,
}

impl SendMessageHandler {
    pub fn new(backend: Arc<dyn MessagingBackend>) -> Self {
        Self {
            private_chat: None,
            backend,
            config: SendMessageConfig::default(),
        }
    }

    pub fn with_config(backend: Arc<dyn MessagingBackend>, config: SendMessageConfig) -> Self {
        Self {
            backend,
            config,
            private_chat: None,
        }
    }

    pub fn with_private_chat(mut self, chat: Option<String>) -> Self {
        self.private_chat = chat;
        self
    }

    /// Deliver a message with retry and optional fallback.
    async fn deliver_with_retry(
        &self,
        channel: &ResolvedChannel,
        message: &str,
    ) -> Result<DeliveryResult, ToolError> {
        let max_len = platform_max_length(&channel.platform);
        // The Telegram adapter splits by itself: it counts UTF-16 units, not bytes, and keeps
        // code blocks whole.
        let chunks = if self.config.auto_split && channel.platform != "telegram" {
            split_message(message, max_len)
        } else {
            vec![message.to_string()]
        };

        let mut delivered = 0;
        let mut ids = Vec::new();
        let mut last_error: Option<String> = None;

        'parts: for (i, chunk) in chunks.iter().enumerate() {
            let mut attempts = 0;
            loop {
                attempts += 1;
                match self
                    .backend
                    .send(&channel.platform, &channel.chat_id, chunk)
                    .await
                {
                    Ok(answer) => {
                        if serde_json::from_str::<Value>(&answer)
                            .ok()
                            .is_some_and(|v| v["status"] == "pending")
                        {
                            return Err(ToolError::ExecutionFailed(
                                "Delivery not confirmed".into(),
                            ));
                        }
                        delivered += 1;
                        ids.extend(message_ids(&answer));
                        break;
                    }
                    Err(e) => {
                        last_error = Some(e.to_string());
                        // A timeout does not say whether the chat has the text: a second send
                        // could show it twice.
                        let maybe_sent = matches!(e, ToolError::Timeout(_));
                        if maybe_sent || attempts > self.config.max_retries {
                            tracing::warn!(
                                platform = %channel.platform,
                                chat_id = %channel.chat_id,
                                chunk = i,
                                attempts = attempts,
                                error = %e,
                                "Message delivery failed after retries"
                            );
                            // The next parts would leave a hole in the text.
                            break 'parts;
                        }
                        tracing::debug!(
                            platform = %channel.platform,
                            attempt = attempts,
                            error = %e,
                            "Retrying message delivery"
                        );
                        tokio::time::sleep(self.config.retry_delay).await;
                    }
                }
            }
        }

        let status = if delivered == chunks.len() {
            DeliveryStatus::Delivered
        } else if delivered > 0 {
            DeliveryStatus::PartiallyDelivered
        } else {
            DeliveryStatus::Failed
        };

        Ok(DeliveryResult {
            platform: channel.platform.clone(),
            chat_id: channel.chat_id.clone(),
            status,
            chunks_sent: delivered,
            message_ids: ids,
            error: if status != DeliveryStatus::Delivered {
                last_error
            } else {
                None
            },
        })
    }

    /// Try fallback platform if primary delivery failed.
    async fn try_fallback(
        &self,
        original_channel: &ResolvedChannel,
        message: &str,
        primary_result: &DeliveryResult,
    ) -> Option<DeliveryResult> {
        if primary_result.status == DeliveryStatus::Delivered {
            return None;
        }

        let fallback_platform = self.config.fallback_platform.as_deref()?;
        if fallback_platform == original_channel.platform {
            return None;
        }

        tracing::info!(
            primary = %original_channel.platform,
            fallback = %fallback_platform,
            "Primary delivery failed, trying fallback platform"
        );

        let fallback_channel = ResolvedChannel {
            platform: fallback_platform.to_string(),
            chat_id: original_channel.chat_id.clone(),
            display_name: original_channel.display_name.clone(),
        };

        match self.deliver_with_retry(&fallback_channel, message).await {
            Ok(result) => Some(result),
            Err(e) => {
                tracing::warn!(
                    fallback = %fallback_platform,
                    error = %e,
                    "Fallback delivery also failed"
                );
                None
            }
        }
    }
}

#[async_trait]
impl ToolHandler for SendMessageHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        use crate::topic_store::{one_new_topic, TopicStore};
        use hermes_core::session_topic::{current_session_topic, send_address};
        let invalid = |s: &str| ToolError::InvalidParams(s.into());
        let failed = |e: hermes_core::AgentError| ToolError::ExecutionFailed(e.to_string());
        let mut params = params;
        let session = SessionChat::current();
        let mut bound = current_session_topic();
        let telegram = params["platform"]
            .as_str()
            .is_some_and(|p| p.eq_ignore_ascii_case("telegram"))
            || ["channel", "recipient"].iter().any(|k| {
                params[*k]
                    .as_str()
                    .is_some_and(|s| s.trim().to_lowercase().starts_with("telegram:"))
            });
        if params.get("channel").is_some() && params.get("recipient").is_some() {
            return Err(invalid("Use channel or recipient, not both"));
        }
        if telegram {
            if let Some(id) = params["recipient"].as_i64() {
                params["recipient"] = json!(id.to_string());
            }
        }
        if telegram && bound.is_none() {
            if let Some(chat) = &session {
                let home = chat.home.clone().unwrap_or_else(hermes_config::hermes_home);
                match TopicStore::open(&home).and_then(|store| store.topics_of(chat.chat_id())) {
                    Ok(mut topics) => bound = topics.pop().map(|t| format!("telegram:{t}")),
                    Err(e) if self.private_chat.is_some() => return Err(failed(e)),
                    Err(e) => {
                        tracing::warn!("Cannot read the topic for an explicit destination: {e}")
                    }
                }
            }
        }
        if telegram && params.get("recipient").is_none() && params.get("channel").is_none() {
            params["recipient"] = json!(bound
                .as_deref()
                .ok_or_else(|| invalid("No session topic"))?);
        }
        if let (Some(platform), Some(address)) =
            (params["platform"].as_str(), params["channel"].as_str())
        {
            if !address
                .split_once(':')
                .is_some_and(|(p, _)| p.eq_ignore_ascii_case(platform))
            {
                return Err(invalid("Conflicting channel and platform"));
            }
            params.as_object_mut().unwrap().remove("platform");
        }

        // Resolve the channel
        let message = params["message"]
            .as_str()
            .ok_or_else(|| invalid("Missing 'message' parameter"))?;
        if message.trim().is_empty() {
            return Err(invalid("Message cannot be empty"));
        }
        let channel = if let Some(platform) = params.get("platform").and_then(|v| v.as_str()) {
            let recipient = params
                .get("recipient")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ToolError::InvalidParams("Missing 'recipient' parameter".into()))?;
            let platform = platform.to_lowercase();
            // A model often writes the whole address into `recipient`: the name of the platform
            // is no part of the chat id.
            let chat_id = match recipient.trim().split_once(':') {
                Some((prefix, id)) if prefix.trim().to_lowercase() == platform => id.trim(),
                _ => recipient,
            };
            ResolvedChannel {
                platform,
                chat_id: chat_id.to_string(),
                display_name: None,
            }
        } else if let Some(channel_ref) = params.get("channel").and_then(|v| v.as_str()) {
            resolve_channel(channel_ref, self.config.default_platform.as_deref())?
        } else if let Some(recipient) = params.get("recipient").and_then(|v| v.as_str()) {
            resolve_channel(recipient, self.config.default_platform.as_deref())?
        } else {
            return Err(ToolError::InvalidParams(
                "Must provide either 'platform'+'recipient' or 'channel' parameter".into(),
            ));
        };

        let mut channel = channel;
        if channel.platform != "telegram"
            && (params.get("new_topic").is_some() || params.get("thread_id").is_some())
        {
            return Err(invalid("Topic parameters require Telegram"));
        }
        if channel.platform == "telegram" {
            if let Some(value) = params.get("new_topic") {
                let name = value
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.chars().count() <= 128)
                    .ok_or_else(|| invalid("Invalid topic name"))?;
                let chat = session
                    .as_ref()
                    .ok_or_else(|| invalid("No terminal session"))?;
                let id = &channel.chat_id;
                if bound.is_some()
                    || chat.child_id().is_some()
                    || params.get("thread_id").is_some()
                    || params.get("file").is_some()
                    || params.get("files").is_some()
                    || self.private_chat.as_ref() != Some(id)
                    || !id.parse::<i64>().is_ok_and(|n| n > 0)
                {
                    return Err(invalid("Create a topic only in the configured private chat of a new terminal session"));
                }
                let home = chat.home.clone().unwrap_or_else(hermes_config::hermes_home);
                let owner = chat.clone();
                let _lock = tokio::task::spawn_blocking(move || one_new_topic(&owner))
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
                    .map_err(failed)?
                    .ok_or_else(|| invalid("Cannot lock the session topic"))?;
                if !TopicStore::open(&home)
                    .map_err(failed)?
                    .topics_of(chat.chat_id())
                    .map_err(failed)?
                    .is_empty()
                {
                    return Err(invalid("Session already has a topic"));
                }
                let topic = self.backend.create_topic(id, name).await?;
                if !crate::topic_store::is_private_topic(&topic)
                    || !topic.starts_with(&format!("{id}:"))
                {
                    return Err(invalid("Unexpected Telegram topic"));
                }
                let claimed = TopicStore::open(&home)
                    .and_then(|store| store.claim(&topic, chat.chat_id(), &home, &chat.cwd))
                    .map_err(|e| {
                        ToolError::ExecutionFailed(format!(
                            "Created telegram:{topic}, binding failed: {e}"
                        ))
                    })?;
                if !claimed {
                    return Err(invalid("Topic already belongs to another session"));
                }
                channel.chat_id = topic;
            } else if let Some(thread) = params.get("thread_id") {
                let id = thread
                    .as_i64()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| invalid("Invalid thread_id"))?;
                if channel.chat_id.contains(':') || channel.chat_id.parse::<i64>().is_err() {
                    return Err(invalid("thread_id requires a plain chat id"));
                }
                channel.chat_id = format!("{}:{id}", channel.chat_id);
            }
            channel.chat_id = send_address(&channel.chat_id, bound.as_deref())
                .map_err(ToolError::InvalidParams)?;
            if bound
                .as_deref()
                .is_some_and(|t| !t.is_empty() && t != format!("telegram:{}", channel.chat_id))
            {
                return Err(invalid("Destination differs from the session topic"));
            }
            if session.is_some() && channel.chat_id.parse::<i64>().is_ok_and(|n| n > 0) {
                return Err(invalid("Use a private topic instead of the chat root"));
            }
            if bound.as_deref() == Some("") && topic_store::is_private_topic(&channel.chat_id) {
                return Err(invalid("This Telegram session has no private topic"));
            }
            if bound.is_none() && params.get("new_topic").is_none() && session.is_some() {
                if let Some(id) = &self.private_chat {
                    if !channel.chat_id.starts_with(&format!("{id}:"))
                        || !topic_store::is_private_topic(&channel.chat_id)
                    {
                        return Err(invalid("Expected a topic in the configured private chat"));
                    }
                    if let Some(chat) = &session {
                        let home = chat.home.clone().unwrap_or_else(hermes_config::hermes_home);
                        if TopicStore::open(&home)
                            .map_err(failed)?
                            .owner(&channel.chat_id)
                            .map_err(failed)?
                            .is_some_and(|o| o.session_id != chat.chat_id())
                        {
                            return Err(invalid("Topic belongs to another session"));
                        }
                    }
                }
            }
        }

        // On Telegram the user sees which agent writes, and a reply finds that agent.
        let sender = session
            .filter(|_| channel.platform == "telegram")
            .map(|chat| (agent_label(&chat), chat));

        // Handle file attachments
        let mut file_paths: Vec<String> = params
            .get("files")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(file_path) = params.get("file").and_then(|v| v.as_str()) {
            file_paths.insert(0, file_path.to_string());
        }
        let guard = crate::credential_guard::CredentialGuard::new();
        for path in &file_paths {
            guard.check_read_access(std::path::Path::new(path))?;
        }
        if !file_paths.is_empty() {
            // An upload publishes the file: what the agent may not read, it may not send.
            // A link is judged by its own name and by the file behind it.
            let guard = CredentialGuard::new();
            for path in file_paths.iter().map(Path::new) {
                guard.check_read_access(path)?;
                crate::guarded_files::check_read_access(path)?;
                if let Ok(target) = std::fs::canonicalize(path) {
                    guard.check_read_access(&target)?;
                }
            }
            let caption = params.get("caption").and_then(|v| v.as_str());
            let caption = match &sender {
                Some((label, _)) => Some(with_label(label, caption.unwrap_or_default())),
                None => caption.map(str::to_string),
            };
            let file_result = self
                .backend
                .send_files(
                    &channel.platform,
                    &channel.chat_id,
                    &file_paths,
                    caption.as_deref(),
                )
                .await;

            if let (Ok(answer), Some((author, chat))) = (&file_result, &sender) {
                let text = caption.unwrap_or_default();
                remember_sent(chat, author, &channel.chat_id, message_ids(answer), text);
            }
            return match file_result {
                Ok(result) => Ok(json!({
                    "status": "delivered",
                    "platform": channel.platform,
                    "recipient": channel.chat_id,
                    "channel": format!("{}:{}", channel.platform, channel.chat_id),
                    "type": "file",
                    "files": file_paths,
                    "result": result,
                })
                .to_string()),
                Err(e) => Ok(json!({
                    "status": "failed",
                    "platform": channel.platform,
                    "recipient": channel.chat_id,
                    "type": "file",
                    "error": e.to_string(),
                })
                .to_string()),
            };
        }

        // Deliver text message with retry
        let marked = sender.as_ref().map(|(label, _)| with_label(label, message));
        let message = marked.as_deref().unwrap_or(message);
        let result = self.deliver_with_retry(&channel, message).await?;
        if let Some((author, chat)) = sender
            .as_ref()
            .filter(|_| result.status == DeliveryStatus::Delivered)
        {
            let ids = result.message_ids.clone();
            remember_sent(chat, author, &channel.chat_id, ids, message.to_string());
        }

        // Try fallback if needed
        let fallback_result = self.try_fallback(&channel, message, &result).await;

        let final_status = if result.status == DeliveryStatus::Delivered {
            &result
        } else if let Some(ref fb) = fallback_result {
            if fb.status == DeliveryStatus::Delivered {
                fb
            } else {
                &result
            }
        } else {
            &result
        };

        Ok(json!({
            "status": format!("{:?}", final_status.status).to_lowercase(),
            "platform": final_status.platform,
            "recipient": final_status.chat_id,
            "channel": format!("{}:{}", final_status.platform, final_status.chat_id),
            "thread_id": final_status.chat_id.split_once(':').and_then(|(_, t)| t.parse::<i64>().ok()),
            "message_ids": final_status.message_ids,
            "chunks_sent": final_status.chunks_sent,
            "error": final_status.error,
            "fallback_used": fallback_result.as_ref().map(|fb| fb.status == DeliveryStatus::Delivered).unwrap_or(false),
            "fallback_platform": fallback_result.as_ref().map(|fb| &fb.platform),
        })
        .to_string())
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "platform".into(),
            json!({
                "type": "string",
                "description": "Platform to send the message on (e.g. 'telegram', 'discord', 'slack'). \
                                Can be omitted if 'channel' uses platform:id format.",
                "enum": ["telegram", "discord", "slack", "whatsapp", "signal", "email", "sms",
                         "matrix", "mattermost", "weixin", "dingtalk", "feishu", "qqbot",
                         "bluebubbles", "webhook"]
            }),
        );
        props.insert(
            "recipient".into(),
            json!({
                "type": "string",
                "description": "Recipient identifier (chat ID, user ID, email, phone number). \
                                Can also use 'platform:id' format (e.g. 'telegram:<chat_id>'). \
                                Use only an address from the system prompt, the conversation or the user. \
                                Never use an example."
            }),
        );
        props.insert(
            "channel".into(),
            json!({
                "type": "string",
                "description": "Channel reference in 'platform:id' format (e.g. 'telegram:<chat_id>', \
                                'discord:channel_id'). Alternative to separate platform+recipient. \
                                Use only an address from the system prompt, the conversation or the user. \
                                Never use an example."
            }),
        );
        props.insert(
            "message".into(),
            json!({
                "type": "string",
                "description": "Message content to send. Supports Markdown formatting; \
                                automatically converted to platform-specific format."
            }),
        );
        props.insert(
            "file".into(),
            json!({
                "type": "string",
                "description": "Path to a file to send as attachment (image, audio, document)."
            }),
        );
        props.insert(
            "files".into(),
            json!({
                "type": "array",
                "items": { "type": "string" },
                "description": "Paths to several files. On Telegram pictures arrive as one album."
            }),
        );
        props.insert(
            "caption".into(),
            json!({
                "type": "string",
                "description": "Caption for file attachments."
            }),
        );

        props.insert("thread_id".into(), json!({"type":"integer","minimum":1,"description":"Existing Telegram topic ID with a plain recipient."}));
        props.insert("new_topic".into(), json!({"type":"string","description":"Title for the first report in a new private Telegram topic. Reuse the returned channel afterwards."}));
        tool_schema(
            "send_message",
            "Send a message or file to a recipient on any supported platform. \
             Supports Telegram, Discord, Slack, WhatsApp, Signal, Email, SMS, Matrix, \
             and more. Long messages are automatically split at safe markdown boundaries. \
             Failed deliveries are retried and can fall back to an alternate platform.",
            JsonSchema::object(props, vec!["message".into()]),
        )
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    // -- Channel resolution tests --------------------------------------------

    #[test]
    fn resolve_platform_prefix() {
        let ch = resolve_channel("telegram:12345", None).unwrap();
        assert_eq!(ch.platform, "telegram");
        assert_eq!(ch.chat_id, "12345");
    }

    #[test]
    fn resolve_discord_prefix() {
        let ch = resolve_channel("discord:channel_abc", None).unwrap();
        assert_eq!(ch.platform, "discord");
        assert_eq!(ch.chat_id, "channel_abc");
    }

    #[test]
    fn resolve_email() {
        let ch = resolve_channel("user@example.com", None).unwrap();
        assert_eq!(ch.platform, "email");
        assert_eq!(ch.chat_id, "user@example.com");
    }

    #[test]
    fn resolve_phone() {
        let ch = resolve_channel("+1-234-567-8900", None).unwrap();
        assert_eq!(ch.platform, "sms");
    }

    #[test]
    fn resolve_bare_id_with_default() {
        let ch = resolve_channel("12345", Some("telegram")).unwrap();
        assert_eq!(ch.platform, "telegram");
        assert_eq!(ch.chat_id, "12345");
    }

    #[test]
    fn resolve_bare_id_without_default_fails() {
        let err = resolve_channel("12345", None).unwrap_err();
        assert!(err.to_string().contains("Cannot resolve"));
    }

    #[test]
    fn resolve_empty_fails() {
        let err = resolve_channel("", None).unwrap_err();
        assert!(err.to_string().contains("Empty"));
    }

    #[test]
    fn resolve_at_username_with_default() {
        let ch = resolve_channel("@username", Some("telegram")).unwrap();
        assert_eq!(ch.platform, "telegram");
        assert_eq!(ch.chat_id, "@username");
    }

    // -- Message splitting tests ---------------------------------------------

    #[test]
    fn split_short_message() {
        let chunks = split_message("hello", 100);
        assert_eq!(chunks, vec!["hello"]);
    }

    #[test]
    fn split_at_paragraph() {
        let text = "paragraph one\n\nparagraph two is here";
        let chunks = split_message(text, 20);
        assert!(chunks.len() >= 2);
        assert!(chunks[0].contains("paragraph one"));
    }

    #[test]
    fn split_at_newline() {
        let text = "line one\nline two is longer than limit";
        let chunks = split_message(text, 15);
        assert!(chunks.len() >= 2);
    }

    #[test]
    fn split_does_not_cut_inside_a_letter() {
        let emoji = format!("{}🙂{}", "a".repeat(4095), "b".repeat(50));
        let cyrillic = "ж".repeat(6000);
        for text in [emoji, cyrillic] {
            let chunks = split_message(&text, 4095);
            assert_eq!(chunks.concat(), text);
            assert!(chunks.iter().all(|c| !c.is_empty() && c.len() <= 4095));
        }
        assert_eq!(split_message("🙂🙂", 3).concat(), "🙂🙂");
    }

    #[test]
    fn split_at_space() {
        let text = "word1 word2 word3 word4 word5";
        let chunks = split_message(text, 12);
        assert!(chunks.len() >= 2);
        // Should not split mid-word
        for chunk in &chunks {
            assert!(!chunk.starts_with(' '));
        }
    }

    #[test]
    fn platform_limits() {
        assert_eq!(platform_max_length("telegram"), 4096);
        assert_eq!(platform_max_length("discord"), 2000);
        assert_eq!(platform_max_length("sms"), 1600);
        assert_eq!(platform_max_length("unknown"), 4096);
    }

    // -- Mock backends -------------------------------------------------------

    struct MockMessagingBackend {
        send_count: AtomicU32,
    }

    impl MockMessagingBackend {
        fn new() -> Self {
            Self {
                send_count: AtomicU32::new(0),
            }
        }
    }

    #[async_trait]
    impl MessagingBackend for MockMessagingBackend {
        async fn send(
            &self,
            platform: &str,
            recipient: &str,
            message: &str,
        ) -> Result<String, ToolError> {
            self.send_count.fetch_add(1, Ordering::Relaxed);
            Ok(json!({
                "status": "delivered",
                "platform": platform,
                "recipient": recipient,
                "length": message.len(),
            })
            .to_string())
        }

        async fn send_file(
            &self,
            platform: &str,
            recipient: &str,
            file_path: &str,
            caption: Option<&str>,
        ) -> Result<String, ToolError> {
            Ok(json!({
                "status": "delivered",
                "platform": platform,
                "recipient": recipient,
                "file": file_path,
                "caption": caption,
            })
            .to_string())
        }

        async fn available_platforms(&self) -> Vec<String> {
            vec!["telegram".into(), "discord".into(), "slack".into()]
        }
    }

    /// Backend that fails N times then succeeds.
    struct RetryMockBackend {
        fail_count: AtomicU32,
        max_failures: u32,
    }

    impl RetryMockBackend {
        fn new(max_failures: u32) -> Self {
            Self {
                fail_count: AtomicU32::new(0),
                max_failures,
            }
        }
    }

    #[async_trait]
    impl MessagingBackend for RetryMockBackend {
        async fn send(
            &self,
            platform: &str,
            recipient: &str,
            _message: &str,
        ) -> Result<String, ToolError> {
            let n = self.fail_count.fetch_add(1, Ordering::Relaxed);
            if n < self.max_failures {
                return Err(ToolError::ExecutionFailed(format!(
                    "Simulated failure #{n}"
                )));
            }
            Ok(
                json!({"status": "delivered", "platform": platform, "recipient": recipient})
                    .to_string(),
            )
        }
    }

    // -- Handler tests -------------------------------------------------------

    #[tokio::test]
    async fn handler_send_with_platform_and_recipient() {
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        let result = handler
            .execute(json!({
                "platform": "telegram",
                "recipient": "12345",
                "message": "Hello!"
            }))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(v["status"], "delivered");
        assert_eq!(v["platform"], "telegram");
        assert_eq!(v["recipient"], "12345");
    }

    #[tokio::test]
    async fn a_recipient_that_repeats_its_platform_is_the_same_chat() {
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        for recipient in ["telegram:12345", "Telegram:12345", " telegram:12345 "] {
            let result = handler
                .execute(json!({
                    "platform": "telegram",
                    "recipient": recipient,
                    "message": "Hello!"
                }))
                .await
                .unwrap();
            let v: Value = serde_json::from_str(&result).unwrap();
            assert_eq!(v["recipient"], "12345", "{recipient}");
        }
    }

    #[tokio::test]
    async fn handler_send_with_channel_ref() {
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        let result = handler
            .execute(json!({
                "channel": "discord:channel_abc",
                "message": "Hello Discord!"
            }))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(v["status"], "delivered");
        assert_eq!(v["platform"], "discord");
        assert_eq!(v["recipient"], "channel_abc");
    }

    #[tokio::test]
    async fn a_protected_file_is_not_attached() {
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        for key in ["file", "files"] {
            let path = "/tmp/project/.ssh/id_rsa";
            let mut params = json!({"platform": "telegram", "recipient": "12345", "message": "m"});
            params[key] = if key == "file" {
                json!(path)
            } else {
                json!(["/tmp/image.png", path])
            };
            let error = handler.execute(params).await.unwrap_err().to_string();
            assert!(error.contains("Access denied"), "{error}");
        }
    }

    #[tokio::test]
    async fn handler_send_file() {
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        let result = handler
            .execute(json!({
                "platform": "telegram",
                "recipient": "12345",
                "message": "See attached",
                "file": "/tmp/image.png",
                "caption": "A photo"
            }))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(v["status"], "delivered");
        assert_eq!(v["type"], "file");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_credential_file_is_never_uploaded() {
        let folder = tempfile::tempdir().unwrap();
        let secret = folder.path().join(".env");
        std::fs::write(&secret, "TOKEN=x").unwrap();
        let link = folder.path().join("notes.txt");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let plain = folder.path().join("plain.txt");
        std::fs::write(&plain, "x").unwrap();
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        let send = |files: Value| {
            handler.execute(json!({
                "platform": "telegram",
                "recipient": "12345",
                "message": "See attached",
                "files": files,
            }))
        };

        for files in [json!([secret]), json!([plain, link])] {
            let refused = send(files).await.unwrap_err().to_string();
            assert!(refused.contains("protected"), "{refused}");
        }
        assert!(send(json!([plain])).await.is_ok());
    }

    #[tokio::test]
    async fn handler_missing_message() {
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        let err = handler
            .execute(json!({"platform": "telegram", "recipient": "12345"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Missing 'message'"));
    }

    #[tokio::test]
    async fn handler_empty_message() {
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        let err = handler
            .execute(json!({"platform": "telegram", "recipient": "12345", "message": "  "}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("empty"));
    }

    #[tokio::test]
    async fn handler_missing_recipient() {
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        let err = handler
            .execute(json!({"message": "hello"}))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("platform")
                || err.to_string().contains("recipient")
                || err.to_string().contains("channel")
        );
    }

    #[tokio::test]
    async fn handler_retry_succeeds() {
        let backend = Arc::new(RetryMockBackend::new(1)); // fail once, then succeed
        let handler = SendMessageHandler::with_config(
            backend,
            SendMessageConfig {
                max_retries: 2,
                retry_delay: Duration::from_millis(1),
                ..Default::default()
            },
        );
        let result = handler
            .execute(json!({
                "platform": "telegram",
                "recipient": "12345",
                "message": "Hello!"
            }))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(v["status"], "delivered");
    }

    #[tokio::test]
    async fn handler_retry_exhausted() {
        let backend = Arc::new(RetryMockBackend::new(100)); // always fail
        let handler = SendMessageHandler::with_config(
            backend,
            SendMessageConfig {
                max_retries: 1,
                retry_delay: Duration::from_millis(1),
                ..Default::default()
            },
        );
        let result = handler
            .execute(json!({
                "platform": "telegram",
                "recipient": "12345",
                "message": "Hello!"
            }))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(v["status"], "failed");
        assert!(v["error"].as_str().unwrap().contains("Simulated"));
    }

    #[tokio::test]
    async fn handler_auto_split_long_message() {
        let backend = Arc::new(MockMessagingBackend::new());
        let handler = SendMessageHandler::new(backend.clone());
        // Create a message longer than SMS limit (1600)
        let long_msg = "x".repeat(3000);
        let result = handler
            .execute(json!({
                "platform": "sms",
                "recipient": "+1234567890",
                "message": long_msg
            }))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(v["status"], "delivered");
        // Should have sent multiple chunks
        assert!(v["chunks_sent"].as_u64().unwrap() >= 2);
    }

    /// Backend that records every send; the n-th send fails with the n-th script entry.
    #[derive(Default)]
    struct ScriptedBackend {
        script: std::sync::Mutex<std::collections::VecDeque<Option<ToolError>>>,
        sent: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait]
    impl MessagingBackend for ScriptedBackend {
        async fn send(&self, _: &str, _: &str, message: &str) -> Result<String, ToolError> {
            self.sent.lock().unwrap().push(message.to_string());
            match self.script.lock().unwrap().pop_front().flatten() {
                Some(error) => Err(error),
                None => Ok("{}".into()),
            }
        }
    }

    async fn send_scripted(
        platform: &str,
        message: &str,
        script: Vec<Option<ToolError>>,
    ) -> (Value, Vec<String>) {
        let backend = Arc::new(ScriptedBackend {
            script: std::sync::Mutex::new(script.into()),
            ..Default::default()
        });
        let handler = SendMessageHandler::with_config(
            backend.clone(),
            SendMessageConfig {
                max_retries: 1,
                retry_delay: Duration::from_millis(1),
                ..Default::default()
            },
        );
        let result = handler
            .execute(json!({ "platform": platform, "recipient": "42", "message": message }))
            .await
            .unwrap();
        let sent = backend.sent.lock().unwrap().clone();
        (serde_json::from_str(&result).unwrap(), sent)
    }

    /// The Telegram adapter counts UTF-16 units and keeps code blocks whole: a cut by bytes
    /// here would halve a Russian text before the adapter sees it.
    #[tokio::test]
    async fn a_long_telegram_text_goes_to_the_adapter_whole() {
        let text = "ж".repeat(6000);
        let (result, sent) = send_scripted("telegram", &text, vec![]).await;
        assert_eq!(result["status"], "delivered");
        assert_eq!(sent, vec![text]);
    }

    /// The chat may hold a message whose answer was lost: a second send would show it twice.
    #[tokio::test]
    async fn a_send_with_a_lost_answer_is_not_repeated() {
        let lost = ToolError::Timeout("no answer".into());
        let (result, sent) = send_scripted("telegram", "hi", vec![Some(lost)]).await;
        assert_eq!(result["status"], "failed");
        assert_eq!(sent.len(), 1, "{sent:?}");
    }

    /// An agent that names the root of its own chat reaches the topic of its session.
    #[tokio::test]
    async fn a_send_to_the_chat_root_goes_to_the_topic_of_the_session() {
        let topic = Some("telegram:42:7".to_string());
        let send = send_scripted("telegram", "hi", vec![]);
        let (result, sent) = hermes_core::session_topic::scope_session_topic(topic, send).await;
        assert_eq!(result["status"], "delivered");
        assert_eq!(result["recipient"], "42:7");
        assert_eq!(sent.len(), 1);
    }

    /// A reply to any message of a sub-agent finds that sub-agent: the second part of a long
    /// text and a file too.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the lock keeps HERMES_HOME for this test until it ends
    async fn a_message_that_cannot_be_saved_is_still_reported_as_sent() {
        let dir = tempfile::tempdir().unwrap();
        let _home = crate::approval::HomeScope::set(dir.path());
        // The database cannot be opened: its name is taken by a folder.
        std::fs::create_dir(dir.path().join("telegram_topics.db")).unwrap();
        let handler = SendMessageHandler::new(Arc::new(Ids));
        let params = json!({"platform": "telegram", "recipient": "42:7", "message": "done"});
        let answer = hermes_core::session_scope::SESSION
            .scope("a".to_string(), handler.execute(params))
            .await
            .unwrap();
        // An error here makes the agent send the same text a second time.
        assert!(answer.contains("delivered"), "{answer}");
    }

    /// A backend that gives the ids of the sent messages, as Telegram does.
    struct Ids;

    #[async_trait]
    impl MessagingBackend for Ids {
        async fn send(&self, _: &str, _: &str, _: &str) -> Result<String, ToolError> {
            Ok(r#"{"message_ids":["10","11"]}"#.into())
        }
        async fn send_files(
            &self,
            _: &str,
            _: &str,
            _: &[String],
            _: Option<&str>,
        ) -> Result<String, ToolError> {
            Ok(r#"{"message_ids":["12","13"]}"#.into())
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the lock keeps HERMES_HOME for this test until it ends
    async fn a_reply_to_a_part_or_a_file_finds_the_agent_that_sent_it() {
        let dir = tempfile::tempdir().unwrap();
        let _home = crate::approval::HomeScope::set(dir.path());
        let _open = topic_store::lock_chat(dir.path(), "a").unwrap().unwrap();
        let file = dir.path().join("plan.txt");
        std::fs::write(&file, "x").unwrap();
        let handler = SendMessageHandler::new(Arc::new(Ids));
        let send = async {
            for extra in [json!({}), json!({"file": file, "caption": "plan"})] {
                let mut params =
                    json!({"platform": "telegram", "recipient": "42:7", "message": "done"});
                params
                    .as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                handler.execute(params).await.unwrap();
            }
        };
        hermes_core::session_scope::SESSION
            .scope("a::subagent-1".to_string(), send)
            .await;

        let store = topic_store::TopicStore::open(dir.path()).unwrap();
        for id in [10, 11, 12, 13] {
            let child = store.child_of("42:7", id).unwrap();
            assert_eq!(child.as_deref(), Some("subagent-1"), "message {id}");
        }
        let texts: Vec<String> = store
            .recent("a", 10)
            .unwrap()
            .into_iter()
            .map(|message| message.text)
            .filter(|text| !text.is_empty())
            .collect();
        assert_eq!(texts, ["[subagent] done", "[subagent] plan"]);
    }

    /// A text with a hole in the middle is worse than a text that ends early.
    #[tokio::test]
    async fn no_part_is_sent_after_a_failed_part() {
        let refused = || Some(ToolError::ExecutionFailed("refused".into()));
        let script = vec![None, refused(), refused()];
        let (result, sent) = send_scripted("sms", &"x".repeat(4000), script).await;
        assert_eq!(result["status"], "partiallydelivered");
        assert_eq!(result["chunks_sent"], 1);
        assert_eq!(sent.len(), 3, "part 1, then part 2 two times");
    }

    #[tokio::test]
    async fn one_topic_survives_first_delivery_failure() {
        struct Bot(AtomicU32);
        #[async_trait]
        impl MessagingBackend for Bot {
            async fn create_topic(&self, chat: &str, name: &str) -> Result<String, ToolError> {
                assert_eq!((chat, name), ("42", "Build"));
                tokio::task::yield_now().await;
                Ok("42:7".into())
            }
            async fn send(&self, _: &str, to: &str, _: &str) -> Result<String, ToolError> {
                assert_eq!(to, "42:7");
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(ToolError::Timeout("lost reply".into()));
                }
                Ok(json!({"status":"sent","message_ids":[11]}).to_string())
            }
        }
        let home = tempfile::tempdir().unwrap();
        let _home = crate::approval::HomeScope::set(home.path());
        let handler = SendMessageHandler::new(Arc::new(Bot(AtomicU32::new(0))))
            .with_private_chat(Some("42".into()));
        let call = |session: &str, params| {
            hermes_core::session_scope::SESSION.scope(session.to_string(), handler.execute(params))
        };
        let first =
            json!({"platform":"telegram","recipient":"42","new_topic":"Build","message":"start"});
        let (a, b) = tokio::join!(call("chat", first.clone()), call("chat", first));
        assert_ne!(a.is_ok(), b.is_ok(), "{a:?} {b:?}");
        let result: Value = serde_json::from_str(&a.or(b).unwrap()).unwrap();
        assert_eq!(result["channel"], "telegram:42:7");
        assert_eq!(result["status"], "failed");
        let follow = json!({"platform":"telegram","message":"done"});
        let result: Value =
            serde_json::from_str(&call("chat::subagent-1", follow).await.unwrap()).unwrap();
        assert_eq!(result["message_ids"], json!([11]));
        for params in [
            json!({"channel":"telegram:42:7","message":"foreign"}),
            json!({"platform":"telegram","recipient":"42","message":"root"}),
            json!({"platform":"telegram","recipient":"42","new_topic":"x","thread_id":7,"message":"conflict"}),
            json!({"platform":"telegram","recipient":"43","new_topic":"x","message":"wrong chat"}),
        ] {
            assert!(call("other", params).await.is_err());
        }
        assert!(
            call("chat", json!({"channel":"telegram:42:8","message":"other"}))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn telegram_thread_is_part_of_destination() {
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        let params = json!({"platform":"telegram","recipient":42,"thread_id":7,"message":"hi"});
        let answer = handler.execute(params.clone()).await.unwrap();
        let result: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(result["recipient"], "42:7");
        let other = hermes_core::session_topic::scope_session_topic(
            Some("telegram:42:8".into()),
            handler.execute(params),
        )
        .await;
        assert!(other.is_err());
    }

    #[tokio::test]
    async fn handler_schema() {
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        let schema = handler.schema();
        assert_eq!(schema.name, "send_message");
        assert!(schema.description.contains("platform"));
    }

    #[tokio::test]
    async fn schema_descriptions_give_no_real_looking_address_to_copy() {
        let handler = SendMessageHandler::new(Arc::new(MockMessagingBackend::new()));
        let schema = serde_json::to_string(&handler.schema()).unwrap();
        // A local model took `telegram:12345` for the user's address and reported a send.
        assert!(!schema.contains("telegram:12345"), "{schema}");
        assert!(schema.contains("telegram:<chat_id>"), "{schema}");
        assert!(
            schema.contains(
                "Use only an address from the system prompt, the conversation or the user. Never use an example."
            ),
            "{schema}"
        );
    }

    #[tokio::test]
    async fn handler_fallback_on_failure() {
        let backend = Arc::new(RetryMockBackend::new(100)); // always fail
        let handler = SendMessageHandler::with_config(
            backend,
            SendMessageConfig {
                max_retries: 0,
                retry_delay: Duration::from_millis(1),
                fallback_platform: Some("email".into()),
                ..Default::default()
            },
        );
        // Both primary and fallback will fail (same backend), but fallback should be attempted
        let result = handler
            .execute(json!({
                "platform": "telegram",
                "recipient": "12345",
                "message": "Hello!"
            }))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&result).unwrap();
        // Primary failed, fallback also failed (same mock), but fallback was attempted
        assert_eq!(v["status"], "failed");
    }
}
