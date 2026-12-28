use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::{AgentError, GatewayError, ToolError};
use crate::tool_cancel::CancellationToken;
use crate::tool_schema::ToolSchema;
use crate::types::{CommandOutput, LlmResponse, Message, Skill, SkillMeta, StreamChunk};

// ---------------------------------------------------------------------------
// LlmProvider
// ---------------------------------------------------------------------------

/// The 5-hour window of a subscription, as the last model response reported it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubscriptionWindow {
    /// How much of the window is not used yet, from 0 to 100.
    pub left_percent: f64,
    /// When the window resets, in Unix seconds.
    pub reset_at: i64,
}

impl SubscriptionWindow {
    /// The window from the values of the headers `...-5h-utilization` (used share, 0 to 1) and
    /// `...-5h-reset` (Unix seconds). `None` for a value that is not a number.
    pub fn from_header_values(utilization: &str, reset: &str) -> Option<Self> {
        let used: f64 = utilization.trim().parse().ok()?;
        let reset_at: i64 = reset.trim().parse().ok()?;
        used.is_finite().then(|| Self {
            left_percent: ((1.0 - used) * 100.0).clamp(0.0, 100.0),
            reset_at,
        })
    }
}

/// Trait for LLM provider backends.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// The window of the subscription that the last response reported. `None`: this provider has
    /// no window (a key of an API account) or has not seen a response with one.
    fn subscription_window(&self) -> Option<SubscriptionWindow> {
        None
    }

    /// The home and the name of the stored login of this provider, for the fallback that asks the
    /// account for its limits. `None`: a key of an API account, which has no window.
    fn subscription_account(&self) -> Option<(std::path::PathBuf, String)> {
        None
    }

    /// Perform a single chat completion request.
    async fn chat_completion(
        &self,
        messages: &[crate::types::Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError>;

    /// Perform a streaming chat completion, returning a stream of chunks.
    fn chat_completion_stream(
        &self,
        messages: &[crate::types::Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>>;

    /// Context window the provider itself requests for `model`, for servers
    /// that take the window per request (ollama). `None`: the caller uses its
    /// model metadata table.
    async fn context_window(&self, _model: &str) -> Option<u64> {
        None
    }
}

// ---------------------------------------------------------------------------
// ToolHandler
// ---------------------------------------------------------------------------

/// Trait for tool execution handlers.
#[async_trait]
pub trait ToolHandler: Send + Sync {
    /// Execute the tool with the given parameters.
    async fn execute(&self, params: Value) -> Result<String, ToolError>;

    /// Return the schema describing this tool's parameters.
    fn schema(&self) -> ToolSchema;
}

// ---------------------------------------------------------------------------
// PlatformAdapter
// ---------------------------------------------------------------------------

/// Parse mode for platform messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseMode {
    Plain,
    Markdown,
    Html,
}

/// One button of a [`ChoiceQuestion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceOption {
    /// Text on the button.
    pub label: String,
    /// What [`ChoiceAnswer::Chosen`] carries when this button is pressed. Short: a
    /// platform may cap the data of a button.
    pub value: String,
    /// Markdown text that replaces the question once this button was pressed.
    pub done: String,
}

/// A question with buttons. All texts are Markdown source; the platform renders them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceQuestion {
    /// The question as first shown.
    pub text: String,
    pub options: Vec<ChoiceOption>,
    /// How long the card waits for a press.
    pub timeout: Duration,
    /// Replaces the question when `timeout` passed without a press.
    pub timed_out: String,
    /// Replaces the question when the caller cancelled it.
    pub cancelled: String,
    /// Set before the cancel when a typed reply answered the question: its text replaces
    /// the question instead of `cancelled`.
    pub closed_as: std::sync::Arc<std::sync::OnceLock<String>>,
}

/// How [`PlatformAdapter::ask_choice`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChoiceAnswer {
    /// The `value` of the pressed button.
    Chosen(String),
    /// Nobody pressed a button within the time limit.
    TimedOut,
    /// The caller's cancel token fired first.
    Cancelled,
    /// The platform has no buttons, or the question could not be sent.
    Unavailable,
}

/// What a message of a turn asks for beside its text. A platform without such a feature
/// ignores the field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SendOptions<'a> {
    /// The id of the message that this one answers.
    pub reply_to: Option<&'a str>,
    /// Arrives without a sound.
    pub muted: bool,
    /// The turn still runs: a long rate limit is an error at once and not a wait.
    pub live: bool,
}

/// Trait for platform communication adapters (Telegram, Discord, etc.).
#[async_trait]
pub trait PlatformAdapter: Send + Sync {
    /// Start the platform adapter (connect, begin listening).
    async fn start(&self) -> Result<(), GatewayError>;

    /// Stop the platform adapter gracefully.
    async fn stop(&self) -> Result<(), GatewayError>;

    /// Send a text message to a chat.
    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError>;

    /// Send a text message and return the id of the sent message, if the
    /// platform can edit it later. Default: send and report no id.
    async fn send_message_with_id(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<Option<String>, GatewayError> {
        self.send_message(chat_id, text, parse_mode).await?;
        Ok(None)
    }

    /// Send a text message and return the ids of all its parts: a long text is split.
    /// Default: the id that `send_message_with_id` gives.
    async fn send_message_parts(
        &self,
        chat_id: &str,
        text: &str,
    ) -> Result<Vec<String>, GatewayError> {
        let id = self.send_message_with_id(chat_id, text, None).await?;
        Ok(id.into_iter().collect())
    }

    /// Send a message of a turn. A live one gives its id, as `send_message_with_id` does.
    /// Default: the plain send without the options.
    async fn send_with_options(
        &self,
        chat_id: &str,
        text: &str,
        options: SendOptions<'_>,
    ) -> Result<Option<String>, GatewayError> {
        if options.live {
            return self.send_message_with_id(chat_id, text, None).await;
        }
        self.send_message(chat_id, text, None).await?;
        Ok(None)
    }

    /// True when `send_message_with_id` gives an id and `edit_message` changes that
    /// message. Known before the first send, so a turn can decide how to show itself.
    fn can_edit_sent(&self) -> bool {
        false
    }

    /// True when the platform renders the Markdown of the text it gets. A turn then
    /// escapes the text that is no Markdown (tool rows, notes) and fences the reasoning.
    fn renders_markdown(&self) -> bool {
        false
    }

    /// Show "the bot is typing" in the chat. One request, no retries: it is repeated
    /// while a turn runs, and a failure is the caller's debug line. Default: no-op.
    async fn send_typing(&self, _chat_id: &str) -> Result<(), GatewayError> {
        Ok(())
    }

    /// Ask the chat a question with buttons and own the whole life of the card: send it,
    /// wait for a press, the time limit or `cancel`, then replace the card with the text of
    /// that end (the buttons are gone). Default: [`ChoiceAnswer::Unavailable`].
    async fn ask_choice(
        &self,
        _chat_id: &str,
        _question: &ChoiceQuestion,
        _cancel: &CancellationToken,
    ) -> ChoiceAnswer {
        ChoiceAnswer::Unavailable
    }

    /// Create a topic named `name` in the private chat of `chat_id` (a topic of that chat names
    /// the chat too) and return the chat id of the new topic. `Ok(None)`, the default: the
    /// platform has no topics.
    async fn create_topic(
        &self,
        _chat_id: &str,
        _name: &str,
    ) -> Result<Option<String>, GatewayError> {
        Ok(None)
    }

    /// Edit an existing message.
    async fn edit_message(
        &self,
        chat_id: &str,
        message_id: &str,
        text: &str,
    ) -> Result<(), GatewayError>;

    /// Send a file to a chat with an optional caption.
    async fn send_file(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError>;

    /// Send several files. The caption goes with the first one. A platform with albums
    /// overrides this. The answer has the ids of the sent messages when the platform gives
    /// them.
    async fn send_files(
        &self,
        chat_id: &str,
        file_paths: &[String],
        caption: Option<&str>,
    ) -> Result<Vec<String>, GatewayError> {
        let mut caption = caption;
        for path in file_paths {
            self.send_file(chat_id, path, caption.take()).await?;
        }
        Ok(Vec::new())
    }

    /// Check whether the adapter is currently running.
    fn is_running(&self) -> bool;

    /// Return the name of this platform (e.g. "telegram", "discord").
    fn platform_name(&self) -> &str;

    /// Periodic maintenance: prune token caches, dedup maps, etc.
    ///
    /// Default is a no-op. Adapters with long-lived in-memory caches should
    /// override this so gateway cleanup watchers can reclaim memory.
    async fn maintenance_prune(&self) {}
}

// ---------------------------------------------------------------------------
// TerminalBackend
// ---------------------------------------------------------------------------

/// A background command that a [`TerminalBackend`] started. Its owner can watch
/// and stop it.
pub struct BackgroundJob {
    pub command: String,
    pub workdir: Option<String>,
    /// Receives stdout and stderr of the command.
    pub log: std::path::PathBuf,
    pub child: tokio::process::Child,
}

/// Trait for terminal / shell backend implementations.
#[async_trait]
pub trait TerminalBackend: Send + Sync {
    /// Execute a command in the terminal.
    async fn execute_command(
        &self,
        command: &str,
        timeout: Option<u64>,
        workdir: Option<&str>,
        background: bool,
        pty: bool,
    ) -> Result<CommandOutput, AgentError>;

    /// Read a file's contents (with optional offset and line limit).
    async fn read_file(
        &self,
        path: &str,
        offset: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, AgentError>;

    /// Write content to a file.
    async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError>;

    /// Check whether a file exists at the given path.
    async fn file_exists(&self, path: &str) -> Result<bool, AgentError>;

    /// Whether this backend can run a command so that the kernel refuses its
    /// file writes (see `read_only`). Only a backend that starts the command
    /// on this machine can; Docker, SSH and the like run it elsewhere.
    fn can_restrict_writes(&self) -> bool {
        false
    }

    /// Hand over the background commands started since the last call.
    fn take_background_jobs(&self) -> Vec<BackgroundJob> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// MemoryProvider
// ---------------------------------------------------------------------------

/// Trait for key-value memory storage backends.
#[async_trait]
pub trait MemoryProvider: Send + Sync {
    /// Save a value under a namespace + key.
    async fn save(&self, namespace: &str, key: &str, value: &str) -> Result<(), AgentError>;

    /// Load a value from a namespace + key.
    async fn load(&self, namespace: &str, key: &str) -> Result<Option<String>, AgentError>;

    /// List all namespaces.
    async fn list_namespaces(&self) -> Result<Vec<String>, AgentError>;

    /// Delete a value from a namespace + key.
    async fn delete(&self, namespace: &str, key: &str) -> Result<(), AgentError>;
}

// ---------------------------------------------------------------------------
// SkillProvider
// ---------------------------------------------------------------------------

/// Trait for skill management backends.
#[async_trait]
pub trait SkillProvider: Send + Sync {
    /// Create a new skill.
    async fn create_skill(
        &self,
        name: &str,
        content: &str,
        category: Option<&str>,
    ) -> Result<Skill, AgentError>;

    /// Get a skill by name.
    async fn get_skill(&self, name: &str) -> Result<Option<Skill>, AgentError>;

    /// List all skills with metadata.
    async fn list_skills(&self) -> Result<Vec<SkillMeta>, AgentError>;

    /// Update an existing skill's content.
    async fn update_skill(&self, name: &str, content: &str) -> Result<Skill, AgentError>;

    /// Delete a skill by name.
    async fn delete_skill(&self, name: &str) -> Result<(), AgentError>;
}

// ---------------------------------------------------------------------------
// AgentOverrides / AgentReply
// ---------------------------------------------------------------------------

/// Optional overrides for a single agent request.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentOverrides {
    pub model: Option<String>,
    pub personality: Option<String>,
}

/// Reply from an agent execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentReply {
    /// The assistant's text response.
    pub text: String,
    /// Total message count in the session after this exchange.
    pub message_count: usize,
}

// ---------------------------------------------------------------------------
// AgentService
// ---------------------------------------------------------------------------

/// Abstraction for agent execution — callers are agnostic about
/// whether the agent runs in-process or remotely.
#[async_trait]
pub trait AgentService: Send + Sync {
    /// Send a message to a session and get the reply.
    async fn send_message(
        &self,
        session_id: &str,
        text: &str,
        overrides: AgentOverrides,
    ) -> Result<AgentReply, AgentError>;

    /// Send a message and stream back chunks followed by a final reply.
    async fn send_message_stream(
        &self,
        session_id: &str,
        text: &str,
        overrides: AgentOverrides,
        on_chunk: Arc<dyn Fn(StreamChunk) + Send + Sync>,
    ) -> Result<AgentReply, AgentError>;

    /// Get all messages for a session.
    async fn get_session_messages(&self, session_id: &str) -> Result<Vec<Message>, AgentError>;

    /// Clear a session's message history.
    async fn reset_session(&self, session_id: &str) -> Result<(), AgentError>;
}
