use std::sync::Arc;

use hermes_config::{extra_string, platform_token_or_extra, GatewayConfig, PlatformConfig};
use hermes_core::session_topic::SessionChat;
use hermes_core::{AgentError, ToolHandler};
use hermes_gateway::gateway::GatewayConfig as RuntimeGatewayConfig;
use hermes_gateway::platforms::api_server::{ApiServerAdapter, ApiServerConfig};
use hermes_gateway::platforms::bluebubbles::{BlueBubblesAdapter, BlueBubblesConfig};
use hermes_gateway::platforms::dingtalk::{DingTalkAdapter, DingTalkConfig};
use hermes_gateway::platforms::discord::{DiscordAdapter, DiscordConfig};
use hermes_gateway::platforms::email::{EmailAdapter, EmailConfig};
use hermes_gateway::platforms::feishu::{FeishuAdapter, FeishuConfig};
use hermes_gateway::platforms::homeassistant::{HomeAssistantAdapter, HomeAssistantConfig};
use hermes_gateway::platforms::matrix::{MatrixAdapter, MatrixConfig};
use hermes_gateway::platforms::mattermost::{MattermostAdapter, MattermostConfig};
use hermes_gateway::platforms::qqbot::{QqBotAdapter, QqBotConfig};
use hermes_gateway::platforms::signal::{SignalAdapter, SignalConfig};
use hermes_gateway::platforms::slack::{SlackAdapter, SlackConfig};
use hermes_gateway::platforms::sms::{SmsAdapter, SmsConfig};
use hermes_gateway::platforms::telegram::{
    FloodWait, FloodWaitNotice, TelegramAdapter, TelegramConfig,
};
use hermes_gateway::platforms::webhook::{WebhookAdapter, WebhookConfig};
use hermes_gateway::platforms::wecom::{WeComAdapter, WeComConfig};
use hermes_gateway::platforms::weixin::{WeChatAdapter, WeixinConfig};
use hermes_gateway::platforms::whatsapp::{WhatsAppAdapter, WhatsAppConfig};
use hermes_gateway::{
    evaluate_gateway_requirements, DmManager, Gateway, RequirementScope, RequirementSeverity,
    SessionManager,
};
use hermes_tools::agent_label::{agent_label, with_label};
use hermes_tools::tools::messaging::SendMessageHandler;
use hermes_tools::topic_store::{self, Sent};
use hermes_tools::ToolRegistry;

fn extra_bool(platform_cfg: &PlatformConfig, key: &str, default: bool) -> bool {
    platform_cfg
        .extra
        .get(key)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

fn extra_u16(platform_cfg: &PlatformConfig, key: &str, default: u16) -> u16 {
    platform_cfg
        .extra
        .get(key)
        .and_then(|v| v.as_u64())
        .and_then(|v| u16::try_from(v).ok())
        .unwrap_or(default)
}

/// Telegram adapter settings of a `telegram` platform block.
///
/// `None` when the block has no bot token. Shared by the live gateway
/// (`register_outbound_adapters`) and `hermes-rs send`.
fn telegram_config_from_platform(platform_cfg: &PlatformConfig) -> Option<TelegramConfig> {
    let token = platform_token_or_extra(platform_cfg)?;
    let polling = platform_cfg
        .extra
        .get("polling")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    // The model writes Markdown: render it unless the operator asked for HTML or turned
    // rendering off.
    let parse_html = extra_bool(platform_cfg, "parse_html", false);
    let parse_markdown = extra_bool(platform_cfg, "parse_markdown", !parse_html);
    let poll_timeout = platform_cfg
        .extra
        .get("poll_timeout")
        .and_then(|v| v.as_u64())
        .unwrap_or(30);
    Some(TelegramConfig {
        token,
        webhook_url: platform_cfg.webhook_url.clone(),
        polling,
        proxy: Default::default(),
        parse_markdown,
        parse_html,
        poll_timeout,
        bot_username: None,
    })
}

/// A Telegram adapter that talks to the Bot API server of the config.
fn telegram_adapter(
    telegram_cfg: TelegramConfig,
    platform_cfg: Option<&PlatformConfig>,
) -> Result<TelegramAdapter, hermes_core::GatewayError> {
    match platform_cfg {
        Some(platform_cfg) => TelegramAdapter::for_platform(telegram_cfg, platform_cfg),
        None => TelegramAdapter::new(telegram_cfg),
    }
}

/// Telegram adapter for `hermes-rs send`.
///
/// The token comes from `TELEGRAM_BOT_TOKEN` (environment or `.env`, which the config
/// loader already put into the environment), else from the `telegram` block of the
/// loaded config; the other settings come from that block. The `enabled` flag is not
/// required: sending needs only the token. Only `send` prefers the environment: the
/// gateway keeps the config token, because two processes polling one bot break each other.
pub fn telegram_adapter_for_send(config: &GatewayConfig) -> Result<TelegramAdapter, AgentError> {
    let from_env = std::env::var("TELEGRAM_BOT_TOKEN").ok();
    let adapter = telegram_adapter_for_send_with_token(config, from_env.as_deref())?;
    // The wait of a rate limit can outlast a `timeout` around the command: tell it on stderr.
    Ok(adapter.with_flood_wait_notice(flood_wait_notice(std::io::stderr())))
}

/// Same as [`telegram_adapter_for_send`] with the `TELEGRAM_BOT_TOKEN` value passed in,
/// so tests do not touch the process environment.
fn telegram_adapter_for_send_with_token(
    config: &GatewayConfig,
    env_token: Option<&str>,
) -> Result<TelegramAdapter, AgentError> {
    let env_token = env_token.map(str::trim).filter(|t| !t.is_empty());
    let block = config.platforms.get("telegram");
    let telegram_cfg = match env_token {
        Some(token) => {
            let mut block = block.cloned().unwrap_or_default();
            block.token = Some(token.to_string());
            telegram_config_from_platform(&block)
        }
        None => block.and_then(telegram_config_from_platform),
    }
    .ok_or_else(|| {
        AgentError::Config(
            "no Telegram bot token: set TELEGRAM_BOT_TOKEN (environment or .env) or \
             platforms.telegram.token in config.yaml; run `hermes-rs auth login telegram`"
                .into(),
        )
    })?;
    telegram_adapter(telegram_cfg, block)
        .map_err(|e| AgentError::Gateway(format!("telegram adapter init failed: {e}")))
}

/// The line that `hermes-rs send` writes before it waits out a Telegram rate limit.
fn flood_wait_line(wait: &FloodWait<'_>) -> String {
    format!(
        "Telegram rate limit on {}: waiting {} s (wait {} of {})",
        wait.method, wait.retry_after_secs, wait.attempt, wait.max_attempts
    )
}

/// A notice that writes [`flood_wait_line`] to `out` (stderr for `hermes-rs send`): the wait can
/// be longer than a `timeout` around the command, and without the line `rc=124` says nothing.
fn flood_wait_notice<W: std::io::Write + Send + 'static>(out: W) -> FloodWaitNotice {
    let out = std::sync::Mutex::new(out);
    Arc::new(move |wait: &FloodWait<'_>| {
        if let Ok(mut out) = out.lock() {
            // A closed stderr is no reason to fail the send.
            let _ = writeln!(out, "{}", flood_wait_line(wait));
        }
    })
}

/// Parse the `--to` value of `hermes-rs send`: `telegram:CHAT_ID[:THREAD_ID]`.
///
/// Returns the chat id in the form the Telegram adapter takes (`CHAT_ID` or
/// `CHAT_ID:THREAD_ID`). Any other platform is an error naming that platform.
pub fn parse_send_target(to: &str) -> Result<String, AgentError> {
    let to = to.trim();
    let (platform, chat_id) = to.split_once(':').unwrap_or((to, ""));
    if platform != "telegram" {
        return Err(AgentError::Config(format!(
            "send supports only telegram targets, not platform '{platform}'"
        )));
    }
    let (chat, thread) = match chat_id.split_once(':') {
        Some((chat, thread)) => (chat, Some(thread)),
        None => (chat_id, None),
    };
    if chat.is_empty() {
        return Err(AgentError::Config(format!(
            "invalid --to '{to}': expected telegram:CHAT_ID[:THREAD_ID]"
        )));
    }
    if let Some(thread) = thread {
        // The adapter drops a thread id it cannot parse and would post into the main chat.
        if thread.parse::<i64>().is_err() {
            return Err(AgentError::Config(format!(
                "invalid --to '{to}': THREAD_ID '{thread}' is not a number"
            )));
        }
    }
    Ok(chat_id.to_string())
}

/// Text of `hermes-rs send`: the argument, else everything from `stdin`.
///
/// An empty or blank text is an error (Telegram rejects it anyway).
pub fn resolve_send_text(
    arg: Option<String>,
    stdin: &mut impl std::io::Read,
) -> Result<String, AgentError> {
    let text = match arg {
        Some(text) => text,
        None => {
            let mut buf = String::new();
            stdin
                .read_to_string(&mut buf)
                .map_err(|e| AgentError::Io(format!("reading text from stdin: {e}")))?;
            buf
        }
    };
    if text.trim().is_empty() {
        return Err(AgentError::Config(
            "no text to send: pass TEXT or pipe it on stdin".into(),
        ));
    }
    Ok(text)
}

/// Send `text` to `to` (`telegram:CHAT_ID[:THREAD_ID]`) through `adapter`.
///
/// Returns the ids of the sent messages (long text is split by the adapter).
pub async fn send_telegram_text(
    adapter: &TelegramAdapter,
    to: &str,
    text: &str,
) -> Result<Vec<i64>, AgentError> {
    let chat_id = parse_send_target(to)?;
    let ids = adapter
        .send_text(&chat_id, text, None, None)
        .await
        .map_err(|e| AgentError::Gateway(format!("telegram send failed: {e}")))?;
    if ids.is_empty() {
        return Err(AgentError::Gateway(
            "telegram send failed: the Bot API returned no message".into(),
        ));
    }
    Ok(ids)
}

/// The chat of `--to` in which `hermes-rs send --new-topic` creates its topic.
///
/// `session_topic` is the value of `HERMES_RS_SESSION_TOPIC`, set for an agent of a chat.
pub fn new_topic_chat(to: &str, session_topic: Option<&str>) -> Result<String, AgentError> {
    if session_topic.is_some() {
        return Err(AgentError::Config(
            "--new-topic is for a terminal session: this session belongs to a chat, send to its own topic"
                .into(),
        ));
    }
    let chat_id = parse_send_target(to)?;
    // The id of a group is negative, a channel has a name: only a private chat is a positive number.
    if !chat_id.parse::<i64>().is_ok_and(|id| id > 0) {
        return Err(AgentError::Config(format!(
            "--new-topic needs a private chat without THREAD_ID, telegram:CHAT_ID, not '{to}'"
        )));
    }
    Ok(chat_id)
}

/// Create the topic `name` in the private chat `chat_id` and send `text` into it.
///
/// Returns the address of the topic, `telegram:CHAT_ID:THREAD_ID`, and the ids of the messages.
pub async fn send_to_new_topic(
    adapter: &TelegramAdapter,
    chat_id: &str,
    name: &str,
    text: &str,
) -> Result<(String, Vec<i64>), AgentError> {
    let topic = hermes_gateway::tool_backends::create_private_topic(adapter, chat_id, name).await?;
    let address = format!("telegram:{topic}");
    // The topic exists from here on: a retry must go into it and create no second one.
    let ids = send_telegram_text(adapter, &address, text)
        .await
        .map_err(|e| {
            AgentError::Gateway(format!("topic {address} is created, the text is not: {e}"))
        })?;
    Ok((address, ids))
}

/// The agent that runs `hermes-rs send`. A person in a shell is no agent.
pub struct SendingAgent {
    chat: SessionChat,
    label: String,
}

impl SendingAgent {
    pub fn from_env() -> Option<Self> {
        let chat = SessionChat::from_env()?;
        let label = agent_label(&chat);
        Some(Self { chat, label })
    }

    /// Call before a topic is created and keep the answer until the topic is saved. A chat has
    /// one topic: a reply in a second one would reach no chat.
    pub fn one_new_topic(&self) -> Result<Option<std::fs::File>, AgentError> {
        topic_store::one_new_topic(&self.chat)
    }

    /// `text` with the mark of the agent.
    pub fn mark(&self, text: &str) -> String {
        with_label(&self.label, text)
    }

    /// Save the sent message, so that a reply in the topic reaches this chat. The message is in
    /// Telegram already: a failure here is a line on stderr and no error of the command.
    pub fn save(self, address: &str, message_ids: Vec<i64>, text: String) {
        let address = address.strip_prefix("telegram:").unwrap_or(address);
        let sent = Sent {
            address: address.to_string(),
            author: self.label,
            message_ids,
            text,
        };
        match topic_store::record_from_command(&self.chat, sent) {
            Ok(true) => {}
            Ok(false) => {
                eprintln!("note: a reply in telegram:{address} does not reach this session");
            }
            Err(e) => {
                eprintln!("note: a reply in telegram:{address} does not reach this session: {e}")
            }
        }
    }
}

pub(crate) fn register_live_send_message_tool(registry: &ToolRegistry, gateway: Arc<Gateway>) {
    register_sender(registry, gateway, None);
}

fn register_sender(registry: &ToolRegistry, gateway: Arc<Gateway>, private_chat: Option<String>) {
    let handler = SendMessageHandler::new(Arc::new(
        hermes_gateway::tool_backends::GatewayMessagingBackend::new(gateway),
    ))
    .with_private_chat(private_chat);
    let schema = handler.schema();
    let name = schema.name.clone();
    let desc = schema.description.clone();
    registry.deregister(&name);
    registry.register(
        name,
        "messaging",
        schema,
        Arc::new(handler),
        Arc::new(|| true),
        vec![],
        true,
        desc,
        "💬",
        None,
    );
}

async fn register_outbound_adapters(config: &GatewayConfig, gateway: &Arc<Gateway>) -> Vec<String> {
    use std::collections::HashSet;

    let fatal_platforms: HashSet<String> =
        evaluate_gateway_requirements(config, RequirementScope::LiveMessaging)
            .into_iter()
            .filter(|i| i.severity == RequirementSeverity::Fatal)
            .map(|i| i.platform)
            .collect();

    let mut registered = Vec::new();

    if let Some(platform_cfg) = config.platforms.get("telegram") {
        if platform_cfg.enabled && !fatal_platforms.contains("telegram") {
            if let Some(telegram_cfg) = telegram_config_from_platform(platform_cfg) {
                match telegram_adapter(telegram_cfg, Some(platform_cfg)) {
                    Ok(adapter) => {
                        gateway
                            .register_adapter("telegram", Arc::new(adapter))
                            .await;
                        registered.push("telegram".to_string());
                    }
                    Err(e) => tracing::warn!("telegram adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("discord") {
        if platform_cfg.enabled && !fatal_platforms.contains("discord") {
            if let Some(token) = platform_token_or_extra(platform_cfg) {
                let discord_cfg = DiscordConfig {
                    token,
                    application_id: extra_string(platform_cfg, "application_id"),
                    proxy: Default::default(),
                    require_mention: platform_cfg.require_mention.unwrap_or(false),
                    intents: platform_cfg
                        .extra
                        .get("intents")
                        .and_then(|v| v.as_u64())
                        .unwrap_or((1 << 0) | (1 << 9) | (1 << 15)),
                };
                match DiscordAdapter::new(discord_cfg) {
                    Ok(adapter) => {
                        gateway.register_adapter("discord", Arc::new(adapter)).await;
                        registered.push("discord".to_string());
                    }
                    Err(e) => tracing::warn!("discord adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("slack") {
        if platform_cfg.enabled && !fatal_platforms.contains("slack") {
            if let Some(token) = platform_token_or_extra(platform_cfg) {
                let slack_cfg = SlackConfig {
                    token,
                    app_token: extra_string(platform_cfg, "app_token"),
                    socket_mode: extra_bool(platform_cfg, "socket_mode", false),
                    proxy: Default::default(),
                };
                match SlackAdapter::new(slack_cfg) {
                    Ok(adapter) => {
                        gateway.register_adapter("slack", Arc::new(adapter)).await;
                        registered.push("slack".to_string());
                    }
                    Err(e) => tracing::warn!("slack adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("matrix") {
        if platform_cfg.enabled && !fatal_platforms.contains("matrix") {
            let homeserver_url = extra_string(platform_cfg, "homeserver_url")
                .or_else(|| extra_string(platform_cfg, "homeserver"))
                .unwrap_or_default();
            let user_id = extra_string(platform_cfg, "user_id").unwrap_or_default();
            let access_token = platform_token_or_extra(platform_cfg)
                .or_else(|| extra_string(platform_cfg, "access_token"))
                .unwrap_or_default();
            if !homeserver_url.is_empty() && !user_id.is_empty() && !access_token.is_empty() {
                let matrix_cfg = MatrixConfig {
                    homeserver_url,
                    user_id,
                    access_token,
                    room_id: extra_string(platform_cfg, "room_id"),
                    proxy: Default::default(),
                };
                match MatrixAdapter::new(matrix_cfg) {
                    Ok(adapter) => {
                        gateway.register_adapter("matrix", Arc::new(adapter)).await;
                        registered.push("matrix".to_string());
                    }
                    Err(e) => tracing::warn!("matrix adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("mattermost") {
        if platform_cfg.enabled && !fatal_platforms.contains("mattermost") {
            let token = platform_token_or_extra(platform_cfg).unwrap_or_default();
            let server_url = extra_string(platform_cfg, "server_url")
                .or_else(|| extra_string(platform_cfg, "url"))
                .unwrap_or_default();
            if !token.is_empty() && !server_url.is_empty() {
                let mm_cfg = MattermostConfig {
                    server_url,
                    token,
                    team_id: extra_string(platform_cfg, "team_id"),
                    proxy: Default::default(),
                };
                match MattermostAdapter::new(mm_cfg) {
                    Ok(adapter) => {
                        gateway
                            .register_adapter("mattermost", Arc::new(adapter))
                            .await;
                        registered.push("mattermost".to_string());
                    }
                    Err(e) => tracing::warn!("mattermost adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("signal") {
        if platform_cfg.enabled && !fatal_platforms.contains("signal") {
            let phone_number = extra_string(platform_cfg, "phone_number")
                .or_else(|| extra_string(platform_cfg, "account"))
                .unwrap_or_default();
            if !phone_number.is_empty() {
                let signal_cfg = SignalConfig {
                    phone_number,
                    api_url: extra_string(platform_cfg, "api_url")
                        .unwrap_or_else(|| "http://localhost:8080".to_string()),
                    proxy: Default::default(),
                };
                match SignalAdapter::new(signal_cfg) {
                    Ok(adapter) => {
                        gateway.register_adapter("signal", Arc::new(adapter)).await;
                        registered.push("signal".to_string());
                    }
                    Err(e) => tracing::warn!("signal adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("whatsapp") {
        if platform_cfg.enabled && !fatal_platforms.contains("whatsapp") {
            if let Some(token) = platform_token_or_extra(platform_cfg) {
                let wa_cfg = WhatsAppConfig {
                    token,
                    phone_number_id: extra_string(platform_cfg, "phone_number_id"),
                    business_account_id: extra_string(platform_cfg, "business_account_id"),
                    verify_token: extra_string(platform_cfg, "verify_token"),
                    proxy: Default::default(),
                };
                match WhatsAppAdapter::new(wa_cfg) {
                    Ok(adapter) => {
                        gateway
                            .register_adapter("whatsapp", Arc::new(adapter))
                            .await;
                        registered.push("whatsapp".to_string());
                    }
                    Err(e) => tracing::warn!("whatsapp adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("dingtalk") {
        if platform_cfg.enabled && !fatal_platforms.contains("dingtalk") {
            let ding_cfg = DingTalkConfig::from_platform_config(platform_cfg);
            match DingTalkAdapter::new(ding_cfg) {
                Ok(adapter) => {
                    gateway
                        .register_adapter("dingtalk", Arc::new(adapter))
                        .await;
                    registered.push("dingtalk".to_string());
                }
                Err(e) => tracing::warn!("dingtalk adapter init failed: {}", e),
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("feishu") {
        if platform_cfg.enabled && !fatal_platforms.contains("feishu") {
            let app_id = extra_string(platform_cfg, "app_id").unwrap_or_default();
            let app_secret = extra_string(platform_cfg, "app_secret").unwrap_or_default();
            if !app_id.is_empty() && !app_secret.is_empty() {
                let feishu_cfg = FeishuConfig {
                    app_id,
                    app_secret,
                    verification_token: extra_string(platform_cfg, "verification_token"),
                    encrypt_key: extra_string(platform_cfg, "encrypt_key"),
                    proxy: Default::default(),
                };
                match FeishuAdapter::new(feishu_cfg) {
                    Ok(adapter) => {
                        gateway.register_adapter("feishu", Arc::new(adapter)).await;
                        registered.push("feishu".to_string());
                    }
                    Err(e) => tracing::warn!("feishu adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("wecom") {
        if platform_cfg.enabled && !fatal_platforms.contains("wecom") {
            let corp_id = extra_string(platform_cfg, "corp_id").unwrap_or_default();
            let agent_id = extra_string(platform_cfg, "agent_id").unwrap_or_default();
            let secret = extra_string(platform_cfg, "secret").unwrap_or_default();
            if !corp_id.is_empty() && !agent_id.is_empty() && !secret.is_empty() {
                let wecom_cfg = WeComConfig {
                    corp_id,
                    agent_id,
                    secret,
                    proxy: Default::default(),
                };
                match WeComAdapter::new(wecom_cfg) {
                    Ok(adapter) => {
                        gateway.register_adapter("wecom", Arc::new(adapter)).await;
                        registered.push("wecom".to_string());
                    }
                    Err(e) => tracing::warn!("wecom adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config
        .platforms
        .get("qqbot")
        .or_else(|| config.platforms.get("qq"))
    {
        if platform_cfg.enabled && !fatal_platforms.contains("qqbot") {
            let app_id = extra_string(platform_cfg, "app_id").unwrap_or_default();
            let client_secret = extra_string(platform_cfg, "client_secret").unwrap_or_default();
            if !app_id.is_empty() && !client_secret.is_empty() {
                let qq_cfg = QqBotConfig {
                    app_id,
                    client_secret,
                    markdown_support: extra_bool(platform_cfg, "markdown_support", true),
                    proxy: Default::default(),
                };
                match QqBotAdapter::new(qq_cfg) {
                    Ok(adapter) => {
                        gateway.register_adapter("qqbot", Arc::new(adapter)).await;
                        registered.push("qqbot".to_string());
                    }
                    Err(e) => tracing::warn!("qqbot adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("bluebubbles") {
        if platform_cfg.enabled && !fatal_platforms.contains("bluebubbles") {
            let server_url = extra_string(platform_cfg, "server_url").unwrap_or_default();
            let password = extra_string(platform_cfg, "password").unwrap_or_default();
            if !server_url.is_empty() && !password.is_empty() {
                let bb_cfg = BlueBubblesConfig {
                    server_url,
                    password,
                    proxy: Default::default(),
                };
                match BlueBubblesAdapter::new(bb_cfg) {
                    Ok(adapter) => {
                        gateway
                            .register_adapter("bluebubbles", Arc::new(adapter))
                            .await;
                        registered.push("bluebubbles".to_string());
                    }
                    Err(e) => tracing::warn!("bluebubbles adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("email") {
        if platform_cfg.enabled && !fatal_platforms.contains("email") {
            let imap_host = extra_string(platform_cfg, "imap_host").unwrap_or_default();
            let smtp_host = extra_string(platform_cfg, "smtp_host").unwrap_or_default();
            let username = extra_string(platform_cfg, "username").unwrap_or_default();
            let password = extra_string(platform_cfg, "password").unwrap_or_default();
            if !imap_host.is_empty()
                && !smtp_host.is_empty()
                && !username.is_empty()
                && !password.is_empty()
            {
                let email_cfg = EmailConfig {
                    imap_host,
                    imap_port: extra_u16(platform_cfg, "imap_port", 993),
                    smtp_host,
                    smtp_port: extra_u16(platform_cfg, "smtp_port", 587),
                    username,
                    password,
                    poll_interval_secs: platform_cfg
                        .extra
                        .get("poll_interval_secs")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(60),
                    proxy: Default::default(),
                };
                match EmailAdapter::new(email_cfg) {
                    Ok(adapter) => {
                        gateway.register_adapter("email", Arc::new(adapter)).await;
                        registered.push("email".to_string());
                    }
                    Err(e) => tracing::warn!("email adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("sms") {
        if platform_cfg.enabled && !fatal_platforms.contains("sms") {
            let account_sid = extra_string(platform_cfg, "account_sid").unwrap_or_default();
            let auth_token = extra_string(platform_cfg, "auth_token").unwrap_or_default();
            let from_number = extra_string(platform_cfg, "from_number").unwrap_or_default();
            if !account_sid.is_empty() && !auth_token.is_empty() && !from_number.is_empty() {
                let sms_cfg = SmsConfig {
                    provider: extra_string(platform_cfg, "provider")
                        .unwrap_or_else(|| "twilio".to_string()),
                    account_sid,
                    auth_token,
                    from_number,
                    proxy: Default::default(),
                };
                match SmsAdapter::new(sms_cfg) {
                    Ok(adapter) => {
                        gateway.register_adapter("sms", Arc::new(adapter)).await;
                        registered.push("sms".to_string());
                    }
                    Err(e) => tracing::warn!("sms adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("homeassistant") {
        if platform_cfg.enabled && !fatal_platforms.contains("homeassistant") {
            let base_url = extra_string(platform_cfg, "base_url").unwrap_or_default();
            let long_lived_token = platform_token_or_extra(platform_cfg)
                .or_else(|| extra_string(platform_cfg, "long_lived_token"))
                .unwrap_or_default();
            if !base_url.is_empty() && !long_lived_token.is_empty() {
                let ha_cfg = HomeAssistantConfig {
                    base_url,
                    long_lived_token,
                    webhook_id: extra_string(platform_cfg, "webhook_id"),
                    proxy: Default::default(),
                };
                match HomeAssistantAdapter::new(ha_cfg) {
                    Ok(adapter) => {
                        gateway
                            .register_adapter("homeassistant", Arc::new(adapter))
                            .await;
                        registered.push("homeassistant".to_string());
                    }
                    Err(e) => tracing::warn!("homeassistant adapter init failed: {}", e),
                }
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("webhook") {
        if platform_cfg.enabled && !fatal_platforms.contains("webhook") {
            let secret = extra_string(platform_cfg, "secret").unwrap_or_default();
            if !secret.is_empty() {
                let wh_cfg = WebhookConfig {
                    port: extra_u16(platform_cfg, "port", 9000),
                    path: extra_string(platform_cfg, "path")
                        .unwrap_or_else(|| "/webhook".to_string()),
                    secret,
                };
                let adapter = WebhookAdapter::new(wh_cfg);
                gateway.register_adapter("webhook", Arc::new(adapter)).await;
                registered.push("webhook".to_string());
            }
        }
    }

    if let Some(platform_cfg) = config.platforms.get("api_server") {
        if platform_cfg.enabled {
            let api_cfg = ApiServerConfig {
                host: extra_string(platform_cfg, "host").unwrap_or_else(|| "0.0.0.0".to_string()),
                port: extra_u16(platform_cfg, "port", 8090),
                auth_token: extra_string(platform_cfg, "auth_token"),
            };
            let adapter = ApiServerAdapter::new(api_cfg);
            gateway
                .register_adapter("api_server", Arc::new(adapter))
                .await;
            registered.push("api_server".to_string());
        }
    }

    if let Some(platform_cfg) = config.platforms.get("weixin") {
        if platform_cfg.enabled && !fatal_platforms.contains("weixin") {
            let cfg = WeixinConfig::from_platform_config(platform_cfg);
            match WeChatAdapter::new(cfg) {
                Ok(adapter) => {
                    let adapter = Arc::new(adapter);
                    let (inbound_tx, mut inbound_rx) =
                        tokio::sync::mpsc::channel::<hermes_gateway::gateway::IncomingMessage>(256);
                    adapter.set_inbound_sender(inbound_tx).await;
                    let gw_clone = gateway.clone();
                    tokio::spawn(async move {
                        while let Some(msg) = inbound_rx.recv().await {
                            if let Err(e) = gw_clone.route_message(&msg).await {
                                tracing::warn!(
                                    platform = %msg.platform,
                                    chat_id = %msg.chat_id,
                                    error = %e,
                                    "weixin inbound routing failed"
                                );
                            }
                        }
                    });
                    gateway.register_adapter("weixin", adapter).await;
                    registered.push("weixin".to_string());
                }
                Err(e) => tracing::warn!("weixin adapter init failed: {}", e),
            }
        }
    }

    registered
}

pub async fn enable_live_messaging_tool(
    config: &GatewayConfig,
    tool_registry: &ToolRegistry,
) -> usize {
    let runtime_gateway_config = RuntimeGatewayConfig {
        streaming_enabled: false,
        ..RuntimeGatewayConfig::default()
    };
    let session_manager = Arc::new(SessionManager::new(config.session.clone()));
    let gateway = Arc::new(Gateway::new(
        session_manager,
        DmManager::with_ignore_behavior(),
        runtime_gateway_config,
    ));

    let home = hermes_config::hermes_home();
    let root = hermes_config::root_home(&home);
    let mut bot = std::borrow::Cow::Borrowed(config);
    if root != home && !config.platforms.contains_key("telegram") {
        match hermes_config::load_user_config_file(&root.join("config.yaml")) {
            Ok(mut shared) => {
                if let Some(block) = shared.platforms.remove("telegram") {
                    bot.to_mut().platforms.insert("telegram".into(), block);
                }
            }
            Err(_) => tracing::warn!("Cannot load the shared Telegram configuration"),
        }
    }
    let registered = register_outbound_adapters(&bot, &gateway).await;
    if registered.is_empty() {
        return 0;
    }

    let private_chat = hermes_config::home_channels::home_channel(&bot, "telegram")
        .map(|id| id.trim().trim_start_matches("telegram:").to_owned())
        .filter(|id| !id.is_empty())
        .or_else(|| {
            let [user] = bot.platforms.get("telegram")?.allowed_users.as_slice() else {
                return None;
            };
            Some(user.trim().to_string())
        });
    register_sender(tool_registry, gateway, private_chat);
    registered.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use hermes_core::{GatewayError, ParseMode, PlatformAdapter};
    use hermes_tools::backends::messaging::SignalMessagingBackend;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RecordingAdapter {
        sends: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl PlatformAdapter for RecordingAdapter {
        async fn start(&self) -> Result<(), GatewayError> {
            Ok(())
        }

        async fn stop(&self) -> Result<(), GatewayError> {
            Ok(())
        }

        async fn send_message(
            &self,
            _chat_id: &str,
            _text: &str,
            _parse_mode: Option<ParseMode>,
        ) -> Result<(), GatewayError> {
            self.sends.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn edit_message(
            &self,
            _chat_id: &str,
            _message_id: &str,
            _text: &str,
        ) -> Result<(), GatewayError> {
            Ok(())
        }

        async fn send_file(
            &self,
            _chat_id: &str,
            _file_path: &str,
            _caption: Option<&str>,
        ) -> Result<(), GatewayError> {
            Ok(())
        }

        fn is_running(&self) -> bool {
            true
        }

        fn platform_name(&self) -> &str {
            "telegram"
        }
    }

    /// `send_message` as the built-in tools leave it, before a gateway is there.
    fn register_stub(registry: &ToolRegistry) {
        let handler = SendMessageHandler::new(Arc::new(SignalMessagingBackend::new()));
        let schema = handler.schema();
        let name = schema.name.clone();
        let description = schema.description.clone();
        registry.register(
            name,
            "messaging",
            schema,
            Arc::new(handler),
            Arc::new(|| true),
            vec![],
            true,
            description,
            "💬",
            None,
        );
    }

    #[tokio::test]
    async fn the_live_send_message_replaces_the_stub_without_a_warning() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(Arc::new(file.reopen().unwrap()))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        tracing::callsite::rebuild_interest_cache();
        let log = || std::fs::read_to_string(file.path()).unwrap();

        let registry = ToolRegistry::new();
        register_stub(&registry);
        let gateway = Arc::new(Gateway::new(
            Arc::new(SessionManager::new(Default::default())),
            DmManager::with_ignore_behavior(),
            RuntimeGatewayConfig::default(),
        ));
        register_live_send_message_tool(&registry, gateway);
        assert!(!log().contains("already registered"), "{}", log());

        // The captured log does show a tool that is registered over another one.
        register_stub(&registry);
        assert!(
            log().contains("Tool 'send_message' already registered"),
            "{}",
            log()
        );
    }

    #[tokio::test]
    async fn live_send_message_override_dispatches_to_gateway() {
        let registry = ToolRegistry::new();
        register_stub(&registry);

        let session_manager = Arc::new(SessionManager::new(Default::default()));
        let gateway = Arc::new(Gateway::new(
            session_manager,
            DmManager::with_ignore_behavior(),
            RuntimeGatewayConfig::default(),
        ));
        let sends = Arc::new(AtomicUsize::new(0));
        gateway
            .register_adapter(
                "telegram",
                Arc::new(RecordingAdapter {
                    sends: sends.clone(),
                }),
            )
            .await;

        register_live_send_message_tool(&registry, gateway);
        let out = registry
            .dispatch_async(
                "send_message",
                json!({
                    "platform":"telegram",
                    "recipient":"123",
                    "message":"hello"
                }),
            )
            .await;

        assert!(
            out.contains("delivered"),
            "expected real delivery status, got: {out}"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 1);
    }

    // ---- `hermes-rs send` ----

    fn telegram_adapter_on(server: &wiremock::MockServer) -> TelegramAdapter {
        TelegramAdapter::new(TelegramConfig {
            token: "123456:test-token".into(),
            webhook_url: None,
            polling: false,
            proxy: Default::default(),
            parse_markdown: false,
            parse_html: false,
            poll_timeout: 30,
            bot_username: None,
        })
        .expect("adapter")
        .with_api_base(server.uri())
    }

    fn sent_ok_response() -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(200)
            .set_body_json(json!({"ok": true, "result": {"message_id": 77}}))
    }

    #[test]
    fn parse_send_target_accepts_chat_and_topic() {
        assert_eq!(
            parse_send_target("telegram:1234567890:42").unwrap(),
            "1234567890:42"
        );
        assert_eq!(parse_send_target("telegram:-100123").unwrap(), "-100123");
        assert_eq!(
            parse_send_target("telegram:-100123:15").unwrap(),
            "-100123:15"
        );
        assert_eq!(
            parse_send_target("telegram:@my_channel").unwrap(),
            "@my_channel"
        );
    }

    #[test]
    fn parse_send_target_rejects_other_platforms_naming_them() {
        let err = parse_send_target("discord:123").unwrap_err().to_string();
        assert!(err.contains("discord"), "{err}");
        assert!(err.contains("only telegram"), "{err}");
        let err = parse_send_target("slack").unwrap_err().to_string();
        assert!(err.contains("slack"), "{err}");
    }

    #[test]
    fn parse_send_target_rejects_missing_chat_and_bad_topic() {
        assert!(parse_send_target("telegram").is_err());
        assert!(parse_send_target("telegram:").is_err());
        assert!(parse_send_target("telegram::15").is_err());
        let err = parse_send_target("telegram:123:abc")
            .unwrap_err()
            .to_string();
        assert!(err.contains("THREAD_ID"), "{err}");
    }

    #[test]
    fn resolve_send_text_prefers_argument_then_stdin() {
        let mut stdin = std::io::Cursor::new(b"from stdin\n".to_vec());
        assert_eq!(
            resolve_send_text(Some("from arg".into()), &mut stdin).unwrap(),
            "from arg"
        );
        assert_eq!(resolve_send_text(None, &mut stdin).unwrap(), "from stdin\n");
    }

    #[test]
    fn resolve_send_text_rejects_empty_text() {
        let mut empty = std::io::Cursor::new(Vec::new());
        assert!(resolve_send_text(None, &mut empty).is_err());
        let mut stdin = std::io::Cursor::new(b"unused".to_vec());
        assert!(resolve_send_text(Some("  \n".into()), &mut stdin).is_err());
    }

    #[test]
    fn telegram_adapter_for_send_needs_a_token() {
        let mut config = GatewayConfig::default();
        let err = telegram_adapter_for_send_with_token(&config, None)
            .err()
            .expect("no block");
        assert!(err.to_string().contains("auth login telegram"), "{err}");

        // `enabled` stays false: sending needs only the token.
        config.platforms.insert(
            "telegram".into(),
            PlatformConfig {
                token: Some("123456:test-token".into()),
                ..PlatformConfig::default()
            },
        );
        assert!(telegram_adapter_for_send_with_token(&config, None).is_ok());
    }

    fn config_with_telegram_token(token: &str) -> GatewayConfig {
        let mut config = GatewayConfig::default();
        config.platforms.insert(
            "telegram".into(),
            PlatformConfig {
                token: Some(token.into()),
                ..PlatformConfig::default()
            },
        );
        config
    }

    #[test]
    fn send_token_from_environment_wins_over_config_token() {
        let mut config = config_with_telegram_token("111111:config-token");
        config
            .platforms
            .get_mut("telegram")
            .unwrap()
            .extra
            .insert("parse_markdown".into(), json!(true));
        let adapter =
            telegram_adapter_for_send_with_token(&config, Some(" 222222:env-token \n")).unwrap();
        // Trimmed env token wins; the other fields still come from the config block.
        assert_eq!(adapter.config().token, "222222:env-token");
        assert!(adapter.config().parse_markdown);
    }

    #[test]
    fn send_token_from_environment_is_enough_without_telegram_block() {
        let config = GatewayConfig::default();
        let adapter = telegram_adapter_for_send_with_token(&config, Some("222222:env-token"))
            .expect("env token alone");
        assert_eq!(adapter.config().token, "222222:env-token");
        // Markdown rendering is on by default (it was off before).
        assert!(adapter.config().parse_markdown);
    }

    #[test]
    fn send_blank_environment_token_falls_back_to_config_token() {
        let config = config_with_telegram_token("111111:config-token");
        for blank in [None, Some(""), Some("  \t\n")] {
            let adapter = telegram_adapter_for_send_with_token(&config, blank).unwrap();
            assert_eq!(adapter.config().token, "111111:config-token", "{blank:?}");
        }
    }

    #[test]
    fn send_without_any_token_names_both_places() {
        let err = telegram_adapter_for_send_with_token(&GatewayConfig::default(), Some("  "))
            .err()
            .expect("no token anywhere");
        let err = err.to_string();
        assert!(err.contains("TELEGRAM_BOT_TOKEN"), "{err}");
        assert!(err.contains("platforms.telegram.token"), "{err}");
        assert!(err.contains("auth login telegram"), "{err}");
    }

    #[test]
    fn telegram_config_from_platform_keeps_gateway_defaults_and_extras() {
        let mut platform = PlatformConfig {
            token: Some(" 123456:tok ".into()),
            webhook_url: Some("https://example.invalid/hook".into()),
            ..PlatformConfig::default()
        };
        let cfg = telegram_config_from_platform(&platform).expect("token present");
        assert_eq!(cfg.token, "123456:tok");
        assert_eq!(
            cfg.webhook_url.as_deref(),
            Some("https://example.invalid/hook")
        );
        assert!(cfg.polling);
        // Markdown rendering is on by default (it was off before); HTML stays off.
        assert!(cfg.parse_markdown);
        assert!(!cfg.parse_html);
        assert_eq!(cfg.poll_timeout, 30);

        platform.extra.insert("polling".into(), json!(false));
        platform.extra.insert("parse_markdown".into(), json!(true));
        platform.extra.insert("parse_html".into(), json!(true));
        platform.extra.insert("poll_timeout".into(), json!(5));
        let cfg = telegram_config_from_platform(&platform).expect("token present");
        assert!(!cfg.polling);
        assert!(cfg.parse_markdown);
        assert!(cfg.parse_html);
        assert_eq!(cfg.poll_timeout, 5);

        platform.token = None;
        assert!(telegram_config_from_platform(&platform).is_none());
    }

    #[test]
    fn a_configured_bot_api_address_replaces_the_public_one() {
        let base = |value: Option<&str>| {
            let mut platform = PlatformConfig::default();
            if let Some(value) = value {
                platform.extra.insert("base_url".into(), json!(value));
            }
            hermes_gateway::platforms::telegram::telegram_api_base(&platform, "123456:tok")
        };
        assert_eq!(base(None), Ok(None));
        assert_eq!(base(Some("  ")), Ok(None));
        // A bare server address gets the `/bot` path of the Bot API.
        let bare = Some("http://127.0.0.1:8081/bot123456:tok".to_string());
        assert_eq!(base(Some("http://127.0.0.1:8081")), Ok(bare.clone()));
        assert_eq!(base(Some(" http://127.0.0.1:8081/ ")), Ok(bare));
        // A path of the operator is used as written.
        assert_eq!(
            base(Some("https://example.com/telegram/bot")),
            Ok(Some("https://example.com/telegram/bot123456:tok".into()))
        );
        // Only HTTP: the token never goes to another scheme, and the error does not hold it.
        for bad in ["ftp://example.com", "file:///tmp/x", "example.com"] {
            let error = base(Some(bad)).unwrap_err();
            assert!(error.contains("base_url"), "{error}");
            assert!(!error.contains("tok"), "{error}");
        }
    }

    #[test]
    fn telegram_config_from_platform_markdown_follows_html_and_explicit_switch() {
        let mut platform = PlatformConfig {
            token: Some("123456:tok".into()),
            ..PlatformConfig::default()
        };
        // HTML alone keeps the HTML mode: Markdown is not turned on beside it.
        platform.extra.insert("parse_html".into(), json!(true));
        let cfg = telegram_config_from_platform(&platform).unwrap();
        assert!(cfg.parse_html);
        assert!(!cfg.parse_markdown);

        // An explicit `parse_markdown: false` turns the rendering off.
        platform.extra.clear();
        platform.extra.insert("parse_markdown".into(), json!(false));
        let cfg = telegram_config_from_platform(&platform).unwrap();
        assert!(!cfg.parse_markdown);
        assert!(!cfg.parse_html);
    }

    #[tokio::test]
    async fn send_telegram_text_posts_into_the_topic() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(sent_ok_response())
            .expect(1)
            .mount(&server)
            .await;

        let ids = send_telegram_text(
            &telegram_adapter_on(&server),
            "telegram:1234567890:42",
            "hello topic",
        )
        .await
        .unwrap();

        assert_eq!(ids, vec![77]);
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["chat_id"], "1234567890");
        assert_eq!(body["message_thread_id"], 42);
        assert_eq!(body["text"], "hello topic");
        assert!(body.get("parse_mode").is_none());
    }

    /// `hermes-rs send` of an agent: the text has the mark of the agent, the topic becomes the
    /// topic of its chat, and the topic of another chat stays with that chat.
    #[tokio::test]
    async fn a_send_of_an_agent_is_marked_and_saved_for_its_chat_only() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(sent_ok_response())
            .mount(&server)
            .await;
        let home = tempfile::tempdir().unwrap();
        let agent_of = |session: &str| {
            let chat = SessionChat {
                session: session.to_string(),
                home: Some(home.path().to_path_buf()),
                cwd: home.path().to_path_buf(),
                telegram: false,
                note_key: None,
            };
            let label = agent_label(&chat);
            SendingAgent { chat, label }
        };
        let _open_a = topic_store::lock_chat(home.path(), "a").unwrap().unwrap();
        let _open_b = topic_store::lock_chat(home.path(), "b").unwrap().unwrap();

        for session in ["a", "b"] {
            let agent = agent_of(session);
            let text = agent.mark("done");
            let ids = send_telegram_text(&telegram_adapter_on(&server), "telegram:42:7", &text)
                .await
                .unwrap();
            agent.save("telegram:42:7", ids, text);
        }

        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["text"], "[master] done");
        let store = topic_store::TopicStore::open(home.path()).unwrap();
        assert_eq!(store.owner("42:7").unwrap().unwrap().session_id, "a");
        let texts = |session: &str| -> Vec<String> {
            let saved = store.recent(session, 10).unwrap();
            saved.into_iter().map(|message| message.text).collect()
        };
        assert_eq!(texts("a"), ["[master] done"]);
        assert!(texts("b").is_empty(), "{:?}", texts("b"));

        // Two commands of one chat must not create two topics: the second one waits for the
        // first, then learns the topic that the first one made.
        let refused = agent_of("a").one_new_topic().unwrap_err().to_string();
        assert!(refused.contains("telegram:42:7"), "{refused}");
        let first = agent_of("b").one_new_topic().unwrap();
        assert!(first.is_some());
        let again = std::fs::File::open(home.path().join("locks/b.topic.lock")).unwrap();
        assert!(matches!(
            again.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
    }

    #[test]
    fn a_new_topic_needs_the_root_of_a_private_chat() {
        assert_eq!(
            new_topic_chat("telegram:1234567890", None).unwrap(),
            "1234567890"
        );
        for to in [
            "telegram:1234567890:42",
            "telegram:-1001234567890",
            "telegram:@channel",
            "slack:C1",
        ] {
            assert!(new_topic_chat(to, None).is_err(), "{to}");
        }
    }

    #[test]
    fn an_agent_of_a_chat_gets_no_second_topic() {
        for topic in ["telegram:1234567890:42", ""] {
            let error = new_topic_chat("telegram:1234567890", Some(topic))
                .unwrap_err()
                .to_string();
            assert!(error.contains("--new-topic"), "{error}");
        }
    }

    async fn mount_answer(
        server: &wiremock::MockServer,
        method_path: &str,
        answer: wiremock::ResponseTemplate,
    ) {
        use wiremock::matchers::{method, path};
        wiremock::Mock::given(method("POST"))
            .and(path(method_path))
            .respond_with(answer)
            .mount(server)
            .await;
    }

    fn topic_created_response() -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(200).set_body_json(json!({
            "ok": true,
            "result": {"message_thread_id": 42, "name": "Build", "icon_color": 7322096}
        }))
    }

    fn refused_response(description: &str) -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(400).set_body_json(json!({
            "ok": false, "error_code": 400, "description": description
        }))
    }

    #[tokio::test]
    async fn profile_creates_and_reuses_private_topic() {
        let server = wiremock::MockServer::start().await;
        mount_answer(
            &server,
            "/bot123456:test/createForumTopic",
            topic_created_response(),
        )
        .await;
        mount_answer(&server, "/bot123456:test/sendMessage", sent_ok_response()).await;
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profiles/coder");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(dir.path().join("config.yaml"), format!(
            "platforms:\n  telegram:\n    enabled: true\n    token: '123456:test'\n    allowed_users: ['42']\n    base_url: '{}'\n", server.uri()
        )).unwrap();
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let previous = std::env::var_os("HERMES_HOME");
        std::env::set_var("HERMES_HOME", &profile);
        let registry = ToolRegistry::new();
        let count = enable_live_messaging_tool(&GatewayConfig::default(), &registry).await;
        let call = |session: &str, args| {
            hermes_core::session_scope::SESSION.scope(
                session.to_string(),
                registry.dispatch_async("send_message", args),
            )
        };
        let first = call(
            "chat",
            json!({"platform":"telegram","recipient":"42","new_topic":"Build","message":"start"}),
        )
        .await;
        let second = call(
            "chat::subagent-1",
            json!({"platform":"telegram","message":"done"}),
        )
        .await;
        match previous {
            Some(home) => std::env::set_var("HERMES_HOME", home),
            None => std::env::remove_var("HERMES_HOME"),
        }
        assert_eq!(count, 1);
        for output in [first, second] {
            assert!(output.contains("delivered"), "{output}");
            assert!(output.contains("telegram:42:42"), "{output}");
        }
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 3);
        for request in &requests[1..] {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body["message_thread_id"], 42);
        }
    }

    #[tokio::test]
    async fn a_new_topic_gets_the_text_and_its_address_is_returned() {
        let server = wiremock::MockServer::start().await;
        mount_answer(&server, "/createForumTopic", topic_created_response()).await;
        mount_answer(&server, "/sendMessage", sent_ok_response()).await;

        let (address, ids) = send_to_new_topic(
            &telegram_adapter_on(&server),
            "1234567890",
            " Build ",
            "started",
        )
        .await
        .unwrap();

        assert_eq!(address, "telegram:1234567890:42");
        assert_eq!(ids.len(), 1);
        let requests = server.received_requests().await.unwrap();
        let bodies: Vec<serde_json::Value> = requests
            .iter()
            .map(|request| serde_json::from_slice(&request.body).unwrap())
            .collect();
        assert_eq!(bodies.len(), 2);
        assert_eq!(bodies[0]["name"], "Build");
        assert_eq!(bodies[1]["message_thread_id"], 42);
        assert_eq!(bodies[1]["text"], "started");
    }

    #[tokio::test]
    async fn without_a_topic_nothing_goes_to_the_root_of_the_chat() {
        for name in ["Build", " "] {
            let server = wiremock::MockServer::start().await;
            let refused = refused_response("Bad Request: the chat is not a forum");
            mount_answer(&server, "/createForumTopic", refused).await;
            mount_answer(&server, "/sendMessage", sent_ok_response()).await;

            let result =
                send_to_new_topic(&telegram_adapter_on(&server), "1234567890", name, "started")
                    .await;

            assert!(result.is_err(), "name {name:?}");
            let requests = server.received_requests().await.unwrap();
            assert!(
                requests.iter().all(|r| r.url.path() != "/sendMessage"),
                "name {name:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_failed_send_names_the_topic_that_exists_already() {
        let server = wiremock::MockServer::start().await;
        mount_answer(&server, "/createForumTopic", topic_created_response()).await;
        let refused = refused_response("Bad Request: message is too strange");
        mount_answer(&server, "/sendMessage", refused).await;

        let error = send_to_new_topic(
            &telegram_adapter_on(&server),
            "1234567890",
            "Build",
            "started",
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(error.contains("telegram:1234567890:42"), "{error}");
    }

    #[tokio::test]
    async fn hermes_send_renders_the_markdown_of_a_config_without_switches() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(sent_ok_response())
            .expect(1)
            .mount(&server)
            .await;
        // The adapter that `hermes-rs send` builds: no `parse_markdown` key in the block.
        let adapter = telegram_adapter_for_send_with_token(
            &config_with_telegram_token("111111:config-token"),
            None,
        )
        .unwrap()
        .with_api_base(server.uri());

        send_telegram_text(&adapter, "telegram:1234567890", "**done** `ok`")
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["text"], "<b>done</b> <code>ok</code>");
        assert_eq!(body["parse_mode"], "HTML");
    }

    #[tokio::test]
    async fn send_telegram_text_splits_long_text() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(sent_ok_response())
            .mount(&server)
            .await;

        let text = "x".repeat(5000);
        send_telegram_text(&telegram_adapter_on(&server), "telegram:42", &text)
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2, "5000 chars exceed the 4096 limit");
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert!(body.get("message_thread_id").is_none());
    }

    #[tokio::test]
    async fn send_telegram_text_reports_api_failure() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(
                ResponseTemplate::new(400).set_body_json(
                    json!({"ok": false, "description": "Bad Request: chat not found"}),
                ),
            )
            .mount(&server)
            .await;

        let err = send_telegram_text(&telegram_adapter_on(&server), "telegram:42", "hi")
            .await
            .unwrap_err()
            .to_string();

        assert!(err.contains("telegram send failed"), "{err}");
        assert!(err.contains("chat not found"), "{err}");
    }

    #[tokio::test]
    async fn send_telegram_text_other_platform_sends_nothing() {
        use wiremock::MockServer;

        let server = MockServer::start().await;

        let err = send_telegram_text(&telegram_adapter_on(&server), "discord:42", "hi")
            .await
            .unwrap_err()
            .to_string();

        assert!(err.contains("discord"), "{err}");
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    /// A `Write` that keeps what it got, for the test that reads "stderr".
    #[derive(Clone, Default)]
    struct SharedBuf(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn send_reports_the_rate_limit_wait_on_stderr() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(ResponseTemplate::new(429).set_body_json(json!({
                "ok": false,
                "error_code": 429,
                "description": "Too Many Requests: retry after 1",
                "parameters": { "retry_after": 1 },
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(sent_ok_response())
            .mount(&server)
            .await;
        let stderr = SharedBuf::default();
        let adapter = telegram_adapter_for_send_with_token(
            &config_with_telegram_token("111111:config-token"),
            None,
        )
        .unwrap()
        .with_flood_wait_notice(flood_wait_notice(stderr.clone()))
        .with_api_base(server.uri());

        let ids = send_telegram_text(&adapter, "telegram:1234567890", "hello")
            .await
            .unwrap();

        assert_eq!(ids, vec![77], "the message goes after the wait");
        let written = String::from_utf8(stderr.0.lock().unwrap().clone()).unwrap();
        assert!(written.contains("waiting 1 s"), "stderr: {written:?}");
        assert!(written.contains("sendMessage"), "stderr: {written:?}");
        assert_eq!(written.lines().count(), 1, "stderr: {written:?}");
    }

    #[tokio::test]
    async fn send_without_a_rate_limit_writes_nothing_on_stderr() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(sent_ok_response())
            .mount(&server)
            .await;
        let stderr = SharedBuf::default();
        let adapter =
            telegram_adapter_on(&server).with_flood_wait_notice(flood_wait_notice(stderr.clone()));

        send_telegram_text(&adapter, "telegram:1234567890", "hello")
            .await
            .unwrap();

        assert!(stderr.0.lock().unwrap().is_empty());
    }
}
