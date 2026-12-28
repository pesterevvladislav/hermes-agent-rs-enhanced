//! Core agent loop engine.
//!
//! The `AgentLoop` orchestrates the autonomous agent cycle:
//! 1. Send messages + tools to the LLM
//! 2. If the LLM responds with tool calls, execute them (in parallel)
//! 3. Append results to conversation history
//! 4. Repeat until the model finishes naturally or the turn budget is exceeded

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::task::JoinSet;
use tokio::time::sleep;

use hermes_core::checkpoints::Checkpoints;
use hermes_core::{
    AgentError, AgentResult, BudgetConfig, LlmProvider, LlmResponse, Message, MessageRole,
    StreamChunk, ToolCall, ToolError, ToolResult, ToolSchema, UsageStats,
};
use hermes_intelligence::TOOL_CANCELLED_PREFIX;

use crate::api_bridge::CodexProvider;
use crate::budget;
use crate::context::{
    load_builtin_memory_snapshot, resolve_personality, ContextManager, Identity,
    SystemPromptBuilder,
};
use crate::context_files::{load_hermes_context_files, load_workspace_context};
use crate::credential_pool::CredentialPool;
use crate::interrupt::InterruptController;
use crate::memory_manager::MemoryManager;
use crate::plugins::{HookResult, HookType, PluginManager};
use crate::provider::{AnthropicProvider, GenericProvider, OpenAiProvider, OpenRouterProvider};
use crate::providers_extra::{
    CopilotProvider, KimiProvider, MiniMaxProvider, NousProvider, QwenProvider,
};
use crate::python_alignment::{
    budget_pressure_text, inject_budget_pressure_into_last_tool_result,
    looks_like_codex_intermediate_ack, sanitize_surrogates, strip_budget_warnings_from_messages,
    strip_think_blocks_for_ack, CODEX_CONTINUE_USER_MESSAGE,
};
use crate::skill_orchestrator::SkillOrchestrator;
use crate::smart_model_routing::{
    detect_api_mode_for_url, resolve_turn_route, PrimaryRuntime, ResolveTurnOutcome,
    ResolvedCheapRuntime, TurnRouteSignature,
};
pub use crate::smart_model_routing::{ApiMode, CheapModelRouteConfig, SmartModelRoutingConfig};
use crate::steer::{
    apply_pending_steer_to_last_tool_message, concat_pending, normalize_accepted_steer_text,
};

// ---------------------------------------------------------------------------
// ToolRegistry
// ---------------------------------------------------------------------------

/// A single tool entry in the registry.
#[derive(Clone)]
pub struct ToolEntry {
    /// The tool's JSON Schema descriptor.
    pub schema: ToolSchema,
    /// A handler function: takes a JSON Value and returns the tool output string.
    pub handler: Arc<dyn Fn(Value) -> Result<String, ToolError> + Send + Sync>,
    /// The same call as a future. The agent loop uses it, so a tool does not hold a thread.
    pub async_handler: Option<AsyncHandler>,
}

pub type AsyncHandler = Arc<
    dyn Fn(Value) -> futures::future::BoxFuture<'static, Result<String, ToolError>> + Send + Sync,
>;

impl ToolEntry {
    pub async fn run(&self, params: Value) -> Result<String, ToolError> {
        match &self.async_handler {
            Some(handler) => handler(params).await,
            None => (self.handler)(params),
        }
    }
}

impl std::fmt::Debug for ToolEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolEntry")
            .field("schema", &self.schema)
            .field("handler", &"<function>")
            .finish()
    }
}

/// Replace a string that holds a JSON `array` or `object` by that value.
fn unquote_json(value: &mut Value, kind: &str) -> bool {
    let Some(parsed) = value
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
    else {
        return false;
    };
    let fits = (kind == "array" && parsed.is_array()) || (kind == "object" && parsed.is_object());
    if fits {
        *value = parsed;
    }
    fits
}

/// What two spellings of one tool name share: lowercase, no `-`, `_` or space.
fn tool_name_key(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Tool schemas in one fixed order (by name). The request prefix is cached by
/// bytes, so a list that arrives in another order is a cache miss.
fn sorted_by_name(mut tools: Vec<ToolSchema>) -> Vec<ToolSchema> {
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    tools
}

/// A simple registry mapping tool names to their schemas and handlers.
///
/// The full-featured implementation lives in `hermes-tools`; this minimal
/// version exists so the agent loop can be tested and used independently.
#[derive(Debug, Clone)]
pub struct ToolRegistry {
    tools: HashMap<String, ToolEntry>,
    pub(crate) console_policy: Option<Arc<crate::agent_builder::ConsolePolicy>>,
}

impl ToolRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self {
            tools: HashMap::new(),
            console_policy: None,
        }
    }

    /// Register a tool.
    pub fn register(
        &mut self,
        name: impl Into<String>,
        schema: ToolSchema,
        handler: Arc<dyn Fn(Value) -> Result<String, ToolError> + Send + Sync>,
    ) {
        self.tools.insert(
            name.into(),
            ToolEntry {
                schema,
                handler,
                async_handler: None,
            },
        );
    }

    /// Give a registered tool the form that the agent loop can await.
    pub fn set_async_handler(&mut self, name: &str, handler: AsyncHandler) {
        if let Some(entry) = self.tools.get_mut(name) {
            entry.async_handler = Some(handler);
        }
    }

    /// Look up a tool by name.
    pub fn get(&self, name: &str) -> Option<&ToolEntry> {
        self.tools.get(name)
    }

    /// Return all registered tool schemas, sorted by name: the tool list is the
    /// first part of the cached prompt prefix, and `HashMap` order changes per process.
    pub fn schemas(&self) -> Vec<ToolSchema> {
        sorted_by_name(self.tools.values().map(|e| e.schema.clone()).collect())
    }

    /// Return all registered tool names.
    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    /// The same registry with only the tools that `keep` names.
    pub(crate) fn narrowed(&self, keep: &[String]) -> Self {
        let mut narrowed = self.clone();
        narrowed.tools.retain(|name, _| keep.contains(name));
        narrowed
    }

    async fn check_policy(&self, tool: &str, args: &Value) -> Result<(), ToolError> {
        if let Some(policy) = &self.console_policy {
            policy.check(tool, args).await?;
        }
        Ok(())
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// AgentConfig
// ---------------------------------------------------------------------------

/// Retry / failover configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryConfig {
    /// Maximum retries before giving up.
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    /// Base delay for exponential backoff (ms).
    #[serde(default = "default_base_delay_ms")]
    pub base_delay_ms: u64,
    /// Maximum backoff cap (ms).
    #[serde(default = "default_max_delay_ms")]
    pub max_delay_ms: u64,
    /// Optional fallback model identifier (tried after all retries on the primary model fail).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_model: Option<String>,
}

fn default_max_retries() -> u32 {
    3
}
fn default_base_delay_ms() -> u64 {
    1000
}
fn default_max_delay_ms() -> u64 {
    30_000
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: default_max_retries(),
            base_delay_ms: default_base_delay_ms(),
            max_delay_ms: default_max_delay_ms(),
            fallback_model: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RuntimeProviderConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Optional external process command for provider runtimes (Python parity metadata).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Optional argv tail for external process runtimes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// OAuth2 token endpoint for refresh flows (provider config centre).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_token_url: Option<String>,
    /// OAuth2 client_id for refresh flows (provider config centre).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,
    /// Context window sent with every request (ollama `options.num_ctx`). Used by
    /// the ollama route only: another window reloads the model on a route switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_ctx: Option<u32>,
    /// Additional request headers. Used by the ollama route only.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extra_headers: HashMap<String, String>,
    /// Settings applied to every request to this provider.
    #[serde(default)]
    pub settings: crate::provider::RequestSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OAuthStoreCredential {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
    #[serde(default)]
    expires_at: Option<DateTime<Utc>>,
}

const MEMORY_GUIDANCE: &str = "You have persistent memory across sessions. Save durable facts using the memory tool: user preferences, environment details, tool quirks, and stable conventions. Memory is injected into every turn, so keep it compact and focused on facts that will still matter later. Prioritize what reduces future user steering. Do NOT save task progress, session outcomes, completed-work logs, or temporary TODO state to memory.";

const SESSION_SEARCH_GUIDANCE: &str = "When the user references something from a past conversation or you suspect relevant cross-session context exists, use session_search to recall it before asking them to repeat themselves.";

const SKILLS_GUIDANCE: &str = "After completing a complex task (5+ tool calls), fixing a tricky error, or discovering a non-trivial workflow, save the approach as a skill with skill_manage so you can reuse it next time. When using a skill and finding it outdated or incomplete, patch it immediately with skill_manage(action='patch').";
const OAUTH_REFRESH_BACKOFF_SECS: u64 = 60;

// Python `AIAgent._MEMORY_REVIEW_PROMPT` / `_SKILL_REVIEW_PROMPT` / `_COMBINED_REVIEW_PROMPT` (v2026.4.16)
const MEMORY_REVIEW_PROMPT: &str = "Review the conversation above and consider saving to memory if appropriate.\n\n\
Focus on:\n\
1. Has the user revealed things about themselves — their persona, desires, preferences, or personal details worth remembering?\n\
2. Has the user expressed expectations about how you should behave, their work style, or ways they want you to operate?\n\n\
If something stands out, save it using the memory tool. \
If nothing is worth saving, just say 'Nothing to save.' and stop.";

const SKILL_REVIEW_PROMPT: &str =
    "Review the conversation above and consider saving or updating a skill if appropriate.\n\n\
Focus on: was a non-trivial approach used to complete a task that required trial \
and error, or changing course due to experiential findings along the way, or did \
the user expect or desire a different method or outcome?\n\n\
If a relevant skill already exists, update it with what you learned. \
Otherwise, create a new skill if the approach is reusable.\n\
If nothing is worth saving, just say 'Nothing to save.' and stop.";

const COMBINED_REVIEW_PROMPT: &str = "Review the conversation above and consider two things:\n\n\
**Memory**: Has the user revealed things about themselves — their persona, \
desires, preferences, or personal details? Has the user expressed expectations \
about how you should behave, their work style, or ways they want you to operate? \
If so, save using the memory tool.\n\n\
**Skills**: Was a non-trivial approach used to complete a task that required trial \
and error, or changing course due to experiential findings along the way, or did \
the user expect or desire a different method or outcome? If a relevant skill \
already exists, update it. Otherwise, create a new one if the approach is reusable.\n\n\
Only act if there's something genuinely worth saving. \
If nothing stands out, just say 'Nothing to save.' and stop.";

/// Facts the model needs about the program it runs in. `{home}` is replaced with
/// the real hermes-rs home and `{telegram_chat}` with the Telegram chat line when the
/// system prompt is built. The `Subcommands:`
/// line is checked against the clap `Cli` by a hermes-cli test.
pub const HERMES_RS_SELF_GUIDANCE: &str = "# You are hermes-rs\n\
You run as `hermes-rs`, the Rust port of Hermes Agent. This block is the truth about yourself: if the identity text above (SOUL.md) says anything different about your name, commands or files, follow this block.\n\
Home: `{home}`. Files in it: `config.yaml` (settings), `auth/tokens.json` (OAuth tokens, never print them), `sessions.db` (session history), `logs/hermes.log` (log, read it when something fails), `skills/`, `memories/` (MEMORY.md and USER.md), `profiles/`.\n\
The `hermes` command in PATH is another program: Python Hermes, with its own home `~/.hermes`. Do not use it to inspect or change yourself.\n\
Subcommands: hermes, chat, serve, cloud, gateway, config, model, auth, tools, mcp, skills, plugins, sessions, memory, cron, acp, setup, doctor, status, logs, profile, backup, import, update, version, completion, uninstall, send\n\
The commands `hermes-rs pm`, `hermes-rs desktop`, `hermes-rs dashboard` and `hermes-rs login` do not exist. Log in with `hermes-rs auth login <provider>`.\n\
Send messages only with send_message. Never use shell commands or the Bot API for delivery.\n\
{telegram_chat}\n\
For details load the `hermes-agent` skill with skill_view.";

const TOOL_USE_ENFORCEMENT_GUIDANCE: &str = "# Tool-use enforcement\nYou MUST use your tools to take action. Do not describe what you would do without actually doing it. When you say you will perform an action, make the corresponding tool call in the same response. Every response should either (a) contain tool calls that make progress, or (b) deliver a final result.";

const OPENAI_MODEL_EXECUTION_GUIDANCE: &str = "# Execution discipline (OpenAI)\nUse tools whenever they improve correctness, completeness, or grounding. Do not stop early when another tool call would materially improve the result. Verify outcomes before declaring completion.";

const GOOGLE_MODEL_OPERATIONAL_GUIDANCE: &str = "# Operational guidance (Google)\nBe concise and execution-first. Prefer absolute paths, parallel tool calls when safe, and verify each substantive change.";

/// Configuration for the agent loop.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Maximum number of LLM → tool → LLM iterations.
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,

    /// Budget settings for truncating tool output.
    #[serde(default)]
    pub budget: BudgetConfig,

    /// Model identifier (e.g. "gpt-4o", "claude-3-5-sonnet").
    #[serde(default = "default_model")]
    pub model: String,

    /// API mode — selects the request format for the LLM provider.
    #[serde(default)]
    pub api_mode: ApiMode,

    /// Retry / failover configuration.
    #[serde(default)]
    pub retry: RetryConfig,

    /// Optional system prompt prepended to every conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,

    /// Optional personality overlay appended to the system prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personality: Option<String>,

    /// Extra JSON body fields forwarded to the provider on every request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<Value>,

    /// Whether to use streaming mode by default.
    #[serde(default)]
    pub stream: bool,

    /// Suppress user-facing lifecycle/status output for this agent session.
    /// Intended for child/delegated/background agents to match Python quiet_mode semantics.
    #[serde(default)]
    pub quiet_mode: bool,

    /// Temperature for LLM sampling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,

    /// Maximum tokens for LLM completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,

    /// Maximum number of concurrent delegate_task tool calls.
    #[serde(default = "default_max_concurrent_delegates")]
    pub max_concurrent_delegates: u32,

    /// Flush memories every N turns.
    #[serde(default = "default_memory_flush_interval")]
    pub memory_flush_interval: u32,

    /// Session identifier — used for memory and persistence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,

    /// HERMES_HOME path — used by memory plugins for config resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hermes_home: Option<String>,

    /// Honor of the owner: facts of the turn, steps and their consequences. Off by default.
    #[serde(default)]
    pub honor_enabled: bool,

    /// Stop the work when this share of the 5-hour window is left; `0` is off.
    #[serde(default = "default_urgent_stop_at")]
    pub urgent_stop_at: u32,

    /// First step (no new sub-agent, one note) at this share; `0` is off.
    #[serde(default = "default_urgent_warn_at")]
    pub urgent_warn_at: u32,

    /// Folder of the lessons; `None` is `<root home>/lessons`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub honor_lessons_dir: Option<String>,

    /// Observe mode of honor: nothing is closed, ended or paused.
    #[serde(default)]
    pub honor_observe: bool,

    /// Folder of the honor journals; `None` is the default system folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub honor_journals: Option<String>,

    /// Command hooks of the config and of the plugins.
    #[serde(skip)]
    pub hooks: crate::shell_hooks::ShellHooks,

    /// Telegram chat of the user (`platforms.telegram.home_channel`): the system prompt
    /// names it, so the model never has to guess an address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_home_channel: Option<String>,

    /// Telegram topic of the chat session (values: `hermes_core::session_topic`). The system
    /// prompt names it, the tools and their commands send there. A sub-agent has the one of its
    /// parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_topic: Option<String>,

    /// Skip memory integration even if a MemoryManager is provided.
    #[serde(default)]
    pub skip_memory: bool,

    /// Optional cheap-vs-strong per-turn routing.
    #[serde(default)]
    pub smart_model_routing: SmartModelRoutingConfig,

    /// Provider hint (e.g. "openai", "anthropic", "openrouter").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,

    /// Optional platform hint key (e.g. "cli", "telegram", "discord").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,

    /// Include session_id in system prompt timestamp block.
    #[serde(default)]
    pub pass_session_id: bool,

    /// Runtime provider credentials/endpoints keyed by provider name.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub runtime_providers: HashMap<String, RuntimeProviderConfig>,

    /// Ephemeral system prompt appended at API-call time only.
    /// This is intentionally not persisted in context history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ephemeral_system_prompt: Option<String>,

    /// Session-level hard spend limit in USD. When reached, the loop trips
    /// the cost gate and returns early with a summary system message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,

    /// Ratio (0.0-1.0) at which to proactively degrade to a cheaper model.
    #[serde(default = "default_cost_guard_degrade_at_ratio")]
    pub cost_guard_degrade_at_ratio: f64,

    /// Optional explicit cheaper model to use after crossing the degrade ratio.
    /// If unset, falls back to `retry.fallback_model` then a built-in cheap default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_guard_degrade_model: Option<String>,

    /// Optional per-million-token prompt price used when provider does not
    /// return `usage.estimated_cost`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cost_per_million_usd: Option<f64>,

    /// Optional per-million-token completion price used when provider does not
    /// return `usage.estimated_cost`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_cost_per_million_usd: Option<f64>,

    /// Auto-checkpoint interval in turns. `0` disables automatic checkpoints.
    #[serde(default = "default_checkpoint_interval_turns")]
    pub checkpoint_interval_turns: u32,

    /// If a single turn generates at least this many tool errors, rollback
    /// to the latest checkpoint and continue. `0` disables rollback.
    #[serde(default = "default_rollback_on_tool_error_threshold")]
    pub rollback_on_tool_error_threshold: u32,

    /// External process / ACP command (Python primary `command` in `resolve_turn_route` signature).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_command: Option<String>,

    /// External process / ACP argv tail (Python primary `args`).
    #[serde(default)]
    pub acp_args: Vec<String>,

    /// User-turn cadence for memory background review ticks (`0` disables interval).
    #[serde(default = "default_memory_nudge_interval")]
    pub memory_nudge_interval: u32,

    /// Tool-loop iterations without `skill_manage` before skill background review (`0` disables).
    #[serde(default = "default_skill_creation_nudge_interval")]
    pub skill_creation_nudge_interval: u32,

    /// Run Python-style background memory/skill review after a session (extra LLM calls).
    /// Python has no master off-switch; matches default-on (`cli-config.yaml` can override via `agent`).
    #[serde(default = "default_background_review_enabled")]
    pub background_review_enabled: bool,

    /// Emit background review metrics snapshots (`debug` tracing only).
    /// Child sessions disable this for stricter quiet-mode parity.
    #[serde(default = "default_background_review_metrics_enabled")]
    pub background_review_metrics_enabled: bool,

    /// Exact system prompt from SQLite when continuing a session (stable Anthropic prefix cache).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_system_prompt: Option<String>,

    /// Whose identity text opens the system prompt. A sub-agent never gets the
    /// `SOUL.md` of the agent that started it.
    #[serde(default, skip_serializing_if = "Identity::is_home")]
    pub identity: Identity,

    /// Progress ratio (0–1) at which Python emits a *caution* budget nudge (`_budget_caution_threshold`).
    #[serde(default = "default_budget_caution_threshold")]
    pub budget_caution_threshold: f64,

    /// Progress ratio (0–1) at which Python emits an urgent budget warning (`_budget_warning_threshold`).
    #[serde(default = "default_budget_warning_threshold")]
    pub budget_warning_threshold: f64,

    /// When false, skip `_get_budget_warning`-style injection entirely.
    #[serde(default = "default_budget_pressure_enabled")]
    pub budget_pressure_enabled: bool,

    /// Retries when the model returns empty assistant text with no tools (Python `_empty_content_retries`, max 3).
    #[serde(default = "default_empty_content_max_retries")]
    pub empty_content_max_retries: u32,

    /// Thinking-only prefill rounds (Python `_thinking_prefill_retries`, max 2).
    #[serde(default = "default_thinking_prefill_max_retries")]
    pub thinking_prefill_max_retries: u32,

    /// Run one compression pass before the first LLM call if context is already over threshold.
    #[serde(default = "default_preflight_context_compress")]
    pub preflight_context_compress: bool,

    /// Master switch for automatic and preflight context compression (the
    /// manual `/compress` command still works when this is off).
    #[serde(default = "default_compression_enabled")]
    pub compression_enabled: bool,

    /// Absolute cap on the compression trigger in tokens: compression fires at
    /// the lower of half of the window and this count. `0` means no cap.
    #[serde(default = "default_compression_threshold_tokens")]
    pub compression_threshold_tokens: u64,

    /// `compression.*` of config.yaml: the knobs of the compressor.
    #[serde(default)]
    pub compression: hermes_config::CompressionSettings,

    /// `model.context_length` of config.yaml, for the configured model only.
    #[serde(default)]
    pub model_context_length: Option<u64>,

    /// `auxiliary.compression` (`provider:model`): the model that writes summaries.
    #[serde(default)]
    pub compression_model: Option<String>,

    /// `delegation` (`provider:model`): the model of sub-agents.
    #[serde(default)]
    pub delegation_model: Option<String>,

    /// `delegation.*` of config.yaml: the limits of sub-agents.
    #[serde(default)]
    pub delegation: hermes_config::DelegationSettings,

    /// Optional replacement for the **persisted** last user message (API-facing user text may differ).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persist_user_message: Option<String>,

    /// Max retries when the model emits unknown tool names.
    #[serde(default = "default_invalid_tool_call_max_retries")]
    pub invalid_tool_call_max_retries: u32,

    /// Max retries when tool call arguments are invalid JSON.
    #[serde(default = "default_invalid_tool_json_max_retries")]
    pub invalid_tool_json_max_retries: u32,

    /// Max retries when streaming assembles truncated tool arguments (`finish_reason=length` parity).
    #[serde(default = "default_truncated_tool_call_max_retries")]
    pub truncated_tool_call_max_retries: u32,

    /// Seconds of silence before the **first** (and only, until reset) "still waiting" activity
    /// notice while collecting a stream. Resets on every chunk. `0` disables all stream activity
    /// notices (including [`Self::stream_activity_stall_secs`]).
    #[serde(default = "default_stream_activity_interval_secs")]
    pub stream_activity_interval_secs: u64,

    /// After the first activity notice, if still no chunk for this many seconds, emit a second
    /// `"activity"` notice (likely stuck). `0` disables the second notice. Ignored when
    /// `stream_activity_interval_secs` is `0`.
    #[serde(default = "default_stream_activity_stall_secs")]
    pub stream_activity_stall_secs: u64,
}

/// No turn limit, as in the reference. A configured `max_turns` still applies.
fn default_max_turns() -> u32 {
    u32::MAX
}

fn default_model() -> String {
    "gpt-4o".to_string()
}

fn default_max_concurrent_delegates() -> u32 {
    1
}

fn default_urgent_stop_at() -> u32 {
    crate::urgent::DEFAULT_STOP_AT
}

fn default_urgent_warn_at() -> u32 {
    crate::urgent::DEFAULT_WARN_AT
}

fn default_memory_flush_interval() -> u32 {
    5
}

fn default_cost_guard_degrade_at_ratio() -> f64 {
    0.8
}

fn default_checkpoint_interval_turns() -> u32 {
    3
}

fn default_rollback_on_tool_error_threshold() -> u32 {
    3
}

fn default_memory_nudge_interval() -> u32 {
    10
}

fn default_skill_creation_nudge_interval() -> u32 {
    10
}

fn default_background_review_enabled() -> bool {
    true
}

fn default_background_review_metrics_enabled() -> bool {
    true
}

fn default_budget_caution_threshold() -> f64 {
    0.7
}

fn default_budget_warning_threshold() -> f64 {
    0.9
}

fn default_budget_pressure_enabled() -> bool {
    true
}

fn default_empty_content_max_retries() -> u32 {
    3
}

fn default_thinking_prefill_max_retries() -> u32 {
    2
}

fn default_preflight_context_compress() -> bool {
    true
}

fn default_compression_enabled() -> bool {
    true
}

fn default_compression_threshold_tokens() -> u64 {
    100_000
}

fn default_invalid_tool_call_max_retries() -> u32 {
    3
}

fn default_invalid_tool_json_max_retries() -> u32 {
    3
}

fn default_truncated_tool_call_max_retries() -> u32 {
    3
}

fn default_stream_activity_interval_secs() -> u64 {
    12
}

fn default_stream_activity_stall_secs() -> u64 {
    90
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_turns: default_max_turns(),
            budget: BudgetConfig::default(),
            model: default_model(),
            api_mode: ApiMode::default(),
            retry: RetryConfig::default(),
            system_prompt: None,
            personality: None,
            extra_body: None,
            stream: false,
            quiet_mode: false,
            temperature: None,
            max_tokens: None,
            max_concurrent_delegates: default_max_concurrent_delegates(),
            memory_flush_interval: default_memory_flush_interval(),
            session_id: None,
            hermes_home: None,
            honor_enabled: false,
            urgent_stop_at: crate::urgent::DEFAULT_STOP_AT,
            urgent_warn_at: crate::urgent::DEFAULT_WARN_AT,
            honor_lessons_dir: None,
            honor_observe: false,
            honor_journals: None,
            telegram_home_channel: None,
            session_topic: None,
            skip_memory: false,
            smart_model_routing: SmartModelRoutingConfig::default(),
            provider: None,
            platform: None,
            pass_session_id: false,
            runtime_providers: HashMap::new(),
            ephemeral_system_prompt: None,
            max_cost_usd: None,
            cost_guard_degrade_at_ratio: default_cost_guard_degrade_at_ratio(),
            cost_guard_degrade_model: None,
            prompt_cost_per_million_usd: None,
            completion_cost_per_million_usd: None,
            checkpoint_interval_turns: default_checkpoint_interval_turns(),
            rollback_on_tool_error_threshold: default_rollback_on_tool_error_threshold(),
            acp_command: None,
            acp_args: Vec::new(),
            memory_nudge_interval: default_memory_nudge_interval(),
            skill_creation_nudge_interval: default_skill_creation_nudge_interval(),
            background_review_enabled: default_background_review_enabled(),
            background_review_metrics_enabled: default_background_review_metrics_enabled(),
            stored_system_prompt: None,
            identity: Identity::Home,
            budget_caution_threshold: default_budget_caution_threshold(),
            budget_warning_threshold: default_budget_warning_threshold(),
            budget_pressure_enabled: default_budget_pressure_enabled(),
            empty_content_max_retries: default_empty_content_max_retries(),
            thinking_prefill_max_retries: default_thinking_prefill_max_retries(),
            preflight_context_compress: default_preflight_context_compress(),
            compression_enabled: default_compression_enabled(),
            compression_threshold_tokens: default_compression_threshold_tokens(),
            compression: Default::default(),
            model_context_length: None,
            compression_model: None,
            delegation_model: None,
            delegation: Default::default(),
            persist_user_message: None,
            hooks: Default::default(),
            invalid_tool_call_max_retries: default_invalid_tool_call_max_retries(),
            invalid_tool_json_max_retries: default_invalid_tool_json_max_retries(),
            truncated_tool_call_max_retries: default_truncated_tool_call_max_retries(),
            stream_activity_interval_secs: default_stream_activity_interval_secs(),
            stream_activity_stall_secs: default_stream_activity_stall_secs(),
        }
    }
}

// ---------------------------------------------------------------------------
// TurnMetrics
// ---------------------------------------------------------------------------

/// Timing and usage metrics for a single agent turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TurnMetrics {
    /// Wall-clock time spent waiting for the LLM API, in milliseconds.
    pub api_time_ms: u64,
    /// Wall-clock time spent executing tools, in milliseconds.
    pub tool_time_ms: u64,
    /// Token usage for this turn (if reported by the provider).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageStats>,
}

// ---------------------------------------------------------------------------
// Evolution counters (Python `_turns_since_memory` / `_iters_since_skill`)
// ---------------------------------------------------------------------------

/// Session-scoped counters for memory / skill nudges (mirrors Python `AIAgent` fields).
#[derive(Debug, Default)]
pub struct EvolutionCounters {
    pub turns_since_memory: u32,
    pub iters_since_skill: u32,
}

// ---------------------------------------------------------------------------
// AgentLoop
// ---------------------------------------------------------------------------

/// What `AgentCallbacks::on_tool_complete` gets about one finished call.
pub struct ToolDone<'a> {
    /// The id the model gave the call; the same id that `on_tool_start` got.
    pub call_id: &'a str,
    pub name: &'a str,
    pub output: &'a str,
    pub is_error: bool,
    /// From the start of this call to its result.
    pub elapsed: Duration,
}

/// Callbacks invoked during tool execution for progress reporting.
#[derive(Default)]
pub struct AgentCallbacks {
    /// Called when the LLM is "thinking" (reasoning tokens).
    pub on_thinking: Option<Box<dyn Fn(&str) + Send + Sync>>,
    /// Called when a tool call begins: call id, tool name, arguments.
    pub on_tool_start: Option<Box<dyn Fn(&str, &str, &Value) + Send + Sync>>,
    /// Called when a tool call finishes.
    pub on_tool_complete: Option<Box<dyn Fn(&ToolDone<'_>) + Send + Sync>>,
    /// Called for each stream delta.
    pub on_stream_delta: Option<Box<dyn Fn(&str) + Send + Sync>>,
    /// Called after each completed LLM step (full response assembled).
    pub on_step_complete: Option<Box<dyn Fn(u32) + Send + Sync>>,
    /// Called with each complete reply of the model, before its tool calls start.
    pub on_reply: Option<Box<dyn Fn(&Message) + Send + Sync>>,
    /// Called when background memory/skill review completes or fails.
    ///
    /// Payload is a user-friendly summary string suitable for direct UI output.
    pub background_review_callback: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    /// Called for lifecycle/status notices (context pressure, retries, etc.).
    ///
    /// The first argument is a category string (e.g. `"lifecycle"`, `"activity"`).
    pub status_callback: Option<Arc<dyn Fn(&str, &str) + Send + Sync>>,
}

/// Classify an API error for retry/failover decisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorClass {
    Retryable,
    RateLimit,
    ContextOverflow,
    Auth,
    Fatal,
}

/// What a compression pass of the loop did to the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompressStep {
    Compacted,
    NotCompacted,
    /// The user interrupted during the pass; the flag is still set.
    Interrupted,
}

fn classify_error(err: &str) -> ErrorClass {
    let lower = err.to_lowercase();
    // First: the token counts of these messages can hold "429" ("prompt is
    // too long: 142900 tokens"), which would make them a rate limit.
    if lower.contains("prompt is too long")
        || lower.contains("input is too long")
        || lower.contains("context length")
        || lower.contains("maximum context")
        || lower.contains("context_length_exceeded")
    {
        ErrorClass::ContextOverflow
    } else if let Some(status) = http_status(&lower) {
        // The status code decides, not the words of the body
        match status {
            429 => ErrorClass::RateLimit,
            408 | 500..=599 => ErrorClass::Retryable,
            401 | 403 => ErrorClass::Auth,
            _ if lower.contains("rate limit") || lower.contains("too many") => {
                ErrorClass::RateLimit
            }
            _ if lower.contains("token limit") => ErrorClass::ContextOverflow,
            _ => ErrorClass::Fatal,
        }
    } else if lower.contains("rate limit") || lower.contains("429") || lower.contains("too many") {
        ErrorClass::RateLimit
    } else if lower.contains("token limit") {
        ErrorClass::ContextOverflow
    } else if lower.contains("401")
        || lower.contains("403")
        || lower.contains("unauthorized")
        || lower.contains("authentication")
    {
        ErrorClass::Auth
    } else if lower.contains("500")
        || lower.contains("502")
        || lower.contains("503")
        || lower.contains("timeout")
        || lower.contains("connection")
        || lower.contains("overloaded")
    {
        ErrorClass::Retryable
    } else {
        ErrorClass::Fatal
    }
}

/// Status code that an error text names after "API error " or "HTTP ".
fn http_status(lower: &str) -> Option<u16> {
    ["api error ", "http "].iter().find_map(|marker| {
        let rest = &lower[lower.find(marker)? + marker.len()..];
        rest.get(..3)?.parse().ok()
    })
}

/// Class of a failed request: by the type of the error, then by its text.
fn classify_failure(error: &AgentError) -> ErrorClass {
    match error {
        AgentError::RateLimited { .. } => ErrorClass::RateLimit,
        AgentError::AuthFailed(_) => ErrorClass::Auth,
        AgentError::ContextTooLong => ErrorClass::ContextOverflow,
        // The words of the explanation must not make it a retry
        AgentError::Refused { .. } => ErrorClass::Fatal,
        // A broken connection or a server that stopped answering
        AgentError::Timeout(_) | AgentError::Io(_) => ErrorClass::Retryable,
        _ => classify_error(&error.to_string()),
    }
}

/// Longest wait that the server's Retry-After can ask for.
const RETRY_AFTER_CAP: Duration = Duration::from_secs(600);

/// Wait before the next try: the backoff, or the longer time that the server
/// asked for.
fn retry_delay(error: &AgentError, attempt: u32, base_ms: u64, max_ms: u64) -> Duration {
    let backoff = jittered_backoff(attempt, base_ms, max_ms);
    let asked = match error {
        AgentError::RateLimited { retry_after_secs } => *retry_after_secs,
        // `provider::status_error` puts the header at the end of the text
        AgentError::LlmApi(text) => text
            .rsplit_once("(retry-after: ")
            .and_then(|(_, rest)| rest.strip_suffix("s)")?.parse().ok()),
        _ => None,
    };
    asked.map_or(backoff, |secs| {
        backoff.max(Duration::from_secs(secs).min(RETRY_AFTER_CAP))
    })
}

/// Status line for an HTTP retry; the UI shows it, so it names the error.
fn retry_notice(delay: Duration, attempt: u32, max_retries: u32, err: &str) -> String {
    let err: String = err.chars().take(200).collect();
    format!(
        "LLM API retry in {}ms (attempt {}/{max_retries}): {err}",
        delay.as_millis(),
        attempt + 1
    )
}

/// Compute jittered exponential backoff delay.
fn jittered_backoff(attempt: u32, base_ms: u64, max_ms: u64) -> Duration {
    let exp = base_ms.saturating_mul(1u64 << attempt.min(10));
    let capped = exp.min(max_ms);
    let jitter = capped / 4;
    let delay = capped.saturating_sub(jitter / 2) + (rand_u64_range(0, jitter.max(1)));
    Duration::from_millis(delay)
}

fn rand_u64_range(min: u64, max: u64) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    std::time::SystemTime::now().hash(&mut hasher);
    std::thread::current().id().hash(&mut hasher);
    let h = hasher.finish();
    if max <= min {
        min
    } else {
        min + h % (max - min)
    }
}

/// Result of collecting one streaming completion (may end with user interrupt).
enum StreamCollectOutcome {
    Complete(LlmResponse),
    Interrupted(LlmResponse),
}

/// Text the consumer already saw from failed attempts of one stream request.
/// A retried attempt sends its text again from the start; [`Self::unseen`]
/// lets through only what the consumer has not seen yet, so no text is shown
/// twice. An attempt that says something else is shown whole after a break:
/// the screen never holds a mix of two attempts, and `text` is always the text
/// of one attempt.
#[derive(Default)]
struct ShownText {
    /// What the consumer has seen, as the text of one attempt.
    text: String,
    /// Bytes of `text` the current attempt has repeated so far.
    repeated: usize,
    /// The current attempt went past the repeated text: all its text is new
    /// from here.
    diverged: bool,
}

/// What the consumer saw of an answer and of its reasoning; the two repeat on
/// a retry independently.
#[derive(Default)]
struct ShownStream {
    answer: ShownText,
    reasoning: ShownText,
}

impl ShownStream {
    fn next_attempt(&mut self) {
        self.answer.next_attempt();
        self.reasoning.next_attempt();
    }
}

impl ShownText {
    fn next_attempt(&mut self) {
        self.repeated = 0;
        self.diverged = false;
    }

    /// What the consumer gets for `delta` of the current attempt; it counts as
    /// shown from now on.
    /// - the attempt repeats the shown text: nothing;
    /// - the attempt goes on past the shown text (or nothing was shown): the
    ///   rest of `delta`, a suffix of it;
    /// - the attempt leaves the shown text: "\n\n" and the whole text of this
    ///   attempt (the part already repeated and the rest of `delta`), and from
    ///   then on `text` holds only this attempt.
    fn unseen<'a>(&mut self, delta: &'a str) -> std::borrow::Cow<'a, str> {
        use std::borrow::Cow;
        if self.diverged {
            self.text.push_str(delta);
            return Cow::Borrowed(delta);
        }
        let same: usize = delta
            .chars()
            .zip(self.text[self.repeated..].chars())
            .take_while(|(new, old)| new == old)
            .map(|(c, _)| c.len_utf8())
            .sum();
        self.repeated += same;
        if same == delta.len() {
            return Cow::Borrowed("");
        }
        self.diverged = true;
        let fresh = &delta[same..];
        if self.repeated == self.text.len() {
            self.text.push_str(fresh);
            return Cow::Borrowed(fresh);
        }
        self.text.truncate(self.repeated);
        self.text.push_str(fresh);
        Cow::Owned(format!("\n\n{}", self.text))
    }
}

/// Sent after an answer that holds reasoning and nothing else (reference
/// `_CODEX_INCOMPLETE_NUDGE`): the same request again gets the same thoughts.
const THOUGHT_ONLY_NUDGE: &str = "[System: Your previous response contained only internal \
    reasoning and never produced a visible answer or tool call. Do not keep thinking. Produce \
    your final answer as plain text now (or make the tool call you were planning).]";

/// Sent after an answer that the output limit cut (reference
/// `_LENGTH_CONTINUATION_OUTPUT_LIMIT`).
const CONTINUE_CUT_ANSWER: &str = "[System: Your previous response was truncated by the output \
    length limit. Continue exactly where you left off. Do not restart or repeat prior text. \
    Finish the answer directly.]";

/// Whether the loop itself added this user message inside a turn.
pub fn is_loop_nudge(text: &str) -> bool {
    [
        THOUGHT_ONLY_NUDGE,
        CODEX_CONTINUE_USER_MESSAGE,
        CONTINUE_CUT_ANSWER,
    ]
    .contains(&text)
}

const MAX_CUT_ANSWER_CONTINUATIONS: u32 = 4;

/// Tools that only read: calls of these in one answer run side by side.
const PARALLEL_SAFE_TOOLS: &[&str] = &[
    "read_file",
    "search_files",
    "session_search",
    "skill_view",
    "skills_list",
    "vision_analyze",
    "web_extract",
    "web_search",
];

/// Stamp the message of this turn with the time it was sent. A message keeps
/// its first stamp, so the request start stays the same between turns.
pub fn stamp_turn_message(messages: &mut [Message]) {
    if let Some(m) = messages.iter_mut().rfind(|m| m.role == MessageRole::User) {
        m.sent_at.get_or_insert_with(|| {
            chrono::Local::now()
                .format("%a %Y-%m-%d %H:%M:%S %:z")
                .to_string()
        });
    }
}

/// Put into the text what the model reads only there: the send time of a user
/// message, and what came before an interrupted answer (unsigned, so no provider
/// replays it as a thought). `claude_like` models get a short note of the last step
/// instead of the raw thought: a conversation that still holds it can be declined again.
fn render_session_fields(messages: &mut [Message], claude_like: bool) {
    for i in 0..messages.len() {
        if let Some(sent_at) = messages[i].sent_at.take().filter(|s| !s.is_empty()) {
            if let Some(content) = messages[i].content.as_mut() {
                *content = format!("[{sent_at}] {content}");
            }
        }
        let unsigned_interrupted = messages[i].finish_reason.as_deref() == Some("interrupted")
            && messages[i].reasoning_signature.is_none();
        if !unsigned_interrupted {
            continue;
        }
        let Some(thought) = messages[i]
            .reasoning_content
            .take()
            .filter(|t| !t.trim().is_empty())
        else {
            continue;
        };
        let note = if claude_like {
            interrupted_step_note(&messages[..i])
        } else {
            format!(
                "[Reasoning before the interrupt]\n{}\n[End of reasoning]\n",
                thought.trim()
            )
        };
        let text = messages[i].content.take().unwrap_or_default();
        messages[i].content = Some(format!("{note}{text}"));
    }
}

/// What the turn did last, before its answer was interrupted, taken from its own tool
/// calls and never from the private thought.
fn interrupted_step_note(turn_so_far: &[Message]) -> String {
    let last_call = turn_so_far
        .iter()
        .rev()
        .take_while(|m| m.role != MessageRole::User)
        .find_map(|m| m.tool_calls.as_ref()?.last());
    match last_call {
        Some(call) => format!(
            "[Before the interrupt: {} {}]\n",
            call.function.name,
            tool_call_log_text(call)
        ),
        None => "[The answer was interrupted before it had any text]\n".to_string(),
    }
}

/// Drop the nudges once the model has answered: they are not part of the chat.
fn remove_thought_nudges(messages: &mut Vec<Message>) {
    messages.retain(|m| {
        m.role != MessageRole::User || m.content.as_deref() != Some(THOUGHT_ONLY_NUDGE)
    });
}

/// Join the pieces of a continued answer into one message and drop the requests
/// to continue.
fn join_continued_answer(messages: &mut Vec<Message>) {
    while matches!(messages.as_slice(), [.., part, ask, rest]
        if part.role == MessageRole::Assistant
            && rest.role == MessageRole::Assistant
            && ask.content.as_deref() == Some(CONTINUE_CUT_ANSWER))
    {
        let Some(rest) = messages.pop() else { break };
        messages.pop();
        let Some(part) = messages.last_mut() else {
            break;
        };
        let mut text = part.content.take().unwrap_or_default();
        text.push_str(rest.content.as_deref().unwrap_or(""));
        part.content = Some(text);
        part.finish_reason = rest.finish_reason;
    }
}

/// Tools a planning-mode turn must not run: they write files, send data out,
/// change the home or schedule work, or hand work to a child agent (a child
/// gets every tool of its parent). The terminal stays allowed, but a block with
/// `read_only_commands` runs its commands under a kernel write ban (see
/// `hermes_core::read_only`). The tool schemas of the request are not
/// filtered: they are the first part of the cached prompt prefix and a changed
/// list drops the cache.
pub const PLANNING_BLOCKED_TOOLS: &[&str] = &[
    "write_file",
    "patch",
    "skill_manage",
    "delegate_task",
    "send_message",
    "cronjob",
    "ha_call_service",
    "memory",
];

/// Tools that a turn must refuse to run, and the mode that named them.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolBlock {
    /// Mode shown to the model, e.g. "plan".
    pub mode: String,
    pub tools: Vec<String>,
    /// Commands that the tools of this turn start (terminal, execute_code,
    /// process_registry) cannot write files: the kernel refuses it.
    pub read_only_commands: bool,
    /// A mode that opens a short list of tools and refuses all others.
    pub only: Option<OpenTools>,
}

/// The tools that a mode leaves open; the write tools only for one file.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OpenTools {
    pub tools: Vec<String>,
    pub writable_file: std::path::PathBuf,
}

impl ToolBlock {
    /// The tool result text for a blocked call, `None` when `tool` may run.
    pub fn refusal(&self, tool: &str) -> Option<String> {
        let listed = self.tools.iter().any(|blocked| blocked == tool);
        let closed = self
            .only
            .as_ref()
            .is_some_and(|open| !open.tools.iter().any(|name| name == tool));
        (listed || closed).then(|| format!("{tool} is not available in {} mode", self.mode))
    }
}

/// Keeps a [`ToolBlock`] on its [`AgentLoop`] until dropped. It owns a clone of
/// the loop's slot, so the caller can hold it across `run_stream(..).await`.
/// A second block replaces the first; dropping any guard clears the slot.
#[must_use = "the block ends when the guard is dropped"]
pub struct ToolBlockGuard {
    slot: Arc<Mutex<Option<ToolBlock>>>,
}

impl Drop for ToolBlockGuard {
    fn drop(&mut self) {
        // A poisoned lock still holds the data: the block must end anyway.
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// The main agent loop.
///
/// Owns the configuration, a tool registry, and an LLM provider.
/// Call `run()` or `run_stream()` to begin an autonomous loop.
pub struct AgentLoop {
    pub config: AgentConfig,
    pub tool_registry: Arc<ToolRegistry>,
    pub llm_provider: Arc<dyn LlmProvider>,
    pub interrupt: InterruptController,
    /// Optional memory manager for prefetch/sync/tool routing.
    pub memory_manager: Option<Arc<std::sync::Mutex<MemoryManager>>>,
    /// Optional plugin manager for lifecycle hooks.
    pub plugin_manager: Option<Arc<std::sync::Mutex<PluginManager>>>,
    /// Callbacks for progress reporting.
    pub callbacks: Arc<AgentCallbacks>,
    /// Sub-agent delegation depth (0 = root).
    pub delegate_depth: u32,
    /// Primary LLM credential pool (Python `primary["credential_pool"]` / runtime pool).
    pub primary_credential_pool: Option<Arc<CredentialPool>>,
    /// Memory/skill nudge counters (persist for the lifetime of this `AgentLoop`).
    pub evolution_counters: Arc<Mutex<EvolutionCounters>>,
    /// Backoff window for oauth refresh failures (avoid hammering token endpoints every turn).
    oauth_refresh_backoff: Arc<Mutex<HashMap<String, Instant>>>,
    /// Optional in-process sub-agent orchestrator. When set, `delegate_task`
    /// tool calls are executed by the orchestrator (spawn/timeout/cancel/
    /// lineage) instead of simply returning a signal envelope.
    sub_agent_orchestrator: Option<Arc<crate::sub_agent_orchestrator::SubAgentOrchestrator>>,
    /// Mid-run `/steer` buffer (Python `AIAgent._pending_steer`).
    pending_steer: Arc<Mutex<Option<String>>>,
    /// Token-based context compressor, built on first use. It lives here and
    /// not in `run()` because its summary state, cooldown and last prompt
    /// size must survive between runs of the same session.
    token_compressor: Arc<tokio::sync::Mutex<Option<crate::compression::ContextCompressor>>>,
    /// Client for the summary call. `None` = a client over `llm_provider`.
    auxiliary_client: Option<Arc<hermes_intelligence::auxiliary::AuxiliaryClient>>,
    /// System prompt built on the first request of the session and reused after
    /// that (Python `_cached_system_prompt`): Anthropic caches by byte prefix, so
    /// the text must not move between turns.
    session_system_prompt: Arc<Mutex<Option<CachedSystemPrompt>>>,
    /// Usage of the requests of this loop: the last one (its prompt size is the
    /// size of the context the status line shows) and the sum of all.
    pub(crate) usage_ledger: Arc<Mutex<UsageLedger>>,
    /// Tools refused for the turn that holds the [`ToolBlockGuard`] (planning mode).
    pub(crate) tool_block: Arc<Mutex<Option<ToolBlock>>>,
    /// The block slot of the parent loop: its write ban holds in this child too.
    pub(crate) parent_tool_block: Arc<Mutex<Option<ToolBlock>>>,
    /// Files of the current turn, kept for `/rollback`. Shared with the children.
    pub(crate) checkpoints: Arc<Mutex<Option<Arc<Checkpoints>>>>,
    /// The chat session; without it `config.session_id` (a sub-agent has one).
    pub(crate) session: Arc<Mutex<Option<String>>>,
    /// The history of the running turn, see [`AgentLoop::watch_history`].
    history: tokio::sync::watch::Sender<Vec<Message>>,
    /// Honor runtime, built on first use; `None` inside while the feature is off.
    pub(crate) honor: Arc<std::sync::OnceLock<Option<Arc<crate::honor_runtime::HonorRuntime>>>>,
    /// The caller says that the next turn starts with text that the owner typed (a key press
    /// or a message of an authorized chat sender). Consumed when the turn starts.
    pub(crate) owner_typed: Arc<std::sync::atomic::AtomicBool>,
    /// The watch of the 5-hour window: the stop at the limit and its mode.
    pub(crate) urgent: Arc<crate::urgent::UrgentGuard>,
    /// The fallback that asks the account for the window when the provider has no header.
    pub(crate) window_probe: Option<WindowProbe>,
}

/// Asks the account how much of the window is left. It never fails a turn: no answer is `None`.
pub type WindowProbe = Arc<
    dyn Fn() -> futures::future::BoxFuture<'static, Option<hermes_core::SubscriptionWindow>>
        + Send
        + Sync,
>;
#[derive(Debug, Default)]
pub(crate) struct UsageLedger {
    last: Option<UsageStats>,
    pub(crate) session: Option<UsageStats>,
    timing: Option<RequestTiming>,
    /// Text of the last reply that had any: a run that ends in an error keeps no messages.
    pub(crate) reply: Option<String>,
}

/// How long the model requests of a loop took, each from the send to the last
/// chunk of the answer. Kept apart from `UsageStats` because that struct goes to
/// files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestTiming {
    /// Requests that answered with usage numbers.
    pub count: u32,
    /// Sum of the time of those requests.
    pub total: Duration,
    /// Time of the last one.
    pub last: Duration,
    /// When the last one ended.
    pub last_ended: Instant,
}

impl RequestTiming {
    /// Mean time of a request.
    pub fn mean(&self) -> Duration {
        self.total / self.count.max(1)
    }
}

/// What a cached system prompt was built for; a different key means a rebuild.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SystemPromptKey {
    session_id: Option<String>,
    model: String,
    /// Sorted: the tool set, not the order it was handed over in.
    tool_names: Vec<String>,
}

struct CachedSystemPrompt {
    key: SystemPromptKey,
    prompt: String,
}

#[derive(Debug, Clone)]
struct TurnRuntimeRoute {
    model: String,
    provider: Option<String>,
    base_url: Option<String>,
    api_key_env: Option<String>,
    api_mode: Option<ApiMode>,
    command: Option<String>,
    args: Vec<String>,
    credential_pool: Option<Arc<CredentialPool>>,
    /// When true (default), merge with [`AgentLoop::primary_credential_pool`] if route pool is unset.
    credential_pool_fallback: bool,
    route_label: Option<String>,
    routing_reason: Option<String>,
    signature: TurnRouteSignature,
}

/// The folder where a command without `workdir` runs.
pub(crate) fn working_folder() -> std::path::PathBuf {
    std::env::var("TERMINAL_CWD")
        .ok()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
        })
}

/// The block of a system prompt that names the working folder.
fn working_directory_block(folder: &std::path::Path) -> String {
    format!(
        "## Working directory\n{}\nA command and a relative path start in this folder. Use this exact path for the project unless the task names another one.",
        folder.display()
    )
}

impl AgentLoop {
    /// Populate [`AgentConfig::stored_system_prompt`] from SQLite (`sessions.system_prompt`) for session continuation.
    ///
    /// Call before [`AgentLoop::run`] when resuming a gateway/CLI session so Anthropic prefix cache matches Python.
    pub fn hydrate_stored_system_prompt_from_hermes_home(
        config: &mut AgentConfig,
        hermes_home: &std::path::Path,
    ) -> Result<(), AgentError> {
        let Some(ref sid) = config.session_id else {
            return Ok(());
        };
        if sid.trim().is_empty() {
            return Ok(());
        }
        let sp = crate::session_persistence::SessionPersistence::new(hermes_home);
        sp.ensure_db()?;
        if let Some(prompt) = sp.get_system_prompt(sid)? {
            config.stored_system_prompt = Some(prompt);
        }
        Ok(())
    }

    /// Build [`AgentResult`] messages for return / persistence (applies `persist_user_message` override).
    fn messages_for_persisted_result(
        &self,
        ctx: &ContextManager,
        persist_user_idx: Option<usize>,
    ) -> Vec<Message> {
        let mut msgs = ctx.get_messages().to_vec();
        if let (Some(idx), Some(override_text)) = (
            persist_user_idx,
            self.config.persist_user_message.as_deref(),
        ) {
            if let Some(msg) = msgs.get_mut(idx) {
                if msg.role == MessageRole::User {
                    msg.content = Some(override_text.to_string());
                }
            }
        }
        // An interrupt can leave a nudge in the context.
        remove_thought_nudges(&mut msgs);
        msgs
    }

    /// Why a final answer is not complete. `None` for a complete one.
    fn unfinished_answer_reason(&self, answer: &Message, cut: bool) -> Option<String> {
        if Self::assistant_visible_text_after_think_blocks(answer) {
            cut.then(|| {
                format!("Response remained truncated after {MAX_CUT_ANSWER_CONTINUATIONS} continuation attempts")
            })
        } else if Self::assistant_has_reasoning(answer) {
            Some(format!(
                "The model returned only reasoning and no answer after {} retries",
                self.config.thinking_prefill_max_retries
            ))
        } else {
            cut.then(|| "The output limit was reached before any answer text".to_string())
        }
    }

    /// End a turn that has its final answer: pick the text to show, join a
    /// continued answer and name the reason when the answer is not complete.
    fn settle_final_answer(
        &self,
        ctx: &mut ContextManager,
        answer: &Message,
        cut: bool,
        last_content_with_tools: &mut Option<String>,
    ) -> Option<String> {
        let mut earlier_text_used = false;
        if !Self::assistant_visible_text_after_think_blocks(answer) {
            if let Some(fallback) = last_content_with_tools.take() {
                if let Some(last) = ctx.get_messages_mut().last_mut() {
                    if last.role == MessageRole::Assistant {
                        last.content = Some(fallback);
                        earlier_text_used = true;
                    }
                }
            }
        }
        let error = if earlier_text_used {
            None
        } else {
            self.unfinished_answer_reason(answer, cut)
        };
        let messages = ctx.get_messages_mut();
        join_continued_answer(messages);
        // An assistant message with no text and no call is not a valid history entry.
        if error.is_some()
            && messages.last().is_some_and(|m| {
                m.role == MessageRole::Assistant
                    && m.tool_calls.is_none()
                    && m.content.as_deref().is_none_or(|c| c.trim().is_empty())
            })
        {
            messages.pop();
        }
        error
    }

    /// The error for an interrupt that stopped a request: takes the pending
    /// interrupt, so no stale flag ends the next turn.
    fn take_interrupt_error(&self) -> AgentError {
        AgentError::Interrupted {
            message: self.interrupt.take_interrupt_graceful().flatten(),
        }
    }

    /// Keep the private thought of an interrupted answer on disk, for a human: a request to
    /// a Claude model does not hold it.
    fn save_interrupted_thought(&self, thought: &str) {
        let session = self.logged_session();
        if session.is_empty() {
            return;
        }
        let home = match self.config.hermes_home.as_deref() {
            Some(home) => std::path::PathBuf::from(home),
            None => hermes_config::hermes_home(),
        };
        let path = home
            .join("interrupted")
            .join(format!("{}.md", session.replace('/', "_")));
        let entry = format!(
            "## {}\n\n{thought}\n\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S %:z")
        );
        if let Err(error) = hermes_core::private_file::append_private(&path, entry.as_bytes()) {
            tracing::warn!(session = %session, file = %path.display(), %error, "the thought of the interrupted answer was not saved");
        }
    }

    /// The outcome of a stream that an interrupt stopped. The tool calls are
    /// dropped: the tools never run, so no result follows them, and a call cut
    /// off in the middle has no valid arguments.
    fn interrupted_stream_outcome(
        content: &str,
        reasoning_content: &str,
        usage: Option<UsageStats>,
        model: &str,
    ) -> StreamCollectOutcome {
        let mut message = Self::assemble_stream_assistant_message(content, reasoning_content, &[]);
        message.finish_reason = Some("interrupted".to_string());
        StreamCollectOutcome::Interrupted(LlmResponse {
            message,
            usage,
            model: model.to_string(),
            finish_reason: Some("interrupted".to_string()),
        })
    }

    fn graceful_interrupt_result(
        &self,
        ctx: &ContextManager,
        total_turns: u32,
        tool_errors: &[hermes_core::ToolErrorRecord],
        accumulated_usage: Option<UsageStats>,
        session_cost_usd: f64,
        session_started_hooks_fired: bool,
        persist_user_idx: Option<usize>,
    ) -> AgentResult {
        self.finalize_agent_result(
            ctx,
            total_turns,
            tool_errors,
            accumulated_usage,
            session_cost_usd,
            session_started_hooks_fired,
            persist_user_idx,
            false,
            true,
        )
    }

    fn should_emit_session_reset_hook(messages: &[Message]) -> bool {
        messages
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::User)
            .and_then(|m| m.content.as_deref())
            .map(|content| {
                let trimmed = content.trim();
                matches!(trimmed, "/reset" | "/new")
            })
            .unwrap_or(false)
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_agent_result(
        &self,
        ctx: &ContextManager,
        total_turns: u32,
        tool_errors: &[hermes_core::ToolErrorRecord],
        accumulated_usage: Option<UsageStats>,
        session_cost_usd: f64,
        session_started_hooks_fired: bool,
        persist_user_idx: Option<usize>,
        finished_naturally: bool,
        interrupted: bool,
    ) -> AgentResult {
        let messages = ctx.get_messages();
        let end_ctx = serde_json::json!({
            "session_id": self.config.session_id,
            "turns": total_turns,
            "finished_naturally": finished_naturally,
            "interrupted": interrupted,
            "session_started_hooks_fired": session_started_hooks_fired,
        });
        let _ = self.invoke_hook(HookType::OnSessionEnd, &end_ctx);
        if Self::should_emit_session_reset_hook(messages) {
            let reset_ctx = serde_json::json!({
                "session_id": self.config.session_id,
                "turns": total_turns,
                "source": "user_command",
            });
            let _ = self.invoke_hook(HookType::OnSessionReset, &reset_ctx);
        }
        self.memory_on_session_end(messages);
        let finalize_ctx = serde_json::json!({
            "session_id": self.config.session_id,
            "turns": total_turns,
            "tool_errors": tool_errors.len(),
            "session_cost_usd": session_cost_usd,
        });
        let _ = self.invoke_hook(HookType::OnSessionFinalize, &finalize_ctx);
        AgentResult {
            messages: self.messages_for_persisted_result(ctx, persist_user_idx),
            finished_naturally,
            error: None,
            total_turns,
            tool_errors: tool_errors.to_vec(),
            usage: accumulated_usage,
            interrupted,
            session_cost_usd: Some(session_cost_usd),
            session_started_hooks_fired,
        }
    }

    /// Create a new agent loop.
    pub fn new(
        config: AgentConfig,
        tool_registry: Arc<ToolRegistry>,
        llm_provider: Arc<dyn LlmProvider>,
    ) -> Self {
        let urgent = Arc::new(crate::urgent::UrgentGuard::new(
            config.urgent_stop_at,
            config.urgent_warn_at,
        ));
        Self {
            config,
            tool_registry,
            llm_provider,
            interrupt: InterruptController::new(),
            memory_manager: None,
            plugin_manager: None,
            callbacks: Arc::new(AgentCallbacks::default()),
            delegate_depth: 0,
            primary_credential_pool: None,
            evolution_counters: Arc::new(Mutex::new(EvolutionCounters::default())),
            oauth_refresh_backoff: Arc::new(Mutex::new(HashMap::new())),
            sub_agent_orchestrator: None,
            pending_steer: Arc::new(Mutex::new(None)),
            token_compressor: Arc::new(tokio::sync::Mutex::new(None)),
            auxiliary_client: None,
            session_system_prompt: Arc::new(Mutex::new(None)),
            usage_ledger: Arc::new(Mutex::new(UsageLedger::default())),
            tool_block: Arc::new(Mutex::new(None)),
            parent_tool_block: Arc::new(Mutex::new(None)),
            checkpoints: Arc::default(),
            session: Arc::default(),
            history: tokio::sync::watch::channel(Vec::new()).0,
            honor: Arc::default(),
            owner_typed: Arc::default(),
            urgent,
            window_probe: None,
        }
    }

    /// Create a new agent loop with a shared interrupt controller.
    pub fn with_interrupt(
        config: AgentConfig,
        tool_registry: Arc<ToolRegistry>,
        llm_provider: Arc<dyn LlmProvider>,
        interrupt: InterruptController,
    ) -> Self {
        let urgent = Arc::new(crate::urgent::UrgentGuard::new(
            config.urgent_stop_at,
            config.urgent_warn_at,
        ));
        Self {
            config,
            tool_registry,
            llm_provider,
            interrupt,
            memory_manager: None,
            plugin_manager: None,
            callbacks: Arc::new(AgentCallbacks::default()),
            delegate_depth: 0,
            primary_credential_pool: None,
            evolution_counters: Arc::new(Mutex::new(EvolutionCounters::default())),
            oauth_refresh_backoff: Arc::new(Mutex::new(HashMap::new())),
            sub_agent_orchestrator: None,
            pending_steer: Arc::new(Mutex::new(None)),
            token_compressor: Arc::new(tokio::sync::Mutex::new(None)),
            auxiliary_client: None,
            session_system_prompt: Arc::new(Mutex::new(None)),
            usage_ledger: Arc::new(Mutex::new(UsageLedger::default())),
            tool_block: Arc::new(Mutex::new(None)),
            parent_tool_block: Arc::new(Mutex::new(None)),
            checkpoints: Arc::default(),
            session: Arc::default(),
            history: tokio::sync::watch::channel(Vec::new()).0,
            honor: Arc::default(),
            owner_typed: Arc::default(),
            urgent,
            window_probe: None,
        }
    }

    /// The honor runtime; `None` while `honor_enabled` is off or the store cannot be read.
    fn honor(&self) -> Option<&Arc<crate::honor_runtime::HonorRuntime>> {
        if !self.config.honor_enabled {
            return None;
        }
        self.honor
            .get_or_init(|| {
                let home = self
                    .config
                    .hermes_home
                    .as_ref()
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(hermes_config::hermes_home);
                let effort = self
                    .config
                    .extra_body
                    .as_ref()
                    .and_then(|body| body.get("reasoning_effort"))
                    .and_then(Value::as_str);
                crate::honor_runtime::HonorRuntime::open(
                    true,
                    home,
                    self.config
                        .honor_journals
                        .as_ref()
                        .map(std::path::PathBuf::from),
                    crate::honor::Effort::from_sent(effort),
                )
                .map(|runtime| {
                    Arc::new(runtime.with_lessons(
                        self.config.honor_lessons_dir.as_deref(),
                        self.config.honor_observe,
                    ))
                })
            })
            .as_ref()
    }

    /// A closed honor step still lets `write_file` and `patch` write inside the lessons folder,
    /// else the debt of a lesson could never be paid. Any other block and any other path stays
    /// refused.
    fn lesson_write_allowed(&self, block: Option<&ToolBlock>, tool: &str, args: &str) -> bool {
        if block.is_none_or(|block| block.mode != crate::honor_runtime::honor_block().mode) {
            return false;
        }
        if !matches!(tool, "write_file" | "patch") {
            return false;
        }
        let Some(honor) = self.honor() else {
            return false;
        };
        let Ok(Value::Object(params)) = serde_json::from_str::<Value>(args) else {
            return false;
        };
        params
            .get("path")
            .and_then(Value::as_str)
            .is_some_and(|path| crate::honor_lessons::path_inside(honor.lessons_dir(), path))
    }

    /// The session of the honor facts; empty means no facts.
    fn honor_session(&self) -> String {
        self.logged_session()
    }

    /// Records the new message of the owner and returns the text of the crossed steps.
    fn honor_start(&self, user_text: Option<&str>) -> Option<String> {
        let owner_typed = self
            .owner_typed
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        let honor = self.honor()?;
        let session = self.honor_session();
        if session.is_empty() || self.config.quiet_mode && !session.contains("::") {
            return None;
        }
        // Bans are read only from text that the caller marked as typed by the owner
        // (`set_owner_typed`); cron, HTTP, ACP, goal steps and child reports never are.
        let typed = owner_typed.then_some(user_text).flatten().filter(|text| {
            !self.config.quiet_mode
                && self.delegate_depth == 0
                && !session.contains("::")
                && !crate::honor_rules::is_machine_text(text)
        });
        honor.start_turn(&session, typed)
    }

    /// Mark the next turn as started by text that the owner typed. The mark is used once.
    pub fn set_owner_typed(&self, typed: bool) {
        self.owner_typed
            .store(typed, std::sync::atomic::Ordering::SeqCst);
    }

    /// A tool result. At the last negative step the turn ends and the goal is paused.
    fn honor_tool_result(&self, name: &str, args: &str, result: &ToolResult) {
        let Some(honor) = self.honor() else { return };
        let session = self.honor_session();
        if session.is_empty() {
            return;
        }
        let outcome = crate::honor_rules::classify(
            name,
            &result.content,
            result.is_error,
            is_cancelled_tool_result(result),
        );
        let obs = crate::honor_rules::ToolObservation {
            tool: name,
            args,
            content: &result.content,
            outcome,
        };
        if honor.observe_tool(&session, &obs) {
            self.interrupt.interrupt(None);
        }
    }

    /// A lesson that is close to this call goes to the end of its result, once per lesson and
    /// session. An error result stays as it is.
    fn honor_lesson_reminder(&self, name: &str, args: &str, result: &mut ToolResult) {
        if result.is_error {
            return;
        }
        let Some(honor) = self.honor() else { return };
        let session = self.honor_session();
        if session.is_empty() {
            return;
        }
        if let Some(text) = honor.lesson_reminder(&session, name, args) {
            result.content.push_str("\n\n");
            result.content.push_str(&text);
        }
    }

    fn honor_end_turn(&self) {
        if let Some(honor) = self.honor() {
            let session = self.honor_session();
            honor.end_turn(&session);
        }
    }

    /// Whether honor is on for this loop.
    pub fn honor_enabled(&self) -> bool {
        self.config.honor_enabled
    }

    /// Whether honor paused the goal of this chat. The terminal front end reads it after a turn.
    pub fn honor_goal_paused(&self) -> bool {
        let Some(honor) = self.honor() else {
            return false;
        };
        crate::honor_runtime::goal_paused(honor.home(), &self.honor_session()).unwrap_or(false)
    }

    /// The owner resumes the goal that honor paused. Needs the owner proof.
    pub fn honor_owner_resumes_goal(&self, proof: &crate::honor_rules::OwnerProof) -> bool {
        let Some(honor) = self.honor() else {
            return false;
        };
        let session = self.honor_session();
        let done = crate::honor_runtime::owner_resumes_goal(proof, honor.home(), &session).is_ok();
        honor.drop_gate(&session);
        done
    }

    /// An explicit command of the owner: `points` is the whole weight of one new fact.
    /// Returns the weight, `None` while the feature is off.
    pub fn honor_owner_verdict(
        &self,
        proof: &crate::honor_rules::OwnerProof,
        points: i32,
    ) -> Option<i32> {
        let session = self.honor_session();
        Some(self.honor()?.owner_command(proof, &session, points))
    }

    /// Open debts, recorded lessons and the number of repeats of this session.
    pub fn honor_study(
        &self,
    ) -> Option<(
        Vec<crate::honor_lessons::Debt>,
        Vec<crate::honor_lessons::Debt>,
        usize,
    )> {
        Some(self.honor()?.study(&self.honor_session()))
    }

    /// The last recorded lesson of this session with its "Right:" line, for the quiz.
    pub fn honor_quiz_pick(&self) -> Option<(crate::honor_lessons::Debt, String)> {
        self.honor()?.quiz_pick(&self.honor_session())
    }

    /// The folder of the lessons.
    pub fn honor_lessons_dir(&self) -> Option<std::path::PathBuf> {
        Some(self.honor()?.lessons_dir().to_path_buf())
    }

    /// A check that the owner ran himself: its command, the text it printed and whether it
    /// failed. Returns the weight that it earned (0 when nothing), `None` while the feature is
    /// off.
    pub fn honor_owner_check(
        &self,
        proof: &crate::honor_rules::OwnerProof,
        command: &str,
        content: &str,
        failed: bool,
    ) -> Option<i32> {
        let session = self.honor_session();
        if session.is_empty() {
            return None;
        }
        Some(
            self.honor()?
                .owner_check(proof, &session, command, content, failed),
        )
    }

    /// The session score for the indicator; `None` while the feature is off or has no data.
    pub fn honor_session_score(&self) -> Option<i32> {
        let session = self.honor_session();
        self.honor()?.session_score(&session)
    }

    /// The long-term score and the session score for the indicator, from one read.
    pub fn honor_marks(&self) -> Option<(i32, Option<i32>)> {
        let summary = self.honor_summary()?;
        Some((summary.session, summary.starting))
    }

    /// The numbers that `/honor` shows.
    pub fn honor_summary(&self) -> Option<crate::honor_runtime::HonorSummary> {
        let session = self.honor_session();
        self.honor()?.summary(&session)
    }

    /// A changed reasoning effort goes to the honor history. A no-op while the feature is off.
    pub fn honor_effort_changed(
        &self,
        from: Option<&str>,
        to: Option<&str>,
        reason: crate::honor_store::EffortChangeReason,
    ) {
        if let Some(honor) = self.honor() {
            honor.record_effort_change(from, to, reason);
        }
    }

    pub fn provider(&self) -> &dyn LlmProvider {
        self.llm_provider.as_ref()
    }

    /// Attach an in-process sub-agent orchestrator. When set, `delegate_task`
    /// tool calls are actually executed by the orchestrator instead of just
    /// returning a signal envelope. See
    /// [`crate::sub_agent_orchestrator::SubAgentOrchestrator`].
    pub fn with_sub_agent_orchestrator(
        mut self,
        orchestrator: Arc<crate::sub_agent_orchestrator::SubAgentOrchestrator>,
    ) -> Self {
        self.sub_agent_orchestrator = Some(orchestrator);
        self
    }

    /// The attached sub-agent orchestrator, if any (the TUI kill keys).
    pub fn sub_agent_orchestrator(
        &self,
    ) -> Option<&Arc<crate::sub_agent_orchestrator::SubAgentOrchestrator>> {
        self.sub_agent_orchestrator.as_ref()
    }

    /// Refuse the tools of `block` for every tool batch until the returned
    /// guard is dropped. The guard owns its handle, so it can live across
    /// `run_stream(..).await` and it ends the block on error and interrupt too.
    pub fn block_tools(&self, block: ToolBlock) -> ToolBlockGuard {
        *self.tool_block.lock().unwrap_or_else(|e| e.into_inner()) = Some(block);
        ToolBlockGuard {
            slot: self.tool_block.clone(),
        }
    }

    /// The block that is active now, copied for one tool batch. The write ban
    /// of the parent (`/plan` while this child runs) comes first.
    fn active_tool_block(&self) -> Option<ToolBlock> {
        // The mode of the limit stop is the strictest: it replaces every other block.
        if let Some(urgent) = self.urgent.block() {
            return Some(urgent);
        }
        let read = |slot: &Mutex<Option<ToolBlock>>| {
            slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
        };
        let chosen = read(&self.parent_tool_block)
            .filter(|block| block.read_only_commands)
            .or_else(|| read(&self.tool_block));
        match (chosen, self.honor_tool_block()) {
            // A planning block already refuses the writes; another block takes the honor tools
            // too, so that it cannot hide the honor block.
            (Some(mut block), Some(honor)) => {
                if !block.read_only_commands {
                    for tool in honor.tools {
                        if !block.tools.contains(&tool) {
                            block.tools.push(tool);
                        }
                    }
                }
                Some(block)
            }
            (Some(block), None) => Some(block),
            (None, honor) => honor,
        }
    }

    /// The block of a negative honor step; the planning block of the turn always comes first.
    /// A sub-agent session extends the session of its parent (`parent::child`), so a child
    /// obeys the block of the root session for its whole life.
    fn honor_tool_block(&self) -> Option<ToolBlock> {
        let honor = self.honor()?;
        let session = self.honor_session();
        if session.is_empty() {
            return None;
        }
        let root = session.split("::").next().unwrap_or(&session);
        (honor.writes_closed(&session) || (root != session && honor.writes_closed(root)))
            .then(crate::honor_runtime::honor_block)
    }

    /// The chat session of the turns from now on; tools keep their state per session.
    pub fn set_session(&self, session: &str) {
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(session.to_string());
    }

    /// The history after each step of the turns from now on. Every tool call in it has its
    /// result, so it can be saved and sent again when the turn fails later.
    pub fn watch_history(&self) -> tokio::sync::watch::Receiver<Vec<Message>> {
        self.history.subscribe()
    }

    fn publish_history(&self, ctx: &ContextManager, persist_user_idx: Option<usize>) {
        // Nobody watches a sub-agent: no copy of its history then.
        if self.history.receiver_count() > 0 {
            self.history
                .send_replace(self.messages_for_persisted_result(ctx, persist_user_idx));
        }
    }

    /// The name of the chat in the log.
    pub fn logged_session(&self) -> String {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .or_else(|| self.config.session_id.clone())
            .unwrap_or_default()
    }

    /// Writes the start of `turn` and how it ended into the log.
    async fn logged_turn(
        &self,
        messages: usize,
        user_message: String,
        turn: impl std::future::Future<Output = Result<AgentResult, AgentError>> + Send,
    ) -> Result<AgentResult, AgentError> {
        let session = self.logged_session();
        let started = Instant::now();
        tracing::info!(
            session = %session,
            model = %self.extract_provider_and_model(&self.config.model).1,
            messages,
            "turn started"
        );
        // The log holds each text whole and as it is: nothing is cut or redacted.
        tracing::info!(session = %session, text = %user_message, "user message");
        let result = turn.await;
        self.honor_end_turn();
        self.urgent.end_turn();
        let ms = started.elapsed().as_millis() as u64;
        match &result {
            Ok(done) => tracing::info!(
                session = %session,
                requests = done.total_turns,
                finished = done.finished_naturally,
                interrupted = done.interrupted,
                tool_errors = done.tool_errors.len(),
                ms,
                "turn ended"
            ),
            // The failed request wrote the whole error already, with its request id.
            Err(_) => tracing::warn!(session = %session, ms, "turn failed"),
        }
        result
    }

    /// The model name of a response as the log shows it: without the provider of the configured
    /// model. A server answers with a bare id, and that id can have a `:` of its own.
    fn logged_model<'a>(&self, model: &'a str) -> &'a str {
        let (provider, _) = self.extract_provider_and_model(&self.config.model);
        model
            .strip_prefix(provider.as_str())
            .and_then(|rest| rest.strip_prefix(':'))
            .unwrap_or(model)
    }

    fn log_response(&self, response: &LlmResponse, elapsed: Duration) {
        let usage = response.usage.clone().unwrap_or_default();
        tracing::info!(
            session = %self.logged_session(),
            model = %self.logged_model(&response.model),
            finish_reason = response.finish_reason.as_deref().unwrap_or("none"),
            input_tokens = usage.prompt_tokens,
            output_tokens = usage.completion_tokens,
            cached_tokens = usage.cache_read_tokens,
            ms = elapsed.as_millis() as u64,
            reasoning = %response.message.reasoning_content.as_deref().unwrap_or_default(),
            text = %response.message.content.as_deref().unwrap_or_default(),
            "LLM response"
        );
    }

    /// Keep the files that the turn starting now changes, so that `/rollback` can
    /// put them back.
    pub fn checkpoint_turn(&self, checkpoints: Checkpoints) {
        *self.checkpoints.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(checkpoints));
    }

    /// Keep the block slot of `previous`, the loop that this one replaces: the
    /// background children of `previous` still read it.
    pub fn adopt_tool_block(&mut self, previous: &AgentLoop) {
        self.tool_block = previous.tool_block.clone();
    }

    /// Attach the primary runtime credential pool (API key rotation).
    pub fn with_primary_credential_pool(mut self, pool: Arc<CredentialPool>) -> Self {
        self.primary_credential_pool = Some(pool);
        self
    }

    /// Set the memory manager.
    pub fn with_memory(mut self, mm: Arc<std::sync::Mutex<MemoryManager>>) -> Self {
        self.memory_manager = Some(mm);
        self
    }

    /// Set the plugin manager.
    pub fn with_plugins(mut self, pm: Arc<std::sync::Mutex<PluginManager>>) -> Self {
        self.plugin_manager = Some(pm);
        self
    }

    /// Set the callbacks.
    pub fn with_callbacks(mut self, cb: AgentCallbacks) -> Self {
        self.callbacks = Arc::new(cb);
        self
    }

    /// Set the delegate depth.
    pub fn with_delegate_depth(mut self, depth: u32) -> Self {
        self.delegate_depth = depth;
        self
    }

    /// Use `client` for the context-compression summary call instead of a
    /// client built over the primary provider.
    pub fn with_auxiliary_client(
        mut self,
        client: Arc<hermes_intelligence::auxiliary::AuxiliaryClient>,
    ) -> Self {
        self.auxiliary_client = Some(client);
        self
    }

    /// Queue mid-run user guidance (Python `AIAgent.steer`).
    ///
    /// Returns `false` when the text is empty/whitespace-only.
    pub fn steer(&self, text: &str) -> bool {
        let Some(next) = normalize_accepted_steer_text(text) else {
            return false;
        };
        if let Ok(mut guard) = self.pending_steer.lock() {
            *guard = Some(concat_pending(guard.take(), next));
            return true;
        }
        false
    }

    /// Clear any queued `/steer` guidance without applying it.
    pub fn clear_pending_steer(&self) {
        if let Ok(mut guard) = self.pending_steer.lock() {
            *guard = None;
        }
    }

    /// Share this loop's steer buffer with an outside controller, such as the
    /// TUI steering a child agent.
    pub fn steer_channel(&self) -> crate::steer::SteerChannel {
        crate::steer::SteerChannel::from_arc(Arc::clone(&self.pending_steer))
    }

    /// Take the steer buffer from an outside controller before the run.
    pub fn adopt_steer_channel(&mut self, channel: crate::steer::SteerChannel) {
        self.pending_steer = channel.into_arc();
    }

    /// Forget the session system prompt so the next run builds it again. A new
    /// `AgentLoop` (`/new`, model switch) starts empty; call this when the
    /// conversation restarts on the same loop (`/reset`) or the prompt inputs changed.
    pub fn reset_system_prompt_cache(&self) {
        if let Ok(mut guard) = self.session_system_prompt.lock() {
            *guard = None;
        }
        // A new conversation must not inherit the old summary, token count or cooldown.
        if let Ok(mut guard) = self.token_compressor.try_lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.usage_ledger.lock() {
            *guard = UsageLedger::default();
        }
    }

    /// Usage of the last LLM request of this loop: its prompt size is the
    /// size of the context now, unlike the sum of a turn in `AgentResult::usage`.
    pub fn last_request_usage(&self) -> Option<UsageStats> {
        self.usage_ledger
            .lock()
            .ok()
            .and_then(|ledger| ledger.last.clone())
    }

    /// Sum of the usage of every request since the conversation began.
    pub fn session_usage(&self) -> Option<UsageStats> {
        self.usage_ledger
            .lock()
            .ok()
            .and_then(|ledger| ledger.session.clone())
    }

    /// Time of the requests of this loop, from the same ledger as the usage.
    pub fn request_timing(&self) -> Option<RequestTiming> {
        self.usage_ledger
            .lock()
            .ok()
            .and_then(|ledger| ledger.timing)
    }

    fn drain_pending_steer(&self) -> Option<String> {
        if let Ok(mut guard) = self.pending_steer.lock() {
            return guard.take();
        }
        None
    }

    fn restash_pending_steer(&self, text: String) {
        if let Ok(mut guard) = self.pending_steer.lock() {
            *guard = Some(text);
        }
    }

    /// Pre-LLM-call drain: inject steer into the last tool result if possible; otherwise restash.
    fn pre_api_apply_pending_steer(&self, ctx: &mut ContextManager) {
        let Some(text) = self.drain_pending_steer() else {
            return;
        };
        let msgs = ctx.get_messages_mut();
        if apply_pending_steer_to_last_tool_message(msgs, &text) {
            return;
        }
        self.restash_pending_steer(text);
    }

    /// Post-tool-call apply: inject steer into the last tool result if pending.
    fn post_tool_apply_pending_steer(&self, ctx: &mut ContextManager) {
        let Some(text) = self.drain_pending_steer() else {
            return;
        };
        let msgs = ctx.get_messages_mut();
        if apply_pending_steer_to_last_tool_message(msgs, &text) {
            return;
        }
        self.restash_pending_steer(text);
    }

    // -- Plugin hook helpers ------------------------------------------------

    fn invoke_hook(&self, hook: HookType, ctx_val: &Value) -> Vec<HookResult> {
        if let Some(ref pm) = self.plugin_manager {
            if let Ok(pm) = pm.lock() {
                return pm.invoke_hook(hook, ctx_val);
            }
        }
        Vec::new()
    }

    fn inject_hook_context(&self, results: &[HookResult], ctx: &mut ContextManager) {
        for r in results {
            if let HookResult::InjectContext(text) = r {
                ctx.add_message(Message::system(text));
            }
        }
    }

    /// Start-of-run hooks: `on_session_start` for a new chat, `on_user_message`
    /// for a new message of the user. Their context goes after that message.
    async fn fire_start_hooks(
        &self,
        ctx: &mut ContextManager,
        restored_system: bool,
    ) -> Result<(), AgentError> {
        let end = ctx.get_messages().len();
        self.fire_user_hooks(ctx, restored_system).await;
        let Some(user) = ctx
            .get_messages_mut()
            .get_mut(end.saturating_sub(1))
            .filter(|m| m.role == MessageRole::User)
        else {
            return Ok(());
        };
        let owner_text = user.content.clone();
        let session =
            hermes_core::session_scope::current_session().unwrap_or_else(|| self.logged_session());
        let extra = serde_json::json!({"message":user.content,"session_id":session,"model":self.config.model});
        let answer = tokio::select! {
            answer = self.config.hooks.fire(HookType::PreLlmCall, None, &Value::Null, &session, extra) => answer,
            // A stopped turn does not wait for the hook and takes no text from it.
            _ = self.interrupt.cancelled() => return Ok(()),
        };
        if let Some(reason) = answer.block {
            return Err(AgentError::Config(format!("pre_llm_call: {reason}")));
        }
        for text in answer.context {
            let content = user.content.get_or_insert_default();
            content.push_str("\n\n");
            content.push_str(&text);
        }
        if let Some(text) = self.honor_start(owner_text.as_deref()) {
            let content = user.content.get_or_insert_default();
            content.push_str("\n\n");
            content.push_str(&text);
        }
        Ok(())
    }

    async fn fire_user_hooks(&self, ctx: &mut ContextManager, restored_system: bool) {
        // Children and background reviews have no user.
        if self.config.quiet_mode {
            return;
        }
        let (new_chat, message) = {
            let messages = ctx.get_messages();
            let new_chat =
                !restored_system && !messages.iter().any(|m| m.role == MessageRole::Assistant);
            let message = messages
                .last()
                .filter(|m| m.role == MessageRole::User)
                .and_then(|m| m.content.clone());
            (new_chat, message)
        };
        let session = hermes_core::session_scope::current_session()
            .or_else(|| self.config.session_id.clone())
            .unwrap_or_default();
        let mut context = Vec::new();
        if new_chat {
            let answer = self
                .config
                .hooks
                .fire(
                    HookType::OnSessionStart,
                    None,
                    &Value::Null,
                    &session,
                    Value::Null,
                )
                .await;
            context.extend(answer.context);
        }
        if let Some(message) = message {
            let payload = serde_json::json!({ "message": message, "session_id": session });
            let results = self.invoke_hook(HookType::OnUserMessage, &payload);
            self.inject_hook_context(&results, ctx);
            let answer = self
                .config
                .hooks
                .fire(
                    HookType::OnUserMessage,
                    None,
                    &Value::Null,
                    &session,
                    payload,
                )
                .await;
            context.extend(answer.context);
        }
        for text in context {
            ctx.add_message(Message::system(text));
        }
    }

    // -- Memory helpers ----------------------------------------------------

    fn memory_prefetch(&self, query: &str, session_id: &str) -> String {
        if self.config.skip_memory {
            return String::new();
        }
        if let Some(ref mm) = self.memory_manager {
            if let Ok(mm) = mm.lock() {
                return mm.prefetch_all(query, session_id);
            }
        }
        String::new()
    }

    fn memory_sync(&self, user: &str, assistant: &str, session_id: &str) {
        if self.config.skip_memory {
            return;
        }
        if let Some(ref mm) = self.memory_manager {
            if let Ok(mm) = mm.lock() {
                mm.sync_all(user, assistant, session_id);
                if !user.trim().is_empty() {
                    mm.queue_prefetch_all(user, session_id);
                }
            }
        }
    }

    fn memory_write_event_from_tool_call(tc: &ToolCall) -> Option<(String, String, String)> {
        if tc.function.name != "memory" {
            return None;
        }
        let args: Value = serde_json::from_str(&tc.function.arguments).ok()?;
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_lowercase();
        if action != "add" && action != "replace" && action != "remove" {
            return None;
        }
        let target = args
            .get("target")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("memory")
            .to_string();
        let content = if action == "remove" {
            args.get("old_text")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string()
        } else {
            args.get("content")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string()
        };
        Some((action, target, content))
    }

    fn notify_memory_writes(&self, tool_calls: &[ToolCall], results: &[ToolResult]) {
        if self.config.skip_memory {
            return;
        }
        let Some(ref mm) = self.memory_manager else {
            return;
        };
        let Ok(mut mm) = mm.lock() else {
            return;
        };
        for result in results {
            if result.is_error {
                continue;
            }
            let Some(tc) = tool_calls.iter().find(|tc| tc.id == result.tool_call_id) else {
                continue;
            };
            let Some((action, target, content)) = Self::memory_write_event_from_tool_call(tc)
            else {
                continue;
            };
            mm.on_memory_write(&action, &target, &content);
        }
    }

    fn delegation_event_from_tool_result(
        tc: &ToolCall,
        result: &ToolResult,
    ) -> Option<(String, String)> {
        if tc.function.name != "delegate_task" || result.is_error {
            return None;
        }
        let args: Value = serde_json::from_str(&tc.function.arguments).ok()?;
        let task = args
            .get("task")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();

        let sub_agent_id = serde_json::from_str::<Value>(&result.content)
            .ok()
            .and_then(|v| {
                v.get("sub_agent_id")
                    .and_then(|id| id.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .unwrap_or_default();

        Some((task, sub_agent_id))
    }

    fn notify_delegations(&self, tool_calls: &[ToolCall], results: &[ToolResult]) {
        if self.config.skip_memory {
            return;
        }
        let Some(ref mm) = self.memory_manager else {
            return;
        };
        let Ok(mm) = mm.lock() else {
            return;
        };
        for result in results {
            let Some(tc) = tool_calls.iter().find(|tc| tc.id == result.tool_call_id) else {
                continue;
            };
            let Some((task, sub_agent_id)) = Self::delegation_event_from_tool_result(tc, result)
            else {
                continue;
            };
            mm.on_delegation(&task, &sub_agent_id);
        }
    }

    fn memory_on_turn_start(&self, turn: u32, message: &str) {
        if let Some(ref mm) = self.memory_manager {
            if let Ok(mut mm) = mm.lock() {
                mm.on_turn_start(turn, message);
            }
        }
    }

    fn memory_system_prompt(&self) -> String {
        if self.config.skip_memory {
            return String::new();
        }
        if let Some(ref mm) = self.memory_manager {
            if let Ok(mm) = mm.lock() {
                return mm.build_system_prompt();
            }
        }
        String::new()
    }

    fn memory_pre_compress_note(&self, messages: &[Message]) -> Option<String> {
        if self.config.skip_memory {
            return None;
        }
        let mm = self.memory_manager.as_ref()?;
        let Ok(mm) = mm.lock() else {
            return None;
        };
        let as_values: Vec<Value> = messages
            .iter()
            .filter_map(|m| serde_json::to_value(m).ok())
            .collect();
        let note = mm.on_pre_compress(&as_values);
        if note.trim().is_empty() {
            None
        } else {
            Some(note)
        }
    }

    fn memory_on_session_end(&self, messages: &[Message]) {
        if self.config.skip_memory {
            return;
        }
        let Some(ref mm) = self.memory_manager else {
            return;
        };
        let Ok(mm) = mm.lock() else {
            return;
        };
        let as_values: Vec<Value> = messages
            .iter()
            .filter_map(|m| serde_json::to_value(m).ok())
            .collect();
        mm.on_session_end(&as_values);
    }

    fn should_inject_tool_enforcement(&self, model: &str) -> bool {
        let model_lower = model.to_lowercase();
        ["gpt", "codex", "gemini", "gemma", "grok"]
            .iter()
            .any(|p| model_lower.contains(p))
    }

    fn platform_hint_text(&self) -> Option<&'static str> {
        let platform_key = self
            .config
            .platform
            .as_deref()
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_default();
        match platform_key.as_str() {
            "cli" => Some("You are a CLI AI Agent. Prefer concise plain text output suitable for terminals."),
            "telegram" | "discord" | "slack" => {
                Some("You are responding on a chat platform. Keep responses concise and avoid heavy formatting.")
            }
            "email" => Some("You are responding over email. Use clear structure and complete sentences."),
            "sms" => Some("You are responding over SMS. Keep responses short and high-signal."),
            _ => None,
        }
    }

    fn effective_provider_for_prompt(&self, model: &str) -> Option<String> {
        if let Some(ref p) = self.config.provider {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        model
            .split_once(':')
            .map(|(provider, _)| provider.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn skills_system_prompt(&self, tool_names: &HashSet<&str>) -> Option<String> {
        let has_skills_tools = ["skills_list", "skill_view", "skill_manage"]
            .iter()
            .any(|t| tool_names.contains(*t));
        if !has_skills_tools {
            return None;
        }
        let mut orch = SkillOrchestrator::default_dir();
        let commands = orch.scan_skill_commands();
        if commands.is_empty() {
            return Some(
                "## Skills (mandatory)\nSkills tools are enabled. Use `skills_list` to discover available skills and `skill_view` before applying one."
                    .to_string(),
            );
        }
        let mut rows: Vec<_> = commands.iter().collect();
        rows.sort_by(|a, b| a.0.cmp(b.0));
        let mut body = String::from(
            "## Skills (mandatory)\nBefore replying, check whether an existing skill applies. If yes, inspect it with `skill_view` and follow it.\n<available_skills>\n",
        );
        for (cmd, info) in rows.into_iter().take(80) {
            body.push_str(&format!(
                "- {}: {} ({})\n",
                cmd,
                info.name,
                info.description.trim()
            ));
        }
        body.push_str("</available_skills>");
        Some(body)
    }

    fn context_files_prompt(&self) -> Option<String> {
        let cwd = working_folder();

        let mut sections = Vec::new();
        if let Some(workspace) = load_workspace_context(&cwd) {
            sections.push(format!("## Workspace Context\n{}", workspace));
        }

        let hermes_home = self
            .config
            .hermes_home
            .as_deref()
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var("HERMES_HOME")
                    .ok()
                    .map(std::path::PathBuf::from)
            })
            .or_else(|| dirs::home_dir().map(|h| h.join(".hermes")))
            .unwrap_or_else(|| std::path::PathBuf::from(".hermes"));

        let personal_ctx = load_hermes_context_files(&hermes_home);
        if !personal_ctx.trim().is_empty() {
            sections.push(format!("## Personal Context\n{}", personal_ctx));
        }

        if sections.is_empty() {
            None
        } else {
            Some(sections.join("\n\n"))
        }
    }

    fn extract_provider_and_model<'a>(&self, model: &'a str) -> (String, &'a str) {
        if model.contains(':') {
            let (p, m) = crate::agent_builder::parse_model_string(model);
            let p = p.trim();
            let m = m.trim();
            if !p.is_empty() && !m.is_empty() {
                return (p.to_string(), m);
            }
        }
        let fallback_provider = self
            .config
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("openai")
            .to_string();
        (fallback_provider, model)
    }

    /// The client and model id for `retry.fallback_model`. `None` when none is
    /// set, it is the model that failed, or its provider cannot be built.
    fn fallback_client(&self, failed_model: &str) -> Option<(Arc<dyn LlmProvider>, String)> {
        let fallback = self.config.retry.fallback_model.as_deref()?;
        if fallback == failed_model {
            return None;
        }
        self.client_for(fallback, &self.config.model)
    }

    /// The fallback model for the one try after a declined request. `None` when none is set or
    /// when the refusal is about the request itself.
    fn fallback_after_refusal(
        &self,
        refusal: &AgentError,
        failed_model: &str,
    ) -> Option<(Arc<dyn LlmProvider>, String)> {
        if !refusal.may_ask_another_model() {
            return None;
        }
        let next = self.fallback_client(failed_model)?;
        let note = format!("{refusal}. Trying fallback: {}", next.1);
        tracing::warn!("{note}");
        self.emit_status("lifecycle", &note);
        Some(next)
    }

    /// The client and model id for a `provider:model` of the config, next to the
    /// client of `primary`. `None` when its provider cannot be built.
    pub(crate) fn client_for(
        &self,
        spec: &str,
        primary: &str,
    ) -> Option<(Arc<dyn LlmProvider>, String)> {
        let (provider, model) = self.extract_provider_and_model(spec);
        let (primary, _) = self.extract_provider_and_model(primary);
        // A bare model id and the primary provider reuse the primary client.
        if !spec.contains(':') || provider == primary {
            return Some((self.llm_provider.clone(), model.to_string()));
        }
        match self.build_runtime_provider(&provider, model, None, None, None, None, None) {
            Ok(client) => Some((client, model.to_string())),
            Err(e) => {
                tracing::warn!(model = %spec, error = %e, "Configured model unavailable");
                None
            }
        }
    }

    fn resolve_runtime_api_key(
        &self,
        provider: &str,
        api_key_env_override: Option<&str>,
        explicit_api_key: Option<&str>,
    ) -> Option<String> {
        if provider == "copilot-acp" {
            return Some("copilot-acp".to_string());
        }
        if let Some(token) = self.resolve_oauth_store_api_key(provider) {
            return Some(token);
        }
        if let Some(key) = explicit_api_key.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(key.to_string());
        }
        if let Some(env_name) = api_key_env_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(v) = std::env::var(env_name) {
                if !v.trim().is_empty() {
                    return Some(v);
                }
            }
        }
        if let Some(cfg) = self.config.runtime_providers.get(provider) {
            if let Some(ref key) = cfg.api_key {
                let trimmed = key.trim();
                if let Some(env_ref) = trimmed.strip_prefix("${").and_then(|s| s.strip_suffix('}'))
                {
                    if let Ok(v) = std::env::var(env_ref) {
                        if !v.trim().is_empty() {
                            return Some(v);
                        }
                    }
                } else if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        let env_var = match provider {
            "openai" => "OPENAI_API_KEY",
            "anthropic" => "ANTHROPIC_API_KEY",
            "openrouter" => "OPENROUTER_API_KEY",
            "qwen" | "qwen-oauth" => "DASHSCOPE_API_KEY",
            "kimi" | "moonshot" => "MOONSHOT_API_KEY",
            "minimax" => "MINIMAX_API_KEY",
            "nous" => "NOUS_API_KEY",
            "copilot" | "copilot-acp" => "GITHUB_COPILOT_TOKEN",
            _ => "",
        };
        if env_var.is_empty() {
            None
        } else {
            std::env::var(env_var).ok().filter(|v| !v.trim().is_empty())
        }
    }

    fn resolve_runtime_base_url(
        &self,
        provider: &str,
        route_base_url: Option<&str>,
    ) -> Option<String> {
        if let Some(b) = route_base_url.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(b.to_string());
        }
        self.config
            .runtime_providers
            .get(provider)
            .and_then(|c| c.base_url.as_ref())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if provider == "copilot-acp" {
                    std::env::var("COPILOT_ACP_BASE_URL")
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .or_else(|| Some("acp://copilot".to_string()))
                } else if provider == "openai-codex" || provider == "codex" {
                    Some(crate::auth::CODEX_URL.to_string())
                } else if provider == "qwen-oauth" {
                    Some("https://dashscope.aliyuncs.com/compatible-mode/v1".to_string())
                } else {
                    None
                }
            })
    }

    fn resolve_oauth_store_api_key(&self, provider: &str) -> Option<String> {
        let provider_key = match provider {
            "qwen-oauth" => "qwen-oauth",
            _ => return None,
        };
        let (_, cred) = crate::auth::lookup(&self.auth_home(), provider_key).ok()??;
        if cred.access_token.trim().is_empty() {
            return None;
        }
        if cred
            .expires_at
            .map(|exp| exp <= Utc::now())
            .unwrap_or(false)
        {
            return None;
        }
        Some(cred.access_token.clone())
    }

    async fn refresh_oauth_store_tokens_if_needed(&self) {
        // Keep this list explicit so behavior is deterministic and parity-scoped.
        // Native subscription logins refresh on demand under the same store lock.
        if self.oauth_refresh_config("openai-codex").is_some() {
            self.refresh_single_oauth_store_token_if_needed("openai-codex")
                .await;
        }
        self.refresh_single_oauth_store_token_if_needed("qwen-oauth")
            .await;
    }

    async fn refresh_single_oauth_store_token_if_needed(&self, provider_key: &str) {
        if !self.can_attempt_oauth_refresh(provider_key) {
            return;
        }
        let Ok(Some((store, snapshot))) = crate::auth::lookup(&self.auth_home(), provider_key)
        else {
            return;
        };
        if !snapshot.is_expired(0) || !snapshot.can_refresh() {
            return;
        }
        let Ok(lock) = store.lock().await else {
            tracing::warn!(provider_key, "Cannot lock credential store");
            return;
        };
        let Ok(Some(current)) = store.get(provider_key) else {
            return;
        };
        let Some(expires_at) = current.expires_at else {
            return;
        };
        if expires_at > Utc::now() {
            return;
        }
        let Some(refresh_token) = current.refresh_token.clone() else {
            return;
        };
        let Some((token_url, client_id)) = self.oauth_refresh_config(provider_key) else {
            return;
        };
        let refreshed = match self
            .exchange_oauth_refresh_token(
                provider_key,
                token_url.as_str(),
                client_id.as_str(),
                refresh_token.as_str(),
            )
            .await
        {
            Ok(v) => v,
            Err(e) => {
                self.mark_oauth_refresh_failure(provider_key);
                tracing::warn!(
                    provider = provider_key,
                    error = %e,
                    "oauth token refresh failed for runtime provider"
                );
                return;
            }
        };
        if let Err(e) = store.save_locked(&lock, provider_key, Some(serde_json::json!(refreshed))) {
            tracing::warn!(provider_key, "Cannot save rotated credential: {e}");
            self.mark_oauth_refresh_failure(provider_key);
            return;
        }
        self.mark_oauth_refresh_success(provider_key);
    }

    fn oauth_refresh_config(&self, provider_key: &str) -> Option<(String, String)> {
        // Preferred source: unified provider config centre (runtime_providers).
        let cfg_token_url = self
            .config
            .runtime_providers
            .get(provider_key)
            .and_then(|c| c.oauth_token_url.as_deref())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let cfg_client_id = self
            .config
            .runtime_providers
            .get(provider_key)
            .and_then(|c| c.oauth_client_id.as_deref())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        // Env fallback — keeps previous behavior working when config centre is empty.
        let (token_url_env, client_id_env) = match provider_key {
            "openai-codex" => (
                "HERMES_OPENAI_CODEX_OAUTH_TOKEN_URL",
                "HERMES_OPENAI_CODEX_OAUTH_CLIENT_ID",
            ),
            "qwen-oauth" => ("HERMES_QWEN_OAUTH_TOKEN_URL", "HERMES_QWEN_OAUTH_CLIENT_ID"),
            _ => return cfg_token_url.zip(cfg_client_id),
        };
        let token_url = cfg_token_url.or_else(|| {
            std::env::var(token_url_env)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })?;
        let client_id = cfg_client_id.or_else(|| {
            std::env::var(client_id_env)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })?;
        Some((token_url, client_id))
    }

    async fn exchange_oauth_refresh_token(
        &self,
        provider_key: &str,
        token_url: &str,
        client_id: &str,
        refresh_token: &str,
    ) -> Result<OAuthStoreCredential, AgentError> {
        #[derive(Debug, Deserialize)]
        struct OAuthRefreshResponse {
            access_token: String,
            #[serde(default)]
            token_type: Option<String>,
            refresh_token: Option<String>,
            scope: Option<String>,
            expires_in: Option<i64>,
        }

        let client = reqwest::Client::new();
        let pairs = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id),
        ];
        let resp = client
            .post(token_url)
            .header("Accept", "application/json")
            .form(&pairs)
            .send()
            .await
            .map_err(|e| AgentError::AuthFailed(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(AgentError::AuthFailed(format!(
                "token refresh failed for {}: {}",
                provider_key,
                resp.status()
            )));
        }
        let body: OAuthRefreshResponse = resp
            .json()
            .await
            .map_err(|e| AgentError::AuthFailed(e.to_string()))?;
        let expires_at = body
            .expires_in
            .map(|s| Utc::now() + chrono::Duration::seconds(s));
        Ok(OAuthStoreCredential {
            provider: Some(provider_key.to_string()),
            access_token: body.access_token,
            refresh_token: body
                .refresh_token
                .or_else(|| Some(refresh_token.to_string())),
            token_type: Some(body.token_type.unwrap_or_else(|| "Bearer".to_string())),
            scope: body.scope,
            expires_at,
        })
    }

    fn can_attempt_oauth_refresh(&self, provider_key: &str) -> bool {
        let Ok(guard) = self.oauth_refresh_backoff.lock() else {
            return true;
        };
        let Some(last_fail) = guard.get(provider_key) else {
            return true;
        };
        last_fail.elapsed().as_secs() >= OAUTH_REFRESH_BACKOFF_SECS
    }

    fn mark_oauth_refresh_failure(&self, provider_key: &str) {
        if let Ok(mut guard) = self.oauth_refresh_backoff.lock() {
            guard.insert(provider_key.to_string(), Instant::now());
        }
    }

    fn mark_oauth_refresh_success(&self, provider_key: &str) {
        if let Ok(mut guard) = self.oauth_refresh_backoff.lock() {
            guard.remove(provider_key);
        }
    }

    fn auth_home(&self) -> PathBuf {
        self.config
            .hermes_home
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(hermes_config::hermes_home)
    }

    fn resolve_runtime_command_args(
        &self,
        provider: Option<&str>,
    ) -> (Option<String>, Vec<String>) {
        let mut command = self
            .config
            .acp_command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut args: Vec<String> = self
            .config
            .acp_args
            .iter()
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
            .collect();

        if let Some(provider) = provider {
            if let Some(cfg) = self.config.runtime_providers.get(provider) {
                if let Some(cmd) = cfg
                    .command
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    command = Some(cmd.to_string());
                }
                if !cfg.args.is_empty() {
                    args = cfg
                        .args
                        .iter()
                        .map(|a| a.trim().to_string())
                        .filter(|a| !a.is_empty())
                        .collect();
                }
            }
            if provider == "copilot-acp" {
                if command.is_none() {
                    command = std::env::var("HERMES_COPILOT_ACP_COMMAND")
                        .ok()
                        .or_else(|| std::env::var("COPILOT_CLI_PATH").ok())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .or_else(|| Some("copilot".to_string()));
                }
                if args.is_empty() {
                    args = std::env::var("HERMES_COPILOT_ACP_ARGS")
                        .ok()
                        .and_then(|raw| shlex::split(raw.trim()))
                        .filter(|v| !v.is_empty())
                        .unwrap_or_else(|| vec!["--acp".to_string(), "--stdio".to_string()]);
                }
                if let Some(cmd) = command.as_deref() {
                    if let Ok(resolved) = which::which(cmd) {
                        command = Some(resolved.to_string_lossy().to_string());
                    }
                }
            }
        }
        (command, args)
    }

    fn build_runtime_provider(
        &self,
        provider: &str,
        model_name: &str,
        route_base_url: Option<&str>,
        api_key_env_override: Option<&str>,
        explicit_api_key: Option<&str>,
        api_mode: Option<&ApiMode>,
        credential_pool: Option<&Arc<CredentialPool>>,
    ) -> Result<Arc<dyn LlmProvider>, AgentError> {
        let built = self.build_bare_runtime_provider(
            provider,
            model_name,
            route_base_url,
            api_key_env_override,
            explicit_api_key,
            api_mode,
            credential_pool,
        )?;
        // The settings of the `llm_providers` block, as on the main route.
        Ok(match self.config.runtime_providers.get(provider) {
            Some(cfg) => cfg.settings.clone().apply(provider, built),
            None => built,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn build_bare_runtime_provider(
        &self,
        provider: &str,
        model_name: &str,
        route_base_url: Option<&str>,
        api_key_env_override: Option<&str>,
        explicit_api_key: Option<&str>,
        api_mode: Option<&ApiMode>,
        credential_pool: Option<&Arc<CredentialPool>>,
    ) -> Result<Arc<dyn LlmProvider>, AgentError> {
        let base_url = self.resolve_runtime_base_url(provider, route_base_url);
        // Native route like in `agent_builder`: a local server needs no key and
        // no stored credential, and must not fall through to the OpenAI address.
        if provider == "ollama" {
            let mut ollama = crate::ollama::OllamaProvider::new(
                crate::ollama::root_from_env(base_url.as_deref()),
                model_name,
            );
            if let Some(key) =
                self.resolve_runtime_api_key(provider, api_key_env_override, explicit_api_key)
            {
                ollama = ollama.with_api_key(key);
            }
            // Same window and headers as the main route of this block.
            if let Some(cfg) = self.config.runtime_providers.get(provider) {
                if let Some(num_ctx) = cfg.num_ctx {
                    ollama = ollama.with_num_ctx(num_ctx);
                }
                ollama = ollama.with_extra_headers(
                    cfg.extra_headers
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                );
            }
            return Ok(Arc::new(ollama));
        }
        let Some(api_key) =
            self.resolve_runtime_api_key(provider, api_key_env_override, explicit_api_key)
        else {
            let provider = if provider == "codex" {
                "openai-codex"
            } else {
                provider
            };
            let home = self.auth_home();
            crate::agent_builder::check_endpoint(provider, base_url.as_deref())?;
            if crate::auth::lookup(&home, provider)?.is_none() {
                return Err(crate::auth::login_error(provider, "no stored credential"));
            }
            return Ok(Arc::new(crate::agent_builder::StoredProvider {
                home,
                provider: provider.into(),
                model: model_name.into(),
                base_url,
                order: Vec::new(),
                session_id: self.config.session_id.clone().unwrap_or_default(),
            }));
        };
        let mode = api_mode.unwrap_or(&self.config.api_mode);

        let provider_obj: Arc<dyn LlmProvider> = match provider {
            "openai" | "codex" | "openai-codex" => {
                if base_url
                    .as_deref()
                    .is_some_and(|url| url.trim_end_matches('/') == crate::auth::CODEX_URL)
                {
                    Arc::new(
                        CodexProvider::new(&api_key)
                            .with_model(model_name)
                            .with_base_url(crate::auth::CODEX_URL)
                            .with_subscription(),
                    )
                } else if matches!(mode, ApiMode::CodexResponses) {
                    let mut p = CodexProvider::new(&api_key).with_model(model_name);
                    if let Some(ref url) = base_url {
                        p = p.with_base_url(url.clone());
                    }
                    if let Some(pool) = credential_pool {
                        p = p.with_credential_pool(pool.clone());
                    }
                    Arc::new(p)
                } else {
                    let mut p = OpenAiProvider::new(&api_key).with_model(model_name);
                    if let Some(url) = base_url {
                        p = p.with_base_url(url);
                    }
                    if let Some(pool) = credential_pool {
                        p = p.with_credential_pool(pool.clone());
                    }
                    Arc::new(p)
                }
            }
            "anthropic" => {
                let mut p = AnthropicProvider::new(&api_key).with_model(model_name);
                if let Some(url) = base_url {
                    p = p.with_base_url(url);
                }
                if let Some(pool) = credential_pool {
                    p = p.with_credential_pool(pool.clone());
                }
                Arc::new(p)
            }
            "openrouter" => {
                let mut p = OpenRouterProvider::new(&api_key).with_model(model_name);
                if let Some(url) = base_url {
                    p = p.with_base_url(url);
                }
                if let Some(pool) = credential_pool {
                    p = p.with_credential_pool(pool.clone());
                }
                Arc::new(p)
            }
            "qwen" | "qwen-oauth" => {
                let mut p = QwenProvider::new(&api_key).with_model(model_name);
                if let Some(url) = base_url {
                    p = p.with_base_url(url);
                }
                Arc::new(p)
            }
            "kimi" | "moonshot" => {
                let mut p = KimiProvider::new(&api_key).with_model(model_name);
                if let Some(url) = base_url {
                    p = p.with_base_url(url);
                }
                Arc::new(p)
            }
            "minimax" => {
                let mut p = MiniMaxProvider::new(&api_key).with_model(model_name);
                if let Some(url) = base_url {
                    p = p.with_base_url(url);
                }
                Arc::new(p)
            }
            "nous" => {
                let mut p = NousProvider::new(&api_key).with_model(model_name);
                if let Some(url) = base_url {
                    p = p.with_base_url(url);
                }
                Arc::new(p)
            }
            "copilot" | "copilot-acp" => {
                let p = CopilotProvider::new(
                    base_url.unwrap_or_else(|| "https://api.github.com/copilot".to_string()),
                    &api_key,
                )
                .with_model(model_name);
                Arc::new(p)
            }
            _ => {
                let url = crate::agent_builder::compatible_endpoint(provider, base_url)?;
                let mut g = GenericProvider::new(url, &api_key, model_name);
                if let Some(pool) = credential_pool {
                    g = g.with_credential_pool(pool.clone());
                }
                Arc::new(g)
            }
        };
        Ok(provider_obj)
    }

    fn credential_pool_for_route<'a>(
        &'a self,
        rt: &'a TurnRuntimeRoute,
    ) -> Option<&'a Arc<CredentialPool>> {
        if rt.credential_pool_fallback {
            rt.credential_pool
                .as_ref()
                .or(self.primary_credential_pool.as_ref())
        } else {
            rt.credential_pool.as_ref()
        }
    }

    fn messages_for_api_call(&self, ctx: &ContextManager) -> Vec<Message> {
        // Repair tool pairs on every request, not only after compression: a
        // result without its call is an HTTP 400 on Anthropic.
        let mut messages = crate::compression::sanitize_tool_pairs(ctx.get_messages().to_vec());
        // The fallback model gets the same messages as the main one.
        let claude_like = [
            Some(self.config.model.as_str()),
            self.config.retry.fallback_model.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|model| model.to_ascii_lowercase().contains("claude"));
        render_session_fields(&mut messages, claude_like);
        if let Some(ephemeral) = self
            .config
            .ephemeral_system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            messages.push(Message::system(ephemeral));
        }
        self.apply_prompt_cache_markers(&mut messages);
        messages
    }

    fn apply_prompt_cache_markers(&self, messages: &mut Vec<Message>) {
        use hermes_core::types::{CacheControl, CacheType, MessageRole};
        if messages.is_empty() {
            return;
        }
        let provider = self
            .config
            .provider
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let (route_provider, route_model) = self.extract_provider_and_model(&self.config.model);
        let wants_markers = provider.contains("anthropic")
            || provider.contains("claude")
            || (route_provider == "openrouter"
                && crate::provider::takes_cache_markers(route_model));
        if !wants_markers {
            return;
        }
        // Python `apply_anthropic_cache_control` ("system_and_3"): the system
        // prompt plus the last three non-system messages of any role, so a tool
        // loop that ends on a tool result still has its tail cached. Four
        // markers is the Anthropic limit per request.
        for msg in messages.iter_mut() {
            msg.cache_control = None;
        }
        if let Some(system) = messages
            .iter_mut()
            .find(|msg| msg.role == MessageRole::System)
        {
            system.cache_control = Some(CacheControl {
                cache_type: CacheType::Persistent,
            });
        }
        for msg in messages
            .iter_mut()
            .rev()
            .filter(|msg| msg.role != MessageRole::System)
            .take(3)
        {
            msg.cache_control = Some(CacheControl {
                cache_type: CacheType::Ephemeral,
            });
        }
    }

    /// `HERMES_RS_SELF_GUIDANCE` with the real home: `config.hermes_home`, else
    /// the process-wide hermes home (`$HERMES_HOME`, then `~/.hermes`), and the
    /// Telegram chat line. All of them come from the config, so the prompt start stays
    /// the same between two requests of one chat (it is cached).
    fn hermes_rs_self_guidance(&self) -> String {
        let home = match self.config.hermes_home.as_deref() {
            Some(home) => std::path::PathBuf::from(home),
            None => hermes_config::hermes_home(),
        };
        // A Telegram session answers into the chat it was written from and sends only to its own
        // topic. The root of a private chat is not named here, so that no report goes there.
        let telegram_session = self.config.platform.as_deref() == Some("telegram");
        let topic = self.config.session_topic.as_deref();
        let topic = topic.filter(|topic| !topic.is_empty());
        let home_channel = self.config.telegram_home_channel.as_deref();
        let telegram_chat = match (telegram_session, topic, home_channel) {
            (true, Some(topic), _) => format!(
                "This is a Telegram chat: your answer already goes to the chat the user writes from, so no send is needed for it. The topic of this session is `{topic}`: send there only, with the send_message tool (channel)."
            ),
            (true, None, _) => "This is a Telegram chat: your answer already goes to the chat the user writes from, so no send is needed for it. This session has no topic: never send to the root of a private chat. To send to another chat ask for the address, never invent one.".to_string(),
            // Only a private chat has a positive id. A topic keeps the reports of one session
            // together, and the command spares the model a search for a thread id.
            (false, _, Some(id)) if id.parse::<i64>().is_ok_and(|id| id > 0) => format!(
                "This is not a Telegram session: send nothing to Telegram unless the user asks for it. Standing instructions of the profile count as such a request. The user's private Telegram chat is `telegram:{id}`. For the first report call send_message with platform telegram, recipient {id}, new_topic (short title) and message. Keep the returned channel for all later reports and children. What the user writes in that topic arrives in this session as a message that starts with `[Telegram]`: your final answer to it goes to the topic by itself, do not send it again. Never search for a thread id and never call the Bot API yourself. When the tool fails, tell the user its error."
            ),
            (false, _, Some(id)) => format!(
                "The user's own Telegram chat is `telegram:{id}`: send there with the send_message tool (channel)."
            ),
            (false, _, None) => "No Telegram chat of the user is configured (platforms.telegram.home_channel). For a Telegram report requested by the user or by their standing profile instructions, use the address supplied in those instructions or in the conversation. If none is supplied, ask for the address and never invent one. What the user writes in the topic of this session arrives here as a message that starts with `[Telegram]`: your final answer to it goes to the topic by itself, do not send it again.".to_string(),
        };
        HERMES_RS_SELF_GUIDANCE
            .replace("{home}", &home.display().to_string())
            .replace("{telegram_chat}", &telegram_chat)
    }

    /// Build the full system prompt including identity, memory, and plugin context.
    ///
    /// Aligns with Python behavior:
    /// - prefer `~/.hermes/SOUL.md` as identity
    /// - fallback to `DEFAULT_AGENT_IDENTITY`
    /// - then append optional configured `system_prompt`
    fn build_system_prompt(
        &self,
        _task_hint: &str,
        tool_schemas: &[ToolSchema],
        model_for_prompt: &str,
    ) -> String {
        let identity = self.config.identity.load();
        let mut builder = SystemPromptBuilder::new().with_personality(identity.text.as_deref());
        if let Some(base) = self.config.system_prompt.as_deref() {
            builder = builder.with_system_message(base);
        }
        // After SOUL.md and the configured system message so these facts win over them.
        builder = builder.with_block(&self.hermes_rs_self_guidance());
        // A sub-agent starts with one message: no chat tells it where the project is.
        if !self.config.identity.is_home() {
            builder = builder
                .with_block(crate::context::SUB_AGENT_RULES)
                .with_block(&working_directory_block(&working_folder()));
        }
        let tool_names: HashSet<&str> = tool_schemas.iter().map(|t| t.name.as_str()).collect();
        let mut tool_guidance = Vec::new();
        if tool_names.contains("memory") {
            tool_guidance.push(MEMORY_GUIDANCE);
        }
        if tool_names.contains("session_search") {
            tool_guidance.push(SESSION_SEARCH_GUIDANCE);
        }
        if tool_names.contains("skill_manage") {
            tool_guidance.push(SKILLS_GUIDANCE);
        }
        if !tool_guidance.is_empty() {
            builder = builder.with_tool_guidance(&tool_guidance.join(" "));
        }

        if !tool_names.is_empty() && self.should_inject_tool_enforcement(model_for_prompt) {
            builder = builder.with_block(TOOL_USE_ENFORCEMENT_GUIDANCE);
            let model_lower = model_for_prompt.to_lowercase();
            if model_lower.contains("gemini") || model_lower.contains("gemma") {
                builder = builder.with_block(GOOGLE_MODEL_OPERATIONAL_GUIDANCE);
            }
            if model_lower.contains("gpt") || model_lower.contains("codex") {
                builder = builder.with_block(OPENAI_MODEL_EXECUTION_GUIDANCE);
            }
        }

        if let Some(ref personality) = self.config.personality {
            let requested = personality.trim();
            if !requested.is_empty() {
                if let Some(profile) =
                    resolve_personality(requested, self.config.hermes_home.as_deref())
                {
                    builder = builder
                        .with_block(&format!("## Active Personality ({requested})\n{profile}"));
                } else if requested.contains(char::is_whitespace) {
                    // Compatibility path: historically this field was appended verbatim.
                    builder = builder.with_block(&format!("Personality: {requested}"));
                    tracing::warn!(
                        "personality '{requested}' not found as a named profile; using inline value"
                    );
                } else {
                    tracing::warn!(
                        "personality '{}' not found; falling back to default identity",
                        requested
                    );
                }
            }
        }

        if !self.config.skip_memory {
            let (memory_block, user_block) =
                load_builtin_memory_snapshot(self.config.hermes_home.as_deref());
            if let Some(block) = memory_block {
                builder = builder.with_block(&block);
            }
            if let Some(block) = user_block {
                builder = builder.with_block(&block);
            }
        }

        let mem_block = self.memory_system_prompt();
        if !mem_block.is_empty() {
            builder = builder.with_memory_context(&mem_block);
        }

        if let Some(skills_prompt) = self.skills_system_prompt(&tool_names) {
            builder = builder.with_skills_prompt(&skills_prompt);
        }

        if let Some(context_prompt) = self.context_files_prompt() {
            builder = builder.with_context_files(&context_prompt);
        }

        let provider = self.effective_provider_for_prompt(model_for_prompt);
        builder = builder.with_timestamp(Some(model_for_prompt), provider.as_deref());

        let mut timestamp_extras = String::new();
        if self.config.pass_session_id {
            if let Some(ref sid) = self.config.session_id {
                if !sid.trim().is_empty() {
                    timestamp_extras.push_str(&format!("Session ID: {}\n", sid.trim()));
                }
            }
        }
        if !timestamp_extras.trim().is_empty() {
            builder = builder.with_block(timestamp_extras.trim_end());
        }

        if provider.as_deref() == Some("alibaba") {
            let model_short = model_for_prompt
                .split('/')
                .next_back()
                .unwrap_or(model_for_prompt);
            builder = builder.with_block(&format!(
                "You are powered by the model named {}. The exact model ID is {}. When asked what model you are, always answer based on this information, not on any model name returned by the API.",
                model_short, model_for_prompt
            ));
        }

        if let Some(hint) = self.platform_hint_text() {
            builder = builder.with_block(hint);
        }

        builder.build().to_string()
    }

    /// Returns `(prompt, restored_from_storage)` — restored prompts skip fresh `build_system_prompt`.
    ///
    /// Without a stored prompt the first build is kept for the session and reused
    /// while the model and the tool set stay the same, so the system text is
    /// byte-identical on every turn (Anthropic caches by prefix).
    fn resolve_initial_system_prompt(
        &self,
        task_hint: &str,
        tool_schemas: &[ToolSchema],
    ) -> (String, bool) {
        if let Some(ref s) = self.config.stored_system_prompt {
            let t = s.trim();
            if !t.is_empty() {
                return (s.clone(), true);
            }
        }
        let mut tool_names: Vec<String> = tool_schemas.iter().map(|t| t.name.clone()).collect();
        tool_names.sort();
        let key = SystemPromptKey {
            session_id: self.config.session_id.clone(),
            model: self.config.model.clone(),
            tool_names,
        };
        let build = || {
            let prompt = self.build_system_prompt(task_hint, tool_schemas, &self.config.model);
            tracing::info!(session = %self.logged_session(), text = %prompt, "system prompt built");
            prompt
        };
        let Ok(mut cached) = self.session_system_prompt.lock() else {
            return (build(), false);
        };
        if let Some(hit) = cached.as_ref().filter(|hit| hit.key == key) {
            return (hit.prompt.clone(), false);
        }
        let prompt = build();
        *cached = Some(CachedSystemPrompt {
            key,
            prompt: prompt.clone(),
        });
        (prompt, false)
    }

    /// Legacy char-based path. The loop compresses by request tokens through
    /// `compress_context_if_needed`; this stays for its own tests only.
    #[cfg(test)]
    fn auto_compress_if_over_threshold(&self, ctx: &mut ContextManager) {
        let total_chars = ctx.total_chars();
        let max_c = ctx.max_context_chars().max(1);
        let threshold = (max_c as f64 * 0.8) as usize;
        if total_chars <= threshold {
            return;
        }
        let message = format!(
            "Context pressure at {}%, triggering compression",
            (total_chars * 100) / max_c
        );
        tracing::info!("{message}");
        self.emit_status("lifecycle", &message);
        if let Some(note) = self.memory_pre_compress_note(ctx.get_messages()) {
            ctx.add_message(Message::system(note));
        }
        ctx.compress();
    }

    /// Window of the main model: what the provider says about the model it
    /// serves (a local server knows the real `num_ctx`), then the table. The
    /// status line asks this too, so both show the same window.
    pub async fn main_context_window(&self) -> u64 {
        if let Some(window) = self.config.model_context_length.filter(|w| *w > 0) {
            return window;
        }
        let (_, bare_model) = self.extract_provider_and_model(self.config.model.as_str());
        match self.llm_provider.context_window(bare_model).await {
            Some(window) if window > 0 => window,
            _ => hermes_intelligence::model_metadata::get_model_context_length(bare_model),
        }
    }

    /// Build the token-based compressor. The summary call goes through the
    /// auxiliary client when one is set, otherwise through the main provider
    /// with the main model.
    async fn build_token_compressor(&self) -> crate::compression::ContextCompressor {
        use hermes_intelligence::auxiliary::{AuxiliaryClient, AuxiliarySource, ProviderCandidate};
        let (_, bare_model) = self.extract_provider_and_model(self.config.model.as_str());
        let window = self.main_context_window().await;
        let other = self
            .config
            .compression_model
            .as_deref()
            .filter(|_| self.auxiliary_client.is_none())
            .and_then(|spec| self.client_for(spec, &self.config.model));
        let summary_window = match &other {
            Some((client, model)) => match client.context_window(model).await {
                Some(size) if size > 0 => size,
                _ => hermes_intelligence::model_metadata::get_model_context_length(model),
            },
            None => window,
        };
        let auxiliary = self.auxiliary_client.clone().unwrap_or_else(|| {
            let (client, model) =
                other.unwrap_or_else(|| (self.llm_provider.clone(), bare_model.to_string()));
            Arc::new(
                AuxiliaryClient::builder()
                    .add_candidate(ProviderCandidate::new(
                        AuxiliarySource::Custom,
                        &model,
                        client,
                    ))
                    .build(),
            )
        });
        let settings = &self.config.compression;
        let mut config = crate::compression::CompressorConfig {
            context_length: window,
            summary_window,
            threshold_tokens_cap: self.config.compression_threshold_tokens,
            quiet_mode: self.config.quiet_mode,
            ..Default::default()
        };
        if let Some(share) = settings.threshold {
            config.threshold_percent = share;
        }
        if let Some(share) = settings.target_ratio {
            config.summary_target_ratio = share;
        }
        if let Some(count) = settings.protect_first_n {
            config.protect_first_n = count;
        }
        if let Some(count) = settings.protect_last_n {
            config.protect_last_n = count;
        }
        crate::compression::ContextCompressor::new(config, auxiliary)
    }

    /// The compressor of this conversation, built on first use.
    async fn token_compressor_in<'g>(
        &self,
        slot: &'g mut Option<crate::compression::ContextCompressor>,
    ) -> &'g mut crate::compression::ContextCompressor {
        if slot.is_none() {
            *slot = Some(self.build_token_compressor().await);
        }
        slot.as_mut().expect("filled above")
    }

    /// Compress `messages` once by request tokens: the path of the loop and of
    /// `/compress`. The caller shows the feed note. On `Err` nothing was
    /// dropped; when nothing could be compacted the history comes back as it
    /// was (old tool results are not pruned on their own).
    pub async fn compress_history(
        &self,
        messages: Vec<Message>,
    ) -> Result<crate::compression::CompressionOutcome, crate::compression::CompressionError> {
        use crate::compression::{estimate_messages_tokens, CompressionOutcome};
        let mut guard = self.token_compressor.lock().await;
        let compressor = self.token_compressor_in(&mut guard).await;
        let tokens_before = estimate_messages_tokens(&messages);
        let count_before = compressor.compression_count();
        let compressed = compressor
            .compress_checked(messages.clone(), Some(tokens_before))
            .await?;
        let compacted = compressor.compression_count() > count_before;
        if !compacted {
            return Ok(CompressionOutcome {
                messages,
                tokens_before,
                tokens_after: tokens_before,
                compacted: false,
            });
        }
        let tokens_after = estimate_messages_tokens(&compressed);
        // The old request size no longer holds; without this the next check
        // would trigger again at once. The constant part (system prompt, tool
        // schemas) stays in it: only the estimated drop of the history goes.
        compressor.note_compacted(tokens_before, tokens_after);
        Ok(CompressionOutcome {
            messages: compressed,
            tokens_before,
            tokens_after,
            compacted: true,
        })
    }

    /// Remember the prompt size of the last request (cache reads and writes
    /// included, as the provider reports them) for the compression check, and
    /// the whole usage of that request for the status line, with how long it
    /// took (`elapsed`, from the send to the last chunk). `history_estimate`
    /// is the estimate of the history that request carried: the next check
    /// adds what the history gained since.
    async fn note_prompt_usage(
        &self,
        usage: &UsageStats,
        history_estimate: u64,
        elapsed: Duration,
    ) {
        if let Ok(mut ledger) = self.usage_ledger.lock() {
            ledger.last = Some(usage.clone());
            let sum = merge_usage(ledger.session.take(), usage);
            ledger.session = Some(sum);
            let (count, total) = ledger
                .timing
                .map_or((0, Duration::ZERO), |timing| (timing.count, timing.total));
            ledger.timing = Some(RequestTiming {
                count: count.saturating_add(1),
                total: total + elapsed,
                last: elapsed,
                last_ended: Instant::now(),
            });
        }
        if !self.config.compression_enabled {
            return;
        }
        let mut guard = self.token_compressor.lock().await;
        let compressor = self.token_compressor_in(&mut guard).await;
        // First response of the conversation: a server that was down while
        // the compressor was built reported no window, and the table value
        // would stay for the whole session. A provider keeps the window it
        // read, so this second question costs no request.
        if compressor.last_prompt_tokens() == 0 && compressor.compression_count() == 0 {
            let fresh = self.build_token_compressor().await;
            if fresh.threshold_tokens() != compressor.threshold_tokens() {
                *compressor = fresh;
            }
        }
        compressor.record_real_prompt(usage.prompt_tokens, history_estimate);
    }

    /// Compress the history when the next request would reach the token
    /// threshold. `compression_enabled: false` turns this off (history
    /// unchanged); `preflight` additionally needs `preflight_context_compress`.
    /// A failed pass leaves `ctx` as it was and tells the user in the feed.
    async fn compress_context_if_needed(
        &self,
        ctx: &mut ContextManager,
        persist_user_idx: &mut Option<usize>,
        preflight: bool,
    ) {
        self.compress_context(ctx, persist_user_idx, preflight, false)
            .await;
    }

    /// The one pass after a context overflow of the provider: no threshold,
    /// no preflight switch and no pause of the automatic pass, because the
    /// request was refused as it stands. `compression_enabled: false` and
    /// the cooldown after a failed summary still hold.
    async fn compress_context_forced(
        &self,
        ctx: &mut ContextManager,
        persist_user_idx: &mut Option<usize>,
    ) -> CompressStep {
        self.compress_context(ctx, persist_user_idx, false, true)
            .await
    }

    async fn compress_context(
        &self,
        ctx: &mut ContextManager,
        persist_user_idx: &mut Option<usize>,
        preflight: bool,
        forced: bool,
    ) -> CompressStep {
        use crate::compression::{
            compression_failure_note, compression_paused_note, estimate_messages_tokens,
            AutomaticGate, CompressionError,
        };
        if !self.config.compression_enabled {
            return CompressStep::NotCompacted;
        }
        if preflight && !self.config.preflight_context_compress {
            return CompressStep::NotCompacted;
        }
        let messages = ctx.get_messages().to_vec();
        {
            let mut guard = self.token_compressor.lock().await;
            let compressor = self.token_compressor_in(&mut guard).await;
            if !forced {
                // The last real prompt plus what the history gained since
                // (tool results); with no response yet, the history estimate.
                let tokens =
                    compressor.estimated_prompt_tokens(estimate_messages_tokens(&messages));
                if !compressor.should_compress(Some(tokens)) {
                    return CompressStep::NotCompacted;
                }
                if let AutomaticGate::Blocked { announce } =
                    compressor.automatic_gate(Instant::now())
                {
                    drop(guard);
                    if announce {
                        self.emit_status("lifecycle", &compression_paused_note());
                    }
                    return CompressStep::NotCompacted;
                }
            }
            compressor.set_pre_compress_note(self.memory_pre_compress_note(&messages));
        }
        let kept_user = persist_user_idx.and_then(|i| messages.get(i).cloned());
        let compressed = tokio::select! {
            biased;
            // The flag stays set: the loop takes it at its next check and ends
            // the turn as interrupted, with the history not compressed.
            _ = self.interrupt.cancelled() => return CompressStep::Interrupted,
            compressed = self.compress_history(messages) => compressed,
        };
        match compressed {
            Ok(outcome) if outcome.compacted => {
                let note = outcome.note();
                tracing::info!(session = %self.logged_session(), "{note}");
                *ctx.get_messages_mut() = outcome.messages;
                *persist_user_idx =
                    kept_user.and_then(|m| ctx.get_messages().iter().rposition(|c| *c == m));
                self.emit_status("lifecycle", &note);
                CompressStep::Compacted
            }
            Ok(_) => CompressStep::NotCompacted,
            Err(CompressionError::CooldownActive(wait)) => {
                tracing::debug!("compression skipped, cooldown {wait:?}");
                CompressStep::NotCompacted
            }
            Err(err) => {
                tracing::warn!("compression failed: {err}");
                self.emit_status("lifecycle", &compression_failure_note(&err));
                CompressStep::NotCompacted
            }
        }
    }

    fn emit_status(&self, event_type: &str, message: &str) {
        if self.config.quiet_mode {
            return;
        }
        if let Some(cb) = self.callbacks.status_callback.as_ref() {
            cb(event_type, message);
        }
    }

    /// Warn when the next request comes close to the size that starts a
    /// compaction. Both numbers are tokens of the whole request, the same ones
    /// that `compress_context` compares.
    async fn warn_on_context_pressure(
        &self,
        ctx: &ContextManager,
        warned_tier: &mut f64,
        last_warn_at: &mut Option<Instant>,
        last_warn_percent: &mut f64,
    ) {
        if !self.config.compression_enabled {
            return;
        }
        let (tokens, threshold) = {
            let mut guard = self.token_compressor.lock().await;
            let compressor = self.token_compressor_in(&mut guard).await;
            let history = crate::compression::estimate_messages_tokens(ctx.get_messages());
            (
                compressor.estimated_prompt_tokens(history),
                compressor.threshold_tokens(),
            )
        };
        let progress = tokens as f64 / threshold.max(1) as f64;
        let tier = if progress >= 0.95 {
            0.95
        } else if progress >= 0.85 {
            0.85
        } else {
            0.0
        };
        if Self::should_emit_context_pressure_warning(
            progress,
            tier,
            warned_tier,
            last_warn_at,
            last_warn_percent,
        ) {
            let message = format!(
                "Context pressure {:.0}% of compaction threshold ({tokens} / {threshold} tokens)",
                progress * 100.0
            );
            tracing::warn!("{message}");
            self.emit_status("lifecycle", &message);
        }
    }

    fn should_emit_context_pressure_warning(
        progress_ratio: f64,
        tier: f64,
        warned_tier: &mut f64,
        last_warn_at: &mut Option<Instant>,
        last_warn_percent: &mut f64,
    ) -> bool {
        if tier <= 0.0 {
            return false;
        }
        let progress_percent = progress_ratio * 100.0;
        let now = Instant::now();
        const WARN_COOLDOWN_SECS: u64 = 20;
        const WARN_PERCENT_STEP: f64 = 5.0;

        let tier_upgraded = tier > *warned_tier;
        let cooldown_elapsed = last_warn_at
            .map(|t| now.duration_since(t) >= Duration::from_secs(WARN_COOLDOWN_SECS))
            .unwrap_or(true);
        let percent_advanced = (progress_percent - *last_warn_percent) >= WARN_PERCENT_STEP;

        if tier_upgraded || (cooldown_elapsed && percent_advanced) {
            if tier_upgraded {
                *warned_tier = tier;
            }
            *last_warn_at = Some(now);
            *last_warn_percent = progress_percent;
            return true;
        }
        false
    }

    fn assistant_visible_text(m: &Message) -> bool {
        m.content
            .as_deref()
            .map(str::trim)
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    }

    fn assistant_visible_text_after_think_blocks(m: &Message) -> bool {
        let Some(content) = m.content.as_deref() else {
            return false;
        };
        !strip_think_blocks_for_ack(content).trim().is_empty()
    }

    fn assistant_has_reasoning(m: &Message) -> bool {
        m.reasoning_content
            .as_deref()
            .map(str::trim)
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    }

    fn normalize_tool_call_arguments(tc: &mut ToolCall) -> Result<(), String> {
        let trimmed = tc.function.arguments.trim();
        if trimmed.is_empty() {
            tc.function.arguments = "{}".to_string();
            return Ok(());
        }
        serde_json::from_str::<Value>(trimmed)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn extra_body_for_api_mode(&self, api_mode: &ApiMode) -> Option<Value> {
        let mut body = self
            .config
            .extra_body
            .clone()
            .unwrap_or_else(|| serde_json::json!({}));
        if !body.is_object() {
            return self.config.extra_body.clone();
        }
        if !matches!(api_mode, ApiMode::CodexResponses)
            && body.get("strict_tool_calls").is_none()
            && body.get("strict_api").is_none()
            && body.get("provider_strict").is_none()
        {
            body["strict_api"] = Value::Bool(true);
        }
        Some(body)
    }

    // -- Retry-aware LLM call ---------------------------------------------

    fn call_llm_with_retry<'a>(
        &'a self,
        ctx: &'a ContextManager,
        tool_schemas: &'a [ToolSchema],
        route: Option<&'a TurnRuntimeRoute>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<hermes_core::LlmResponse, AgentError>>
                + Send
                + 'a,
        >,
    > {
        // An interrupt ends the request, a retry backoff and a fallback request
        // alike: dropping the inner future drops the provider future, which
        // ends a request that never answers.
        Box::pin(async move {
            tokio::select! {
                biased;
                _ = self.interrupt.cancelled() => Err(self.take_interrupt_error()),
                result = self.call_llm_with_retry_inner(ctx, tool_schemas, route) => result,
            }
        })
    }

    async fn call_llm_with_retry_inner(
        &self,
        ctx: &ContextManager,
        tool_schemas: &[ToolSchema],
        route: Option<&TurnRuntimeRoute>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let model = route
            .map(|r| r.model.as_str())
            .unwrap_or(self.config.model.as_str());
        let (_, request_model) = self.extract_provider_and_model(model);
        let (_, primary_request_model) =
            self.extract_provider_and_model(self.config.model.as_str());
        if let Some(rt) = route {
            if let Some(ref label) = rt.route_label {
                tracing::debug!(%label, model = %rt.model, ?rt.signature, "smart model route");
            }
            if rt.command.is_some() || !rt.args.is_empty() {
                tracing::debug!(command = ?rt.command, args = ?rt.args, "smart route process metadata");
            }
        }
        let api_messages = self.messages_for_api_call(ctx);
        let retry = &self.config.retry;
        let (effective_max_retries, effective_base_delay_ms) =
            (retry.max_retries, retry.base_delay_ms);
        let default_extra_body = self.extra_body_for_api_mode(&self.config.api_mode);

        for attempt in 0..=effective_max_retries {
            self.interrupt.check_interrupt()?;
            let pre_api_ctx = serde_json::json!({
                "attempt": attempt,
                "model": model,
                "stream": false,
                "route_label": route.and_then(|r| r.route_label.as_deref()),
            });
            let _ = self.invoke_hook(HookType::PreApiRequest, &pre_api_ctx);
            let result = if let Some(rt) = route {
                let (provider_name, model_name) = self.extract_provider_and_model(model);
                let mode = rt.api_mode.as_ref().unwrap_or(&self.config.api_mode);
                let extra_body_for_call = self.extra_body_for_api_mode(mode);
                let pool = self.credential_pool_for_route(rt);
                let routed_provider = self.build_runtime_provider(
                    rt.provider.as_deref().unwrap_or(provider_name.as_str()),
                    model_name,
                    rt.base_url.as_deref(),
                    rt.api_key_env.as_deref(),
                    None,
                    Some(mode),
                    pool,
                );
                match routed_provider {
                    Ok(provider) => {
                        provider
                            .chat_completion(
                                &api_messages,
                                tool_schemas,
                                self.config.max_tokens,
                                self.config.temperature,
                                Some(request_model),
                                extra_body_for_call.as_ref(),
                            )
                            .await
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Runtime route unavailable (reason={:?}), falling back to primary runtime: {}",
                            rt.routing_reason,
                            e
                        );
                        self.llm_provider
                            .chat_completion(
                                &api_messages,
                                tool_schemas,
                                self.config.max_tokens,
                                self.config.temperature,
                                Some(primary_request_model),
                                default_extra_body.as_ref(),
                            )
                            .await
                    }
                }
            } else {
                self.llm_provider
                    .chat_completion(
                        &api_messages,
                        tool_schemas,
                        self.config.max_tokens,
                        self.config.temperature,
                        Some(request_model),
                        default_extra_body.as_ref(),
                    )
                    .await
            };
            let post_api_ctx = match &result {
                Ok(response) => serde_json::json!({
                    "attempt": attempt,
                    "model": model,
                    "stream": false,
                    "ok": true,
                    "finish_reason": response.finish_reason,
                    "has_tool_calls": response
                        .message
                        .tool_calls
                        .as_ref()
                        .is_some_and(|calls| !calls.is_empty()),
                }),
                Err(err) => serde_json::json!({
                    "attempt": attempt,
                    "model": model,
                    "stream": false,
                    "ok": false,
                    "error": err.to_string(),
                }),
            };
            let _ = self.invoke_hook(HookType::PostApiRequest, &post_api_ctx);

            match result {
                Ok(response) => return Ok(response),
                Err(e) => {
                    let err_str = e.to_string();
                    let class = classify_failure(&e);
                    // The whole text: the request id stands at its end.
                    tracing::warn!(
                        model = %model,
                        attempt,
                        error_class = ?class,
                        error = %err_str,
                        "LLM request failed"
                    );
                    if matches!(e, AgentError::AuthFailed(_)) {
                        return Err(e);
                    }
                    if matches!(e, AgentError::Refused { .. }) {
                        let Some((client, fallback)) = self.fallback_after_refusal(&e, model)
                        else {
                            return Err(e);
                        };
                        return client
                            .chat_completion(
                                &api_messages,
                                tool_schemas,
                                self.config.max_tokens,
                                self.config.temperature,
                                Some(&fallback),
                                default_extra_body.as_ref(),
                            )
                            .await;
                    }

                    match class {
                        ErrorClass::Auth | ErrorClass::Fatal => {
                            return Err(AgentError::LlmApi(err_str));
                        }
                        ErrorClass::ContextOverflow => {
                            return Err(AgentError::LlmApi(err_str));
                        }
                        ErrorClass::RateLimit | ErrorClass::Retryable => {
                            if attempt >= effective_max_retries {
                                let Some((client, fallback)) = self.fallback_client(model) else {
                                    return Err(AgentError::LlmApi(err_str));
                                };
                                tracing::info!(
                                    "All retries exhausted on {}. Trying fallback: {}",
                                    model,
                                    fallback
                                );
                                let fallback_result = client
                                    .chat_completion(
                                        &api_messages,
                                        tool_schemas,
                                        self.config.max_tokens,
                                        self.config.temperature,
                                        Some(&fallback),
                                        default_extra_body.as_ref(),
                                    )
                                    .await;
                                return fallback_result.map_err(|e| {
                                    tracing::warn!(model = %fallback, error = %e, "LLM fallback request failed");
                                    AgentError::LlmApi(e.to_string())
                                });
                            }
                            let delay = retry_delay(
                                &e,
                                attempt,
                                effective_base_delay_ms,
                                retry.max_delay_ms,
                            );
                            tracing::info!(
                                "Retrying in {}ms (attempt {}/{})",
                                delay.as_millis(),
                                attempt + 1,
                                effective_max_retries
                            );
                            self.emit_status(
                                "lifecycle",
                                &retry_notice(delay, attempt, effective_max_retries, &err_str),
                            );
                            sleep(delay).await;
                        }
                    }
                }
            }
        }
        unreachable!()
    }

    fn assemble_stream_assistant_message(
        content: &str,
        reasoning_content: &str,
        tool_calls: &[ToolCall],
    ) -> Message {
        if tool_calls.is_empty() || tool_calls.iter().all(|tc| tc.function.name.is_empty()) {
            let mut m = Message::assistant(content.to_string());
            if !reasoning_content.is_empty() {
                m.reasoning_content = Some(reasoning_content.to_string());
            }
            m
        } else {
            let content_opt = if content.is_empty() {
                None
            } else {
                Some(content.to_string())
            };
            let mut m = Message::assistant_with_tool_calls(content_opt, tool_calls.to_vec());
            if !reasoning_content.is_empty() {
                m.reasoning_content = Some(reasoning_content.to_string());
            }
            m
        }
    }

    /// Apply one streaming [`StreamChunk`] during [`Self::collect_stream_llm_response`].
    /// `shown` keeps text and reasoning the consumer already saw (from a failed
    /// attempt) away from the callbacks; `content` and `reasoning_content` still
    /// get all of it. `on_chunk` and the callbacks get the same text.
    #[allow(clippy::too_many_arguments)]
    fn apply_stream_collect_chunk(
        &self,
        mut chunk: StreamChunk,
        content: &mut String,
        reasoning_content: &mut String,
        tool_calls: &mut Vec<ToolCall>,
        last_usage: &mut Option<UsageStats>,
        finish_reason: &mut Option<String>,
        shown: &mut ShownStream,
        on_chunk: &(dyn Fn(StreamChunk) + Send + Sync),
    ) {
        // What the consumer gets instead of the text / reasoning of this chunk,
        // when that is not the chunk's own text.
        let mut text_for_consumer: Option<String> = None;
        let mut thinking_for_consumer: Option<String> = None;
        if let Some(ref delta) = chunk.delta {
            if let Some(ref text) = delta.content {
                content.push_str(text);
                let unseen = shown.answer.unseen(text);
                if !unseen.is_empty() {
                    if let Some(ref cb) = self.callbacks.on_stream_delta {
                        cb(&unseen);
                    }
                }
                if unseen != text.as_str() {
                    text_for_consumer = Some(unseen.into_owned());
                }
            }
            if let Some(ref extra) = delta.extra {
                if let Some(thinking) = extra.get("thinking").and_then(|v| v.as_str()) {
                    reasoning_content.push_str(thinking);
                    let unseen = shown.reasoning.unseen(thinking);
                    if !unseen.is_empty() {
                        if let Some(ref cb) = self.callbacks.on_thinking {
                            cb(&unseen);
                        }
                    }
                    if unseen != thinking {
                        thinking_for_consumer = Some(unseen.into_owned());
                    }
                }
            }
            if let Some(ref tc_deltas) = delta.tool_calls {
                for tcd in tc_deltas {
                    let idx = tcd.index as usize;
                    while tool_calls.len() <= idx {
                        tool_calls.push(ToolCall {
                            id: String::new(),
                            function: hermes_core::FunctionCall {
                                name: String::new(),
                                arguments: String::new(),
                            },
                        });
                    }
                    if let Some(ref id) = tcd.id {
                        tool_calls[idx].id = id.clone();
                    }
                    if let Some(ref fc) = tcd.function {
                        if let Some(ref name) = fc.name {
                            tool_calls[idx].function.name = name.clone();
                        }
                        if let Some(ref args) = fc.arguments {
                            tool_calls[idx].function.arguments.push_str(args);
                        }
                    }
                }
            }
        }

        if let Some(ref usage) = chunk.usage {
            *last_usage = Some(usage.clone());
        }
        if let Some(ref fr) = chunk.finish_reason {
            *finish_reason = Some(fr.clone());
        }

        if let Some(delta) = chunk.delta.as_mut() {
            if let Some(text) = text_for_consumer {
                delta.content = Some(text).filter(|text| !text.is_empty());
            }
            // Only the `thinking` key changes; the other keys of `extra` stay.
            if let Some(thinking) = thinking_for_consumer {
                if let Some(extra) = delta.extra.as_mut().and_then(|v| v.as_object_mut()) {
                    if thinking.is_empty() {
                        extra.remove("thinking");
                    } else {
                        extra.insert("thinking".to_string(), Value::String(thinking));
                    }
                }
            }
        }

        on_chunk(chunk);
    }

    /// [`Self::collect_stream_llm_response`] with the HTTP retry policy of
    /// [`Self::call_llm_with_retry`]: a rate limit or a server error is retried
    /// with backoff and a notice, as a stream again. Text the failed attempt
    /// already showed is not shown a second time, and an attempt that says
    /// something else is shown whole after a break (see [`ShownText`]). An
    /// interrupt ends the backoff and comes back as the interrupted outcome.
    async fn collect_stream_with_retry(
        &self,
        ctx: &ContextManager,
        tool_schemas: &[ToolSchema],
        route: Option<&TurnRuntimeRoute>,
        active_model: &str,
        on_chunk: &(dyn Fn(StreamChunk) + Send + Sync),
    ) -> Result<StreamCollectOutcome, AgentError> {
        let retry = &self.config.retry;
        let mut attempt = 0;
        let mut shown = ShownStream::default();
        let mut fallback = None;
        loop {
            shown.next_attempt();
            let result = self
                .collect_stream_llm_response(
                    ctx,
                    tool_schemas,
                    route,
                    active_model,
                    fallback.as_ref(),
                    &mut shown,
                    on_chunk,
                )
                .await;
            let Err(err) = &result else { return result };
            if fallback.is_none() && matches!(err, AgentError::Refused { .. }) {
                fallback = self.fallback_after_refusal(err, active_model);
                if fallback.is_some() {
                    continue;
                }
            }
            let err_str = err.to_string();
            let retryable = matches!(
                classify_failure(err),
                ErrorClass::RateLimit | ErrorClass::Retryable
            );
            if retryable && attempt >= retry.max_retries && fallback.is_none() {
                if let Some(next) = self.fallback_client(active_model) {
                    let note = format!(
                        "All retries exhausted on {active_model}. Trying fallback: {}",
                        next.1
                    );
                    tracing::warn!(error = %err_str, "{note}");
                    self.emit_status("lifecycle", &note);
                    fallback = Some(next);
                    continue;
                }
            }
            if attempt >= retry.max_retries || !retryable {
                tracing::warn!(model = %active_model, attempt, error = %err_str, "LLM stream failed");
                return result;
            }
            let delay = retry_delay(err, attempt, retry.base_delay_ms, retry.max_delay_ms);
            tracing::warn!(
                model = %active_model,
                attempt,
                error = %err_str,
                "LLM stream error, retrying in {}ms",
                delay.as_millis()
            );
            self.emit_status(
                "lifecycle",
                &retry_notice(delay, attempt, retry.max_retries, &err_str),
            );
            // The wait ends at an interrupt; what the failed attempt showed stays
            // as the partial answer: the text of one attempt, never a mix.
            tokio::select! {
                biased;
                _ = self.interrupt.cancelled() => {}
                _ = sleep(delay) => {}
            }
            if self.interrupt.take_interrupt_graceful().is_some() {
                return Ok(Self::interrupted_stream_outcome(
                    &shown.answer.text,
                    "",
                    None,
                    active_model,
                ));
            }
            attempt += 1;
        }
    }

    /// Collect one streaming completion into [`LlmResponse`] (one attempt of
    /// [`Self::collect_stream_with_retry`]). An interrupt ends the wait for the
    /// next chunk, even when the stream stays silent; dropping the stream ends
    /// the request.
    async fn collect_stream_llm_response(
        &self,
        ctx: &ContextManager,
        tool_schemas: &[ToolSchema],
        route: Option<&TurnRuntimeRoute>,
        active_model: &str,
        fallback: Option<&(Arc<dyn LlmProvider>, String)>,
        shown: &mut ShownStream,
        on_chunk: &(dyn Fn(StreamChunk) + Send + Sync),
    ) -> Result<StreamCollectOutcome, AgentError> {
        let api_messages = self.messages_for_api_call(ctx);
        let default_extra_body = self.extra_body_for_api_mode(&self.config.api_mode);
        let active_model = fallback.map_or(active_model, |(_, model)| model.as_str());
        let (_, active_request_model) = self.extract_provider_and_model(active_model);
        let (_, primary_request_model) =
            self.extract_provider_and_model(self.config.model.as_str());
        let mut stream = if let Some((client, model)) = fallback {
            client.chat_completion_stream(
                &api_messages,
                tool_schemas,
                self.config.max_tokens,
                self.config.temperature,
                Some(model),
                default_extra_body.as_ref(),
            )
        } else if let Some(rt) = route {
            let (provider_name, model_name) = self.extract_provider_and_model(active_model);
            let mode = rt.api_mode.as_ref().unwrap_or(&self.config.api_mode);
            let extra_body_for_call = self.extra_body_for_api_mode(mode);
            let pool = self.credential_pool_for_route(rt);
            match self.build_runtime_provider(
                rt.provider.as_deref().unwrap_or(provider_name.as_str()),
                model_name,
                rt.base_url.as_deref(),
                rt.api_key_env.as_deref(),
                None,
                Some(mode),
                pool,
            ) {
                Ok(provider) => provider.chat_completion_stream(
                    &api_messages,
                    tool_schemas,
                    self.config.max_tokens,
                    self.config.temperature,
                    Some(model_name),
                    extra_body_for_call.as_ref(),
                ),
                Err(e) => {
                    tracing::warn!(
                        "Runtime route unavailable (reason={:?}) for stream, falling back to primary runtime: {}",
                        rt.routing_reason,
                        e
                    );
                    self.llm_provider.chat_completion_stream(
                        &api_messages,
                        tool_schemas,
                        self.config.max_tokens,
                        self.config.temperature,
                        Some(primary_request_model),
                        default_extra_body.as_ref(),
                    )
                }
            }
        } else {
            self.llm_provider.chat_completion_stream(
                &api_messages,
                tool_schemas,
                self.config.max_tokens,
                self.config.temperature,
                Some(active_request_model),
                default_extra_body.as_ref(),
            )
        };

        let mut content = String::new();
        let mut reasoning_content = String::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        let mut last_usage: Option<UsageStats> = None;
        let mut finish_reason: Option<String> = None;

        let activity_secs = self.config.stream_activity_interval_secs;

        if activity_secs == 0 {
            loop {
                let next = tokio::select! {
                    biased;
                    _ = self.interrupt.cancelled() => {
                        let _ = self.interrupt.take_interrupt_graceful();
                        return Ok(Self::interrupted_stream_outcome(
                            &content,
                            &reasoning_content,
                            last_usage.clone(),
                            active_model,
                        ));
                    }
                    next = stream.next() => next,
                };
                let Some(chunk_result) = next else { break };
                if self.interrupt.take_interrupt_graceful().is_some() {
                    return Ok(Self::interrupted_stream_outcome(
                        &content,
                        &reasoning_content,
                        last_usage.clone(),
                        active_model,
                    ));
                }
                let chunk = chunk_result?;
                self.apply_stream_collect_chunk(
                    chunk,
                    &mut content,
                    &mut reasoning_content,
                    &mut tool_calls,
                    &mut last_usage,
                    &mut finish_reason,
                    shown,
                    on_chunk,
                );
            }
        } else {
            const IDLE_ARM_MAX: Duration = Duration::from_secs(86_400);
            let first_dur = Duration::from_secs(activity_secs);
            let stall_secs = self.config.stream_activity_stall_secs;
            let stall_dur = Duration::from_secs(stall_secs);

            'silence_watch: loop {
                let mut idle = Box::pin(sleep(first_dur));
                let mut warm_notice_sent = false;
                let mut stall_notice_sent = false;
                loop {
                    tokio::select! {
                        biased;
                        _ = self.interrupt.cancelled() => {
                            let _ = self.interrupt.take_interrupt_graceful();
                            return Ok(Self::interrupted_stream_outcome(
                                &content,
                                &reasoning_content,
                                last_usage.clone(),
                                active_model,
                            ));
                        }
                        chunk_opt = stream.next() => {
                            match chunk_opt {
                                None => break 'silence_watch,
                                Some(chunk_result) => {
                                    if self.interrupt.take_interrupt_graceful().is_some() {
                                        return Ok(Self::interrupted_stream_outcome(
                                            &content,
                                            &reasoning_content,
                                            last_usage.clone(),
                                            active_model,
                                        ));
                                    }
                                    let chunk = chunk_result?;
                                    self.apply_stream_collect_chunk(
                                        chunk,
                                        &mut content,
                                        &mut reasoning_content,
                                        &mut tool_calls,
                                        &mut last_usage,
                                        &mut finish_reason,
                                        shown,
                                        on_chunk,
                                    );
                                    continue 'silence_watch;
                                }
                            }
                        }
                        _ = idle.as_mut() => {
                            if !warm_notice_sent {
                                self.emit_status(
                                    "activity",
                                    "Still waiting for the model…",
                                );
                                warm_notice_sent = true;
                                if stall_secs > 0 {
                                    idle.as_mut()
                                        .reset(tokio::time::Instant::now() + stall_dur);
                                } else {
                                    idle.as_mut()
                                        .reset(tokio::time::Instant::now() + IDLE_ARM_MAX);
                                }
                            } else if stall_secs > 0 && !stall_notice_sent {
                                self.emit_status(
                                    "activity",
                                    "Still no model output — the stream may be stuck.",
                                );
                                stall_notice_sent = true;
                                idle.as_mut()
                                    .reset(tokio::time::Instant::now() + IDLE_ARM_MAX);
                            } else {
                                idle.as_mut()
                                    .reset(tokio::time::Instant::now() + IDLE_ARM_MAX);
                            }
                        }
                    }
                }
            }
        }

        let has_truncated_tool_args = tool_calls.iter().any(|tc| {
            let trimmed = tc.function.arguments.trim();
            !trimmed.is_empty() && serde_json::from_str::<Value>(trimmed).is_err()
        });
        if has_truncated_tool_args {
            finish_reason = Some("length".to_string());
        }

        let mut message =
            Self::assemble_stream_assistant_message(&content, &reasoning_content, &tool_calls);
        // The signature goes into the message: a saved session must send the thought back.
        if let Some((thinking, signature)) = message
            .tool_calls
            .as_ref()
            .and_then(|calls| calls.first())
            .and_then(|call| crate::provider::signed_thinking(&call.id))
        {
            message.reasoning_content = Some(thinking).filter(|t| !t.is_empty());
            message.reasoning_signature = Some(signature);
        }

        Ok(StreamCollectOutcome::Complete(LlmResponse {
            message,
            usage: last_usage,
            model: active_model.to_string(),
            finish_reason,
        }))
    }

    /// Run the agent loop (non-streaming).
    ///
    /// Sends the initial messages to the LLM, then iteratively:
    /// - Executes any tool calls the LLM makes
    /// - Feeds results back as tool messages
    /// - Stops when the LLM responds without tool calls, or max turns exceeded
    pub async fn run(
        &self,
        messages: Vec<Message>,
        tools: Option<Vec<ToolSchema>>,
    ) -> Result<AgentResult, AgentError> {
        self.logged_turn(
            messages.len(),
            last_user_text(&messages),
            self.plain_turn(messages, tools),
        )
        .await
    }

    async fn plain_turn(
        &self,
        messages: Vec<Message>,
        tools: Option<Vec<ToolSchema>>,
    ) -> Result<AgentResult, AgentError> {
        let mut ctx = ContextManager::default_budget();
        let mut tool_errors: Vec<hermes_core::ToolErrorRecord> = Vec::new();
        let session_id = self.config.session_id.as_deref().unwrap_or("");
        let mut messages = messages;
        for msg in messages.iter_mut() {
            if let Some(ref mut c) = msg.content {
                *c = sanitize_surrogates(c).into_owned();
            }
        }
        strip_budget_warnings_from_messages(&mut messages);

        let task_hint = messages
            .iter()
            .rev()
            .find(|m| matches!(m.role, hermes_core::MessageRole::User))
            .and_then(|m| m.content.clone())
            .unwrap_or_default();

        // Determine which tools to expose
        let tool_schemas: Vec<ToolSchema> =
            sorted_by_name(tools.unwrap_or_else(|| self.tool_registry.schemas()));

        // Build and inject system prompt (or reuse SQLite-cached prompt for session continuity)
        let (system_content, restored_system) =
            self.resolve_initial_system_prompt(&task_hint, &tool_schemas);
        ctx.add_message(Message::system(&system_content));

        let mut session_started_hooks_fired = false;
        if !restored_system {
            let hook_ctx = serde_json::json!({
                "session_id": self.config.session_id,
                "model": self.config.model,
            });
            let _results = self.invoke_hook(HookType::OnSessionStart, &hook_ctx);
            self.inject_hook_context(&_results, &mut ctx);
            session_started_hooks_fired = true;
        }

        // Add initial messages
        for msg in messages {
            ctx.add_message(msg);
        }
        stamp_turn_message(ctx.get_messages_mut());
        self.hydrate_todo_store(&ctx);
        self.fire_start_hooks(&mut ctx, restored_system).await?;

        let mut persist_user_idx = if self.config.persist_user_message.is_some() {
            ctx.get_messages()
                .iter()
                .enumerate()
                .rfind(|(_, m)| m.role == MessageRole::User)
                .map(|(i, _)| i)
        } else {
            None
        };
        let mut codex_ack_continuations: u32 = 0;
        let mut cut_continuations: u32 = 0;

        let mut review_memory_at_end = false;
        // A planning turn is not counted: its review cannot start (see
        // `spawn_background_review`), and the interval would be lost.
        if self.config.memory_nudge_interval > 0
            && self.active_tool_block().is_none()
            && self.tool_registry.names().iter().any(|n| n == "memory")
        {
            if let Ok(mut c) = self.evolution_counters.lock() {
                c.turns_since_memory = c.turns_since_memory.saturating_add(1);
                if c.turns_since_memory >= self.config.memory_nudge_interval {
                    review_memory_at_end = true;
                    c.turns_since_memory = 0;
                }
            }
        }

        // Memory prefetch for first user message
        let first_user = ctx
            .get_messages()
            .iter()
            .rfind(|m| matches!(m.role, hermes_core::MessageRole::User))
            .and_then(|m| m.content.clone())
            .unwrap_or_default();
        let mem_ctx_raw = self.memory_prefetch(&first_user, session_id);
        if !mem_ctx_raw.is_empty() {
            ctx.add_message(Message::system(&mem_ctx_raw));
        }

        self.compress_context_if_needed(&mut ctx, &mut persist_user_idx, true)
            .await;

        let mut total_turns: u32 = 0;
        let mut _total_api_time_ms: u64 = 0;
        let mut _total_tool_time_ms: u64 = 0;
        let mut accumulated_usage: Option<UsageStats> = None;
        let mut session_cost_usd: f64 = 0.0;
        let mut cost_warned = false;
        let mut forced_runtime_route: Option<TurnRuntimeRoute> = None;
        let mut last_checkpoint_messages: Option<Vec<Message>> = None;
        let mut invalid_tool_retries: u32 = 0;
        let mut invalid_json_retries: u32 = 0;
        // Context overflow: one forced compaction and one repeat per user turn.
        // `overflow_first` holds the error of the request being repeated.
        let mut overflow_recovered = false;
        let mut overflow_first: Option<AgentError> = None;
        let mut last_content_with_tools: Option<String> = None;
        let mut context_pressure_warned_at: f64 = 0.0;
        let mut context_pressure_last_warn_at: Option<Instant> = None;
        let mut context_pressure_last_warn_percent: f64 = 0.0;

        loop {
            if self.interrupt.take_interrupt_graceful().is_some() {
                return Ok(self.graceful_interrupt_result(
                    &ctx,
                    total_turns,
                    &tool_errors,
                    accumulated_usage.clone(),
                    session_cost_usd,
                    session_started_hooks_fired,
                    persist_user_idx,
                ));
            }

            // The program watches the subscription window between two model requests. A
            // sub-agent at the stop ends here, without a model request.
            if let Some(left) = self.urgent_check(&mut ctx).await {
                let error = Self::urgent_child_end(&mut ctx, left);
                let mut result = self.finalize_agent_result(
                    &ctx,
                    total_turns,
                    &tool_errors,
                    accumulated_usage,
                    session_cost_usd,
                    session_started_hooks_fired,
                    persist_user_idx,
                    false,
                    false,
                );
                result.error = Some(error);
                return Ok(result);
            }
            // `/steer` pre-API drain — inject into last tool result before the next LLM call.
            self.pre_api_apply_pending_steer(&mut ctx);
            self.publish_history(&ctx, persist_user_idx);

            if total_turns >= self.config.max_turns {
                tracing::warn!(
                    "Max turns ({}) exceeded, requesting final summary",
                    self.config.max_turns
                );
                // A failed summary must not lose the work of the turn.
                let error = match self.handle_max_iterations(&mut ctx).await {
                    Ok(summary) => {
                        if let Some(msg) = summary {
                            ctx.add_message(msg);
                        }
                        None
                    }
                    Err(e) => {
                        let error =
                            format!("Turn limit reached and the summary request failed: {e}");
                        // Callers show the last answer, so the failure is one.
                        ctx.add_message(Message::assistant(error.clone()));
                        Some(error)
                    }
                };
                let mut result = self.finalize_agent_result(
                    &ctx,
                    total_turns,
                    &tool_errors,
                    accumulated_usage,
                    session_cost_usd,
                    session_started_hooks_fired,
                    persist_user_idx,
                    false,
                    false,
                );
                result.error = error;
                return Ok(result);
            }

            total_turns += 1;
            tracing::debug!("Agent turn {}", total_turns);

            // Refresh oauth-backed runtime credentials before routing/provider selection.
            self.refresh_oauth_store_tokens_if_needed().await;

            // Skill nudge counter — Python `run_agent.py`: increment at the start of each inner API iteration.
            if self.config.skill_creation_nudge_interval > 0
                && self
                    .tool_registry
                    .names()
                    .iter()
                    .any(|n| n == "skill_manage")
            {
                if let Ok(mut c) = self.evolution_counters.lock() {
                    c.iters_since_skill = c.iters_since_skill.saturating_add(1);
                }
            }

            if self.config.checkpoint_interval_turns > 0
                && (total_turns - 1).is_multiple_of(self.config.checkpoint_interval_turns)
            {
                last_checkpoint_messages = Some(ctx.get_messages().to_vec());
            }

            // Notify memory + plugins of new turn
            self.memory_on_turn_start(total_turns, "");

            // Memory sync at flush interval
            if total_turns.is_multiple_of(self.config.memory_flush_interval) && total_turns > 0 {
                let msgs = ctx.get_messages();
                let (u, a) = extract_last_user_assistant(msgs);
                self.memory_sync(&u, &a, session_id);
            }

            // --- Pre-LLM hook ---
            let turn_runtime_route = forced_runtime_route
                .clone()
                .or_else(|| self.resolve_smart_runtime_route(ctx.get_messages()));
            let active_model = turn_runtime_route
                .as_ref()
                .map(|r| r.model.as_str())
                .unwrap_or(self.config.model.as_str());
            let hook_ctx = serde_json::json!({"turn": total_turns, "model": active_model});
            let pre_results = self.invoke_hook(HookType::PreLlmCall, &hook_ctx);
            self.inject_hook_context(&pre_results, &mut ctx);

            // --- LLM API call with transport retry + semantic empty/thinking recovery (Python parity) ---
            let api_start = Instant::now();
            let mut inner_empty = 0u32;
            let mut inner_thinking = 0u32;
            let mut turn_usage_acc: Option<UsageStats> = None;
            let response = loop {
                if self.interrupt.take_interrupt_graceful().is_some() {
                    return Ok(self.graceful_interrupt_result(
                        &ctx,
                        total_turns,
                        &tool_errors,
                        accumulated_usage.clone(),
                        session_cost_usd,
                        session_started_hooks_fired,
                        persist_user_idx,
                    ));
                }
                let request_start = Instant::now();
                let r = match self
                    .call_llm_with_retry(&ctx, &tool_schemas, turn_runtime_route.as_ref())
                    .await
                {
                    Ok(r) => {
                        overflow_first = None;
                        r
                    }
                    Err(AgentError::Interrupted { .. }) => {
                        return Ok(self.graceful_interrupt_result(
                            &ctx,
                            total_turns,
                            &tool_errors,
                            accumulated_usage.clone(),
                            session_cost_usd,
                            session_started_hooks_fired,
                            persist_user_idx,
                        ));
                    }
                    Err(e) => {
                        if !(self.config.compression_enabled
                            && classify_failure(&e) == ErrorClass::ContextOverflow)
                        {
                            return Err(e);
                        }
                        if overflow_recovered {
                            // The repeat was refused too: the first error names the cause.
                            return Err(overflow_first.take().unwrap_or(e));
                        }
                        overflow_recovered = true;
                        match self
                            .compress_context_forced(&mut ctx, &mut persist_user_idx)
                            .await
                        {
                            CompressStep::NotCompacted => return Err(e),
                            // An interrupt is taken by the check at the top.
                            CompressStep::Compacted | CompressStep::Interrupted => {
                                overflow_first = Some(e);
                                continue;
                            }
                        }
                    }
                };
                self.log_response(&r, request_start.elapsed());
                if let Some(ref u) = r.usage {
                    turn_usage_acc = Some(merge_usage(turn_usage_acc, u));
                    self.note_prompt_usage(
                        u,
                        crate::compression::estimate_messages_tokens(ctx.get_messages()),
                        request_start.elapsed(),
                    )
                    .await;
                }

                let has_tools = r
                    .message
                    .tool_calls
                    .as_ref()
                    .is_some_and(|tc| !tc.is_empty());
                if has_tools {
                    break r;
                }
                if Self::assistant_visible_text(&r.message) {
                    break r;
                }
                if Self::assistant_has_reasoning(&r.message)
                    && inner_thinking < self.config.thinking_prefill_max_retries
                {
                    inner_thinking += 1;
                    self.emit_status(
                        "lifecycle",
                        &format!(
                            "Reasoning-only response — retrying ({}/{})",
                            inner_thinking, self.config.thinking_prefill_max_retries
                        ),
                    );
                    if inner_thinking == 1 {
                        ctx.add_message(Message::user(THOUGHT_ONLY_NUDGE));
                    }
                    continue;
                }
                if !Self::assistant_has_reasoning(&r.message)
                    && inner_empty < self.config.empty_content_max_retries
                {
                    inner_empty += 1;
                    tracing::warn!(
                        "empty assistant response — retrying ({}/{})",
                        inner_empty,
                        self.config.empty_content_max_retries
                    );
                    self.emit_status(
                        "lifecycle",
                        &format!(
                            "Empty assistant response — retrying ({}/{})",
                            inner_empty, self.config.empty_content_max_retries
                        ),
                    );
                    continue;
                }
                break r;
            };
            remove_thought_nudges(ctx.get_messages_mut());
            let api_elapsed = api_start.elapsed().as_millis() as u64;
            _total_api_time_ms += api_elapsed;

            // --- Post-LLM hook ---
            let post_ctx = serde_json::json!({
                "turn": total_turns,
                "api_time_ms": api_elapsed,
                "has_tool_calls": response.message.tool_calls.as_ref().is_some_and(|tc| !tc.is_empty()),
            });
            let post_results = self.invoke_hook(HookType::PostLlmCall, &post_ctx);
            self.inject_hook_context(&post_results, &mut ctx);

            // Accumulate usage (merged across semantic-retried sub-calls)
            if let Some(ref usage) = turn_usage_acc {
                accumulated_usage = Some(merge_usage(accumulated_usage, usage));
                if let Some(cost) =
                    estimate_usage_cost_usd(usage, response.model.as_str(), &self.config)
                {
                    session_cost_usd += cost;
                }
            }

            if let Some(limit) = self.config.max_cost_usd {
                if !cost_warned
                    && session_cost_usd >= limit * self.config.cost_guard_degrade_at_ratio
                {
                    cost_warned = true;
                    if forced_runtime_route.is_none() {
                        if let Some(model) = self.resolve_cost_degrade_model() {
                            forced_runtime_route = Some(self.turn_route_cost_guard(model.clone()));
                            ctx.add_message(Message::system(format!(
                                "Cost guard: session spend is now ${:.4}/${:.4}. Switching to cheaper model `{}`.",
                                session_cost_usd, limit, model
                            )));
                        } else {
                            ctx.add_message(Message::system(format!(
                                "Cost guard warning: session spend is now ${:.4}/${:.4}.",
                                session_cost_usd, limit
                            )));
                        }
                    }
                }
                if session_cost_usd >= limit {
                    ctx.add_message(Message::system(format!(
                        "Cost guard tripped: session spend ${:.4} exceeded max_cost_usd ${:.4}. Stopping loop.",
                        session_cost_usd, limit
                    )));
                    return Ok(self.finalize_agent_result(
                        &ctx,
                        total_turns,
                        &tool_errors,
                        accumulated_usage,
                        session_cost_usd,
                        session_started_hooks_fired,
                        persist_user_idx,
                        false,
                        false,
                    ));
                }
            }

            let history_includes_tool = ctx
                .get_messages()
                .iter()
                .any(|m| m.role == MessageRole::Tool);
            let mut assistant_msg = response.message.clone();
            assistant_msg.finish_reason = response.finish_reason.clone();
            let tool_calls = assistant_msg.tool_calls.clone();
            ctx.add_message(assistant_msg.clone());
            if let Some(text) = assistant_msg.content.as_deref().filter(|t| !t.is_empty()) {
                if let Ok(mut ledger) = self.usage_ledger.lock() {
                    ledger.reply = Some(text.to_owned());
                }
            }
            if assistant_msg
                .tool_calls
                .as_ref()
                .is_some_and(|v| !v.is_empty())
                && Self::assistant_visible_text_after_think_blocks(&assistant_msg)
            {
                last_content_with_tools = assistant_msg
                    .content
                    .as_deref()
                    .map(strip_think_blocks_for_ack)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
            }

            // Step complete callback
            if let Some(ref cb) = self.callbacks.on_step_complete {
                cb(total_turns);
            }
            if let Some(ref cb) = self.callbacks.on_reply {
                cb(&assistant_msg);
            }

            // If no tool calls, the agent is done
            let tool_calls = match tool_calls {
                Some(calls) if !calls.is_empty() => calls,
                _ => {
                    if self.config.api_mode == ApiMode::CodexResponses
                        && !tool_schemas.is_empty()
                        && codex_ack_continuations < 2
                        && looks_like_codex_intermediate_ack(
                            &task_hint,
                            assistant_msg.content.as_deref().unwrap_or(""),
                            history_includes_tool,
                        )
                    {
                        codex_ack_continuations += 1;
                        ctx.add_message(Message::user(CODEX_CONTINUE_USER_MESSAGE));
                        continue;
                    }
                    let cut = response.finish_reason.as_deref() == Some("length");
                    if cut
                        && Self::assistant_visible_text_after_think_blocks(&assistant_msg)
                        && cut_continuations < MAX_CUT_ANSWER_CONTINUATIONS
                    {
                        cut_continuations += 1;
                        self.emit_status(
                            "lifecycle",
                            &format!("Answer cut by the output limit — continuing ({cut_continuations}/{MAX_CUT_ANSWER_CONTINUATIONS})"),
                        );
                        ctx.add_message(Message::user(CONTINUE_CUT_ANSWER));
                        continue;
                    }
                    let error = self.settle_final_answer(
                        &mut ctx,
                        &assistant_msg,
                        cut,
                        &mut last_content_with_tools,
                    );
                    tracing::debug!("No tool calls in response, turn ends");
                    // Final memory sync
                    let (u, a) = extract_last_user_assistant(ctx.get_messages());
                    self.memory_sync(&u, &a, session_id);
                    self.spawn_background_review(
                        total_turns,
                        &ctx,
                        review_memory_at_end,
                        &tool_schemas,
                    );
                    let mut result = self.finalize_agent_result(
                        &ctx,
                        total_turns,
                        &tool_errors,
                        accumulated_usage,
                        session_cost_usd,
                        session_started_hooks_fired,
                        persist_user_idx,
                        error.is_none(),
                        false,
                    );
                    result.error = error;
                    return Ok(result);
                }
            };

            codex_ack_continuations = 0;

            // Deduplicate tool calls
            let mut tool_calls = Self::deduplicate_tool_calls(&tool_calls);
            for tc in &mut tool_calls {
                self.repair_tool_call(tc);
                self.hydrate_session_search_args(tc);
            }
            let invalid_tool_calls: Vec<String> = tool_calls
                .iter()
                .filter(|tc| self.tool_registry.get(&tc.function.name).is_none())
                .map(|tc| tc.function.name.clone())
                .collect();
            if !invalid_tool_calls.is_empty() {
                invalid_tool_retries = invalid_tool_retries.saturating_add(1);
                self.emit_status(
                    "lifecycle",
                    &format!(
                        "Invalid tool call detected — retrying ({}/{})",
                        invalid_tool_retries, self.config.invalid_tool_call_max_retries
                    ),
                );
                if invalid_tool_retries >= self.config.invalid_tool_call_max_retries {
                    self.emit_status(
                        "lifecycle",
                        &format!(
                            "Max invalid tool retries reached ({})",
                            self.config.invalid_tool_call_max_retries
                        ),
                    );
                    ctx.add_message(Message::system(format!(
                        "Max invalid tool retries reached ({}). Last invalid tool: {}",
                        self.config.invalid_tool_call_max_retries, invalid_tool_calls[0]
                    )));
                    return Ok(self.finalize_agent_result(
                        &ctx,
                        total_turns,
                        &tool_errors,
                        accumulated_usage,
                        session_cost_usd,
                        session_started_hooks_fired,
                        persist_user_idx,
                        false,
                        false,
                    ));
                }
                for tc in &tool_calls {
                    let content = if self.tool_registry.get(&tc.function.name).is_none() {
                        self.unknown_tool_message(&tc.function.name)
                    } else {
                        "Skipped: another tool call in this turn used an invalid name. Please retry this tool call.".to_string()
                    };
                    ctx.add_message(Message::tool_result(tc.id.clone(), content));
                }
                continue;
            }
            invalid_tool_retries = 0;

            let mut invalid_json_args: Vec<(String, String)> = Vec::new();
            for tc in &mut tool_calls {
                if let Err(e) = Self::normalize_tool_call_arguments(tc) {
                    invalid_json_args.push((tc.function.name.clone(), e));
                }
            }
            if !invalid_json_args.is_empty() {
                invalid_json_retries = invalid_json_retries.saturating_add(1);
                if invalid_json_retries < self.config.invalid_tool_json_max_retries {
                    self.emit_status(
                        "lifecycle",
                        &format!(
                            "Invalid tool JSON arguments — retrying ({}/{})",
                            invalid_json_retries, self.config.invalid_tool_json_max_retries
                        ),
                    );
                    let _ = ctx.get_messages_mut().pop();
                    continue;
                }
                self.emit_status(
                    "lifecycle",
                    &format!(
                        "Max invalid JSON retries reached ({}); returning tool errors",
                        self.config.invalid_tool_json_max_retries
                    ),
                );
                invalid_json_retries = 0;
                for tc in &tool_calls {
                    let content = if let Some((_, err)) = invalid_json_args
                        .iter()
                        .find(|(name, _)| name == &tc.function.name)
                    {
                        format!(
                                "Error: Invalid JSON arguments. {}. For tools with no required parameters, use an empty object: {{}}. Please retry with valid JSON.",
                                err
                            )
                    } else {
                        "Skipped: other tool call in this response had invalid JSON.".to_string()
                    };
                    ctx.add_message(Message::tool_result(tc.id.clone(), content));
                }
                continue;
            }
            invalid_json_retries = 0;

            for tc in &tool_calls {
                if let Ok(mut c) = self.evolution_counters.lock() {
                    match tc.function.name.as_str() {
                        "memory" => c.turns_since_memory = 0,
                        "skill_manage" => c.iters_since_skill = 0,
                        _ => {}
                    }
                }
            }

            // Cap concurrent delegate_task calls
            self.cap_delegates(&mut tool_calls);

            // --- Pre-tool hook ---
            for tc in &tool_calls {
                let tc_ctx = serde_json::json!({
                    "tool": &tc.function.name,
                    "turn": total_turns,
                });
                self.invoke_hook(HookType::PreToolCall, &tc_ctx);

                if let Some(ref cb) = self.callbacks.on_tool_start {
                    let args: Value =
                        serde_json::from_str(&tc.function.arguments).unwrap_or(Value::Null);
                    cb(&tc.id, &tc.function.name, &args);
                }
            }

            // --- Execute tool calls in parallel ---
            // An interrupt that is already pending is handled by `execute_tool_calls`:
            // every call gets a cancelled result, so the history stays valid.
            let tool_start = Instant::now();
            let results = self
                .execute_tool_calls(
                    &tool_calls,
                    total_turns,
                    self.config
                        .max_cost_usd
                        .map(|limit| (limit - session_cost_usd).max(0.0)),
                    &mut tool_errors,
                )
                .await;
            let tool_elapsed = tool_start.elapsed().as_millis() as u64;
            _total_tool_time_ms += tool_elapsed;

            // Cancelled results are not tool failures: no rollback because of them.
            let batch_cancelled = results.iter().any(is_cancelled_tool_result);
            let turn_tool_error_count =
                counted_tool_failures(&results, &tool_calls, self.active_tool_block().as_ref());
            if !batch_cancelled
                && self.config.rollback_on_tool_error_threshold > 0
                && turn_tool_error_count >= self.config.rollback_on_tool_error_threshold
            {
                if let Some(snapshot) = last_checkpoint_messages.clone() {
                    *ctx.get_messages_mut() = snapshot;
                    ctx.add_message(Message::system(format!(
                        "Auto-rollback: {} tool call(s) failed in one turn. Restored latest checkpoint and continuing.",
                        turn_tool_error_count
                    )));
                    continue;
                }
            }

            // --- Post-tool hook (`on_tool_complete` already fired in `execute_tool_calls`) ---
            for res in &results {
                let Some(tc) = tool_calls.iter().find(|tc| tc.id == res.tool_call_id) else {
                    continue;
                };
                let tc_ctx = serde_json::json!({
                    "tool": &tc.function.name,
                    "is_error": res.is_error,
                    "turn": total_turns,
                });
                self.invoke_hook(HookType::PostToolCall, &tc_ctx);
            }

            self.notify_memory_writes(&tool_calls, &results);
            self.notify_delegations(&tool_calls, &results);

            // Enforce budget on tool results
            let mut results = results;
            budget::enforce_budget(&mut results, &self.config.budget);

            if !results.is_empty() {
                let w = budget_pressure_text(
                    total_turns,
                    self.config.max_turns,
                    self.config.budget_caution_threshold,
                    self.config.budget_warning_threshold,
                    self.config.budget_pressure_enabled,
                );
                if let Some(ref text) = w {
                    tracing::info!("{}", text);
                }
                inject_budget_pressure_into_last_tool_result(&mut results, w.as_deref());
            }

            for result in results {
                ctx.add_message(Message::tool_result(&result.tool_call_id, &result.content));
            }
            if batch_cancelled {
                // The interrupt ended the batch: every call has its result, no new request.
                let _ = self.interrupt.take_interrupt_graceful();
                return Ok(self.graceful_interrupt_result(
                    &ctx,
                    total_turns,
                    &tool_errors,
                    accumulated_usage.clone(),
                    session_cost_usd,
                    session_started_hooks_fired,
                    persist_user_idx,
                ));
            }
            self.post_tool_apply_pending_steer(&mut ctx);
            if !tool_calls.is_empty()
                && tool_calls
                    .iter()
                    .all(|tc| tc.function.name == "execute_code")
            {
                total_turns = total_turns.saturating_sub(1);
            }
            self.emit_background_review_metrics(total_turns, &ctx);

            self.warn_on_context_pressure(
                &ctx,
                &mut context_pressure_warned_at,
                &mut context_pressure_last_warn_at,
                &mut context_pressure_last_warn_percent,
            )
            .await;

            self.compress_context_if_needed(&mut ctx, &mut persist_user_idx, false)
                .await;
        }
    }

    /// Run the agent loop with streaming.
    ///
    /// Uses the LLM provider's streaming API and invokes `on_chunk` for each
    /// incremental delta. The stream is collected into a complete response
    /// before tool execution proceeds.
    pub async fn run_stream(
        &self,
        messages: Vec<Message>,
        tools: Option<Vec<ToolSchema>>,
        on_chunk: Option<Box<dyn Fn(StreamChunk) + Send + Sync>>,
    ) -> Result<AgentResult, AgentError> {
        let Some(on_chunk) = on_chunk else {
            return self.run(messages, tools).await;
        };
        self.logged_turn(
            messages.len(),
            last_user_text(&messages),
            self.streamed_turn(messages, tools, on_chunk),
        )
        .await
    }

    async fn streamed_turn(
        &self,
        messages: Vec<Message>,
        tools: Option<Vec<ToolSchema>>,
        on_chunk: Box<dyn Fn(StreamChunk) + Send + Sync>,
    ) -> Result<AgentResult, AgentError> {
        let stream_mute = Arc::new(AtomicBool::new(false));
        let stream_needs_break = Arc::new(AtomicBool::new(false));
        let raw_emit = on_chunk;
        let mute_for_emit = stream_mute.clone();
        let break_for_emit = stream_needs_break.clone();
        let on_chunk: Box<dyn Fn(StreamChunk) + Send + Sync> =
            Box::new(move |chunk: StreamChunk| {
                let StreamChunk {
                    delta,
                    finish_reason,
                    usage,
                } = chunk;
                if let Some(delta_val) = delta {
                    if let Some(content) = delta_val.content.clone() {
                        if mute_for_emit.load(Ordering::Acquire) {
                            return;
                        }
                        let mut out = content;
                        if break_for_emit.swap(false, Ordering::AcqRel) {
                            out = format!("\n\n{}", out);
                        }
                        raw_emit(StreamChunk {
                            delta: Some(hermes_core::StreamDelta {
                                content: Some(out),
                                tool_calls: delta_val.tool_calls,
                                extra: delta_val.extra,
                            }),
                            finish_reason,
                            usage,
                        });
                        return;
                    }
                    raw_emit(StreamChunk {
                        delta: Some(delta_val),
                        finish_reason,
                        usage,
                    });
                    return;
                }
                raw_emit(StreamChunk {
                    delta: None,
                    finish_reason,
                    usage,
                });
            });

        let mut ctx = ContextManager::default_budget();
        let mut tool_errors: Vec<hermes_core::ToolErrorRecord> = Vec::new();
        let session_id = self.config.session_id.as_deref().unwrap_or("");
        let mut messages = messages;
        for msg in messages.iter_mut() {
            if let Some(ref mut c) = msg.content {
                *c = sanitize_surrogates(c).into_owned();
            }
        }
        strip_budget_warnings_from_messages(&mut messages);

        let task_hint = messages
            .iter()
            .rev()
            .find(|m| matches!(m.role, hermes_core::MessageRole::User))
            .and_then(|m| m.content.clone())
            .unwrap_or_default();

        let tool_schemas: Vec<ToolSchema> =
            sorted_by_name(tools.unwrap_or_else(|| self.tool_registry.schemas()));
        let (system_content, restored_system) =
            self.resolve_initial_system_prompt(&task_hint, &tool_schemas);
        ctx.add_message(Message::system(&system_content));

        let mut session_started_hooks_fired = false;
        if !restored_system {
            let hook_ctx = serde_json::json!({
                "session_id": self.config.session_id,
                "model": self.config.model,
            });
            let _results = self.invoke_hook(HookType::OnSessionStart, &hook_ctx);
            self.inject_hook_context(&_results, &mut ctx);
            session_started_hooks_fired = true;
        }

        for msg in messages {
            ctx.add_message(msg);
        }
        stamp_turn_message(ctx.get_messages_mut());
        self.hydrate_todo_store(&ctx);
        self.fire_start_hooks(&mut ctx, restored_system).await?;

        let mut persist_user_idx = if self.config.persist_user_message.is_some() {
            ctx.get_messages()
                .iter()
                .enumerate()
                .rfind(|(_, m)| m.role == MessageRole::User)
                .map(|(i, _)| i)
        } else {
            None
        };
        let mut codex_ack_continuations: u32 = 0;
        let mut cut_continuations: u32 = 0;

        let mut review_memory_at_end = false;
        // A planning turn is not counted: its review cannot start (see
        // `spawn_background_review`), and the interval would be lost.
        if self.config.memory_nudge_interval > 0
            && self.active_tool_block().is_none()
            && self.tool_registry.names().iter().any(|n| n == "memory")
        {
            if let Ok(mut c) = self.evolution_counters.lock() {
                c.turns_since_memory = c.turns_since_memory.saturating_add(1);
                if c.turns_since_memory >= self.config.memory_nudge_interval {
                    review_memory_at_end = true;
                    c.turns_since_memory = 0;
                }
            }
        }

        // Memory prefetch
        let first_user = ctx
            .get_messages()
            .iter()
            .rfind(|m| matches!(m.role, hermes_core::MessageRole::User))
            .and_then(|m| m.content.clone())
            .unwrap_or_default();
        let mem_ctx_raw = self.memory_prefetch(&first_user, session_id);
        if !mem_ctx_raw.is_empty() {
            ctx.add_message(Message::system(&mem_ctx_raw));
        }

        self.compress_context_if_needed(&mut ctx, &mut persist_user_idx, true)
            .await;

        let mut total_turns: u32 = 0;
        let mut accumulated_usage: Option<UsageStats> = None;
        let mut session_cost_usd: f64 = 0.0;
        let mut cost_warned = false;
        let mut forced_runtime_route: Option<TurnRuntimeRoute> = None;
        let mut last_checkpoint_messages: Option<Vec<Message>> = None;
        let mut invalid_tool_retries: u32 = 0;
        let mut invalid_json_retries: u32 = 0;
        let mut truncated_tool_call_retries: u32 = 0;
        // Context overflow: one forced compaction and one repeat per user turn.
        // `overflow_first` holds the error of the request being repeated.
        let mut overflow_recovered = false;
        let mut overflow_first: Option<AgentError> = None;
        let mut last_content_with_tools: Option<String> = None;
        let mut context_pressure_warned_at: f64 = 0.0;
        let mut context_pressure_last_warn_at: Option<Instant> = None;
        let mut context_pressure_last_warn_percent: f64 = 0.0;

        loop {
            if self.interrupt.take_interrupt_graceful().is_some() {
                return Ok(self.graceful_interrupt_result(
                    &ctx,
                    total_turns,
                    &tool_errors,
                    accumulated_usage.clone(),
                    session_cost_usd,
                    session_started_hooks_fired,
                    persist_user_idx,
                ));
            }

            // The program watches the subscription window between two model requests. A
            // sub-agent at the stop ends here, without a model request.
            if let Some(left) = self.urgent_check(&mut ctx).await {
                let error = Self::urgent_child_end(&mut ctx, left);
                let mut result = self.finalize_agent_result(
                    &ctx,
                    total_turns,
                    &tool_errors,
                    accumulated_usage,
                    session_cost_usd,
                    session_started_hooks_fired,
                    persist_user_idx,
                    false,
                    false,
                );
                result.error = Some(error);
                return Ok(result);
            }
            // `/steer` pre-API drain — inject into last tool result before the next LLM call.
            self.pre_api_apply_pending_steer(&mut ctx);
            self.publish_history(&ctx, persist_user_idx);

            if total_turns >= self.config.max_turns {
                tracing::warn!(
                    "Max turns ({}) exceeded, requesting final summary",
                    self.config.max_turns
                );
                // A failed summary must not lose the work of the turn.
                let error = match self.handle_max_iterations(&mut ctx).await {
                    Ok(summary) => {
                        if let Some(msg) = summary {
                            ctx.add_message(msg);
                        }
                        None
                    }
                    Err(e) => {
                        let error =
                            format!("Turn limit reached and the summary request failed: {e}");
                        // Callers show the last answer, so the failure is one.
                        ctx.add_message(Message::assistant(error.clone()));
                        Some(error)
                    }
                };
                let mut result = self.finalize_agent_result(
                    &ctx,
                    total_turns,
                    &tool_errors,
                    accumulated_usage,
                    session_cost_usd,
                    session_started_hooks_fired,
                    persist_user_idx,
                    false,
                    false,
                );
                result.error = error;
                return Ok(result);
            }

            total_turns += 1;

            // Refresh oauth-backed runtime credentials before routing/provider selection.
            self.refresh_oauth_store_tokens_if_needed().await;

            if self.config.skill_creation_nudge_interval > 0
                && self
                    .tool_registry
                    .names()
                    .iter()
                    .any(|n| n == "skill_manage")
            {
                if let Ok(mut c) = self.evolution_counters.lock() {
                    c.iters_since_skill = c.iters_since_skill.saturating_add(1);
                }
            }

            self.memory_on_turn_start(total_turns, "");

            if self.config.checkpoint_interval_turns > 0
                && (total_turns - 1).is_multiple_of(self.config.checkpoint_interval_turns)
            {
                last_checkpoint_messages = Some(ctx.get_messages().to_vec());
            }

            if total_turns.is_multiple_of(self.config.memory_flush_interval) && total_turns > 0 {
                let (u, a) = extract_last_user_assistant(ctx.get_messages());
                self.memory_sync(&u, &a, session_id);
            }

            // Pre-LLM hook
            let turn_runtime_route = forced_runtime_route
                .clone()
                .or_else(|| self.resolve_smart_runtime_route(ctx.get_messages()));
            let active_model = turn_runtime_route
                .as_ref()
                .map(|r| r.model.as_str())
                .unwrap_or(self.config.model.as_str());
            let hook_ctx = serde_json::json!({"turn": total_turns, "model": active_model});
            let pre_results = self.invoke_hook(HookType::PreLlmCall, &hook_ctx);
            self.inject_hook_context(&pre_results, &mut ctx);

            // --- Streaming attempts + same D-step semantic recovery as `run()`; a retry streams too ---
            let api_start = Instant::now();
            let mut inner_empty = 0u32;
            let mut inner_thinking = 0u32;
            let mut turn_usage_acc: Option<UsageStats> = None;
            let mut inner_attempt: u32 = 0;
            let response = loop {
                if self.interrupt.take_interrupt_graceful().is_some() {
                    return Ok(self.graceful_interrupt_result(
                        &ctx,
                        total_turns,
                        &tool_errors,
                        accumulated_usage.clone(),
                        session_cost_usd,
                        session_started_hooks_fired,
                        persist_user_idx,
                    ));
                }
                let request_start = Instant::now();
                let r = {
                    let pre_api_ctx = serde_json::json!({
                        "attempt": inner_attempt,
                        "model": active_model,
                        "stream": true,
                        "route_label": turn_runtime_route
                            .as_ref()
                            .and_then(|r| r.route_label.as_deref()),
                    });
                    let _ = self.invoke_hook(HookType::PreApiRequest, &pre_api_ctx);
                    let stream_collect = self
                        .collect_stream_with_retry(
                            &ctx,
                            &tool_schemas,
                            turn_runtime_route.as_ref(),
                            active_model,
                            &*on_chunk,
                        )
                        .await;
                    let post_api_ctx = match &stream_collect {
                        Ok(StreamCollectOutcome::Complete(resp)) => serde_json::json!({
                            "attempt": inner_attempt,
                            "model": active_model,
                            "stream": true,
                            "ok": true,
                            "finish_reason": resp.finish_reason,
                        }),
                        Ok(StreamCollectOutcome::Interrupted(_)) => serde_json::json!({
                            "attempt": inner_attempt,
                            "model": active_model,
                            "stream": true,
                            "ok": false,
                            "interrupted": true,
                        }),
                        Err(err) => serde_json::json!({
                            "attempt": inner_attempt,
                            "model": active_model,
                            "stream": true,
                            "ok": false,
                            "error": err.to_string(),
                        }),
                    };
                    let _ = self.invoke_hook(HookType::PostApiRequest, &post_api_ctx);
                    match stream_collect {
                        Ok(StreamCollectOutcome::Complete(resp)) => {
                            overflow_first = None;
                            resp
                        }
                        Ok(StreamCollectOutcome::Interrupted(partial)) => {
                            if let Some(ref u) = partial.usage {
                                accumulated_usage = Some(merge_usage(accumulated_usage.clone(), u));
                                if let Some(cost) =
                                    estimate_usage_cost_usd(u, partial.model.as_str(), &self.config)
                                {
                                    session_cost_usd += cost;
                                }
                            }
                            if partial.message.reasoning_signature.is_none() {
                                if let Some(thought) = partial
                                    .message
                                    .reasoning_content
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|t| !t.is_empty())
                                {
                                    self.save_interrupted_thought(thought);
                                }
                            }
                            // An empty partial would be an invalid empty assistant message.
                            // Thoughts alone are kept: they go to the model as text.
                            if Self::assistant_visible_text(&partial.message)
                                || Self::assistant_has_reasoning(&partial.message)
                            {
                                ctx.add_message(partial.message);
                            }
                            return Ok(self.graceful_interrupt_result(
                                &ctx,
                                total_turns,
                                &tool_errors,
                                accumulated_usage.clone(),
                                session_cost_usd,
                                session_started_hooks_fired,
                                persist_user_idx,
                            ));
                        }
                        // The turn keeps its work: an interrupt is a result, not an error.
                        Err(AgentError::Interrupted { .. }) => {
                            return Ok(self.graceful_interrupt_result(
                                &ctx,
                                total_turns,
                                &tool_errors,
                                accumulated_usage.clone(),
                                session_cost_usd,
                                session_started_hooks_fired,
                                persist_user_idx,
                            ));
                        }
                        Err(e) => {
                            if !(self.config.compression_enabled
                                && classify_failure(&e) == ErrorClass::ContextOverflow)
                            {
                                return Err(e);
                            }
                            if overflow_recovered {
                                // The repeat was refused too: the first error names the cause.
                                return Err(overflow_first.take().unwrap_or(e));
                            }
                            overflow_recovered = true;
                            match self
                                .compress_context_forced(&mut ctx, &mut persist_user_idx)
                                .await
                            {
                                CompressStep::NotCompacted => return Err(e),
                                // An interrupt is taken by the check at the top.
                                CompressStep::Compacted | CompressStep::Interrupted => {
                                    overflow_first = Some(e);
                                    continue;
                                }
                            }
                        }
                    }
                };
                inner_attempt = inner_attempt.saturating_add(1);

                self.log_response(&r, request_start.elapsed());
                if let Some(ref u) = r.usage {
                    turn_usage_acc = Some(merge_usage(turn_usage_acc, u));
                    self.note_prompt_usage(
                        u,
                        crate::compression::estimate_messages_tokens(ctx.get_messages()),
                        request_start.elapsed(),
                    )
                    .await;
                }

                let has_tools = r
                    .message
                    .tool_calls
                    .as_ref()
                    .is_some_and(|tc| !tc.is_empty());
                if has_tools {
                    break r;
                }
                if Self::assistant_visible_text(&r.message) {
                    break r;
                }
                if Self::assistant_has_reasoning(&r.message)
                    && inner_thinking < self.config.thinking_prefill_max_retries
                {
                    inner_thinking += 1;
                    self.emit_status(
                        "lifecycle",
                        &format!(
                            "Reasoning-only response — retrying ({}/{})",
                            inner_thinking, self.config.thinking_prefill_max_retries
                        ),
                    );
                    if inner_thinking == 1 {
                        ctx.add_message(Message::user(THOUGHT_ONLY_NUDGE));
                    }
                    continue;
                }
                if !Self::assistant_has_reasoning(&r.message)
                    && inner_empty < self.config.empty_content_max_retries
                {
                    inner_empty += 1;
                    tracing::warn!(
                        "empty assistant response (stream path) — retrying ({}/{})",
                        inner_empty,
                        self.config.empty_content_max_retries
                    );
                    self.emit_status(
                        "lifecycle",
                        &format!(
                            "Empty assistant response — retrying ({}/{})",
                            inner_empty, self.config.empty_content_max_retries
                        ),
                    );
                    continue;
                }
                break r;
            };
            remove_thought_nudges(ctx.get_messages_mut());
            let _api_elapsed_ms = api_start.elapsed().as_millis() as u64;

            // --- Post-LLM hook ---
            let post_ctx = serde_json::json!({
                "turn": total_turns,
                "api_time_ms": _api_elapsed_ms,
                "has_tool_calls": response.message.tool_calls.as_ref().is_some_and(|tc| !tc.is_empty()),
            });
            let post_results = self.invoke_hook(HookType::PostLlmCall, &post_ctx);
            self.inject_hook_context(&post_results, &mut ctx);

            if let Some(ref usage) = turn_usage_acc {
                accumulated_usage = Some(merge_usage(accumulated_usage, usage));
                if let Some(cost) =
                    estimate_usage_cost_usd(usage, response.model.as_str(), &self.config)
                {
                    session_cost_usd += cost;
                }
            }

            if let Some(limit) = self.config.max_cost_usd {
                if !cost_warned
                    && session_cost_usd >= limit * self.config.cost_guard_degrade_at_ratio
                {
                    cost_warned = true;
                    if forced_runtime_route.is_none() {
                        if let Some(model) = self.resolve_cost_degrade_model() {
                            forced_runtime_route = Some(self.turn_route_cost_guard(model.clone()));
                            ctx.add_message(Message::system(format!(
                                "Cost guard: session spend is now ${:.4}/${:.4}. Switching to cheaper model `{}`.",
                                session_cost_usd, limit, model
                            )));
                        } else {
                            ctx.add_message(Message::system(format!(
                                "Cost guard warning: session spend is now ${:.4}/${:.4}.",
                                session_cost_usd, limit
                            )));
                        }
                    }
                }
                if session_cost_usd >= limit {
                    ctx.add_message(Message::system(format!(
                        "Cost guard tripped: session spend ${:.4} exceeded max_cost_usd ${:.4}. Stopping loop.",
                        session_cost_usd, limit
                    )));
                    return Ok(self.finalize_agent_result(
                        &ctx,
                        total_turns,
                        &tool_errors,
                        accumulated_usage,
                        session_cost_usd,
                        session_started_hooks_fired,
                        persist_user_idx,
                        false,
                        false,
                    ));
                }
            }

            let history_includes_tool = ctx
                .get_messages()
                .iter()
                .any(|m| m.role == MessageRole::Tool);
            let mut assistant_msg = response.message.clone();
            assistant_msg.finish_reason = response.finish_reason.clone();
            let tool_calls = assistant_msg.tool_calls.clone();
            ctx.add_message(assistant_msg.clone());
            if let Some(text) = assistant_msg.content.as_deref().filter(|t| !t.is_empty()) {
                if let Ok(mut ledger) = self.usage_ledger.lock() {
                    ledger.reply = Some(text.to_owned());
                }
            }
            if assistant_msg
                .tool_calls
                .as_ref()
                .is_some_and(|v| !v.is_empty())
                && Self::assistant_visible_text_after_think_blocks(&assistant_msg)
            {
                last_content_with_tools = assistant_msg
                    .content
                    .as_deref()
                    .map(strip_think_blocks_for_ack)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
            }
            if response.finish_reason.as_deref() == Some("length")
                && assistant_msg
                    .tool_calls
                    .as_ref()
                    .is_some_and(|calls| !calls.is_empty())
                && truncated_tool_call_retries < self.config.truncated_tool_call_max_retries
            {
                truncated_tool_call_retries = truncated_tool_call_retries.saturating_add(1);
                self.emit_status(
                    "lifecycle",
                    &format!(
                        "Truncated tool arguments — retrying ({}/{})",
                        truncated_tool_call_retries, self.config.truncated_tool_call_max_retries
                    ),
                );
                let _ = ctx.get_messages_mut().pop();
                continue;
            }
            truncated_tool_call_retries = 0;

            if let Some(ref cb) = self.callbacks.on_step_complete {
                cb(total_turns);
            }
            if let Some(ref cb) = self.callbacks.on_reply {
                cb(&assistant_msg);
            }

            let tool_calls: Vec<ToolCall> = tool_calls
                .unwrap_or_default()
                .into_iter()
                .filter(|tc| !tc.function.name.is_empty())
                .collect();

            if tool_calls.is_empty() {
                if self.config.api_mode == ApiMode::CodexResponses
                    && !tool_schemas.is_empty()
                    && codex_ack_continuations < 2
                    && looks_like_codex_intermediate_ack(
                        &task_hint,
                        assistant_msg.content.as_deref().unwrap_or(""),
                        history_includes_tool,
                    )
                {
                    codex_ack_continuations += 1;
                    ctx.add_message(Message::user(CODEX_CONTINUE_USER_MESSAGE));
                    continue;
                }
                let cut = response.finish_reason.as_deref() == Some("length");
                if cut
                    && Self::assistant_visible_text_after_think_blocks(&assistant_msg)
                    && cut_continuations < MAX_CUT_ANSWER_CONTINUATIONS
                {
                    cut_continuations += 1;
                    self.emit_status(
                        "lifecycle",
                        &format!("Answer cut by the output limit — continuing ({cut_continuations}/{MAX_CUT_ANSWER_CONTINUATIONS})"),
                    );
                    ctx.add_message(Message::user(CONTINUE_CUT_ANSWER));
                    continue;
                }
                let error = self.settle_final_answer(
                    &mut ctx,
                    &assistant_msg,
                    cut,
                    &mut last_content_with_tools,
                );
                let (u, a) = extract_last_user_assistant(ctx.get_messages());
                self.memory_sync(&u, &a, session_id);
                self.spawn_background_review(
                    total_turns,
                    &ctx,
                    review_memory_at_end,
                    &tool_schemas,
                );
                if stream_mute.swap(false, Ordering::AcqRel) {
                    on_chunk(StreamChunk {
                        delta: Some(hermes_core::StreamDelta {
                            content: None,
                            tool_calls: None,
                            extra: Some(serde_json::json!({
                                "control": "mute_post_response",
                                "enabled": false
                            })),
                        }),
                        finish_reason: None,
                        usage: None,
                    });
                }
                let mut result = self.finalize_agent_result(
                    &ctx,
                    total_turns,
                    &tool_errors,
                    accumulated_usage,
                    session_cost_usd,
                    session_started_hooks_fired,
                    persist_user_idx,
                    error.is_none(),
                    false,
                );
                result.error = error;
                return Ok(result);
            }

            codex_ack_continuations = 0;

            let mut tool_calls = Self::deduplicate_tool_calls(&tool_calls);
            for tc in &mut tool_calls {
                self.repair_tool_call(tc);
                self.hydrate_session_search_args(tc);
            }
            let all_housekeeping = tool_calls.iter().all(|tc| {
                matches!(
                    tc.function.name.as_str(),
                    "memory" | "todo" | "skill_manage" | "session_search"
                )
            });
            let should_mute_post =
                all_housekeeping && Self::assistant_visible_text_after_think_blocks(&assistant_msg);
            let was_muted = stream_mute.swap(should_mute_post, Ordering::AcqRel);
            if was_muted != should_mute_post {
                on_chunk(StreamChunk {
                    delta: Some(hermes_core::StreamDelta {
                        content: None,
                        tool_calls: None,
                        extra: Some(serde_json::json!({
                            "control": "mute_post_response",
                            "enabled": should_mute_post
                        })),
                    }),
                    finish_reason: None,
                    usage: None,
                });
            }

            let invalid_tool_calls: Vec<String> = tool_calls
                .iter()
                .filter(|tc| self.tool_registry.get(&tc.function.name).is_none())
                .map(|tc| tc.function.name.clone())
                .collect();
            if !invalid_tool_calls.is_empty() {
                invalid_tool_retries = invalid_tool_retries.saturating_add(1);
                self.emit_status(
                    "lifecycle",
                    &format!(
                        "Invalid tool call detected — retrying ({}/{})",
                        invalid_tool_retries, self.config.invalid_tool_call_max_retries
                    ),
                );
                if invalid_tool_retries >= self.config.invalid_tool_call_max_retries {
                    self.emit_status(
                        "lifecycle",
                        &format!(
                            "Max invalid tool retries reached ({})",
                            self.config.invalid_tool_call_max_retries
                        ),
                    );
                    ctx.add_message(Message::system(format!(
                        "Max invalid tool retries reached ({}). Last invalid tool: {}",
                        self.config.invalid_tool_call_max_retries, invalid_tool_calls[0]
                    )));
                    return Ok(self.finalize_agent_result(
                        &ctx,
                        total_turns,
                        &tool_errors,
                        accumulated_usage,
                        session_cost_usd,
                        session_started_hooks_fired,
                        persist_user_idx,
                        false,
                        false,
                    ));
                }
                for tc in &tool_calls {
                    let content = if self.tool_registry.get(&tc.function.name).is_none() {
                        self.unknown_tool_message(&tc.function.name)
                    } else {
                        "Skipped: another tool call in this turn used an invalid name. Please retry this tool call.".to_string()
                    };
                    ctx.add_message(Message::tool_result(tc.id.clone(), content));
                }
                continue;
            }
            invalid_tool_retries = 0;

            let mut invalid_json_args: Vec<(String, String)> = Vec::new();
            for tc in &mut tool_calls {
                if let Err(e) = Self::normalize_tool_call_arguments(tc) {
                    invalid_json_args.push((tc.function.name.clone(), e));
                }
            }
            if !invalid_json_args.is_empty() {
                invalid_json_retries = invalid_json_retries.saturating_add(1);
                if invalid_json_retries < self.config.invalid_tool_json_max_retries {
                    self.emit_status(
                        "lifecycle",
                        &format!(
                            "Invalid tool JSON arguments — retrying ({}/{})",
                            invalid_json_retries, self.config.invalid_tool_json_max_retries
                        ),
                    );
                    let _ = ctx.get_messages_mut().pop();
                    continue;
                }
                self.emit_status(
                    "lifecycle",
                    &format!(
                        "Max invalid JSON retries reached ({}); returning tool errors",
                        self.config.invalid_tool_json_max_retries
                    ),
                );
                invalid_json_retries = 0;
                for tc in &tool_calls {
                    let content = if let Some((_, err)) = invalid_json_args
                        .iter()
                        .find(|(name, _)| name == &tc.function.name)
                    {
                        format!(
                                "Error: Invalid JSON arguments. {}. For tools with no required parameters, use an empty object: {{}}. Please retry with valid JSON.",
                                err
                            )
                    } else {
                        "Skipped: other tool call in this response had invalid JSON.".to_string()
                    };
                    ctx.add_message(Message::tool_result(tc.id.clone(), content));
                }
                continue;
            }
            invalid_json_retries = 0;
            for tc in &tool_calls {
                if let Ok(mut c) = self.evolution_counters.lock() {
                    match tc.function.name.as_str() {
                        "memory" => c.turns_since_memory = 0,
                        "skill_manage" => c.iters_since_skill = 0,
                        _ => {}
                    }
                }
            }
            self.cap_delegates(&mut tool_calls);

            // Pre-tool hooks + callbacks
            for tc in &tool_calls {
                let tc_ctx = serde_json::json!({"tool": &tc.function.name, "turn": total_turns});
                self.invoke_hook(HookType::PreToolCall, &tc_ctx);
                if let Some(ref cb) = self.callbacks.on_tool_start {
                    let args: Value =
                        serde_json::from_str(&tc.function.arguments).unwrap_or(Value::Null);
                    cb(&tc.id, &tc.function.name, &args);
                }
            }

            // An interrupt that is already pending is handled by `execute_tool_calls`:
            // every call gets a cancelled result, so the history stays valid.
            let mut results = self
                .execute_tool_calls(
                    &tool_calls,
                    total_turns,
                    self.config
                        .max_cost_usd
                        .map(|limit| (limit - session_cost_usd).max(0.0)),
                    &mut tool_errors,
                )
                .await;

            // Cancelled results are not tool failures: no rollback because of them.
            let batch_cancelled = results.iter().any(is_cancelled_tool_result);
            let turn_tool_error_count =
                counted_tool_failures(&results, &tool_calls, self.active_tool_block().as_ref());
            if !batch_cancelled
                && self.config.rollback_on_tool_error_threshold > 0
                && turn_tool_error_count >= self.config.rollback_on_tool_error_threshold
            {
                if let Some(snapshot) = last_checkpoint_messages.clone() {
                    *ctx.get_messages_mut() = snapshot;
                    ctx.add_message(Message::system(format!(
                        "Auto-rollback: {} tool call(s) failed in one turn. Restored latest checkpoint and continuing.",
                        turn_tool_error_count
                    )));
                    continue;
                }
            }

            // Post-tool hooks (`on_tool_complete` already fired in `execute_tool_calls`)
            for res in &results {
                let Some(tc) = tool_calls.iter().find(|tc| tc.id == res.tool_call_id) else {
                    continue;
                };
                let tc_ctx = serde_json::json!({"tool": &tc.function.name, "is_error": res.is_error, "turn": total_turns});
                self.invoke_hook(HookType::PostToolCall, &tc_ctx);
            }

            self.notify_memory_writes(&tool_calls, &results);
            self.notify_delegations(&tool_calls, &results);

            budget::enforce_budget(&mut results, &self.config.budget);

            if !results.is_empty() {
                let w = budget_pressure_text(
                    total_turns,
                    self.config.max_turns,
                    self.config.budget_caution_threshold,
                    self.config.budget_warning_threshold,
                    self.config.budget_pressure_enabled,
                );
                if let Some(ref text) = w {
                    tracing::info!("{}", text);
                }
                inject_budget_pressure_into_last_tool_result(&mut results, w.as_deref());
            }

            for result in results {
                ctx.add_message(Message::tool_result(&result.tool_call_id, &result.content));
            }
            if batch_cancelled {
                // The interrupt ended the batch: every call has its result, no new request.
                let _ = self.interrupt.take_interrupt_graceful();
                return Ok(self.graceful_interrupt_result(
                    &ctx,
                    total_turns,
                    &tool_errors,
                    accumulated_usage.clone(),
                    session_cost_usd,
                    session_started_hooks_fired,
                    persist_user_idx,
                ));
            }
            self.post_tool_apply_pending_steer(&mut ctx);
            if !tool_calls.is_empty()
                && tool_calls
                    .iter()
                    .all(|tc| tc.function.name == "execute_code")
            {
                total_turns = total_turns.saturating_sub(1);
            }
            stream_needs_break.store(true, Ordering::Release);
            on_chunk(StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: None,
                    tool_calls: None,
                    extra: Some(serde_json::json!({"control": "stream_break"})),
                }),
                finish_reason: None,
                usage: None,
            });
            self.emit_background_review_metrics(total_turns, &ctx);

            self.warn_on_context_pressure(
                &ctx,
                &mut context_pressure_warned_at,
                &mut context_pressure_last_warn_at,
                &mut context_pressure_last_warn_percent,
            )
            .await;

            self.compress_context_if_needed(&mut ctx, &mut persist_user_idx, false)
                .await;
        }
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    /// Remove duplicate tool calls that share the same function name and arguments.
    fn deduplicate_tool_calls(calls: &[ToolCall]) -> Vec<ToolCall> {
        let mut seen = HashSet::new();
        let mut deduped = Vec::new();
        for tc in calls {
            let key = format!("{}:{}", tc.function.name, tc.function.arguments);
            if seen.insert(key) {
                deduped.push(tc.clone());
            } else {
                tracing::warn!("Deduplicated tool call: {}", tc.function.name);
            }
        }
        deduped
    }

    /// Repair a tool call of the model before it runs and before it enters the
    /// history. Returns `true` if the tool call was repaired.
    fn repair_tool_call(&self, tc: &mut ToolCall) -> bool {
        let renamed = self.repair_tool_name(tc);
        self.repair_tool_args(tc) || renamed
    }

    /// Models sometimes send the arguments, or a list or an object in them, as a
    /// JSON string. Give the tool the type that its schema names.
    fn repair_tool_args(&self, tc: &mut ToolCall) -> bool {
        let Some(entry) = self.tool_registry.get(&tc.function.name) else {
            return false;
        };
        let Ok(mut args) = serde_json::from_str::<Value>(&tc.function.arguments) else {
            return false;
        };
        let mut repaired = unquote_json(&mut args, "object");
        for (name, property) in entry.schema.parameters.properties.iter().flatten() {
            if let (Some(value), Some(kind)) = (args.get_mut(name), property["type"].as_str()) {
                repaired |= unquote_json(value, kind);
            }
        }
        if repaired {
            tc.function.arguments = args.to_string();
        }
        repaired
    }

    /// Repair another spelling of a registered tool name: case, `-`/`_`/space,
    /// CamelCase, a `tool` suffix (Python `repair_tool_call`). A name that is
    /// only similar is not run, it can be a different operation.
    fn repair_tool_name(&self, tc: &mut ToolCall) -> bool {
        if self.tool_registry.get(&tc.function.name).is_some() {
            return false;
        }
        // Some providers leak markup into the name: `terminal" parameter="..`.
        let raw = tc.function.name.split(['"', '\'', '<', '>']).next();
        let mut key = tool_name_key(raw.unwrap_or_default());
        let names = self.tool_registry.names();
        loop {
            if let Some(name) = names.iter().find(|n| tool_name_key(n) == key) {
                tracing::info!("Repaired tool call: '{}' → '{}'", tc.function.name, name);
                tc.function.name = name.clone();
                return true;
            }
            match key.strip_suffix("tool") {
                Some(stripped) => key = stripped.to_string(),
                None => return false,
            }
        }
    }

    /// Tool result for a call to a tool that is not registered.
    fn unknown_tool_message(&self, name: &str) -> String {
        let names = self.tool_registry.names();
        let wanted = tool_name_key(name);
        let similar: Vec<&str> = names
            .iter()
            .filter(|n| {
                let key = tool_name_key(n);
                !wanted.is_empty() && (key.contains(&wanted) || wanted.contains(&key))
            })
            .map(String::as_str)
            .collect();
        let hint = if similar.is_empty() {
            String::new()
        } else {
            format!(" Similar names: {}.", similar.join(", "))
        };
        format!(
            "Tool '{name}' does not exist.{hint} Available tools: {}",
            names.join(", ")
        )
    }

    /// Inject current session id into `session_search` calls when absent.
    fn hydrate_session_search_args(&self, tc: &mut ToolCall) {
        if tc.function.name != "session_search" {
            return;
        }
        let Some(session_id) = self.config.session_id.as_deref() else {
            return;
        };
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return;
        }

        let mut args: Value =
            serde_json::from_str(&tc.function.arguments).unwrap_or_else(|_| serde_json::json!({}));
        let Some(obj) = args.as_object_mut() else {
            return;
        };
        let has_current = obj
            .get("current_session_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some();
        if has_current {
            return;
        }
        obj.insert(
            "current_session_id".to_string(),
            Value::String(session_id.to_string()),
        );
        if let Ok(updated) = serde_json::to_string(&args) {
            tc.function.arguments = updated;
        }
    }

    fn latest_user_text<'a>(&self, messages: &'a [Message]) -> Option<&'a str> {
        messages
            .iter()
            .rev()
            .find(|m| matches!(m.role, hermes_core::MessageRole::User))
            .and_then(|m| m.content.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn primary_runtime_snapshot(&self) -> PrimaryRuntime {
        let provider = self
            .config
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let base_url = provider
            .as_ref()
            .and_then(|p| self.config.runtime_providers.get(p))
            .and_then(|c| {
                c.base_url
                    .as_ref()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });
        let (command, args) = self.resolve_runtime_command_args(provider.as_deref());
        PrimaryRuntime {
            model: self.config.model.clone(),
            provider,
            base_url,
            api_mode: self.config.api_mode.clone(),
            command,
            args,
            credential_pool: self.primary_credential_pool.clone(),
        }
    }

    fn turn_route_cost_guard(&self, model: String) -> TurnRuntimeRoute {
        let pri = self.primary_runtime_snapshot();
        let mut sig = pri.to_signature();
        sig.model = model.clone();
        TurnRuntimeRoute {
            model,
            provider: None,
            base_url: None,
            api_key_env: None,
            api_mode: None,
            command: None,
            args: Vec::new(),
            credential_pool: self.primary_credential_pool.clone(),
            credential_pool_fallback: true,
            route_label: None,
            routing_reason: Some("cost_guard".to_string()),
            signature: sig,
        }
    }

    fn try_build_cheap_runtime(
        &self,
        cheap: &CheapModelRouteConfig,
        explicit_api_key: Option<String>,
    ) -> Result<ResolvedCheapRuntime, ()> {
        let provider_raw = cheap.provider.as_deref().map(str::trim).unwrap_or("");
        if provider_raw.is_empty() {
            return Err(());
        }
        let provider_lc = provider_raw.to_lowercase();
        let model_full = cheap.model.as_deref().map(str::trim).unwrap_or("");
        if model_full.is_empty() {
            return Err(());
        }
        let (_, model_name) = self.extract_provider_and_model(model_full);
        let base_url = self.resolve_runtime_base_url(&provider_lc, cheap.base_url.as_deref());
        let api_mode = if matches!(provider_lc.as_str(), "openai-codex" | "codex") {
            ApiMode::CodexResponses
        } else {
            base_url
                .as_deref()
                .and_then(detect_api_mode_for_url)
                .unwrap_or(ApiMode::ChatCompletions)
        };

        let has_runtime_override = explicit_api_key
            .as_ref()
            .map(|s| !s.trim().is_empty())
            .is_some()
            || cheap
                .base_url
                .as_ref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
        let pool_ref = if has_runtime_override {
            None
        } else {
            self.primary_credential_pool.as_ref()
        };

        self.build_runtime_provider(
            &provider_lc,
            model_name,
            cheap.base_url.as_deref(),
            cheap.api_key_env.as_deref(),
            explicit_api_key.as_deref(),
            Some(&api_mode),
            pool_ref,
        )
        .map_err(|_| ())?;

        let (command, args) = self.resolve_runtime_command_args(Some(&provider_lc));
        if provider_lc == "copilot-acp"
            && command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            && !base_url
                .as_deref()
                .map(|u| u.starts_with("acp+tcp://"))
                .unwrap_or(false)
        {
            return Err(());
        }
        if provider_lc == "copilot-acp"
            && !base_url
                .as_deref()
                .map(|u| u.starts_with("acp+tcp://"))
                .unwrap_or(false)
        {
            if let Some(cmd) = command.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if which::which(cmd).is_err() {
                    return Err(());
                }
            }
        }
        Ok(ResolvedCheapRuntime {
            model: model_full.to_string(),
            provider: provider_lc,
            base_url,
            api_mode,
            command,
            args,
            credential_pool: if has_runtime_override {
                None
            } else {
                self.primary_credential_pool.clone()
            },
            skip_primary_credential_pool_fallback: has_runtime_override,
        })
    }

    fn resolve_smart_runtime_route(&self, messages: &[Message]) -> Option<TurnRuntimeRoute> {
        let text = self.latest_user_text(messages)?;
        let primary = self.primary_runtime_snapshot();
        let outcome = resolve_turn_route(
            text,
            &self.config.smart_model_routing,
            &primary,
            |cheap, explicit_key| self.try_build_cheap_runtime(cheap, explicit_key),
        );

        match outcome {
            ResolveTurnOutcome::CheapRouted {
                model,
                label,
                runtime,
                signature,
            } => {
                let cheap = self.config.smart_model_routing.cheap_model.as_ref()?;
                Some(TurnRuntimeRoute {
                    model,
                    provider: Some(runtime.provider.clone()),
                    base_url: runtime.base_url.clone(),
                    api_key_env: cheap
                        .api_key_env
                        .as_ref()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                    api_mode: Some(runtime.api_mode.clone()),
                    command: runtime.command.clone(),
                    args: runtime.args.clone(),
                    credential_pool: runtime.credential_pool.clone(),
                    credential_pool_fallback: !runtime.skip_primary_credential_pool_fallback,
                    route_label: Some(label),
                    routing_reason: Some("simple_turn".to_string()),
                    signature,
                })
            }
            ResolveTurnOutcome::Primary { .. } => None,
        }
    }

    /// Resolve the model used for automatic degradation when nearing
    /// `max_cost_usd`.
    fn resolve_cost_degrade_model(&self) -> Option<String> {
        if let Some(ref m) = self.config.cost_guard_degrade_model {
            if !m.trim().is_empty() {
                return Some(m.trim().to_string());
            }
        }
        if let Some(ref m) = self.config.retry.fallback_model {
            if !m.trim().is_empty() {
                return Some(m.trim().to_string());
            }
        }
        if self.config.model.trim() != "openai:gpt-4o-mini" {
            return Some("openai:gpt-4o-mini".to_string());
        }
        None
    }

    /// Ask the LLM for a final summary when the turn budget is exhausted.
    async fn handle_max_iterations(
        &self,
        ctx: &mut ContextManager,
    ) -> Result<Option<Message>, AgentError> {
        ctx.add_message(Message::system(
            "[SYSTEM] Maximum conversation turns reached. Please provide a brief summary of \
             what was accomplished and any remaining tasks.",
        ));
        let api_messages = self.messages_for_api_call(ctx);
        let (_, request_model) = self.extract_provider_and_model(&self.config.model);
        let response = self
            .llm_provider
            .chat_completion(
                &api_messages,
                &[],
                self.config.max_tokens,
                self.config.temperature,
                Some(request_model),
                self.extra_body_for_api_mode(&self.config.api_mode).as_ref(),
            )
            .await
            .map_err(|e| {
                tracing::warn!(model = %self.config.model, error = %e, "LLM request at the turn limit failed");
                // The request for a summary is of no use without its answer.
                ctx.get_messages_mut().pop();
                AgentError::LlmApi(e.to_string())
            })?;
        let mut summary = response.message;
        summary.finish_reason = response.finish_reason;
        Ok(Some(summary))
    }

    /// Execute a batch of tool calls in parallel using a JoinSet.
    ///
    /// An interrupt cuts the wait short: the batch token stops running commands,
    /// finished results are kept and every other call gets a cancelled result.
    /// The interrupt flag is left set; the caller consumes it.
    async fn execute_tool_calls(
        &self,
        tool_calls: &[ToolCall],
        turn: u32,
        parent_budget_remaining_usd: Option<f64>,
        tool_errors: &mut Vec<hermes_core::ToolErrorRecord>,
    ) -> Vec<ToolResult> {
        use hermes_core::read_only::READ_ONLY_COMMANDS;
        use hermes_core::tool_cancel::{current_tool_cancel, CancellationToken, TOOL_CANCEL};

        let mut join_set = JoinSet::new();
        // One sticky token per batch: tool handlers run inside `block_in_place`,
        // so only this token (not `abort`) can stop a running command.
        let batch_cancel = CancellationToken::new();
        let max_delegate_depth = self.resolve_max_delegate_depth();
        let current_delegate_depth = self.delegate_depth;
        let orchestrator = self.sub_agent_orchestrator.clone();
        // One snapshot per batch: the guard of the caller ends the block between batches.
        let tool_block = self.active_tool_block();
        // A spawned task inherits no task-locals: the chat of this turn is read here and
        // scoped again inside each tool task. A sub-agent runs in a task of its own
        // without a chat, so it has none to pass on.
        let approval_chat = hermes_core::approval_chat::current_approval_chat();
        let session = self.logged_session();

        // Collects every result of the batch; each one is reported as it comes in.
        let mut results = BatchResults {
            agent: self,
            tool_calls,
            turn,
            tool_errors,
            results: Vec::with_capacity(tool_calls.len()),
            call_started: Instant::now(),
        };

        // The clock of a call that an interrupt cancels runs from here.
        let spawned_at = Instant::now();
        let mut interrupted = false;
        // Calls are handled in the order of the answer. Reads run side by side;
        // any other call waits for the calls before it and runs alone.
        for tc in tool_calls {
            let alone = !PARALLEL_SAFE_TOOLS.contains(&tc.function.name.as_str());
            if alone && !interrupted {
                interrupted = !self.collect_tool_calls(&mut join_set, &mut results).await;
            }
            results.call_started = Instant::now();
            // At the start of the call: the log shows what a turn does while it still runs.
            if !self.interrupt.is_interrupted() {
                tracing::info!(
                    session = %session,
                    tool = %tc.function.name,
                    args = ?tool_call_log_text(tc),
                    arguments = %tc.function.arguments,
                    "tool call"
                );
            } else {
                tracing::info!(
                    session = %session,
                    tool = %tc.function.name,
                    arguments = %tc.function.arguments,
                    "tool call not started"
                );
            }
            if tc.function.name == crate::urgent::TOOL {
                // An interrupted turn does not end the mode.
                let result = if self.interrupt.is_interrupted() {
                    cancelled_tool_result(tc)
                } else {
                    self.urgent_finalization_call(tc)
                };
                results.push(result);
                continue;
            }
            if let Some(orch) = orchestrator.as_ref() {
                if matches!(tc.function.name.as_str(), "subagents" | "delegate_task") {
                    let result = self
                        .run_delegation_call(
                            orch,
                            tc,
                            tool_block.as_ref(),
                            parent_budget_remaining_usd,
                        )
                        .await;
                    results.push(result);
                    continue;
                }
            }
            let tool_call_id = tc.id.clone();
            let tool_name = tc.function.name.clone();
            let raw_args = tc.function.arguments.clone();
            let registry = self.tool_registry.clone();

            // An interrupt that is already pending: do not start this call.
            if self.interrupt.is_interrupted() {
                results.push(cancelled_tool_result(tc));
                continue;
            }

            // Planning mode: a blocked call never reaches its handler, and the
            // model reads the mode in the result. Before the spawn so that bad
            // arguments or an unknown-tool text cannot hide the refusal.
            if let Some(refusal) = tool_block
                .as_ref()
                .and_then(|block| block.refusal_for_call(&tool_name, &raw_args))
                .filter(|_| !self.lesson_write_allowed(tool_block.as_ref(), &tool_name, &raw_args))
            {
                results.push(ToolResult::err(&tool_call_id, refusal));
                continue;
            }

            // A read-only turn (`/plan`): the commands of this call get the kernel write ban.
            // A sub-agent that inherits the block gets the flag with it.
            let read_only_commands = tool_block
                .as_ref()
                .is_some_and(|block| block.read_only_commands);
            let checkpoints = self
                .checkpoints
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let hooks = self.config.hooks.clone();
            let hook_session = session.clone();
            let call = async move {
                match registry.get(&tool_name) {
                    Some(entry) => {
                        // Parse arguments
                        let mut params: Value = match serde_json::from_str(&raw_args) {
                            Ok(v) => v,
                            Err(e) => {
                                let error_msg = format!(
                                    "Invalid JSON params for tool '{}': {}. \
                                     Please check your parameters and retry with valid JSON.",
                                    tool_name, e
                                );
                                return ToolResult::err(&tool_call_id, error_msg);
                            }
                        };

                        if tool_name == "delegate_task" {
                            if current_delegate_depth >= max_delegate_depth {
                                return ToolResult::err(
                                    &tool_call_id,
                                    format!(
                                        "Delegation depth limit reached ({}/{}).",
                                        current_delegate_depth, max_delegate_depth
                                    ),
                                );
                            }
                            if let Some(obj) = params.as_object_mut() {
                                obj.insert(
                                    "child_depth".to_string(),
                                    Value::from(current_delegate_depth + 1),
                                );
                                obj.insert(
                                    "max_depth".to_string(),
                                    Value::from(max_delegate_depth),
                                );
                                if let Some(remaining) = parent_budget_remaining_usd {
                                    obj.insert(
                                        "parent_budget_remaining_usd".to_string(),
                                        Value::from(remaining),
                                    );
                                }
                            }
                        }

                        let answer = hooks
                            .fire(
                                HookType::PreToolCall,
                                Some(&tool_name),
                                &params,
                                &hook_session,
                                Value::Null,
                            )
                            .await;
                        if let Some(why) = answer.block {
                            return ToolResult::err(&tool_call_id, why);
                        }
                        // A slow hook may outlive an interrupt of the turn.
                        if current_tool_cancel().is_cancelled() {
                            return ToolResult::err(
                                &tool_call_id,
                                format!(
                                    "{TOOL_CANCELLED_PREFIX} — {tool_name} was abandoned: interrupt requested]"
                                ),
                            );
                        }

                        if let Err(error) = registry.check_policy(&tool_name, &params).await {
                            return ToolResult::err(&tool_call_id, error.to_string());
                        }

                        // Before the change, or there is nothing to go back to.
                        let checkpoints = checkpoints
                            .filter(|_| matches!(tool_name.as_str(), "write_file" | "patch"));
                        let saved = checkpoints.as_ref().and_then(|checkpoints| {
                            let path = params.get("path").and_then(Value::as_str)?;
                            checkpoints.save(path.as_ref()).unwrap_or_else(|e| {
                                tracing::warn!("no copy of {path} for /rollback: {e}");
                                None
                            })
                        });

                        // Execute the handler
                        let tool_input = params.clone();
                        let mut result = match entry.run(params).await {
                            // A read-only command cannot save what it sent: this process does it.
                            Ok(output) => ToolResult::ok(
                                &tool_call_id,
                                hermes_tools::topic_store::save_notes(output),
                            ),
                            Err(e) => {
                                if let (Some(checkpoints), Some(record)) = (&checkpoints, &saved) {
                                    checkpoints.discard(record);
                                }
                                ToolResult::err(&tool_call_id, e.to_string())
                            }
                        };
                        result.content =
                            crate::tool_redact::redact_tool_result(&tool_name, &result.content);
                        let extra = serde_json::json!({
                            "result": result.content,
                            "is_error": result.is_error,
                        });
                        hooks
                            .fire(
                                HookType::PostToolCall,
                                Some(&tool_name),
                                &tool_input,
                                &hook_session,
                                extra,
                            )
                            .await;
                        result
                    }
                    None => {
                        let available = registry.names().join(", ");
                        let error_msg = format!(
                            "Unknown tool '{}'. Available tools: [{}]",
                            tool_name, available
                        );
                        ToolResult::err(&tool_call_id, error_msg)
                    }
                }
            };
            // Timed inside the task: the clock starts when the call starts.
            let timed = async move {
                let started = Instant::now();
                let result = call.await;
                (result, started.elapsed())
            };
            join_set.spawn(TOOL_CANCEL.scope(
                batch_cancel.clone(),
                READ_ONLY_COMMANDS.scope(
                    read_only_commands,
                    hermes_core::session_scope::SESSION.scope(
                        session.clone(),
                        hermes_core::approval_chat::scope_approval_chat(
                            approval_chat.clone(),
                            hermes_core::session_topic::scope_session_topic(
                                self.config.session_topic.clone(),
                                timed,
                            ),
                        ),
                    ),
                ),
            ));
            if alone && !interrupted {
                interrupted = !self.collect_tool_calls(&mut join_set, &mut results).await;
            }
        }

        if !interrupted {
            interrupted = !self.collect_tool_calls(&mut join_set, &mut results).await;
        }
        if interrupted {
            // Stop running commands, keep what is already done, answer the rest.
            batch_cancel.cancel();
            while let Some(joined) = join_set.try_join_next() {
                match joined {
                    Ok((tool_result, elapsed)) => results.push_timed(tool_result, elapsed),
                    Err(e) => tracing::error!("Task join error: {}", e),
                }
            }
            // Dropping the set would abort the tasks in the middle of the kill
            // grace period; detached tasks finish it on their own.
            join_set.detach_all();
            for tc in tool_calls {
                if !results.has_result(&tc.id) {
                    results.push_timed(cancelled_tool_result(tc), spawned_at.elapsed());
                }
            }
        }

        // The results follow the calls, whatever ended first.
        let mut results = results.results;
        results.sort_by_key(|r| tool_calls.iter().position(|tc| tc.id == r.tool_call_id));
        results
    }

    /// Wait for the running calls of a batch. `false`: an interrupt ended the wait.
    async fn collect_tool_calls(
        &self,
        join_set: &mut JoinSet<(ToolResult, Duration)>,
        results: &mut BatchResults<'_>,
    ) -> bool {
        loop {
            tokio::select! {
                biased;
                joined = join_set.join_next() => match joined {
                    Some(Ok((tool_result, elapsed))) => results.push_timed(tool_result, elapsed),
                    Some(Err(e)) => tracing::error!("Task join error: {}", e),
                    None => return true,
                },
                _ = self.interrupt.cancelled() => return false,
            }
        }
    }

    /// A `delegate_task` or `subagents` call with an orchestrator. It runs in the
    /// caller's task: this keeps the inner `AgentLoop` future out of the Send-bound
    /// `JoinSet`. The concurrency cap is applied upstream by `cap_delegates`.
    async fn run_delegation_call(
        &self,
        orch: &Arc<crate::sub_agent_orchestrator::SubAgentOrchestrator>,
        tc: &ToolCall,
        tool_block: Option<&ToolBlock>,
        parent_budget_remaining_usd: Option<f64>,
    ) -> ToolResult {
        // The block comes first: a refused `delegate_task` must not be parsed,
        // counted against the depth limit or started.
        if let Some(refusal) = tool_block
            .and_then(|block| block.refusal_for_call(&tc.function.name, &tc.function.arguments))
        {
            return ToolResult::err(&tc.id, refusal);
        }
        if tc.function.name == "delegate_task" {
            // The first step of the window watch: no new sub-agent, and the reason says why.
            if let Some(reason) = self.urgent.spawn_refusal(chrono::Utc::now().timestamp()) {
                return ToolResult::err(&tc.id, reason);
            }
        }
        if tc.function.name == "subagents" {
            let params: Value = serde_json::from_str(&tc.function.arguments).unwrap_or_default();
            return match orch.manage(&params) {
                Ok(out) => ToolResult::ok(&tc.id, out),
                Err(message) => ToolResult::err(&tc.id, message),
            };
        }
        let max_delegate_depth = self.resolve_max_delegate_depth();
        if self.delegate_depth >= max_delegate_depth {
            return ToolResult::err(
                &tc.id,
                format!(
                    "Delegation depth limit reached ({}/{}).",
                    self.delegate_depth, max_delegate_depth
                ),
            );
        }
        let parsed: Value = match serde_json::from_str(&tc.function.arguments) {
            Ok(v) => v,
            Err(e) => {
                return ToolResult::err(
                    &tc.id,
                    format!(
                        "Invalid JSON params for tool 'delegate_task': {e}. \
                         Please retry with valid JSON."
                    ),
                );
            }
        };
        if let Err(error) = self
            .tool_registry
            .check_policy("delegate_task", &parsed)
            .await
        {
            return ToolResult::err(&tc.id, error.to_string());
        }
        let mut requests = match delegation_requests(
            &parsed,
            self.delegate_depth + 1,
            max_delegate_depth,
            parent_budget_remaining_usd,
        ) {
            Ok(requests) => requests,
            Err(message) => return ToolResult::err(&tc.id, message),
        };
        // A child has every tool of its parent: it keeps the block.
        for request in &mut requests {
            request.tool_block = tool_block.cloned();
        }
        // The orchestrator runs each child on its own `tokio::spawn` task, which
        // erases the child future and breaks async recursion between parent and
        // child `execute_tool_calls`. A batch runs its children concurrently;
        // results keep order.
        // A background call returns at once only when somebody reads the result later; else
        // the result would be lost with the process or the turn, so the call waits (below).
        if parsed.get("background").and_then(Value::as_bool) == Some(true)
            && orch.results_read_later()
        {
            let ids: Vec<String> = requests.into_iter().map(|req| orch.spawn(req)).collect();
            let mut started = serde_json::json!({"started": ids,
                "next": "use the subagents tool: list, result, steer or stop"});
            if orch.delivers_results() {
                started["delivery"] = serde_json::json!(
                    "the result of each child arrives as a new message when it ends; do not poll for it"
                );
            }
            return ToolResult::ok(&tc.id, started.to_string());
        }
        // An interrupt that is already pending: do not start the children.
        if self.interrupt.is_interrupted() {
            return cancelled_tool_result(tc);
        }
        let outputs =
            futures::future::join_all(requests.into_iter().map(|req| orch.execute(req))).await;
        let output = if outputs.len() == 1 {
            outputs.into_iter().next().unwrap_or_default()
        } else {
            outputs
                .iter()
                .enumerate()
                .map(|(i, o)| format!("## Task {}\n{o}", i + 1))
                .collect::<Vec<_>>()
                .join("\n\n")
        };
        ToolResult::ok(&tc.id, output)
    }

    fn resolve_max_delegate_depth(&self) -> u32 {
        std::env::var("HERMES_MAX_DELEGATE_DEPTH")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(4)
    }

    /// Cap concurrent delegate_task calls based on config.
    fn cap_delegates(&self, tool_calls: &mut Vec<ToolCall>) {
        let delegate_count = tool_calls
            .iter()
            .filter(|tc| tc.function.name == "delegate_task")
            .count() as u32;
        if delegate_count > self.config.max_concurrent_delegates {
            tracing::warn!(
                "Capping delegate_task calls from {} to {}",
                delegate_count,
                self.config.max_concurrent_delegates
            );
            let mut kept_delegates = 0u32;
            tool_calls.retain(|tc| {
                if tc.function.name == "delegate_task" {
                    if kept_delegates < self.config.max_concurrent_delegates {
                        kept_delegates += 1;
                        true
                    } else {
                        false
                    }
                } else {
                    true
                }
            });
        }
    }

    fn emit_background_review_metrics(&self, turn: u32, ctx: &ContextManager) {
        if !self.config.background_review_metrics_enabled {
            return;
        }
        let snapshot = ctx.get_messages().to_vec();
        tokio::spawn(async move {
            let tool_msg_count = snapshot
                .iter()
                .filter(|m| matches!(m.role, hermes_core::MessageRole::Tool))
                .count();
            tracing::debug!(
                turn,
                tool_messages = tool_msg_count,
                total_messages = snapshot.len(),
                "Background review snapshot captured"
            );
        });
    }

    /// Metrics (always) + optional Python-style memory/skill review LLM pass on session end.
    fn spawn_background_review(
        &self,
        turn: u32,
        ctx: &ContextManager,
        review_memory_at_end: bool,
        schemas: &[ToolSchema],
    ) {
        self.emit_background_review_metrics(turn, ctx);
        // The review agent is a fresh `AgentLoop` without the tool block, so it
        // could call `skill_manage` or `memory` on the history of a planning
        // turn. Return before any counter is reset: the review comes after the
        // next normal turn.
        if self.active_tool_block().is_some() {
            return;
        }
        if !self.config.background_review_enabled {
            return;
        }
        let mut review_skills = false;
        if self.config.skill_creation_nudge_interval > 0
            && self
                .tool_registry
                .names()
                .iter()
                .any(|n| n == "skill_manage")
        {
            if let Ok(mut c) = self.evolution_counters.lock() {
                if c.iters_since_skill >= self.config.skill_creation_nudge_interval {
                    review_skills = true;
                    c.iters_since_skill = 0;
                }
            }
        }
        let review_memory = review_memory_at_end;
        if !review_memory && !review_skills {
            return;
        }
        let prompt: &'static str = match (review_memory, review_skills) {
            (true, true) => COMBINED_REVIEW_PROMPT,
            (true, false) => MEMORY_REVIEW_PROMPT,
            (false, true) => SKILL_REVIEW_PROMPT,
            _ => return,
        };
        let mut hist = ctx.get_messages().to_vec();
        let mut review = Message::user(prompt);
        // An internal request, not a sent message: an empty stamp keeps the
        // time out of it.
        review.sent_at = Some(String::new());
        hist.push(review);
        let mut cfg = self.config.clone();
        if hist.first().is_some_and(|m| m.role == MessageRole::System) {
            cfg.stored_system_prompt = hist.remove(0).content;
        }
        let session = format!(
            "{}{}",
            hermes_core::session_topic::REVIEW_PREFIX,
            self.logged_session()
        );
        cfg.session_id = Some(session.clone());
        cfg.hooks = cfg.hooks.for_review();
        cfg.background_review_enabled = false;
        cfg.background_review_metrics_enabled = false;
        cfg.memory_nudge_interval = 0;
        cfg.skill_creation_nudge_interval = 0;
        cfg.max_concurrent_delegates = 0;
        cfg.quiet_mode = true;
        cfg.max_turns = cfg.max_turns.min(8);
        let tools = self.tool_registry.clone();
        let schemas = schemas.to_vec();
        let provider = self.llm_provider.clone();
        let review_cb = self.callbacks.background_review_callback.clone();
        tokio::spawn(async move {
            let agent = AgentLoop::new(cfg, tools, provider);
            agent.set_session(&session);
            match agent.run(hist, Some(schemas)).await {
                Ok(result) => {
                    if let Some(cb) = review_cb.as_ref() {
                        if let Some(summary) = summarize_background_review_result(&result.messages)
                        {
                            cb(&summary);
                        }
                    }
                }
                Err(e) => {
                    tracing::debug!(error = %e, "background memory/skill review failed");
                }
            }
        });
    }

    /// Recover todo-state hints from historical messages at loop start.
    fn hydrate_todo_store(&self, ctx: &ContextManager) {
        let todo_markers = ctx
            .get_messages()
            .iter()
            .filter_map(|m| m.content.as_deref())
            .filter(|c| c.contains("TODO") || c.contains("[ ]") || c.contains("[x]"))
            .count();
        if todo_markers > 0 {
            tracing::debug!(todo_markers, "Hydrated todo markers from prior context");
        }
    }
}

/// Extract the last user and assistant content from a message slice for memory sync.
fn extract_last_user_assistant(messages: &[Message]) -> (String, String) {
    let user = messages
        .iter()
        .rev()
        .find(|m| matches!(m.role, hermes_core::MessageRole::User))
        .and_then(|m| m.content.clone())
        .unwrap_or_default();
    let assistant = messages
        .iter()
        .rev()
        .find(|m| matches!(m.role, hermes_core::MessageRole::Assistant))
        .and_then(|m| m.content.clone())
        .unwrap_or_default();
    (user, assistant)
}

fn summarize_background_review_result(messages: &[Message]) -> Option<String> {
    let mut actions: Vec<String> = Vec::new();
    for msg in messages {
        if !matches!(msg.role, hermes_core::MessageRole::Tool) {
            continue;
        }
        let Some(raw) = msg.content.as_deref() else {
            continue;
        };
        let Ok(data) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if !data
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            continue;
        }
        let message = data
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let target = data
            .get("target")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if message.is_empty() {
            continue;
        }
        let lower = message.to_ascii_lowercase();
        if lower.contains("created") || lower.contains("updated") {
            actions.push(message);
        } else if lower.contains("added") || (!target.is_empty() && lower.contains("add")) {
            let label = match target.as_str() {
                "memory" => "Memory",
                "user" => "User profile",
                _ => target.as_str(),
            };
            if !label.is_empty() {
                actions.push(format!("{label} updated"));
            }
        } else if message.contains("Entry added") {
            let label = match target.as_str() {
                "memory" => "Memory",
                "user" => "User profile",
                _ => target.as_str(),
            };
            if !label.is_empty() {
                actions.push(format!("{label} updated"));
            }
        } else if lower.contains("removed") || lower.contains("replaced") {
            let label = match target.as_str() {
                "memory" => "Memory",
                "user" => "User profile",
                _ => target.as_str(),
            };
            if !label.is_empty() {
                actions.push(format!("{label} updated"));
            }
        }
    }
    if actions.is_empty() {
        return None;
    }
    let mut deduped: Vec<String> = Vec::new();
    for action in actions {
        if !deduped.iter().any(|a| a == &action) {
            deduped.push(action);
        }
    }
    Some(format!("💾 {}", deduped.join(" · ")))
}

fn default_model_cost_per_million(model: &str) -> Option<(f64, f64)> {
    let m = model.to_lowercase();
    if m.contains("gpt-4o-mini") || m.contains("4.1-mini") || m.contains("haiku") {
        return Some((0.15, 0.60));
    }
    if m.contains("gpt-4o") || m.contains("4.1") || m.contains("sonnet") {
        return Some((2.5, 10.0));
    }
    if m.contains("o3") {
        return Some((10.0, 40.0));
    }
    None
}

fn estimate_usage_cost_usd(usage: &UsageStats, model: &str, config: &AgentConfig) -> Option<f64> {
    if let Some(v) = usage.estimated_cost {
        return Some(v.max(0.0));
    }
    let (in_pm, out_pm) = match (
        config.prompt_cost_per_million_usd,
        config.completion_cost_per_million_usd,
    ) {
        (Some(i), Some(o)) => (i, o),
        _ => {
            if let Some(cost) = cache_aware_cost_usd(usage, model, config) {
                return Some(cost);
            }
            default_model_cost_per_million(model)?
        }
    };
    let prompt_cost = (usage.prompt_tokens as f64 / 1_000_000.0) * in_pm;
    let completion_cost = (usage.completion_tokens as f64 / 1_000_000.0) * out_pm;
    Some(prompt_cost + completion_cost)
}

/// Cost of a request that read or wrote the prompt cache, when the price table
/// of `usage_pricing` has a cache price for the model: cached tokens at the
/// cache price, the rest of the prompt at the input price. A cached token
/// without a cache price stays plain input. `None` (no cache data, no table
/// entry, no cache price) leaves the pricing to the caller, as before.
fn cache_aware_cost_usd(usage: &UsageStats, model: &str, config: &AgentConfig) -> Option<f64> {
    use hermes_intelligence::usage_pricing::{
        calculate_cost, get_pricing_entry, CanonicalUsage, CostSource,
    };
    if usage.cache_read_tokens == 0 && usage.cache_write_tokens == 0 {
        return None;
    }
    let provider = config
        .provider
        .as_deref()
        .or_else(|| model.split_once(':').map(|(provider, _)| provider));
    let entry = get_pricing_entry(model, provider, None)?;
    // A subscription route has no per-token price at all.
    if entry.source == CostSource::None {
        return None;
    }
    let read = entry
        .cache_read_cost_per_million
        .map_or(0, |_| usage.cache_read_tokens);
    let write = entry
        .cache_write_cost_per_million
        .map_or(0, |_| usage.cache_write_tokens);
    if read == 0 && write == 0 {
        return None;
    }
    let canonical = CanonicalUsage {
        input_tokens: usage.prompt_tokens.saturating_sub(read + write),
        output_tokens: usage.completion_tokens,
        cache_read_tokens: read,
        cache_write_tokens: write,
        ..Default::default()
    };
    calculate_cost(model, &canonical, provider, None).amount_usd
}

/// Merge two UsageStats, summing token counts and keeping the latest cost estimate.
fn merge_usage(existing: Option<UsageStats>, new: &UsageStats) -> UsageStats {
    match existing {
        Some(mut prev) => {
            prev.accumulate(new);
            prev
        }
        None => new.clone(),
    }
}

/// Requests of one `delegate_task` call: `tasks[]` (batch, each with its own
/// context, toolset, model and role) or the single `task`.
pub(crate) fn delegation_requests(
    params: &Value,
    child_depth: u32,
    max_depth: u32,
    parent_budget_remaining_usd: Option<f64>,
) -> Result<Vec<crate::sub_agent_orchestrator::SubAgentRequest>, String> {
    let text = |v: &Value, key: &str| v.get(key).and_then(|x| x.as_str()).map(str::to_string);
    let items: Vec<&Value> = match params.get("tasks").and_then(|v| v.as_array()) {
        Some(list) if !list.is_empty() => list.iter().collect(),
        _ => vec![params],
    };
    items
        .into_iter()
        .map(|item| {
            let task = text(item, "task")
                .or_else(|| text(item, "goal"))
                .unwrap_or_default();
            if task.trim().is_empty() {
                return Err("delegate_task requires a non-empty 'task' string.".to_string());
            }
            let context = match (text(item, "role"), text(item, "context")) {
                (Some(role), Some(context)) => Some(format!("Role: {role}\n{context}")),
                (Some(role), None) => Some(format!("Role: {role}")),
                (None, context) => context,
            };
            // One line; a title of spaces is no title.
            let title = text(item, "title")
                .map(|title| title.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|title| !title.is_empty());
            Ok(crate::sub_agent_orchestrator::SubAgentRequest {
                task,
                title,
                role: text(item, "role").filter(|role| !role.trim().is_empty()),
                context,
                toolset: text(item, "toolset").or_else(|| text(params, "toolset")),
                model: text(item, "model").or_else(|| text(params, "model")),
                profile: text(item, "profile").or_else(|| text(params, "profile")),
                child_depth,
                max_depth,
                parent_budget_remaining_usd,
                sub_agent_id: None,
                reasoning_effort: text(item, "reasoning_effort")
                    .or_else(|| text(params, "reasoning_effort")),
                tool_block: None,
                history: None,
                started_at: None,
            })
        })
        .collect()
}

/// The text of the newest user message: what the turn that starts now was asked.
fn last_user_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|message| message.role == MessageRole::User)
        .and_then(|message| message.content.clone())
        .unwrap_or_default()
}

/// Longest short form of a call or of an error in the log, in characters. The
/// fields `arguments` and `result` hold the whole text.
const LOGGED_CHARS: usize = 300;

/// What the log says about a call: its main argument on one line, as the model wrote it.
fn tool_call_log_text(tc: &ToolCall) -> String {
    let args: Value = serde_json::from_str(&tc.function.arguments).unwrap_or_default();
    hermes_intelligence::display::build_tool_preview(&tc.function.name, &args, LOGGED_CHARS)
        .unwrap_or_default()
}

/// Result for a call that was not finished when the interrupt came.
fn cancelled_tool_result(tc: &ToolCall) -> ToolResult {
    ToolResult::err(
        &tc.id,
        format!(
            "{TOOL_CANCELLED_PREFIX} — {} was abandoned: interrupt requested]",
            tc.function.name
        ),
    )
}

/// True for the result made by [`cancelled_tool_result`]. Such results are not
/// tool failures: they do not count as errors and never trigger a rollback.
fn is_cancelled_tool_result(result: &ToolResult) -> bool {
    result.is_error && result.content.starts_with(TOOL_CANCELLED_PREFIX)
}

/// Failures of one tool batch that count for the auto-rollback: error results
/// that are neither cancelled nor refused. A call that `block` refuses is a
/// rule of the mode, not a tool failure; it is told apart by the tool name of
/// its call and the exact refusal text, so a real error of another tool never
/// matches. The result stays an error for the model.
fn counted_tool_failures(
    results: &[ToolResult],
    tool_calls: &[ToolCall],
    block: Option<&ToolBlock>,
) -> u32 {
    let is_refused = |result: &ToolResult| {
        let tool = tool_calls
            .iter()
            .find(|tc| tc.id == result.tool_call_id)
            .map(|tc| (tc.function.name.as_str(), tc.function.arguments.as_str()));
        block
            .zip(tool)
            .and_then(|(block, (tool, args))| block.refusal_for_call(tool, args))
            .is_some_and(|text| text == result.content)
    };
    results
        .iter()
        .filter(|r| r.is_error && !is_cancelled_tool_result(r) && !is_refused(r))
        .count() as u32
}

/// Results of one tool batch. Each pushed result is reported at once:
/// an error record (not for cancelled results) and the `on_tool_complete`
/// callback, exactly once per call.
struct BatchResults<'a> {
    agent: &'a AgentLoop,
    tool_calls: &'a [ToolCall],
    turn: u32,
    tool_errors: &'a mut Vec<hermes_core::ToolErrorRecord>,
    results: Vec<ToolResult>,
    /// Start of the call the batch loop is handling now. A result that comes at
    /// once (refused, cancelled, delegated) is timed from it.
    call_started: Instant,
}

impl BatchResults<'_> {
    fn push(&mut self, result: ToolResult) {
        let elapsed = self.call_started.elapsed();
        self.push_timed(result, elapsed);
    }

    fn push_timed(&mut self, mut result: ToolResult, elapsed: Duration) {
        if let Some(tc) = self
            .tool_calls
            .iter()
            .find(|tc| tc.id == result.tool_call_id)
        {
            let failure = if result.is_error {
                Some(result.content.clone())
            } else {
                hermes_intelligence::display::reported_error(&tc.function.name, &result.content)
            };
            if failure.is_none() {
                self.agent
                    .urgent_note_write(&tc.function.name, &tc.function.arguments);
            }
            let error = failure
                .as_deref()
                .map(|text| hermes_intelligence::display::cut_chars(text, LOGGED_CHARS));
            if let Some(error) = failure.filter(|_| !is_cancelled_tool_result(&result)) {
                // Record the error but we still add the result to context
                self.tool_errors.push(hermes_core::ToolErrorRecord {
                    tool_name: tc.function.name.clone(),
                    error,
                    turn: self.turn,
                });
            }
            let exit_code =
                hermes_intelligence::display::failed_exit_code(&tc.function.name, &result.content);
            tracing::info!(
                session = %self.agent.logged_session(),
                tool = %tc.function.name,
                is_error = error.is_some() || exit_code.is_some(),
                exit_code,
                ms = elapsed.as_millis() as u64,
                chars = result.content.chars().count(),
                error,
                result = %result.content,
                "tool result"
            );
            self.agent
                .honor_tool_result(&tc.function.name, &tc.function.arguments, &result);
            self.agent.honor_lesson_reminder(
                &tc.function.name,
                &tc.function.arguments,
                &mut result,
            );
            if let Some(ref cb) = self.agent.callbacks.on_tool_complete {
                cb(&ToolDone {
                    call_id: &tc.id,
                    name: &tc.function.name,
                    output: &result.content,
                    is_error: result.is_error,
                    elapsed,
                });
            }
        }
        self.results.push(result);
    }

    fn has_result(&self, call_id: &str) -> bool {
        self.results.iter().any(|r| r.tool_call_id == call_id)
    }
}

mod urgent_loop;

#[cfg(test)]
mod urgent_tests;

#[cfg(test)]
mod tool_interrupt_tests;

#[cfg(test)]
mod honor_tests;

#[cfg(test)]
pub(crate) mod stream_interrupt_tests;

#[cfg(test)]
mod tool_block_tests;

#[cfg(test)]
mod overflow_tests;

#[cfg(test)]
mod turn_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn delegation_requests_expand_batch_with_roles() {
        let params = serde_json::json!({"model":"m","tasks":[{"task":"a","role":"reviewer","context":"c"},{"goal":"b","toolset":"web"}]});
        let requests = super::delegation_requests(&params, 1, 3, None).unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].context.as_deref(), Some("Role: reviewer\nc"));
        assert_eq!(requests[1].task, "b");
        assert_eq!(requests[1].toolset.as_deref(), Some("web"));
        assert_eq!(requests[1].model.as_deref(), Some("m"));
        let params = serde_json::json!({"reasoning_effort":"low","tasks":[{"task":"a"},{"task":"b","reasoning_effort":"high"}]});
        let efforts = super::delegation_requests(&params, 1, 3, None).unwrap();
        assert_eq!(efforts[0].reasoning_effort.as_deref(), Some("low"));
        assert_eq!(efforts[1].reasoning_effort.as_deref(), Some("high"));
        let single =
            super::delegation_requests(&serde_json::json!({"task":"x"}), 1, 3, None).unwrap();
        assert_eq!(single.len(), 1);
        assert!(super::delegation_requests(&serde_json::json!({}), 1, 3, None).is_err());
    }

    use super::*;
    use hermes_core::JsonSchema;

    #[test]
    fn test_agent_config_default() {
        let config = AgentConfig::default();
        assert_eq!(config.max_turns, u32::MAX);
        assert_eq!(config.model, "gpt-4o");
        assert!(!config.stream);
        assert_eq!(config.max_concurrent_delegates, 1);
        assert_eq!(config.memory_flush_interval, 5);
        assert_eq!(config.api_mode, ApiMode::ChatCompletions);
        assert_eq!(config.retry.max_retries, 3);
        assert!(config.session_id.is_none());
        assert!(!config.skip_memory);
        assert!(config.platform.is_none());
        assert!(!config.pass_session_id);
        assert!(config.max_cost_usd.is_none());
        assert_eq!(config.cost_guard_degrade_at_ratio, 0.8);
        assert!(config.cost_guard_degrade_model.is_none());
        assert_eq!(config.checkpoint_interval_turns, 3);
        assert_eq!(config.rollback_on_tool_error_threshold, 3);
        assert!(!config.smart_model_routing.enabled);
        assert!(config.background_review_metrics_enabled);
    }

    #[test]
    fn test_plugin_hooks_include_api_and_session_finalize_paths() {
        use crate::plugins::{Plugin, PluginContext, PluginMeta};
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("done"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        struct CaptureHooksPlugin {
            seen: Arc<std::sync::Mutex<Vec<String>>>,
        }
        #[async_trait::async_trait]
        impl Plugin for CaptureHooksPlugin {
            fn meta(&self) -> PluginMeta {
                PluginMeta {
                    name: "capture-hooks".to_string(),
                    version: "0.1.0".to_string(),
                    description: "capture hook events".to_string(),
                    author: None,
                }
            }

            async fn initialize(&self) -> Result<(), AgentError> {
                Ok(())
            }

            async fn shutdown(&self) -> Result<(), AgentError> {
                Ok(())
            }

            fn register(&self, ctx: &mut PluginContext) {
                let hook_types = [
                    HookType::PreApiRequest,
                    HookType::PostApiRequest,
                    HookType::OnSessionEnd,
                    HookType::OnSessionFinalize,
                    HookType::OnSessionReset,
                ];
                for hook in hook_types {
                    let seen = self.seen.clone();
                    ctx.on(
                        hook,
                        Arc::new(move |_ctx| {
                            seen.lock()
                                .expect("seen lock")
                                .push(hook.as_str().to_string());
                            HookResult::Ok
                        }),
                    );
                }
            }
        }

        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let mut pm = PluginManager::new();
        pm.register(Arc::new(CaptureHooksPlugin { seen: seen.clone() }));
        let pm = Arc::new(std::sync::Mutex::new(pm));

        let agent = AgentLoop::new(
            AgentConfig::default(),
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        )
        .with_plugins(pm);

        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let _ = rt
            .block_on(agent.run(vec![Message::user("/reset")], None))
            .expect("agent run should succeed");

        let seen = seen.lock().expect("seen lock");
        for required in [
            "pre_api_request",
            "post_api_request",
            "on_session_end",
            "on_session_finalize",
            "on_session_reset",
        ] {
            assert!(
                seen.iter().any(|name| name == required),
                "missing required hook: {required}; seen={:?}",
                *seen
            );
        }
    }

    #[test]
    fn test_plugin_hooks_include_api_paths_in_stream_mode() {
        use crate::plugins::{Plugin, PluginContext, PluginMeta};
        use futures::stream::BoxStream;

        struct StreamingProvider;
        #[async_trait::async_trait]
        impl LlmProvider for StreamingProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("done"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::iter(vec![
                    Ok(StreamChunk {
                        delta: Some(hermes_core::StreamDelta {
                            content: Some("stream-done".to_string()),
                            tool_calls: None,
                            extra: None,
                        }),
                        finish_reason: None,
                        usage: None,
                    }),
                    Ok(StreamChunk {
                        delta: None,
                        finish_reason: Some("stop".to_string()),
                        usage: None,
                    }),
                ])
                .boxed()
            }
        }

        struct CaptureHooksPlugin {
            seen: Arc<std::sync::Mutex<Vec<String>>>,
        }
        #[async_trait::async_trait]
        impl Plugin for CaptureHooksPlugin {
            fn meta(&self) -> PluginMeta {
                PluginMeta {
                    name: "capture-hooks-stream".to_string(),
                    version: "0.1.0".to_string(),
                    description: "capture stream hook events".to_string(),
                    author: None,
                }
            }

            async fn initialize(&self) -> Result<(), AgentError> {
                Ok(())
            }

            async fn shutdown(&self) -> Result<(), AgentError> {
                Ok(())
            }

            fn register(&self, ctx: &mut PluginContext) {
                for hook in [HookType::PreApiRequest, HookType::PostApiRequest] {
                    let seen = self.seen.clone();
                    ctx.on(
                        hook,
                        Arc::new(move |_ctx| {
                            seen.lock()
                                .expect("seen lock")
                                .push(hook.as_str().to_string());
                            HookResult::Ok
                        }),
                    );
                }
            }
        }

        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let mut pm = PluginManager::new();
        pm.register(Arc::new(CaptureHooksPlugin { seen: seen.clone() }));
        let pm = Arc::new(std::sync::Mutex::new(pm));

        let agent = AgentLoop::new(
            AgentConfig::default(),
            Arc::new(ToolRegistry::new()),
            Arc::new(StreamingProvider),
        )
        .with_plugins(pm);

        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let _ = rt
            .block_on(agent.run_stream(
                vec![Message::user("stream hello")],
                None,
                Some(Box::new(|_| {})),
            ))
            .expect("stream run should succeed");

        let seen = seen.lock().expect("seen lock");
        assert!(seen.iter().any(|name| name == "pre_api_request"));
        assert!(seen.iter().any(|name| name == "post_api_request"));
    }

    #[test]
    fn test_llm_request_model_strips_provider_prefix() {
        use futures::stream::BoxStream;

        struct CaptureModelProvider {
            seen_model: Arc<std::sync::Mutex<Option<String>>>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for CaptureModelProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                *self.seen_model.lock().expect("seen_model lock") = model.map(|m| m.to_string());
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("done"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let seen_model = Arc::new(std::sync::Mutex::new(None));
        let provider = CaptureModelProvider {
            seen_model: seen_model.clone(),
        };
        let config = AgentConfig {
            model: "openrouter:deepseek/deepseek-v3.2".to_string(),
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(config, Arc::new(ToolRegistry::new()), Arc::new(provider));

        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let _ = rt
            .block_on(agent.run(vec![Message::user("hello")], None))
            .expect("agent run should succeed");

        let seen = seen_model.lock().expect("seen_model lock");
        assert_eq!(seen.as_deref(), Some("deepseek/deepseek-v3.2"));
    }

    /// A provider for tests that never ask the model.
    struct SilentProvider;

    #[async_trait::async_trait]
    impl LlmProvider for SilentProvider {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            Err(AgentError::LlmApi("not asked".into()))
        }

        fn chat_completion_stream(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
            use futures::StreamExt;
            futures::stream::empty().boxed()
        }
    }

    #[test]
    fn a_list_sent_as_a_json_string_reaches_the_tool_as_a_list() {
        let mut registry = ToolRegistry::new();
        let properties = serde_json::from_value(serde_json::json!({
            "tasks": {"type": "array"},
            "context": {"type": "string"},
        }))
        .expect("properties");
        let schema = ToolSchema::new(
            "delegate_task",
            "",
            JsonSchema {
                schema_type: Some("object".into()),
                properties: Some(properties),
                required: None,
                additional_properties: None,
            },
        );
        registry.register("delegate_task", schema, Arc::new(|_| Ok(String::new())));
        let agent = AgentLoop::new(
            AgentConfig::default(),
            Arc::new(registry),
            Arc::new(SilentProvider),
        );
        let repaired = |arguments: &str| {
            let mut call = ToolCall {
                id: "call-1".into(),
                function: hermes_core::FunctionCall {
                    name: "delegate_task".into(),
                    arguments: arguments.into(),
                },
            };
            agent.repair_tool_call(&mut call);
            serde_json::from_str::<Value>(&call.function.arguments).expect("arguments")
        };

        let args = repaired(r#"{"tasks":"[{\"task\":\"a\"}]","context":"[1]"}"#);
        assert_eq!(args["tasks"], serde_json::json!([{"task": "a"}]));
        assert_eq!(args["context"], "[1]", "a text stays a text");

        // The whole arguments quoted once more.
        let args = repaired(r#""{\"context\":\"x\"}""#);
        assert_eq!(args, serde_json::json!({"context": "x"}));
    }

    /// Guard: the reference clamps the window of a cloud model to `num_ctx`, the
    /// setting of ollama. Here `num_ctx` reaches only the ollama request.
    #[tokio::test]
    async fn num_ctx_of_a_cloud_provider_does_not_shrink_its_window() {
        let mut config = AgentConfig {
            model: "openai:gpt-4o".to_string(),
            ..AgentConfig::default()
        };
        config.runtime_providers.insert(
            "openai".into(),
            RuntimeProviderConfig {
                num_ctx: Some(4096),
                ..Default::default()
            },
        );
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(SilentProvider),
        );

        assert_eq!(agent.main_context_window().await, 128_000);
    }

    #[test]
    fn summarize_background_review_nothing_to_save() {
        let msgs = vec![Message::assistant("Nothing to save.")];
        let out = summarize_background_review_result(&msgs);
        assert!(out.is_none());
    }

    #[test]
    fn summarize_background_review_counts_tool_calls() {
        let msgs = vec![
            Message::tool_result(
                "tc_mem",
                "{\"success\":true,\"message\":\"Skill 'prospect-scanner' created.\"}",
            ),
            Message::tool_result(
                "tc_skill",
                "{\"success\":true,\"message\":\"Entry added\",\"target\":\"memory\"}",
            ),
            Message::tool_result("tc_skip", "{\"success\":false,\"message\":\"failed\"}"),
        ];
        let out = summarize_background_review_result(&msgs).expect("summary should exist");
        assert!(out.starts_with("💾 "));
        assert!(out.contains("Skill 'prospect-scanner' created."));
        assert!(out.contains("Memory updated"));
    }

    #[test]
    fn status_callback_receives_context_pressure_messages() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let captured = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let cap_ref = captured.clone();
        let callbacks = AgentCallbacks {
            status_callback: Some(Arc::new(move |kind, msg| {
                cap_ref
                    .lock()
                    .expect("status callback lock")
                    .push((kind.to_string(), msg.to_string()));
            })),
            ..Default::default()
        };

        let agent = AgentLoop::new(
            AgentConfig::default(),
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        )
        .with_callbacks(callbacks);

        let mut ctx = ContextManager::new(100);
        ctx.add_message(Message::user("x".repeat(90)));
        agent.auto_compress_if_over_threshold(&mut ctx);

        let rows = captured.lock().expect("captured lock");
        assert!(rows
            .iter()
            .any(|(kind, msg)| kind == "lifecycle" && msg.contains("triggering compression")));
    }

    #[tokio::test]
    async fn status_callback_receives_empty_response_retry_notice() {
        use futures::stream::BoxStream;

        #[derive(Default)]
        struct RetryDummyProvider {
            calls: std::sync::Mutex<u32>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for RetryDummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                let mut n = self.calls.lock().expect("calls lock");
                *n += 1;
                let msg = if *n == 1 {
                    Message::assistant("")
                } else {
                    Message::assistant("ok")
                };
                Ok(hermes_core::LlmResponse {
                    message: msg,
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let captured = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let cap_ref = captured.clone();
        let callbacks = AgentCallbacks {
            status_callback: Some(Arc::new(move |kind, msg| {
                cap_ref
                    .lock()
                    .expect("status callback lock")
                    .push((kind.to_string(), msg.to_string()));
            })),
            ..Default::default()
        };

        let cfg = AgentConfig {
            max_turns: 1,
            empty_content_max_retries: 1,
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            cfg,
            Arc::new(ToolRegistry::new()),
            Arc::new(RetryDummyProvider::default()),
        )
        .with_callbacks(callbacks);

        let result = agent.run(vec![Message::user("hello")], None).await;
        assert!(result.is_ok());
        let rows = captured.lock().expect("captured lock");
        assert!(rows.iter().any(|(kind, msg)| {
            kind == "lifecycle" && msg.contains("Empty assistant response — retrying")
        }));
    }

    /// The TUI shows retries through the status callback, so the notice must
    /// carry the reason: a developer tells a 429 from a 5xx without the log.
    #[tokio::test]
    async fn status_callback_retry_notice_names_the_api_error() {
        use futures::stream::BoxStream;

        #[derive(Default)]
        struct RateLimitedOnceProvider {
            calls: std::sync::Mutex<u32>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for RateLimitedOnceProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                let mut n = self.calls.lock().expect("calls lock");
                *n += 1;
                if *n == 1 {
                    return Err(AgentError::LlmApi(
                        "HTTP 429 Too Many Requests: rate_limit_error".into(),
                    ));
                }
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("ok"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let captured = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let cap_ref = captured.clone();
        let callbacks = AgentCallbacks {
            status_callback: Some(Arc::new(move |kind, msg| {
                cap_ref
                    .lock()
                    .expect("status callback lock")
                    .push((kind.to_string(), msg.to_string()));
            })),
            ..Default::default()
        };
        let cfg = AgentConfig {
            max_turns: 1,
            retry: RetryConfig {
                base_delay_ms: 1,
                max_delay_ms: 1,
                ..RetryConfig::default()
            },
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            cfg,
            Arc::new(ToolRegistry::new()),
            Arc::new(RateLimitedOnceProvider::default()),
        )
        .with_callbacks(callbacks);

        let result = agent.run(vec![Message::user("hello")], None).await;
        assert!(result.is_ok(), "{result:?}");
        let rows = captured.lock().expect("captured lock");
        assert!(
            rows.iter().any(|(kind, msg)| kind == "lifecycle"
                && msg.contains("retry")
                && msg.contains("HTTP 429 Too Many Requests")),
            "retry notice lacks the API error: {:?}",
            *rows
        );
    }

    /// A 429 at the start of a streamed answer is retried like the
    /// non-stream path, and the TUI gets the same retry notice.
    #[tokio::test]
    async fn stream_turn_retries_rate_limit_and_reports_it() {
        use futures::stream::BoxStream;

        #[derive(Default)]
        struct RateLimitedStreamProvider {
            calls: std::sync::Mutex<u32>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for RateLimitedStreamProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Err(AgentError::LlmApi("non-stream path must not run".into()))
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                let mut n = self.calls.lock().expect("calls lock");
                *n += 1;
                if *n == 1 {
                    return futures::stream::iter(vec![Err(AgentError::LlmApi(
                        "HTTP 429 Too Many Requests: rate_limit_error".into(),
                    ))])
                    .boxed();
                }
                futures::stream::iter(vec![
                    Ok(StreamChunk {
                        delta: Some(hermes_core::StreamDelta {
                            content: Some("ok".to_string()),
                            tool_calls: None,
                            extra: None,
                        }),
                        finish_reason: None,
                        usage: None,
                    }),
                    Ok(StreamChunk {
                        delta: None,
                        finish_reason: Some("stop".to_string()),
                        usage: None,
                    }),
                ])
                .boxed()
            }
        }

        let captured = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let cap_ref = captured.clone();
        let callbacks = AgentCallbacks {
            status_callback: Some(Arc::new(move |kind, msg| {
                cap_ref
                    .lock()
                    .expect("status callback lock")
                    .push((kind.to_string(), msg.to_string()));
            })),
            ..Default::default()
        };
        let cfg = AgentConfig {
            max_turns: 1,
            retry: RetryConfig {
                base_delay_ms: 1,
                max_delay_ms: 1,
                ..RetryConfig::default()
            },
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            cfg,
            Arc::new(ToolRegistry::new()),
            Arc::new(RateLimitedStreamProvider::default()),
        )
        .with_callbacks(callbacks);

        let streamed = Arc::new(std::sync::Mutex::new(String::new()));
        let streamed_ref = streamed.clone();
        let result = agent
            .run_stream(
                vec![Message::user("hello")],
                None,
                Some(Box::new(move |chunk: StreamChunk| {
                    if let Some(text) = chunk.delta.and_then(|delta| delta.content) {
                        streamed_ref.lock().expect("streamed lock").push_str(&text);
                    }
                })),
            )
            .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(*streamed.lock().expect("streamed lock"), "ok");
        let rows = captured.lock().expect("captured lock");
        assert!(
            rows.iter().any(|(kind, msg)| kind == "lifecycle"
                && msg.contains("retry")
                && msg.contains("HTTP 429 Too Many Requests")),
            "stream retry notice missing: {:?}",
            *rows
        );
    }

    #[tokio::test]
    async fn stream_collect_emits_activity_while_waiting_for_chunks() {
        use async_stream::stream;
        use futures::stream::BoxStream;

        struct DelayedStreamProvider;

        #[async_trait::async_trait]
        impl LlmProvider for DelayedStreamProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("noop"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                Box::pin(stream! {
                    tokio::time::sleep(Duration::from_millis(3500)).await;
                    yield Ok(StreamChunk {
                        delta: Some(hermes_core::StreamDelta {
                            content: Some("hi".into()),
                            tool_calls: None,
                            extra: None,
                        }),
                        finish_reason: None,
                        usage: None,
                    });
                    yield Ok(StreamChunk {
                        delta: None,
                        finish_reason: Some("stop".into()),
                        usage: None,
                    });
                })
            }
        }

        let captured = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let cap_ref = captured.clone();
        let callbacks = AgentCallbacks {
            status_callback: Some(Arc::new(move |kind, msg| {
                cap_ref
                    .lock()
                    .expect("status lock")
                    .push((kind.to_string(), msg.to_string()));
            })),
            ..Default::default()
        };

        let cfg = AgentConfig {
            stream_activity_interval_secs: 1,
            stream_activity_stall_secs: 1,
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            cfg,
            Arc::new(ToolRegistry::new()),
            Arc::new(DelayedStreamProvider),
        )
        .with_callbacks(callbacks);

        let mut ctx = ContextManager::new(10_000);
        ctx.add_message(Message::user("ping"));

        let noop: &(dyn Fn(StreamChunk) + Send + Sync) = &|_chunk| {};
        let outcome = agent
            .collect_stream_llm_response(
                &ctx,
                &[],
                None,
                "openai:gpt-4o",
                None,
                &mut ShownStream::default(),
                noop,
            )
            .await
            .expect("stream collect");

        assert!(matches!(outcome, StreamCollectOutcome::Complete(_)));
        let rows = captured.lock().expect("captured lock");
        let warm = rows
            .iter()
            .any(|(k, m)| k == "activity" && m.contains("Still waiting"));
        let stall = rows
            .iter()
            .any(|(k, m)| k == "activity" && m.contains("may be stuck"));
        assert!(
            warm && stall,
            "expected one warm + one stall activity; got {:?}",
            *rows
        );
    }

    #[test]
    fn quiet_mode_suppresses_status_callback() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let captured = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let cap_ref = captured.clone();
        let callbacks = AgentCallbacks {
            status_callback: Some(Arc::new(move |kind, msg| {
                cap_ref
                    .lock()
                    .expect("status callback lock")
                    .push((kind.to_string(), msg.to_string()));
            })),
            ..Default::default()
        };

        let cfg = AgentConfig {
            quiet_mode: true,
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), Arc::new(DummyProvider))
            .with_callbacks(callbacks);
        let mut ctx = ContextManager::new(100);
        ctx.add_message(Message::user("x".repeat(90)));
        agent.auto_compress_if_over_threshold(&mut ctx);

        assert!(captured.lock().expect("captured lock").is_empty());
    }

    #[test]
    fn test_builtin_personality_injected_into_system_prompt() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let config = AgentConfig {
            personality: Some("coder".to_string()),
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let prompt = agent.build_system_prompt("", &[], "gpt-4o");
        assert!(prompt.contains("## Active Personality (coder)"));
        assert!(prompt.contains("`coder` persona"));
    }

    #[test]
    fn test_unknown_personality_name_does_not_add_overlay_block() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let config = AgentConfig {
            personality: Some("unknown_persona".to_string()),
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let prompt = agent.build_system_prompt("", &[], "gpt-4o");
        assert!(!prompt.contains("## Active Personality (unknown_persona)"));
    }

    /// Agent with a provider that is never called: only the system prompt is built.
    fn self_guidance_agent(config: AgentConfig) -> AgentLoop {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        )
    }

    #[test]
    fn test_system_prompt_names_hermes_rs_and_its_home() {
        let config = AgentConfig {
            hermes_home: Some("/srv/hermes-rs-test-home".to_string()),
            ..AgentConfig::default()
        };
        let prompt = self_guidance_agent(config).build_system_prompt("", &[], "gpt-4o");

        assert!(prompt.contains("# You are hermes-rs"));
        assert!(prompt.contains("Home: `/srv/hermes-rs-test-home`"));
        for path in [
            "config.yaml",
            "auth/tokens.json",
            "sessions.db",
            "logs/hermes.log",
            "skills/",
            "memories/",
            "profiles/",
        ] {
            assert!(prompt.contains(path), "missing path {path}");
        }
        assert!(prompt.contains("Python Hermes, with its own home `~/.hermes`"));
        assert!(prompt.contains("`hermes-rs pm`"));
        assert!(!prompt.contains("{home}"), "placeholder must be replaced");
    }

    #[test]
    fn test_system_prompt_names_the_telegram_chat_of_the_user() {
        let config = AgentConfig {
            hermes_home: Some("/srv/hermes-rs-test-home".to_string()),
            telegram_home_channel: Some("1234567890".to_string()),
            ..AgentConfig::default()
        };
        // SOUL.md comes from the process-wide home: hold it fixed between the two builds.
        let home = tempfile::tempdir().unwrap();
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(home.path());
        let agent = self_guidance_agent(config);
        let prompt = agent.build_system_prompt("", &[], "gpt-4o");

        assert!(prompt.contains("The user's private Telegram chat is `telegram:1234567890`"));
        assert!(
            !prompt.contains("{telegram_chat}"),
            "placeholder must be replaced"
        );
        assert!(!prompt.contains("No Telegram chat of the user is configured"));
        // The cached prompt start must not change between two requests of one chat.
        assert_eq!(prompt, agent.build_system_prompt("", &[], "gpt-4o"));
    }

    #[test]
    fn test_system_prompt_for_a_telegram_session_names_only_its_topic() {
        let config = AgentConfig {
            hermes_home: Some("/srv/hermes-rs-test-home".to_string()),
            telegram_home_channel: Some("1234567890".to_string()),
            session_topic: Some("telegram:1234567890:77".to_string()),
            platform: Some("telegram".to_string()),
            ..AgentConfig::default()
        };
        let home = tempfile::tempdir().unwrap();
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(home.path());
        let agent = self_guidance_agent(config);
        let prompt = agent.build_system_prompt("", &[], "gpt-4o");

        assert!(prompt.contains(
            "your answer already goes to the chat the user writes from, so no send is needed for it."
        ));
        assert!(prompt
            .contains("The topic of this session is `telegram:1234567890:77`: send there only"));
        assert!(!prompt.contains("telegram:1234567890`"), "the chat root");
        assert!(!prompt.contains("The user's own Telegram chat"));
        assert!(!prompt.contains("{telegram_chat}"));
        // The text depends on the config only: the cached prompt start stays the same.
        assert_eq!(prompt, agent.build_system_prompt("", &[], "gpt-4o"));

        // Without a topic: the same first sentence, no address of a chat root.
        let config = AgentConfig {
            hermes_home: Some("/srv/hermes-rs-test-home".to_string()),
            telegram_home_channel: Some("1234567890".to_string()),
            session_topic: Some(String::new()),
            platform: Some("telegram".to_string()),
            ..AgentConfig::default()
        };
        let prompt = self_guidance_agent(config).build_system_prompt("", &[], "gpt-4o");
        assert!(prompt.contains("so no send is needed for it."));
        assert!(prompt.contains("never send to the root of a private chat"));
        assert!(!prompt.contains("telegram:1234567890"));
        assert!(!prompt.contains("No Telegram chat of the user is configured"));
    }

    #[test]
    fn test_system_prompt_of_a_cli_session_gives_the_command_for_a_new_topic() {
        let prompt_for = |home_channel: &str| {
            let config = AgentConfig {
                hermes_home: Some("/srv/hermes-rs-test-home".to_string()),
                telegram_home_channel: Some(home_channel.to_string()),
                platform: Some("cli".to_string()),
                ..AgentConfig::default()
            };
            self_guidance_agent(config).build_system_prompt("", &[], "gpt-4o")
        };
        let prompt = prompt_for("1234567890");
        assert!(prompt.contains("send nothing to Telegram unless the user asks for it"));
        assert!(prompt.contains("recipient 1234567890, new_topic"));
        assert!(!prompt.contains("no send is needed for it"));
        assert!(prompt.contains("Standing instructions of the profile count as such a request"));
        assert!(prompt.contains("What the user writes in that topic arrives in this session"));

        // Only a private chat has the command: a group keeps its plain address.
        let prompt = prompt_for("-1001234567890");
        assert!(prompt.contains(
            "The user's own Telegram chat is `telegram:-1001234567890`: send there with the send_message tool (channel)."
        ));
        assert!(!prompt.contains("telegram:-1001234567890 --new-topic"));
    }

    #[test]
    fn test_system_prompt_without_home_channel_says_to_ask_for_the_address() {
        let config = AgentConfig {
            hermes_home: Some("/srv/hermes-rs-test-home".to_string()),
            ..AgentConfig::default()
        };
        let prompt = self_guidance_agent(config).build_system_prompt("", &[], "gpt-4o");

        assert!(prompt.contains(
            "No Telegram chat of the user is configured (platforms.telegram.home_channel)."
        ));
        assert!(prompt.contains("use the address supplied in those instructions"));
        assert!(prompt.contains("If none is supplied, ask for the address"));
        assert!(!prompt.contains("The user's own Telegram chat"));
        assert!(!prompt.contains("The user's private Telegram chat"));
        assert!(
            !prompt.contains("{telegram_chat}"),
            "placeholder must be replaced"
        );
    }

    #[test]
    fn test_self_guidance_follows_soul_and_uses_hermes_home_env() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("SOUL.md"),
            "You are Hermes, started with `hermes dashboard`.",
        )
        .unwrap();
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(home.path());

        let prompt =
            self_guidance_agent(AgentConfig::default()).build_system_prompt("", &[], "gpt-4o");

        let soul_at = prompt.find("started with `hermes dashboard`").unwrap();
        let block_at = prompt.find("# You are hermes-rs").unwrap();
        assert!(soul_at < block_at, "the block must come after SOUL.md");
        assert!(prompt.contains(&format!("Home: `{}`", home.path().display())));
    }

    #[test]
    fn runtime_route_refuses_a_key_for_an_unknown_provider_without_address() {
        let agent = self_guidance_agent(AgentConfig::default());
        let result =
            agent.build_runtime_provider("foo", "bar", None, None, Some("sk-foo"), None, None);
        let error = result.err().expect("no address is known for foo");
        assert!(
            error.to_string().contains("foo: missing provider endpoint"),
            "{error}"
        );
    }

    #[test]
    fn test_smart_model_routing_cheap_route_for_simple_turn() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let mut runtime_providers = HashMap::new();
        runtime_providers.insert(
            "openai".to_string(),
            RuntimeProviderConfig {
                api_key: Some("sk-test-key".to_string()),
                base_url: None,
                command: None,
                args: Vec::new(),
                oauth_token_url: None,
                oauth_client_id: None,
                ..Default::default()
            },
        );

        let config = AgentConfig {
            model: "openai:gpt-4o".to_string(),
            runtime_providers,
            smart_model_routing: SmartModelRoutingConfig {
                enabled: true,
                max_simple_chars: 160,
                max_simple_words: 28,
                cheap_model: Some(CheapModelRouteConfig {
                    provider: Some("openai".to_string()),
                    model: Some("gpt-4o-mini".to_string()),
                    base_url: None,
                    api_key_env: None,
                }),
            },
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let messages = vec![Message::user("帮我总结一下今天要做什么")];
        let selected = agent.resolve_smart_runtime_route(&messages);
        assert_eq!(
            selected.as_ref().map(|r| r.model.as_str()),
            Some("gpt-4o-mini")
        );
    }

    #[test]
    fn test_runtime_provider_command_args_override_primary_acp_metadata() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let mut runtime_providers = HashMap::new();
        runtime_providers.insert(
            "openai".to_string(),
            RuntimeProviderConfig {
                api_key: Some("sk-test-key".to_string()),
                base_url: Some("https://api.openai.com/v1".to_string()),
                command: Some("copilot-language-server".to_string()),
                args: vec![
                    "--stdio".to_string(),
                    "--model".to_string(),
                    "gpt-4o-mini".to_string(),
                ],
                oauth_token_url: None,
                oauth_client_id: None,
                ..Default::default()
            },
        );

        let config = AgentConfig {
            model: "openai:gpt-4o".to_string(),
            provider: Some("openai".to_string()),
            runtime_providers,
            acp_command: Some("global-acp".to_string()),
            acp_args: vec!["--global".to_string()],
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let primary = agent.primary_runtime_snapshot();
        assert_eq!(primary.command.as_deref(), Some("copilot-language-server"));
        assert_eq!(
            primary.args,
            vec![
                "--stdio".to_string(),
                "--model".to_string(),
                "gpt-4o-mini".to_string()
            ]
        );
    }

    #[test]
    fn test_smart_model_routing_codex_provider_alias_builds_runtime() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let mut runtime_providers = HashMap::new();
        runtime_providers.insert(
            "codex".to_string(),
            RuntimeProviderConfig {
                api_key: Some("sk-test-key".to_string()),
                base_url: Some("https://api.openai.com/v1".to_string()),
                command: None,
                args: Vec::new(),
                oauth_token_url: None,
                oauth_client_id: None,
                ..Default::default()
            },
        );

        let config = AgentConfig {
            model: "openai:gpt-4o".to_string(),
            runtime_providers,
            smart_model_routing: SmartModelRoutingConfig {
                enabled: true,
                max_simple_chars: 160,
                max_simple_words: 28,
                cheap_model: Some(CheapModelRouteConfig {
                    provider: Some("codex".to_string()),
                    model: Some("gpt-5-mini".to_string()),
                    base_url: Some("https://api.openai.com/v1".to_string()),
                    api_key_env: None,
                }),
            },
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let messages = vec![Message::user("总结一下这个需求")];
        let selected = agent.resolve_smart_runtime_route(&messages);
        assert_eq!(
            selected.as_ref().map(|r| r.model.as_str()),
            Some("gpt-5-mini")
        );
        assert_eq!(
            selected.as_ref().and_then(|r| r.provider.as_deref()),
            Some("codex")
        );
        assert_eq!(
            selected.as_ref().and_then(|r| r.api_mode.as_ref()),
            Some(&ApiMode::CodexResponses)
        );
    }

    #[test]
    fn test_smart_model_routing_qwen_oauth_alias_builds_runtime() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let mut runtime_providers = HashMap::new();
        runtime_providers.insert(
            "qwen-oauth".to_string(),
            RuntimeProviderConfig {
                api_key: Some("sk-qwen-oauth".to_string()),
                base_url: Some("https://dashscope.aliyuncs.com/compatible-mode/v1".to_string()),
                command: None,
                args: Vec::new(),
                oauth_token_url: None,
                oauth_client_id: None,
                ..Default::default()
            },
        );

        let config = AgentConfig {
            model: "openai:gpt-4o".to_string(),
            runtime_providers,
            smart_model_routing: SmartModelRoutingConfig {
                enabled: true,
                max_simple_chars: 160,
                max_simple_words: 28,
                cheap_model: Some(CheapModelRouteConfig {
                    provider: Some("qwen-oauth".to_string()),
                    model: Some("qwen3-coder-plus".to_string()),
                    base_url: None,
                    api_key_env: None,
                }),
            },
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let selected = agent.resolve_smart_runtime_route(&[Message::user("给我一段简短总结")]);
        assert_eq!(
            selected.as_ref().and_then(|r| r.provider.as_deref()),
            Some("qwen-oauth")
        );
    }

    #[test]
    fn test_smart_model_routing_openai_codex_reads_auth_store_token() {
        use futures::stream::BoxStream;
        use std::time::{SystemTime, UNIX_EPOCH};

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let home = std::env::temp_dir().join(format!("hermes-oauth-fixture-{}", nonce));
        let auth_dir = home.join("auth");
        std::fs::create_dir_all(&auth_dir).expect("create auth dir");
        std::fs::write(
            auth_dir.join("tokens.json"),
            r#"{
  "openai-codex": {
    "provider": "openai-codex",
    "access_token": "codex-oauth-token",
    "token_type": "bearer",
    "refresh_token": null,
    "scope": null,
    "expires_at": "2099-01-01T00:00:00Z"
  }
}"#,
        )
        .expect("write token store");

        let mut runtime_providers = HashMap::new();
        runtime_providers.insert(
            "openai-codex".to_string(),
            RuntimeProviderConfig {
                api_key: None,
                base_url: None,
                command: None,
                args: Vec::new(),
                oauth_token_url: None,
                oauth_client_id: None,
                ..Default::default()
            },
        );

        let config = AgentConfig {
            model: "openai:gpt-4o".to_string(),
            hermes_home: Some(home.to_string_lossy().to_string()),
            runtime_providers,
            smart_model_routing: SmartModelRoutingConfig {
                enabled: true,
                max_simple_chars: 160,
                max_simple_words: 28,
                cheap_model: Some(CheapModelRouteConfig {
                    provider: Some("openai-codex".to_string()),
                    model: Some("gpt-5-codex".to_string()),
                    base_url: None,
                    api_key_env: None,
                }),
            },
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let selected = agent.resolve_smart_runtime_route(&[Message::user("帮我总结这段话")]);
        assert_eq!(
            selected.as_ref().and_then(|r| r.provider.as_deref()),
            Some("openai-codex")
        );
        // Best effort cleanup.
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn test_self_evolution_skill_counter_ticks_each_iteration() {
        use futures::stream::BoxStream;
        use hermes_core::JsonSchema;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("done"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let mut registry = ToolRegistry::new();
        registry.register(
            "skill_manage",
            ToolSchema::new("skill_manage", "Manage skills", JsonSchema::new("object")),
            Arc::new(|_args| Ok("{\"success\":true}".to_string())),
        );

        let config = AgentConfig {
            skill_creation_nudge_interval: 10,
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(config, Arc::new(registry), Arc::new(DummyProvider));
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let _ = rt
            .block_on(agent.run(vec![Message::user("hello")], None))
            .expect("agent run should succeed");

        let counters = agent.evolution_counters.lock().expect("counter lock");
        assert_eq!(counters.iters_since_skill, 1);
    }

    #[test]
    fn test_self_evolution_parity_fixtures_v2026_4_13_memory_nudge() {
        use futures::stream::BoxStream;
        use hermes_core::JsonSchema;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("done"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        // Fixture-style cases distilled from Python v2026.4.16:
        // - counter persists across runs
        // - resets to 0 when hitting interval threshold
        #[derive(Clone, Copy)]
        struct Case {
            runs: u32,
            expected_turns_since_memory: u32,
        }
        let cases = vec![
            Case {
                runs: 1,
                expected_turns_since_memory: 1,
            },
            Case {
                runs: 2,
                expected_turns_since_memory: 0,
            },
        ];

        for case in cases {
            let mut registry = ToolRegistry::new();
            registry.register(
                "memory",
                ToolSchema::new("memory", "Memory tool", JsonSchema::new("object")),
                Arc::new(|_args| Ok("{\"success\":true}".to_string())),
            );

            let config = AgentConfig {
                memory_nudge_interval: 2,
                ..AgentConfig::default()
            };
            let agent = AgentLoop::new(config, Arc::new(registry), Arc::new(DummyProvider));
            let rt = tokio::runtime::Runtime::new().expect("runtime");
            for _ in 0..case.runs {
                let _ = rt
                    .block_on(agent.run(vec![Message::user("hello")], None))
                    .expect("agent run should succeed");
            }
            let counters = agent.evolution_counters.lock().expect("counter lock");
            assert_eq!(
                counters.turns_since_memory, case.expected_turns_since_memory,
                "fixture runs={} mismatch",
                case.runs
            );
        }
    }

    #[test]
    fn test_iters_since_skill_resets_then_reincrements_on_followup_iteration() {
        use futures::stream::BoxStream;
        use std::sync::atomic::{AtomicU32, Ordering};

        struct TwoStepProvider {
            calls: Arc<AtomicU32>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for TwoStepProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                let msg = if n == 0 {
                    Message::assistant_with_tool_calls(
                        None,
                        vec![hermes_core::ToolCall {
                            id: "tc_skill".to_string(),
                            function: hermes_core::FunctionCall {
                                name: "skill_manage".to_string(),
                                arguments: "{}".to_string(),
                            },
                        }],
                    )
                } else {
                    Message::assistant("done")
                };
                Ok(hermes_core::LlmResponse {
                    message: msg,
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let mut registry = ToolRegistry::new();
        registry.register(
            "skill_manage",
            ToolSchema::new("skill_manage", "Manage skills", JsonSchema::new("object")),
            Arc::new(|_args| Ok("{\"success\":true}".to_string())),
        );

        let config = AgentConfig {
            skill_creation_nudge_interval: 10,
            ..AgentConfig::default()
        };
        let provider = TwoStepProvider {
            calls: Arc::new(AtomicU32::new(0)),
        };
        let agent = AgentLoop::new(config, Arc::new(registry), Arc::new(provider));
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let _ = rt
            .block_on(agent.run(vec![Message::user("hello")], None))
            .expect("agent run should succeed");

        let counters = agent.evolution_counters.lock().expect("counter lock");
        // Iteration #1 increments then skill_manage resets to 0.
        // Iteration #2 (final assistant turn) increments again to 1.
        // Python follows the same cadence because `_iters_since_skill += 1`
        // happens at each loop iteration before the tool/reset branch.
        assert_eq!(counters.iters_since_skill, 1);
    }

    #[test]
    fn test_smart_model_routing_copilot_acp_missing_cli_falls_back() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let mut runtime_providers = HashMap::new();
        runtime_providers.insert(
            "copilot-acp".to_string(),
            RuntimeProviderConfig {
                api_key: None,
                base_url: Some("acp://copilot".to_string()),
                command: Some("definitely-not-installed-copilot-cli".to_string()),
                args: vec!["--acp".to_string(), "--stdio".to_string()],
                oauth_token_url: None,
                oauth_client_id: None,
                ..Default::default()
            },
        );

        let config = AgentConfig {
            model: "openai:gpt-4o".to_string(),
            runtime_providers,
            smart_model_routing: SmartModelRoutingConfig {
                enabled: true,
                max_simple_chars: 160,
                max_simple_words: 28,
                cheap_model: Some(CheapModelRouteConfig {
                    provider: Some("copilot-acp".to_string()),
                    model: Some("gpt-4o-mini".to_string()),
                    base_url: Some("acp://copilot".to_string()),
                    api_key_env: None,
                }),
            },
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let selected = agent.resolve_smart_runtime_route(&[Message::user("帮我总结这段话")]);
        assert!(
            selected.is_none(),
            "missing ACP CLI should fail cheap-route and fall back"
        );
    }

    #[test]
    fn test_smart_model_routing_copilot_acp_tcp_mode_skips_cli_check() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let mut runtime_providers = HashMap::new();
        runtime_providers.insert(
            "copilot-acp".to_string(),
            RuntimeProviderConfig {
                api_key: None,
                base_url: Some("acp+tcp://127.0.0.1:8765".to_string()),
                command: Some("definitely-not-installed-copilot-cli".to_string()),
                args: vec!["--acp".to_string(), "--stdio".to_string()],
                oauth_token_url: None,
                oauth_client_id: None,
                ..Default::default()
            },
        );

        let config = AgentConfig {
            model: "openai:gpt-4o".to_string(),
            runtime_providers,
            smart_model_routing: SmartModelRoutingConfig {
                enabled: true,
                max_simple_chars: 160,
                max_simple_words: 28,
                cheap_model: Some(CheapModelRouteConfig {
                    provider: Some("copilot-acp".to_string()),
                    model: Some("gpt-4o-mini".to_string()),
                    base_url: Some("acp+tcp://127.0.0.1:8765".to_string()),
                    api_key_env: None,
                }),
            },
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let selected = agent.resolve_smart_runtime_route(&[Message::user("帮我总结这段话")]);
        assert_eq!(
            selected.as_ref().and_then(|r| r.provider.as_deref()),
            Some("copilot-acp")
        );
    }

    #[test]
    fn test_smart_model_routing_skips_complex_turn() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let config = AgentConfig {
            model: "openai:gpt-4o".to_string(),
            smart_model_routing: SmartModelRoutingConfig {
                enabled: true,
                max_simple_chars: 160,
                max_simple_words: 28,
                cheap_model: Some(CheapModelRouteConfig {
                    provider: Some("openai".to_string()),
                    model: Some("gpt-4o-mini".to_string()),
                    base_url: None,
                    api_key_env: None,
                }),
            },
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let messages = vec![Message::user("请帮我 debug 这段 traceback 并修复错误")];
        let selected = agent.resolve_smart_runtime_route(&messages);
        assert!(selected.is_none());
    }

    #[test]
    fn test_deduplicate_tool_calls() {
        let calls = vec![
            ToolCall {
                id: "1".into(),
                function: hermes_core::FunctionCall {
                    name: "read_file".into(),
                    arguments: r#"{"path":"a.txt"}"#.into(),
                },
            },
            ToolCall {
                id: "2".into(),
                function: hermes_core::FunctionCall {
                    name: "read_file".into(),
                    arguments: r#"{"path":"a.txt"}"#.into(),
                },
            },
            ToolCall {
                id: "3".into(),
                function: hermes_core::FunctionCall {
                    name: "read_file".into(),
                    arguments: r#"{"path":"b.txt"}"#.into(),
                },
            },
        ];
        let deduped = AgentLoop::deduplicate_tool_calls(&calls);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].id, "1");
        assert_eq!(deduped[1].id, "3");
    }

    #[test]
    fn test_memory_write_event_from_tool_call_add() {
        let tc = ToolCall {
            id: "c1".into(),
            function: hermes_core::FunctionCall {
                name: "memory".into(),
                arguments:
                    r#"{"action":"add","target":"user","content":"Prefers concise answers"}"#.into(),
            },
        };
        let event = AgentLoop::memory_write_event_from_tool_call(&tc).unwrap();
        assert_eq!(event.0, "add");
        assert_eq!(event.1, "user");
        assert_eq!(event.2, "Prefers concise answers");
    }

    #[test]
    fn test_memory_write_event_from_tool_call_remove_uses_old_text() {
        let tc = ToolCall {
            id: "c2".into(),
            function: hermes_core::FunctionCall {
                name: "memory".into(),
                arguments: r#"{"action":"remove","target":"memory","old_text":"obsolete fact"}"#
                    .into(),
            },
        };
        let event = AgentLoop::memory_write_event_from_tool_call(&tc).unwrap();
        assert_eq!(event.0, "remove");
        assert_eq!(event.1, "memory");
        assert_eq!(event.2, "obsolete fact");
    }

    #[test]
    fn test_hydrate_session_search_args_injects_current_session_id() {
        use futures::stream::BoxStream;
        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }
            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let config = AgentConfig {
            session_id: Some("sess-auto-1".into()),
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let mut tc = ToolCall {
            id: "s1".into(),
            function: hermes_core::FunctionCall {
                name: "session_search".into(),
                arguments: r#"{"query":"previous issue","limit":3}"#.into(),
            },
        };
        agent.hydrate_session_search_args(&mut tc);
        let args: Value = serde_json::from_str(&tc.function.arguments).unwrap();
        assert_eq!(
            args.get("current_session_id").and_then(|v| v.as_str()),
            Some("sess-auto-1")
        );
    }

    #[test]
    fn test_hydrate_session_search_args_keeps_existing_current_session_id() {
        use futures::stream::BoxStream;
        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }
            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let config = AgentConfig {
            session_id: Some("sess-outer".into()),
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let mut tc = ToolCall {
            id: "s2".into(),
            function: hermes_core::FunctionCall {
                name: "session_search".into(),
                arguments: r#"{"query":"abc","current_session_id":"sess-explicit"}"#.into(),
            },
        };
        agent.hydrate_session_search_args(&mut tc);
        let args: Value = serde_json::from_str(&tc.function.arguments).unwrap();
        assert_eq!(
            args.get("current_session_id").and_then(|v| v.as_str()),
            Some("sess-explicit")
        );
    }

    #[test]
    fn test_budget_warning() {
        let config = AgentConfig {
            max_turns: 10,
            ..AgentConfig::default()
        };
        let registry = Arc::new(ToolRegistry::new());
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }
            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let agent = AgentLoop::new(config, registry, Arc::new(DummyProvider));

        let max = agent.config.max_turns;
        assert!(budget_pressure_text(6, max, 0.7, 0.9, true).is_none());
        assert!(budget_pressure_text(7, max, 0.7, 0.9, true).is_some());
        let w = budget_pressure_text(9, max, 0.7, 0.9, true).unwrap();
        assert!(w.contains("BUDGET WARNING"), "{w}");
        let w10 = budget_pressure_text(10, max, 0.7, 0.9, true).unwrap();
        assert!(w10.contains("BUDGET WARNING"), "{w10}");
        let _ = agent;
    }

    #[test]
    fn test_tool_registry_new() {
        let registry = ToolRegistry::new();
        assert!(registry.names().is_empty());
    }

    #[test]
    fn test_merge_usage() {
        let a = UsageStats {
            prompt_tokens: 100,
            completion_tokens: 50,
            total_tokens: 150,
            estimated_cost: Some(0.01),
            ..Default::default()
        };
        let b = UsageStats {
            prompt_tokens: 200,
            completion_tokens: 100,
            total_tokens: 300,
            estimated_cost: Some(0.02),
            ..Default::default()
        };
        let merged = merge_usage(Some(a), &b);
        assert_eq!(merged.prompt_tokens, 300);
        assert_eq!(merged.completion_tokens, 150);
        assert_eq!(merged.total_tokens, 450);
        assert_eq!(merged.estimated_cost, Some(0.03));
    }

    #[test]
    fn test_merge_usage_none() {
        let b = UsageStats {
            prompt_tokens: 200,
            completion_tokens: 100,
            total_tokens: 300,
            estimated_cost: None,
            ..Default::default()
        };
        let merged = merge_usage(None, &b);
        assert_eq!(merged.prompt_tokens, 200);
    }

    #[test]
    fn test_estimate_usage_cost_prefers_reported_estimate() {
        let cfg = AgentConfig::default();
        let u = UsageStats {
            prompt_tokens: 1000,
            completion_tokens: 1000,
            total_tokens: 2000,
            estimated_cost: Some(0.42),
            ..Default::default()
        };
        let cost = estimate_usage_cost_usd(&u, "openai:gpt-4o", &cfg).unwrap();
        assert!((cost - 0.42).abs() < 1e-9);
    }

    #[test]
    fn test_estimate_usage_cost_uses_model_fallback_table() {
        let cfg = AgentConfig::default();
        let u = UsageStats {
            prompt_tokens: 1_000_000,
            completion_tokens: 1_000_000,
            total_tokens: 2_000_000,
            estimated_cost: None,
            ..Default::default()
        };
        let cost = estimate_usage_cost_usd(&u, "openai:gpt-4o-mini", &cfg).unwrap();
        assert!((cost - 0.75).abs() < 1e-9);
    }

    #[test]
    fn cache_reads_and_writes_are_priced_at_the_cache_price_when_the_table_has_one() {
        let cfg = AgentConfig {
            provider: Some("anthropic".into()),
            ..AgentConfig::default()
        };
        let u = UsageStats {
            prompt_tokens: 52_100,
            completion_tokens: 100,
            total_tokens: 52_200,
            cache_read_tokens: 50_000,
            cache_write_tokens: 2_000,
            ..Default::default()
        };
        let cost = estimate_usage_cost_usd(&u, "claude-3-5-sonnet-20241022", &cfg).unwrap();
        // 100 plain input at 3.0, 50000 read at 0.30, 2000 written at 3.75, 100 output at 15.0
        let expected = (100.0 * 3.0 + 50_000.0 * 0.30 + 2_000.0 * 3.75 + 100.0 * 15.0) / 1e6;
        assert!((cost - expected).abs() < 1e-9, "{cost} vs {expected}");
        // All of the prompt at the input price would be ~6.5 times as much.
        assert!(cost < 52_100.0 * 3.0 / 1e6 / 5.0);
    }

    #[test]
    fn cached_tokens_without_a_cache_price_are_priced_as_today() {
        let u = UsageStats {
            prompt_tokens: 1_000_000,
            completion_tokens: 0,
            total_tokens: 1_000_000,
            cache_read_tokens: 800_000,
            ..Default::default()
        };
        // Not in the price table of `usage_pricing`: the model table prices it.
        let cfg = AgentConfig {
            provider: Some("anthropic".into()),
            ..AgentConfig::default()
        };
        let cost = estimate_usage_cost_usd(&u, "sonnet", &cfg).unwrap();
        assert!((cost - 2.5).abs() < 1e-9, "{cost}");
        // Prices set in the config have no cache column either.
        let cfg = AgentConfig {
            provider: Some("anthropic".into()),
            prompt_cost_per_million_usd: Some(1.0),
            completion_cost_per_million_usd: Some(2.0),
            ..AgentConfig::default()
        };
        let cost = estimate_usage_cost_usd(&u, "claude-3-5-sonnet-20241022", &cfg).unwrap();
        assert!((cost - 1.0).abs() < 1e-9, "{cost}");
    }

    /// Smoke test: config-centre OAuth metadata wins over env fallback, and
    /// env is used when config is empty. Mirrors the Python behaviour of
    /// `resolve_runtime_provider_credentials` where provider config takes
    /// precedence over environment lookup.
    #[test]
    fn test_oauth_refresh_config_prefers_provider_config_over_env() {
        use futures::stream::BoxStream;

        struct DummyProvider;
        #[async_trait::async_trait]
        impl LlmProvider for DummyProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Ok(hermes_core::LlmResponse {
                    message: Message::assistant("dummy"),
                    usage: None,
                    model: "dummy".into(),
                    finish_reason: Some("stop".into()),
                })
            }
            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let mut runtime_providers = HashMap::new();
        runtime_providers.insert(
            "qwen-oauth".to_string(),
            RuntimeProviderConfig {
                api_key: None,
                base_url: None,
                command: None,
                args: Vec::new(),
                oauth_token_url: Some("https://cfg.example.com/token".to_string()),
                oauth_client_id: Some("cfg-client".to_string()),
                ..Default::default()
            },
        );
        // An unknown provider reachable only via config (env fallback is gated
        // on known providers, so this exercises the cfg_token_url.zip path).
        runtime_providers.insert(
            "custom-oauth".to_string(),
            RuntimeProviderConfig {
                api_key: None,
                base_url: None,
                command: None,
                args: Vec::new(),
                oauth_token_url: Some("https://cfg.example.com/custom-token".to_string()),
                oauth_client_id: Some("custom-client".to_string()),
                ..Default::default()
            },
        );

        let config = AgentConfig {
            runtime_providers,
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );

        // Set conflicting env values — config must win.
        std::env::set_var("HERMES_QWEN_OAUTH_TOKEN_URL", "https://env.example.com/tok");
        std::env::set_var("HERMES_QWEN_OAUTH_CLIENT_ID", "env-client");

        let (token_url, client_id) = agent.oauth_refresh_config("qwen-oauth").unwrap();
        assert_eq!(token_url, "https://cfg.example.com/token");
        assert_eq!(client_id, "cfg-client");

        // Unknown-provider path still resolves when config centre supplies both.
        let (token_url, client_id) = agent.oauth_refresh_config("custom-oauth").unwrap();
        assert_eq!(token_url, "https://cfg.example.com/custom-token");
        assert_eq!(client_id, "custom-client");

        std::env::remove_var("HERMES_QWEN_OAUTH_TOKEN_URL");
        std::env::remove_var("HERMES_QWEN_OAUTH_CLIENT_ID");
    }
}

/// Tests of the prompt-cache layout: marker placement, one system prompt per
/// session and a stable tool order.
#[cfg(test)]
mod prompt_cache_tests {
    use super::*;
    use futures::stream::BoxStream;
    use hermes_core::FunctionCall;

    /// Records the messages and tool schemas of every request.
    struct CapturingProvider {
        requests: Mutex<Vec<(Vec<Message>, Vec<ToolSchema>)>>,
    }

    impl CapturingProvider {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                requests: Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<(Vec<Message>, Vec<ToolSchema>)> {
            self.requests.lock().expect("requests lock").clone()
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for CapturingProvider {
        async fn chat_completion(
            &self,
            messages: &[Message],
            tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            self.requests
                .lock()
                .expect("requests lock")
                .push((messages.to_vec(), tools.to_vec()));
            Ok(hermes_core::LlmResponse {
                message: Message::assistant("done"),
                usage: None,
                model: "capturing".into(),
                finish_reason: Some("stop".into()),
            })
        }

        fn chat_completion_stream(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            futures::stream::empty().boxed()
        }
    }

    fn anthropic_agent(provider_name: &str) -> AgentLoop {
        let config = AgentConfig {
            provider: Some(provider_name.to_string()),
            ..AgentConfig::default()
        };
        AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            CapturingProvider::new(),
        )
    }

    fn call_message(id: &str) -> Message {
        Message::assistant_with_tool_calls(
            None,
            vec![ToolCall {
                id: id.to_string(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: "{}".into(),
                },
            }],
        )
    }

    fn marked_indexes(messages: &[Message]) -> Vec<usize> {
        messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.cache_control.is_some())
            .map(|(i, _)| i)
            .collect()
    }

    fn tool_loop_history() -> Vec<Message> {
        vec![
            Message::system("sys"),
            Message::user("start"),
            call_message("c1"),
            Message::tool_result("c1", "r1"),
            call_message("c2"),
            Message::tool_result("c2", "r2"),
            call_message("c3"),
            Message::tool_result("c3", "r3"),
        ]
    }

    #[test]
    fn cache_markers_cover_system_and_last_three_messages_of_any_role() {
        let agent = anthropic_agent("anthropic");
        let mut messages = tool_loop_history();
        let len = messages.len();
        agent.apply_prompt_cache_markers(&mut messages);
        // The tool result at the tail is marked too: a tool loop ends on it.
        assert_eq!(
            marked_indexes(&messages),
            vec![0, len - 3, len - 2, len - 1]
        );
        assert_eq!(messages[len - 1].role, MessageRole::Tool);

        // A second pass after the history grew moves the window, never exceeds it.
        messages.push(Message::assistant("answer"));
        agent.apply_prompt_cache_markers(&mut messages);
        let len = messages.len();
        assert_eq!(
            marked_indexes(&messages),
            vec![0, len - 3, len - 2, len - 1]
        );
    }

    #[test]
    fn cache_markers_are_set_for_claude_behind_openrouter() {
        let config = AgentConfig {
            provider: Some("openrouter".to_string()),
            model: "openrouter:anthropic/claude-opus-5-5".to_string(),
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            CapturingProvider::new(),
        );
        let mut messages = tool_loop_history();
        agent.apply_prompt_cache_markers(&mut messages);
        assert!(!marked_indexes(&messages).is_empty());
    }

    #[test]
    fn cache_markers_leave_other_providers_untouched() {
        let agent = anthropic_agent("openai");
        let mut messages = tool_loop_history();
        agent.apply_prompt_cache_markers(&mut messages);
        assert!(marked_indexes(&messages).is_empty());
    }

    fn agent_at(home: &std::path::Path, provider: &Arc<CapturingProvider>) -> AgentLoop {
        let config = AgentConfig {
            hermes_home: Some(home.to_string_lossy().into_owned()),
            ..AgentConfig::default()
        };
        AgentLoop::new(config, Arc::new(ToolRegistry::new()), provider.clone())
    }

    fn run_turn(agent: &AgentLoop, history: Vec<Message>, tools: Option<Vec<ToolSchema>>) {
        tokio::runtime::Runtime::new()
            .expect("runtime")
            .block_on(agent.run(history, tools))
            .expect("agent run should succeed");
    }

    fn system_text(request: &(Vec<Message>, Vec<ToolSchema>)) -> String {
        request
            .0
            .iter()
            .find(|m| m.role == MessageRole::System)
            .and_then(|m| m.content.clone())
            .expect("request carries a system message")
    }

    fn write_memory(home: &std::path::Path, text: &str) {
        let dir = home.join("memories");
        std::fs::create_dir_all(&dir).expect("memories dir");
        std::fs::write(dir.join("MEMORY.md"), text).expect("memory file");
    }

    fn tool_named(name: &str) -> ToolSchema {
        ToolSchema::new(name, "A tool", hermes_core::JsonSchema::new("object"))
    }

    #[test]
    fn system_prompt_stays_identical_on_the_second_turn_of_a_session() {
        let home = tempfile::tempdir().expect("tempdir");
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(home.path());
        write_memory(home.path(), "note written before the session");
        let provider = CapturingProvider::new();
        let agent = agent_at(home.path(), &provider);

        run_turn(&agent, vec![Message::user("first")], None);
        // Anything the prompt is built from may change between turns: the memory
        // snapshot here, the clock in real life. The cached prefix must not move.
        write_memory(home.path(), "note written between turns");
        run_turn(
            &agent,
            vec![
                Message::user("first"),
                Message::assistant("done"),
                Message::user("second"),
            ],
            None,
        );

        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            system_text(&requests[0]) == system_text(&requests[1]),
            "the second turn sent a different system prompt"
        );
        assert!(system_text(&requests[1]).contains("note written before the session"));
    }

    #[test]
    fn system_prompt_is_rebuilt_on_tool_set_model_change_and_reset() {
        let home = tempfile::tempdir().expect("tempdir");
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(home.path());
        write_memory(home.path(), "note one");
        let provider = CapturingProvider::new();
        let mut agent = agent_at(home.path(), &provider);
        let history = || vec![Message::user("go")];

        run_turn(&agent, history(), None);
        write_memory(home.path(), "note two");
        run_turn(&agent, history(), Some(vec![tool_named("memory")]));
        write_memory(home.path(), "note three");
        run_turn(&agent, history(), Some(vec![tool_named("memory")]));
        write_memory(home.path(), "note four");
        agent.config.model = "claude-sonnet-4-5".to_string();
        run_turn(&agent, history(), Some(vec![tool_named("memory")]));
        write_memory(home.path(), "note five");
        agent.reset_system_prompt_cache();
        run_turn(&agent, history(), Some(vec![tool_named("memory")]));

        let texts: Vec<String> = provider.requests().iter().map(system_text).collect();
        assert!(texts[0].contains("note one"));
        assert!(texts[1].contains("note two"), "a new tool set rebuilds");
        assert!(texts[1] == texts[2], "same tools, same model: cached");
        assert!(texts[3].contains("note four"), "a new model rebuilds");
        assert!(texts[4].contains("note five"), "reset rebuilds");
    }

    #[test]
    fn tool_registry_schemas_come_sorted_by_name() {
        let mut registry = ToolRegistry::new();
        for name in [
            "web",
            "read_file",
            "patch",
            "terminal",
            "memory",
            "browser",
            "cron",
            "todo",
        ] {
            registry.register(
                name,
                tool_named(name),
                Arc::new(|_args| Ok("{}".to_string())),
            );
        }
        let names: Vec<String> = registry.schemas().into_iter().map(|s| s.name).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    #[test]
    fn explicit_tool_list_reaches_the_provider_sorted_by_name() {
        let home = tempfile::tempdir().expect("tempdir");
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(home.path());
        let provider = CapturingProvider::new();
        let agent = agent_at(home.path(), &provider);
        let tools = vec![tool_named("zeta"), tool_named("alpha"), tool_named("mid")];

        run_turn(&agent, vec![Message::user("go")], Some(tools));

        let sent: Vec<String> = provider.requests()[0]
            .1
            .iter()
            .map(|t| t.name.clone())
            .collect();
        assert_eq!(sent, vec!["alpha", "mid", "zeta"]);
    }
}

/// Tests of the request-side tool pair repair and of the token-based
/// context compression wired into the loop.
#[cfg(test)]
mod compression_loop_tests {
    use super::*;
    use futures::stream::BoxStream;
    use hermes_core::FunctionCall;

    /// Records every request it receives. Answers from a script first (one
    /// entry per call, in order), then with canned text.
    struct RecordingProvider {
        requests: Mutex<Vec<Vec<Message>>>,
        reply: String,
        script: Mutex<std::collections::VecDeque<Result<hermes_core::LlmResponse, AgentError>>>,
        /// Answers of `context_window`, one per call; the last one repeats.
        /// Empty: no answer, like a hosted provider.
        windows: Mutex<std::collections::VecDeque<Option<u64>>>,
    }

    impl RecordingProvider {
        fn new(reply: &str) -> Arc<Self> {
            Self::scripted(reply, Vec::new())
        }

        fn set_windows(&self, windows: Vec<Option<u64>>) {
            *self.windows.lock().expect("windows lock") = windows.into();
        }

        fn scripted(
            reply: &str,
            script: Vec<Result<hermes_core::LlmResponse, AgentError>>,
        ) -> Arc<Self> {
            Arc::new(Self {
                requests: Mutex::new(Vec::new()),
                reply: reply.to_string(),
                script: Mutex::new(script.into()),
                windows: Mutex::new(std::collections::VecDeque::new()),
            })
        }

        fn requests(&self) -> Vec<Vec<Message>> {
            self.requests.lock().expect("requests lock").clone()
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for RecordingProvider {
        async fn context_window(&self, _model: &str) -> Option<u64> {
            let mut windows = self.windows.lock().expect("windows lock");
            if windows.len() > 1 {
                windows.pop_front().flatten()
            } else {
                windows.front().copied().flatten()
            }
        }

        async fn chat_completion(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            self.requests
                .lock()
                .expect("requests lock")
                .push(messages.to_vec());
            if let Some(next) = self.script.lock().expect("script lock").pop_front() {
                return next;
            }
            Ok(hermes_core::LlmResponse {
                message: Message::assistant(self.reply.clone()),
                usage: None,
                model: "recording".into(),
                finish_reason: Some("stop".into()),
            })
        }

        fn chat_completion_stream(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            futures::stream::empty().boxed()
        }
    }

    fn agent_with(provider: Arc<RecordingProvider>, config: AgentConfig) -> AgentLoop {
        AgentLoop::new(config, Arc::new(ToolRegistry::new()), provider)
    }

    fn assistant_calling(id: &str) -> Message {
        Message::assistant_with_tool_calls(
            None,
            vec![ToolCall {
                id: id.to_string(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: "{}".into(),
                },
            }],
        )
    }

    /// Every tool result directly follows the assistant that issued its call,
    /// and every call has a result: what Anthropic checks (HTTP 400 otherwise).
    fn assert_tool_pairs_valid(messages: &[Message]) {
        for (i, m) in messages.iter().enumerate() {
            if m.role == MessageRole::Tool {
                let id = m.tool_call_id.as_deref().unwrap_or("");
                let owner = messages[..i]
                    .iter()
                    .rev()
                    .find(|p| p.role != MessageRole::Tool)
                    .unwrap_or_else(|| panic!("tool result {id} has no preceding message"));
                let announced = owner
                    .tool_calls
                    .iter()
                    .flatten()
                    .any(|tc| tc.id == id && owner.role == MessageRole::Assistant);
                assert!(announced, "tool result {id} has no tool_use before it");
            }
            if m.role == MessageRole::Assistant {
                for tc in m.tool_calls.iter().flatten() {
                    let has_result = messages[i + 1..]
                        .iter()
                        .take_while(|n| n.role == MessageRole::Tool)
                        .any(|n| n.tool_call_id.as_deref() == Some(tc.id.as_str()));
                    assert!(has_result, "tool call {} has no result", tc.id);
                }
            }
        }
    }

    #[test]
    fn messages_for_api_call_drops_tool_result_without_call() {
        // Shape of a history after a bad compression: summary first, then a
        // result whose call was cut away.
        let agent = agent_with(RecordingProvider::new("x"), AgentConfig::default());
        let mut ctx = ContextManager::default_budget();
        ctx.add_message(Message::system("sys"));
        ctx.add_message(Message::user("[CONTEXT COMPACTION] earlier work"));
        ctx.add_message(Message::tool_result("call_gone", "orphan body"));
        ctx.add_message(Message::assistant("ok"));
        ctx.add_message(Message::user("go on"));

        let api = agent.messages_for_api_call(&ctx);

        assert!(
            !api.iter().any(|m| m.role == MessageRole::Tool),
            "a tool_result without tool_use must not reach the provider"
        );
        assert_tool_pairs_valid(&api);
    }

    #[test]
    fn messages_for_api_call_adds_stub_for_call_without_result() {
        let agent = agent_with(RecordingProvider::new("x"), AgentConfig::default());
        let mut ctx = ContextManager::default_budget();
        ctx.add_message(Message::system("sys"));
        ctx.add_message(Message::user("read it"));
        ctx.add_message(assistant_calling("call_1"));
        ctx.add_message(Message::user("still there?"));

        let api = agent.messages_for_api_call(&ctx);

        assert_tool_pairs_valid(&api);
        assert_eq!(ctx.get_messages().len(), 4, "stored history is not changed");
    }

    #[tokio::test]
    async fn max_iterations_request_has_no_orphan_tool_result() {
        // `handle_max_iterations` calls the provider directly, not through
        // `messages_for_api_call`.
        let provider = RecordingProvider::new("summary");
        let agent = agent_with(provider.clone(), AgentConfig::default());
        let mut ctx = ContextManager::default_budget();
        ctx.add_message(Message::system("sys"));
        ctx.add_message(Message::user("[CONTEXT COMPACTION] earlier work"));
        ctx.add_message(Message::tool_result("call_gone", "orphan body"));
        ctx.add_message(Message::assistant("ok"));

        agent
            .handle_max_iterations(&mut ctx)
            .await
            .expect("final summary request");

        let requests = provider.requests();
        assert_eq!(requests.len(), 1);
        assert_tool_pairs_valid(&requests[0]);
        assert!(!requests[0].iter().any(|m| m.role == MessageRole::Tool));
    }

    // ---- loop compression by request tokens -------------------------------

    fn usage_of(prompt_tokens: u64) -> Option<UsageStats> {
        Some(UsageStats {
            prompt_tokens,
            completion_tokens: 10,
            total_tokens: prompt_tokens + 10,
            estimated_cost: None,
            ..Default::default()
        })
    }

    /// An assistant turn that calls `read_file`, reporting `prompt_tokens`.
    fn tool_call_reply(
        id: &str,
        prompt_tokens: u64,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        Ok(hermes_core::LlmResponse {
            message: assistant_calling(id),
            usage: usage_of(prompt_tokens),
            model: "scripted".into(),
            finish_reason: Some("tool_calls".into()),
        })
    }

    fn text_reply(text: &str) -> Result<hermes_core::LlmResponse, AgentError> {
        Ok(hermes_core::LlmResponse {
            message: Message::assistant(text),
            usage: None,
            model: "scripted".into(),
            finish_reason: Some("stop".into()),
        })
    }

    /// `count` alternating user/assistant messages of `chars` characters; an
    /// odd count ends on the user's new prompt.
    fn long_history(count: usize, chars: usize) -> Vec<Message> {
        (0..count)
            .map(|i| {
                let text = format!("turn {i} {}", "x".repeat(chars));
                if i % 2 == 0 {
                    Message::user(&text)
                } else {
                    Message::assistant(&text)
                }
            })
            .collect()
    }

    struct Harness {
        agent: AgentLoop,
        provider: Arc<RecordingProvider>,
        statuses: Arc<Mutex<Vec<(String, String)>>>,
        _home: tempfile::TempDir,
    }

    impl Harness {
        fn new(
            script: Vec<Result<hermes_core::LlmResponse, AgentError>>,
            tune: impl FnOnce(&mut AgentConfig),
        ) -> Self {
            use hermes_core::JsonSchema;
            let home = tempfile::tempdir().expect("tempdir");
            let mut config = AgentConfig {
                // Unknown to the model table: 128K window, 64K token threshold.
                model: "test-model".to_string(),
                hermes_home: Some(home.path().to_string_lossy().into_owned()),
                skip_memory: true,
                ..AgentConfig::default()
            };
            tune(&mut config);
            let mut registry = ToolRegistry::new();
            registry.register(
                "read_file",
                ToolSchema::new("read_file", "Read a file", JsonSchema::new("object")),
                Arc::new(|_args| Ok("file body".to_string())),
            );
            let provider = RecordingProvider::scripted("fallback reply", script);
            let statuses = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
            let sink = statuses.clone();
            let callbacks = AgentCallbacks {
                status_callback: Some(Arc::new(move |kind, message| {
                    sink.lock()
                        .expect("status lock")
                        .push((kind.to_string(), message.to_string()));
                })),
                ..AgentCallbacks::default()
            };
            let agent = AgentLoop::new(config, Arc::new(registry), provider.clone())
                .with_callbacks(callbacks);
            Self {
                agent,
                provider,
                statuses,
                _home: home,
            }
        }

        fn status_texts(&self) -> Vec<String> {
            self.statuses
                .lock()
                .expect("status lock")
                .iter()
                .filter(|(kind, _)| kind == "lifecycle")
                .map(|(_, message)| message.clone())
                .collect()
        }

        async fn threshold_tokens(&self) -> usize {
            self.agent.build_token_compressor().await.threshold_tokens() as usize
        }
    }

    /// A history whose estimate is about 1.3 times the compression threshold.
    fn history_over_threshold(threshold_tokens: usize) -> Vec<Message> {
        long_history((threshold_tokens * 13 / 10 / 1000).max(30) | 1, 4000)
    }

    fn is_summary(m: &Message) -> bool {
        m.role == MessageRole::User
            && m.content
                .as_deref()
                .is_some_and(|c| c.starts_with(crate::compression::SUMMARY_PREFIX))
    }

    fn system_count(messages: &[Message]) -> usize {
        messages
            .iter()
            .filter(|m| m.role == MessageRole::System)
            .count()
    }

    #[tokio::test]
    async fn loop_compresses_by_last_request_tokens_with_user_summary() {
        // 25 short-of-threshold messages by estimate; the provider reports a
        // request far over the threshold, so the pass runs after the tool turn.
        let h = Harness::new(
            vec![
                tool_call_reply("call_1", 900_000),
                text_reply("SUMMARY BODY"),
                text_reply("all done"),
            ],
            |_| {},
        );

        let result = h
            .agent
            .run(long_history(25, 4000), None)
            .await
            .expect("run");

        let requests = h.provider.requests();
        assert_eq!(
            requests.len(),
            3,
            "main request, summary call, main request"
        );
        let (before, after) = (&requests[0], &requests[2]);
        assert!(after.len() < before.len(), "history got shorter");
        assert!(after.iter().filter(|m| is_summary(m)).count() == 1);
        assert!(after.iter().any(|m| m
            .content
            .as_deref()
            .is_some_and(|c| c.contains("SUMMARY BODY"))));
        // The summary is a user message; the system text is as it was.
        assert_eq!(system_count(after), system_count(before));
        assert_eq!(before[0].content, after[0].content);
        assert!(!after
            .iter()
            .filter(|m| m.role == MessageRole::System)
            .any(|m| m
                .content
                .as_deref()
                .is_some_and(|c| c.contains("COMPACTION"))));
        assert_tool_pairs_valid(after);
        let notes = h.status_texts();
        assert!(
            notes.iter().any(|n| n.starts_with("сжато: было ")),
            "feed note missing: {notes:?}"
        );
        assert!(result.messages.iter().any(is_summary));
    }

    #[tokio::test]
    async fn loop_ignores_chars_when_request_tokens_are_low() {
        // 600K chars would have triggered the old 80%-of-chars check.
        let h = Harness::new(
            vec![tool_call_reply("call_1", 1_000), text_reply("all done")],
            |c| c.preflight_context_compress = false,
        );

        h.agent
            .run(long_history(151, 4000), None)
            .await
            .expect("run");

        let requests = h.provider.requests();
        assert_eq!(requests.len(), 2, "no summary call");
        assert_eq!(requests[1].len(), requests[0].len() + 2);
        assert!(!requests[1].iter().any(is_summary));
        let notes = h.status_texts();
        assert!(!notes.iter().any(|n| n.starts_with("сжато")));
        assert!(
            !notes.iter().any(|n| n.starts_with("Context pressure")),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn pressure_warning_counts_request_tokens() {
        let threshold = Harness::new(Vec::new(), |_| {}).threshold_tokens().await;
        let h = Harness::new(
            vec![
                tool_call_reply("call_1", threshold as u64 * 9 / 10),
                text_reply("all done"),
            ],
            |_| {},
        );

        h.agent
            .run(vec![Message::user("read the file")], None)
            .await
            .expect("run");

        let notes = h.status_texts();
        assert!(
            notes.iter().any(|n| n.starts_with("Context pressure 90%")
                && n.ends_with(&format!("/ {threshold} tokens)"))),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn compression_disabled_leaves_history_unchanged() {
        // Over the threshold both by estimate (preflight) and by usage.
        let probe = Harness::new(Vec::new(), |_| {});
        let history = history_over_threshold(probe.threshold_tokens().await);
        let h = Harness::new(
            vec![tool_call_reply("call_1", 900_000), text_reply("all done")],
            |c| c.compression_enabled = false,
        );

        let result = h.agent.run(history.clone(), None).await.expect("run");

        let requests = h.provider.requests();
        assert_eq!(requests.len(), 2, "no summary call");
        assert_eq!(
            requests[0].len(),
            history.len() + 1,
            "system + full history"
        );
        assert_eq!(requests[1].len(), requests[0].len() + 2);
        assert!(!requests.iter().flatten().any(is_summary));
        assert!(!result.messages.iter().any(is_summary));
        // No compaction will run, so there is no threshold to warn about either.
        let notes = h.status_texts();
        assert!(
            !notes
                .iter()
                .any(|n| n.starts_with("сжат") || n.starts_with("Context pressure")),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn last_request_usage_is_the_last_request_while_the_turn_result_is_the_sum() {
        let last = Ok(hermes_core::LlmResponse {
            message: Message::assistant("done"),
            usage: Some(UsageStats {
                prompt_tokens: 45_000,
                completion_tokens: 10,
                total_tokens: 45_010,
                cache_read_tokens: 44_000,
                ..Default::default()
            }),
            model: "scripted".into(),
            finish_reason: Some("stop".into()),
        });
        let h = Harness::new(vec![tool_call_reply("call_1", 40_000), last], |_| {});
        assert_eq!(h.agent.last_request_usage(), None);

        let result = h
            .agent
            .run(vec![Message::user("hi")], None)
            .await
            .expect("run");

        assert_eq!(result.usage.as_ref().unwrap().prompt_tokens, 85_000);
        let last = h.agent.last_request_usage().expect("last request usage");
        assert_eq!(last.prompt_tokens, 45_000);
        assert_eq!(last.cache_read_tokens, 44_000);
        // The session sum holds both requests; the last request stays apart.
        let session = h.agent.session_usage().expect("session usage");
        assert_eq!(session.prompt_tokens, 85_000);
        assert_eq!(session.cache_read_tokens, 44_000);
        // A new conversation on the same loop starts without them.
        h.agent.reset_system_prompt_cache();
        assert_eq!(h.agent.last_request_usage(), None);
        assert_eq!(h.agent.session_usage(), None);
    }

    #[tokio::test]
    async fn request_timing_counts_each_request_and_resets_with_the_usage() {
        let last = Ok(hermes_core::LlmResponse {
            message: Message::assistant("done"),
            usage: usage_of(1_000),
            model: "scripted".into(),
            finish_reason: Some("stop".into()),
        });
        let h = Harness::new(vec![tool_call_reply("call_1", 500), last], |_| {});
        assert_eq!(h.agent.request_timing(), None);

        h.agent
            .run(vec![Message::user("hi")], None)
            .await
            .expect("run");

        let timing = h.agent.request_timing().expect("request timing");
        assert_eq!(timing.count, 2);
        assert!(timing.total >= timing.last);
        assert!(timing.mean() <= timing.total);
        // Same ledger, same reset as the usage numbers.
        h.agent.reset_system_prompt_cache();
        assert_eq!(h.agent.request_timing(), None);
    }

    #[tokio::test]
    async fn streamed_requests_are_timed_too() {
        struct UsageStream;

        #[async_trait::async_trait]
        impl LlmProvider for UsageStream {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<hermes_core::LlmResponse, AgentError> {
                Err(AgentError::LlmApi("non-stream path must not run".into()))
            }

            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::iter(vec![
                    Ok(StreamChunk {
                        delta: Some(hermes_core::StreamDelta {
                            content: Some("ok".to_string()),
                            tool_calls: None,
                            extra: None,
                        }),
                        finish_reason: None,
                        usage: None,
                    }),
                    Ok(StreamChunk {
                        delta: None,
                        finish_reason: Some("stop".to_string()),
                        usage: usage_of(2_000),
                    }),
                ])
                .boxed()
            }
        }

        let agent = AgentLoop::new(
            AgentConfig {
                max_turns: 1,
                ..AgentConfig::default()
            },
            Arc::new(ToolRegistry::new()),
            Arc::new(UsageStream),
        );
        // A call without a chunk callback is delegated to the non-stream `run`
        // (`run_stream` at its top), so the test passes one.
        agent
            .run_stream(
                vec![Message::user("hello")],
                None,
                Some(Box::new(|_chunk| {})),
            )
            .await
            .expect("run_stream");

        let timing = agent.request_timing().expect("request timing");
        assert_eq!(timing.count, 1);
        assert_eq!(timing.mean(), timing.last);
    }

    #[tokio::test]
    async fn preflight_compresses_before_first_request() {
        let probe = Harness::new(Vec::new(), |_| {});
        let history = history_over_threshold(probe.threshold_tokens().await);
        let count = history.len();
        let h = Harness::new(
            vec![text_reply("SUMMARY BODY"), text_reply("all done")],
            |_| {},
        );

        h.agent.run(history, None).await.expect("run");

        let requests = h.provider.requests();
        assert_eq!(requests.len(), 2, "summary call, then the real request");
        assert!(requests[1].len() < count, "request is shorter than history");
        assert_eq!(requests[1].iter().filter(|m| is_summary(m)).count(), 1);
        assert_tool_pairs_valid(&requests[1]);
        assert!(h
            .status_texts()
            .iter()
            .any(|n| n.starts_with("сжато: было ")));
    }

    #[tokio::test]
    async fn preflight_flag_off_keeps_history() {
        let probe = Harness::new(Vec::new(), |_| {});
        let history = history_over_threshold(probe.threshold_tokens().await);
        let count = history.len();
        let h = Harness::new(Vec::new(), |c| c.preflight_context_compress = false);

        h.agent.run(history, None).await.expect("run");

        let requests = h.provider.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].len(), count + 1);
        assert!(
            !h.status_texts().iter().any(|n| n.starts_with("сжат")),
            "{:?}",
            h.status_texts()
        );
    }

    #[tokio::test]
    async fn summary_model_failure_keeps_history_and_tells_the_user() {
        let h = Harness::new(
            vec![
                tool_call_reply("call_1", 900_000),
                Err(AgentError::LlmApi("summary model is down".into())),
                text_reply("all done"),
            ],
            |_| {},
        );

        let result = h
            .agent
            .run(long_history(25, 4000), None)
            .await
            .expect("the run itself must survive");

        let requests = h.provider.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[2].len(), requests[0].len() + 2, "nothing dropped");
        assert!(!requests.iter().flatten().any(is_summary));
        assert!(!result.messages.iter().any(is_summary));
        let notes = h.status_texts();
        assert!(
            notes.iter().any(|n| n.starts_with("сжатие не выполнено")),
            "failure note missing: {notes:?}"
        );
        assert!(!notes.iter().any(|n| n.starts_with("сжато")));
    }

    #[tokio::test]
    async fn preflight_compression_keeps_the_persisted_user_prompt() {
        // `persist_user_message` replaces the stored text of the last user
        // message by index; compression moves that message.
        let probe = Harness::new(Vec::new(), |_| {});
        let mut history = history_over_threshold(probe.threshold_tokens().await);
        history.last_mut().expect("history").content = Some("prompt with injected note".into());
        let h = Harness::new(
            vec![text_reply("SUMMARY BODY"), text_reply("all done")],
            |c| c.persist_user_message = Some("clean prompt".to_string()),
        );

        let result = h.agent.run(history, None).await.expect("run");

        let users: Vec<&str> = result
            .messages
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .filter_map(|m| m.content.as_deref())
            .collect();
        assert_eq!(users.iter().filter(|c| **c == "clean prompt").count(), 1);
        assert!(!users.iter().any(|c| c.contains("injected note")));
        // No other user message was overwritten by a stale index.
        assert!(users.iter().any(|c| c.starts_with("turn 0 ")));
    }

    #[tokio::test]
    async fn compress_history_reports_tokens_and_leaves_short_history() {
        let h = Harness::new(vec![text_reply("SUMMARY BODY")], |_| {});

        let short = vec![Message::system("sys"), Message::user("hi")];
        let outcome = h
            .agent
            .compress_history(short.clone())
            .await
            .expect("short");
        assert!(!outcome.compacted);
        assert_eq!(outcome.messages, short);
        assert_eq!(h.provider.requests().len(), 0, "no summary call");

        let mut long = vec![Message::system("sys")];
        long.extend(long_history(41, 4000));
        let outcome = h.agent.compress_history(long.clone()).await.expect("long");
        assert!(outcome.compacted);
        assert!(outcome.tokens_after < outcome.tokens_before);
        assert_eq!(
            outcome.note(),
            format!(
                "сжато: было {}, стало {} токенов",
                outcome.tokens_before, outcome.tokens_after
            )
        );
        assert_eq!(outcome.messages[0], long[0], "system message unchanged");
        assert_eq!(outcome.messages.iter().filter(|m| is_summary(m)).count(), 1);
    }

    #[tokio::test]
    async fn compress_history_returns_error_when_summary_model_fails() {
        let h = Harness::new(
            vec![Err(AgentError::LlmApi("summary model is down".into()))],
            |_| {},
        );
        let mut long = vec![Message::system("sys")];
        long.extend(long_history(41, 4000));

        let err = h.agent.compress_history(long).await.expect_err("must fail");

        assert!(
            crate::compression::compression_failure_note(&err).starts_with("сжатие не выполнено")
        );
    }

    /// A rig whose provider answers the window questions from `windows`.
    fn windowed_agent(windows: Vec<Option<u64>>) -> (AgentLoop, tempfile::TempDir) {
        let home = tempfile::tempdir().expect("tempdir");
        let config = AgentConfig {
            // Unknown to the model table: 128K window, 64K token threshold.
            model: "test-model".to_string(),
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            skip_memory: true,
            ..AgentConfig::default()
        };
        let provider = RecordingProvider::new("SUMMARY BODY");
        provider.set_windows(windows);
        (agent_with(provider, config), home)
    }

    async fn compressor_threshold(agent: &AgentLoop) -> u64 {
        let guard = agent.token_compressor.lock().await;
        guard.as_ref().expect("compressor built").threshold_tokens()
    }

    #[tokio::test]
    async fn compress_history_uses_the_window_of_the_provider() {
        // A local server serves 8K, the table says 128K for this name: about
        // 40K tokens fit the table threshold (96K) but not the real one (6K).
        let (agent, _home) = windowed_agent(vec![Some(8_000)]);
        let mut long = vec![Message::system("sys")];
        long.extend(long_history(41, 4000));

        let outcome = agent.compress_history(long).await.expect("long");

        assert!(outcome.compacted, "the real window is 8K");
        assert_eq!(compressor_threshold(&agent).await, 6_000);
    }

    #[tokio::test]
    async fn compressor_window_is_asked_again_after_the_first_response() {
        // The server was down when the compressor was built (no answer, so
        // the table value) and is up at the first response.
        let (agent, _home) = windowed_agent(vec![None, Some(8_000)]);
        let short = vec![Message::system("sys"), Message::user("hi")];
        agent.compress_history(short).await.expect("short");
        assert_eq!(compressor_threshold(&agent).await, 96_000);

        let usage = usage_of(6_000).expect("usage");
        agent.note_prompt_usage(&usage, 0, Duration::ZERO).await;

        assert_eq!(compressor_threshold(&agent).await, 6_000);
        let guard = agent.token_compressor.lock().await;
        let compressor = guard.as_ref().expect("compressor");
        assert_eq!(compressor.last_prompt_tokens(), 6_000);
        assert!(
            compressor.should_compress(None),
            "6K reaches the 6K threshold"
        );
    }

    /// The compressor that `build_token_compressor` makes for `model`, a
    /// provider that answers `window`, and the cap `cap` of the config.
    async fn built_compressor(
        model: &str,
        window: Option<u64>,
        cap: u64,
    ) -> (crate::compression::ContextCompressor, u64) {
        let home = tempfile::tempdir().expect("tempdir");
        let config = AgentConfig {
            model: model.to_string(),
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            skip_memory: true,
            compression_threshold_tokens: cap,
            ..AgentConfig::default()
        };
        let provider = RecordingProvider::new("SUMMARY BODY");
        provider.set_windows(vec![window]);
        let agent = agent_with(provider, config);
        (
            agent.build_token_compressor().await,
            agent.main_context_window().await,
        )
    }

    #[tokio::test]
    async fn one_million_window_of_the_provider_keeps_the_threshold_at_the_default_cap() {
        let cap = AgentConfig::default().compression_threshold_tokens;
        assert_eq!(cap, 100_000);

        let (compressor, _) = built_compressor("test-model", Some(1_000_000), cap).await;

        assert_eq!(compressor.threshold_tokens(), 100_000);
    }

    #[tokio::test]
    async fn opus_five_from_the_table_has_a_one_million_window_and_a_capped_threshold() {
        let cap = AgentConfig::default().compression_threshold_tokens;

        let (compressor, window) = built_compressor("anthropic:claude-opus-5-5", None, cap).await;

        assert_eq!(window, 1_000_000);
        assert_eq!(compressor.threshold_tokens(), 100_000);
    }

    #[tokio::test]
    async fn config_cap_reaches_the_compressor_and_zero_means_half_the_window() {
        let (capped, _) = built_compressor("test-model", Some(1_000_000), 60_000).await;
        assert_eq!(capped.threshold_tokens(), 60_000);

        let (uncapped, _) = built_compressor("test-model", Some(1_000_000), 0).await;
        assert_eq!(uncapped.threshold_tokens(), 500_000);
    }
}
