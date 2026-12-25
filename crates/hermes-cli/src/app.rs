//! Application state management for the interactive CLI.
//!
//! The `App` struct owns the configuration, agent loop, tool registry,
//! and conversation message history. It coordinates input handling,
//! slash commands, and session management.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use hermes_agent::agent_builder::{bridge_session_tools, build_session_provider};
use hermes_agent::agent_loop::AgentCallbacks;
use hermes_agent::sub_agent_orchestrator::SubAgentOrchestrator;
use hermes_agent::{AgentLoop, InterruptController};
use hermes_config::{hermes_home as hermes_home_dir, load_config, GatewayConfig};
use hermes_core::AgentError;
use hermes_environments::LocalBackend;
use hermes_skills::{FileSkillStore, SkillManager};
use hermes_tools::ToolRegistry;

/// A turn right after the start waits for the MCP servers, at most until this long
/// after the start (the start wait of the Python CLI).
const MCP_FIRST_TURN_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

use crate::cli::Cli;
use crate::goal::{self, Goal};
use crate::tui::StreamHandle;

// Re-export shared agent builder functions so that `hermes-cli/src/main.rs`
// (and any other consumer of `hermes_cli::app`) can continue importing them
// from this module without changes.
pub use hermes_agent::agent_builder::{
    bridge_tool_registry, build_agent_config, build_provider, provider_api_key_from_env,
};

/// `AgentLoop` returns full context including an injected **leading** system prompt.
/// For interactive CLI/TUI we keep a user-visible **transcript** in [`App::messages`];
/// the next [`AgentLoop::run`] rebuilds system from config/skills anyway, so dropping
/// leading `System` rows avoids duplicate system blocks and matches Python transcript UX.
fn strip_leading_system_messages(mut msgs: Vec<hermes_core::Message>) -> Vec<hermes_core::Message> {
    let first_non_system = msgs
        .iter()
        .position(|m| m.role != hermes_core::MessageRole::System)
        .unwrap_or(msgs.len());
    if first_non_system > 0 {
        msgs.drain(0..first_non_system);
    }
    msgs
}

/// What the status line shows after a turn: the last request, whose prompt is
/// the size of the context now, with the cost of the whole turn. `turn` (the
/// sum of the requests of the turn) is the fallback when the loop kept none.
pub(crate) fn status_usage(
    turn: hermes_core::UsageStats,
    last_request: Option<hermes_core::UsageStats>,
) -> hermes_core::UsageStats {
    match last_request {
        Some(last) => hermes_core::UsageStats {
            estimated_cost: turn.estimated_cost,
            ..last
        },
        None => turn,
    }
}

/// The Hermes home of `config`: the folder that it was loaded from.
/// The start flags that change the configuration, for every way to run a chat.
pub(crate) async fn apply_cli_overrides(
    config: &mut GatewayConfig,
    cli: &Cli,
    skills: &[String],
) -> Result<(), AgentError> {
    if let Some(model) = &cli.model {
        config.model = Some(model.clone());
    }
    if let Some(personality) = &cli.personality {
        config.personality = Some(personality.clone());
    }
    if let Some(provider) = &cli.provider_override {
        let model = config.model.clone().unwrap_or_else(|| "gpt-4o".into());
        let configured: Vec<&str> = config.llm_providers.keys().map(String::as_str).collect();
        config.model = Some(crate::providers::with_provider(
            provider,
            &model,
            &configured,
        ));
    }
    preload_skills(config, skills).await
}

/// `-s`: put the content of each named skill into the configured system prompt.
async fn preload_skills(config: &mut GatewayConfig, names: &[String]) -> Result<(), AgentError> {
    if names.is_empty() {
        return Ok(());
    }
    let skills = SkillManager::new(Arc::new(FileSkillStore::new(FileSkillStore::default_dir())));
    let mut prompt = config.system_prompt.take().unwrap_or_default();
    for name in names {
        let skill = hermes_core::SkillProvider::get_skill(&skills, name)
            .await?
            .ok_or_else(|| AgentError::Config(format!("Skill '{name}' was not found")))?;
        prompt.push_str(&format!(
            "\n\n## Skill: {}\n\n{}",
            skill.name, skill.content
        ));
    }
    config.system_prompt = Some(prompt.trim_start().to_string());
    Ok(())
}

/// `-t`: keep only the tools of these toolsets. A name is a toolset of
/// `ToolsetManager` or the toolset of a registered tool (an MCP server).
pub(crate) fn restrict_toolsets(tools: &ToolRegistry, names: &str) -> Result<(), AgentError> {
    let manager = hermes_tools::ToolsetManager::new(Arc::new(tools.clone()));
    let registered = tools.list_tools();
    let mut keep = std::collections::HashSet::new();
    for name in names
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let own = registered
            .iter()
            .filter(|tool| tool.toolset == name)
            .map(|tool| tool.name.clone());
        let before = keep.len();
        keep.extend(own);
        match manager.resolve_toolset_unfiltered(name) {
            Ok(resolved) => keep.extend(resolved),
            Err(e) if keep.len() == before => {
                return Err(AgentError::Config(format!("--toolsets: {e}")))
            }
            Err(_) => {}
        }
    }
    for tool in &registered {
        if !keep.contains(&tool.name) {
            tools.deregister(&tool.name);
        }
    }
    Ok(())
}

pub fn config_home(config: &GatewayConfig) -> PathBuf {
    config
        .home_dir
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(hermes_home_dir)
}

// ---------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------

/// Top-level application state for an interactive Hermes session.
pub struct App {
    /// Orchestrator of the delegated children (for `/stop <id>`).
    pub orchestrator: Arc<SubAgentOrchestrator>,

    /// Loaded gateway configuration.
    pub config: Arc<GatewayConfig>,

    /// The agent loop engine.
    pub agent: Arc<AgentLoop>,

    /// The tool registry (shared with the agent).
    pub tool_registry: Arc<ToolRegistry>,

    /// Conversation messages for the current session.
    pub messages: Vec<hermes_core::Message>,
    pub(crate) goal: Option<Goal>,

    /// Plan file the user approved or loaded with `/plan`; saved with the session.
    pub(crate) active_plan: Option<crate::plan::ActivePlan>,

    /// Whether the last `run_agent` ended naturally without an interrupt.
    /// `/plan` and `/sync` save nothing from a turn that did not finish.
    pub(crate) last_turn_finished: bool,

    /// Whether the last `run_agent` ended on a Ctrl+Enter hand-over. The turn consumes the
    /// mark of the interrupt controller, so `/plan` and `/sync` read it here: they must not
    /// pause the goal then.
    pub(crate) last_turn_handed_over: bool,

    /// Unique identifier for the current session.
    pub session_id: String,

    /// Whether the application loop is still running.
    pub running: bool,

    /// Currently active model identifier (e.g. "openai:gpt-4o").
    pub current_model: String,

    /// Currently active personality name.
    pub current_personality: Option<String>,

    /// History of user inputs for recall.
    pub input_history: Vec<String>,

    /// Index into input_history for up/down arrow navigation.
    pub history_index: usize,

    /// Interrupt controller for stopping agent execution.
    pub interrupt_controller: InterruptController,

    /// Optional TUI streaming sink for incremental chunks.
    pub stream_handle: Option<StreamHandle>,

    /// Takes the output when there is no TUI: a slash command of a chat answers with it.
    /// `None`: the output goes to stdout.
    pub(crate) said: Option<Said>,

    /// Folder of the saved sessions: `<home>/sessions`.
    pub(crate) sessions_dir: std::path::PathBuf,

    /// Set after the first failed autosave, so the user hears about it once.
    pub(crate) autosave_warned: bool,

    /// Modification time and length of `<sessions_dir>/<session_id>.json` after the last load or
    /// save of this program. A file that differs was written by another program: the autosave
    /// then goes to a new session id instead of overwriting it. `None`: this program has not
    /// seen the file.
    pub(crate) session_stamp: Option<(std::time::SystemTime, u64)>,

    /// What `/undo` took off the chat.
    pub(crate) undone: Undone,

    /// The name of `/title`; without one the first message names the session.
    pub(crate) title: Option<String>,

    /// The MCP connections of the start and the end of the wait of the first turn.
    pub(crate) mcp_pending: Option<(
        tokio::task::JoinHandle<hermes_mcp::McpReport>,
        tokio::time::Instant,
    )>,
}

/// The output of an app that runs a slash command of a chat, one entry per text.
pub(crate) type Said = Arc<std::sync::Mutex<Vec<String>>>;

#[derive(Default)]
pub(crate) struct Undone {
    /// For `/redo`.
    exchanges: hermes_core::undone::UndoneExchanges,
    /// Text of the removed prompt; the TUI puts it back in the input field.
    pub(crate) draft: Option<String>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("session_id", &self.session_id)
            .field("running", &self.running)
            .field("current_model", &self.current_model)
            .field("current_personality", &self.current_personality)
            .field("history_index", &self.history_index)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// SessionInfo (for serialization)
// ---------------------------------------------------------------------------

/// Serializable snapshot of a session (for save/restore).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub session_id: String,
    pub model: String,
    pub personality: Option<String>,
    pub message_count: usize,
    pub created_at: String,
}

// ---------------------------------------------------------------------------
// App implementation
// ---------------------------------------------------------------------------

impl App {
    /// Create a new `App` from the parsed CLI arguments.
    ///
    /// This loads (or creates) the gateway configuration, builds a tool
    /// registry with the configured tools, constructs an LLM provider,
    /// and initializes the agent loop.
    pub async fn new(cli: Cli) -> Result<Self, AgentError> {
        let config = load_config(cli.config_dir.as_deref())
            .map_err(|e| AgentError::Config(e.to_string()))?;

        let mut config = config;
        apply_cli_overrides(&mut config, &cli, &cli.skills).await?;

        let current_model = config.model.clone().unwrap_or_else(|| "gpt-4o".to_string());
        let current_personality = config.personality.clone();
        let session_id = Uuid::new_v4().to_string();
        let interrupt_controller = InterruptController::new();

        let tool_registry = Arc::new(ToolRegistry::new());
        let terminal_backend: Arc<dyn hermes_core::TerminalBackend> =
            Arc::new(LocalBackend::default());
        let skill_store = Arc::new(FileSkillStore::new(FileSkillStore::default_dir()));
        let skill_provider: Arc<dyn hermes_core::SkillProvider> =
            Arc::new(SkillManager::new(skill_store));
        tool_registry.disable(&config.tools_config.disabled);
        hermes_tools::register_builtin_tools(&tool_registry, terminal_backend, skill_provider);
        hermes_tools::configure(&config);
        hermes_cron::register_cronjob_tool(&tool_registry, &config_home(&config));
        // The window does not wait for the MCP servers: the first turn does.
        // The tools of all servers arrive together, with the slowest one;
        // register each server on its own if that hurts.
        let mcp = {
            let (config, tools) = (config.clone(), tool_registry.clone());
            tokio::spawn(
                async move { hermes_mcp::register_configured_tools(&config, &tools).await },
            )
        };
        // `-t` names the tools of the session, so it needs them now.
        let mcp_pending = if cli.toolsets.is_some() {
            let _ = mcp.await;
            None
        } else {
            Some((mcp, tokio::time::Instant::now() + MCP_FIRST_TURN_WAIT))
        };
        let live_count =
            crate::live_messaging::enable_live_messaging_tool(&config, &tool_registry).await;
        if live_count > 0 {
            tracing::info!(
                adapters = live_count,
                "Enabled live send_message delivery backend for CLI session"
            );
        }
        if let Some(toolsets) = &cli.toolsets {
            restrict_toolsets(&tool_registry, toolsets)?;
        }
        let agent_tool_registry = Arc::new(bridge_session_tools(
            &tool_registry,
            &config,
            &current_model,
            &session_id,
        ));

        let agent_config = build_agent_config(&config, &current_model, Some("cli"));
        let provider = build_session_provider(&config, &current_model, &session_id);

        let agent_inner = AgentLoop::with_interrupt(
            agent_config,
            agent_tool_registry,
            provider,
            interrupt_controller.clone(),
        );
        let hermes_home = hermes_home_dir();
        // The session goes on: `subagents result` reads a background child later.
        let orchestrator = Arc::new(
            SubAgentOrchestrator::from_parent(&agent_inner, hermes_home).reading_results_later(),
        );
        let agent = Arc::new(agent_inner.with_sub_agent_orchestrator(orchestrator.clone()));

        Ok(Self {
            orchestrator,
            config: Arc::new(config),
            agent,
            tool_registry,
            messages: Vec::new(),
            goal: None,
            session_id,
            running: true,
            current_model,
            current_personality,
            input_history: Vec::new(),
            history_index: 0,
            interrupt_controller,
            stream_handle: None,
            said: None,
            sessions_dir: hermes_home_dir().join("sessions"),
            autosave_warned: false,
            session_stamp: None,
            undone: Default::default(),
            title: None,
            mcp_pending,
            active_plan: None,
            last_turn_finished: false,
            last_turn_handed_over: false,
        })
    }

    /// The app of one slash command of a chat: it has no window, and its output is collected in
    /// `said`. `config` is the one of the chat, `steer` the steer buffer of its turn. The caller
    /// puts the state of the chat into it (messages, goal, plan) and takes it back.
    pub(crate) fn for_chat(
        config: GatewayConfig,
        tool_registry: Arc<ToolRegistry>,
        provider: Arc<dyn hermes_core::LlmProvider>,
        session_id: String,
        steer: hermes_agent::steer::SteerChannel,
    ) -> Self {
        let current_model = config.model.clone().unwrap_or_else(|| "gpt-4o".to_string());
        let interrupt_controller = InterruptController::new();
        let mut agent = AgentLoop::with_interrupt(
            crate::gateway_runtime::chat_agent_config(&config, &current_model),
            Arc::new(bridge_session_tools(
                &tool_registry,
                &config,
                &current_model,
                &session_id,
            )),
            provider,
            interrupt_controller.clone(),
        );
        agent.adopt_steer_channel(steer);
        let home = config_home(&config);
        let orchestrator = Arc::new(SubAgentOrchestrator::from_parent(&agent, home.clone()));
        Self {
            agent: Arc::new(agent.with_sub_agent_orchestrator(orchestrator.clone())),
            orchestrator,
            tool_registry,
            messages: Vec::new(),
            goal: None,
            session_id,
            running: true,
            current_model,
            current_personality: config.personality.clone(),
            config: Arc::new(config),
            input_history: Vec::new(),
            history_index: 0,
            interrupt_controller,
            stream_handle: None,
            said: Some(Said::default()),
            sessions_dir: home.join("sessions"),
            autosave_warned: false,
            session_stamp: None,
            undone: Default::default(),
            title: None,
            mcp_pending: None,
            active_plan: None,
            last_turn_finished: false,
            last_turn_handed_over: false,
        }
    }

    /// The MCP tools reach the model here. A turn right after the start waits for
    /// them until `MCP_FIRST_TURN_WAIT`; a later turn takes them if they are there.
    pub(crate) async fn adopt_late_mcp_tools(&mut self) {
        let Some((task, deadline)) = self.mcp_pending.as_mut() else {
            return;
        };
        let Ok(done) = tokio::time::timeout_at(*deadline, task).await else {
            return;
        };
        self.mcp_pending = None;
        let Ok(report) = done else { return };
        if !report.connected.is_empty() {
            self.rebuild_agent();
        }
        let failed: Vec<String> = report
            .failed
            .iter()
            .map(|(name, error)| format!("MCP server '{name}' gives no tools: {error}"))
            .collect();
        if !failed.is_empty() {
            self.output(&failed.join("\n"));
        }
    }

    /// Attach a streaming handle (used by TUI mode).
    pub fn set_stream_handle(&mut self, handle: Option<StreamHandle>) {
        self.stream_handle = handle;
        if let Some(agent) = Arc::get_mut(&mut self.agent) {
            agent.callbacks = Arc::new(Self::tui_callbacks(self.stream_handle.as_ref()));
        }
    }

    fn tui_callbacks(handle: Option<&StreamHandle>) -> AgentCallbacks {
        let Some(handle) = handle else {
            return AgentCallbacks::default();
        };
        let start = handle.clone();
        let finish = handle.clone();
        let status = handle.clone();
        AgentCallbacks {
            on_tool_start: Some(Box::new(move |call_id, name, args| {
                let preview = hermes_intelligence::display::build_tool_preview(
                    name,
                    args,
                    crate::tui::TOOL_PREVIEW_MAX,
                );
                start.send_tool(call_id, name, args, true, preview);
            })),
            on_tool_complete: Some(Box::new(move |done| finish.send_tool_result(done))),
            status_callback: Some(Arc::new(move |kind, message| {
                // The wait notes must leave the status row with the first live
                // content, the other notes (retry, compression) stay.
                if kind == "activity" {
                    status.send_activity(message.to_owned());
                } else {
                    status.send_status(message.to_owned());
                }
            })),
            ..AgentCallbacks::default()
        }
    }

    /// Run the interactive REPL loop.
    ///
    /// This is the main entry point for interactive mode. It delegates
    /// to the TUI subsystem for rendering and event handling.
    pub async fn run_interactive(&mut self) -> Result<(), AgentError> {
        // The actual TUI loop is in crate::tui::run()
        // This method exists so non-TUI callers can drive the loop manually.
        if self.running {
            loop {
                if !self.running {
                    break;
                }
                // In a real implementation, the TUI event loop would drive this.
                // Here we just mark that we're ready.
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
        Ok(())
    }

    /// Handle a line of user input.
    ///
    /// If the input starts with `/` it is treated as a slash command.
    /// Otherwise it is sent as a user message to the agent.
    pub async fn handle_input(&mut self, input: &str) -> Result<(), AgentError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Ok(());
        }

        // Store in input history
        self.input_history.push(trimmed.to_string());
        self.history_index = self.input_history.len();

        if let Some(args) = trimmed.strip_prefix("/goal") {
            if args.is_empty() || args.starts_with(char::is_whitespace) {
                self.goal_command(args);
                return Ok(());
            }
        }

        if let Some(command) = trimmed.strip_prefix('!').map(str::trim) {
            // The user's own shell line. The terminal tool runs it, so the
            // approval of dangerous commands applies; the model gets no request.
            let params = serde_json::json!({ "command": command });
            // Ctrl+C stops the command. The handler blocks its thread, so
            // another task cancels its token.
            use hermes_core::tool_cancel::{CancellationToken, TOOL_CANCEL};
            self.interrupt_controller.clear_interrupt();
            let cancel = CancellationToken::new();
            let watcher = tokio::spawn({
                let (interrupt, cancel) = (self.interrupt_controller.clone(), cancel.clone());
                async move {
                    interrupt.cancelled().await;
                    cancel.cancel();
                }
            });
            let dispatch = self.tool_registry.dispatch_async("terminal", params);
            let reply = TOOL_CANCEL.scope(cancel, dispatch).await;
            watcher.abort();
            let text = serde_json::from_str::<serde_json::Value>(&reply)
                .ok()
                .and_then(|value| {
                    let text = value.get("result").or_else(|| value.get("error"))?;
                    text.as_str().map(str::to_owned)
                })
                .unwrap_or(reply);
            self.output(&format!("$ {command}\n{}", text.trim_end()));
        } else if let Some(prompt) = crate::extra_commands::custom_prompt(self, trimmed) {
            // A command file of the user: its text is the message.
            self.messages.push(hermes_core::Message::user(prompt));
            self.run_agent().await?;
        } else if trimmed.starts_with('/') {
            // Parse the slash command and its arguments
            let parts: Vec<&str> = trimmed.splitn(2, ' ').collect();
            let cmd = parts[0];
            let args: Vec<&str> = parts
                .get(1)
                .map(|s| s.split_whitespace().collect())
                .unwrap_or_default();

            match crate::commands::handle_slash_command(self, cmd, &args).await? {
                crate::commands::CommandResult::Quit => self.running = false,
                // `/background <task>`: the task goes to the model.
                crate::commands::CommandResult::NeedsAgent => {
                    let task = trimmed[cmd.len()..].trim();
                    self.messages.push(hermes_core::Message::user(task));
                    self.run_agent().await?;
                }
                _ => {}
            }
        } else {
            // Regular user message
            self.messages.push(hermes_core::Message::user(trimmed));
            self.run_agent().await?;
        }

        Ok(())
    }

    /// Handle a slash command string (without the leading `/`).
    pub async fn handle_command(&mut self, cmd: &str) -> Result<(), AgentError> {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return Ok(());
        }

        let parts: Vec<&str> = trimmed.splitn(2, ' ').collect();
        let slash_cmd = if parts[0].starts_with('/') {
            parts[0]
        } else {
            // Prepend / if not present
            return self.handle_input(&format!("/{}", trimmed)).await;
        };

        let args: Vec<&str> = parts
            .get(1)
            .map(|s| s.split_whitespace().collect())
            .unwrap_or_default();

        let result = crate::commands::handle_slash_command(self, slash_cmd, &args).await?;
        if result == crate::commands::CommandResult::Quit {
            self.running = false;
        }
        Ok(())
    }

    /// Create a new session, clearing all messages.
    pub fn new_session(&mut self) {
        self.session_id = Uuid::new_v4().to_string();
        // A new id names no file yet, and the old file is not ours to compare with.
        self.session_stamp = None;
        self.goal = None;
        self.active_plan = None;
        self.title = None;
        self.rebuild_agent();
        self.messages.clear();
        self.input_history.clear();
        self.history_index = 0;
        self.agent.clear_pending_steer();
    }

    /// Reset the current session (clear messages but keep session ID).
    pub fn reset_session(&mut self) {
        self.messages.clear();
        self.goal = None;
        self.active_plan = None;
        self.title = None;
        self.input_history.clear();
        self.history_index = 0;
        self.agent.clear_pending_steer();
        // Same loop, new conversation: the next prompt is built from scratch.
        self.agent.reset_system_prompt_cache();
    }

    /// Retry the last user message by re-sending it to the agent.
    ///
    /// Finds the last user message in history, removes all messages after it
    /// (including the assistant response), and re-runs the agent.
    pub async fn retry_last(&mut self) -> Result<(), AgentError> {
        // Find the last user message
        let last_user_idx = self
            .messages
            .iter()
            .rposition(|m| m.role == hermes_core::MessageRole::User);

        if let Some(idx) = last_user_idx {
            let last_user_msg = self.messages[idx].clone();
            // Truncate messages to just before the last user message
            self.messages.truncate(idx);
            // Re-add the user message
            self.messages.push(last_user_msg);
            // Re-run the agent
            self.run_agent().await?;
        }

        Ok(())
    }

    /// Undo the last exchange: the last prompt of the user and everything after it.
    /// `false`: there is nothing to undo.
    pub fn undo_last(&mut self) -> bool {
        // The loop adds its own user messages inside a turn; they are not prompts.
        let Some(idx) = self.messages.iter().rposition(|m| {
            m.role == hermes_core::MessageRole::User
                && !m
                    .content
                    .as_deref()
                    .is_some_and(hermes_agent::agent_loop::is_loop_nudge)
        }) else {
            return false;
        };
        let removed = self.messages[idx..].to_vec();
        self.undone.draft = removed[0].content.clone();
        self.truncate_history(idx);
        self.undone.exchanges.push(&self.session_id, idx, removed);
        true
    }

    /// Put back what the last `/undo` removed. `false`: nothing was undone, or
    /// the chat changed since then.
    pub fn redo_last(&mut self) -> bool {
        match self
            .undone
            .exchanges
            .take(&self.session_id, self.messages.len())
        {
            Some(removed) => {
                self.messages.extend(removed);
                true
            }
            None => false,
        }
    }

    /// Drop the `n`-th user message (0-based) and everything after it.
    pub fn rewind_to(&mut self, n: usize) {
        if let Some(idx) = crate::commands::nth_prompt(&self.messages, n) {
            self.truncate_history(idx);
        }
    }

    /// Cut the history at `idx`, the index of an existing message. When that empties it,
    /// the chat is over: the loop drops the usage ledger, the summary and the prompt of the
    /// removed chat, as `/reset` does.
    fn truncate_history(&mut self, idx: usize) {
        // The files that the removed turns changed go back with them.
        let home = config_home(&self.config);
        if let Some(report) =
            crate::commands::cut_history(&home, &self.session_id, &mut self.messages, idx)
        {
            self.output(&report);
        }
        if self.messages.is_empty() {
            self.agent.reset_system_prompt_cache();
        }
    }

    /// Switch the active model, rebuilding the provider and agent loop.
    pub fn switch_model(&mut self, provider_model: &str) -> Result<(), AgentError> {
        crate::model_catalog::validate(&self.config, provider_model)?;
        hermes_agent::agent_builder::validate_provider(&self.config, provider_model)?;
        self.current_model = provider_model.to_string();
        self.rebuild_agent();
        tracing::info!("Switched model to: {}", provider_model);
        Ok(())
    }

    /// Status-line text for the current model's effort: the level, "effort:
    /// unavailable" when the model has no effort control, `None` when unset.
    pub fn current_effort(&self) -> Option<String> {
        let (provider, bare) = self
            .current_model
            .split_once(':')
            .unwrap_or(("", &self.current_model));
        if hermes_agent::reasoning_effort::supported_efforts(provider, bare).is_none() {
            return Some("effort: unavailable".to_string());
        }
        self.config
            .effective_reasoning_effort(&self.current_model)
            .map(|e| e.to_string())
    }

    /// Set the effort for the current model, save it to the Rust config and rebuild the agent.
    pub fn set_effort(&mut self, level: &str) -> Result<String, AgentError> {
        let level = level.trim().to_lowercase();
        let (provider, bare) = match self.current_model.split_once(':') {
            Some((p, m)) => (p.to_string(), m.to_string()),
            None => (String::new(), self.current_model.clone()),
        };
        let supported = hermes_agent::reasoning_effort::supported_efforts(&provider, &bare)
            .ok_or_else(|| {
                AgentError::Config(format!(
                    "{} has no effort control (unavailable)",
                    self.current_model
                ))
            })?;
        if !supported.contains(&level.as_str()) {
            return Err(AgentError::Config(format!(
                "effort '{level}' is not supported; choose one of: {}",
                supported.join(", ")
            )));
        }
        let path = hermes_config::hermes_home().join("config.yaml");
        let mut disk = hermes_config::load_user_config_file(&path)
            .map_err(|e| AgentError::Config(e.to_string()))?;
        disk.reasoning_overrides
            .insert(self.current_model.clone(), level.clone());
        hermes_config::save_config_yaml(&path, &disk)
            .map_err(|e| AgentError::Config(e.to_string()))?;
        Arc::make_mut(&mut self.config)
            .reasoning_overrides
            .insert(self.current_model.clone(), level.clone());
        self.rebuild_agent();
        Ok(level)
    }

    /// `/reload_mcp`: read the MCP servers of the config again and give their tools to
    /// the model.
    pub(crate) async fn reload_mcp(&mut self) -> hermes_mcp::McpReport {
        hermes_mcp::reload_configured_tools();
        let report = hermes_mcp::register_configured_tools(&self.config, &self.tool_registry).await;
        self.rebuild_agent();
        report
    }

    fn rebuild_agent(&mut self) {
        let provider = build_session_provider(&self.config, &self.current_model, &self.session_id);
        let agent_config = build_agent_config(&self.config, &self.current_model, Some("cli"));
        let agent_tool_registry = Arc::new(bridge_session_tools(
            &self.tool_registry,
            &self.config,
            &self.current_model,
            &self.session_id,
        ));

        let mut agent_inner = AgentLoop::with_interrupt(
            agent_config,
            agent_tool_registry,
            provider,
            self.interrupt_controller.clone(),
        )
        .with_callbacks(Self::tui_callbacks(self.stream_handle.as_ref()));
        agent_inner.adopt_tool_block(&self.agent);
        let hermes_home = hermes_home_dir();
        let orchestrator = Arc::new(
            SubAgentOrchestrator::from_parent(&agent_inner, hermes_home).reading_results_later(),
        );
        self.orchestrator = orchestrator.clone();
        self.agent = Arc::new(agent_inner.with_sub_agent_orchestrator(orchestrator));
    }

    /// Switch the active personality.
    pub fn switch_personality(&mut self, name: &str) {
        self.current_personality = Some(name.to_string());
        tracing::info!("Switched personality to: {}", name);
    }

    /// The home of this app: `sessions_dir` is `<home>/sessions`.
    pub(crate) fn home(&self) -> PathBuf {
        self.sessions_dir
            .parent()
            .map_or_else(hermes_home_dir, PathBuf::from)
    }

    /// Route a line of slash-command output to the TUI transcript when one is
    /// attached, to the chat that ran the command, otherwise to stdout.
    pub(crate) fn output(&self, text: &str) {
        match (&self.stream_handle, &self.said) {
            (Some(handle), _) => handle.send_status(text.to_owned()),
            (None, Some(said)) => said
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(text.to_owned()),
            (None, None) => println!("{text}"),
        }
    }

    /// Turn limit of a new goal: the configured one, or the default when it is 0.
    pub(crate) fn goal_limit(&self) -> u8 {
        goal::limit_of(&self.config)
    }

    /// Run the agent on the current message history.
    pub(crate) fn goal_command(&mut self, args: &str) {
        let limit = self.goal_limit();
        let status = goal::command(&mut self.goal, args, limit);
        // `/goal resume` sets the review rounds back to 0: `/progress` must not show the old ones.
        crate::commands::mirror_review_rounds(self);
        if let Some(handle) = &self.stream_handle {
            handle.send_status(status);
        } else {
            println!("{status}");
        }
    }

    pub(crate) fn pause_goal(&mut self, reason: &str) {
        if let Some(goal) = &mut self.goal {
            goal.pause(reason);
        }
    }

    /// An interrupt ended a turn, a judge wait or a review. Ctrl+Enter hands the turn to a queued
    /// text and leaves the goal active; Ctrl+C pauses it. The interrupt is spent afterwards.
    pub(crate) fn settle_interrupt(&mut self) {
        if self.interrupt_controller.take_hand_over() {
            self.last_turn_handed_over = true;
        } else {
            self.pause_goal("Interrupted");
        }
        self.interrupt_controller.clear_interrupt();
    }

    pub(crate) async fn continue_goal(&mut self) -> Result<(), AgentError> {
        if let Some(goal) = self.goal.as_ref().filter(|goal| goal.is_active()) {
            self.messages
                .push(hermes_core::Message::user(goal.next_prompt()));
            self.run_agent().await?;
        }
        Ok(())
    }

    /// Run the agent on the current message history.
    ///
    /// Sends all messages to the agent loop and appends the result.
    /// Checks the interrupt controller before running and clears it after.
    pub(crate) async fn run_agent(&mut self) -> Result<(), AgentError> {
        self.interrupt_controller.clear_interrupt();
        // A Ctrl+Enter mark of an earlier turn must not decide about this goal.
        let _ = self.interrupt_controller.take_hand_over();
        self.last_turn_finished = false;
        self.last_turn_handed_over = false;

        // The TUI did it before the turn and holds that agent: no swap under it.
        if self.stream_handle.is_none() {
            self.adopt_late_mcp_tools().await;
        }
        self.agent.set_session(&self.session_id);
        // Only a local terminal writes the files that the copies are made of.
        if let (hermes_config::TerminalBackendType::Local, Some(home)) =
            (&self.config.terminal.backend, &self.config.home_dir)
        {
            self.agent
                .checkpoint_turn(hermes_core::checkpoints::Checkpoints::new(
                    home.as_ref(),
                    &self.session_id,
                    &self.messages,
                ));
        }

        let messages = self.messages.clone();
        // The TUI always streams (live reasoning and text); `streaming.enabled`
        // stays a setting of the gateways.
        let result = if self.stream_handle.is_some() || self.config.streaming.enabled {
            let stream_handle = self.stream_handle.clone();
            let stream_cb: Option<Box<dyn Fn(hermes_core::StreamChunk) + Send + Sync>> =
                stream_handle.map(|h| {
                    Box::new(move |chunk: hermes_core::StreamChunk| {
                        h.send_chunk(chunk);
                    }) as Box<dyn Fn(hermes_core::StreamChunk) + Send + Sync>
                });
            self.agent.run_stream(messages, None, stream_cb).await
        } else {
            self.agent.run(messages, None).await
        };

        match result {
            Ok(result) => {
                self.last_turn_finished = result.finished_naturally && !result.interrupted;
                self.messages = strip_leading_system_messages(result.messages);
                if let Some(handle) = &self.stream_handle {
                    if let Some(usage) = result.usage {
                        handle.send_usage(status_usage(usage, self.agent.last_request_usage()));
                    }
                    handle.send_done();
                }
                if result.interrupted {
                    // Ctrl+Enter hands the turn to a queued text: the goal
                    // stays active, the text runs and the goal goes on.
                    self.settle_interrupt();
                    tracing::info!("Agent loop returned interrupted=true (graceful stop)");
                    self.show_interrupted();
                } else if !result.finished_naturally {
                    if let Some(error) = result.error.as_deref() {
                        self.output(error);
                    }
                    self.pause_goal(
                        result
                            .error
                            .as_deref()
                            .unwrap_or("Agent turn ended before completion"),
                    );
                    tracing::warn!(
                        "Agent stopped after {} turns (did not finish naturally)",
                        result.total_turns
                    );
                } else if let Some(goal) = self.goal.as_mut().filter(|goal| goal.is_active()) {
                    let report = self
                        .messages
                        .last()
                        .and_then(|msg| msg.content.as_deref())
                        .unwrap_or_default();
                    // An interrupt ends the wait at once: the judge may never answer.
                    let judged = goal::judge(
                        goal,
                        self.agent.provider(),
                        report,
                        std::time::Duration::from_secs(self.config.terminal.timeout),
                        self.interrupt_controller.cancelled(),
                    )
                    .await;
                    let gate = match judged {
                        // Ctrl+C pauses the goal, Ctrl+Enter leaves it active.
                        goal::Judged::Cancelled => {
                            self.settle_interrupt();
                            None
                        }
                        // `Some(reason)`: DONE for a goal with a plan, the review decides.
                        goal::Judged::Verdict(gate) => gate,
                    };
                    if let Some(reason) = gate {
                        crate::commands::review_gate(self, &reason).await;
                    }
                }
            }
            Err(AgentError::Interrupted { message }) => {
                self.settle_interrupt();
                self.agent.clear_pending_steer();
                if let Some(handle) = &self.stream_handle {
                    handle.send_done();
                }
                if let Some(redirect) = message {
                    tracing::info!("Agent interrupted with redirect: {}", redirect);
                } else {
                    tracing::info!("Agent interrupted by user");
                }
                self.show_interrupted();
            }
            Err(e) => {
                self.pause_goal("Agent request failed");
                if let Some(handle) = &self.stream_handle {
                    handle.send_done();
                }
                // The user's message stays in the saved chat although the request failed.
                crate::commands::autosave_session(self);
                return Err(e);
            }
        }

        crate::commands::autosave_session(self);
        Ok(())
    }

    fn show_interrupted(&self) {
        if let Some(handle) = &self.stream_handle {
            handle.send_status("Interrupted".to_owned());
        } else {
            self.output("[Agent execution interrupted]");
        }
    }

    /// Get a serializable snapshot of the current session info.
    pub fn session_info(&self) -> SessionInfo {
        SessionInfo {
            session_id: self.session_id.clone(),
            model: self.current_model.clone(),
            personality: self.current_personality.clone(),
            message_count: self.messages.len(),
            created_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    /// Navigate backward in input history.
    pub fn history_prev(&mut self) -> Option<&str> {
        if self.history_index > 0 {
            self.history_index -= 1;
            self.input_history
                .get(self.history_index)
                .map(|s| s.as_str())
        } else {
            None
        }
    }

    /// Navigate forward in input history.
    pub fn history_next(&mut self) -> Option<&str> {
        if self.history_index < self.input_history.len() {
            self.history_index += 1;
            if self.history_index < self.input_history.len() {
                self.input_history
                    .get(self.history_index)
                    .map(|s| s.as_str())
            } else {
                None
            }
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_leading_system_messages_removes_prefix_system() {
        let msgs = vec![
            hermes_core::Message::system("injected prompt"),
            hermes_core::Message::user("hello"),
        ];
        let out = strip_leading_system_messages(msgs);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].role, hermes_core::MessageRole::User);
    }

    #[test]
    fn status_usage_is_the_last_request_with_the_cost_of_the_turn() {
        let turn = hermes_core::UsageStats {
            prompt_tokens: 85_000,
            completion_tokens: 30,
            total_tokens: 85_030,
            estimated_cost: Some(0.42),
            cache_read_tokens: 74_000,
            cache_write_tokens: 0,
        };
        let last = hermes_core::UsageStats {
            prompt_tokens: 45_000,
            completion_tokens: 10,
            total_tokens: 45_010,
            estimated_cost: None,
            cache_read_tokens: 44_000,
            cache_write_tokens: 0,
        };
        let shown = status_usage(turn.clone(), Some(last));
        assert_eq!(shown.prompt_tokens, 45_000);
        assert_eq!(shown.total_tokens, 45_010);
        assert_eq!(shown.cache_read_tokens, 44_000);
        assert_eq!(shown.estimated_cost, Some(0.42));
        assert_eq!(status_usage(turn.clone(), None), turn);
    }

    #[test]
    fn test_session_info_serialization() {
        let info = SessionInfo {
            session_id: "test-123".to_string(),
            model: "gpt-4o".to_string(),
            personality: Some("helpful".to_string()),
            message_count: 5,
            created_at: "2025-01-01T00:00:00Z".to_string(),
        };
        let json = serde_json::to_string(&info).unwrap();
        let back: SessionInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back.session_id, "test-123");
        assert_eq!(back.model, "gpt-4o");
    }

    #[test]
    fn output_routes_to_stream_handle() {
        // Held until the test ends: the app never writes to it, but its path must not be shared.
        let home = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let app = App {
            config: Arc::new(GatewayConfig::default()),
            orchestrator: Arc::new(
                hermes_agent::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
                    &AgentLoop::new(
                        hermes_agent::agent_loop::AgentConfig::default(),
                        Arc::new(hermes_agent::agent_loop::ToolRegistry::new()),
                        Arc::new(hermes_agent::agent_builder::StubProvider {
                            model: "test".to_string(),
                        }),
                    ),
                    std::env::temp_dir(),
                ),
            ),
            agent: Arc::new(AgentLoop::new(
                hermes_agent::agent_loop::AgentConfig::default(),
                Arc::new(hermes_agent::agent_loop::ToolRegistry::new()),
                Arc::new(hermes_agent::agent_builder::StubProvider {
                    model: "test".to_string(),
                }),
            )),
            tool_registry: Arc::new(ToolRegistry::new()),
            messages: Vec::new(),
            goal: None,
            session_id: "test-session".to_string(),
            running: true,
            current_model: "test-model".to_string(),
            current_personality: None,
            input_history: Vec::new(),
            history_index: 0,
            interrupt_controller: InterruptController::new(),
            stream_handle: Some(tx.into()),
            said: None,
            sessions_dir: home.path().join("sessions"),
            autosave_warned: false,
            session_stamp: None,
            undone: Default::default(),
            title: None,
            mcp_pending: None,
            active_plan: None,
            last_turn_finished: false,
            last_turn_handed_over: false,
        };

        app.output("hello from command");
        match rx.try_recv() {
            Ok(crate::tui::Event::Message(message)) => {
                assert_eq!(message, "hello from command")
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn the_status_callback_sends_wait_notes_as_activity_and_the_others_as_messages() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let handle = crate::tui::StreamHandle::from(tx);
        let callbacks = App::tui_callbacks(Some(&handle));
        let status = callbacks.status_callback.expect("status callback");

        status("activity", "Still waiting for the model…");
        status("lifecycle", "LLM API retry in 3000ms");

        match rx.try_recv() {
            Ok(crate::tui::Event::Activity(note)) => {
                assert_eq!(note, "Still waiting for the model…")
            }
            other => panic!("kind activity must become Event::Activity, got {other:?}"),
        }
        match rx.try_recv() {
            Ok(crate::tui::Event::Message(note)) => assert_eq!(note, "LLM API retry in 3000ms"),
            other => panic!("kind lifecycle must become Event::Message, got {other:?}"),
        }
    }

    /// Counts which provider entry point the agent loop used.
    struct PathProvider {
        plain: Arc<std::sync::atomic::AtomicUsize>,
        streamed: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl hermes_core::LlmProvider for PathProvider {
        async fn chat_completion(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[hermes_core::ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            self.plain.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(hermes_core::LlmResponse {
                message: hermes_core::Message::assistant("plain answer"),
                usage: None,
                model: "test".into(),
                finish_reason: Some("stop".into()),
            })
        }

        fn chat_completion_stream(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[hermes_core::ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> futures::stream::BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>>
        {
            use futures::StreamExt;
            self.streamed
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            futures::stream::iter(vec![Ok(hermes_core::StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: Some("streamed answer".into()),
                    tool_calls: None,
                    extra: None,
                }),
                finish_reason: Some("stop".into()),
                usage: None,
            })])
            .boxed()
        }
    }

    /// An app whose agent talks to a [`PathProvider`]; returns the call counters. It saves its
    /// sessions under `home`: the caller holds a `TempDir`, so nothing stays in the temp dir.
    fn path_app(
        streaming_enabled: bool,
        stream_handle: Option<StreamHandle>,
        home: &std::path::Path,
    ) -> (
        App,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let plain = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let streamed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let provider = Arc::new(PathProvider {
            plain: plain.clone(),
            streamed: streamed.clone(),
        });
        let agent = Arc::new(AgentLoop::new(
            hermes_agent::agent_loop::AgentConfig::default(),
            Arc::new(hermes_agent::agent_loop::ToolRegistry::new()),
            provider.clone(),
        ));
        let mut config = GatewayConfig::default();
        config.streaming.enabled = streaming_enabled;
        let app = App {
            config: Arc::new(config),
            orchestrator: Arc::new(SubAgentOrchestrator::from_parent(
                &agent,
                std::env::temp_dir(),
            )),
            agent,
            tool_registry: Arc::new(ToolRegistry::new()),
            messages: vec![hermes_core::Message::user("hello")],
            goal: None,
            session_id: "test-session".to_string(),
            running: true,
            current_model: "test-model".to_string(),
            current_personality: None,
            input_history: Vec::new(),
            history_index: 0,
            interrupt_controller: InterruptController::new(),
            stream_handle,
            said: None,
            sessions_dir: home.join("sessions"),
            autosave_warned: false,
            session_stamp: None,
            undone: Default::default(),
            title: None,
            mcp_pending: None,
            active_plan: None,
            last_turn_finished: false,
            last_turn_handed_over: false,
        };
        (app, plain, streamed)
    }

    #[tokio::test]
    async fn tui_turn_streams_even_when_streaming_is_disabled_in_config() {
        use std::sync::atomic::Ordering::SeqCst;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let home = tempfile::tempdir().unwrap();
        let (mut app, plain, streamed) = path_app(false, Some(tx.into()), home.path());
        app.run_agent().await.unwrap();
        assert_eq!(streamed.load(SeqCst), 1, "the TUI must call run_stream");
        assert_eq!(plain.load(SeqCst), 0, "the TUI must not call run");
    }

    #[tokio::test]
    async fn a_test_app_turn_leaves_no_session_folder_in_the_shared_temp_dir() {
        let home = tempfile::tempdir().unwrap();
        let (mut app, _, _) = path_app(false, None, home.path());
        app.run_agent().await.unwrap();
        assert!(
            std::fs::read_dir(&app.sessions_dir).is_ok(),
            "the turn saves into the held folder"
        );
        let shared =
            std::env::temp_dir().join(format!("hermes-app-test-sessions-{}", std::process::id()));
        assert!(!shared.exists(), "{} was left behind", shared.display());
    }

    #[tokio::test]
    async fn plain_repl_turn_keeps_the_plain_path() {
        use std::sync::atomic::Ordering::SeqCst;
        // No TUI sink (`chat -q`, plain REPL): `run_stream` without a callback
        // falls back to `run`, with either value of the setting.
        let home = tempfile::tempdir().unwrap();
        for streaming_enabled in [false, true] {
            let (mut app, plain, streamed) = path_app(streaming_enabled, None, home.path());
            app.run_agent().await.unwrap();
            assert_eq!((plain.load(SeqCst), streamed.load(SeqCst)), (1, 0));
        }
    }

    #[tokio::test]
    async fn a_turn_saves_the_whole_chat_and_leaves_no_temp_file() {
        let home = tempfile::tempdir().unwrap();
        let (mut app, _, _) = path_app(false, None, home.path());
        app.goal_command("ship it");
        assert!(app.goal.is_some(), "the test needs a goal");
        app.run_agent().await.unwrap();

        let names: Vec<String> = std::fs::read_dir(&app.sessions_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["test-session.json"], "no temp file may stay behind");
        let saved: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(app.sessions_dir.join("test-session.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(saved["messages"].as_array().unwrap().len(), 2);
        assert_eq!(saved["messages"][1]["content"], "plain answer");
        assert_eq!(saved["goal"]["objective"], "ship it");
        assert_eq!(saved["session_info"]["session_id"], "test-session");
    }

    #[tokio::test]
    async fn a_failed_turn_still_saves_the_user_message() {
        let home = tempfile::tempdir().unwrap();
        // The stub provider of `App::new` fails every request.
        let (mut app, _, _) = path_app(false, None, home.path());
        app.agent = Arc::new(AgentLoop::new(
            hermes_agent::agent_loop::AgentConfig::default(),
            Arc::new(hermes_agent::agent_loop::ToolRegistry::new()),
            Arc::new(hermes_agent::agent_builder::StubProvider {
                model: "test".to_string(),
            }),
        ));
        assert!(app.run_agent().await.is_err());

        let saved: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(app.sessions_dir.join("test-session.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(saved["messages"][0]["content"], "hello");
    }

    #[tokio::test]
    async fn a_failed_autosave_does_not_fail_the_turn_and_warns_once() {
        let home = tempfile::tempdir().unwrap();
        // A file where the folder should be: the save cannot succeed.
        let blocker = home.path().join("sessions");
        std::fs::write(&blocker, "not a folder").unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (mut app, _, _) = path_app(false, Some(tx.into()), home.path());
        app.sessions_dir = blocker;
        app.run_agent().await.unwrap();
        app.run_agent().await.unwrap();

        let mut warnings = 0;
        while let Ok(event) = rx.try_recv() {
            if matches!(&event, crate::tui::Event::Message(text) if text.contains("autosave")) {
                warnings += 1;
            }
        }
        assert_eq!(warnings, 1, "the user hears about a failing autosave once");
    }

    /// A provider whose first request answers and every later one never
    /// does: the later one is the goal judge.
    struct SilentJudgeProvider {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        hang_from: usize,
    }

    #[async_trait::async_trait]
    impl hermes_core::LlmProvider for SilentJudgeProvider {
        async fn chat_completion(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[hermes_core::ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if call >= self.hang_from {
                std::future::pending::<()>().await;
            }
            Ok(hermes_core::LlmResponse {
                message: hermes_core::Message::assistant("work done"),
                usage: None,
                model: "test".into(),
                finish_reason: Some("stop".into()),
            })
        }

        fn chat_completion_stream(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[hermes_core::ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> futures::stream::BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>>
        {
            use futures::StreamExt;
            futures::stream::pending().boxed()
        }
    }

    /// An app with an active goal whose provider stops answering from request
    /// number `hang_from` (0 = the turn itself hangs, 1 = the judge hangs). It saves its sessions
    /// under `home`, which the caller holds as a `TempDir`.
    fn goal_app_with_silent_provider(hang_from: usize, home: &std::path::Path) -> App {
        let (mut app, _, _) = path_app(false, None, home);
        let provider = Arc::new(SilentJudgeProvider {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            hang_from,
        });
        app.agent = Arc::new(AgentLoop::new(
            hermes_agent::agent_loop::AgentConfig::default(),
            Arc::new(hermes_agent::agent_loop::ToolRegistry::new()),
            provider,
        ));
        // The app must watch the controller the agent watches, like `App::new` wires it.
        app.interrupt_controller = app.agent.interrupt.clone();
        app.goal_command("ship it");
        assert!(app.goal.as_ref().is_some_and(Goal::is_active));
        app
    }

    /// Run a turn that gets `interrupt` after 50 ms. The 10 s only guard against a hang.
    async fn run_agent_interrupted(app: &mut App, interrupt: fn(&InterruptController)) {
        let controller = app.interrupt_controller.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            interrupt(&controller);
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), app.run_agent())
            .await
            .expect("the turn must end after the interrupt")
            .expect("an interrupted turn is not an error");
    }

    fn goal_is_paused_as_interrupted(app: &App) -> bool {
        app.goal
            .as_ref()
            .is_some_and(|goal| !goal.is_active() && goal.summary().contains("Interrupted"))
    }

    /// A provider that thinks and never answers.
    struct ThoughtOnlyProvider;

    #[async_trait::async_trait]
    impl hermes_core::LlmProvider for ThoughtOnlyProvider {
        async fn chat_completion(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[hermes_core::ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            let mut message = hermes_core::Message::assistant("");
            message.reasoning_content = Some("let me think".into());
            Ok(hermes_core::LlmResponse {
                message,
                usage: None,
                model: "test".into(),
                finish_reason: Some("stop".into()),
            })
        }

        fn chat_completion_stream(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[hermes_core::ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> futures::stream::BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>>
        {
            use futures::StreamExt;
            futures::stream::empty().boxed()
        }
    }

    #[tokio::test]
    async fn a_turn_without_an_answer_pauses_the_goal_with_its_reason() {
        let home = tempfile::tempdir().unwrap();
        let mut app = goal_app_with_silent_provider(1, home.path());
        app.agent = Arc::new(AgentLoop::new(
            hermes_agent::agent_loop::AgentConfig::default(),
            Arc::new(hermes_agent::agent_loop::ToolRegistry::new()),
            Arc::new(ThoughtOnlyProvider),
        ));
        app.interrupt_controller = app.agent.interrupt.clone();
        app.run_agent().await.expect("the turn ends");
        let summary = app.goal.as_ref().expect("goal").summary();
        assert!(summary.contains("only reasoning"), "{summary}");
    }

    #[tokio::test]
    async fn ctrl_c_during_the_goal_judge_ends_the_turn_and_pauses_the_goal() {
        let home = tempfile::tempdir().unwrap();
        let mut app = goal_app_with_silent_provider(1, home.path());
        run_agent_interrupted(&mut app, |controller| controller.interrupt(None)).await;
        assert!(goal_is_paused_as_interrupted(&app));
        assert!(!app.interrupt_controller.is_interrupted());
    }

    #[tokio::test]
    async fn ctrl_enter_during_the_goal_judge_ends_the_turn_and_keeps_the_goal() {
        let home = tempfile::tempdir().unwrap();
        let mut app = goal_app_with_silent_provider(1, home.path());
        run_agent_interrupted(&mut app, |controller| controller.interrupt_for_next_input()).await;
        assert!(
            app.goal.as_ref().unwrap().is_active(),
            "the queued text runs, then the goal goes on"
        );
        assert!(!app.interrupt_controller.is_interrupted());
        assert!(
            !app.interrupt_controller.take_hand_over(),
            "the mark is spent"
        );
    }

    #[tokio::test]
    async fn ctrl_c_during_a_turn_pauses_the_goal_and_keeps_the_history() {
        let home = tempfile::tempdir().unwrap();
        let mut app = goal_app_with_silent_provider(0, home.path());
        app.messages = vec![
            hermes_core::Message::user("first"),
            hermes_core::Message::assistant("answer"),
            hermes_core::Message::user("second"),
        ];
        run_agent_interrupted(&mut app, |controller| controller.interrupt(None)).await;
        assert!(goal_is_paused_as_interrupted(&app));
        let texts: Vec<_> = app
            .messages
            .iter()
            .map(|message| message.content.as_deref().unwrap_or_default())
            .collect();
        assert_eq!(
            texts,
            ["first", "answer", "second"],
            "the partial history stays"
        );
    }

    #[tokio::test]
    async fn ctrl_enter_during_a_turn_keeps_the_goal_and_the_history_and_leaves_no_mark() {
        let home = tempfile::tempdir().unwrap();
        let mut app = goal_app_with_silent_provider(0, home.path());
        run_agent_interrupted(&mut app, |controller| controller.interrupt_for_next_input()).await;
        assert!(app.goal.as_ref().unwrap().is_active());
        assert_eq!(app.messages.len(), 1, "the partial history stays");
        assert!(!app.interrupt_controller.take_hand_over());
    }

    #[tokio::test]
    async fn a_hand_over_mark_left_by_a_finished_turn_does_not_leak_into_the_next_turn() {
        let home = tempfile::tempdir().unwrap();
        let mut app = goal_app_with_silent_provider(1, home.path());
        // Ctrl+Enter arrives after the turn already ended: the mark is stale.
        app.interrupt_controller.interrupt_for_next_input();
        // The next turn answers, its judge hangs; Ctrl+C there must pause the goal.
        run_agent_interrupted(&mut app, |controller| controller.interrupt(None)).await;
        assert!(goal_is_paused_as_interrupted(&app));
    }
}
