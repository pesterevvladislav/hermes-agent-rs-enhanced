//! Gateway orchestrator: starts, stops, and routes messages to platform adapters.
//!
//! Implements the full message flow:
//! 1. Platform adapter receives a message
//! 2. Gateway looks up or creates a session via `SessionManager`
//! 3. Gateway checks DM authorization via `DmManager`
//! 4. Gateway invokes the agent loop with the session's message history
//! 5. Gateway sends the response back via the platform adapter
//!
//! Also integrates `StreamManager` for progressive message editing.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::{mpsc, oneshot, RwLock};
use tracing::{debug, error, info, warn};

use hermes_core::checkpoints::Checkpoints;
use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};
use hermes_core::types::{Message, MessageRole};
use hermes_core::undone::UndoneExchanges;

use crate::background::{BackgroundTaskManager, TaskStatus};
use crate::commands::{
    handle_command, register_chat_command_rows, register_waiting_chat_commands, split_command,
    ChatCall, ChatCommands, ChatReply, GatewayCommandResult, TurnEnd, NOTHING_TO_STOP_REPLY,
    STOPPED_REPLY,
};
use crate::dm::{DmDecision, DmManager};
use crate::hook_payloads;
use crate::hooks::{HookEvent, HookRegistry};
use crate::session::{RunningTurn, Session, SessionManager};
use crate::stream::{
    chat_error_text, with_typing, StreamConfig, StreamManager, TurnMessage, TurnReporter,
    INTERRUPTED_MARK,
};
use crate::terminal_topic::{hand_to_terminal, ForTerminal};
use crate::turn_control::{
    classify_busy, Admitted, BusyInput, SessionQueue, TurnControl, TurnGuard, TurnRegistry,
    UserAnchor,
};

// ---------------------------------------------------------------------------
// GatewayConfig
// ---------------------------------------------------------------------------

/// Configuration for the Gateway orchestrator.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GatewayConfig {
    /// Enable SSRF protection on outbound URLs (default: true).
    #[serde(default = "default_true")]
    pub ssrf_protection: bool,

    /// Media cache directory path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_cache_dir: Option<String>,

    /// Maximum media cache size in bytes (0 = unlimited).
    #[serde(default)]
    pub media_cache_max_bytes: u64,

    /// Whether to enable streaming output (progressive message editing).
    #[serde(default)]
    pub streaming_enabled: bool,

    /// Streaming configuration.
    #[serde(default)]
    pub streaming: StreamConfig,

    /// Answer group messages only from users in the lists of their platform
    /// (`allowed_users`, `admin_users`). Off by default: the library lets a group
    /// message pass; `hermes gateway` turns it on.
    #[serde(default)]
    pub restrict_groups: bool,

    /// Whether a chat shows the reasoning of the model while a turn runs and above the
    /// answer. The command `/reasoning` flips it for one chat. Off by default; `hermes
    /// gateway` sets it from `display.show_reasoning`.
    #[serde(default)]
    pub show_reasoning: bool,

    /// The Hermes home that keeps the file copies of `/rollback files`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_dir: Option<std::path::PathBuf>,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            ssrf_protection: true,
            media_cache_dir: None,
            media_cache_max_bytes: 0,
            streaming_enabled: false,
            streaming: StreamConfig::default(),
            restrict_groups: false,
            show_reasoning: false,
            home_dir: None,
        }
    }
}

fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------------------
// IncomingMessage (platform-agnostic)
// ---------------------------------------------------------------------------

/// A platform-agnostic incoming message for gateway routing.
#[derive(Debug, Clone)]
pub struct IncomingMessage {
    /// Platform name (e.g., "telegram", "discord").
    pub platform: String,
    /// Chat/channel identifier.
    pub chat_id: String,
    /// User identifier.
    pub user_id: String,
    /// Message text content.
    pub text: String,
    /// Platform-specific message ID (for reply threading).
    pub message_id: Option<String>,
    /// Whether this is a DM (direct message) or group message.
    pub is_dm: bool,
    /// Platform id of the message that this one answers.
    pub reply_to_message_id: Option<String>,
}

// ---------------------------------------------------------------------------
// MessageHandler callback
// ---------------------------------------------------------------------------

/// Callback type for processing messages through the agent loop.
/// Takes the session messages and returns the agent's response text.
pub type MessageHandler = Arc<
    dyn Fn(
            Vec<Message>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<String, GatewayError>> + Send>,
        > + Send
        + Sync,
>;

/// Structured runtime context passed to V2 handlers.
#[derive(Debug, Clone, Default)]
pub struct GatewayRuntimeContext {
    pub session_key: String,
    pub platform: String,
    pub chat_id: String,
    pub user_id: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub profile: Option<String>,
    pub branch: Option<String>,
    pub personality: Option<String>,
    pub home: Option<String>,
    pub hide_tools: bool,
    pub yolo: bool,
    pub reasoning: bool,
    pub mcp_reload_generation: u64,
    /// When the session of this chat began (`created_at` of the session). `/new` and an idle
    /// reset start another session with another time.
    pub session_started: chrono::DateTime<chrono::Utc>,
    /// Messages queued by handlers to be delivered only after the main reply.
    pub deferred_post_delivery_messages: Option<Arc<StdMutex<Vec<String>>>>,
    /// Release flag shared with handlers for post-delivery gating.
    pub deferred_post_delivery_released: Option<Arc<AtomicBool>>,
    /// Where a streaming handler reports the course of the turn: tool rows, reasoning,
    /// notes and what it does now. They show in the messages that the turn edits. None
    /// outside a streaming turn.
    pub reporter: Option<TurnReporter>,
    /// The handle of the running turn: its handler stops when `control.cancel` fires, and
    /// marks `control` interrupted when it did. A background task has a handle that no
    /// message can reach.
    pub control: TurnControl,
    /// The sender may give the proof of the owner and have his text read for bans (see
    /// `DmManager::is_owner_on`).
    pub sender_is_owner: bool,
}

/// Context-aware callback type for processing messages through the agent loop.
pub type MessageHandlerWithContext = Arc<
    dyn Fn(
            Vec<Message>,
            GatewayRuntimeContext,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<String, GatewayError>> + Send>,
        > + Send
        + Sync,
>;

/// Callback type for streaming message processing.
/// Takes session messages and a chunk callback, returns the final response.
pub type StreamingMessageHandler = Arc<
    dyn Fn(
            Vec<Message>,
            Arc<dyn Fn(String) + Send + Sync>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<String, GatewayError>> + Send>,
        > + Send
        + Sync,
>;

/// Context-aware callback type for streaming message processing.
pub type StreamingMessageHandlerWithContext = Arc<
    dyn Fn(
            Vec<Message>,
            GatewayRuntimeContext,
            Arc<dyn Fn(String) + Send + Sync>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<String, GatewayError>> + Send>,
        > + Send
        + Sync,
>;

/// Called when the chat of a session says `/stop`, with the session key: it stops what else
/// belongs to the session (the background sub-agents) and returns how many it stopped.
pub type SessionStopHook = Arc<dyn Fn(&str) -> usize + Send + Sync>;

#[derive(Debug, Clone, Default)]
struct UsageStats {
    user_messages: u64,
    assistant_messages: u64,
    input_chars: u64,
    output_chars: u64,
    last_updated_at: Option<DateTime<Utc>>,
}

/// A question of a running turn that waits for a typed answer.
struct TextWaiter {
    /// True for a text that answers the question.
    answers: Box<dyn Fn(&str) -> bool + Send + Sync>,
    tx: oneshot::Sender<String>,
}

impl TextWaiter {
    fn takes(&self, text: &str) -> bool {
        (self.answers)(text)
    }
}

/// The choices of one chat. They go to the session file, so a restart keeps them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct SessionRuntimeState {
    model: Option<String>,
    provider: Option<String>,
    profile: Option<String>,
    branch: Option<String>,
    personality: Option<String>,
    home: Option<String>,
    /// Optional usage budget (same units as `/budget` input; gateway displays as-is).
    budget: Option<f64>,
    hide_tools: bool,
    /// Lives in memory only, as in Python: a restart turns the approvals on again.
    #[serde(skip)]
    yolo: bool,
    /// The choice of `/reasoning` for this chat; None: the config decides.
    reasoning: Option<bool>,
}

// ---------------------------------------------------------------------------
// Gateway
// ---------------------------------------------------------------------------

/// Whether the sender of a message may talk to the bot.
enum Access {
    Allowed,
    /// No: the answer for a direct message, when there is one (the pairing line).
    Refused {
        reply: Option<String>,
    },
}

/// Said to a chat whose message interrupts the turn.
const INTERRUPT_ACK: &str = "⚡ Interrupting current task. I'll respond to your message shortly.";
/// Said to a chat whose `/steer` text went into the running turn.
const STEER_ACK: &str =
    "⏩ Steered into current run. Your message arrives after the next tool call.";
const STEER_USAGE: &str = "Usage: /steer <prompt>";
/// The line that ends a turn that the user interrupted.
const INTERRUPTED_NOTICE: &str = "⚡ Interrupted";
/// The line that ends a turn that the stop of the bot interrupted.
const BOT_STOPPED_NOTICE: &str = "⚡ Interrupted: the bot was stopped.";
/// `gateway.notify.delivery_failed_retry` of Python.
const DELIVERY_FAILED_NOTICE: &str = "⚠️ Message delivery failed after multiple attempts. \
Please try again — your request was processed but the response could not be sent.";

/// The worker of one session: the messages of a session run one after the other, in order.
async fn gw_session_worker(gateway: Arc<Gateway>, key: String, queue: Arc<SessionQueue>) {
    // The queue registers the turn of an ordinary text and joins the waiting texts to it in one
    // critical section: a message that comes in from now on interrupts the turn, and does not
    // wait for it without an answer.
    while let Some((msg, turn)) = queue.next_turn(&gateway.turns, &key).await {
        // A task for each message: a handler that panics ends its message, not the session.
        let routed = {
            let gateway = gateway.clone();
            let msg = msg.clone();
            tokio::spawn(async move { gateway.route_with_turn(&msg, turn).await }).await
        };
        match routed {
            Ok(Ok(())) => {}
            Ok(Err(e)) => warn!(
                platform = %msg.platform,
                chat_id = %msg.chat_id,
                user_id = %msg.user_id,
                error = %e,
                "inbound message routing failed"
            ),
            Err(e) => warn!(
                platform = %msg.platform,
                chat_id = %msg.chat_id,
                user_id = %msg.user_id,
                error = %e,
                "inbound message routing panicked"
            ),
        }
        // Steer text that the turn did not use is the next message.
        if let Some(text) = gateway.turns.take_leftover(&key) {
            queue.push_front(IncomingMessage {
                text,
                message_id: None,
                ..msg
            });
        }
    }
}

/// Background task that reads inbound messages from `rx` and routes them
/// through the gateway's full pipeline (DM check → session → agent → reply).
async fn gw_pump_inbound(gateway: Arc<Gateway>, mut rx: mpsc::Receiver<IncomingMessage>) {
    // One worker per session: messages of a session stay in order (a busy session
    // queues), while a long turn in one session no longer blocks the others. The gateway
    // keeps the queues, so that a message of our own can reach them too.
    let mut sessions: HashMap<String, Arc<SessionQueue>> = HashMap::new();
    while let Some(msg) = rx.recv().await {
        let key = gateway.session_key_of(&msg);
        let queue = sessions
            .entry(key.clone())
            .or_insert_with(|| gateway.session_queue(&key))
            .clone();
        gateway.admit_inbound(msg, &key, &queue).await;
    }
    for queue in sessions.values() {
        queue.close();
    }
    debug!("inbound pump exited");
}

/// Central orchestrator for all platform adapters.
///
/// The `Gateway` owns a collection of named `PlatformAdapter` instances,
/// a `SessionManager`, a `DmManager`, and a `StreamManager`. It provides
/// a unified interface to start/stop adapters and route messages.
pub struct Gateway {
    adapters: Arc<RwLock<HashMap<String, Arc<dyn PlatformAdapter>>>>,
    session_manager: Arc<SessionManager>,
    dm_manager: Arc<RwLock<DmManager>>,
    stream_manager: Arc<StreamManager>,
    config: GatewayConfig,
    /// Optional message handler for processing messages through the agent loop.
    message_handler: RwLock<Option<MessageHandler>>,
    /// Optional context-aware message handler for processing incoming messages.
    message_handler_with_context: RwLock<Option<MessageHandlerWithContext>>,
    /// Optional streaming message handler.
    streaming_handler: RwLock<Option<StreamingMessageHandler>>,
    /// Optional context-aware streaming message handler.
    streaming_handler_with_context: RwLock<Option<StreamingMessageHandlerWithContext>>,
    /// Runtime command state for each session.
    runtime_state: RwLock<HashMap<String, SessionRuntimeState>>,
    /// Basic usage counters for each session.
    usage_stats: RwLock<HashMap<String, UsageStats>>,
    /// Tracks async `/background` and `/btw` tasks.
    background_tasks: Arc<BackgroundTaskManager>,
    /// MCP reload generation number.
    mcp_reload_generation: RwLock<u64>,
    /// Optional hook registry for runtime event emission.
    hook_registry: RwLock<Option<Arc<HookRegistry>>>,
    /// The turns that run now: a message, `/stop` or `/steer` of the chat reaches them here.
    turns: Arc<TurnRegistry>,
    /// Sessions whose next text answers a question of the running turn.
    text_waiters: StdMutex<HashMap<String, TextWaiter>>,
    /// Sessions with a dangerous command question that `/approve` or `/deny` answers.
    approval_waiters: StdMutex<HashMap<String, oneshot::Sender<bool>>>,
    /// The queue and the worker of each session that got a message, by session key.
    session_queues: StdMutex<HashMap<String, Arc<SessionQueue>>>,
    /// Stops what else belongs to a session when its chat says `/stop`.
    stop_hook: StdMutex<Option<SessionStopHook>>,
    /// Runs the commands that need the program around the gateway (see `ChatCommands`).
    chat_commands: StdMutex<Option<Arc<dyn ChatCommands>>>,
    /// What `/undo` took off each session, for `/redo`, by session key.
    undone: StdMutex<HashMap<String, UndoneExchanges>>,
}

impl Gateway {
    /// Create a new `Gateway` with the given session manager and config.
    pub fn new(
        session_manager: Arc<SessionManager>,
        dm_manager: DmManager,
        config: GatewayConfig,
    ) -> Self {
        let stream_manager = Arc::new(StreamManager::new(config.streaming.clone()));
        let restored = session_manager
            .stored_settings()
            .into_iter()
            .filter_map(|(key, settings)| match serde_json::from_value(settings) {
                Ok(state) => Some((key, state)),
                Err(e) => {
                    warn!(session = %key, error = %e, "the stored chat settings were skipped");
                    None
                }
            })
            .collect();

        Self {
            adapters: Arc::new(RwLock::new(HashMap::new())),
            session_manager,
            dm_manager: Arc::new(RwLock::new(dm_manager)),
            stream_manager,
            config,
            message_handler: RwLock::new(None),
            message_handler_with_context: RwLock::new(None),
            streaming_handler: RwLock::new(None),
            streaming_handler_with_context: RwLock::new(None),
            runtime_state: RwLock::new(restored),
            usage_stats: RwLock::new(HashMap::new()),
            background_tasks: Arc::new(BackgroundTaskManager::new(8)),
            mcp_reload_generation: RwLock::new(0),
            hook_registry: RwLock::new(None),
            turns: Arc::new(TurnRegistry::default()),
            text_waiters: StdMutex::default(),
            approval_waiters: StdMutex::default(),
            session_queues: StdMutex::default(),
            stop_hook: StdMutex::default(),
            chat_commands: StdMutex::default(),
            undone: StdMutex::default(),
        }
    }

    /// Create a Gateway with default DM manager (pair behavior).
    pub fn with_defaults(session_manager: Arc<SessionManager>, config: GatewayConfig) -> Self {
        Self::new(session_manager, DmManager::with_pair_behavior(), config)
    }

    /// Merge per-request runtime hints (HTTP API, webhooks) for the composed session key.
    pub async fn merge_request_runtime_overrides(
        &self,
        platform: &str,
        chat_id: &str,
        user_id: &str,
        model: Option<String>,
        provider: Option<String>,
        personality: Option<String>,
    ) {
        let session_key = self
            .session_manager
            .compose_session_key(platform, chat_id, user_id);
        let mut states = self.runtime_state.write().await;
        let s = states.entry(session_key).or_default();
        if let Some(m) = model {
            s.model = Some(m.clone());
            if m.contains(':') {
                s.provider = None;
            }
        }
        if let Some(p) = provider {
            s.provider = Some(p);
        }
        if let Some(pers) = personality {
            s.personality = Some(pers);
        }
    }

    /// Number of messages currently stored for the session (platform + chat + user).
    pub async fn session_transcript_len(
        &self,
        platform: &str,
        chat_id: &str,
        user_id: &str,
    ) -> usize {
        let key = self
            .session_manager
            .compose_session_key(platform, chat_id, user_id);
        self.session_manager.get_messages(&key).await.len()
    }

    /// Set the message handler for processing incoming messages.
    pub async fn set_message_handler(&self, handler: MessageHandler) {
        *self.message_handler.write().await = Some(handler);
        *self.message_handler_with_context.write().await = None;
    }

    /// The agent's answer to a conversation that no chat session holds.
    pub async fn complete(&self, messages: Vec<Message>) -> Result<String, GatewayError> {
        let handler = self.message_handler.read().await.clone();
        match handler {
            Some(handler) => handler(messages).await,
            None => Err(GatewayError::Platform(
                "no agent is connected to the gateway".into(),
            )),
        }
    }

    /// Set a context-aware message handler for processing incoming messages.
    pub async fn set_message_handler_with_context(&self, handler: MessageHandlerWithContext) {
        *self.message_handler_with_context.write().await = Some(handler);
    }

    /// Set the streaming message handler.
    pub async fn set_streaming_handler(&self, handler: StreamingMessageHandler) {
        *self.streaming_handler.write().await = Some(handler);
        *self.streaming_handler_with_context.write().await = None;
    }

    /// Set a context-aware streaming message handler.
    pub async fn set_streaming_handler_with_context(
        &self,
        handler: StreamingMessageHandlerWithContext,
    ) {
        *self.streaming_handler_with_context.write().await = Some(handler);
    }

    /// Attach gateway hook registry for emitting lifecycle/progress events.
    pub async fn set_hook_registry(&self, registry: Arc<HookRegistry>) {
        *self.hook_registry.write().await = Some(registry);
    }

    /// Emit one hook event if a registry is configured.
    pub async fn emit_hook_event(&self, event_type: &str, context: serde_json::Value) {
        let registry = self.hook_registry.read().await.clone();
        if let Some(reg) = registry {
            reg.emit(&HookEvent::new(event_type, context)).await;
        }
    }

    /// Register a platform adapter under the given name.
    pub async fn register_adapter(
        &self,
        name: impl Into<String>,
        adapter: Arc<dyn PlatformAdapter>,
    ) {
        let name = name.into();
        info!("Registering platform adapter: {}", name);
        self.adapters.write().await.insert(name, adapter);
    }

    fn lock_text_waiters(&self) -> std::sync::MutexGuard<'_, HashMap<String, TextWaiter>> {
        self.text_waiters.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The next ordinary text of the session `key` goes to the receiver instead of the
    /// agent: it answers a question of the running turn. Drop the receiver to give up.
    pub fn expect_text(&self, key: &str) -> oneshot::Receiver<String> {
        self.expect_text_if(key, |_| true)
    }

    /// [`Self::expect_text`] for a question that only some texts answer: the other ones
    /// stay ordinary messages.
    pub fn expect_text_if(
        &self,
        key: &str,
        answers: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> oneshot::Receiver<String> {
        let (tx, rx) = oneshot::channel();
        let waiter = TextWaiter {
            answers: Box::new(answers),
            tx,
        };
        self.lock_text_waiters().insert(key.to_owned(), waiter);
        rx
    }

    fn lock_approval_waiters(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, oneshot::Sender<bool>>> {
        self.approval_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// The next `/approve` or `/deny` of the session `key` goes to the receiver.
    pub fn expect_approval(&self, key: &str) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        self.lock_approval_waiters().insert(key.to_owned(), tx);
        rx
    }

    /// Answer the question of the session `key`. False when none waits.
    pub fn answer_approval(&self, key: &str, allow: bool) -> bool {
        self.lock_approval_waiters()
            .remove(key)
            .is_some_and(|waiter| waiter.send(allow).is_ok())
    }

    /// Register a platform adapter and spawn a background task that reads
    /// inbound messages from `rx` and routes them through [`Self::route_message`].
    ///
    /// Polling-based adapters (weixin, dingtalk, webhook) produce inbound
    /// messages on an `mpsc::Sender`.  Pass the corresponding `Receiver` here
    /// so the gateway can deliver them to the agent loop.
    ///
    /// Requires `Arc<Self>` because the spawned pump task must hold a strong
    /// reference to the gateway.
    pub async fn register_adapter_with_inbound(
        self: &Arc<Self>,
        name: impl Into<String>,
        adapter: Arc<dyn PlatformAdapter>,
        rx: mpsc::Receiver<IncomingMessage>,
    ) -> tokio::task::JoinHandle<()> {
        let name = name.into();
        info!("Registering platform adapter (inbound): {}", name);
        self.register_adapter(name, adapter).await;
        let gw = self.clone();
        tokio::spawn(async move { gw_pump_inbound(gw, rx).await })
    }

    /// Retrieve a registered platform adapter by name.
    pub async fn get_adapter(&self, name: &str) -> Option<Arc<dyn PlatformAdapter>> {
        self.adapters.read().await.get(name).cloned()
    }

    /// Start all registered and enabled platform adapters.
    pub async fn start_all(&self) -> Result<(), GatewayError> {
        let adapters = self.adapters.read().await;
        for (name, adapter) in adapters.iter() {
            info!("Starting platform adapter: {}", name);
            if let Err(e) = adapter.start().await {
                error!("Failed to start adapter '{}': {}", name, e);
                return Err(e);
            }
        }
        info!("All platform adapters started successfully");
        Ok(())
    }

    /// Stop all platform adapters gracefully.
    pub async fn stop_all(&self) -> Result<(), GatewayError> {
        self.run_internal_maintenance_once().await;
        let adapters = self.adapters.read().await;
        for (name, adapter) in adapters.iter() {
            info!("Stopping platform adapter: {}", name);
            if let Err(e) = adapter.stop().await {
                warn!("Error stopping adapter '{}': {}", name, e);
            }
        }
        info!("All platform adapters stopped");
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Message routing
    // -----------------------------------------------------------------------

    /// The id that the model provider knows the conversation of a session by: the same for
    /// each turn, so that the provider can keep its prompt cache.
    pub async fn conversation_id(&self, session_key: &str) -> Option<String> {
        self.session_manager.conversation_id(session_key).await
    }

    /// The session key of a message: the worker, the turn and the history of a session
    /// share it.
    fn session_key_of(&self, incoming: &IncomingMessage) -> String {
        self.session_manager.compose_session_key(
            &incoming.platform,
            &incoming.chat_id,
            &incoming.user_id,
        )
    }

    /// Whether the sender of `incoming` may talk to the bot. It has no side effect:
    /// `route_message` and the pump of the inbound messages both decide with it, so that a
    /// stranger can neither start a turn nor interrupt one.
    async fn access_of(&self, incoming: &IncomingMessage) -> Access {
        if incoming.is_dm {
            let decision = self
                .dm_manager
                .read()
                .await
                .handle_dm(&incoming.user_id, &incoming.platform)
                .await;
            return match decision {
                DmDecision::Allow => Access::Allowed,
                DmDecision::Pair { message } => Access::Refused { reply: message },
                DmDecision::Deny => Access::Refused { reply: None },
            };
        }
        // Not weixin: its adapter applies group_policy / group_allow_from first (off by default).
        // Before the session and before any slash command: a stranger in a group
        // gets neither an agent nor a command.
        if self.config.restrict_groups
            && incoming.platform != "weixin"
            && !self
                .dm_manager
                .read()
                .await
                .is_allowed_on(&incoming.user_id, &incoming.platform)
        {
            return Access::Refused { reply: None };
        }
        Access::Allowed
    }

    /// True when the sender of `incoming` may talk to the bot. An adapter asks this before it
    /// downloads a file.
    pub(crate) async fn may_talk(&self, incoming: &IncomingMessage) -> bool {
        matches!(self.access_of(incoming).await, Access::Allowed)
    }

    /// True when the message can start a topic of its own: its sender may talk, and no
    /// question of a turn waits for a typed answer in this place.
    pub(crate) async fn may_open_topic(&self, incoming: &IncomingMessage) -> bool {
        let answers_question = self
            .lock_text_waiters()
            .get(&self.session_key_of(incoming))
            .is_some_and(|waiter| !waiter.tx.is_closed() && waiter.takes(&incoming.text));
        !answers_question && self.may_talk(incoming).await
    }

    /// Stop the turns of the bot: every running turn is interrupted, no new one starts, and
    /// the call waits until the turns have ended (at most `limit`), so that the chat keeps
    /// what they did. True when no turn is left.
    pub async fn stop_turns(&self, limit: std::time::Duration) -> bool {
        self.turns.shutdown();
        self.turns.wait_empty(limit).await
    }

    /// What a stop of the bot would cut now: the running turns and background tasks, one line
    /// for each.
    pub fn active_work(&self) -> Vec<String> {
        let turns = self.turns.running_keys().into_iter();
        let tasks = self.background_tasks.list_tasks().into_iter();
        turns
            .map(|key| format!("turn of {key}"))
            .chain(
                tasks
                    .filter(|(_, status, _)| *status == TaskStatus::Running)
                    .map(|(id, _, _)| format!("background task {id}")),
            )
            .collect()
    }

    /// Say what `/stop` stops besides the turn of a session (its background sub-agents).
    pub fn set_session_stop_hook(&self, hook: SessionStopHook) {
        *self.stop_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Stop what else belongs to the session `key`; returns how many things it stopped.
    fn stop_session_extras(&self, key: &str) -> usize {
        // The hook runs outside the lock: it may take its own locks.
        let hook = self
            .stop_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        hook.map_or(0, |hook| hook(key))
    }

    /// Let `commands` run the chat commands that the gateway does not know: they get their rows
    /// in `/help` and in the Telegram menu. A built-in command keeps its name.
    pub fn set_chat_commands(&self, commands: Arc<dyn ChatCommands>) {
        register_chat_command_rows(commands.commands());
        register_waiting_chat_commands(commands.waiting_commands());
        *self.chat_commands.lock().unwrap_or_else(|e| e.into_inner()) = Some(commands);
    }

    fn chat_commands(&self) -> Option<Arc<dyn ChatCommands>> {
        self.chat_commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Names the session of `key` as it is now: `/new` and an idle reset give it another name,
    /// and what `/undo` kept for the old one is stale.
    async fn session_identity(&self, key: &str) -> String {
        self.session_manager
            .get_session(key)
            .await
            .map_or_else(String::new, |session| session.created_at.to_rfc3339())
    }

    /// Whether the sender may change what every chat shares: with `admin_users` set on the
    /// platform only they may, without them every user of the bot.
    async fn may_administer(&self, incoming: &IncomingMessage) -> bool {
        let dm = self.dm_manager.read().await;
        !dm.has_admins_on(&incoming.platform)
            || dm.is_admin_on(&incoming.user_id, &incoming.platform)
    }

    /// What a chat command needs to know about the chat of `incoming`.
    async fn chat_call(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
        turn_started: std::time::Instant,
    ) -> ChatCall {
        let context = self
            .build_runtime_context(incoming, session_key, TurnControl::default())
            .await;
        let session = self.session_manager.get_session(session_key).await;
        let session_started = session
            .as_ref()
            .map_or_else(Utc::now, |session| session.created_at);
        let sender_is_admin = context.sender_is_owner;
        ChatCall {
            context,
            session_started,
            turn_started,
            messages: session.map(|session| session.messages).unwrap_or_default(),
            admin: self
                .dm_manager
                .read()
                .await
                .is_admin_on(&incoming.user_id, &incoming.platform),
            sender_is_admin,
        }
    }

    /// Say what a chat command gave to the chat of `incoming`: the new history, the text, the
    /// file; then queue its next turn.
    async fn deliver_chat_reply(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
        reply: ChatReply,
    ) -> Result<(), GatewayError> {
        if let Some(messages) = reply.messages {
            self.session_manager
                .replace_messages(session_key, messages)
                .await;
        }
        if !reply.text.is_empty() {
            self.send_message(&incoming.platform, &incoming.chat_id, &reply.text, None)
                .await?;
        }
        if let Some(file) = reply.file {
            let sent = self
                .send_file(
                    &incoming.platform,
                    &incoming.chat_id,
                    &file.path.to_string_lossy(),
                    file.caption.as_deref(),
                )
                .await;
            if let Err(e) = sent {
                self.send_message(
                    &incoming.platform,
                    &incoming.chat_id,
                    &format!("Could not send the file: {e}"),
                    None,
                )
                .await?;
            }
        }
        if let Some(text) = reply.next_turn {
            if !self.queue_own_message(incoming, session_key, text) {
                warn!(
                    platform = %incoming.platform,
                    chat_id = %incoming.chat_id,
                    "the next turn of the session was not queued: the session has no worker or the bot stops"
                );
            }
        }
        Ok(())
    }

    /// Queue a message of our own in the session `key` of `incoming`: it waits for the turn that
    /// runs and for the texts of the chat that wait before it (see `SessionQueue::push_internal`).
    /// False when the session has no worker (a message that did not come through the pump) or the
    /// bot stops.
    fn queue_own_message(&self, incoming: &IncomingMessage, key: &str, text: String) -> bool {
        if self.turns.is_closing() {
            return false;
        }
        let queue = self
            .session_queues
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .filter(|queue| !queue.is_closed())
            .cloned();
        let Some(queue) = queue else {
            return false;
        };
        queue.push_internal(IncomingMessage {
            text,
            message_id: None,
            ..incoming.clone()
        });
        true
    }

    /// Tell the chat commands that a turn of the chat ended (the judge of a standing goal reads its
    /// answer). A turn that the chat or the end of the bot interrupted is no end to judge.
    async fn after_turn(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
        control: &TurnControl,
        turn_started: std::time::Instant,
        answered: bool,
    ) {
        let Some(commands) = self.chat_commands() else {
            return;
        };
        if control.was_interrupted() {
            commands.drop_turn_state(session_key);
            return;
        }
        let end = if answered {
            let last = self.session_manager.get_messages(session_key).await;
            let answer = last
                .last()
                .filter(|message| message.role == MessageRole::Assistant)
                .and_then(|message| message.content.clone());
            TurnEnd::Answered(answer.unwrap_or_default())
        } else {
            TurnEnd::Failed
        };
        let call = self.chat_call(incoming, session_key, turn_started).await;
        let reply = commands.after_turn(&call, end).await;
        if let Err(e) = self.deliver_chat_reply(incoming, session_key, reply).await {
            warn!(
                platform = %incoming.platform,
                chat_id = %incoming.chat_id,
                error = %e,
                "the answer of the chat commands after a turn was not sent"
            );
        }
    }

    /// The queue of the session `key`, with the worker that runs its messages. The first
    /// message of a session makes both; a queue that was closed is made again.
    fn session_queue(self: &Arc<Self>, key: &str) -> Arc<SessionQueue> {
        let mut queues = self
            .session_queues
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(queue) = queues.get(key).filter(|queue| !queue.is_closed()) {
            return queue.clone();
        }
        let queue = Arc::new(SessionQueue::default());
        tokio::spawn(gw_session_worker(
            self.clone(),
            key.to_string(),
            queue.clone(),
        ));
        queues.insert(key.to_string(), queue.clone());
        queue
    }

    /// Put a message of our own into the session of `incoming` (the result of a background
    /// sub-agent). It waits for the turn that runs: it does not interrupt it and the chat
    /// hears nothing. It passes no access check. When the session is free, an ordinary
    /// turn runs over it, as over a text of the user. False when the bot stops.
    pub fn deliver_internal(self: &Arc<Self>, incoming: IncomingMessage) -> bool {
        if self.turns.is_closing() {
            return false;
        }
        let key = self.session_key_of(&incoming);
        self.session_queue(&key).push_internal(incoming);
        true
    }

    /// Say `text` to the chat of `incoming` from a task of its own: the pump never waits for
    /// the network.
    fn tell_in_background(self: &Arc<Self>, incoming: &IncomingMessage, text: &'static str) {
        let gateway = self.clone();
        let (platform, chat_id) = (incoming.platform.clone(), incoming.chat_id.clone());
        tokio::spawn(async move {
            if let Err(e) = gateway.send_message(&platform, &chat_id, text, None).await {
                warn!(%platform, %chat_id, error = %e, "could not answer a message of a busy session");
            }
        });
    }

    /// Take a message of the pump. While a turn of its session runs, the message acts on the
    /// turn when its sender may talk to the bot: an ordinary text interrupts it and runs
    /// next, `/stop` ends it and drops what waits, `/steer` corrects it. In every other case
    /// the message waits in the queue of its session. The queue decides between the turn and
    /// what waits in one critical section. Never waits for the network.
    async fn admit_inbound(
        self: &Arc<Self>,
        msg: IncomingMessage,
        key: &str,
        queue: &Arc<SessionQueue>,
    ) {
        // Asked before the lock of the queue: nothing waits under it.
        let allowed = self.may_talk(&msg).await;
        // The topic of a terminal chat: that chat gets the message, the bot starts none.
        // Only a private Telegram topic can belong to one: any other message gets no wait
        // here, so the texts that come together reach the queue together.
        if allowed
            && msg.platform == "telegram"
            && hermes_tools::topic_store::is_private_topic(&msg.chat_id)
        {
            let (home, message) = (hermes_config::hermes_home(), msg.clone());
            // The database is a file: the pump does not wait for the disk on its own thread.
            let verdict =
                tokio::task::spawn_blocking(move || hand_to_terminal(&home, &message, allowed))
                    .await;
            match verdict {
                Ok(ForTerminal::No) => {}
                Ok(ForTerminal::Stored) => return,
                Ok(ForTerminal::Refused(why)) => return self.tell_in_background(&msg, why),
                Err(error) => {
                    warn!(%error, "the check of a terminal topic failed");
                    return self.tell_in_background(&msg, crate::terminal_topic::NOT_SAVED);
                }
            }
        }
        // The text answers a question of the running turn; a command stays a command.
        if allowed && matches!(classify_busy(&msg.text), BusyInput::Text) {
            let waiter = {
                let mut waiters = self.lock_text_waiters();
                match waiters.get(key) {
                    Some(waiter) if waiter.takes(&msg.text) => waiters.remove(key),
                    _ => None,
                }
            };
            // A send fails when the question ended meanwhile: the text is a message then.
            if waiter.is_some_and(|waiter| waiter.tx.send(msg.text.clone()).is_ok()) {
                return;
            }
        }
        match queue.admit(&self.turns, key, &msg, allowed) {
            Admitted::Queued => {}
            Admitted::Interrupts { ack } => {
                if ack {
                    self.tell_in_background(&msg, INTERRUPT_ACK);
                }
            }
            Admitted::Stopped => {
                self.background_tasks.cancel_session(key);
                self.stop_session_extras(key);
                self.tell_in_background(&msg, STOPPED_REPLY);
            }
            Admitted::SteerUsage => self.tell_in_background(&msg, STEER_USAGE),
            Admitted::Steered => self.tell_in_background(&msg, STEER_ACK),
            Admitted::Now => {
                let gateway = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = gateway.route_message(&msg).await {
                        warn!(
                            platform = %msg.platform,
                            chat_id = %msg.chat_id,
                            error = %e,
                            "command beside a running turn failed"
                        );
                    }
                });
            }
            Admitted::Wait(name) => {
                let gateway = self.clone();
                tokio::spawn(async move {
                    let reply =
                        format!("⏳ Agent is running — wait for the turn to finish, then /{name}.");
                    if let Err(e) = gateway
                        .send_message(&msg.platform, &msg.chat_id, &reply, None)
                        .await
                    {
                        warn!(error = %e, "could not tell the chat to wait");
                    }
                });
            }
        }
    }

    /// Route an incoming message through the full pipeline:
    /// DM check → session lookup → agent loop → response.
    /// A message that goes to the agent registers its turn here, so that a next message can
    /// interrupt it.
    pub async fn route_message(&self, incoming: &IncomingMessage) -> Result<(), GatewayError> {
        self.route_with_turn(incoming, None).await
    }

    /// `route_message` for a caller that registered the turn already (the session worker does,
    /// before the waiting texts join the message). The guard lives until the chat and the
    /// history are written.
    async fn route_with_turn(
        &self,
        incoming: &IncomingMessage,
        turn: Option<TurnGuard>,
    ) -> Result<(), GatewayError> {
        // 1. Check authorization: a direct message by the allow list, a group message by the
        // allow list of its platform. A message of our own (the result of a background
        // sub-agent) is no message of a chat user: it passes no check.
        let internal = turn.as_ref().is_some_and(TurnGuard::is_internal);
        if let Some(turn) = &turn {
            // Only the text of a sender who may prove being the owner is read for bans; a
            // message of our own (a goal step, a child report) never is.
            let owner = !internal
                && self
                    .dm_manager
                    .read()
                    .await
                    .is_owner_on(&incoming.user_id, &incoming.platform);
            turn.control().set_owner_typed(owner);
        }
        let access = if internal {
            Access::Allowed
        } else {
            self.access_of(incoming).await
        };
        if let Access::Refused { reply } = access {
            if incoming.is_dm {
                // The owner reads this line to learn which id to add to allowed_users.
                info!(
                    platform = %incoming.platform,
                    user_id = %incoming.user_id,
                    "direct message refused: user is not in allowed_users"
                );
                // Send the pairing message and return
                if let Some(msg) = reply {
                    self.send_message(&incoming.platform, &incoming.chat_id, &msg, None)
                        .await?;
                }
            } else {
                info!(
                    platform = %incoming.platform,
                    user_id = %incoming.user_id,
                    "group message refused: user is not in allowed_users"
                );
            }
            return Ok(());
        }

        // 2. Get or create session
        let session_key = self.session_key_of(incoming);
        let existing_session = self.session_manager.get_session(&session_key).await;
        let session = self
            .session_manager
            .get_or_create_session(&incoming.platform, &incoming.chat_id, &incoming.user_id)
            .await;
        let session_started = existing_session.is_none();
        let session_auto_reset = existing_session
            .as_ref()
            .map(|s| s.created_at != session.created_at)
            .unwrap_or(false);
        if session_started || session_auto_reset {
            self.emit_hook_event(
                "session:start",
                hook_payloads::session_start_from_incoming(
                    incoming,
                    &session_key,
                    if session_started { "new" } else { "auto_reset" },
                ),
            )
            .await;
        }

        // Slash commands are executed directly by the gateway command runtime; a text that
        // begins with a path goes to the agent.
        if split_command(&incoming.text).is_some()
            && self.execute_slash_command(incoming, &session_key).await?
        {
            return Ok(());
        }

        // The turn that goes to the agent is registered; None while the bot stops.
        let Some(turn) = turn.or_else(|| self.turns.start(&session_key)) else {
            return Ok(());
        };
        let control = turn.control();

        // 3. Add the user message to the session
        self.session_manager
            .add_message(&session_key, Message::user(incoming.text.clone()))
            .await;
        self.bump_input_usage(&session_key, incoming.text.chars().count())
            .await;

        // 4. Get all session messages for the agent loop
        let messages = self.session_manager.get_messages(&session_key).await;

        // 5. Process through agent loop (streaming or non-streaming)
        self.route_to_agent(incoming, messages, &session_key, control)
            .await?;

        Ok(())
    }

    async fn execute_slash_command(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
    ) -> Result<bool, GatewayError> {
        tracing::info!(session = %session_key, text = %incoming.text, "slash command");
        let result = handle_command(&incoming.text);
        if let Some(command_name) = Self::extract_command_name(&incoming.text) {
            let line = incoming.text.trim();
            self.emit_hook_event(
                &format!("command:{}", command_name),
                hook_payloads::command_context(incoming, session_key, command_name.as_str(), line),
            )
            .await;
        }
        let handled = self
            .apply_command_result(incoming, session_key, result)
            .await?;
        self.keep_settings(session_key).await;
        Ok(handled)
    }

    /// Put the choices of the chat `session_key` into its session, so a restart keeps them.
    async fn keep_settings(&self, session_key: &str) {
        let plain = |state: &SessionRuntimeState| serde_json::to_value(state).unwrap_or_default();
        let chosen = self.runtime_state.read().await.get(session_key).map(plain);
        let chosen = chosen.filter(|value| *value != plain(&SessionRuntimeState::default()));
        self.session_manager
            .set_settings(session_key, chosen.unwrap_or_default())
            .await;
    }

    /// Start the session of `session_key` anew and send `reply` to its chat.
    async fn reset_in_place(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
        reply: &str,
    ) -> Result<(), GatewayError> {
        self.emit_hook_event(
            "session:end",
            hook_payloads::session_lifecycle_from_incoming(incoming, session_key),
        )
        .await;
        self.session_manager.reset_session(session_key).await;
        // The sub-agents of the old conversation have nobody to report to.
        self.stop_session_extras(session_key);
        // What was chosen for the old conversation ends with it; how the chat shows a
        // turn (`/verbose`, `/reasoning`) stays.
        if let Some(state) = self.runtime_state.write().await.get_mut(session_key) {
            state.model = None;
            state.provider = None;
            state.yolo = false;
        }
        self.emit_hook_event(
            "session:reset",
            hook_payloads::session_lifecycle_from_incoming(incoming, session_key),
        )
        .await;
        self.send_message(&incoming.platform, &incoming.chat_id, reply, None)
            .await
    }

    /// `/new`: in a private chat with topics the new session gets a topic named `topic` and the
    /// old place keeps its session. Everywhere else the session starts anew in place; when the
    /// platform refused the topic, the reply says why.
    async fn start_new_session(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
        topic: &str,
    ) -> Result<(), GatewayError> {
        const STARTED: &str = "🆕 New conversation started.";
        // The default name of the Python gateway.
        let name = if topic.is_empty() {
            "Hermes Chat"
        } else {
            topic
        };
        let adapter = self.get_adapter(&incoming.platform).await;
        let created = match adapter.filter(|_| incoming.is_dm) {
            Some(adapter) => adapter.create_topic(&incoming.chat_id, name).await,
            None => Ok(None),
        };
        match created {
            Ok(Some(chat_id)) => {
                let header = "🆕 New session in this topic.";
                self.send_message(&incoming.platform, &chat_id, header, None)
                    .await?;
                let line = format!("🆕 New session in the topic \"{name}\".");
                self.send_message(&incoming.platform, &incoming.chat_id, &line, None)
                    .await
            }
            Ok(None) => self.reset_in_place(incoming, session_key, STARTED).await,
            Err(e) => {
                warn!(chat_id = %incoming.chat_id, error = %e, "no topic for the new session");
                let reason = chat_error_text(&e.to_string());
                let reply = format!("{STARTED}\nIt has no topic of its own: {reason}");
                self.reset_in_place(incoming, session_key, &reply).await
            }
        }
    }

    async fn apply_command_result(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
        result: GatewayCommandResult,
    ) -> Result<bool, GatewayError> {
        // Where a platform has admins, only they may turn the questions off, name a folder
        // or a file of this computer, read its clipboard or change its config.
        let guarded = match &result {
            GatewayCommandResult::ToggleYolo(_) => Some("/yolo"),
            GatewayCommandResult::Chat { command, args } => ["/cd", "/image", "/paste", "/config"]
                .into_iter()
                .find(|name| name == command)
                .filter(|name| *name != "/config" || args.split_whitespace().next() == Some("set")),
            _ => None,
        };
        if let Some(command) = guarded {
            let may = {
                let dm = self.dm_manager.read().await;
                !dm.has_admins_on(&incoming.platform)
                    || dm.is_admin_on(&incoming.user_id, &incoming.platform)
            };
            if !may {
                let reply = format!("🚫 {command} requires admin privileges.");
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                return Ok(true);
            }
        }
        match result {
            GatewayCommandResult::Reply(text)
            | GatewayCommandResult::ShowHelp(text)
            | GatewayCommandResult::Unknown(text) => {
                self.send_message(&incoming.platform, &incoming.chat_id, &text, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::ResetSession(reply) => {
                if let Some(commands) = self.chat_commands() {
                    commands.drop_turn_state(session_key);
                }
                self.reset_in_place(incoming, session_key, &reply).await?;
                Ok(true)
            }
            GatewayCommandResult::NewSession { topic } => {
                if let Some(commands) = self.chat_commands() {
                    commands.drop_turn_state(session_key);
                }
                self.start_new_session(incoming, session_key, &topic)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::ShowModel => {
                let text = match self.chat_commands() {
                    Some(commands) => {
                        let call = self
                            .chat_call(incoming, session_key, std::time::Instant::now())
                            .await;
                        format!(
                            "Current model: {}. Use /model <name> to switch.",
                            commands.model_name(&call.context)
                        )
                    }
                    None => "Use /model <name> to switch.".to_string(),
                };
                self.send_message(&incoming.platform, &incoming.chat_id, &text, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::SwitchModel { model, mut reply } => {
                // A name that no turn can run on is refused, and the chat keeps its model.
                if let Some(commands) = self.chat_commands() {
                    let mut context = self
                        .chat_call(incoming, session_key, std::time::Instant::now())
                        .await
                        .context;
                    if model.contains(':') {
                        context.provider = None;
                    }
                    context.model = Some(model.clone());
                    if let Some(error) = commands.model_error(&context) {
                        reply = format!("❌ {error}");
                        self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                            .await?;
                        return Ok(true);
                    }
                }
                let mut states = self.runtime_state.write().await;
                let state = states.entry(session_key.to_string()).or_default();
                // `provider:model` names its provider: it replaces an earlier /provider.
                if model.contains(':') {
                    state.provider = None;
                }
                state.model = Some(model);
                drop(states);
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::SwitchPersonality { name, reply } => {
                let mut states = self.runtime_state.write().await;
                states
                    .entry(session_key.to_string())
                    .or_default()
                    .personality = Some(name);
                drop(states);
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::ApproveUser { user_id } => {
                let mut dm = self.dm_manager.write().await;
                if !dm.is_admin_on(&incoming.user_id, &incoming.platform) {
                    drop(dm);
                    self.send_message(
                        &incoming.platform,
                        &incoming.chat_id,
                        "🚫 /approve requires admin privileges.",
                        None,
                    )
                    .await?;
                    return Ok(true);
                }
                dm.approve_on(&user_id, &incoming.platform);
                drop(dm);
                self.send_message(
                    &incoming.platform,
                    &incoming.chat_id,
                    &format!(
                        "✅ User '{}' has been approved for DM access until the bot restarts. Add the id to allowed_users in the config to keep it.",
                        user_id
                    ),
                    None,
                )
                .await?;
                Ok(true)
            }
            GatewayCommandResult::DenyUser { user_id } => {
                let mut dm = self.dm_manager.write().await;
                if !dm.is_admin_on(&incoming.user_id, &incoming.platform) {
                    drop(dm);
                    self.send_message(
                        &incoming.platform,
                        &incoming.chat_id,
                        "🚫 /deny requires admin privileges.",
                        None,
                    )
                    .await?;
                    return Ok(true);
                }
                // /deny only edits the allowed list: an admin would keep his access.
                if dm.is_admin_on(&user_id, &incoming.platform) {
                    drop(dm);
                    self.send_message(
                        &incoming.platform,
                        &incoming.chat_id,
                        &format!(
                            "🚫 User '{}' is an admin and stays one. Remove the id from admin_users in the config.",
                            user_id
                        ),
                        None,
                    )
                    .await?;
                    return Ok(true);
                }
                dm.deny_on(&user_id, &incoming.platform);
                drop(dm);
                self.send_message(
                    &incoming.platform,
                    &incoming.chat_id,
                    &format!(
                        "⛔ User '{}' has been removed from the DM allowlist until the bot restarts. Remove the id from allowed_users in the config to keep it.",
                        user_id
                    ),
                    None,
                )
                .await?;
                Ok(true)
            }
            GatewayCommandResult::StopAgent(reply) => {
                let stopped_turn = self.turns.stop(session_key);
                let cancelled = self.background_tasks.cancel_session(session_key)
                    + self.stop_session_extras(session_key);
                let reply = if stopped_turn || cancelled > 0 {
                    reply.as_str()
                } else {
                    NOTHING_TO_STOP_REPLY
                };
                self.send_message(&incoming.platform, &incoming.chat_id, reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::Steer { text } => {
                // The pump steers a running turn itself; here the turn ended on the way, or
                // the message came straight to `route_message`.
                let reply = if self.turns.steer(session_key, &text) {
                    STEER_ACK
                } else {
                    "No task is running. Send the text as a message."
                };
                self.send_message(&incoming.platform, &incoming.chat_id, reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::ShowUsage(_) => {
                let text = self.build_usage_text(session_key).await;
                self.send_message(&incoming.platform, &incoming.chat_id, &text, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::ShowInsights(text) => {
                self.send_message(&incoming.platform, &incoming.chat_id, &text, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::ToggleVerbose(_) => {
                let mut states = self.runtime_state.write().await;
                let state = states.entry(session_key.to_string()).or_default();
                state.hide_tools = !state.hide_tools;
                let reply = format!(
                    "📝 Tool rows: {}",
                    if state.hide_tools { "hidden" } else { "shown" }
                );
                drop(states);
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::ToggleYolo(_) => {
                let mut states = self.runtime_state.write().await;
                let state = states.entry(session_key.to_string()).or_default();
                state.yolo = !state.yolo;
                let reply = format!("🤠 YOLO mode: {}", if state.yolo { "ON" } else { "OFF" });
                drop(states);
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::AnswerApproval(allow) => {
                let reply = match (self.answer_approval(session_key, allow), allow) {
                    (true, true) => "✅ Allowed once.",
                    (true, false) => "❌ Denied.",
                    (false, true) => "No command waits for an answer. Usage: /approve <user_id>",
                    (false, false) => "No command waits for an answer. Usage: /deny <user_id>",
                };
                self.send_message(&incoming.platform, &incoming.chat_id, reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::SetHomeChat => {
                let may = self.may_administer(incoming).await;
                let reply = match &self.config.home_dir {
                    _ if !may => "🚫 /sethome requires admin privileges.".to_string(),
                    None => "This program keeps no home folder: the chat is not saved.".to_string(),
                    Some(home) => match hermes_config::home_channels::save_home_channel(
                        home,
                        &incoming.platform,
                        &incoming.chat_id,
                    ) {
                        Ok(()) => "🏠 This chat is now the home chat: scheduled results come here."
                            .to_string(),
                        Err(e) => format!("Could not save the home chat: {e}"),
                    },
                };
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::SetHome { path, reply } => {
                let target = std::path::Path::new(&path);
                let response = if target.exists() && target.is_dir() {
                    let mut states = self.runtime_state.write().await;
                    states.entry(session_key.to_string()).or_default().home = Some(path);
                    reply
                } else {
                    format!("❌ Path not found or not a directory: {}", path)
                };
                self.send_message(&incoming.platform, &incoming.chat_id, &response, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::ShowStatus(_) => {
                let text = self.build_status_text(session_key).await;
                self.send_message(&incoming.platform, &incoming.chat_id, &text, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::ReloadMcp => {
                // The next turn builds its tool registry and opens the connections anew.
                hermes_mcp::reload_configured_tools();
                let mut generation = self.mcp_reload_generation.write().await;
                *generation += 1;
                let current = *generation;
                drop(generation);
                self.send_message(
                    &incoming.platform,
                    &incoming.chat_id,
                    &format!("🔄 MCP servers are read again with your next message (generation {current})."),
                    None,
                )
                .await?;
                Ok(true)
            }
            GatewayCommandResult::SwitchProvider { provider, reply } => {
                let mut states = self.runtime_state.write().await;
                states.entry(session_key.to_string()).or_default().provider = Some(provider);
                drop(states);
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::SwitchProfile { profile, reply } => {
                let mut states = self.runtime_state.write().await;
                states.entry(session_key.to_string()).or_default().profile = Some(profile);
                drop(states);
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::SwitchBranch { branch } => {
                let reply = match branch {
                    Some(name) => {
                        let mut states = self.runtime_state.write().await;
                        states.entry(session_key.to_string()).or_default().branch =
                            Some(name.clone());
                        format!("🌿 Branch context switched to: {}", name)
                    }
                    None => {
                        let branch = self
                            .runtime_state
                            .read()
                            .await
                            .get(session_key)
                            .and_then(|s| s.branch.clone())
                            .unwrap_or_else(|| "main".to_string());
                        format!("🌿 Current branch context: {}", branch)
                    }
                };
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::Rollback { steps } => {
                let mut removed = 0usize;
                for _ in 0..steps {
                    if self
                        .session_manager
                        .pop_last_message(session_key)
                        .await
                        .is_some()
                    {
                        removed += 1;
                    } else {
                        break;
                    }
                }
                // The history must not end inside a tool call: the model API refuses it.
                while self
                    .session_manager
                    .get_messages(session_key)
                    .await
                    .last()
                    .is_some_and(|m| m.role == MessageRole::Tool || m.tool_calls.is_some())
                {
                    self.session_manager.pop_last_message(session_key).await;
                    removed += 1;
                }
                self.send_message(
                    &incoming.platform,
                    &incoming.chat_id,
                    &format!("↪️ Rolled back {} message(s).", removed),
                    None,
                )
                .await?;
                Ok(true)
            }
            GatewayCommandResult::RollbackFiles { turns } => {
                let report = match &self.config.home_dir {
                    Some(home) => Checkpoints::rollback(home, session_key, turns),
                    None => Ok(Vec::new()),
                };
                let reply = match report {
                    Ok(report) if report.is_empty() => "No file changes to roll back.".to_string(),
                    Ok(report) => format!("↪️ Files rolled back:\n{}", report.join("\n")),
                    Err(e) => format!("Could not roll back the files: {e}"),
                };
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::CheckUpdate => {
                let version =
                    std::env::var("HERMES_LATEST_VERSION").unwrap_or_else(|_| "latest".to_string());
                self.send_update_notification(&incoming.platform, &incoming.chat_id, &version)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::BackgroundTask { prompt } => {
                let handled = self
                    .handle_background_command(incoming, session_key, &prompt, false)
                    .await?;
                Ok(handled)
            }
            GatewayCommandResult::BtwTask { prompt } => {
                let handled = self
                    .handle_background_command(incoming, session_key, &prompt, true)
                    .await?;
                Ok(handled)
            }
            GatewayCommandResult::ToggleReasoning(_) => {
                let mut states = self.runtime_state.write().await;
                let state = states.entry(session_key.to_string()).or_default();
                let shown = !state.reasoning.unwrap_or(self.config.show_reasoning);
                state.reasoning = Some(shown);
                let reply = format!(
                    "🧠 Reasoning visibility: {}",
                    if shown { "ON" } else { "OFF" }
                );
                drop(states);
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::Retry => {
                let mut messages = self.session_manager.get_messages(session_key).await;
                // Everything after the last message of the user is the turn to run again.
                let kept = messages
                    .iter()
                    .rposition(|m| m.role == MessageRole::User)
                    .map_or(0, |at| at + 1);
                messages.truncate(kept);
                if messages.is_empty() {
                    self.send_message(
                        &incoming.platform,
                        &incoming.chat_id,
                        "No previous message to retry.",
                        None,
                    )
                    .await?;
                    return Ok(true);
                }
                // A retry is a turn too: a message that comes in while it runs interrupts it.
                let Some(turn) = self.turns.start(session_key) else {
                    return Ok(true);
                };
                self.session_manager
                    .replace_messages(session_key, messages.clone())
                    .await;
                self.route_to_agent(incoming, messages, session_key, turn.control())
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::Undo => {
                let mut messages = self.session_manager.get_messages(session_key).await;
                // The last turn: from the last message of the user to the end.
                let kept = messages
                    .iter()
                    .rposition(|m| m.role == MessageRole::User)
                    .unwrap_or_else(|| messages.len().saturating_sub(1));
                let removed = messages.len() - kept;
                // The files that the removed turn changed go back with it.
                let files =
                    self.config.home_dir.as_ref().map(|home| {
                        Checkpoints::rollback_removed(home, session_key, &messages, kept)
                    });
                let gone = messages.split_off(kept);
                self.session_manager
                    .replace_messages(session_key, messages)
                    .await;
                if !gone.is_empty() {
                    let session = self.session_identity(session_key).await;
                    self.undone
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .entry(session_key.to_string())
                        .or_default()
                        .push(&session, kept, gone);
                }
                let mut reply = if removed == 0 {
                    "Nothing to undo.".to_string()
                } else {
                    format!("↩️ Removed {} message(s) from current session.", removed)
                };
                match files {
                    Some(Ok(report)) if !report.is_empty() => {
                        reply.push_str(&format!("\nFiles rolled back:\n{}", report.join("\n")));
                    }
                    Some(Err(e)) => {
                        reply.push_str(&format!("\nCould not roll back the files: {e}"));
                    }
                    _ => {}
                }
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::Redo => {
                let mut messages = self.session_manager.get_messages(session_key).await;
                let session = self.session_identity(session_key).await;
                let back = self
                    .undone
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .entry(session_key.to_string())
                    .or_default()
                    .take(&session, messages.len());
                let reply = match back {
                    Some(back) => {
                        let put_back = back.len();
                        messages.extend(back);
                        self.session_manager
                            .replace_messages(session_key, messages)
                            .await;
                        format!("↪️ Put back {put_back} message(s).")
                    }
                    None => "Nothing to redo.".to_string(),
                };
                self.send_message(&incoming.platform, &incoming.chat_id, &reply, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::ListTools { filter } => {
                let suffix = match &filter {
                    Some(f) => format!(" (filter: `{}`)", f),
                    None => String::new(),
                };
                let text = format!(
                    "🔧 Tools{}.\nRegistered MCP tools are resolved at runtime after reload.",
                    suffix
                );
                self.send_message(&incoming.platform, &incoming.chat_id, &text, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::EnableTool { name } => {
                self.send_message(
                    &incoming.platform,
                    &incoming.chat_id,
                    &format!(
                        "✅ Tool enabled: `{}` (effective on next agent turn).",
                        name
                    ),
                    None,
                )
                .await?;
                Ok(true)
            }
            GatewayCommandResult::DisableTool { name } => {
                self.send_message(
                    &incoming.platform,
                    &incoming.chat_id,
                    &format!(
                        "⛔ Tool disabled: `{}` (effective on next agent turn).",
                        name
                    ),
                    None,
                )
                .await?;
                Ok(true)
            }
            GatewayCommandResult::ListSessions => {
                let sessions = self
                    .session_manager
                    .get_user_sessions(&incoming.user_id)
                    .await;
                let text = if sessions.is_empty() {
                    "📚 No sessions found for your user.".to_string()
                } else {
                    let mut out = String::from("📚 **Your sessions:**\n\n");
                    for s in sessions {
                        let key = self.session_manager.compose_session_key(
                            &s.platform,
                            &s.chat_id,
                            &s.user_id,
                        );
                        out.push_str(&format!(
                            "• `{}` — {} messages, platform `{}` (id `{}`)\n",
                            key,
                            s.messages.len(),
                            s.platform,
                            s.id
                        ));
                    }
                    out.push_str("\nUse `/sessions <key or id>` to switch.");
                    out
                };
                self.send_message(&incoming.platform, &incoming.chat_id, &text, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::SwitchSession { session_id } => {
                let sessions = self
                    .session_manager
                    .get_user_sessions(&incoming.user_id)
                    .await;
                let matched = sessions.iter().any(|s| {
                    let key = self.session_manager.compose_session_key(
                        &s.platform,
                        &s.chat_id,
                        &s.user_id,
                    );
                    key == session_id || s.id == session_id
                });
                let msg = if matched {
                    format!(
                        "🔁 Session `{}` matches your account.\n\
                         (Cross-chat transcript routing is not fully wired in this gateway build.)",
                        session_id
                    )
                } else {
                    format!(
                        "❌ No session matching `{}` for your user. Try `/sessions` to list keys.",
                        session_id
                    )
                };
                self.send_message(&incoming.platform, &incoming.chat_id, &msg, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::ShowBudget { new_budget } => {
                let mut states = self.runtime_state.write().await;
                let state = states.entry(session_key.to_string()).or_default();
                let msg = match new_budget {
                    Some(b) => {
                        state.budget = Some(b);
                        format!("💰 Usage budget set to {:.4}.", b)
                    }
                    None => match state.budget {
                        Some(b) => format!("💰 Current usage budget: {:.4}.", b),
                        None => {
                            "💰 No usage budget set. Use `/budget <amount>` to set one.".to_string()
                        }
                    },
                };
                drop(states);
                self.send_message(&incoming.platform, &incoming.chat_id, &msg, None)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::Chat { command, args } => {
                // With an argument these reach past the chat: `/cd` moves the one folder of all
                // chats, `/export` names a file on the computer of the bot.
                if matches!(command.as_str(), "/cd" | "/export")
                    && !args.is_empty()
                    && !self.may_administer(incoming).await
                {
                    let refused = format!("🚫 {command} with a path requires admin privileges.");
                    self.send_message(&incoming.platform, &incoming.chat_id, &refused, None)
                        .await?;
                    return Ok(true);
                }
                let Some(commands) = self.chat_commands() else {
                    // Nobody runs it here: the chat hears that, as for any unknown command.
                    self.send_message(
                        &incoming.platform,
                        &incoming.chat_id,
                        &format!("Command {command} is not available in this chat."),
                        None,
                    )
                    .await?;
                    return Ok(true);
                };
                let turn = if commands.runs_agent(&command) {
                    self.turns.start(session_key)
                } else {
                    None
                };
                let mut call = self
                    .chat_call(incoming, session_key, std::time::Instant::now())
                    .await;
                if let Some(turn) = &turn {
                    call.context.control = turn.control();
                }
                let reply = commands.run(&call, &command, &args).await;
                drop(turn);
                self.deliver_chat_reply(incoming, session_key, reply)
                    .await?;
                Ok(true)
            }
            GatewayCommandResult::Noop => Ok(true),
        }
    }

    /// Non-streaming message routing: invoke agent, send complete response.
    /// Run the agent on `messages` the way this gateway answers.
    async fn route_to_agent(
        &self,
        incoming: &IncomingMessage,
        messages: Vec<Message>,
        session_key: &str,
        control: TurnControl,
    ) -> Result<(), GatewayError> {
        let started = std::time::Instant::now();
        self.keep_settings(session_key).await;
        // Where the user message of this turn lies: the runner may change it, and the change
        // goes back only to this place.
        let anchor = match messages.iter().rposition(|m| m.role == MessageRole::User) {
            Some(position) => {
                self.session_manager
                    .conversation_id(session_key)
                    .await
                    .map(|conversation_id| UserAnchor {
                        conversation_id,
                        position,
                        content: messages[position].content.clone(),
                    })
            }
            None => None,
        };
        control.set_anchor(anchor);
        // The mark stays in the session file while the turn runs: the next start goes on
        // with a turn that a crash or a shutdown cut.
        let running = RunningTurn {
            user_id: incoming.user_id.clone(),
            is_dm: incoming.is_dm,
        };
        self.session_manager
            .set_running_turn(session_key, Some(running))
            .await;
        let routed = if self.config.streaming_enabled {
            self.route_streaming(incoming, messages, session_key, control.clone())
                .await
        } else {
            self.route_non_streaming(incoming, messages, session_key, control.clone())
                .await
        };
        if !(self.turns.is_closing() && control.was_interrupted()) {
            self.session_manager
                .set_running_turn(session_key, None)
                .await;
        }
        if control.was_declined() {
            self.drop_declined_text(session_key, &incoming.text).await;
        }
        self.after_turn(incoming, session_key, &control, started, routed.is_ok())
            .await;
        routed
    }

    /// Take the text that the model declined out of the history: a chat that still holds it is
    /// declined again at the next message.
    async fn drop_declined_text(&self, session_key: &str, text: &str) {
        let messages = self.session_manager.get_messages(session_key).await;
        let is_last = messages
            .last()
            .is_some_and(|m| m.role == MessageRole::User && m.content.as_deref() == Some(text));
        if is_last {
            self.session_manager.pop_last_message(session_key).await;
        }
    }

    /// Go on with the turns `cut` by the end of the last run, as the Python gateway does.
    /// Returns how many chats it woke. Take `cut` with `SessionManager::take_cut_turns`
    /// before a message can come in, and call this when the platforms are connected: a turn
    /// that runs now is never taken for a cut one.
    pub fn resume_cut_turns(self: &Arc<Self>, cut: Vec<(Session, RunningTurn)>) -> usize {
        // `_AUTO_CONTINUE_FRESHNESS_SECS_DEFAULT` of Python `gateway/run.py`: a turn that was
        // cut longer ago than this is history, not work to go on with.
        const FRESH: chrono::Duration = chrono::Duration::hours(1);
        const NOTE: &str = "[System note: The previous turn was interrupted by a gateway \
            interruption; the gateway is now back online. Any restart/shutdown command in the \
            history has already run — do NOT re-execute or verify it. Review the conversation \
            history and CONTINUE the interrupted task, answering the latest unanswered user \
            request to completion. You may briefly mention that the session was restored, but \
            do not stop at a restore-only acknowledgement or ask a generic question about what \
            to do next. Do NOT re-run tool calls whose results already appear in the history — \
            resume from the first step that has no recorded result. A tool call with no \
            recorded result has an UNKNOWN effect: inspect current state before retrying it. \
            If the effect cannot be verified and retrying could duplicate an external or \
            irreversible action, stop and ask the user one specific question about that step.]";
        let mut woken = 0;
        for (session, turn) in cut {
            if Utc::now() - session.last_active_at > FRESH {
                continue;
            }
            let incoming = IncomingMessage {
                platform: session.platform,
                chat_id: session.chat_id,
                user_id: turn.user_id,
                text: NOTE.to_string(),
                message_id: None,
                is_dm: turn.is_dm,
                reply_to_message_id: None,
            };
            if self.deliver_internal(incoming) {
                woken += 1;
            }
        }
        woken
    }

    async fn route_non_streaming(
        &self,
        incoming: &IncomingMessage,
        messages: Vec<Message>,
        session_key: &str,
        control: TurnControl,
    ) -> Result<(), GatewayError> {
        self.emit_hook_event(
            "agent:start",
            hook_payloads::agent_start(incoming, session_key, false),
        )
        .await;
        let deferred_messages = Arc::new(StdMutex::new(Vec::new()));
        let deferred_release = Arc::new(AtomicBool::new(false));
        let mut runtime_context = self
            .build_runtime_context(incoming, session_key, control.clone())
            .await;
        runtime_context.deferred_post_delivery_messages = Some(deferred_messages.clone());
        runtime_context.deferred_post_delivery_released = Some(deferred_release.clone());
        let context_handler = self.message_handler_with_context.read().await.clone();
        let response_result = if let Some(handler) = context_handler {
            handler(messages, runtime_context).await
        } else {
            let handler = self.message_handler.read().await;
            let handler = handler
                .as_ref()
                .ok_or_else(|| GatewayError::Platform("No message handler configured".into()))?;
            let messages = self.inject_runtime_hints(session_key, messages).await;
            handler(messages).await
        };
        // The agent is done: what is left of the turn is the delivery of its answer.
        control.mark_ended();
        let response = match response_result {
            Ok(text) => text,
            // The agent ended through the interrupt: the text it wrote so far is all there is.
            Err(_) if control.was_interrupted() => String::new(),
            Err(e) => {
                // The turn failed: the picture of its message is not lost with it.
                self.keep_user_message(session_key, &control).await;
                self.flush_post_delivery_messages(
                    &incoming.platform,
                    &incoming.chat_id,
                    deferred_messages.clone(),
                    deferred_release.clone(),
                )
                .await;
                self.emit_hook_event(
                    "agent:end",
                    hook_payloads::agent_end_error(incoming, session_key, false, &e.to_string()),
                )
                .await;
                return Err(e);
            }
        };

        // An interrupted turn keeps its text, and the mark tells the next turn that the
        // answer is not whole. The chat reads the notice instead of the mark.
        let (response, shown) = if control.was_interrupted() {
            let notice = if self.turns.is_closing() {
                BOT_STOPPED_NOTICE
            } else {
                INTERRUPTED_NOTICE
            };
            if response.trim().is_empty() {
                (INTERRUPTED_MARK.to_string(), None)
            } else {
                (
                    format!("{response}\n\n{INTERRUPTED_MARK}"),
                    Some(format!("{response}\n\n{notice}")),
                )
            }
        } else {
            let shown = Some(response.clone());
            (response, shown)
        };

        self.keep_turn(session_key, &control, &response).await;
        self.bump_output_usage(session_key, response.chars().count())
            .await;

        // Send response back to the platform
        let delivery = match shown {
            Some(shown) => {
                self.send_message(&incoming.platform, &incoming.chat_id, &shown, None)
                    .await
            }
            None => Ok(()),
        };
        self.flush_post_delivery_messages(
            &incoming.platform,
            &incoming.chat_id,
            deferred_messages,
            deferred_release,
        )
        .await;
        self.emit_hook_event(
            "agent:end",
            hook_payloads::agent_end_success(
                incoming,
                session_key,
                false,
                response.chars().count(),
            ),
        )
        .await;

        self.tell_undelivered(incoming, delivery).await
    }

    /// Tell the chat that its answer did not arrive, and give the failure back. A rate limit
    /// gets no notice: it would land inside the same penalty.
    async fn tell_undelivered(
        &self,
        incoming: &IncomingMessage,
        delivery: Result<(), GatewayError>,
    ) -> Result<(), GatewayError> {
        if let Err(e) = &delivery {
            if !e.to_string().contains("retry_after=") {
                let told = self
                    .send_message(
                        &incoming.platform,
                        &incoming.chat_id,
                        DELIVERY_FAILED_NOTICE,
                        None,
                    )
                    .await;
                if let Err(e) = told {
                    warn!(error = %e, "could not tell the chat about the lost answer");
                }
            }
        }
        delivery
    }

    /// Streaming message routing: progressively edit messages as tokens arrive.
    async fn route_streaming(
        &self,
        incoming: &IncomingMessage,
        messages: Vec<Message>,
        session_key: &str,
        control: TurnControl,
    ) -> Result<(), GatewayError> {
        self.emit_hook_event(
            "agent:start",
            hook_payloads::agent_start(incoming, session_key, true),
        )
        .await;
        let deferred_messages = Arc::new(StdMutex::new(Vec::new()));
        let deferred_release = Arc::new(AtomicBool::new(false));
        let mut runtime_context = self
            .build_runtime_context(incoming, session_key, control.clone())
            .await;
        runtime_context.deferred_post_delivery_messages = Some(deferred_messages.clone());
        runtime_context.deferred_post_delivery_released = Some(deferred_release.clone());
        let context_handler = self.streaming_handler_with_context.read().await.clone();
        let legacy_messages = self
            .inject_runtime_hints(session_key, messages.clone())
            .await;

        // Start a stream
        let stream_handle = self
            .stream_manager
            .start_stream(&incoming.platform, &incoming.chat_id)
            .await;
        let stream_id = stream_handle.id.clone();

        let adapter = self.get_adapter(&incoming.platform).await.ok_or_else(|| {
            GatewayError::Platform(format!(
                "No adapter registered for platform: {}",
                incoming.platform
            ))
        })?;

        // One worker applies the events of the turn in order, so edits never overtake
        // each other: answer text, tool rows, reasoning and notes travel through the
        // same channel.
        let (mut reporter, events_rx) = TurnReporter::channel();
        if runtime_context.hide_tools {
            reporter.hide_tools();
        }
        let text_reporter = reporter.clone();
        let on_chunk: Arc<dyn Fn(String) + Send + Sync> =
            Arc::new(move |chunk: String| text_reporter.text(chunk));
        runtime_context.reporter = Some(reporter.clone());
        let mut message =
            TurnMessage::new(&*adapter, &incoming.chat_id, self.stream_manager.config());

        // Invoke the streaming handler while the worker edits the message.
        let handler_future = if let Some(handler) = context_handler {
            handler(messages, runtime_context, on_chunk)
        } else {
            let handler = self.streaming_handler.read().await;
            let handler = handler
                .as_ref()
                .ok_or_else(|| GatewayError::Platform("No streaming handler configured".into()))?;
            handler(legacy_messages, on_chunk)
        };
        let turn = async {
            let result = handler_future.await;
            // The agent is done: what is left of the turn is the delivery of its answer.
            control.mark_ended();
            reporter.done();
            result
        };
        // The chat shows "typing" until the answer or the error is in it.
        let (response_result, delivery) = with_typing(&*adapter, &incoming.chat_id, async {
            let (response_result, ()) = tokio::join!(turn, message.run(events_rx));
            self.stream_manager.finish_stream(&stream_id).await;
            // Looked at first, for an answer and for an error: an interrupt is no error. A
            // turn that ended by itself just before the cancel has no flag: its answer is a
            // normal answer.
            if control.was_interrupted() {
                let notice = if self.turns.is_closing() {
                    BOT_STOPPED_NOTICE
                } else {
                    INTERRUPTED_NOTICE
                };
                return (Ok(message.interrupt(notice).await), Ok(()));
            }
            let delivery = match &response_result {
                Ok(response) => message.deliver(response).await,
                Err(e) => {
                    message.fail(&chat_error_text(&e.to_string())).await;
                    Ok(())
                }
            };
            (response_result, delivery)
        })
        .await;
        let response = match response_result {
            Ok(text) => text,
            Err(e) => {
                // The turn failed: the picture of its message is not lost with it.
                self.keep_user_message(session_key, &control).await;
                self.flush_post_delivery_messages(
                    &incoming.platform,
                    &incoming.chat_id,
                    deferred_messages.clone(),
                    deferred_release.clone(),
                )
                .await;
                self.emit_hook_event(
                    "agent:end",
                    hook_payloads::agent_end_error(incoming, session_key, true, &e.to_string()),
                )
                .await;
                return Err(e);
            }
        };

        // The history keeps the reply even when the chat refused it, so the next turn knows
        // what was said.
        self.keep_turn(session_key, &control, &response).await;
        self.bump_output_usage(session_key, response.chars().count())
            .await;
        self.flush_post_delivery_messages(
            &incoming.platform,
            &incoming.chat_id,
            deferred_messages,
            deferred_release,
        )
        .await;
        self.emit_hook_event(
            "agent:end",
            hook_payloads::agent_end_success(incoming, session_key, true, response.chars().count()),
        )
        .await;

        self.tell_undelivered(incoming, delivery).await
    }

    /// The user message of this turn, as the runner changed it, replaces the saved one: the
    /// next request then sends the same message, with its pictures. It goes only to the place
    /// where the turn began, and only while that message is still there as it was: a message
    /// that came in during the turn, or a new session, is left alone. The check and the
    /// replacement are one change under the lock of the sessions.
    async fn keep_user_message(&self, session_key: &str, control: &TurnControl) {
        let Some(changed) = control.take_user_message() else {
            return;
        };
        let Some(anchor) = control.anchor() else {
            return;
        };
        self.session_manager
            .replace_user_message(
                session_key,
                &anchor.conversation_id,
                anchor.position,
                anchor.content.as_deref(),
                changed,
            )
            .await;
    }

    /// Add a finished turn to the history: its tool calls with their results, then the
    /// reply as the chat got it.
    async fn keep_turn(&self, session_key: &str, control: &TurnControl, reply: &str) {
        self.keep_user_message(session_key, control).await;
        for message in kept_of_turn(control.take_messages()) {
            self.session_manager.add_message(session_key, message).await;
        }
        self.session_manager
            .add_message(session_key, Message::assistant(reply))
            .await;
    }

    async fn inject_runtime_hints(
        &self,
        session_key: &str,
        messages: Vec<Message>,
    ) -> Vec<Message> {
        let state = self
            .runtime_state
            .read()
            .await
            .get(session_key)
            .cloned()
            .unwrap_or_default();

        let mut hints = Vec::new();
        if let Some(model) = state.model {
            hints.push(format!("model={}", model));
        }
        if let Some(provider) = state.provider {
            hints.push(format!("provider={}", provider));
        }
        if let Some(profile) = state.profile {
            hints.push(format!("profile={}", profile));
        }
        if let Some(branch) = state.branch {
            hints.push(format!("branch={}", branch));
        }
        if hints.is_empty() {
            return messages;
        }

        let mut out = Vec::with_capacity(messages.len() + 1);
        out.push(Message::system(format!(
            "[gateway_runtime]\n{}",
            hints.join("\n")
        )));
        out.extend(messages);
        out
    }

    async fn build_runtime_context(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
        control: TurnControl,
    ) -> GatewayRuntimeContext {
        let state = self
            .runtime_state
            .read()
            .await
            .get(session_key)
            .cloned()
            .unwrap_or_default();
        let mcp_reload_generation = *self.mcp_reload_generation.read().await;
        let sender_is_owner = self
            .dm_manager
            .read()
            .await
            .is_owner_on(&incoming.user_id, &incoming.platform);
        // A chat without a session yet has the epoch: the value stays the same between calls.
        let session_started = self
            .session_manager
            .get_session(session_key)
            .await
            .map_or_else(Default::default, |session| session.created_at);

        GatewayRuntimeContext {
            sender_is_owner,
            session_key: session_key.to_string(),
            platform: incoming.platform.clone(),
            chat_id: incoming.chat_id.clone(),
            user_id: incoming.user_id.clone(),
            model: state.model,
            provider: state.provider,
            profile: state.profile,
            branch: state.branch,
            personality: state.personality,
            home: state.home,
            hide_tools: state.hide_tools,
            yolo: state.yolo,
            reasoning: state.reasoning.unwrap_or(self.config.show_reasoning),
            mcp_reload_generation,
            session_started,
            deferred_post_delivery_messages: None,
            deferred_post_delivery_released: None,
            reporter: None,
            control,
        }
    }

    async fn flush_post_delivery_messages(
        &self,
        platform: &str,
        chat_id: &str,
        pending: Arc<StdMutex<Vec<String>>>,
        released: Arc<AtomicBool>,
    ) {
        released.store(true, Ordering::Release);
        let queued = match pending.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(_) => Vec::new(),
        };
        for message in queued {
            if let Err(e) = self.send_message(platform, chat_id, &message, None).await {
                warn!(
                    platform = platform,
                    chat_id = chat_id,
                    error = %e,
                    "Failed to flush deferred post-delivery message"
                );
            }
        }
    }

    async fn bump_input_usage(&self, session_key: &str, chars: usize) {
        let mut usage = self.usage_stats.write().await;
        let stat = usage.entry(session_key.to_string()).or_default();
        stat.user_messages += 1;
        stat.input_chars += chars as u64;
        stat.last_updated_at = Some(Utc::now());
    }

    async fn bump_output_usage(&self, session_key: &str, chars: usize) {
        let mut usage = self.usage_stats.write().await;
        let stat = usage.entry(session_key.to_string()).or_default();
        stat.assistant_messages += 1;
        stat.output_chars += chars as u64;
        stat.last_updated_at = Some(Utc::now());
    }

    async fn build_usage_text(&self, session_key: &str) -> String {
        let usage = self.usage_stats.read().await;
        let stat = usage.get(session_key).cloned().unwrap_or_default();
        let approx_input_tokens = stat.input_chars / 4;
        let approx_output_tokens = stat.output_chars / 4;
        format!(
            "📊 Usage\n- user messages: {}\n- assistant messages: {}\n- input chars: {} (~{} tokens)\n- output chars: {} (~{} tokens)",
            stat.user_messages,
            stat.assistant_messages,
            stat.input_chars,
            approx_input_tokens,
            stat.output_chars,
            approx_output_tokens
        )
    }

    async fn build_status_text(&self, session_key: &str) -> String {
        let state = self
            .runtime_state
            .read()
            .await
            .get(session_key)
            .cloned()
            .unwrap_or_default();
        let usage = self
            .usage_stats
            .read()
            .await
            .get(session_key)
            .cloned()
            .unwrap_or_default();
        let messages = self.session_manager.get_messages(session_key).await;
        let running_tasks = self
            .background_tasks
            .list_tasks()
            .into_iter()
            .filter(|(_, status, _)| *status == TaskStatus::Running)
            .count();

        let hook_line = if let Some(reg) = self.hook_registry.read().await.as_ref() {
            let (inv, ok, err) = reg.stats_snapshot();
            format!("\n- hook handlers: invoked={} ok={} err={}", inv, ok, err)
        } else {
            String::new()
        };

        let body = format!(
            "🧭 Gateway status\n- model: {}\n- provider: {}\n- profile: {}\n- branch: {}\n- personality: {}\n- reasoning: {}\n- tool rows: {}\n- yolo: {}\n- home: {}\n- messages in session: {}\n- running background tasks: {}\n- mcp generation: {}\n- input/output chars: {}/{}",
            state.model.unwrap_or_else(|| "default".to_string()),
            state.provider.unwrap_or_else(|| "default".to_string()),
            state.profile.unwrap_or_else(|| "default".to_string()),
            state.branch.unwrap_or_else(|| "main".to_string()),
            state.personality.unwrap_or_else(|| "default".to_string()),
            if state.reasoning.unwrap_or(self.config.show_reasoning) {
                "ON"
            } else {
                "OFF"
            },
            if state.hide_tools { "hidden" } else { "shown" },
            if state.yolo { "ON" } else { "OFF" },
            state.home.unwrap_or_else(|| "(not set)".to_string()),
            messages.len(),
            running_tasks,
            *self.mcp_reload_generation.read().await,
            usage.input_chars,
            usage.output_chars
        );
        format!("{}{}", body, hook_line)
    }

    async fn handle_background_command(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
        prompt: &str,
        isolated_context: bool,
    ) -> Result<bool, GatewayError> {
        let trimmed = prompt.trim();
        if trimmed.eq_ignore_ascii_case("list") {
            let tasks = self.background_tasks.list_tasks();
            let summary = if tasks.is_empty() {
                "No background tasks.".to_string()
            } else {
                let mut out = String::from("🧵 Background tasks:\n");
                for (id, status, task_prompt) in tasks {
                    out.push_str(&format!("- {} [{:?}] {}\n", id, status, task_prompt));
                }
                out
            };
            self.send_message(&incoming.platform, &incoming.chat_id, &summary, None)
                .await?;
            return Ok(true);
        }
        if let Some(task_id) = trimmed.strip_prefix("cancel ").map(str::trim) {
            let ok = self.background_tasks.cancel(task_id);
            let msg = if ok {
                format!("Cancelled background task {}", task_id)
            } else {
                format!("Task {} was not running or not found", task_id)
            };
            self.send_message(&incoming.platform, &incoming.chat_id, &msg, None)
                .await?;
            return Ok(true);
        }
        if let Some(task_id) = trimmed.strip_prefix("status ").map(str::trim) {
            let msg = match self.background_tasks.get_status(task_id) {
                Some(TaskStatus::Running) => format!("Task {} is running", task_id),
                Some(TaskStatus::Completed) => {
                    let result = self
                        .background_tasks
                        .get_result(task_id)
                        .unwrap_or_default();
                    format!("Task {} completed.\n{}", task_id, result)
                }
                Some(TaskStatus::Failed(err)) => format!("Task {} failed: {}", task_id, err),
                Some(TaskStatus::Cancelled) => format!("Task {} was cancelled", task_id),
                None => format!("Task {} not found", task_id),
            };
            self.send_message(&incoming.platform, &incoming.chat_id, &msg, None)
                .await?;
            return Ok(true);
        }

        // Asked before the task exists: a task without a handler would run for ever.
        let legacy_handler = self.message_handler.read().await.as_ref().cloned();
        let context_handler = self
            .message_handler_with_context
            .read()
            .await
            .as_ref()
            .cloned();
        if context_handler.is_none() && legacy_handler.is_none() {
            return Err(GatewayError::Platform(
                "No message handler configured".into(),
            ));
        }
        let adapter = self.get_adapter(&incoming.platform).await;

        let task_id = if isolated_context {
            Self::python_async_task_id("btw")
        } else {
            Self::python_async_task_id("bg")
        };
        let control = TurnControl::default();
        self.background_tasks
            .submit_with_id(
                task_id.clone(),
                session_key,
                trimmed.to_string(),
                control.cancel.clone(),
            )
            .map_err(GatewayError::Platform)?;

        let preview = Self::gateway_command_preview(trimmed);
        let ack = if isolated_context {
            format!("💬 /btw: \"{}\"\nReply will appear here shortly.", preview)
        } else {
            format!(
                "🔄 Background task started: \"{}\"\nTask ID: {}\nYou can keep chatting — results will appear when done.",
                preview, task_id
            )
        };
        self.send_message(&incoming.platform, &incoming.chat_id, &ack, None)
            .await?;

        let manager = self.background_tasks.clone();
        let task_id_for_task = task_id.clone();
        let (platform, chat_id) = (incoming.platform.clone(), incoming.chat_id.clone());
        // Python `GatewayRunner._run_background_task`: only `user_message=prompt` (fresh session).
        // Python `_run_btw_task`: `conversation_history` snapshot + ephemeral user turn (no tools).
        let original_messages = if isolated_context {
            let mut history = self.session_manager.get_messages(session_key).await;
            let btw_user = format!(
                "[Ephemeral /btw side question. Answer using the conversation \
                 context. No tools available. Be direct and concise.]\n\n{}",
                trimmed
            );
            history.push(Message::user(btw_user));
            history
        } else {
            vec![Message::user(trimmed)]
        };
        let legacy_messages = original_messages.clone();
        let runtime_context = self
            .build_runtime_context(incoming, session_key, control)
            .await;
        tokio::spawn(async move {
            let result = if let Some(handler) = context_handler {
                handler(original_messages, runtime_context).await
            } else if let Some(handler) = legacy_handler {
                handler(legacy_messages).await
            } else {
                Err(GatewayError::Platform(
                    "No message handler configured".into(),
                ))
            };

            let (told, text) = match result {
                Ok(answer) => {
                    let text = if isolated_context {
                        format!("💬 /btw: \"{preview}\"\n\n{answer}")
                    } else {
                        format!("✅ Background task complete\nPrompt: \"{preview}\"\n\n{answer}")
                    };
                    (manager.complete(&task_id_for_task, answer), text)
                }
                Err(err) => {
                    let reason = chat_error_text(&err.to_string());
                    let text = if isolated_context {
                        format!("❌ /btw failed: \"{preview}\"\n{reason}")
                    } else {
                        format!("❌ Background task \"{preview}\" failed\n{reason}")
                    };
                    (manager.fail(&task_id_for_task, err.to_string()), text)
                }
            };
            // A cancelled task has nothing to tell: the chat knows that it was stopped.
            let Some(adapter) = adapter.filter(|_| told) else {
                return;
            };
            if let Err(e) = adapter.send_message(&chat_id, &text, None).await {
                warn!(%platform, %chat_id, task = %task_id_for_task, error = %e, "the result of a background task did not reach the chat");
            }
        });

        Ok(true)
    }

    /// `preview = prompt[:60] + ("..." if len(prompt) > 60 else "")` (Python gateway).
    fn gateway_command_preview(prompt: &str) -> String {
        let t = prompt.trim();
        let mut it = t.chars();
        let head: String = it.by_ref().take(60).collect();
        if it.next().is_some() {
            format!("{}...", head)
        } else {
            head
        }
    }

    /// Python: `f"{kind}_{%H%M%S}_{os.urandom(3).hex()}"` style task ids (`bg_…`, `btw_…`).
    fn python_async_task_id(kind: &str) -> String {
        let ts = chrono::Utc::now().format("%H%M%S");
        let salt = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.subsec_nanos() as u64) ^ d.as_secs().wrapping_mul(0x9e37_79b9_85f0_a7b5))
            .unwrap_or(0xABCDEF);
        format!("{}_{}_{:06x}", kind, ts, salt & 0xFFFFFF)
    }

    fn extract_command_name(text: &str) -> Option<String> {
        let (token, _) = split_command(text)?;
        Some(token[1..].to_string())
    }

    // -----------------------------------------------------------------------
    // Message sending (delegates to adapters)
    // -----------------------------------------------------------------------

    /// Send a text message to a specific platform chat.
    pub async fn send_message(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        let adapter = self.get_adapter(platform).await.ok_or_else(|| {
            GatewayError::Platform(format!("No adapter registered for platform: {}", platform))
        })?;
        adapter.send_message(chat_id, text, parse_mode).await
    }

    /// Send a text message and return the ids of its parts, when the platform gives them.
    pub async fn send_message_parts(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
    ) -> Result<Vec<String>, GatewayError> {
        let adapter = self.get_adapter(platform).await.ok_or_else(|| {
            GatewayError::Platform(format!("No adapter registered for platform: {}", platform))
        })?;
        adapter.send_message_parts(chat_id, text).await
    }

    /// Edit an existing message on a specific platform chat.
    pub async fn edit_message(
        &self,
        platform: &str,
        chat_id: &str,
        message_id: &str,
        text: &str,
    ) -> Result<(), GatewayError> {
        let adapter = self.get_adapter(platform).await.ok_or_else(|| {
            GatewayError::Platform(format!("No adapter registered for platform: {}", platform))
        })?;
        adapter.edit_message(chat_id, message_id, text).await
    }

    /// Send a file to a specific platform chat with an optional caption.
    pub async fn send_file(
        &self,
        platform: &str,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        let adapter = self.get_adapter(platform).await.ok_or_else(|| {
            GatewayError::Platform(format!("No adapter registered for platform: {}", platform))
        })?;
        adapter.send_file(chat_id, file_path, caption).await
    }

    /// Send several files to a chat; a platform with albums groups the pictures. The answer
    /// has the ids of the sent messages when the platform gives them.
    pub async fn send_files(
        &self,
        platform: &str,
        chat_id: &str,
        file_paths: &[String],
        caption: Option<&str>,
    ) -> Result<Vec<String>, GatewayError> {
        let adapter = self.get_adapter(platform).await.ok_or_else(|| {
            GatewayError::Platform(format!("No adapter registered for platform: {}", platform))
        })?;
        adapter.send_files(chat_id, file_paths, caption).await
    }

    // -----------------------------------------------------------------------
    // Accessors
    // -----------------------------------------------------------------------

    /// Get a reference to the session manager.
    pub fn session_manager(&self) -> &Arc<SessionManager> {
        &self.session_manager
    }

    /// Get a reference to the stream manager.
    pub fn stream_manager(&self) -> &Arc<StreamManager> {
        &self.stream_manager
    }

    /// Get a reference to the gateway config.
    pub fn config(&self) -> &GatewayConfig {
        &self.config
    }

    /// List the names of all registered adapters.
    pub async fn adapter_names(&self) -> Vec<String> {
        self.adapters.read().await.keys().cloned().collect()
    }

    /// Periodically expires inactive sessions.
    pub async fn session_expiry_watcher(&self, interval_secs: u64) {
        let mut ticker =
            tokio::time::interval(std::time::Duration::from_secs(interval_secs.max(30)));
        loop {
            ticker.tick().await;
            let expired = self
                .session_manager
                .expire_idle_sessions(|key| self.turns.control_of(key).is_some())
                .await;
            if expired > 0 {
                tracing::info!(expired, "Expired idle sessions");
            }
        }
    }

    /// Monitors adapter health and attempts reconnect through stop/start.
    pub async fn platform_reconnect_watcher(&self, interval_secs: u64) {
        let mut ticker =
            tokio::time::interval(std::time::Duration::from_secs(interval_secs.max(20)));
        loop {
            ticker.tick().await;
            let snapshot = self.adapters.read().await.clone();
            for (name, adapter) in snapshot {
                if !adapter.is_running() {
                    tracing::warn!(platform = %name, "Adapter appears offline, reconnecting");
                    let _ = adapter.start().await;
                }
            }
        }
    }

    /// Prunes stale gateway maps and adapter-side caches (tokens, dedup tables).
    pub async fn gateway_cleanup_watcher(&self, interval_secs: u64) {
        let mut ticker =
            tokio::time::interval(std::time::Duration::from_secs(interval_secs.max(60)));
        loop {
            ticker.tick().await;
            self.run_internal_maintenance_once().await;
        }
    }

    async fn run_internal_maintenance_once(&self) {
        let active: std::collections::HashSet<String> = self
            .session_manager
            .list_session_keys()
            .await
            .into_iter()
            .collect();
        {
            let mut rs = self.runtime_state.write().await;
            rs.retain(|k, _| active.contains(k));
        }
        {
            let mut us = self.usage_stats.write().await;
            us.retain(|k, _| active.contains(k));
        }
        let adapters = self.adapters.read().await.clone();
        for adapter in adapters.values() {
            adapter.maintenance_prune().await;
        }
    }

    /// Build deterministic signature for config-change detection.
    pub fn agent_config_signature(&self) -> String {
        let s = serde_json::to_string(&self.config).unwrap_or_default();
        format!("{:x}", md5::compute(s))
    }

    /// Load optional prefill messages.
    pub fn load_prefill_messages(&self, path: &std::path::Path) -> Vec<Message> {
        let Ok(content) = std::fs::read_to_string(path) else {
            return vec![];
        };
        content
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(Message::user)
            .collect()
    }

    /// Load optional ephemeral system prompt.
    pub fn load_ephemeral_system_prompt(&self, path: &std::path::Path) -> Option<String> {
        std::fs::read_to_string(path)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Resolve model routing candidate for a message (static heuristics only; no adaptive policy store).
    pub fn load_smart_model_routing(&self, text: &str) -> Option<String> {
        Self::heuristic_model_hint(text)
    }

    fn heuristic_model_hint(text: &str) -> Option<String> {
        if text.len() > 2000 || text.contains("analyze") || text.contains("refactor") {
            Some("openai:gpt-4o".to_string())
        } else if text.contains("quick") || text.contains("summary") {
            Some("openai:gpt-4o-mini".to_string())
        } else {
            None
        }
    }

    /// Authorize user based on DM manager and platform context.
    pub async fn is_user_authorized(&self, user_id: &str, platform: &str) -> bool {
        let dm = self.dm_manager.read().await;
        dm.is_authorized(user_id) || dm.handle_dm(user_id, platform).await == DmDecision::Allow
    }

    /// Send update notification message to a chat.
    pub async fn send_update_notification(
        &self,
        platform: &str,
        chat_id: &str,
        latest_version: &str,
    ) -> Result<(), GatewayError> {
        let msg = format!("Update available: Hermes {}", latest_version);
        self.send_message(platform, chat_id, &msg, None).await
    }

    /// Watch external process output and forward to a callback.
    pub async fn run_process_watcher(
        &self,
        mut child: tokio::process::Child,
        on_output: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Result<(), GatewayError> {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| GatewayError::Platform("Process has no stdout".into()))?;
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines
            .next_line()
            .await
            .map_err(|e| GatewayError::Platform(format!("Watcher read error: {}", e)))?
        {
            on_output(line);
        }
        Ok(())
    }

    /// Whether the chat of `session_key` turned `/yolo` on.
    pub async fn session_yolo(&self, session_key: &str) -> bool {
        self.runtime_state
            .read()
            .await
            .get(session_key)
            .is_some_and(|state| state.yolo)
    }
}

/// What the history keeps of a turn: each tool call with all its results, and the text
/// between the calls. Not the notes and nudges the agent loop made for itself, and not
/// the last text: that is the reply, which the gateway adds as the chat got it.
fn kept_of_turn(turn: Vec<Message>) -> Vec<Message> {
    let mut rest = turn
        .into_iter()
        .filter(|m| matches!(m.role, MessageRole::Assistant | MessageRole::Tool))
        .peekable();
    let mut kept = Vec::new();
    while let Some(message) = rest.next() {
        let calls: Vec<&str> = message
            .tool_calls
            .iter()
            .flatten()
            .map(|call| call.id.as_str())
            .collect();
        if calls.is_empty() {
            let has_text = message.content.as_deref().is_some_and(|c| !c.is_empty());
            if message.role == MessageRole::Assistant && has_text && rest.peek().is_some() {
                kept.push(message);
            }
            continue;
        }
        let mut results = Vec::new();
        while let Some(result) = rest.next_if(|m| m.role == MessageRole::Tool) {
            results.push(result);
        }
        let answered = calls.iter().all(|id| {
            results
                .iter()
                .any(|r| r.tool_call_id.as_deref() == Some(*id))
        });
        if answered {
            kept.push(message);
            kept.extend(results);
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook_payloads;
    use crate::hooks::{HookEvent, HookHandler, HookRegistry};
    use crate::session::SessionManager;
    use async_trait::async_trait;
    use hermes_config::session::SessionConfig;
    use std::sync::Mutex;

    struct TestAdapter {
        messages: Arc<Mutex<Vec<(String, String)>>>,
    }

    /// The one text that `TestAdapter` refuses to send.
    const REFUSED_TEXT: &str = "an answer that the chat refuses";

    #[tokio::test]
    async fn a_refused_answer_stays_in_the_history_and_the_chat_hears_of_it() {
        for streaming in [false, true] {
            let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
            let mut dm_manager = DmManager::with_pair_behavior();
            dm_manager.authorize_user("user1");
            let gw = Arc::new(Gateway::new(
                sessions.clone(),
                dm_manager,
                GatewayConfig {
                    streaming_enabled: streaming,
                    ..GatewayConfig::default()
                },
            ));
            let messages = Arc::new(Mutex::new(Vec::new()));
            let adapter = TestAdapter {
                messages: messages.clone(),
            };
            gw.register_adapter("test", Arc::new(adapter)).await;
            gw.set_message_handler(Arc::new(|_| {
                Box::pin(async { Ok(REFUSED_TEXT.to_string()) })
            }))
            .await;
            gw.set_streaming_handler(Arc::new(|_, _| {
                Box::pin(async { Ok(REFUSED_TEXT.to_string()) })
            }))
            .await;

            let incoming = dm_message("test", "user1", "hi");
            let routed = gw.route_message(&incoming).await;
            assert!(routed.is_err(), "streaming={streaming}");

            let key = gw.session_key_of(&incoming);
            let history = sessions.get_messages(&key).await;
            assert_eq!(
                history.last().and_then(|m| m.content.as_deref()),
                Some(REFUSED_TEXT),
                "streaming={streaming}"
            );
            let said = messages.lock().unwrap();
            assert!(
                said.iter().any(|(_, text)| text == DELIVERY_FAILED_NOTICE),
                "streaming={streaming}: {said:?}"
            );
        }
    }

    struct RecordingHook {
        seen: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    }

    #[async_trait]
    impl HookHandler for RecordingHook {
        async fn handle(&self, event: &HookEvent) -> Result<(), String> {
            self.seen
                .lock()
                .unwrap()
                .push((event.event_type.clone(), event.context.clone()));
            Ok(())
        }

        fn name(&self) -> &str {
            "recording-hook"
        }
    }

    #[async_trait]
    impl PlatformAdapter for TestAdapter {
        async fn start(&self) -> Result<(), GatewayError> {
            Ok(())
        }

        async fn stop(&self) -> Result<(), GatewayError> {
            Ok(())
        }

        async fn send_message(
            &self,
            chat_id: &str,
            text: &str,
            _parse_mode: Option<ParseMode>,
        ) -> Result<(), GatewayError> {
            if text == REFUSED_TEXT {
                return Err(GatewayError::SendFailed("HTTP 400: Bad Request".into()));
            }
            self.messages
                .lock()
                .unwrap()
                .push((chat_id.to_string(), text.to_string()));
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
            "test"
        }
    }

    #[test]
    fn gateway_config_default() {
        let cfg = GatewayConfig::default();
        assert!(cfg.ssrf_protection);
        assert!(cfg.media_cache_dir.is_none());
        assert_eq!(cfg.media_cache_max_bytes, 0);
        assert!(!cfg.streaming_enabled);
    }

    #[tokio::test]
    async fn gateway_register_and_list_adapters() {
        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let gw = Gateway::with_defaults(session_mgr, GatewayConfig::default());

        assert!(gw.adapter_names().await.is_empty());
    }

    #[tokio::test]
    async fn gateway_route_dm_denied() {
        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let dm_manager = DmManager::with_ignore_behavior();
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());

        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "unknown_user".into(),
            text: "hello".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };

        // Should succeed (deny silently)
        let result = gw.route_message(&incoming).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn gateway_route_no_handler() {
        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());

        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "hello".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };

        // Should fail because no message handler is set
        let result = gw.route_message(&incoming).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn gateway_route_group_message_skips_dm_check() {
        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let dm_manager = DmManager::with_ignore_behavior();
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());

        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "-group1".into(),
            user_id: "unknown_user".into(),
            text: "hello group".into(),
            message_id: None,
            is_dm: false, // Group message, no DM check
            reply_to_message_id: None,
        };

        // Should fail because no handler, but DM check is skipped
        let result = gw.route_message(&incoming).await;
        assert!(result.is_err()); // No handler configured
    }

    /// Gateway over the lists of `platforms.test` (user1 allowed) with a handler that counts turns.
    async fn gateway_with_lists(
        restrict_groups: bool,
    ) -> (
        Gateway,
        Arc<Mutex<Vec<(String, String)>>>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::atomic::AtomicUsize;
        let sent = Arc::new(Mutex::new(Vec::new()));
        let platforms = HashMap::from([(
            "test".to_string(),
            hermes_config::PlatformConfig {
                enabled: true,
                allowed_users: vec!["user1".to_string()],
                ..Default::default()
            },
        )]);
        let gw = Gateway::new(
            Arc::new(SessionManager::new(SessionConfig::default())),
            DmManager::from_platforms(&platforms),
            GatewayConfig {
                restrict_groups,
                ..GatewayConfig::default()
            },
        );
        gw.register_adapter(
            "test",
            Arc::new(TestAdapter {
                messages: sent.clone(),
            }),
        )
        .await;
        let turns = Arc::new(AtomicUsize::new(0));
        let seen = turns.clone();
        gw.set_message_handler(Arc::new(move |_messages| {
            seen.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok("ok".to_string()) })
        }))
        .await;
        (gw, sent, turns)
    }

    fn group_message(platform: &str, user_id: &str, text: &str) -> IncomingMessage {
        IncomingMessage {
            platform: platform.into(),
            chat_id: "-group1".into(),
            user_id: user_id.into(),
            text: text.into(),
            message_id: None,
            is_dm: false,
            reply_to_message_id: None,
        }
    }

    #[tokio::test]
    async fn restricted_group_drops_stranger_before_session_and_slash_command() {
        let (gw, sent, turns) = gateway_with_lists(true).await;

        for text in ["hello", "/status"] {
            gw.route_message(&group_message("test", "stranger", text))
                .await
                .unwrap();
        }
        // The same id on a platform without lists is a stranger too.
        gw.route_message(&group_message("other", "user1", "hello"))
            .await
            .unwrap();

        assert_eq!(
            turns.load(Ordering::SeqCst),
            0,
            "stranger reached the agent"
        );
        assert!(sent.lock().unwrap().is_empty(), "stranger got a reply");
        let key = gw
            .session_manager
            .compose_session_key("test", "-group1", "stranger");
        assert!(gw.session_manager.get_session(&key).await.is_none());

        gw.route_message(&group_message("test", "user1", "hello"))
            .await
            .unwrap();
        assert_eq!(turns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn restricted_group_leaves_weixin_to_its_own_group_policy() {
        let (gw, sent, turns) = gateway_with_lists(true).await;
        gw.register_adapter(
            "weixin",
            Arc::new(TestAdapter {
                messages: sent.clone(),
            }),
        )
        .await;

        gw.route_message(&group_message("weixin", "stranger", "hello"))
            .await
            .unwrap();
        assert_eq!(turns.load(Ordering::SeqCst), 1, "weixin group was dropped");

        // The other platforms keep the user list.
        for platform in ["telegram", "test"] {
            gw.route_message(&group_message(platform, "stranger", "hello"))
                .await
                .unwrap();
        }
        assert_eq!(
            turns.load(Ordering::SeqCst),
            1,
            "stranger reached the agent"
        );
    }

    #[tokio::test]
    async fn unrestricted_group_lets_a_stranger_through() {
        let (gw, _sent, turns) = gateway_with_lists(false).await;
        gw.route_message(&group_message("test", "stranger", "hello"))
            .await
            .unwrap();
        assert_eq!(turns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn gateway_executes_status_command_without_agent_handler() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
        gw.register_adapter("test", adapter).await;

        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/status".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };

        let result = gw.route_message(&incoming).await;
        assert!(result.is_ok());

        let msgs = sent.lock().unwrap();
        assert!(msgs.iter().any(|(_, text)| text.contains("Gateway status")));
    }

    /// Send `text` from the DM of a user and return what the gateway sent back.
    async fn reply_to(gw: &Gateway, sent: &Mutex<Vec<(String, String)>>, text: &str) -> String {
        let before = sent.lock().unwrap().len();
        gw.route_message(&IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: text.into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        })
        .await
        .unwrap();
        let sent = sent.lock().unwrap();
        sent[before..]
            .iter()
            .map(|(_, text)| text.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn gateway_with_reasoning_config(
        show_reasoning: bool,
    ) -> (Gateway, Arc<Mutex<Vec<(String, String)>>>) {
        gateway_with_config(GatewayConfig {
            show_reasoning,
            ..GatewayConfig::default()
        })
        .await
    }

    async fn gateway_with_config(
        config: GatewayConfig,
    ) -> (Gateway, Arc<Mutex<Vec<(String, String)>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(
            Arc::new(SessionManager::new(SessionConfig::default())),
            dm_manager,
            config,
        );
        gw.register_adapter("test", adapter).await;
        (gw, sent)
    }

    #[tokio::test]
    async fn rollback_files_puts_back_what_the_turn_of_the_chat_changed() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("note.txt");
        std::fs::write(&file, "before").unwrap();
        let (gw, sent) = gateway_with_config(GatewayConfig {
            home_dir: Some(home.path().to_path_buf()),
            ..GatewayConfig::default()
        })
        .await;
        let key = gw
            .session_manager
            .compose_session_key("test", "chat1", "user1");
        Checkpoints::new(home.path(), &key, &[])
            .save(&file)
            .unwrap();
        std::fs::write(&file, "after").unwrap();

        let reply = reply_to(&gw, &sent, "/rollback files").await;

        assert!(reply.contains("restored"), "{reply}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "before");

        // `/undo` takes back the files of the turn that it removes.
        let history = vec![Message::user("write it")];
        Checkpoints::new(home.path(), &key, &history)
            .save(&file)
            .unwrap();
        std::fs::write(&file, "after").unwrap();
        gw.session_manager.replace_messages(&key, history).await;

        let reply = reply_to(&gw, &sent, "/undo").await;

        assert!(reply.contains("restored"), "{reply}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "before");
    }

    #[tokio::test]
    async fn reasoning_command_flips_the_value_that_the_config_gives() {
        // Config on: the first `/reasoning` turns it off for this chat, the next on again.
        let (gw, sent) = gateway_with_reasoning_config(true).await;
        assert!(reply_to(&gw, &sent, "/status")
            .await
            .contains("- reasoning: ON"));
        assert_eq!(
            reply_to(&gw, &sent, "/reasoning").await,
            "🧠 Reasoning visibility: OFF"
        );
        assert!(reply_to(&gw, &sent, "/status")
            .await
            .contains("- reasoning: OFF"));
        assert_eq!(
            reply_to(&gw, &sent, "/reasoning").await,
            "🧠 Reasoning visibility: ON"
        );

        // Config off: the first `/reasoning` turns it on.
        let (gw, sent) = gateway_with_reasoning_config(false).await;
        assert!(reply_to(&gw, &sent, "/status")
            .await
            .contains("- reasoning: OFF"));
        assert_eq!(
            reply_to(&gw, &sent, "/reasoning").await,
            "🧠 Reasoning visibility: ON"
        );
        assert!(reply_to(&gw, &sent, "/status")
            .await
            .contains("- reasoning: ON"));
    }

    #[tokio::test]
    async fn streaming_turn_gets_a_reporter_and_the_reasoning_value_in_force() {
        let (gw, sent) = gateway_with_config(GatewayConfig {
            streaming_enabled: true,
            show_reasoning: true,
            ..GatewayConfig::default()
        })
        .await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_in = seen.clone();
        gw.set_streaming_handler_with_context(Arc::new(move |_messages, ctx, _on_chunk| {
            let seen = seen_in.clone();
            Box::pin(async move {
                seen.lock()
                    .unwrap()
                    .push((ctx.reasoning, ctx.reporter.is_some()));
                Ok("ответ".to_string())
            })
        }))
        .await;
        reply_to(&gw, &sent, "привет").await;
        reply_to(&gw, &sent, "/reasoning").await;
        reply_to(&gw, &sent, "ещё").await;
        // The config value first, then the choice of the chat; a reporter in both turns.
        assert_eq!(*seen.lock().unwrap(), vec![(true, true), (false, true)]);
    }

    #[tokio::test]
    async fn gateway_background_task_lifecycle_commands_work() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
        gw.register_adapter("test", adapter).await;
        gw.set_message_handler(Arc::new(|messages| {
            Box::pin(async move {
                let prompt = messages
                    .last()
                    .and_then(|m| m.content.clone())
                    .unwrap_or_else(|| "none".to_string());
                Ok(format!("done: {}", prompt))
            })
        }))
        .await;

        let start = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/background ping".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&start).await.is_ok());

        let task_id = {
            let msgs = sent.lock().unwrap();
            let queued = msgs
                .iter()
                .find(|(_, text)| text.contains("Background task started"))
                .expect("queue ack should exist");
            queued
                .1
                .lines()
                .find_map(|line| line.strip_prefix("Task ID: ").map(str::trim))
                .expect("task id line")
                .to_string()
        };

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let status = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: format!("/background status {}", task_id),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&status).await.is_ok());

        let msgs = sent.lock().unwrap();
        assert!(msgs.iter().any(|(_, text)| text.contains("completed")));
    }

    #[tokio::test]
    async fn gateway_admin_approve_and_deny_affects_dm_authorization() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_ignore_behavior();
        dm_manager.add_admin("admin1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
        gw.register_adapter("test", adapter).await;

        let approve = IncomingMessage {
            platform: "test".into(),
            chat_id: "admin-chat".into(),
            user_id: "admin1".into(),
            text: "/approve user2".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&approve).await.is_ok());

        // user2 should now pass DM authorization, then fail because no handler is configured.
        let authorized_dm = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat-u2".into(),
            user_id: "user2".into(),
            text: "hello".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&authorized_dm).await.is_err());

        let deny = IncomingMessage {
            platform: "test".into(),
            chat_id: "admin-chat".into(),
            user_id: "admin1".into(),
            text: "/deny user2".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&deny).await.is_ok());

        // user2 should be denied again, and route should return Ok (silently denied).
        let denied_dm = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat-u2".into(),
            user_id: "user2".into(),
            text: "hello again".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&denied_dm).await.is_ok());
    }

    /// Platform block with `unauthorized_dm_behavior: pair`.
    fn pair_block(allowed: &[&str], admins: &[&str]) -> hermes_config::PlatformConfig {
        hermes_config::PlatformConfig {
            enabled: true,
            allowed_users: allowed.iter().map(|s| s.to_string()).collect(),
            admin_users: admins.iter().map(|s| s.to_string()).collect(),
            unauthorized_dm_behavior: hermes_config::UnauthorizedDmBehavior::Pair,
            ..Default::default()
        }
    }

    /// Gateway over `dm` with adapters for `test` and `other` and a handler that counts turns.
    /// Replies land in the returned list as (chat_id, text).
    async fn gateway_over(
        dm: DmManager,
    ) -> (
        Gateway,
        Arc<Mutex<Vec<(String, String)>>>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::atomic::AtomicUsize;
        let sent = Arc::new(Mutex::new(Vec::new()));
        let gw = Gateway::new(
            Arc::new(SessionManager::new(SessionConfig::default())),
            dm,
            GatewayConfig::default(),
        );
        for platform in ["test", "other"] {
            gw.register_adapter(
                platform,
                Arc::new(TestAdapter {
                    messages: sent.clone(),
                }),
            )
            .await;
        }
        let turns = Arc::new(AtomicUsize::new(0));
        let seen = turns.clone();
        gw.set_message_handler(Arc::new(move |_messages| {
            seen.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok("ok".to_string()) })
        }))
        .await;
        (gw, sent, turns)
    }

    /// `test`: user1 allowed, admin1 admin. `other`: admin2 admin. Both answer a stranger with `pair`.
    async fn gateway_with_platform_admins() -> (
        Gateway,
        Arc<Mutex<Vec<(String, String)>>>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let platforms = HashMap::from([
            ("test".to_string(), pair_block(&["user1"], &["admin1"])),
            ("other".to_string(), pair_block(&[], &["admin2"])),
        ]);
        gateway_over(DmManager::from_platforms(&platforms)).await
    }

    fn dm_message(platform: &str, user_id: &str, text: &str) -> IncomingMessage {
        IncomingMessage {
            platform: platform.into(),
            chat_id: format!("chat-{user_id}"),
            user_id: user_id.into(),
            text: text.into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        }
    }

    fn last_reply(sent: &Mutex<Vec<(String, String)>>) -> String {
        sent.lock().unwrap().last().expect("no reply").1.clone()
    }

    #[tokio::test]
    async fn yolo_cd_and_image_are_for_admins_where_the_platform_has_admins() {
        let (gw, sent, _turns) = gateway_with_platform_admins().await;
        for command in [
            "/yolo",
            "/cd /",
            "/image a.png",
            "/paste",
            "/config set respect_gitignore false",
        ] {
            // All but `/yolo` are chat commands: somebody has to name them.
            let (name, args) = command.split_once(' ').unwrap_or((command, ""));
            let result = match name {
                "/yolo" => GatewayCommandResult::ToggleYolo(String::new()),
                _ => GatewayCommandResult::Chat {
                    command: name.into(),
                    args: args.into(),
                },
            };
            gw.apply_command_result(&dm_message("test", "user1", command), "s", result)
                .await
                .unwrap();
            let reply = last_reply(&sent);
            assert!(reply.contains("admin privileges"), "{command}: {reply}");
        }
        gw.route_message(&dm_message("test", "admin1", "/yolo"))
            .await
            .unwrap();
        assert!(last_reply(&sent).contains("YOLO mode: ON"));
    }

    #[tokio::test]
    async fn platform_admin_approves_a_user_on_his_platform_only() {
        let (gw, sent, turns) = gateway_with_platform_admins().await;

        gw.route_message(&dm_message("test", "admin1", "/approve 555"))
            .await
            .unwrap();
        let reply = last_reply(&sent);
        assert!(reply.contains("approved"), "{reply}");
        assert!(
            reply.contains("restart") && reply.contains("allowed_users"),
            "the reply must say that the approval ends with the restart: {reply}"
        );

        gw.route_message(&dm_message("test", "555", "hello"))
            .await
            .unwrap();
        assert_eq!(turns.load(Ordering::SeqCst), 1, "approved user was refused");
        // The same id on another platform gets nothing.
        gw.route_message(&dm_message("other", "555", "hello"))
            .await
            .unwrap();
        assert_eq!(turns.load(Ordering::SeqCst), 1, "approval leaked");
    }

    #[tokio::test]
    async fn admin_of_another_platform_cannot_approve_or_deny() {
        let (gw, sent, turns) = gateway_with_platform_admins().await;

        // In a group the command reaches the admin check of the platform the message came from.
        for (platform, admin) in [("test", "admin2"), ("other", "admin1")] {
            for command in ["/approve 555", "/deny user1"] {
                gw.route_message(&group_message(platform, admin, command))
                    .await
                    .unwrap();
                let reply = last_reply(&sent);
                assert!(reply.contains("requires admin privileges"), "{reply}");
            }
        }
        for platform in ["test", "other"] {
            gw.route_message(&dm_message(platform, "555", "hello"))
                .await
                .unwrap();
        }
        gw.route_message(&dm_message("test", "user1", "hello"))
            .await
            .unwrap();
        assert_eq!(
            turns.load(Ordering::SeqCst),
            1,
            "only user1 (still allowed on test) reaches the agent"
        );
    }

    #[tokio::test]
    async fn allowed_user_who_is_no_admin_cannot_approve_or_deny() {
        let (gw, sent, turns) = gateway_with_platform_admins().await;

        for command in ["/approve 555", "/deny user1"] {
            gw.route_message(&dm_message("test", "user1", command))
                .await
                .unwrap();
            let reply = last_reply(&sent);
            assert!(reply.contains("requires admin privileges"), "{reply}");
        }
        gw.route_message(&dm_message("test", "555", "hello"))
            .await
            .unwrap();
        gw.route_message(&dm_message("test", "user1", "hello"))
            .await
            .unwrap();
        assert_eq!(turns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn platform_admin_deny_removes_an_allowed_user_of_his_platform() {
        let (gw, sent, turns) = gateway_with_platform_admins().await;

        gw.route_message(&dm_message("test", "admin1", "/deny user1"))
            .await
            .unwrap();
        let reply = last_reply(&sent);
        assert!(reply.contains("removed"), "{reply}");
        gw.route_message(&dm_message("test", "user1", "hello"))
            .await
            .unwrap();
        assert_eq!(turns.load(Ordering::SeqCst), 0, "denied user got through");
    }

    #[tokio::test]
    async fn deny_of_a_platform_admin_is_refused_and_he_stays_admin() {
        let (gw, sent, turns) = gateway_with_platform_admins().await;

        gw.route_message(&dm_message("test", "admin1", "/deny admin1"))
            .await
            .unwrap();
        let reply = last_reply(&sent);
        assert!(reply.contains("stays"), "{reply}");
        gw.route_message(&dm_message("test", "admin1", "hello"))
            .await
            .unwrap();
        assert_eq!(turns.load(Ordering::SeqCst), 1, "admin was locked out");
    }

    #[tokio::test]
    async fn pair_answer_names_the_approve_command_and_promises_no_notification() {
        let (gw, sent, turns) = gateway_with_platform_admins().await;

        gw.route_message(&dm_message("test", "999", "hello"))
            .await
            .unwrap();
        let reply = last_reply(&sent);
        assert!(reply.contains("/approve 999"), "{reply}");
        assert!(
            !reply.contains("notified") && !reply.contains("submitted"),
            "{reply}"
        );
        assert_eq!(turns.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn global_admin_changes_the_list_of_a_platform_that_has_a_block() {
        let platforms = HashMap::from([("test".to_string(), pair_block(&["user1"], &["admin1"]))]);
        let mut dm = DmManager::from_platforms(&platforms);
        dm.add_admin("root");
        let (gw, sent, turns) = gateway_over(dm).await;

        gw.route_message(&dm_message("test", "root", "/approve 555"))
            .await
            .unwrap();
        assert!(last_reply(&sent).contains("approved"));
        gw.route_message(&dm_message("test", "555", "hello"))
            .await
            .unwrap();
        assert_eq!(turns.load(Ordering::SeqCst), 1);
        // `other` has no block: the global list stays untouched.
        gw.route_message(&dm_message("other", "555", "hello"))
            .await
            .unwrap();
        assert_eq!(turns.load(Ordering::SeqCst), 1, "approval went global");

        gw.route_message(&dm_message("test", "root", "/deny 555"))
            .await
            .unwrap();
        gw.route_message(&dm_message("test", "555", "hello"))
            .await
            .unwrap();
        assert_eq!(turns.load(Ordering::SeqCst), 1, "denied user got through");
    }

    #[tokio::test]
    async fn gateway_reload_mcp_and_status_reflect_runtime_state() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
        gw.register_adapter("test", adapter).await;

        let provider = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/provider openrouter".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&provider).await.is_ok());

        let profile = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/profile prod".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&profile).await.is_ok());

        let reload = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/reload_mcp".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&reload).await.is_ok());

        let status = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/status".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&status).await.is_ok());

        let msgs = sent.lock().unwrap();
        let status_text = msgs
            .iter()
            .rev()
            .find_map(|(_, text)| {
                if text.contains("Gateway status") {
                    Some(text.clone())
                } else {
                    None
                }
            })
            .expect("status response should exist");
        assert!(status_text.contains("provider: openrouter"));
        assert!(status_text.contains("profile: prod"));
        assert!(status_text.contains("mcp generation: 1"));
    }

    #[tokio::test]
    async fn a_new_process_goes_on_with_the_chat_of_the_old_one() {
        let folder = tempfile::tempdir().unwrap();
        let start = || async {
            let sessions =
                SessionManager::new(SessionConfig::default()).with_store(folder.path().into());
            let cut = sessions.take_cut_turns().await;
            let mut dm_manager = DmManager::with_pair_behavior();
            dm_manager.authorize_user("user1");
            let gw = Arc::new(Gateway::new(
                Arc::new(sessions),
                dm_manager,
                GatewayConfig::default(),
            ));
            let messages = Arc::new(Mutex::new(Vec::new()));
            gw.register_adapter("test", Arc::new(TestAdapter { messages }))
                .await;
            let (asked, turns) = tokio::sync::mpsc::unbounded_channel::<Vec<Message>>();
            gw.set_message_handler(Arc::new(move |messages| {
                let asked = asked.clone();
                Box::pin(async move {
                    let hangs = messages
                        .iter()
                        .any(|m| m.content.as_deref() == Some("hang"));
                    let resumed = messages
                        .iter()
                        .filter_map(|m| m.content.as_deref())
                        .any(|text| text.starts_with("[System note:"));
                    let _ = asked.send(messages);
                    if hangs && !resumed {
                        std::future::pending::<()>().await;
                    }
                    Ok("ok".to_string())
                })
            }))
            .await;
            (gw, turns, cut)
        };

        let (old, mut turns, _) = start().await;
        old.route_message(&dm_message("test", "user1", "/model gpt-4.1"))
            .await
            .unwrap();
        let running = tokio::spawn({
            let old = old.clone();
            async move {
                old.route_message(&dm_message("test", "user1", "hang"))
                    .await
            }
        });
        turns.recv().await.unwrap();
        // The process dies in the middle of the turn.
        running.abort();
        let _ = running.await;
        drop(old);

        let (new, mut turns, cut) = start().await;
        assert_eq!(new.resume_cut_turns(cut), 1);
        let messages = turns.recv().await.unwrap();
        let said: Vec<&str> = messages
            .iter()
            .filter_map(|m| m.content.as_deref())
            .collect();
        assert!(said.contains(&"hang"), "the history is gone: {said:?}");
        assert!(
            said.iter().any(|text| text.contains("gpt-4.1")),
            "the model is gone: {said:?}"
        );
    }

    #[tokio::test]
    async fn gateway_runtime_state_is_injected_into_agent_messages() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
        gw.register_adapter("test", adapter).await;
        gw.set_message_handler(Arc::new(|messages| {
            Box::pin(async move {
                let hint = messages
                    .iter()
                    .find(|m| {
                        m.role == MessageRole::System
                            && m.content
                                .as_deref()
                                .unwrap_or("")
                                .contains("[gateway_runtime]")
                    })
                    .and_then(|m| m.content.clone())
                    .unwrap_or_else(|| "no-runtime-hints".to_string());
                Ok(hint)
            })
        }))
        .await;

        let set_provider = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/provider openai".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&set_provider).await.is_ok());

        let set_model = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/model gpt-4o".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&set_model).await.is_ok());

        let set_profile = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/profile prod".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&set_profile).await.is_ok());

        let set_branch = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/branch feature/parity".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&set_branch).await.is_ok());

        let normal = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "hello".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&normal).await.is_ok());

        let msgs = sent.lock().unwrap();
        let echoed = msgs
            .iter()
            .rev()
            .find_map(|(_, text)| {
                if text.contains("[gateway_runtime]") {
                    Some(text.clone())
                } else {
                    None
                }
            })
            .expect("runtime hint response should exist");

        assert!(echoed.contains("model=gpt-4o"));
        assert!(echoed.contains("provider=openai"));
        assert!(echoed.contains("profile=prod"));
        assert!(echoed.contains("branch=feature/parity"));
    }

    #[tokio::test]
    async fn gateway_context_handler_receives_structured_runtime_context() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
        gw.register_adapter("test", adapter).await;
        gw.set_message_handler_with_context(Arc::new(|messages, ctx| {
            Box::pin(async move {
                let payload = format!(
                    "ctx model={:?} provider={:?} profile={:?} branch={:?} platform={} user={} session={} has_legacy_hint={}",
                    ctx.model,
                    ctx.provider,
                    ctx.profile,
                    ctx.branch,
                    ctx.platform,
                    ctx.user_id,
                    ctx.session_key,
                    messages.iter().any(|m| m
                        .content
                        .as_deref()
                        .unwrap_or("")
                        .contains("[gateway_runtime]"))
                );
                Ok(payload)
            })
        }))
        .await;

        let setup_cmds = vec![
            "/provider openai",
            "/model gpt-4o-mini",
            "/profile prod",
            "/branch feat-123",
        ];
        for cmd in setup_cmds {
            let incoming = IncomingMessage {
                platform: "test".into(),
                chat_id: "chat1".into(),
                user_id: "user1".into(),
                text: cmd.to_string(),
                message_id: None,
                is_dm: true,
                reply_to_message_id: None,
            };
            assert!(gw.route_message(&incoming).await.is_ok());
        }

        let normal = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "run".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&normal).await.is_ok());

        let msgs = sent.lock().unwrap();
        let echoed = msgs
            .iter()
            .rev()
            .find_map(|(_, text)| {
                if text.starts_with("ctx model=") {
                    Some(text.clone())
                } else {
                    None
                }
            })
            .expect("context response should exist");
        assert!(echoed.contains("Some(\"gpt-4o-mini\")"));
        assert!(echoed.contains("Some(\"openai\")"));
        assert!(echoed.contains("Some(\"prod\")"));
        assert!(echoed.contains("Some(\"feat-123\")"));
        assert!(echoed.contains("platform=test"));
        assert!(echoed.contains("user=user1"));
        assert!(echoed.contains("has_legacy_hint=false"));
    }

    #[tokio::test]
    async fn gateway_deferred_post_delivery_messages_flush_after_main_reply() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
        gw.register_adapter("test", adapter).await;
        gw.set_message_handler_with_context(Arc::new(|_messages, ctx| {
            Box::pin(async move {
                let pending = ctx
                    .deferred_post_delivery_messages
                    .expect("deferred queue should be present");
                let released = ctx
                    .deferred_post_delivery_released
                    .expect("release flag should be present");
                assert!(
                    !released.load(std::sync::atomic::Ordering::Acquire),
                    "release must remain false before main reply delivery"
                );
                pending
                    .lock()
                    .unwrap()
                    .push("💾 deferred-memory-update".to_string());
                Ok("main-response".to_string())
            })
        }))
        .await;

        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "hello".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&incoming).await.is_ok());

        let msgs = sent.lock().unwrap();
        let ordered: Vec<String> = msgs.iter().map(|(_, t)| t.clone()).collect();
        assert_eq!(
            ordered,
            vec![
                "main-response".to_string(),
                "💾 deferred-memory-update".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn gateway_status_then_main_then_deferred_order_matches_python_chain() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Arc::new(Gateway::new(
            session_mgr,
            dm_manager,
            GatewayConfig::default(),
        ));
        gw.register_adapter("test", adapter).await;

        let gw_for_handler = gw.clone();
        gw.set_message_handler_with_context(Arc::new(move |_messages, ctx| {
            let gw = gw_for_handler.clone();
            Box::pin(async move {
                let pending = ctx
                    .deferred_post_delivery_messages
                    .expect("deferred queue should be present");
                pending.lock().unwrap().push("💾 bg-review".to_string());

                // Mirrors Python's status_callback: status is forwarded immediately.
                gw.send_message(&ctx.platform, &ctx.chat_id, "⚠️ context pressure", None)
                    .await
                    .expect("status callback send should succeed");

                Ok("main-response".to_string())
            })
        }))
        .await;

        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "hello".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&incoming).await.is_ok());

        let msgs = sent.lock().unwrap();
        let ordered: Vec<String> = msgs.iter().map(|(_, t)| t.clone()).collect();
        assert_eq!(
            ordered,
            vec![
                "⚠️ context pressure".to_string(),
                "main-response".to_string(),
                "💾 bg-review".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn gateway_streaming_flushes_deferred_after_stream_finishes() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let mut cfg = GatewayConfig::default();
        cfg.streaming_enabled = true;
        let gw = Arc::new(Gateway::new(session_mgr, dm_manager, cfg));
        gw.register_adapter("test", adapter).await;

        gw.set_streaming_handler_with_context(Arc::new(|_messages, ctx, _on_chunk| {
            Box::pin(async move {
                let pending = ctx
                    .deferred_post_delivery_messages
                    .expect("deferred queue should be present");
                let released = ctx
                    .deferred_post_delivery_released
                    .expect("release flag should be present");
                assert!(
                    !released.load(std::sync::atomic::Ordering::Acquire),
                    "release must stay false while stream handler is running"
                );
                pending
                    .lock()
                    .unwrap()
                    .push("💾 stream-bg-review".to_string());
                Ok("stream-final".to_string())
            })
        }))
        .await;

        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "hello".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&incoming).await.is_ok());

        let msgs = sent.lock().unwrap();
        let ordered: Vec<String> = msgs.iter().map(|(_, t)| t.clone()).collect();
        assert_eq!(
            ordered,
            vec![
                "stream-final".to_string(),
                "💾 stream-bg-review".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn gateway_emits_agent_start_and_end_hooks() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });
        let hook_seen = Arc::new(Mutex::new(Vec::new()));
        let mut hooks = HookRegistry::new();
        hooks.register_in_process(
            "agent:*",
            Arc::new(RecordingHook {
                seen: hook_seen.clone(),
            }),
        );

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
        gw.set_hook_registry(Arc::new(hooks)).await;
        gw.register_adapter("test", adapter).await;
        gw.set_message_handler(Arc::new(|_messages| {
            Box::pin(async move { Ok("main-response".to_string()) })
        }))
        .await;

        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "hello".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&incoming).await.is_ok());

        let events = hook_seen.lock().unwrap();
        let names: Vec<String> = events.iter().map(|(name, _)| name.clone()).collect();
        assert_eq!(
            names,
            vec!["agent:start".to_string(), "agent:end".to_string()]
        );
        let end_payload = events
            .iter()
            .find(|(name, _)| name == "agent:end")
            .map(|(_, ctx)| ctx.clone())
            .expect("agent:end payload should exist");
        assert_eq!(end_payload["success"], serde_json::json!(true));
    }

    #[tokio::test]
    async fn gateway_hook_event_order_captures_start_status_step_end() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });
        let hook_seen = Arc::new(Mutex::new(Vec::new()));
        let mut hooks = HookRegistry::new();
        hooks.register_in_process(
            "agent:*",
            Arc::new(RecordingHook {
                seen: hook_seen.clone(),
            }),
        );

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Arc::new(Gateway::new(
            session_mgr,
            dm_manager,
            GatewayConfig::default(),
        ));
        gw.set_hook_registry(Arc::new(hooks)).await;
        gw.register_adapter("test", adapter).await;

        let gw_for_handler = gw.clone();
        gw.set_message_handler_with_context(Arc::new(move |_messages, ctx| {
            let gw = gw_for_handler.clone();
            Box::pin(async move {
                gw.emit_hook_event(
                    "agent:status",
                    hook_payloads::agent_status(
                        ctx.platform.clone(),
                        ctx.chat_id.clone(),
                        ctx.user_id.clone(),
                        ctx.session_key.clone(),
                        "lifecycle",
                        "Context pressure 85%",
                    ),
                )
                .await;
                gw.emit_hook_event(
                    "agent:step",
                    hook_payloads::agent_step(
                        ctx.platform.clone(),
                        ctx.chat_id.clone(),
                        ctx.user_id.clone(),
                        ctx.session_key.clone(),
                        1,
                        vec!["memory".into()],
                        vec![serde_json::json!({"name":"memory","result":"ok"})],
                    ),
                )
                .await;
                Ok("done".to_string())
            })
        }))
        .await;

        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "hello".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&incoming).await.is_ok());

        let events = hook_seen.lock().unwrap();
        let names: Vec<String> = events.iter().map(|(name, _)| name.clone()).collect();
        assert_eq!(
            names,
            vec![
                "agent:start".to_string(),
                "agent:status".to_string(),
                "agent:step".to_string(),
                "agent:end".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn gateway_emits_session_start_and_command_hook_events() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });
        let hook_seen = Arc::new(Mutex::new(Vec::new()));
        let mut hooks = HookRegistry::new();
        hooks.register_in_process(
            "session:*",
            Arc::new(RecordingHook {
                seen: hook_seen.clone(),
            }),
        );
        hooks.register_in_process(
            "command:*",
            Arc::new(RecordingHook {
                seen: hook_seen.clone(),
            }),
        );

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
        gw.set_hook_registry(Arc::new(hooks)).await;
        gw.register_adapter("test", adapter).await;

        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/status".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&incoming).await.is_ok());

        let events = hook_seen.lock().unwrap();
        let names: Vec<String> = events.iter().map(|(name, _)| name.clone()).collect();
        assert!(names.contains(&"session:start".to_string()));
        assert!(names.contains(&"command:status".to_string()));
    }

    #[tokio::test]
    async fn gateway_emits_command_hook_for_unknown_slash() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });
        let hook_seen = Arc::new(Mutex::new(Vec::new()));
        let mut hooks = HookRegistry::new();
        hooks.register_in_process(
            "command:*",
            Arc::new(RecordingHook {
                seen: hook_seen.clone(),
            }),
        );

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
        gw.set_hook_registry(Arc::new(hooks)).await;
        gw.register_adapter("test", adapter).await;

        let incoming = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "  /nosuchplugincmd_xyz arg  ".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&incoming).await.is_ok());

        let events = hook_seen.lock().unwrap();
        let cmd_events: Vec<_> = events
            .iter()
            .filter(|(n, _)| n.starts_with("command:"))
            .collect();
        assert_eq!(cmd_events.len(), 1);
        assert_eq!(cmd_events[0].0, "command:nosuchplugincmd_xyz");
        assert_eq!(
            cmd_events[0].1.get("text").and_then(|v| v.as_str()),
            Some("/nosuchplugincmd_xyz arg")
        );
    }

    #[test]
    fn hook_name_of_a_command_has_no_bot_suffix_and_a_path_has_none() {
        assert_eq!(
            Gateway::extract_command_name(" /Stop@my_bot now").as_deref(),
            Some("stop")
        );
        assert_eq!(Gateway::extract_command_name("/home/x look"), None);
        assert_eq!(Gateway::extract_command_name("hello"), None);
    }

    #[tokio::test]
    async fn gateway_emits_session_end_and_reset_for_reset_command() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let adapter = Arc::new(TestAdapter {
            messages: sent.clone(),
        });
        let hook_seen = Arc::new(Mutex::new(Vec::new()));
        let mut hooks = HookRegistry::new();
        hooks.register_in_process(
            "session:*",
            Arc::new(RecordingHook {
                seen: hook_seen.clone(),
            }),
        );

        let session_mgr = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut dm_manager = DmManager::with_pair_behavior();
        dm_manager.authorize_user("user1");
        let gw = Gateway::new(session_mgr, dm_manager, GatewayConfig::default());
        gw.set_hook_registry(Arc::new(hooks)).await;
        gw.register_adapter("test", adapter).await;
        gw.set_message_handler(Arc::new(|_messages| {
            Box::pin(async move { Ok("assistant".to_string()) })
        }))
        .await;

        let normal = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "hello".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&normal).await.is_ok());

        let reset = IncomingMessage {
            platform: "test".into(),
            chat_id: "chat1".into(),
            user_id: "user1".into(),
            text: "/reset".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        assert!(gw.route_message(&reset).await.is_ok());

        let events = hook_seen.lock().unwrap();
        let names: Vec<String> = events.iter().map(|(name, _)| name.clone()).collect();
        assert!(names.contains(&"session:end".to_string()));
        assert!(names.contains(&"session:reset".to_string()));
    }

    /// A message that comes in while a turn runs: the turn ends in the chat and in the
    /// history, and the next turn starts after it.
    mod interrupt {
        use super::*;
        use std::time::Duration;
        use tokio::sync::Notify;

        const MARK: &str = "[This response was interrupted by the user.]";

        /// The chat of the user: what it shows now, in the order of the messages.
        struct Chat {
            shown: Mutex<Vec<String>>,
            editable: bool,
            /// A `send_message` of exactly this text tells `held` and waits for `proceed`
            /// before it shows the text: the delivery of an answer, slowed down.
            hold_text: Mutex<Option<String>>,
            held: Notify,
            proceed: Notify,
        }

        impl Chat {
            fn texts(&self) -> Vec<String> {
                self.shown.lock().unwrap().clone()
            }
        }

        #[async_trait]
        impl PlatformAdapter for Chat {
            async fn start(&self) -> Result<(), GatewayError> {
                Ok(())
            }

            async fn stop(&self) -> Result<(), GatewayError> {
                Ok(())
            }

            async fn send_message(
                &self,
                _chat_id: &str,
                text: &str,
                _parse_mode: Option<ParseMode>,
            ) -> Result<(), GatewayError> {
                let hold = self.hold_text.lock().unwrap().as_deref() == Some(text);
                if hold {
                    self.held.notify_one();
                    self.proceed.notified().await;
                }
                self.shown.lock().unwrap().push(text.to_string());
                Ok(())
            }

            async fn send_message_with_id(
                &self,
                _chat_id: &str,
                text: &str,
                _parse_mode: Option<ParseMode>,
            ) -> Result<Option<String>, GatewayError> {
                let mut shown = self.shown.lock().unwrap();
                shown.push(text.to_string());
                Ok(self.editable.then(|| (shown.len() - 1).to_string()))
            }

            async fn edit_message(
                &self,
                _chat_id: &str,
                message_id: &str,
                text: &str,
            ) -> Result<(), GatewayError> {
                let index: usize = message_id.parse().unwrap();
                self.shown.lock().unwrap()[index] = text.to_string();
                Ok(())
            }

            async fn send_file(
                &self,
                _chat_id: &str,
                file_path: &str,
                _caption: Option<&str>,
            ) -> Result<(), GatewayError> {
                self.shown.lock().unwrap().push(format!("file {file_path}"));
                Ok(())
            }

            fn can_edit_sent(&self) -> bool {
                self.editable
            }

            fn is_running(&self) -> bool {
                true
            }

            fn platform_name(&self) -> &str {
                "test"
            }
        }

        /// What the handler saw and did.
        #[derive(Default)]
        struct Spy {
            /// `start TEXT` and `end TEXT` of every turn.
            log: Mutex<Vec<String>>,
            /// The history each turn got, as `role: text`.
            histories: Mutex<Vec<Vec<String>>>,
            /// The chat at the start of each turn.
            chats: Mutex<Vec<Vec<String>>>,
            /// Lets a `hold` turn end.
            release: Notify,
        }

        type Sink = Arc<dyn Fn(String) + Send + Sync>;

        /// The agent of the tests. The text of the message says what it does:
        /// `quick` answers at once, `fail` is an error, `panic` panics, `hold` ends when the
        /// test says so and ignores the cancel, `late` ends on the cancel but is not marked
        /// interrupted, `silent` ends on the cancel with nothing written, `broken` writes
        /// some text and ends on the cancel with an error, `run` writes some text and ends
        /// on the cancel. `twin` ends at once, but the line `cut TEXT` tells when the cancel
        /// came before: the turn of the real agent ends interrupted then. Any other text gets
        /// an answer at once.
        /// What the agent adds to the chat in a turn that runs one tool: its notes and
        /// nudges, the call with its result, a call without one, and the answer.
        fn turn_with_a_tool() -> Vec<Message> {
            let call = |id: &str| hermes_core::ToolCall {
                id: id.to_string(),
                function: hermes_core::FunctionCall {
                    name: "read_file".to_string(),
                    arguments: "{}".to_string(),
                },
            };
            vec![
                Message::system("note of the loop"),
                Message::assistant_with_tool_calls(None, vec![call("c1")]),
                Message::tool_result("c1", "file text"),
                Message::user("nudge of the loop"),
                Message::assistant_with_tool_calls(None, vec![call("c2")]),
                Message::assistant("the answer"),
            ]
        }

        async fn script(
            spy: Arc<Spy>,
            chat: Arc<Chat>,
            messages: Vec<Message>,
            ctx: GatewayRuntimeContext,
            sink: Option<Sink>,
        ) -> Result<String, GatewayError> {
            let text = messages
                .last()
                .and_then(|message| message.content.clone())
                .unwrap_or_default();
            spy.log.lock().unwrap().push(format!("start {text}"));
            spy.histories.lock().unwrap().push(
                messages
                    .iter()
                    .map(|message| {
                        let role = format!("{:?}", message.role).to_lowercase();
                        format!("{role}: {}", message.content.clone().unwrap_or_default())
                    })
                    .collect(),
            );
            spy.chats.lock().unwrap().push(chat.texts());
            let say = |chunk: String| {
                if let Some(sink) = &sink {
                    sink(chunk);
                }
            };
            let result = if text.contains("tool") {
                ctx.control.keep_messages(turn_with_a_tool());
                Ok(format!("answer to {text}"))
            } else if text.contains("replaced note") {
                // The runner turned the note of a photo into a picture: the history keeps that.
                let mut kept = Message::user("The picture is attached.");
                kept.images.push(hermes_core::ImageAttachment {
                    path: "/images/a.png".into(),
                    media_type: "image/png".into(),
                });
                ctx.control.keep_user_message(kept);
                Ok(format!("answer to {text}"))
            } else if text.contains("photo fail") {
                // The runner turned the note into a picture, then the model failed.
                let mut kept = Message::user("The picture is attached.");
                kept.images.push(hermes_core::ImageAttachment {
                    path: "/images/a.png".into(),
                    media_type: "image/png".into(),
                });
                ctx.control.keep_user_message(kept);
                Err(GatewayError::Platform("model down".into()))
            } else if text.contains("quick") {
                Ok(format!("answer to {text}"))
            } else if text.contains("declined") {
                ctx.control.mark_declined();
                Err(GatewayError::Platform("model declined the request".into()))
            } else if text.contains("fail") {
                Err(GatewayError::Platform("model down".into()))
            } else if text.contains("panic") {
                panic!("handler broke");
            } else if text.contains("hold") {
                spy.release.notified().await;
                Ok("held done".to_string())
            } else if text.contains("late") {
                ctx.control.cancel.cancelled().await;
                Ok("whole answer".to_string())
            } else if text.contains("silent") {
                ctx.control.cancel.cancelled().await;
                ctx.control.mark_interrupted();
                Ok(String::new())
            } else if text.contains("broken") {
                say(format!("partial {text}"));
                ctx.control.cancel.cancelled().await;
                ctx.control.mark_interrupted();
                Err(GatewayError::Platform("agent interrupted".into()))
            } else if text.contains("run") {
                say(format!("partial {text}"));
                ctx.control.cancel.cancelled().await;
                ctx.control.mark_interrupted();
                if sink.is_some() {
                    Ok(String::new())
                } else {
                    Ok(format!("so far {text}"))
                }
            } else if text.contains("twin") {
                for _ in 0..3 {
                    tokio::task::yield_now().await;
                }
                if ctx.control.cancel.is_cancelled() {
                    spy.log.lock().unwrap().push(format!("cut {text}"));
                }
                Ok(format!("answer to {text}"))
            } else {
                Ok(format!("answer to {text}"))
            };
            spy.log.lock().unwrap().push(format!("end {text}"));
            result
        }

        struct Fixture {
            gw: Arc<Gateway>,
            chat: Arc<Chat>,
            spy: Arc<Spy>,
            tx: mpsc::Sender<IncomingMessage>,
        }

        /// Run `ready` every 100 ms of (paused) time until it holds.
        async fn eventually(what: &str, mut ready: impl FnMut() -> bool) {
            for _ in 0..1000 {
                if ready() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("never happened: {what}");
        }

        /// `eventually` for the tests on real time: every millisecond, for 20 s.
        async fn quickly(what: &str, mut ready: impl FnMut() -> bool) {
            for _ in 0..20_000 {
                if ready() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            panic!("never happened: {what}");
        }

        impl Fixture {
            async fn new(streaming: bool, editable: bool) -> Self {
                Self::in_groups(streaming, editable, false).await
            }

            async fn in_groups(streaming: bool, editable: bool, restrict_groups: bool) -> Self {
                let platforms = HashMap::from([(
                    "test".to_string(),
                    hermes_config::PlatformConfig {
                        enabled: true,
                        allowed_users: vec!["user1".to_string(), "user2".to_string()],
                        ..Default::default()
                    },
                )]);
                let gw = Arc::new(Gateway::new(
                    Arc::new(SessionManager::new(SessionConfig::default())),
                    DmManager::from_platforms(&platforms),
                    GatewayConfig {
                        streaming_enabled: streaming,
                        restrict_groups,
                        ..GatewayConfig::default()
                    },
                ));
                let chat = Arc::new(Chat {
                    shown: Mutex::new(Vec::new()),
                    editable,
                    hold_text: Mutex::new(None),
                    held: Notify::new(),
                    proceed: Notify::new(),
                });
                let spy = Arc::new(Spy::default());
                if streaming {
                    let (spy, chat) = (spy.clone(), chat.clone());
                    gw.set_streaming_handler_with_context(Arc::new(
                        move |messages, ctx, on_chunk| {
                            Box::pin(script(
                                spy.clone(),
                                chat.clone(),
                                messages,
                                ctx,
                                Some(on_chunk),
                            ))
                        },
                    ))
                    .await;
                } else {
                    let (spy, chat) = (spy.clone(), chat.clone());
                    gw.set_message_handler_with_context(Arc::new(move |messages, ctx| {
                        Box::pin(script(spy.clone(), chat.clone(), messages, ctx, None))
                    }))
                    .await;
                }
                let (tx, rx) = mpsc::channel(16);
                let _pump = gw
                    .register_adapter_with_inbound("test", chat.clone(), rx)
                    .await;
                Fixture { gw, chat, spy, tx }
            }

            /// The key of the direct chat of `user1`.
            fn key(&self) -> String {
                self.gw.session_key_of(&dm_message("test", "user1", ""))
            }

            async fn say(&self, msg: IncomingMessage) {
                self.tx.send(msg).await.unwrap();
            }

            async fn user(&self, text: &str) {
                self.say(dm_message("test", "user1", text)).await;
            }

            fn log(&self) -> Vec<String> {
                self.spy.log.lock().unwrap().clone()
            }

            fn history(&self, turn: usize) -> Vec<String> {
                self.spy.histories.lock().unwrap()[turn].clone()
            }

            /// The chat without the lines that tell it about the interrupt.
            fn chat_without_acks(&self) -> Vec<String> {
                self.chat
                    .texts()
                    .into_iter()
                    .filter(|text| text != INTERRUPT_ACK)
                    .collect()
            }

            fn acks(&self) -> usize {
                self.chat
                    .texts()
                    .iter()
                    .filter(|text| *text == INTERRUPT_ACK)
                    .count()
            }

            async fn wait_log(&self, entry: &str) {
                eventually(entry, || self.log().iter().any(|line| line == entry)).await;
            }

            /// The log has `entries` lines and no turn runs: the chat and the history are written.
            async fn finished(&self, entries: usize) {
                eventually("the log fills", || self.log().len() >= entries).await;
                eventually("the turns end", || self.gw.turns.running_count() == 0).await;
            }

            async fn wait_chat(&self, text: &str) {
                eventually(text, || self.chat.texts().iter().any(|t| t == text)).await;
            }

            fn cancelled(&self, key: &str) -> bool {
                self.gw
                    .turns
                    .control_of(key)
                    .expect("a turn runs")
                    .cancel
                    .is_cancelled()
            }

            /// `first` runs and writes some text, then `second quick` comes in.
            async fn interrupt_with_quick(streaming: bool, editable: bool, first: &str) -> Self {
                let fx = Self::new(streaming, editable).await;
                fx.user(first).await;
                fx.wait_log(&format!("start {first}")).await;
                // Time for the first edit of the turn.
                tokio::time::sleep(Duration::from_secs(2)).await;
                fx.user("second quick").await;
                fx.finished(4).await;
                fx
            }
        }

        /// A kept user message with `count` pictures, as the runner of a turn hands it over.
        fn kept_with(count: usize) -> Message {
            let mut kept = Message::user("The picture is attached.");
            for n in 0..count {
                kept.images.push(hermes_core::ImageAttachment {
                    path: format!("/images/{n}.png"),
                    media_type: "image/png".into(),
                });
            }
            kept
        }

        /// A session with the user message `text`, and the control of a turn anchored on it.
        async fn anchored_turn(fx: &Fixture, text: &str) -> (String, TurnControl) {
            let key = fx
                .gw
                .session_manager
                .compose_session_key("test", "chat-user1", "user1");
            fx.gw
                .session_manager
                .get_or_create_session("test", "chat-user1", "user1")
                .await;
            fx.gw
                .session_manager
                .add_message(&key, Message::user(text))
                .await;
            let control = TurnControl::default();
            control.set_anchor(Some(UserAnchor {
                conversation_id: fx.gw.session_manager.conversation_id(&key).await.unwrap(),
                position: 0,
                content: Some(text.to_string()),
            }));
            (key, control)
        }

        #[tokio::test(start_paused = true)]
        async fn a_message_that_came_in_during_the_turn_keeps_its_text() {
            let fx = Fixture::new(false, true).await;
            let (key, control) = anchored_turn(&fx, "photo note").await;
            fx.gw
                .session_manager
                .add_message(&key, Message::user("typed meanwhile"))
                .await;
            control.keep_user_message(kept_with(1));
            fx.gw.keep_user_message(&key, &control).await;
            let history = fx.gw.session_manager.get_messages(&key).await;
            assert_eq!(history[0].images.len(), 1, "{history:?}");
            assert_eq!(history[1].content.as_deref(), Some("typed meanwhile"));
            assert!(history[1].images.is_empty());
        }

        #[tokio::test(start_paused = true)]
        async fn a_joined_turn_keeps_both_pictures() {
            let fx = Fixture::new(false, true).await;
            let (key, control) = anchored_turn(&fx, "two notes joined").await;
            control.keep_user_message(kept_with(2));
            fx.gw.keep_user_message(&key, &control).await;
            let history = fx.gw.session_manager.get_messages(&key).await;
            assert_eq!(history[0].images.len(), 2, "{history:?}");
        }

        #[tokio::test(start_paused = true)]
        async fn a_new_session_during_the_turn_is_left_alone() {
            let fx = Fixture::new(false, true).await;
            let (key, control) = anchored_turn(&fx, "photo note").await;
            fx.gw.session_manager.reset_session(&key).await;
            fx.gw
                .session_manager
                .add_message(&key, Message::user("photo note"))
                .await;
            control.keep_user_message(kept_with(1));
            fx.gw.keep_user_message(&key, &control).await;
            let history = fx.gw.session_manager.get_messages(&key).await;
            assert!(history.iter().all(|m| m.images.is_empty()), "{history:?}");
        }

        #[tokio::test(start_paused = true)]
        async fn a_failed_turn_keeps_the_picture_of_its_message() {
            for streaming in [false, true] {
                let fx = Fixture::new(streaming, true).await;
                fx.user("a photo fail").await;
                fx.finished(1).await;
                let history = fx.gw.session_manager.get_messages(&fx.key()).await;
                assert_eq!(
                    history[0].images.len(),
                    1,
                    "streaming {streaming}: {history:?}"
                );
            }
        }

        #[tokio::test(start_paused = true)]
        async fn the_next_turn_sees_the_user_message_as_the_runner_changed_it() {
            let fx = Fixture::new(false, true).await;
            fx.user("a replaced note").await;
            fx.finished(2).await;
            fx.user("then quick").await;
            fx.finished(4).await;
            assert_eq!(
                fx.history(1),
                vec![
                    "user: The picture is attached.",
                    "assistant: answer to a replaced note",
                    "user: then quick",
                ]
            );
            let key = fx
                .gw
                .session_manager
                .compose_session_key("test", "chat-user1", "user1");
            let kept = fx.gw.session_manager.get_messages(&key).await;
            assert_eq!(kept[0].images.len(), 1, "{kept:?}");
        }

        #[tokio::test(start_paused = true)]
        async fn the_next_turn_sees_the_tool_call_and_its_result() {
            for streaming in [false, true] {
                let fx = Fixture::new(streaming, true).await;
                fx.user("use tool").await;
                fx.finished(2).await;
                fx.user("then quick").await;
                fx.finished(4).await;

                assert_eq!(
                    fx.history(1),
                    vec![
                        "user: use tool",
                        "assistant: ",
                        "tool: file text",
                        "assistant: answer to use tool",
                        "user: then quick",
                    ],
                    "streaming: {streaming}"
                );
            }
        }

        #[tokio::test(start_paused = true)]
        async fn undo_and_retry_take_the_whole_turn() {
            let fx = Fixture::new(false, true).await;
            fx.user("use tool").await;
            fx.finished(2).await;

            fx.user("/retry").await;
            fx.finished(4).await;
            assert_eq!(fx.history(1), vec!["user: use tool"]);

            fx.user("/undo").await;
            eventually("the history is empty", || {
                fx.chat
                    .texts()
                    .iter()
                    .any(|text| text.contains("Removed 4 message(s)"))
            })
            .await;
            assert!(fx
                .gw
                .session_manager
                .get_messages(&fx.key())
                .await
                .is_empty());
        }

        #[tokio::test(start_paused = true)]
        async fn text_interrupts_the_turn_and_the_next_turn_sees_what_was_written() {
            let fx = Fixture::new(true, true).await;
            fx.user("run a").await;
            fx.wait_log("start run a").await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert_eq!(fx.chat.texts(), vec!["partial run a"]);

            fx.user("second quick").await;
            fx.finished(4).await;

            assert_eq!(
                fx.log(),
                vec![
                    "start run a",
                    "end run a",
                    "start second quick",
                    "end second quick"
                ]
            );
            // The interrupted answer is in the history with the mark, the user message too.
            assert_eq!(
                fx.history(1),
                vec![
                    "user: run a".to_string(),
                    format!("assistant: partial run a\n\n{MARK}"),
                    "user: second quick".to_string(),
                ]
            );
            // The chat was written before the next turn began, in the message of the turn.
            assert_eq!(
                fx.spy.chats.lock().unwrap()[1][0],
                "partial run a\n\n⚡ Interrupted"
            );
            assert_eq!(
                fx.chat_without_acks(),
                vec!["partial run a\n\n⚡ Interrupted", "answer to second quick"]
            );
            assert_eq!(fx.acks(), 1);
            let history = fx.gw.session_manager.get_messages(&fx.key()).await;
            assert_eq!(history.len(), 4);
            assert_eq!(
                history[3].content.as_deref(),
                Some("answer to second quick")
            );
        }

        #[tokio::test(start_paused = true)]
        async fn text_interrupts_a_turn_without_streaming() {
            let fx = Fixture::interrupt_with_quick(false, false, "run a").await;
            assert_eq!(
                fx.history(1),
                vec![
                    "user: run a".to_string(),
                    format!("assistant: so far run a\n\n{MARK}"),
                    "user: second quick".to_string(),
                ]
            );
            assert!(fx.spy.chats.lock().unwrap()[1]
                .contains(&"so far run a\n\n⚡ Interrupted".to_string()));
            assert_eq!(
                fx.chat_without_acks(),
                vec!["so far run a\n\n⚡ Interrupted", "answer to second quick"]
            );
        }

        #[tokio::test(start_paused = true)]
        async fn interrupted_turn_with_nothing_written_leaves_only_the_mark_in_the_history() {
            for streaming in [true, false] {
                let fx = Fixture::interrupt_with_quick(streaming, true, "silent a").await;
                assert_eq!(
                    fx.history(1),
                    vec![
                        "user: silent a".to_string(),
                        format!("assistant: {MARK}"),
                        "user: second quick".to_string(),
                    ],
                    "streaming {streaming}"
                );
                // Nothing of the turn is in the chat.
                assert_eq!(
                    fx.chat_without_acks(),
                    vec!["answer to second quick"],
                    "streaming {streaming}"
                );
            }
        }

        #[tokio::test(start_paused = true)]
        async fn interrupted_turn_that_ends_with_an_error_shows_no_error() {
            let fx = Fixture::interrupt_with_quick(true, true, "broken a").await;
            assert_eq!(
                fx.history(1)[1],
                format!("assistant: partial broken a\n\n{MARK}")
            );
            assert_eq!(
                fx.chat_without_acks(),
                vec![
                    "partial broken a\n\n⚡ Interrupted",
                    "answer to second quick"
                ]
            );

            let fx = Fixture::interrupt_with_quick(false, false, "broken a").await;
            assert_eq!(fx.history(1)[1], format!("assistant: {MARK}"));
            assert_eq!(fx.chat_without_acks(), vec!["answer to second quick"]);
        }

        #[tokio::test(start_paused = true)]
        async fn turn_that_was_not_marked_interrupted_keeps_its_whole_answer() {
            let fx = Fixture::interrupt_with_quick(true, true, "late a").await;
            assert_eq!(fx.history(1)[1], "assistant: whole answer");
            assert_eq!(
                fx.chat_without_acks(),
                vec!["whole answer", "answer to second quick"]
            );
        }

        #[tokio::test(start_paused = true)]
        async fn texts_that_wait_behind_an_interrupted_turn_become_one_turn() {
            let fx = Fixture::new(true, true).await;
            fx.user("run a").await;
            fx.wait_log("start run a").await;
            let begin = tokio::time::Instant::now();
            fx.user("b quick").await;
            fx.user("c quick").await;
            fx.finished(4).await;
            // The first turn never ran to its end: the messages did not wait for it.
            assert!(begin.elapsed() < Duration::from_secs(5));
            assert_eq!(
                fx.log(),
                vec![
                    "start run a".to_string(),
                    "end run a".to_string(),
                    "start b quick\n\nc quick".to_string(),
                    "end b quick\n\nc quick".to_string(),
                ]
            );
        }

        #[tokio::test(start_paused = true)]
        async fn stop_drops_the_waiting_messages_and_starts_no_turn() {
            let fx = Fixture::new(true, true).await;
            fx.user("hold a").await;
            fx.wait_log("start hold a").await;
            fx.user("x quick").await;
            fx.wait_chat(INTERRUPT_ACK).await;
            fx.user("/stop").await;
            fx.wait_chat(STOPPED_REPLY).await;
            assert!(fx.cancelled(&fx.key()));

            fx.spy.release.notify_one();
            fx.finished(2).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!(fx.log(), vec!["start hold a", "end hold a"]);
            assert_eq!(fx.gw.turns.running_count(), 0);
        }

        /// The message that the chat gets in when a background child ends. `quick` makes the
        /// test agent answer at once.
        fn finished_text(id: &str) -> String {
            format!("[Background sub-agent finished]\nid: {id}\ntask: look\nresult:\nquick report")
        }

        #[tokio::test(start_paused = true)]
        async fn finished_background_child_enters_the_chat_as_a_new_turn() {
            let fx = Fixture::new(true, true).await;
            fx.user("first quick").await;
            fx.finished(2).await;

            let text = finished_text("subagent-1");
            assert!(fx.gw.deliver_internal(dm_message("test", "user1", &text)));

            fx.finished(4).await;
            let history = fx.history(1);
            assert_eq!(history.len(), 3, "{history:?}");
            assert_eq!(history[2], format!("user: {text}"));
            assert!(history[2].contains("id: subagent-1"));
            assert_eq!(
                fx.chat_without_acks(),
                vec![
                    "answer to first quick".to_string(),
                    format!("answer to {text}")
                ]
            );
            assert_eq!(fx.acks(), 0, "the chat is told nothing about an interrupt");
        }

        /// The child ends while the turn runs: its result waits, the turn is not interrupted.
        #[tokio::test(start_paused = true)]
        async fn finished_background_child_waits_for_the_running_turn() {
            let fx = Fixture::new(true, true).await;
            fx.user("hold a").await;
            fx.wait_log("start hold a").await;

            assert!(fx.gw.deliver_internal(dm_message(
                "test",
                "user1",
                &finished_text("subagent-1")
            )));
            tokio::time::sleep(Duration::from_secs(5)).await;

            assert!(
                !fx.cancelled(&fx.key()),
                "the result does not interrupt the turn"
            );
            assert_eq!(fx.acks(), 0);
            assert_eq!(fx.log(), vec!["start hold a"]);

            fx.spy.release.notify_one();
            fx.finished(4).await;
            assert_eq!(
                fx.history(1),
                vec![
                    "user: hold a".to_string(),
                    "assistant: held done".to_string(),
                    format!("user: {}", finished_text("subagent-1")),
                ]
            );
        }

        /// The message is ours: the check of the sender (a stranger gets no turn from his own
        /// text) does not apply.
        #[tokio::test(start_paused = true)]
        async fn finished_background_child_passes_no_access_check() {
            let fx = Fixture::new(true, true).await;
            fx.say(dm_message("test", "stranger", "hello quick")).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert!(
                fx.log().is_empty(),
                "a stranger starts no turn: {:?}",
                fx.log()
            );

            let text = finished_text("subagent-9");
            assert!(fx
                .gw
                .deliver_internal(dm_message("test", "stranger", &text)));

            fx.finished(2).await;
            assert_eq!(fx.log()[0], format!("start {text}"));
        }

        /// `/stop` stops the children of the session, with a turn running and without one.
        #[tokio::test(start_paused = true)]
        async fn stop_cancels_the_background_children_of_the_session() {
            let fx = Fixture::new(true, true).await;
            let stopped = Arc::new(Mutex::new(Vec::<String>::new()));
            let log = stopped.clone();
            fx.gw.set_session_stop_hook(Arc::new(move |key| {
                log.lock().unwrap().push(key.to_string());
                1
            }));

            fx.user("hold a").await;
            fx.wait_log("start hold a").await;
            fx.user("/stop").await;
            fx.wait_chat(STOPPED_REPLY).await;
            assert_eq!(*stopped.lock().unwrap(), vec![fx.key()]);

            fx.spy.release.notify_one();
            fx.finished(2).await;

            // No turn runs now, a child still does: `/stop` is no empty command.
            fx.user("/stop").await;
            eventually("the second stop is answered", || {
                fx.chat
                    .texts()
                    .iter()
                    .filter(|text| *text == STOPPED_REPLY)
                    .count()
                    == 2
            })
            .await;
            assert_eq!(*stopped.lock().unwrap(), vec![fx.key(), fx.key()]);
        }

        /// The end of a background task comes to the chat by itself, as the reply to
        /// `/background` promises: the answer, or the reason of the failure.
        #[tokio::test(start_paused = true)]
        async fn the_end_of_a_background_task_comes_to_the_chat() {
            let fx = Fixture::new(false, true).await;
            fx.user("/background quick a").await;
            fx.wait_chat("✅ Background task complete\nPrompt: \"quick a\"\n\nanswer to quick a")
                .await;
            fx.user("/background fail b").await;
            eventually("the chat hears of the failure", || {
                fx.chat.texts().iter().any(|text| {
                    text.starts_with("❌ Background task \"fail b\" failed")
                        && text.contains("model down")
                })
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn stop_ends_the_background_tasks_of_its_own_chat_only() {
            let fx = Fixture::new(false, true).await;
            fx.user("/background run a").await;
            fx.wait_log("start run a").await;

            fx.say(dm_message("test", "user2", "/stop")).await;
            fx.wait_chat(NOTHING_TO_STOP_REPLY).await;
            assert_eq!(fx.log(), vec!["start run a"]);

            fx.user("/stop").await;
            fx.wait_chat(STOPPED_REPLY).await;
            fx.wait_log("end run a").await;
            // A stopped task has no result to tell.
            tokio::time::sleep(Duration::from_secs(5)).await;
            let texts = fx.chat.texts();
            assert!(
                !texts.iter().any(|text| text.contains("so far run a")),
                "{texts:?}"
            );
        }

        #[tokio::test(start_paused = true)]
        async fn a_new_session_forgets_yolo_and_the_model_of_the_old_one() {
            let fx = Fixture::new(true, true).await;
            let state = || async {
                let states = fx.gw.runtime_state.read().await;
                states.get(&fx.key()).cloned().unwrap_or_default()
            };
            fx.user("/yolo").await;
            fx.user("/model some-model").await;
            fx.wait_chat("🔀 Model switched to: some-model").await;
            assert!(state().await.yolo);

            fx.user("/new").await;
            fx.wait_chat("🆕 New conversation started.").await;
            let state = state().await;
            assert!(!state.yolo);
            assert_eq!(state.model, None);
        }

        #[tokio::test(start_paused = true)]
        async fn reset_ends_the_turn_and_the_next_turn_starts_with_an_empty_history() {
            let fx = Fixture::new(true, true).await;
            fx.user("run a").await;
            fx.wait_log("start run a").await;
            fx.user("/new").await;
            fx.wait_log("end run a").await;
            eventually("the turn ends", || fx.gw.turns.running_count() == 0).await;
            fx.user("after quick").await;
            fx.finished(4).await;
            assert_eq!(fx.history(1), vec!["user: after quick"]);
        }

        #[tokio::test(start_paused = true)]
        async fn steer_goes_to_the_turn_and_a_leftover_becomes_the_next_message() {
            let fx = Fixture::new(true, true).await;
            fx.user("hold a").await;
            fx.wait_log("start hold a").await;
            fx.user("/steer use rg").await;
            fx.wait_chat(STEER_ACK).await;
            assert!(!fx.cancelled(&fx.key()));

            // The agent never took the text: it is the next message.
            fx.spy.release.notify_one();
            fx.finished(4).await;
            assert_eq!(
                fx.log(),
                vec!["start hold a", "end hold a", "start use rg", "end use rg"]
            );
            assert_eq!(
                fx.history(1),
                vec!["user: hold a", "assistant: held done", "user: use rg"]
            );
        }

        #[tokio::test(start_paused = true)]
        async fn steer_without_text_tells_the_usage_and_leaves_the_turn_alone() {
            let fx = Fixture::new(true, true).await;
            fx.user("hold a").await;
            fx.wait_log("start hold a").await;
            fx.user("/steer").await;
            fx.wait_chat(STEER_USAGE).await;
            assert!(!fx.cancelled(&fx.key()));
            fx.spy.release.notify_one();
            fx.finished(2).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!(fx.log(), vec!["start hold a", "end hold a"]);
        }

        #[tokio::test(start_paused = true)]
        async fn steer_with_no_turn_running_is_an_ordinary_message() {
            let fx = Fixture::new(true, true).await;
            fx.user("/steer use rg").await;
            fx.finished(2).await;
            assert_eq!(fx.log(), vec!["start use rg", "end use rg"]);
            assert_eq!(fx.history(0), vec!["user: use rg"]);
        }

        #[tokio::test(start_paused = true)]
        async fn status_runs_beside_the_turn_and_leaves_it_alone() {
            let fx = Fixture::new(false, false).await;
            fx.user("hold a").await;
            fx.wait_log("start hold a").await;
            fx.user("/status").await;
            eventually("the status reply", || !fx.chat.texts().is_empty()).await;
            assert_eq!(fx.chat.texts().len(), 1);
            assert!(!fx.chat.texts()[0].contains('⏳'), "{:?}", fx.chat.texts());
            assert!(!fx.cancelled(&fx.key()));

            fx.spy.release.notify_one();
            fx.finished(2).await;
            assert_eq!(fx.log(), vec!["start hold a", "end hold a"]);
        }

        #[tokio::test(start_paused = true)]
        async fn other_command_waits_for_the_turn_and_tells_so() {
            let fx = Fixture::new(false, false).await;
            fx.user("hold a").await;
            fx.wait_log("start hold a").await;
            fx.user("/model x").await;
            fx.wait_chat("⏳ Agent is running — wait for the turn to finish, then /model.")
                .await;
            assert!(!fx.cancelled(&fx.key()));
            fx.spy.release.notify_one();
            fx.finished(2).await;
            assert_eq!(fx.log(), vec!["start hold a", "end hold a"]);
        }

        #[tokio::test(start_paused = true)]
        async fn path_that_looks_like_a_command_interrupts_the_turn_as_a_text() {
            let fx = Fixture::new(true, true).await;
            fx.user("run a").await;
            fx.wait_log("start run a").await;
            fx.user("/home/x look").await;
            // The path is no command of the bot: the next turn gets it as a text.
            fx.finished(4).await;
            assert_eq!(
                fx.log(),
                vec![
                    "start run a",
                    "end run a",
                    "start /home/x look",
                    "end /home/x look"
                ]
            );
            assert_eq!(
                fx.history(1).last().map(String::as_str),
                Some("user: /home/x look")
            );
            assert!(fx
                .chat
                .texts()
                .contains(&"partial run a\n\n⚡ Interrupted".to_string()));
            assert!(!fx
                .chat
                .texts()
                .iter()
                .any(|text| text.starts_with("Unknown command")));
        }

        #[tokio::test(start_paused = true)]
        async fn typing_error_in_a_command_leaves_the_turn_alone_and_is_answered() {
            let fx = Fixture::new(false, false).await;
            fx.user("hold a").await;
            fx.wait_log("start hold a").await;
            fx.user("/stpo").await;
            eventually("the unknown command is answered", || {
                fx.chat
                    .texts()
                    .iter()
                    .any(|text| text.starts_with("Unknown command: /stpo"))
            })
            .await;
            assert!(!fx.cancelled(&fx.key()));
            assert_eq!(fx.acks(), 0);

            fx.spy.release.notify_one();
            fx.finished(2).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!(fx.log(), vec!["start hold a", "end hold a"]);
        }

        #[tokio::test(start_paused = true)]
        async fn stop_with_the_name_of_the_bot_stops_the_turn() {
            let fx = Fixture::new(true, true).await;
            fx.user("hold a").await;
            fx.wait_log("start hold a").await;
            fx.user("/Stop@my_bot").await;
            fx.wait_chat(STOPPED_REPLY).await;
            assert!(fx.cancelled(&fx.key()));

            fx.spy.release.notify_one();
            fx.finished(2).await;
            assert_eq!(fx.log(), vec!["start hold a", "end hold a"]);
        }

        #[tokio::test(start_paused = true)]
        async fn idle_path_reaches_the_agent_and_command_with_a_bot_name_runs() {
            let fx = Fixture::new(true, true).await;
            fx.user("/home/x look").await;
            fx.finished(2).await;
            assert_eq!(fx.log(), vec!["start /home/x look", "end /home/x look"]);
            assert_eq!(fx.history(0), vec!["user: /home/x look"]);
            assert!(!fx
                .chat
                .texts()
                .iter()
                .any(|text| text.starts_with("Unknown command")));

            fx.user("/status@my_bot").await;
            eventually("the status reply", || {
                fx.chat
                    .texts()
                    .iter()
                    .any(|text| text.contains("Gateway status"))
            })
            .await;
            assert_eq!(fx.log().len(), 2, "the status does not reach the agent");
        }

        #[tokio::test(start_paused = true)]
        async fn chat_hears_about_the_interrupt_once_in_thirty_seconds() {
            let fx = Fixture::new(false, false).await;
            fx.user("hold a").await;
            fx.wait_log("start hold a").await;
            fx.user("x quick").await;
            eventually("the first ack", || fx.acks() == 1).await;
            fx.user("y quick").await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!(fx.acks(), 1);

            tokio::time::sleep(Duration::from_secs(31)).await;
            fx.user("z quick").await;
            eventually("the second ack", || fx.acks() == 2).await;
            fx.spy.release.notify_one();
            fx.finished(4).await;
        }

        #[tokio::test(start_paused = true)]
        async fn stranger_in_a_restricted_group_cannot_interrupt_or_stop() {
            let fx = Fixture::in_groups(true, true, true).await;
            let key = fx.gw.session_key_of(&group_message("test", "user1", ""));
            fx.say(group_message("test", "user1", "hold g")).await;
            fx.wait_log("start hold g").await;

            fx.say(group_message("test", "stranger", "oops quick"))
                .await;
            fx.say(group_message("test", "stranger", "/stop")).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert!(!fx.cancelled(&key));
            assert_eq!(fx.acks(), 0);
            assert!(fx.chat.texts().is_empty(), "{:?}", fx.chat.texts());

            // An allowed user of the group does stop it.
            fx.say(group_message("test", "user2", "/stop")).await;
            fx.wait_chat(STOPPED_REPLY).await;
            assert!(fx.cancelled(&key));
            fx.spy.release.notify_one();
            fx.finished(2).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!(fx.log(), vec!["start hold g", "end hold g"]);
        }

        #[tokio::test(start_paused = true)]
        async fn turn_is_gone_after_an_error_and_after_a_panic() {
            for (first, streaming) in [
                ("fail a", true),
                ("fail a", false),
                ("panic a", true),
                ("panic a", false),
            ] {
                let fx = Fixture::new(streaming, true).await;
                fx.user(first).await;
                fx.wait_log(&format!("start {first}")).await;
                eventually("the turn ends", || fx.gw.turns.running_count() == 0).await;
                assert!(fx.gw.turns.control_of(&fx.key()).is_none());

                fx.user("next quick").await;
                fx.wait_log("end next quick").await;
                eventually("the next turn ends", || fx.gw.turns.running_count() == 0).await;
                assert!(
                    fx.chat
                        .texts()
                        .contains(&"answer to next quick".to_string()),
                    "{first} streaming {streaming}: {:?}",
                    fx.chat.texts()
                );
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_declined_text_leaves_the_history_and_a_failed_one_stays() {
            for streaming in [true, false] {
                for (first, next_history) in [
                    ("declined a", vec!["user: next quick"]),
                    ("fail a", vec!["user: fail a", "user: next quick"]),
                ] {
                    let fx = Fixture::new(streaming, true).await;
                    fx.user(first).await;
                    fx.wait_log(&format!("end {first}")).await;
                    eventually("the turn ends", || fx.gw.turns.running_count() == 0).await;
                    fx.user("next quick").await;
                    fx.wait_log("end next quick").await;
                    assert_eq!(fx.history(1), next_history, "streaming {streaming}");
                }
            }
        }

        #[tokio::test(start_paused = true)]
        async fn stopping_the_bot_ends_the_turn_with_its_own_notice_and_starts_no_more() {
            let fx = Fixture::new(true, false).await;
            fx.user("run a").await;
            fx.wait_log("start run a").await;
            tokio::time::sleep(Duration::from_secs(2)).await;

            assert!(fx.gw.stop_turns(Duration::from_secs(5)).await);
            assert_eq!(
                fx.chat.texts(),
                vec!["partial run a\n\n⚡ Interrupted: the bot was stopped."]
            );
            let history = fx.gw.session_manager.get_messages(&fx.key()).await;
            assert_eq!(
                history.last().and_then(|m| m.content.clone()),
                Some(format!("partial run a\n\n{MARK}"))
            );

            fx.user("later quick").await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!(fx.log(), vec!["start run a", "end run a"]);
            assert_eq!(fx.gw.turns.running_count(), 0);
        }

        /// The test runs for at most 30 s: a hang is a failure, not a stuck run.
        async fn within_30_s(test: impl std::future::Future<Output = ()>) {
            tokio::time::timeout(Duration::from_secs(30), test)
                .await
                .expect("the test did not end in 30 s");
        }

        #[tokio::test(start_paused = true)]
        async fn stop_right_behind_a_text_never_runs_it() {
            within_30_s(async {
                let fx = Fixture::new(false, false).await;
                // Nothing between the two: the worker has not seen the text yet.
                fx.user("run a").await;
                fx.user("/stop").await;
                fx.wait_chat(STOPPED_REPLY).await;
                tokio::time::sleep(Duration::from_secs(5)).await;
                assert!(fx.log().is_empty(), "{:?}", fx.log());
                assert_eq!(fx.chat.texts(), vec![STOPPED_REPLY]);
                assert_eq!(fx.gw.turns.running_count(), 0);
            })
            .await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn stop_right_behind_a_text_on_four_threads_leaves_no_turn_that_runs_on() {
            within_30_s(async {
                for round in 0..50 {
                    let fx = Fixture::new(false, false).await;
                    fx.user("run a").await;
                    fx.user("/stop").await;
                    quickly("the stop is answered", || {
                        fx.chat.texts().iter().any(|text| text == STOPPED_REPLY)
                    })
                    .await;
                    quickly("no turn is left", || fx.gw.turns.running_count() == 0).await;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    // The worker took the text first and its turn was cancelled at once, or it
                    // never took it.
                    let log = fx.log();
                    assert!(
                        log.is_empty() || log == ["start run a", "end run a"],
                        "round {round}: {log:?}"
                    );
                    let chat = fx.chat.texts();
                    assert_eq!(
                        chat.iter().filter(|text| *text == STOPPED_REPLY).count(),
                        1,
                        "round {round}: {chat:?}"
                    );
                    assert!(
                        !chat
                            .iter()
                            .any(|text| text == NOTHING_TO_STOP_REPLY
                                || text.starts_with("answer to")),
                        "round {round}: {chat:?}"
                    );
                }
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn reset_right_behind_a_text_never_runs_it_and_resets_the_session() {
            within_30_s(async {
                let fx = Fixture::new(false, false).await;
                fx.user("first quick").await;
                fx.finished(2).await;
                assert_eq!(fx.gw.session_manager.get_messages(&fx.key()).await.len(), 2);

                fx.user("run a").await;
                fx.user("/new").await;
                fx.wait_chat("🆕 New conversation started.").await;
                tokio::time::sleep(Duration::from_secs(5)).await;
                assert_eq!(fx.log(), vec!["start first quick", "end first quick"]);
                assert!(fx
                    .gw
                    .session_manager
                    .get_messages(&fx.key())
                    .await
                    .is_empty());
                assert_eq!(fx.gw.turns.running_count(), 0);
            })
            .await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn two_texts_back_to_back_are_never_lost_on_four_threads() {
            within_30_s(async {
                for round in 0..50 {
                    let fx = Fixture::new(false, false).await;
                    fx.user("twin a").await;
                    fx.user("twin b").await;
                    quickly("b is answered", || {
                        fx.log()
                            .iter()
                            .any(|line| line.starts_with("end ") && line.contains("twin b"))
                    })
                    .await;
                    quickly("no turn is left", || fx.gw.turns.running_count() == 0).await;
                    let log = fx.log();
                    // The turn that holds b is never cut; a alone may be (b interrupts it).
                    assert!(
                        !log.iter()
                            .any(|line| line.starts_with("cut ") && line.contains("twin b")),
                        "round {round}: {log:?}"
                    );
                    let uncut: Vec<&str> = log
                        .iter()
                        .map(String::as_str)
                        .filter(|line| !line.starts_with("cut "))
                        .collect();
                    assert!(
                        uncut == ["start twin a\n\ntwin b", "end twin a\n\ntwin b"]
                            || uncut
                                == ["start twin a", "end twin a", "start twin b", "end twin b"],
                        "round {round}: {log:?}"
                    );
                    let history = fx.gw.session_manager.get_messages(&fx.key()).await;
                    let last = history.last().and_then(|m| m.content.clone()).unwrap();
                    assert!(
                        last.starts_with("answer to") && last.contains("twin b"),
                        "round {round}: {last:?}"
                    );
                }
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn a_text_while_the_bot_stops_gets_no_ack() {
            let fx = Fixture::new(true, true).await;
            fx.user("hold a").await;
            fx.wait_log("start hold a").await;
            // The bot stops, the turn goes on (it ignores the cancel).
            fx.gw.turns.shutdown();
            fx.user("x quick").await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!(fx.acks(), 0, "{:?}", fx.chat.texts());

            fx.spy.release.notify_one();
            fx.finished(2).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!(fx.log(), vec!["start hold a", "end hold a"]);
        }

        #[tokio::test(start_paused = true)]
        async fn a_text_while_the_answer_is_delivered_gets_no_ack_and_runs_next() {
            let fx = Fixture::new(false, false).await;
            *fx.chat.hold_text.lock().unwrap() = Some("answer to first quick".to_string());
            fx.user("first quick").await;
            // The agent has ended; its answer waits to be shown.
            fx.chat.held.notified().await;
            assert!(fx.gw.turns.control_of(&fx.key()).is_none());

            fx.user("second quick").await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!(fx.acks(), 0, "{:?}", fx.chat.texts());
            assert_eq!(fx.log(), vec!["start first quick", "end first quick"]);

            *fx.chat.hold_text.lock().unwrap() = None;
            fx.chat.proceed.notify_one();
            fx.finished(4).await;
            assert_eq!(
                fx.chat.texts(),
                vec!["answer to first quick", "answer to second quick"]
            );
            assert_eq!(
                fx.history(1),
                vec![
                    "user: first quick".to_string(),
                    "assistant: answer to first quick".to_string(),
                    "user: second quick".to_string(),
                ]
            );
        }

        /// The program around the gateway that runs `/probe_chat`; `/probe_chat again` asks for
        /// one more turn with the text `quick next`. It keeps how each turn ended.
        /// `/probe_swap` replaces the history and sends a file; it waits for a running turn.
        #[derive(Default)]
        struct Probe {
            ended: Mutex<Vec<TurnEnd>>,
            /// The sessions whose turn state the gateway told to drop.
            dropped: Mutex<Vec<String>>,
            calls: Mutex<Vec<(String, String, String)>>,
            /// The length of the history that each call got.
            seen: Mutex<Vec<usize>>,
        }

        #[async_trait]
        impl ChatCommands for Probe {
            fn commands(&self) -> Vec<crate::commands::ExtensionCommandInfo> {
                vec![
                    crate::commands::ExtensionCommandInfo {
                        usage: "/probe_chat [again]".into(),
                        description: "probe of the chat commands".into(),
                    },
                    crate::commands::ExtensionCommandInfo {
                        usage: "/probe_swap".into(),
                        description: "probe that changes the history".into(),
                    },
                    crate::commands::ExtensionCommandInfo {
                        usage: "/cd [path]".into(),
                        description: "probe of the folder command".into(),
                    },
                    crate::commands::ExtensionCommandInfo {
                        usage: "/export [path]".into(),
                        description: "probe of the export command".into(),
                    },
                ]
            }

            fn waiting_commands(&self) -> Vec<&'static str> {
                vec!["/probe_swap"]
            }

            async fn run(&self, call: &ChatCall, command: &str, args: &str) -> ChatReply {
                self.calls.lock().unwrap().push((
                    call.context.session_key.clone(),
                    command.into(),
                    args.into(),
                ));
                self.seen.lock().unwrap().push(call.messages.len());
                if command == "/probe_swap" {
                    return ChatReply {
                        text: format!("had {} messages", call.messages.len()),
                        messages: Some(vec![Message::user("swapped"), Message::assistant("in")]),
                        file: Some(crate::commands::ChatFile {
                            path: "/probe/export.md".into(),
                            caption: None,
                        }),
                        ..ChatReply::default()
                    };
                }
                ChatReply {
                    text: format!("ran {command} {args}"),
                    next_turn: (args == "again").then(|| "quick next".to_string()),
                    ..ChatReply::default()
                }
            }

            async fn after_turn(&self, _call: &ChatCall, end: TurnEnd) -> ChatReply {
                self.ended.lock().unwrap().push(end);
                ChatReply::default()
            }

            fn drop_turn_state(&self, session_key: &str) {
                self.dropped.lock().unwrap().push(session_key.to_string());
            }
        }

        async fn fixture_with_probe() -> (Fixture, Arc<Probe>) {
            let fx = Fixture::new(true, true).await;
            let probe = Arc::new(Probe::default());
            fx.gw.set_chat_commands(probe.clone());
            (fx, probe)
        }

        #[tokio::test]
        async fn with_admins_set_only_an_admin_names_a_path_on_the_computer_of_the_bot() {
            let block = pair_block(&["5", "9"], &["9"]);
            let platforms = std::collections::HashMap::from([("test".to_string(), block)]);
            let (gw, sent, _turns) = gateway_over(DmManager::from_platforms(&platforms)).await;
            let probe = Arc::new(Probe::default());
            gw.set_chat_commands(probe.clone());
            let message = |user: &str, text: &str| IncomingMessage {
                platform: "test".into(),
                chat_id: format!("chat-{user}"),
                user_id: user.into(),
                text: text.into(),
                message_id: None,
                is_dm: true,
                reply_to_message_id: None,
            };

            for text in ["/cd /srv", "/export /srv/chat.md"] {
                gw.route_message(&message("5", text)).await.unwrap();
                assert!(probe.calls.lock().unwrap().is_empty(), "{text}");
                assert!(sent.lock().unwrap().last().unwrap().1.contains("admin"));
            }
            gw.route_message(&message("5", "/export")).await.unwrap();
            gw.route_message(&message("9", "/cd /srv")).await.unwrap();
            assert_eq!(probe.calls.lock().unwrap().len(), 2);
        }

        #[tokio::test(start_paused = true)]
        async fn chat_command_answers_the_chat_and_queues_its_next_turn() {
            let (fx, probe) = fixture_with_probe().await;
            fx.user("/probe_chat again").await;
            fx.finished(2).await;
            eventually("the end of the turn is told", || {
                !probe.ended.lock().unwrap().is_empty()
            })
            .await;

            assert_eq!(
                fx.chat_without_acks(),
                vec!["ran /probe_chat again", "answer to quick next"]
            );
            assert_eq!(
                *probe.calls.lock().unwrap(),
                vec![(fx.key(), "/probe_chat".to_string(), "again".to_string())]
            );
            // The next turn is a message of the session: the agent got it as a user text.
            assert_eq!(fx.history(0), vec!["user: quick next".to_string()]);
            assert_eq!(
                *probe.ended.lock().unwrap(),
                vec![TurnEnd::Answered("answer to quick next".to_string())]
            );
        }

        #[tokio::test(start_paused = true)]
        async fn chat_commands_hear_how_a_turn_ended_but_not_that_an_interrupt_ended_it() {
            let (fx, probe) = fixture_with_probe().await;
            fx.user("run a").await;
            fx.wait_log("start run a").await;
            fx.user("second quick").await;
            fx.finished(4).await;
            fx.user("fail b").await;
            fx.finished(6).await;
            eventually("both ends are told", || {
                probe.ended.lock().unwrap().len() >= 2
            })
            .await;

            assert_eq!(
                *probe.ended.lock().unwrap(),
                vec![
                    TurnEnd::Answered("answer to second quick".to_string()),
                    TurnEnd::Failed
                ]
            );
        }

        #[tokio::test(start_paused = true)]
        async fn chat_commands_drop_turn_state_on_new_reset_and_an_interrupt() {
            let (fx, probe) = fixture_with_probe().await;
            fx.user("/new").await;
            eventually("the drop after /new", || {
                probe.dropped.lock().unwrap().len() == 1
            })
            .await;
            fx.user("/reset").await;
            eventually("the drop after /reset", || {
                probe.dropped.lock().unwrap().len() == 2
            })
            .await;
            fx.user("run a").await;
            fx.wait_log("start run a").await;
            fx.user("second quick").await;
            fx.finished(4).await;
            eventually("the drop after an interrupt", || {
                probe.dropped.lock().unwrap().len() == 3
            })
            .await;
            assert!(probe
                .dropped
                .lock()
                .unwrap()
                .iter()
                .all(|key| *key == fx.key()));
        }

        #[tokio::test(start_paused = true)]
        async fn chat_command_without_a_program_to_run_it_says_so() {
            let fx = Fixture::new(true, true).await;
            crate::commands::register_chat_command_rows(vec![
                crate::commands::ExtensionCommandInfo {
                    usage: "/probe_nobody".into(),
                    description: "nobody runs it".into(),
                },
            ]);
            fx.user("/probe_nobody").await;
            eventually("the chat is told", || !fx.chat.texts().is_empty()).await;
            assert_eq!(
                fx.chat.texts(),
                vec!["Command /probe_nobody is not available in this chat."]
            );
        }

        #[tokio::test(start_paused = true)]
        async fn chat_command_gets_the_history_and_can_replace_it_and_send_a_file() {
            let (fx, probe) = fixture_with_probe().await;
            fx.user("quick a").await;
            fx.finished(2).await;
            fx.user("/probe_swap").await;
            fx.wait_chat("had 2 messages").await;
            fx.wait_chat("file /probe/export.md").await;
            assert_eq!(*probe.seen.lock().unwrap(), vec![2]);

            // The next turn works on the history that the command gave.
            fx.user("quick b").await;
            fx.finished(4).await;
            assert_eq!(
                fx.history(1),
                vec![
                    "user: swapped".to_string(),
                    "assistant: in".to_string(),
                    "user: quick b".to_string(),
                ]
            );
        }

        #[tokio::test(start_paused = true)]
        async fn a_chat_command_that_changes_the_history_waits_for_the_running_turn() {
            let (fx, probe) = fixture_with_probe().await;
            fx.user("hold a").await;
            fx.wait_log("start hold a").await;
            fx.user("/probe_swap").await;
            fx.wait_chat("⏳ Agent is running — wait for the turn to finish, then /probe_swap.")
                .await;
            assert!(probe.calls.lock().unwrap().is_empty());
            fx.spy.release.notify_one();
            fx.finished(2).await;
        }

        #[tokio::test(start_paused = true)]
        async fn redo_puts_back_what_undo_removed() {
            let fx = Fixture::new(true, true).await;
            fx.user("/redo").await;
            fx.wait_chat("Nothing to redo.").await;
            fx.user("quick a").await;
            fx.finished(2).await;
            fx.user("/undo").await;
            fx.wait_chat("↩️ Removed 2 message(s) from current session.")
                .await;
            fx.user("/redo").await;
            fx.wait_chat("↪️ Put back 2 message(s).").await;
            fx.user("quick b").await;
            fx.finished(4).await;
            assert_eq!(
                fx.history(1),
                vec![
                    "user: quick a".to_string(),
                    "assistant: answer to quick a".to_string(),
                    "user: quick b".to_string(),
                ]
            );
        }

        #[tokio::test(start_paused = true)]
        async fn redo_does_nothing_when_the_chat_went_on_after_the_undo() {
            let fx = Fixture::new(true, true).await;
            fx.user("quick a").await;
            fx.finished(2).await;
            fx.user("/undo").await;
            fx.wait_chat("↩️ Removed 2 message(s) from current session.")
                .await;
            fx.user("quick b").await;
            fx.finished(4).await;
            fx.user("/redo").await;
            fx.wait_chat("Nothing to redo.").await;
        }

        #[tokio::test(start_paused = true)]
        async fn redo_does_nothing_after_a_new_session_began() {
            let fx = Fixture::new(true, true).await;
            fx.user("quick a").await;
            fx.finished(2).await;
            fx.user("/undo").await;
            fx.wait_chat("↩️ Removed 2 message(s) from current session.")
                .await;
            fx.user("/new").await;
            fx.wait_chat("🆕 New conversation started.").await;
            fx.user("/redo").await;
            fx.wait_chat("Nothing to redo.").await;
        }
    }
}
