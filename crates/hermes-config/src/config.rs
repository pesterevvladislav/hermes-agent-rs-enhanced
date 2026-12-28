//! Gateway configuration: the top-level config struct and its sub-types.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};

use hermes_core::BudgetConfig;

use crate::platform::PlatformConfig;
use crate::session::SessionConfig;
use crate::streaming::StreamingConfig;

// ---------------------------------------------------------------------------
// GatewayConfig
// ---------------------------------------------------------------------------

/// Top-level configuration for the hermes gateway.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayConfig {
    /// Default LLM model identifier (e.g. "gpt-4o", "claude-3-opus").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    /// Personality / persona name to load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personality: Option<String>,

    /// IANA time zone of the cron times; without it the zone of the system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,

    /// Maximum agent conversation turns before forced stop. `u32::MAX`, the default, is no
    /// limit; it is not written to a saved config.
    #[serde(default = "default_max_turns", skip_serializing_if = "is_unlimited")]
    pub max_turns: u32,

    /// Model that gets one request after all retries of the main model failed:
    /// `provider:model`, or a bare model id of the main provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_model: Option<String>,

    /// Context compression; an absent key keeps the built-in value.
    #[serde(default)]
    pub compression: CompressionSettings,

    /// The built-in memory stores (`MEMORY.md`, `USER.md`).
    #[serde(default)]
    pub memory: MemorySettings,

    /// Sub-agents of `delegate_task`: their model and limits.
    #[serde(default)]
    pub delegation: DelegationSettings,

    /// Models of side jobs.
    #[serde(default)]
    pub auxiliary: AuxiliarySettings,

    /// Global reasoning effort (`agent.reasoning_effort` in Python configs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,

    /// Per-model effort overrides (`agent.reasoning_overrides`); they win over the global value.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub reasoning_overrides: HashMap<String, String>,

    #[serde(default)]
    pub goals: GoalSettings,

    /// Honor scoring of verified results.
    #[serde(default)]
    pub honor: HonorSettings,

    /// What happens when the 5-hour subscription window runs low.
    #[serde(default)]
    pub limits: LimitSettings,

    /// Size limit of the log files.
    #[serde(default)]
    pub logging: LoggingSettings,

    /// Custom system prompt override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,

    /// List of enabled tool names. Defaults to all core tools.
    #[serde(default = "default_tools")]
    pub tools: Vec<String>,

    /// Budget limits for tool output.
    #[serde(default)]
    pub budget: BudgetConfig,

    /// Per-platform configuration (keyed by platform name, e.g. "discord").
    #[serde(default)]
    pub platforms: HashMap<String, PlatformConfig>,

    /// Session management settings.
    #[serde(default)]
    pub session: SessionConfig,

    /// Streaming / progressive-output settings.
    #[serde(default)]
    pub streaming: StreamingConfig,

    /// Terminal / command-execution backend settings.
    #[serde(default)]
    pub terminal: TerminalConfig,

    /// Web-tool backend selection (`backend`, `use_gateway`, ...).
    #[serde(default)]
    pub web: ToolCapabilityConfig,

    /// Image-generation backend selection (`provider`, `use_gateway`, ...).
    #[serde(default)]
    pub image_gen: ToolCapabilityConfig,

    /// Text-to-speech backend selection (`provider`, `use_gateway`, ...).
    #[serde(default)]
    pub tts: ToolCapabilityConfig,

    /// Browser automation backend selection (`cloud_provider`, `use_gateway`, ...).
    #[serde(default)]
    pub browser: ToolCapabilityConfig,

    /// Named LLM provider configurations.
    #[serde(default)]
    pub llm_providers: HashMap<String, LlmProviderConfig>,

    /// Optional per-turn smart model routing (cheap-vs-strong).
    #[serde(default)]
    pub smart_model_routing: SmartModelRoutingConfig,

    /// Optional HTTP/SOCKS proxy settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyConfig>,

    /// Approval / safety-gate settings. Python Hermes calls the block `approvals`; the
    /// loader folds it into this one (`python_yaml_compat`).
    #[serde(default)]
    pub approval: ApprovalConfig,

    /// Skills enable/disable configuration.
    #[serde(default)]
    pub skills: SkillsSettings,

    /// Tools enable/disable and per-tool configuration.
    #[serde(default)]
    pub tools_config: ToolsSettings,

    /// MCP server connection configuration.
    #[serde(default)]
    pub mcp_servers: Vec<McpServerEntry>,

    /// Command hooks of the agent, `{event: [{command, matcher, timeout, fail_closed}]}`.
    /// Kept as JSON: a wrong entry must not stop the config from loading.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub hooks: serde_json::Value,

    /// Context window of `model` in tokens (`model.context_length`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_context_length: Option<u64>,

    /// Profile system: selected profile and named profile files.
    #[serde(default)]
    pub profile: ProfileConfig,

    /// UI display settings (TUI skin/theme, interface language).
    #[serde(default)]
    pub display: DisplaySettings,

    /// Agent loop nudges + background review (parity with Python `memory` / `skills` cadence).
    #[serde(default)]
    pub agent: AgentLoopBehaviorConfig,

    /// Override for the hermes home directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_dir: Option<String>,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            model: None,
            personality: None,
            timezone: None,
            max_turns: default_max_turns(),
            fallback_model: None,
            compression: CompressionSettings::default(),
            memory: MemorySettings::default(),
            delegation: DelegationSettings::default(),
            auxiliary: AuxiliarySettings::default(),
            reasoning_effort: None,
            reasoning_overrides: HashMap::new(),
            goals: GoalSettings::default(),
            honor: HonorSettings::default(),
            limits: LimitSettings::default(),
            logging: LoggingSettings::default(),
            system_prompt: None,
            tools: default_tools(),
            budget: BudgetConfig::default(),
            platforms: HashMap::new(),
            session: SessionConfig::default(),
            streaming: StreamingConfig::default(),
            terminal: TerminalConfig::default(),
            web: ToolCapabilityConfig::default(),
            image_gen: ToolCapabilityConfig::default(),
            tts: ToolCapabilityConfig::default(),
            browser: ToolCapabilityConfig::default(),
            llm_providers: HashMap::new(),
            smart_model_routing: SmartModelRoutingConfig::default(),
            proxy: None,
            approval: ApprovalConfig::default(),
            skills: SkillsSettings::default(),
            tools_config: ToolsSettings::default(),
            mcp_servers: Vec::new(),
            hooks: serde_json::Value::Null,
            model_context_length: None,
            profile: ProfileConfig::default(),
            display: DisplaySettings::default(),
            agent: AgentLoopBehaviorConfig::default(),
            home_dir: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalSettings {
    pub max_turns: u8,
}

impl Default for GoalSettings {
    fn default() -> Self {
        Self { max_turns: 20 }
    }
}

/// `honor:` block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HonorSettings {
    /// `true` turns the collection of honor facts on. Off by default: nothing is stored.
    pub enabled: bool,
    /// Folder of the lessons that the agent writes after a penalty. A leading `~` is expanded.
    /// `None` is `<root home>/lessons`.
    pub lessons_dir: Option<String>,
    /// `enforce` (default) closes edits, ends turns and pauses goals. `observe` only scores,
    /// shows and journals.
    pub mode: String,
}

impl Default for HonorSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            lessons_dir: None,
            mode: "enforce".to_owned(),
        }
    }
}

/// `limits:` block: what the program does when the 5-hour subscription window runs low.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LimitSettings {
    /// Share left (in percent) at which the work stops and the state is saved. `0` is off.
    pub stop_at: u32,
    /// Share left (in percent) at which no new sub-agent starts and the master gets one note.
    /// `0` is off.
    pub warn_at: u32,
}

impl Default for LimitSettings {
    fn default() -> Self {
        Self {
            stop_at: 6,
            warn_at: 10,
        }
    }
}

/// `logging:` block: the size limit of a log file and the number of old copies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingSettings {
    /// A log file that reaches this size becomes the copy `.1`.
    pub max_size_mb: u64,
    /// Number of old copies; the oldest one is deleted.
    pub backup_count: u32,
}

impl Default for LoggingSettings {
    fn default() -> Self {
        Self {
            max_size_mb: 5,
            backup_count: 3,
        }
    }
}

// ---------------------------------------------------------------------------
// AgentLoopBehaviorConfig (Python-shaped nudge + background review)
// ---------------------------------------------------------------------------

impl GatewayConfig {
    /// Effort for `model`: its override first, then the global value.
    /// `false`, `off` and `disabled` mean no reasoning and read as `none`.
    pub fn effective_reasoning_effort(&self, model: &str) -> Option<String> {
        let bare = model.rsplit(':').next().unwrap_or(model);
        let raw = self
            .reasoning_overrides
            .get(model)
            .or_else(|| self.reasoning_overrides.get(bare))
            .or(self.reasoning_effort.as_ref())?;
        let level = raw.trim().to_lowercase();
        match level.as_str() {
            "" => None,
            "false" | "off" | "disabled" => Some("none".into()),
            _ => Some(level),
        }
    }
}

/// Mirrors Python defaults: `memory.nudge_interval` / `skills.creation_nudge_interval`,
/// and implicit background memory/skill review when those intervals fire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentLoopBehaviorConfig {
    #[serde(default = "default_agent_memory_nudge_interval")]
    pub memory_nudge_interval: u32,
    #[serde(default = "default_agent_skill_nudge_interval")]
    pub skill_creation_nudge_interval: u32,
    /// When true (default), spawn the extra LLM pass for memory/skill review — Python has no master off-switch.
    #[serde(default = "default_agent_background_review_enabled")]
    pub background_review_enabled: bool,
}

fn default_agent_memory_nudge_interval() -> u32 {
    10
}

fn default_agent_skill_nudge_interval() -> u32 {
    10
}

fn default_agent_background_review_enabled() -> bool {
    true
}

impl Default for AgentLoopBehaviorConfig {
    fn default() -> Self {
        Self {
            memory_nudge_interval: default_agent_memory_nudge_interval(),
            skill_creation_nudge_interval: default_agent_skill_nudge_interval(),
            background_review_enabled: default_agent_background_review_enabled(),
        }
    }
}

fn default_max_turns() -> u32 {
    u32::MAX
}

fn is_unlimited(max_turns: &u32) -> bool {
    *max_turns == u32::MAX
}

/// The turn limit as a person reads it.
pub fn turn_limit_label(max_turns: u32) -> String {
    if is_unlimited(&max_turns) {
        "unlimited".to_string()
    } else {
        max_turns.to_string()
    }
}

fn default_tools() -> Vec<String> {
    vec![
        "bash".into(),
        "read".into(),
        "write".into(),
        "edit".into(),
        "glob".into(),
        "grep".into(),
        "web_search".into(),
        "web_fetch".into(),
    ]
}

// ---------------------------------------------------------------------------
// LlmProviderConfig
// ---------------------------------------------------------------------------

/// Configuration for a named LLM provider endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LlmProviderConfig {
    /// API key (or env-var reference like "${MY_API_KEY}").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,

    /// Base URL for the provider API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,

    /// Credential helper invoked with argv from a shell-quoted command line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_cmd: Option<String>,

    /// API protocol selected by a custom provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,

    /// Additional request headers for the configured provider.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extra_headers: HashMap<String, String>,

    /// Header carrying an identifier shared by requests in a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_affinity_header: Option<String>,

    /// Optional external-process command used by runtime-provider resolvers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,

    /// Optional external-process argv tail.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,

    /// Default model to use for this provider.
    #[serde(
        default,
        alias = "default_model",
        skip_serializing_if = "Option::is_none"
    )]
    pub model: Option<String>,

    /// Per-model metadata is provider-specific and must survive a config save.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub models: HashMap<String, serde_json::Value>,

    /// Maximum tokens in the completion response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,

    /// Sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,

    /// Extra JSON body fields forwarded to the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<serde_json::Value>,

    /// Requests-per-minute rate limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<u32>,

    /// Seconds without a byte from the server before a request fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_timeout_seconds: Option<u64>,

    /// Pool of credential identifiers for rotation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_pool: Vec<String>,

    /// OAuth2 token endpoint used for refresh flows (e.g. openai-codex, qwen-oauth).
    /// When unset, falls back to provider-specific `HERMES_<PROVIDER>_OAUTH_TOKEN_URL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_token_url: Option<String>,

    /// OAuth2 client_id used for refresh flows.
    /// When unset, falls back to provider-specific `HERMES_<PROVIDER>_OAUTH_CLIENT_ID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,

    /// Preferred upstream provider order (OpenRouter-specific).
    /// e.g. ["DeepInfra", "Together"]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_order: Vec<String>,

    /// Context window sent with every request (ollama `options.num_ctx`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_ctx: Option<u32>,

    /// Whether to discover models from the provider at runtime.
    #[serde(
        default,
        deserialize_with = "deserialize_discover_models",
        skip_serializing_if = "Option::is_none"
    )]
    pub discover_models: Option<bool>,
}

impl LlmProviderConfig {
    pub fn discover_models_enabled(&self) -> bool {
        self.discover_models.unwrap_or(true)
    }
}

// ---------------------------------------------------------------------------
// SmartModelRoutingConfig
// ---------------------------------------------------------------------------

/// Route short/simple turns to a cheaper model while preserving the primary model
/// for complex prompts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmartModelRoutingConfig {
    /// Master switch.
    #[serde(default)]
    pub enabled: bool,
    /// Max chars for a message to be considered "simple".
    #[serde(default = "default_max_simple_chars")]
    pub max_simple_chars: usize,
    /// Max words for a message to be considered "simple".
    #[serde(default = "default_max_simple_words")]
    pub max_simple_words: usize,
    /// Optional cheap route target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cheap_model: Option<CheapModelRouteConfig>,
}

impl Default for SmartModelRoutingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_simple_chars: default_max_simple_chars(),
            max_simple_words: default_max_simple_words(),
            cheap_model: None,
        }
    }
}

/// Cheap route target details.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CheapModelRouteConfig {
    /// Optional provider; when set and `model` lacks provider prefix, runtime
    /// can compose `<provider>:<model>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Model slug (required for routing to activate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional endpoint override (reserved for parity with Python config shape).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Optional env var name for api key (reserved for parity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
}

fn default_max_simple_chars() -> usize {
    160
}

fn default_max_simple_words() -> usize {
    28
}

// ---------------------------------------------------------------------------
// TerminalConfig / TerminalBackendType
// ---------------------------------------------------------------------------

/// Which backend to use for terminal/command execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum TerminalBackendType {
    #[default]
    Local,
    Docker,
    Ssh,
    Daytona,
    Modal,
    Singularity,
}

/// Configuration for terminal/command-execution backends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalConfig {
    /// Which backend type to use.
    #[serde(default)]
    pub backend: TerminalBackendType,

    /// Timeout in seconds for a single command.
    #[serde(default = "default_terminal_timeout")]
    pub timeout: u64,

    /// Maximum output size in bytes.
    #[serde(default = "default_max_output_size")]
    pub max_output_size: usize,

    /// Direct-vs-managed preference when `backend = modal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal_mode: Option<String>,

    /// Working folder of the gateway (`terminal.cwd` of the Python config).
    #[serde(default, alias = "cwd", skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            backend: TerminalBackendType::default(),
            timeout: default_terminal_timeout(),
            max_output_size: default_max_output_size(),
            modal_mode: None,
            workdir: None,
        }
    }
}

fn default_terminal_timeout() -> u64 {
    120
}

fn default_max_output_size() -> usize {
    1_048_576 // 1 MiB
}

// ---------------------------------------------------------------------------
// ApprovalConfig
// ---------------------------------------------------------------------------

/// Approval / safety-gate settings for dangerous operations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalConfig {
    /// Whether the approval gate is enabled.
    #[serde(default)]
    pub enabled: bool,

    /// "Always ask" rules: shell-style patterns (`*`, `?`) over the command.
    #[serde(default, alias = "ask")]
    pub dangerous_commands: Vec<String>,

    /// Ask before a dangerous command runs; `false` is yolo.
    #[serde(default = "require_approval")]
    pub require_approval: bool,

    /// "Always allow" rules: a command that matches runs without a question.
    #[serde(default, alias = "allow")]
    pub whitelist_commands: Vec<String>,

    /// "Deny" rules: a command that matches never runs, also under yolo
    /// (Python `approvals.deny`).
    #[serde(default)]
    pub deny: Vec<String>,

    /// Whether the approval dialog offers "Always allow"; false hides it.
    #[serde(default = "allow_permanent")]
    pub allow_permanent: bool,

    /// Seconds a chat question about a dangerous command waits for an answer
    /// (Python `approvals.timeout`). The TUI dialog has no limit.
    #[serde(default = "default_approval_timeout")]
    pub timeout: u64,
}

fn require_approval() -> bool {
    true
}

fn allow_permanent() -> bool {
    true
}

fn default_approval_timeout() -> u64 {
    300
}

impl Default for ApprovalConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dangerous_commands: Vec::new(),
            require_approval: true,
            whitelist_commands: Vec::new(),
            deny: Vec::new(),
            allow_permanent: true,
            timeout: default_approval_timeout(),
        }
    }
}

/// Shared shape for tool-capability routing config copied from Python's
/// `config.yaml` sections such as `web`, `tts`, `image_gen`, and `browser`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ToolCapabilityConfig {
    /// Generic backend selector (`web.backend`, etc).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Generic provider selector (`tts.provider`, `image_gen.provider`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Browser-specific cloud provider selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_provider: Option<String>,
    /// When true, prefer the Nous Tool Gateway over direct credentials.
    #[serde(default)]
    pub use_gateway: bool,
    /// `web.searxng_url`: own SearXNG instance for `web_search`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub searxng_url: Option<String>,
}

/// `compression:` block (reference `compression.*`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CompressionSettings {
    /// `false` turns the own compression off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Share of the context window at which compression starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f64>,
    /// Cap of the trigger in tokens; `0` is no cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_tokens: Option<u64>,
    /// Share of the trigger that stays as the recent tail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protect_first_n: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protect_last_n: Option<usize>,
}

/// `memory:` block (reference `memory.*`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MemorySettings {
    /// `false` turns the notes store off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_enabled: Option<bool>,
    /// `false` turns the user profile store off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_profile_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_char_limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_char_limit: Option<usize>,
    /// Turns between two reminders to save memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudge_interval: Option<u32>,
}

/// `delegation:` block. A value that is no positive number means "no limit", as in the
/// reference; it never stops the file from loading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DelegationSettings {
    /// Model of a sub-agent when the `delegate_task` call names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Turns of one sub-agent. The turn limit of the parent does not count.
    #[serde(
        default,
        deserialize_with = "turn_limit",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_iterations: Option<u32>,
    /// Seconds without progress of a sub-agent until it is stopped; not its total run time.
    #[serde(
        default,
        deserialize_with = "positive_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub child_timeout_seconds: Option<f64>,
}

impl DelegationSettings {
    /// `provider:model`, or the bare model id of the main provider.
    pub fn spec(&self) -> Option<String> {
        ModelChoice {
            model: self.model.clone(),
            provider: self.provider.clone(),
        }
        .spec()
    }

    /// How long a sub-agent may make no progress, 30 s at least; `Duration::MAX` = no limit.
    pub fn child_timeout(&self) -> Duration {
        self.child_timeout_seconds
            .and_then(|secs| Duration::try_from_secs_f64(secs.max(30.0)).ok())
            .unwrap_or(Duration::MAX)
    }
}

/// A number above zero, also as text (`"900"`).
fn positive_number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    let number = match &value {
        serde_json::Value::Number(number) => number.as_f64(),
        serde_json::Value::String(text) => text.trim().parse().ok(),
        _ => None,
    };
    let unlimited = value.as_str().is_some_and(|text| {
        matches!(
            text.trim().to_lowercase().as_str(),
            "" | "none" | "null" | "unlimited" | "infinite" | "∞"
        )
    });
    if number.is_none() && !value.is_null() && !unlimited {
        tracing::warn!("delegation: {value} is not a number; no limit is set");
    }
    Ok(number.filter(|number| *number > 0.0))
}

fn turn_limit<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    Ok(positive_number(deserializer)?
        // The cast cuts the fraction off and stops at `u32::MAX`, which means "no limit".
        .map(|number| number as u32)
        .filter(|turns| *turns > 0))
}

/// Parse `discover_models`: bool, string, or null/none.
fn deserialize_discover_models<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Bool(b) => Ok(Some(b)),
        serde_json::Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let lower = trimmed.to_lowercase();
            if lower == "false" || lower == "no" || lower == "0" {
                Ok(Some(false))
            } else {
                Ok(Some(true))
            }
        }
        serde_json::Value::Number(n) => Ok(Some(n.as_i64().unwrap_or(0) != 0)),
        _ => Ok(None),
    }
}

/// A model picked for one job (`delegation`, `auxiliary.compression`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ModelChoice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

impl ModelChoice {
    /// `provider:model`, or the bare model id of the main provider.
    pub fn spec(&self) -> Option<String> {
        let set = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let model = set(&self.model)?;
        Some(
            match set(&self.provider).filter(|p| p != "auto" && p != "main") {
                Some(provider) => format!("{provider}:{model}"),
                None => model,
            },
        )
    }
}

/// `auxiliary:` block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AuxiliarySettings {
    /// Model that writes compression summaries.
    #[serde(default)]
    pub compression: ModelChoice,
}

/// Skills configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SkillsSettings {
    #[serde(default)]
    pub enabled: Vec<String>,
    #[serde(default)]
    pub disabled: Vec<String>,
}

/// Tools configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ToolsSettings {
    #[serde(default)]
    pub enabled: Vec<String>,
    #[serde(default)]
    pub disabled: Vec<String>,
    #[serde(default)]
    pub per_tool: HashMap<String, serde_json::Value>,
}

/// MCP server entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct McpServerEntry {
    #[serde(default)]
    pub name: String,
    /// Program of a stdio server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Endpoint of a remote server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Seconds a tool call may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<f64>,
    /// Seconds the handshake may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Which tools of the server the model gets.
    #[serde(default)]
    pub tools: McpToolFilter,
}

/// `include` wins over `exclude`; both empty means every tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct McpToolFilter {
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// Active profile info.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProfileConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    #[serde(default)]
    pub available: Vec<String>,
}

// ---------------------------------------------------------------------------
// DisplaySettings
// ---------------------------------------------------------------------------

/// UI display settings for the TUI.
///
/// `skin` and `theme` override the `HERMES_TUI_*` environment variables read by
/// the CLI skin engine. `language` is a BCP-47-ish interface language code
/// ("en", "ru"); empty/`None` means "en".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplaySettings {
    /// `@` file search skips paths ignored by `.gitignore` (default on).
    pub respect_gitignore: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// `[HH:MM]` stamps on user and assistant rows (reference `display.timestamps`, default off).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timestamps: bool,
    /// Tool rows start with an emoji and show argument previews in the TUI (default on);
    /// off = a plain `●`.
    pub tool_icons: bool,
    /// Show the model's reasoning live in the TUI (reference `display.show_reasoning`, default on).
    pub show_reasoning: bool,
    /// Shell command the TUI runs when a turn ends or a question waits, with the message as
    /// `$1`; unset = the terminal bell and an OSC 9 notification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_command: Option<String>,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        Self {
            respect_gitignore: true,
            skin: None,
            theme: None,
            language: None,
            timestamps: false,
            tool_icons: true,
            show_reasoning: true,
            notify_command: None,
        }
    }
}

// ---------------------------------------------------------------------------
// ProxyConfig
// ---------------------------------------------------------------------------

/// HTTP/SOCKS proxy settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProxyConfig {
    /// HTTP proxy URL (e.g. "http://proxy:8080").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_proxy: Option<String>,

    /// SOCKS5 proxy URL (e.g. "socks5://proxy:1080").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socks_proxy: Option<String>,
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegation_limits_are_read_like_in_the_reference() {
        let of = |block: &str| {
            serde_yaml::from_str::<GatewayConfig>(&format!("delegation: {block}\n"))
                .unwrap_or_else(|e| panic!("{block}: {e}"))
                .delegation
        };
        let none = DelegationSettings::default();
        assert_eq!(none.child_timeout(), Duration::MAX, "no timer by default");
        for block in [
            "{}",
            "{max_iterations: null, child_timeout_seconds: 0}",
            "{max_iterations: 0, child_timeout_seconds: -5}",
            "{max_iterations: unlimited, child_timeout_seconds: soon}",
            "{max_iterations: true, child_timeout_seconds: [1]}",
            "{max_iterations: 0.5, some_python_key: 1}",
        ] {
            assert_eq!(of(block), none, "{block}");
        }

        let set = of("{max_iterations: 5, child_timeout_seconds: 0, model: m, provider: p}");
        assert_eq!(set.max_iterations, Some(5));
        assert_eq!(set.child_timeout(), Duration::MAX);
        assert_eq!(set.spec().as_deref(), Some("p:m"));

        let text = of("{max_iterations: \"7\", child_timeout_seconds: \"900\"}");
        assert_eq!(text.max_iterations, Some(7));
        assert_eq!(text.child_timeout(), Duration::from_secs(900));
        // The floor of the reference; `inf` must not panic.
        let low = of("{child_timeout_seconds: 5}");
        assert_eq!(low.child_timeout(), Duration::from_secs(30));
        let endless = of("{max_iterations: .inf, child_timeout_seconds: \"inf\"}");
        assert_eq!(endless.child_timeout(), Duration::MAX);
    }

    #[test]
    fn gateway_config_default() {
        let cfg = GatewayConfig::default();
        assert_eq!(cfg.max_turns, u32::MAX, "no turn limit by default");
        assert!(serde_json::to_value(&cfg)
            .unwrap()
            .get("max_turns")
            .is_none());
        assert!(!cfg.tools.is_empty());
        assert!(cfg.model.is_none());
        assert!(cfg.proxy.is_none());
    }

    #[test]
    fn gateway_config_serde_roundtrip() {
        let cfg = GatewayConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let back: GatewayConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.max_turns, cfg.max_turns);
        assert_eq!(back.tools, cfg.tools);
    }

    #[test]
    fn terminal_backend_type_serde() {
        let t = TerminalBackendType::Docker;
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(json, "\"docker\"");
        let back: TerminalBackendType = serde_json::from_str(&json).unwrap();
        assert_eq!(back, TerminalBackendType::Docker);
    }

    #[test]
    fn approval_config_default() {
        let a = ApprovalConfig::default();
        assert!(!a.enabled);
        assert!(a.require_approval, "a dangerous command asks by default");
        // A block without the key keeps the default too.
        let partial: ApprovalConfig = serde_yaml::from_str("timeout: 5").unwrap();
        assert!(partial.require_approval);
        assert!(a.dangerous_commands.is_empty());
        assert_eq!(a.timeout, 300);
    }

    /// Parse a YAML document the way the loader does: Python-format normalization first.
    fn from_python_yaml(yaml: &str) -> GatewayConfig {
        let mut root: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        crate::python_yaml_compat::normalize_config_yaml_root(root.as_mapping_mut().unwrap());
        serde_yaml::from_value(root).unwrap()
    }

    #[test]
    fn approval_timeout_is_read_from_both_block_names() {
        let own = from_python_yaml("approval:\n  timeout: 45\n");
        assert_eq!(own.approval.timeout, 45);
        let python = from_python_yaml("approvals:\n  timeout: 45\n");
        assert_eq!(python.approval.timeout, 45);
        let none = from_python_yaml("approval:\n  enabled: true\n");
        assert_eq!(none.approval.timeout, 300);
    }

    #[test]
    fn python_approvals_block_keeps_its_unknown_keys_out_of_the_way() {
        let yaml = "approvals:\n  mode: smart\n  timeout: 120\n  cron_mode: deny\n  mcp_reload_confirm: true\n";
        let cfg = from_python_yaml(yaml);
        assert_eq!(
            cfg.approval,
            ApprovalConfig {
                timeout: 120,
                ..ApprovalConfig::default()
            }
        );
    }

    #[test]
    fn both_approval_block_names_in_one_document_load_and_the_own_block_wins() {
        let yaml = "max_turns: 7\napproval:\n  timeout: 45\napprovals:\n  timeout: 120\n";
        let cfg = from_python_yaml(yaml);
        assert_eq!(cfg.approval.timeout, 45);
        assert_eq!(cfg.max_turns, 7);
    }

    #[test]
    fn proxy_config_serde() {
        let p = ProxyConfig {
            http_proxy: Some("http://proxy:8080".into()),
            socks_proxy: None,
        };
        let json = serde_json::to_string(&p).unwrap();
        let back: ProxyConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.http_proxy, Some("http://proxy:8080".to_string()));
        assert_eq!(back.socks_proxy, None);
    }

    #[test]
    fn display_settings_yaml_parses() {
        let yaml = "\
display:
  skin: dark
  theme: gruvbox
  language: ru
";
        let cfg: GatewayConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(cfg.display.skin.as_deref(), Some("dark"));
        assert_eq!(cfg.display.theme.as_deref(), Some("gruvbox"));
        assert_eq!(cfg.display.language.as_deref(), Some("ru"));
    }

    #[test]
    fn display_settings_json_parses() {
        let json = r#"{"display": {"skin": "light", "theme": "solarized", "language": "en"}}"#;
        let cfg: GatewayConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.display.skin.as_deref(), Some("light"));
        assert_eq!(cfg.display.theme.as_deref(), Some("solarized"));
        assert_eq!(cfg.display.language.as_deref(), Some("en"));
    }

    #[test]
    fn display_tool_icons_default_on_and_roundtrip_opt_out() {
        let default = serde_yaml::to_value(GatewayConfig::default()).unwrap();
        assert_eq!(default["display"]["tool_icons"].as_bool(), Some(true));
        let config: GatewayConfig = serde_yaml::from_str("display: {tool_icons: false}").unwrap();
        let serialized = serde_yaml::to_value(config).unwrap();
        assert_eq!(serialized["display"]["tool_icons"].as_bool(), Some(false));
        let config: GatewayConfig = serde_yaml::from_str("display: {language: ru}").unwrap();
        let serialized = serde_yaml::to_value(config).unwrap();
        assert_eq!(serialized["display"]["tool_icons"].as_bool(), Some(true));
    }

    #[test]
    fn display_show_reasoning_defaults_on_and_roundtrips_opt_out() {
        let default = serde_yaml::to_value(GatewayConfig::default()).unwrap();
        assert_eq!(default["display"]["show_reasoning"].as_bool(), Some(true));
        let config: GatewayConfig =
            serde_yaml::from_str("display: {show_reasoning: false}").unwrap();
        assert!(!config.display.show_reasoning);
        let serialized = serde_yaml::to_value(config).unwrap();
        assert_eq!(
            serialized["display"]["show_reasoning"].as_bool(),
            Some(false)
        );
        let config: GatewayConfig = serde_yaml::from_str("display: {language: ru}").unwrap();
        assert!(config.display.show_reasoning);
    }

    #[test]
    fn terminal_cwd_of_the_python_config_is_the_working_folder() {
        let cfg: GatewayConfig = serde_yaml::from_str("terminal:\n  cwd: /srv/bot").unwrap();
        assert_eq!(cfg.terminal.workdir.as_deref(), Some("/srv/bot"));
    }

    #[test]
    fn display_settings_defaults_without_section() {
        let cfg: GatewayConfig = serde_yaml::from_str("max_turns: 5").unwrap();
        assert_eq!(cfg.display, DisplaySettings::default());
        assert!(cfg.display.skin.is_none());
        assert!(cfg.display.theme.is_none());
        assert!(cfg.display.language.is_none());
    }

    #[test]
    fn discover_models_defaults_to_enabled() {
        let cfg: LlmProviderConfig = serde_yaml::from_str("").unwrap();
        assert!(cfg.discover_models_enabled());
        assert!(LlmProviderConfig::default().discover_models_enabled());
        assert!(cfg.discover_models.is_none());
    }

    #[test]
    fn discover_models_false_bool() {
        let cfg: LlmProviderConfig = serde_yaml::from_str("discover_models: false").unwrap();
        assert!(!cfg.discover_models_enabled());
    }

    #[test]
    fn discover_models_false_string() {
        let cfg: LlmProviderConfig = serde_yaml::from_str("discover_models: \"false\"").unwrap();
        assert!(!cfg.discover_models_enabled());
    }
}
