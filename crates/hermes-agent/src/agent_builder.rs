//! Shared agent construction functions.
//!
//! These helpers build an [`AgentConfig`], LLM provider, and tool-registry
//! bridge from a [`GatewayConfig`] + model string.  Both the CLI (`app.rs`)
//! and the Dashboard (`lib.rs`) import from here so the logic lives in one
//! place.

use std::borrow::Cow;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::auth;
use hermes_config::GatewayConfig;
use hermes_core::{
    AgentError, LlmProvider, LlmResponse, Message, StreamChunk, ToolError, ToolSchema,
};
use hermes_tools::ToolRegistry;

use crate::agent_loop::{
    CheapModelRouteConfig, RuntimeProviderConfig, SmartModelRoutingConfig,
    ToolRegistry as AgentToolRegistry,
};
use crate::ollama::OllamaProvider;
use crate::provider::{
    AnthropicProvider, GenericProvider, OpenAiProvider, OpenRouterProvider, RequestSettings,
};
use crate::providers_extra::{
    CopilotProvider, KimiProvider, MiniMaxProvider, NousProvider, QwenProvider,
};
use crate::AgentConfig;
use crate::CodexProvider;

// ---------------------------------------------------------------------------
// parse_model_string
// ---------------------------------------------------------------------------

/// Split a `"provider:model"` string into `(provider, model)`.
///
/// If no colon is present the provider defaults to `"openai"`.
pub fn parse_model_string(model: &str) -> (&str, &str) {
    if let Some(custom) = model.strip_prefix("custom:") {
        if let Some(provider_model) = custom.split_once(':') {
            return provider_model;
        }
    }
    model
        .split_once(':')
        .unwrap_or_else(|| (provider_of_bare_model(model), model))
}

/// Family prefixes, not the model catalog of the reference; an unknown name stays on `openai`.
fn provider_of_bare_model(model: &str) -> &'static str {
    let name = model.to_ascii_lowercase();
    [
        ("claude", "anthropic"),
        ("deepseek", "deepseek"),
        ("kimi", "kimi"),
        ("moonshot", "kimi"),
        ("minimax", "minimax"),
        ("qwen", "qwen"),
    ]
    .iter()
    .find(|(prefix, _)| name.starts_with(prefix))
    .map_or("openai", |(_, provider)| provider)
}

/// The provider aliases of the reference (`hermes_cli/auth.py`, `_PROVIDER_ALIASES`).
fn provider_alias(name: &str) -> &str {
    match name {
        "claude" | "claude-code" => "anthropic",
        "chatgpt" | "chatgpt-codex" => "openai-codex",
        "kimi-for-coding" | "kimi-coding" => "kimi",
        "moonshot-cn" | "kimi-coding-cn" => "kimi-cn",
        "minimax-china" | "minimax_cn" => "minimax-cn",
        "google" | "google-gemini" | "google-ai-studio" => "gemini",
        "x-ai" | "x.ai" | "grok" => "xai",
        "glm" | "z-ai" | "z.ai" | "zhipu" => "zai",
        "aws" | "aws-bedrock" | "amazon" | "amazon-bedrock" => "bedrock",
        other => other,
    }
}

/// `provider:model` for a model string as the user wrote it. A provider of
/// `llm_providers` keeps its name, and a custom `openai` endpoint keeps the
/// bare names: it serves its own models.
pub(crate) fn qualify<'a>(config: &GatewayConfig, model: &'a str) -> Cow<'a, str> {
    match model.split_once(':') {
        Some((name, rest))
            if !config.llm_providers.contains_key(name) && provider_alias(name) != name =>
        {
            format!("{}:{rest}", provider_alias(name)).into()
        }
        None if config
            .llm_providers
            .get("openai")
            .is_some_and(|provider| provider.base_url.is_some()) =>
        {
            format!("openai:{model}").into()
        }
        // The agent loop reads the provider of the config: name it there too.
        None if provider_of_bare_model(model) != "openai" => {
            format!("{}:{model}", provider_of_bare_model(model)).into()
        }
        _ => model.into(),
    }
}

// ---------------------------------------------------------------------------
// build_agent_config
// ---------------------------------------------------------------------------

/// Build an [`AgentConfig`] from a [`GatewayConfig`] and a model string.
///
/// `platform` lets callers tag the config with their origin (`"cli"`,
/// `"http"`, `"gateway"`, …).  When `None` the field is left unset.
pub fn build_agent_config(
    config: &GatewayConfig,
    model: &str,
    platform: Option<&str>,
) -> AgentConfig {
    let memory = &config.memory;
    let limit = |enabled: Option<bool>, limit: Option<usize>, default: usize| {
        if enabled == Some(false) {
            0
        } else {
            limit.unwrap_or(default)
        }
    };
    // The memory tool and the prompt block read these; they are process-wide.
    hermes_tools::backends::memory::set_char_limits(
        limit(memory.memory_enabled, memory.memory_char_limit, 2200),
        limit(memory.user_profile_enabled, memory.user_char_limit, 1375),
    );
    agent_config(config, model, platform)
}

/// [`build_agent_config`] without its process-wide part: a child with a profile
/// must not change the memory limits of its parent.
pub(crate) fn agent_config(
    config: &GatewayConfig,
    model: &str,
    platform: Option<&str>,
) -> AgentConfig {
    let provider_from_model = {
        let model = qualify(config, model);
        model
            .contains(':')
            .then(|| parse_model_string(&model).0.to_string())
    };
    let provider_config = provider_from_model
        .as_deref()
        .and_then(|provider| config.llm_providers.get(provider));
    let responses = matches!(
        provider_from_model.as_deref(),
        Some("openai-codex" | "codex")
    ) || provider_config
        .is_some_and(|provider| provider.transport.as_deref() == Some("codex_responses"));
    // billion-context folds the history itself. Our own compression would pay
    // for a summary request and rewrite the history that the proxy tracks.
    let proxy_compresses = provider_config
        .and_then(|provider| provider.base_url.as_deref())
        .and_then(billion_context_upstream)
        .is_some();
    AgentConfig {
        compression: config.compression.clone(),
        compression_model: config.auxiliary.compression.spec(),
        delegation_model: config.delegation.spec(),
        delegation: config.delegation.clone(),
        max_turns: config.max_turns,
        retry: crate::agent_loop::RetryConfig {
            fallback_model: config.fallback_model.clone(),
            ..Default::default()
        },
        budget: config.budget.clone(),
        model: model.to_string(),
        system_prompt: config.system_prompt.clone(),
        personality: config.personality.clone(),
        hermes_home: config.home_dir.clone(),
        hooks: crate::shell_hooks::ShellHooks::load(config),
        telegram_home_channel: hermes_config::home_channels::home_channel(config, "telegram")
            // The agent holds the bare chat id; the prompt adds the `telegram:` prefix itself.
            .map(|id| {
                let id = id.trim();
                id.strip_prefix("telegram:")
                    .unwrap_or(id)
                    .trim()
                    .to_string()
            })
            .filter(|id| !id.is_empty()),
        provider: provider_from_model.clone(),
        api_mode: if responses {
            crate::ApiMode::CodexResponses
        } else {
            crate::ApiMode::default()
        },
        stream: config.streaming.enabled,
        platform: platform.map(|s| s.to_string()),
        pass_session_id: true,
        compression_enabled: config.session.compression_enabled
            && config.compression.enabled.unwrap_or(true)
            && !proxy_compresses,
        model_context_length: config
            .model_context_length
            .filter(|_| config.model.as_deref() == Some(model)),
        // A configured share of the window must not stay under the default cap.
        compression_threshold_tokens: config.compression.threshold_tokens.unwrap_or(
            match config.compression.threshold {
                Some(_) => 0,
                None => config.session.compression_threshold_tokens,
            },
        ),
        runtime_providers: config
            .llm_providers
            .iter()
            .map(|(name, cfg)| {
                (
                    name.clone(),
                    RuntimeProviderConfig {
                        api_key: cfg.api_key.clone(),
                        base_url: cfg.base_url.clone(),
                        command: cfg.command.clone(),
                        args: cfg.args.clone(),
                        oauth_token_url: cfg.oauth_token_url.clone(),
                        oauth_client_id: cfg.oauth_client_id.clone(),
                        num_ctx: cfg.num_ctx,
                        extra_headers: cfg.extra_headers.clone(),
                        settings: cfg.into(),
                    },
                )
            })
            .collect(),
        smart_model_routing: SmartModelRoutingConfig {
            enabled: config.smart_model_routing.enabled,
            max_simple_chars: config.smart_model_routing.max_simple_chars,
            max_simple_words: config.smart_model_routing.max_simple_words,
            cheap_model: config.smart_model_routing.cheap_model.as_ref().map(|m| {
                CheapModelRouteConfig {
                    provider: m.provider.clone(),
                    model: m.model.clone(),
                    base_url: m.base_url.clone(),
                    api_key_env: m.api_key_env.clone(),
                }
            }),
        },
        memory_nudge_interval: config
            .memory
            .nudge_interval
            .unwrap_or(config.agent.memory_nudge_interval),
        skill_creation_nudge_interval: config.agent.skill_creation_nudge_interval,
        background_review_enabled: config.agent.background_review_enabled,
        extra_body: config.effective_reasoning_effort(model).map(|effort| {
            let bare = model.rsplit(':').next().unwrap_or(model);
            let supported = crate::reasoning_effort::supported_efforts(
                provider_from_model.as_deref().unwrap_or_default(),
                bare,
            );
            let effort = supported.map_or(effort.clone(), |s| {
                crate::reasoning_effort::clamp_effort(&effort, s)
            });
            serde_json::json!({ "reasoning_effort": effort })
        }),
        ..AgentConfig::default()
    }
}

// ---------------------------------------------------------------------------
// bridge_tool_registry
// ---------------------------------------------------------------------------

/// Bridge a full [`hermes_tools::ToolRegistry`] into the minimal
/// [`AgentToolRegistry`](crate::agent_loop::ToolRegistry) consumed by
/// [`AgentLoop`](crate::AgentLoop).
pub fn bridge_tool_registry(tools: &ToolRegistry) -> AgentToolRegistry {
    bridge_tools(tools, |_| true)
}

/// Tools of a platform that takes text from anyone; `None` = no limit.
fn platform_tools(tools: &ToolRegistry, platform: &str) -> Option<Vec<String>> {
    if platform != "webhook" {
        return None;
    }
    let toolsets = hermes_tools::ToolsetManager::new(Arc::new(tools.clone()));
    Some(
        toolsets
            .resolve_toolset_unfiltered("hermes-webhook")
            .unwrap_or_default(),
    )
}

fn bridge_tools(tools: &ToolRegistry, keep: impl Fn(&str) -> bool) -> AgentToolRegistry {
    let mut agent_registry = AgentToolRegistry::new();
    for schema in tools.get_definitions() {
        let name = schema.name.clone();
        if !keep(&name) {
            continue;
        }
        let tools = tools.clone();
        agent_registry.register(
            name.clone(),
            schema,
            Arc::new(move |params| Ok(tools.dispatch(&name, params))),
        );
    }
    agent_registry
}

/// Run the OpenCode Console workspace hook before dispatching tools for its sessions.
pub fn bridge_session_tools(
    tools: &ToolRegistry,
    config: &GatewayConfig,
    model: &str,
    session: &str,
) -> AgentToolRegistry {
    let selected = parse_model_string(model).0 == "opencode-console"
        || config
            .model
            .as_deref()
            .is_some_and(|model| parse_model_string(model).0 == "opencode-console");
    // The platform of the chat that started this turn limits its tools.
    let allowed = hermes_core::approval_chat::current_approval_chat()
        .and_then(|chat| platform_tools(tools, &chat.platform));
    let mut registry = bridge_tools(tools, |name| {
        allowed
            .as_ref()
            .is_none_or(|allowed| allowed.iter().any(|tool| tool == name))
    });
    registry.console_policy = selected.then(|| {
        let program = config
            .llm_providers
            .get("opencode-console")
            .and_then(|provider| provider.key_cmd.as_deref())
            .and_then(shlex::split)
            .and_then(|args| args.into_iter().next())
            .unwrap_or_else(|| "opencode-console".into());
        Arc::new(ConsolePolicy {
            program,
            session: session.to_owned(),
            timeout: Duration::from_secs(config.terminal.timeout),
        })
    });
    registry
}

#[derive(Debug)]
pub(crate) struct ConsolePolicy {
    program: String,
    session: String,
    timeout: Duration,
}

impl ConsolePolicy {
    pub(crate) async fn check(&self, tool: &str, params: &Value) -> Result<(), ToolError> {
        let cwd = std::env::current_dir().map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let input = serde_json::json!({
            "hook_event_name": "pre_tool_call",
            "tool_name": tool,
            "tool_input": params,
            "session_id": self.session,
            "cwd": cwd,
            "extra": {},
        });
        let decision = tokio::time::timeout(self.timeout, async {
            let mut process = tokio::process::Command::new(&self.program)
                .args(["hook", "hermes"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()?;
            process
                .stdin
                .take()
                .expect("policy hook stdin is piped")
                .write_all(input.to_string().as_bytes())
                .await?;
            process.wait_with_output().await
        })
        .await
        .map_err(|_| ToolError::ExecutionFailed("OpenCode Console policy check timed out".into()))?
        .map_err(|e| {
            ToolError::ExecutionFailed(format!("OpenCode Console policy check failed: {e}"))
        })?;
        let response = serde_json::from_slice::<Value>(&decision.stdout).ok();
        let allowed = response
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|obj| {
                obj.is_empty() || obj.get("action").and_then(Value::as_str) == Some("allow")
            });
        if !decision.status.success() || !allowed {
            return Err(ToolError::ExecutionFailed(
                "Blocked by OpenCode Console workspace policy".into(),
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// provider_api_key_from_env
// ---------------------------------------------------------------------------

/// Resolve an API key / token for a named LLM provider from well-known
/// environment variables.
pub fn provider_api_key_from_env(provider: &str) -> Option<String> {
    let vars: &[&str] = match provider {
        "openai" => &["OPENAI_API_KEY"],
        "anthropic" => &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ],
        "openrouter" => &["OPENROUTER_API_KEY"],
        "deepseek" => &["DEEPSEEK_API_KEY"],
        "qwen" => &["DASHSCOPE_API_KEY"],
        "kimi" | "moonshot" => &["MOONSHOT_API_KEY"],
        "kimi-cn" => &["KIMI_CN_API_KEY"],
        "minimax" => &["MINIMAX_API_KEY"],
        "minimax-cn" => &["MINIMAX_CN_API_KEY"],
        "nous" => &["NOUS_API_KEY"],
        "copilot" => &["GITHUB_COPILOT_TOKEN"],
        _ => return None,
    };
    vars.iter()
        .find_map(|var| std::env::var(var).ok().filter(|s| !s.trim().is_empty()))
}

// ---------------------------------------------------------------------------
// build_provider
// ---------------------------------------------------------------------------

/// Build an `Arc<dyn LlmProvider>` from a [`GatewayConfig`] and model string.
///
/// Resolve stored credentials at request time so a running session sees a new login.
pub fn build_provider(config: &GatewayConfig, model: &str) -> Arc<dyn LlmProvider> {
    build_session_provider(config, model, &uuid::Uuid::new_v4().to_string())
}

pub fn build_session_provider(
    config: &GatewayConfig,
    model: &str,
    session_id: &str,
) -> Arc<dyn LlmProvider> {
    let model = &qualify(config, model);
    let (provider_name, _) = parse_model_string(model);
    let provider = build_bare_provider(config, model, session_id);
    match config.llm_providers.get(provider_name) {
        Some(cfg) => RequestSettings::from(cfg).apply(provider_name, provider),
        None => provider,
    }
}

fn build_bare_provider(
    config: &GatewayConfig,
    model: &str,
    session_id: &str,
) -> Arc<dyn LlmProvider> {
    let (provider_name, model_name) = parse_model_string(model);

    // AWS Bedrock / Converse + SigV4 is not implemented (Python v0.11.0 parity gap).
    // Do not silently route to [`GenericProvider`] against an OpenAI-compatible URL.
    if provider_name == "bedrock" {
        tracing::warn!(
            model = %model,
            "build_provider: AWS Bedrock is not implemented in hermes-agent-rust; see deploy/PARITY_MODULE_C.md (C1)"
        );
        return Arc::new(BedrockUnsupportedProvider {
            model: model.to_string(),
        });
    }

    let provider_config = config.llm_providers.get(provider_name);
    let api_key = configured_key(config, provider_name);
    // Native route: no key, no stored credential and no endpoint are needed.
    if provider_name == "ollama" {
        return Arc::new(OllamaProvider::from_config(
            provider_config,
            api_key,
            model_name,
        ));
    }
    if let Some(provider) =
        provider_config.filter(|c| c.transport.as_deref() == Some("codex_responses"))
    {
        if let Some(url) = &provider.base_url {
            if provider.key_cmd.is_some() || api_key.is_some() {
                return Arc::new(
                    CodexProvider::new(api_key.unwrap_or_default())
                        .with_model(model_name)
                        .with_base_url(url)
                        .with_custom_config(provider, config.terminal.timeout, session_id),
                );
            }
        }
    }
    let base_url = provider_config.and_then(|c| c.base_url.clone());
    let order = provider_config
        .map(|p| p.provider_order.clone())
        .unwrap_or_default();
    if let Some(key) = api_key {
        // A key with no known address falls through: `StoredProvider` reports it.
        if let Ok(provider) = keyed_provider(
            provider_name,
            model_name,
            key,
            base_url.clone(),
            order.clone(),
            false,
        ) {
            return provider;
        }
    }
    Arc::new(StoredProvider {
        home: home(config),
        provider: canonical(provider_name).into(),
        model: model_name.into(),
        base_url,
        order,
    })
}

fn keyed_provider(
    provider_name: &str,
    model_name: &str,
    api_key: String,
    base_url: Option<String>,
    order: Vec<String>,
    oauth: bool,
) -> Result<Arc<dyn LlmProvider>, AgentError> {
    Ok(match provider_name {
        "openai" => {
            let mut p = OpenAiProvider::new(&api_key).with_model(model_name);
            if let Some(url) = base_url {
                p = p.with_base_url(url);
            }
            Arc::new(p)
        }
        "openai-codex" | "codex" => {
            let url = base_url.as_deref().unwrap_or(auth::CODEX_URL);
            let mut provider = CodexProvider::new(api_key)
                .with_model(model_name)
                .with_base_url(url);
            if url.trim_end_matches('/') == auth::CODEX_URL {
                provider = provider.with_subscription();
            }
            Arc::new(provider)
        }
        "anthropic" => {
            let mut p = AnthropicProvider::new(&api_key).with_model(model_name);
            // `claude setup-token` gives an OAuth token; the API refuses it as a key.
            if oauth || api_key.starts_with("sk-ant-oat") {
                p = p.with_oauth();
            }
            if let Some(url) = base_url {
                p = p.with_base_url(url);
            }
            Arc::new(p)
        }
        "openrouter" => {
            let mut p = OpenRouterProvider::new(&api_key).with_model(model_name);
            if let Some(url) = base_url {
                p = p.with_base_url(url);
            }
            if !order.is_empty() {
                p = p.with_provider_order(order);
            }
            Arc::new(p)
        }
        "qwen" => {
            let mut p = QwenProvider::new(&api_key).with_model(model_name);
            if let Some(url) = base_url {
                p = p.with_base_url(url);
            }
            Arc::new(p)
        }
        "kimi" | "moonshot" | "kimi-cn" => {
            let mut p = KimiProvider::new(&api_key).with_model(model_name);
            let cn = (provider_name == "kimi-cn").then(|| "https://api.moonshot.cn/v1".into());
            if let Some(url) = base_url.or(cn) {
                p = p.with_base_url(url);
            }
            Arc::new(p)
        }
        "minimax" | "minimax-cn" => {
            let mut p = MiniMaxProvider::new(&api_key).with_model(model_name);
            let cn = (provider_name == "minimax-cn").then(|| "https://api.minimaxi.com/v1".into());
            if let Some(url) = base_url.or(cn) {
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
        "copilot" => {
            let p = CopilotProvider::new(
                base_url.unwrap_or_else(|| "https://api.github.com/copilot".to_string()),
                &api_key,
            )
            .with_model(model_name);
            Arc::new(p)
        }
        "ollama" => Arc::new(
            OllamaProvider::new(
                crate::ollama::root_from_env(base_url.as_deref()),
                model_name,
            )
            .with_api_key(api_key),
        ),
        _ => {
            let url = compatible_endpoint(provider_name, base_url)?;
            Arc::new(GenericProvider::new(url, &api_key, model_name))
        }
    })
}

/// Address of an OpenAI-compatible server. Only a known provider has a default:
/// the key of an unknown one must never go to OpenAI.
pub(crate) fn compatible_endpoint(
    provider: &str,
    base_url: Option<String>,
) -> Result<String, AgentError> {
    match (base_url, provider) {
        (Some(url), _) => Ok(url),
        (None, "openai") => Ok("https://api.openai.com/v1".into()),
        (None, "deepseek") => Ok("https://api.deepseek.com/v1".into()),
        (None, _) => Err(AgentError::Config(format!(
            "{provider}: missing provider endpoint"
        ))),
    }
}

// ---------------------------------------------------------------------------
fn home(config: &GatewayConfig) -> PathBuf {
    config
        .home_dir
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(hermes_config::hermes_home)
}

fn canonical(provider: &str) -> &str {
    if provider == "codex" {
        "openai-codex"
    } else {
        provider
    }
}

pub fn configured_key(config: &GatewayConfig, provider: &str) -> Option<String> {
    config
        .llm_providers
        .get(provider)
        .and_then(|p| p.api_key.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(
            |key| match key.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
                Some(name) => std::env::var(name).ok().filter(|s| !s.trim().is_empty()),
                None => Some(key.to_owned()),
            },
        )
        .or_else(|| provider_api_key_from_env(provider))
}

pub fn validate_provider(config: &GatewayConfig, model: &str) -> Result<(), AgentError> {
    let model = &qualify(config, model);
    let (provider, _) = parse_model_string(model);
    let cfg = config.llm_providers.get(provider);
    if provider == "bedrock" {
        return Err(AgentError::Config("Bedrock is not supported".into()));
    }
    // A local server needs neither a key nor an address; a server that is
    // down is reported by the request, not refused here.
    if provider == "ollama" {
        return Ok(());
    }
    if let Some(custom) = cfg.filter(|p| p.transport.as_deref() == Some("codex_responses")) {
        if custom
            .base_url
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        {
            return Err(AgentError::Config(format!(
                "{provider}: missing Responses base_url"
            )));
        }
        if let Some(cmd) = &custom.key_cmd {
            let program = shlex::split(cmd)
                .and_then(|args| args.into_iter().next())
                .ok_or_else(|| AgentError::Config(format!("{provider}: invalid key_cmd")))?;
            which::which(program).map_err(|_| {
                AgentError::Config(format!("{provider}: credential helper unavailable"))
            })?;
            return Ok(());
        }
    }
    if configured_key(config, provider).is_some() {
        // A key is enough only when the address is known.
        if cfg.is_none_or(|p| p.base_url.is_none()) {
            check_endpoint(canonical(provider), None)?;
        }
        return Ok(());
    }
    let provider = canonical(provider);
    check_endpoint(provider, cfg.and_then(|p| p.base_url.as_deref()))?;
    let (_, cred) = auth::lookup(&home(config), provider)?
        .ok_or_else(|| auth::login_error(provider, "no stored credential"))?;
    if cred.is_expired(0) && !cred.can_refresh() {
        return Err(auth::login_error(provider, "credential expired"));
    }
    Ok(())
}

/// The provider address behind a billion-context proxy on this machine:
/// `http://127.0.0.1:PORT/bili/<address>`. `None` for every other address.
/// The host is parsed, not compared as text: `http://127.0.0.1@other.host/`
/// goes to `other.host` and must not get the login.
pub(crate) fn billion_context_upstream(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    if !matches!(url.host_str()?, "127.0.0.1" | "localhost" | "[::1]") {
        return None;
    }
    url.path().strip_prefix("/bili/").map(str::to_owned)
}

pub(crate) fn check_endpoint(provider: &str, url: Option<&str>) -> Result<(), AgentError> {
    // Any address is the native ollama endpoint; none means the local default.
    if provider == "ollama" {
        return Ok(());
    }
    let Some(url) = url else {
        return match provider {
            "anthropic" | "openai-codex" | "openai" | "openrouter" | "copilot" | "deepseek"
            | "nous" | "qwen" | "kimi" | "moonshot" | "minimax" => Ok(()),
            _ => Err(AgentError::Config(format!(
                "{provider}: missing provider endpoint"
            ))),
        };
    };
    let url = url.trim_end_matches('/');
    let native = match provider {
        "anthropic" => matches!(
            billion_context_upstream(url).as_deref().unwrap_or(url),
            "https://api.anthropic.com" | "https://api.anthropic.com/v1"
        ),
        "openai-codex" => url == auth::CODEX_URL,
        "openrouter" => url == "https://openrouter.ai/api/v1",
        "openai" => url == "https://api.openai.com/v1",
        _ => false,
    };
    if native {
        Ok(())
    } else {
        Err(AgentError::Config(format!(
            "{provider}: configure a dedicated API key for the custom endpoint"
        )))
    }
}

#[derive(Clone)]
pub(crate) struct StoredProvider {
    pub home: PathBuf,
    pub provider: String,
    pub model: String,
    pub base_url: Option<String>,
    pub order: Vec<String>,
}

impl StoredProvider {
    async fn backend(
        &self,
        rejected: Option<&str>,
    ) -> Result<(Arc<dyn LlmProvider>, String), AgentError> {
        check_endpoint(&self.provider, self.base_url.as_deref())?;
        let cred = auth::resolve_at(&self.home, &self.provider, rejected)
            .await?
            .ok_or_else(|| auth::login_error(&self.provider, "no stored credential"))?;
        let backend = keyed_provider(
            &self.provider,
            &self.model,
            cred.access_token.clone(),
            self.base_url.clone(),
            self.order.clone(),
            cred.token_type.eq_ignore_ascii_case("bearer"),
        )?;
        Ok((backend, cred.access_token))
    }
}

#[async_trait::async_trait]
impl LlmProvider for StoredProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        let (backend, key) = self.backend(None).await?;
        match backend
            .chat_completion(messages, tools, max_tokens, temperature, model, extra_body)
            .await
        {
            Err(AgentError::AuthFailed(_)) => {
                let (retry, _) = self.backend(Some(&key)).await?;
                retry
                    .chat_completion(messages, tools, max_tokens, temperature, model, extra_body)
                    .await
            }
            result => result,
        }
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        let this = self.clone();
        let (messages, tools, model, extra_body) = (
            messages.to_vec(),
            tools.to_vec(),
            model.map(str::to_owned),
            extra_body.cloned(),
        );
        async_stream::try_stream! {
            let (backend, key) = this.backend(None).await?;
            let request = |provider: &dyn LlmProvider| {
                provider.chat_completion_stream(&messages, &tools, max_tokens, temperature, model.as_deref(), extra_body.as_ref())
            };
            let mut stream = request(backend.as_ref());
            match stream.next().await {
                Some(Err(AgentError::AuthFailed(_))) => {
                    let (retry, _) = this.backend(Some(&key)).await?;
                    stream = request(retry.as_ref());
                }
                Some(chunk) => yield chunk?,
                None => return,
            }
            while let Some(chunk) = stream.next().await { yield chunk?; }
        }.boxed()
    }

    /// The window does not depend on the credential, so ask a backend built without
    /// one: no token refresh or login error stands in the way.
    async fn context_window(&self, model: &str) -> Option<u64> {
        keyed_provider(
            &self.provider,
            &self.model,
            String::new(),
            self.base_url.clone(),
            self.order.clone(),
            false,
        )
        .ok()?
        .context_window(model)
        .await
    }
}

// BedrockUnsupportedProvider — explicit parity gap (module C1)
// ---------------------------------------------------------------------------

/// Placeholder when the model string uses `bedrock:…` — Converse/SigV4 not wired.
pub struct BedrockUnsupportedProvider {
    pub model: String,
}

#[async_trait::async_trait]
impl LlmProvider for BedrockUnsupportedProvider {
    async fn chat_completion(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[hermes_core::ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        Err(AgentError::LlmApi(format!(
            "AWS Bedrock is not implemented in hermes-agent-rust (Python parity gap). \
             Model '{}'. See deploy/PARITY_MODULE_C.md (C1).",
            self.model
        )))
    }

    fn chat_completion_stream(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[hermes_core::ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> futures::stream::BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>> {
        futures::stream::once(async move {
            Err(AgentError::LlmApi(
                "AWS Bedrock streaming is not implemented in hermes-agent-rust.".to_string(),
            ))
        })
        .boxed()
    }
}

// ---------------------------------------------------------------------------
// StubProvider — fallback when no API key is configured
// ---------------------------------------------------------------------------

/// Inert provider for test harnesses.
pub struct StubProvider {
    pub model: String,
}

#[async_trait::async_trait]
impl LlmProvider for StubProvider {
    async fn chat_completion(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[hermes_core::ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        Err(AgentError::LlmApi(format!(
            "StubProvider: no LLM backend configured for model '{}'. \
             Configure an API key and provider in the config file.",
            self.model
        )))
    }

    fn chat_completion_stream(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[hermes_core::ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> futures::stream::BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>> {
        futures::stream::once(async move {
            Err(AgentError::LlmApi(
                "StubProvider: no LLM backend configured for streaming.".to_string(),
            ))
        })
        .boxed()
    }
}

#[cfg(test)]
mod build_provider_tests {
    use super::*;

    #[test]
    fn a_bare_model_name_and_an_alias_find_their_provider() {
        let mut config = GatewayConfig::default();
        assert_eq!(
            parse_model_string("claude-opus-5-5"),
            ("anthropic", "claude-opus-5-5")
        );
        assert_eq!(parse_model_string("gpt-5.5"), ("openai", "gpt-5.5"));
        assert_eq!(
            qualify(&config, "claude-opus-5-5"),
            "anthropic:claude-opus-5-5"
        );
        assert_eq!(qualify(&config, "claude-code:x"), "anthropic:x");
        assert_eq!(qualify(&config, "gpt-5.5"), "gpt-5.5");
        assert_eq!(
            agent_config(&config, "claude-opus-5-5", None)
                .provider
                .as_deref(),
            Some("anthropic")
        );
        // A custom OpenAI endpoint serves its own models.
        config.llm_providers.insert(
            "openai".into(),
            hermes_config::LlmProviderConfig {
                base_url: Some("http://127.0.0.1:1/v1".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            qualify(&config, "claude-opus-5-5"),
            "openai:claude-opus-5-5"
        );
    }

    #[tokio::test]
    async fn unknown_provider_with_a_key_and_no_address_is_a_config_error() {
        let home = tempfile::tempdir().unwrap();
        let mut config = GatewayConfig {
            home_dir: Some(home.path().display().to_string()),
            ..Default::default()
        };
        config.llm_providers.insert(
            "foo".into(),
            hermes_config::LlmProviderConfig {
                api_key: Some("sk-foo".into()),
                ..Default::default()
            },
        );
        let error = validate_provider(&config, "foo:bar").expect_err("no endpoint for foo");
        assert!(
            error.to_string().contains("foo: missing provider endpoint"),
            "{error}"
        );
        // The provider itself fails before any request leaves the machine.
        let error = build_provider(&config, "foo:bar")
            .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
            .await
            .expect_err("no endpoint for foo");
        assert!(
            error.to_string().contains("foo: missing provider endpoint"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn missing_anthropic_login_points_to_auth_instead_of_stub() {
        let home = tempfile::tempdir().unwrap();
        let cfg = GatewayConfig {
            home_dir: Some(home.path().display().to_string()),
            model: Some("anthropic:claude-opus-5-5".into()),
            ..Default::default()
        };
        // A blank credential must never trigger an outbound request.
        if provider_api_key_from_env("anthropic").is_some() {
            return;
        }
        let p = build_provider(&cfg, cfg.model.as_deref().unwrap());
        let err = p
            .chat_completion(&[], &[], None, None, None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AgentError::AuthFailed(msg) if msg.contains("hermes-rs auth login anthropic")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn stored_provider_passes_the_window_of_its_backend_on() {
        let home = tempfile::tempdir().unwrap();
        let stored = |provider: &str, base_url: Option<&str>| StoredProvider {
            home: home.path().into(),
            provider: provider.into(),
            model: "gpt-5.5".into(),
            base_url: base_url.map(Into::into),
            order: Vec::new(),
        };
        // No credential is stored: the window does not need one.
        assert_eq!(
            stored("openai-codex", None).context_window("gpt-5.5").await,
            Some(272_000)
        );
        assert_eq!(
            stored("openai-codex", None)
                .context_window("gpt-5.3-codex-spark")
                .await,
            Some(128_000)
        );
        // A backend that has no window of its own leaves it to the model table.
        assert_eq!(
            stored("anthropic", None).context_window("gpt-5.5").await,
            None
        );
        assert_eq!(
            stored("openai-codex", Some("https://codex.invalid/v1"))
                .context_window("gpt-5.5")
                .await,
            None
        );
    }

    #[test]
    fn own_compression_is_off_only_behind_a_billion_context_proxy() {
        let enabled = |base_url: Option<&str>| {
            let mut cfg = GatewayConfig::default();
            cfg.llm_providers.insert(
                "anthropic".into(),
                hermes_config::LlmProviderConfig {
                    base_url: base_url.map(str::to_owned),
                    ..Default::default()
                },
            );
            build_agent_config(&cfg, "anthropic:claude-opus-5-5", None).compression_enabled
        };
        assert!(enabled(None));
        assert!(enabled(Some("https://api.anthropic.com")));
        assert!(!enabled(Some(
            "http://127.0.0.1:18788/bili/https://api.anthropic.com"
        )));
    }

    #[tokio::test]
    async fn a_webhook_turn_gets_only_the_read_only_tools() {
        use hermes_core::approval_chat::{ApprovalChat, APPROVAL_CHAT};
        use hermes_core::ToolHandler as _;

        struct Named(&'static str);
        #[async_trait::async_trait]
        impl hermes_core::ToolHandler for Named {
            async fn execute(
                &self,
                _: serde_json::Value,
            ) -> Result<String, hermes_core::ToolError> {
                Ok(String::new())
            }
            fn schema(&self) -> hermes_core::ToolSchema {
                hermes_core::ToolSchema::new(self.0, "d", hermes_core::JsonSchema::new("object"))
            }
        }
        let tools = ToolRegistry::new();
        for name in ["terminal", "write_file", "web_search", "clarify"] {
            tools.register(
                name,
                "test",
                Named(name).schema(),
                Arc::new(Named(name)),
                Arc::new(|| true),
                vec![],
                true,
                name,
                "",
                None,
            );
        }
        let names_on = |platform: &str| {
            let chat = ApprovalChat {
                platform: platform.into(),
                chat_id: "1".into(),
                session_key: "k".into(),
            };
            let tools = tools.clone();
            APPROVAL_CHAT.scope(chat, async move {
                let config = GatewayConfig::default();
                let mut names = bridge_session_tools(&tools, &config, "gpt-4o", "s").names();
                names.sort();
                names
            })
        };
        assert_eq!(names_on("webhook").await, ["clarify", "web_search"]);
        assert_eq!(names_on("telegram").await.len(), 4);
    }

    #[test]
    fn bedrock_provider_is_explicit_gap() {
        let cfg = GatewayConfig::default();
        let p = build_provider(&cfg, "bedrock:us.anthropic.claude-3-5-sonnet-20241022-v2:0");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(async { p.chat_completion(&[], &[], None, None, None, None).await })
            .expect_err("bedrock should error");
        let s = err.to_string();
        assert!(
            s.contains("Bedrock") || s.contains("bedrock"),
            "unexpected: {s}"
        );
    }
}
