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
    let skills_dir = FileSkillStore::dir_in(config.home_dir.as_deref());
    let skills = SkillManager::new(Arc::new(FileSkillStore::new(skills_dir)));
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

    /// The state of the process before a `/restart`; the TUI loop takes it once.
    pub(crate) restored: Option<crate::restart::Saved>,

    /// The goal while a planning turn runs without it; the session file still keeps it.
    pub(crate) goal_set_aside: Option<Goal>,

    /// The process that replaces this one at the exit; set by `/restart`.
    pub restart: Option<crate::restart::Request>,

    /// The texts that wait in the input queue of the TUI when `/restart` runs.
    pub(crate) restart_queue: Vec<String>,

    /// The flags of the start; the new process of `/restart` gets them again.
    pub(crate) cli: Option<Cli>,

    /// Pictures of the `/goal` line that no message has carried yet: they go with the first
    /// message of the goal only, never again with a repeated objective.
    pub(crate) goal_pictures: Vec<hermes_core::ImageAttachment>,

    /// Plan file the user approved or loaded with `/plan`; saved with the session.
    pub(crate) active_plan: Option<crate::plan::ActivePlan>,

    /// Whether the last `run_agent` ended naturally without an interrupt.
    /// `/plan` and `/sync` save nothing from a turn that did not finish.
    pub(crate) last_turn_finished: bool,

    /// Whether the last `run_agent` ended on a Ctrl+Enter hand-over. The turn consumes the
    /// mark of the interrupt controller, so `/plan` and `/sync` read it here: they must not
    /// pause the goal then.
    pub(crate) last_turn_handed_over: bool,
    /// Honor commands of the owner: the typed-input mark and the answer that has a verdict.
    pub(crate) honor_ui: crate::honor_ui::HonorUi,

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
        let skills_dir = FileSkillStore::dir_in(config.home_dir.as_deref());
        let skill_store = Arc::new(FileSkillStore::new(skills_dir));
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
            restored: None,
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
            honor_ui: Default::default(),
            goal_set_aside: None,
            restart: None,
            restart_queue: Vec::new(),
            cli: Some(cli),
            goal_pictures: Vec::new(),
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
            restored: None,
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
            honor_ui: Default::default(),
            goal_set_aside: None,
            restart: None,
            restart_queue: Vec::new(),
            cli: None,
            goal_pictures: Vec::new(),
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
        self.wake_on_finished_children();
    }

    /// Wake the main loop of the TUI when a background child ends. Without a TUI nobody
    /// starts a turn for the result, so the model is not told that it comes by itself.
    fn wake_on_finished_children(&self) {
        if let Some(handle) = self.stream_handle.clone() {
            self.orchestrator
                .set_finished_handler(Arc::new(move |_| handle.send_child_finished()));
        }
    }

    /// The results of the background children that ended since the last call, as one message
    /// for the model.
    pub(crate) fn take_child_report(&self) -> Option<String> {
        let finished = self.orchestrator.registry().take_finished();
        let texts: Vec<String> = finished
            .iter()
            .map(crate::gateway_runtime::finished_message)
            .collect();
        (!texts.is_empty()).then(|| texts.join("\n\n"))
    }

    /// Run one turn on a report of [`Self::take_child_report`]. The text comes from a child,
    /// not from the user: no command, shell line or `@` reference in it is expanded.
    pub(crate) async fn run_child_report(&mut self, report: String) -> Result<(), AgentError> {
        self.messages.push(hermes_core::Message::user(report));
        self.run_own_turn().await
    }

    /// A turn on a text that the user did not type: a declined one does not go to the composer.
    async fn run_own_turn(&mut self) -> Result<(), AgentError> {
        let result = self.run_agent().await;
        if result.is_err() {
            self.undone.draft = None;
        }
        result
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

    /// Handle a line that the owner typed in the terminal. Only this entry makes the owner
    /// proof; a queued text, a goal step, a stored message or a command file never does.
    pub async fn handle_owner_input(&mut self, input: &str) -> Result<(), AgentError> {
        self.honor_ui.owner_input = true;
        self.honor_ui.ban_text = true;
        let result = self.handle_input(input).await;
        self.honor_ui.owner_input = false;
        self.honor_ui.ban_text = false;
        result
    }

    /// Handle a text that the terminal read from the topic store. It can only take honor
    /// (a ban), it never gives the proof of the owner.
    pub async fn handle_topic_input(&mut self, input: &str) -> Result<(), AgentError> {
        self.honor_ui.ban_text = true;
        let result = self.handle_input(input).await;
        self.honor_ui.ban_text = false;
        result
    }

    /// Run the agent for a turn. The proof of the owner ends here (a model turn is never the
    /// owner's command line); `ban_text` says whether the user message may cost a ban.
    async fn run_agent_for_message(&mut self, ban_text: bool) -> Result<(), AgentError> {
        self.honor_ui.owner_input = false;
        self.honor_ui.ban_text = false;
        self.honor_ui.ban_next = ban_text;
        let result = self.run_agent().await;
        self.honor_ui.ban_next = false;
        self.agent.set_owner_typed(false);
        result
    }

    /// The proof of the owner for the line that is handled now, `None` on every other path.
    pub(crate) fn owner_proof(&self) -> Option<hermes_agent::honor_rules::OwnerProof> {
        if !self.honor_ui.owner_input {
            return None;
        }
        hermes_agent::honor_rules::OwnerProof::from_owner_input(if self.honor_ui.chat {
            hermes_agent::honor_rules::OwnerChannel::Chat
        } else {
            hermes_agent::honor_rules::OwnerChannel::Terminal
        })
    }

    /// The honor mark for the indicator: read once after a turn, not per frame.
    pub(crate) fn honor_mark(&self) -> Option<crate::tui::HonorMark> {
        if !self.config.honor.enabled {
            return None;
        }
        self.agent
            .honor_marks()
            .map(|(session, long_term)| crate::tui::HonorMark { session, long_term })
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
            let reply_failed = serde_json::from_str::<serde_json::Value>(&reply)
                .ok()
                .is_some_and(|value| value.get("error").is_some());
            let text = serde_json::from_str::<serde_json::Value>(&reply)
                .ok()
                .and_then(|value| {
                    let text = value.get("result").or_else(|| value.get("error"))?;
                    text.as_str().map(str::to_owned)
                })
                .unwrap_or(reply);
            self.output(&format!("$ {command}\n{}", text.trim_end()));
            // A check that the owner ran himself can earn honor for the agent.
            if let Some(proof) = self.owner_proof() {
                let failed = reply_failed
                    || text
                        .trim_end()
                        .lines()
                        .last()
                        .is_some_and(|line| line.starts_with("[exit code:"));
                if let Some(gain) = self.agent.honor_owner_check(&proof, command, &text, failed) {
                    if gain != 0 {
                        let line = crate::i18n::active_text(
                            "honor.check",
                            &[&crate::honor_ui::signed(gain)],
                        );
                        self.output(&line);
                    }
                }
            }
        } else if let Some(prompt) = crate::extra_commands::custom_prompt(self, trimmed) {
            // A command file of the user: its text is the message.
            self.messages.push(hermes_core::Message::user(prompt));
            self.run_agent_for_message(false).await?;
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
                    if let Some((question, right)) = self.honor_ui.quiz.take() {
                        self.messages.push(hermes_core::Message::user(&question));
                        self.run_agent_for_message(false).await?;
                        self.output(&crate::i18n::active_text("study.right", &[&right]));
                    } else {
                        let task = trimmed[cmd.len()..].trim();
                        self.messages.push(hermes_core::Message::user(task));
                        self.run_agent_for_message(false).await?;
                    }
                }
                _ => {}
            }
        } else {
            // Regular user message; known picture markers of the draft become attached pictures.
            let (text, pictures) = crate::tui::images::split_pictures(trimmed);
            let mut message = hermes_core::Message::user(text);
            message.images = pictures;
            self.messages.push(message);
            let ban_text = self.honor_ui.ban_text;
            self.run_agent_for_message(ban_text).await?;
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
        self.orchestrator.registry().leave_chat();
        self.agent.urgent().start_chat();
        self.rebuild_agent();
        self.messages.clear();
        self.input_history.clear();
        self.history_index = 0;
        self.agent.clear_pending_steer();
    }

    /// Reset the current session (clear messages but keep session ID).
    pub fn reset_session(&mut self) {
        self.orchestrator.registry().leave_chat();
        self.agent.urgent().start_chat();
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
        self.undone.draft = removed[0]
            .content
            .as_deref()
            .map(|text| crate::tui::images::restore_chips(text, &removed[0].images));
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
        let before = self
            .config
            .effective_reasoning_effort(&self.current_model)
            .map(|e| e.to_string());
        self.current_model = provider_model.to_string();
        self.rebuild_agent();
        // A model with another effort limit changes the effort that is sent.
        let after = self
            .config
            .effective_reasoning_effort(&self.current_model)
            .map(|e| e.to_string());
        if before != after {
            self.agent.honor_effort_changed(
                before.as_deref(),
                after.as_deref(),
                hermes_agent::honor_store::EffortChangeReason::ModelLimit,
            );
        }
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
        let before = self
            .config
            .effective_reasoning_effort(&self.current_model)
            .map(|e| e.to_string());
        Arc::make_mut(&mut self.config)
            .reasoning_overrides
            .insert(self.current_model.clone(), level.clone());
        self.rebuild_agent();
        self.agent.honor_effort_changed(
            before.as_deref(),
            Some(level.as_str()),
            hermes_agent::honor_store::EffortChangeReason::OwnerChoice,
        );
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

    pub(crate) fn rebuild_agent(&mut self) {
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
        // The mode of the window watch belongs to the chat, not to the loop: a new loop of the
        // same chat keeps it.
        agent_inner.set_urgent(self.agent.urgent().clone());
        let hermes_home = hermes_home_dir();
        // The children of the old loop work on: `/stop` and `subagents` must still reach them.
        let orchestrator = Arc::new(
            SubAgentOrchestrator::from_parent(&agent_inner, hermes_home)
                .with_registry(self.orchestrator.registry().clone())
                .reading_results_later(),
        );
        self.orchestrator = orchestrator.clone();
        self.agent = Arc::new(agent_inner.with_sub_agent_orchestrator(orchestrator));
        self.wake_on_finished_children();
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
        // A goal that honor paused goes on only by the owner: his proof resumes it.
        if args.trim() == "resume" && self.agent.honor_goal_paused() {
            let allowed = self
                .owner_proof()
                .is_some_and(|proof| self.agent.honor_owner_resumes_goal(&proof));
            if !allowed {
                let text = crate::i18n::active_text("honor.refused", &[]);
                self.output(&text);
                return;
            }
        }
        let limit = self.goal_limit();
        // A picture chip of the line is no text: the objective keeps `[Image #N]` and the
        // picture waits for the first message of the goal.
        let (args, pictures) = crate::tui::images::split_pictures(args);
        if !pictures.is_empty() {
            self.goal_pictures = pictures;
        }
        let args = args.as_str();
        let (mut status, starts) = goal::command_starting(&mut self.goal, args, limit);
        // While the window holds the terminal, a new goal or a resume pauses at once.
        if starts && self.agent.urgent().holds(chrono::Utc::now().timestamp()) {
            let reason = crate::i18n::active_text("urgent.goalPaused", &[]);
            self.pause_goal(&reason);
            status = format!("{}\n{reason}", status.trim_end());
        }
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

    /// How many background children the active goal waits for. 0 without an active goal.
    pub(crate) fn goal_waits_for_children(&self) -> usize {
        match &self.goal {
            Some(goal) if goal.is_active() => self.orchestrator.registry().untold_count(),
            _ => 0,
        }
    }

    /// Whether an idle app has a turn to run without the user: the result of a child, or the
    /// next step of the goal. The goal goes on only with an empty composer and with no child
    /// at work for it.
    pub(crate) fn has_own_turn(&self, composer_empty: bool) -> bool {
        self.orchestrator.registry().has_finished()
            || (composer_empty
                && self.goal.as_ref().is_some_and(goal::Goal::is_active)
                && self.goal_waits_for_children() == 0)
    }

    /// The goal as the status area shows it.
    pub(crate) fn goal_row(&self) -> Option<goal::GoalRow> {
        let mut row = self.goal.as_ref()?.row();
        let waiting = self.goal_waits_for_children();
        if waiting > 0 {
            row.notice = Some(crate::i18n::active_text(
                "status.goalWaitsForAgents",
                &[&waiting.to_string()],
            ));
        }
        Some(row)
    }

    /// The message that goes on with the goal. The pictures of the `/goal` line go with the
    /// first one only.
    pub(crate) fn goal_message(&mut self) -> Option<hermes_core::Message> {
        let goal = self.goal.as_ref().filter(|goal| goal.is_active())?;
        let mut message = hermes_core::Message::user(goal.next_prompt());
        message.images = std::mem::take(&mut self.goal_pictures);
        Some(message)
    }

    pub(crate) async fn continue_goal(&mut self) -> Result<(), AgentError> {
        if let Some(message) = self.goal_message() {
            self.messages.push(message);
            self.run_own_turn().await?;
        }
        Ok(())
    }

    /// Run the agent on the current message history.
    ///
    /// Sends all messages to the agent loop and appends the result.
    /// Checks the interrupt controller before running and clears it after.
    pub(crate) async fn run_agent(&mut self) -> Result<(), AgentError> {
        // A turn is never the typed line of the owner, whatever command started it.
        self.honor_ui.owner_input = false;
        self.interrupt_controller.clear_interrupt();
        // A Ctrl+Enter mark of an earlier turn must not decide about this goal.
        let _ = self.interrupt_controller.take_hand_over();
        self.last_turn_finished = false;
        self.last_turn_handed_over = false;
        let children_before = self.orchestrator.registry().started_count();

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
        let agent = self.agent.clone();
        // The mark of a typed message goes to the agent that runs; it is used once.
        agent.set_owner_typed(std::mem::take(&mut self.honor_ui.ban_next));
        let mut steps = agent.watch_history();
        // The TUI always streams (live reasoning and text); `streaming.enabled`
        // stays a setting of the gateways.
        let streamed = self.stream_handle.is_some() || self.config.streaming.enabled;
        let stream_handle = self.stream_handle.clone();
        let turn = async {
            if streamed {
                let stream_cb: Option<Box<dyn Fn(hermes_core::StreamChunk) + Send + Sync>> =
                    stream_handle.map(|h| {
                        Box::new(move |chunk: hermes_core::StreamChunk| {
                            h.send_chunk(chunk);
                        })
                            as Box<dyn Fn(hermes_core::StreamChunk) + Send + Sync>
                    });
                agent.run_stream(messages, None, stream_cb).await
            } else {
                agent.run(messages, None).await
            }
        };
        tokio::pin!(turn);
        // The chat is saved after each step: a failed request, a crash or a kill loses only
        // the step that was running.
        let result = loop {
            tokio::select! {
                biased;
                result = &mut turn => break result,
                Ok(()) = steps.changed() => {
                    self.take_finished_steps(&mut steps);
                    crate::commands::autosave_session(self);
                }
            }
        };
        if result.is_err() && steps.has_changed().unwrap_or(false) {
            self.take_finished_steps(&mut steps);
        }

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
                } else if self.goal_waits_for_children() > 0 {
                    // The work goes on in the children: there is nothing to judge yet.
                    let started = self.orchestrator.registry().started_count() > children_before;
                    if let Some(goal) = self.goal.as_mut().filter(|_| started) {
                        goal.spend_turn();
                    }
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
                if matches!(e, AgentError::Refused { .. }) {
                    self.pause_goal(&e.to_string());
                    self.drop_declined_turn();
                } else {
                    self.pause_goal("Agent request failed");
                }
                if let Some(handle) = &self.stream_handle {
                    handle.send_done();
                }
                // The user's message and the finished steps stay although the request failed.
                crate::commands::autosave_session(self);
                return Err(e);
            }
        }

        crate::commands::autosave_session(self);
        Ok(())
    }

    /// A chat that still holds a declined text is declined again, so the text leaves the chat.
    /// `/redo` puts it back. A turn with finished steps stays: its work must not be lost.
    fn drop_declined_turn(&mut self) {
        let has_steps = self
            .messages
            .last()
            .is_some_and(|m| m.role != hermes_core::MessageRole::User);
        let key = if !has_steps && self.undo_last() {
            "session.declinedTurnRemoved"
        } else {
            "session.declinedTurnKept"
        };
        self.output(&crate::i18n::active_text(key, &[]));
    }

    fn take_finished_steps(
        &mut self,
        steps: &mut tokio::sync::watch::Receiver<Vec<hermes_core::Message>>,
    ) {
        let history = steps.borrow_and_update().clone();
        self.messages = strip_leading_system_messages(history);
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
pub(crate) mod tests {
    use super::*;

    /// `-C DIR` sets `home_dir`: the skills of that folder are used.
    #[tokio::test]
    async fn a_skill_comes_from_the_configured_home() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("skills/only-in-this-home");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: only-in-this-home\ndescription: Test\n---\nThe body of the skill.",
        )
        .unwrap();
        let mut config = GatewayConfig {
            home_dir: Some(home.path().display().to_string()),
            ..Default::default()
        };

        preload_skills(&mut config, &["only-in-this-home".to_string()])
            .await
            .unwrap();

        let prompt = config.system_prompt.unwrap();
        assert!(prompt.contains("The body of the skill."), "{prompt}");
    }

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
            restored: None,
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
            honor_ui: Default::default(),
            goal_set_aside: None,
            restart: None,
            restart_queue: Vec::new(),
            cli: None,
            goal_pictures: Vec::new(),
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
            restored: None,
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
            honor_ui: Default::default(),
            goal_set_aside: None,
            restart: None,
            restart_queue: Vec::new(),
            cli: None,
            goal_pictures: Vec::new(),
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
    async fn a_goal_with_a_chip_sends_the_picture_with_the_first_message_only() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let image = hermes_core::ImageAttachment {
            path: "/images/aaaa.png".into(),
            media_type: "image/png".into(),
        };
        let marker = crate::tui::images::register_attachment(&image);
        let (mut app, _, _) = path_app(false, None, home.path());
        app.goal_command(&format!("ship {marker} now"));
        let target = app.goal.as_ref().unwrap().next_prompt();
        assert!(!target.contains('\u{27E6}'), "{target}");
        let first = app.goal_message().expect("the goal is active");
        assert_eq!(first.images.len(), 1);
        assert!(!first.content.as_deref().unwrap().contains('\u{27E6}'));
        let second = app.goal_message().expect("the goal is active");
        assert!(second.images.is_empty());
    }

    /// While the window holds the terminal, a new goal and a resume pause at once and say why.
    #[tokio::test]
    async fn a_goal_waits_while_the_window_holds_the_terminal() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let (mut app, _, _) = path_app(false, None, home.path());
        let urgent = app.agent.urgent().clone();
        urgent.enter(
            home.path().join("plan.md"),
            chrono::Utc::now().timestamp() + 3600,
        );
        let reason = crate::i18n::active_text("urgent.goalPaused", &[]);
        app.goal_command("ship it");
        let goal = app.goal.as_ref().expect("the goal is kept");
        assert!(!goal.is_active(), "a new goal waits for the reset");
        assert!(goal.summary().contains(&reason), "{}", goal.summary());
        app.goal_command("resume");
        assert!(
            !app.goal.as_ref().unwrap().is_active(),
            "a resume waits too"
        );
        // The reset ends the hold: the same command wakes the goal.
        assert!(urgent.end_if_reset(i64::MAX));
        app.goal_command("resume");
        assert!(app.goal.as_ref().unwrap().is_active());
    }

    #[tokio::test]
    async fn a_rebuilt_agent_keeps_the_urgent_mode() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let (mut app, _, _) = path_app(false, None, home.path());
        let before = app.agent.urgent().clone();
        before.enter(home.path().join("docs/plans/p.md"), 4_000_000_000);
        app.rebuild_agent();
        assert!(Arc::ptr_eq(&before, app.agent.urgent()));
        assert!(app.agent.urgent().is_stopped());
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

    /// Finishes `steps` tool calls, then declines every request.
    struct DecliningProvider {
        steps: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl hermes_core::LlmProvider for DecliningProvider {
        async fn chat_completion(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[hermes_core::ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            use std::sync::atomic::Ordering::SeqCst;
            if self
                .steps
                .try_update(SeqCst, SeqCst, |left| left.checked_sub(1))
                .is_err()
            {
                return Err(AgentError::Refused {
                    model: "test".into(),
                    category: Some("cyber".into()),
                    explanation: None,
                    request_id: None,
                });
            }
            let call = hermes_core::ToolCall {
                id: "c1".into(),
                function: hermes_core::FunctionCall {
                    name: "lookup".into(),
                    arguments: "{}".into(),
                },
            };
            Ok(hermes_core::LlmResponse {
                message: hermes_core::Message::assistant_with_tool_calls(None, vec![call]),
                usage: None,
                model: "test".into(),
                finish_reason: Some("tool_calls".into()),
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
            unreachable!("the test runs without a TUI")
        }
    }

    /// An app with one answered exchange and an active goal; its model finishes `steps` tool
    /// calls and declines the request after them.
    fn declining_app(home: &std::path::Path, steps: usize) -> App {
        let (mut app, _, _) = path_app(false, None, home);
        app.messages = vec![
            hermes_core::Message::user("hello"),
            hermes_core::Message::assistant("hi"),
        ];
        app.goal_command("ship it");
        let mut tools = hermes_agent::agent_loop::ToolRegistry::new();
        tools.register(
            "lookup",
            hermes_core::ToolSchema::new(
                "lookup",
                "Look up",
                hermes_core::JsonSchema::new("object"),
            ),
            Arc::new(|_args| Ok("found it".to_string())),
        );
        app.agent = Arc::new(AgentLoop::new(
            hermes_agent::agent_loop::AgentConfig::default(),
            Arc::new(tools),
            Arc::new(DecliningProvider {
                steps: steps.into(),
            }),
        ));
        app
    }

    #[test]
    fn undo_gives_the_chips_back_with_their_pictures() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let (mut app, _, _) = path_app(false, None, home.path());
        let image = hermes_core::ImageAttachment {
            path: "/images/cccc.png".into(),
            media_type: "image/png".into(),
        };
        let marker = crate::tui::images::register_attachment(&image);
        let (text, pictures) = crate::tui::images::split_pictures(&format!("look {marker} here"));
        let mut message = hermes_core::Message::user(text);
        message.images = pictures;
        app.messages = vec![message];
        assert!(app.undo_last());
        let draft = app.undone.draft.take().unwrap();
        assert_eq!(draft, format!("look {marker} here"));
        assert_eq!(crate::tui::images::split_pictures(&draft).1, vec![image]);
    }

    #[tokio::test]
    async fn a_declined_turn_pauses_the_goal_and_gives_the_text_back() {
        let home = tempfile::tempdir().unwrap();
        let mut app = declining_app(home.path(), 0);
        let error = app.handle_input("next step").await.unwrap_err();
        assert!(matches!(error, AgentError::Refused { .. }), "{error}");

        assert!(!app.goal.as_ref().unwrap().is_active());
        let notice = app.goal_row().unwrap().notice.unwrap_or_default();
        assert!(notice.contains("cyber"), "{notice}");
        assert_eq!(app.messages.len(), 2, "the declined text left the chat");
        assert_eq!(app.undone.draft.as_deref(), Some("next step"));
        assert!(app.redo_last(), "/redo puts the text back");
    }

    #[tokio::test]
    async fn a_declined_turn_that_the_user_did_not_type_gives_no_text_back() {
        let home = tempfile::tempdir().unwrap();
        let mut app = declining_app(home.path(), 0);
        assert!(app.continue_goal().await.is_err());
        assert_eq!((app.messages.len(), app.undone.draft.take()), (2, None));
        assert!(app.run_child_report("child report".into()).await.is_err());
        assert_eq!((app.messages.len(), app.undone.draft.take()), (2, None));
        assert!(app.redo_last(), "the report is not lost");
        assert_eq!(app.messages[2].content.as_deref(), Some("child report"));
    }

    #[tokio::test]
    async fn a_declined_turn_keeps_its_finished_steps() {
        let home = tempfile::tempdir().unwrap();
        let mut app = declining_app(home.path(), 1);
        assert!(app.handle_input("next step").await.is_err());
        let last = app.messages.last().unwrap().content.as_deref();
        assert_eq!((app.messages.len(), last), (5, Some("found it")));
        assert_eq!(app.undone.draft, None);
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

    /// Asks for one tool call, then notes what the saved chat holds and refuses the request.
    struct OneStepProvider {
        saved_chat: std::path::PathBuf,
        saved_during_the_turn: Arc<std::sync::Mutex<String>>,
        requests: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl hermes_core::LlmProvider for OneStepProvider {
        async fn chat_completion(
            &self,
            _messages: &[hermes_core::Message],
            _tools: &[hermes_core::ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            use std::sync::atomic::Ordering::SeqCst;
            if self.requests.fetch_add(1, SeqCst) > 0 {
                // A real request waits for the network: the app gets its turn here.
                tokio::task::yield_now().await;
                *self.saved_during_the_turn.lock().unwrap() =
                    std::fs::read_to_string(&self.saved_chat).unwrap_or_default();
                return Err(AgentError::LlmApi("401 unauthorized".into()));
            }
            let call = hermes_core::ToolCall {
                id: "c1".into(),
                function: hermes_core::FunctionCall {
                    name: "lookup".into(),
                    arguments: "{}".into(),
                },
            };
            Ok(hermes_core::LlmResponse {
                message: hermes_core::Message::assistant_with_tool_calls(None, vec![call]),
                usage: None,
                model: "test".into(),
                finish_reason: Some("tool_calls".into()),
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
            unreachable!("the test runs without a TUI")
        }
    }

    #[tokio::test]
    async fn a_failed_turn_keeps_its_finished_steps_and_saves_them_while_it_runs() {
        let home = tempfile::tempdir().unwrap();
        let (mut app, _, _) = path_app(false, None, home.path());
        let saved_chat = app.sessions_dir.join("test-session.json");
        let saved_during_the_turn = Arc::new(std::sync::Mutex::new(String::new()));
        let mut tools = hermes_agent::agent_loop::ToolRegistry::new();
        tools.register(
            "lookup",
            hermes_core::ToolSchema::new(
                "lookup",
                "Look up",
                hermes_core::JsonSchema::new("object"),
            ),
            Arc::new(|_args| Ok("found it".to_string())),
        );
        app.agent = Arc::new(AgentLoop::new(
            hermes_agent::agent_loop::AgentConfig::default(),
            Arc::new(tools),
            Arc::new(OneStepProvider {
                saved_chat: saved_chat.clone(),
                saved_during_the_turn: saved_during_the_turn.clone(),
                requests: Default::default(),
            }),
        ));

        assert!(app.run_agent().await.is_err());

        let contents_of = |json: &str| -> Vec<String> {
            let chat: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
            let messages = chat["messages"].as_array().cloned().unwrap_or_default();
            messages
                .iter()
                .map(|message| message["content"].as_str().unwrap_or_default().to_string())
                .collect()
        };
        let wanted = ["hello", "", "found it"];
        let kept: Vec<&str> = app
            .messages
            .iter()
            .map(|message| message.content.as_deref().unwrap_or_default())
            .collect();
        assert_eq!(kept, wanted, "the open chat");
        let after = std::fs::read_to_string(&saved_chat).unwrap();
        assert_eq!(contents_of(&after), wanted, "the chat after the failure");
        let during = saved_during_the_turn.lock().unwrap().clone();
        assert_eq!(contents_of(&during), wanted, "the chat during the turn");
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
    pub(crate) fn goal_app_with_silent_provider(hang_from: usize, home: &std::path::Path) -> App {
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

    /// Give the app children that stop answering from request number `hang_from`.
    fn use_silent_children(app: &mut App, home: &std::path::Path, hang_from: usize) {
        let parent = AgentLoop::new(
            hermes_agent::agent_loop::AgentConfig::default(),
            Arc::new(hermes_agent::agent_loop::ToolRegistry::new()),
            Arc::new(SilentJudgeProvider {
                calls: Arc::default(),
                hang_from,
            }),
        );
        app.orchestrator = Arc::new(SubAgentOrchestrator::from_parent(
            &parent,
            home.to_path_buf(),
        ));
    }

    fn start_child(app: &App, task: &str) -> String {
        app.orchestrator
            .spawn(hermes_agent::sub_agent_orchestrator::SubAgentRequest {
                task: task.into(),
                child_depth: 1,
                max_depth: 4,
                ..Default::default()
            })
    }

    #[tokio::test]
    async fn a_turn_run_by_a_command_keeps_no_owner_proof() {
        let home = tempfile::tempdir().unwrap();
        let mut app = goal_app_with_silent_provider(usize::MAX, home.path());
        // `/retry`, `/init` and `/plan` start a turn while the typed line still holds the mark.
        app.honor_ui.owner_input = true;
        app.run_agent().await.expect("the turn ends");
        assert!(!app.honor_ui.owner_input);
        assert!(app.owner_proof().is_none());
    }

    #[tokio::test]
    async fn a_goal_turn_that_leaves_a_child_at_work_is_not_judged_and_costs_nothing() {
        let home = tempfile::tempdir().unwrap();
        let mut app = goal_app_with_silent_provider(usize::MAX, home.path());
        use_silent_children(&mut app, home.path(), 0);
        assert!(app.has_own_turn(true), "the goal goes on by itself");
        start_child(&app, "fix the types");

        app.run_agent().await.expect("the turn ends");

        let summary = app.goal.as_ref().expect("goal").summary();
        assert!(summary.starts_with("Goal active (0/"), "{summary}");
        assert!(!app.has_own_turn(true), "the goal waits for the child");
        let notice = app.goal_row().and_then(|row| row.notice);
        assert!(notice.is_some_and(|notice| notice.contains('1')));

        app.orchestrator.cancel_all();
        assert!(app.has_own_turn(true), "a stopped child holds no goal");
    }

    /// The result comes to the chat by itself, one time, and nothing in it is expanded.
    #[tokio::test]
    async fn the_result_of_a_child_wakes_the_tui_and_enters_the_chat_once() {
        let home = tempfile::tempdir().unwrap();
        let mut app = goal_app_with_silent_provider(usize::MAX, home.path());
        use_silent_children(&mut app, home.path(), usize::MAX);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.set_stream_handle(Some(StreamHandle::from(tx)));
        let id = start_child(&app, "!ls @file:notes.md");
        let woken = async {
            while let Some(event) = rx.recv().await {
                if matches!(event, crate::tui::Event::ChildFinished) {
                    return;
                }
            }
            panic!("no event about the child");
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), woken)
            .await
            .expect("the child ends");
        // The provider of the test answers only without a stream.
        app.set_stream_handle(None);

        assert!(app.has_own_turn(false), "a draft does not hold the result");
        let report = app.take_child_report().expect("a report");
        assert!(report.contains(&id), "{report}");
        assert_eq!(app.take_child_report(), None);

        app.run_child_report(report.clone()).await.unwrap();
        let said = app
            .messages
            .iter()
            .filter(|message| message.content.as_deref() == Some(report.as_str()));
        assert_eq!(said.count(), 1);
        assert_eq!(app.goal_waits_for_children(), 0);
    }

    #[tokio::test]
    async fn the_result_of_a_child_does_not_enter_another_chat() {
        let home = tempfile::tempdir().unwrap();
        let mut app = goal_app_with_silent_provider(usize::MAX, home.path());
        use_silent_children(&mut app, home.path(), 0);
        start_child(&app, "fix the types");
        assert_eq!(app.goal_waits_for_children(), 1);

        app.reset_session();
        app.goal_command("another goal");

        assert_eq!(app.goal_waits_for_children(), 0);
        assert_eq!(app.orchestrator.registry().running_count(), 1);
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
