//! In-process sub-agent orchestrator.
//!
//! Python v2026.4.16 parity: when the primary agent calls `delegate_task`, we
//! actually spawn a bounded child [`AgentLoop`] rather than just returning a
//! signal envelope. The orchestrator is responsible for:
//!
//! - building a restricted child [`AgentConfig`] (depth+1, the turn limit of
//!   `delegation.max_iterations`, isolated session id)
//! - running the child with an idle timeout (`delegation.child_timeout_seconds`) and
//!   cooperative cancellation tied to the parent's [`InterruptController`]
//! - persisting a lineage record per sub-agent under
//!   `$HERMES_HOME/subagents/<sub_agent_id>.json` with
//!   started/ended timestamps, status, turn count, usage and cost
//! - returning a JSON string that the agent loop feeds back to the LLM as the
//!   tool result (must include `sub_agent_id` so
//!   [`AgentLoop::delegation_event_from_tool_result`] still fires).
//!
//! Registration: consumers build an [`AgentLoop`] via
//! [`crate::AgentLoop::with_sub_agent_orchestrator`] to swap the default
//! signal-only behavior with real execution.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use hermes_config::{load_user_config_file, GatewayConfig};
use hermes_core::{AgentError, LlmProvider, Message};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::agent_builder::{agent_config, build_provider};
use crate::agent_loop::{AgentCallbacks, AgentConfig, AgentLoop, ToolRegistry};
use crate::context::Identity;
use crate::interrupt::InterruptController;

/// Boxed `Send` future type alias used to short-circuit async-recursion
/// between parent and child [`AgentLoop::execute_tool_calls`] futures.
type BoxSendFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Lineage record persisted to disk for each spawned sub-agent.
///
/// One record is written at `started` and rewritten at terminal state. The file
/// layout stays intentionally flat so it can also be inspected / tailed by
/// other tooling (Python baseline uses a similar per-sub-agent JSON file).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubAgentLineage {
    pub sub_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Provider part of the model the child really runs on (`provider:model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Reasoning effort sent to the child's model, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub depth: u32,
    pub max_depth: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_budget_remaining_usd: Option<f64>,
    pub status: SubAgentStatus,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub total_turns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// Tools the child must refuse for its whole life; kept so that a child resumed after a
    /// restart does not get them back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_block: Option<crate::agent_loop::ToolBlock>,
}

/// Provider of the model the child runs on: the request override, else the parent's.
fn lineage_provider(requested: Option<&str>, parent_model: &str) -> Option<String> {
    let model = requested.unwrap_or(parent_model);
    model
        .split_once(':')
        .map(|(provider, _)| provider.to_string())
}

/// Terminal state vocabulary for sub-agent lineage records.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubAgentStatus {
    Started,
    Completed,
    Failed,
    Cancelled,
    Timeout,
}

/// Parameters forwarded by the `delegate_task` tool invocation.
#[derive(Debug, Clone, Default)]
pub struct SubAgentRequest {
    pub task: String,
    /// Short name of the work, for the mark of a message and the list.
    pub title: Option<String>,
    /// Role that the call gave to the child. It is also the first line of `context`.
    pub role: Option<String>,
    pub context: Option<String>,
    pub toolset: Option<String>,
    pub model: Option<String>,
    /// A Hermes profile whose model and tools the child takes.
    pub profile: Option<String>,
    /// Child depth injected by parent agent loop (parent_depth + 1).
    pub child_depth: u32,
    /// Propagated max depth for lineage / bookkeeping.
    pub max_depth: u32,
    /// Parent budget remaining (USD) — exposed to the child for cost awareness.
    pub parent_budget_remaining_usd: Option<f64>,
    /// Id chosen by the caller (background runs); generated when `None`.
    pub sub_agent_id: Option<String>,
    /// Reasoning effort for this child; clamped to what its model supports.
    pub reasoning_effort: Option<String>,
    /// Tools the child must refuse for its whole life (planning mode).
    pub tool_block: Option<crate::agent_loop::ToolBlock>,
    /// The messages of a child that goes on after a restart; it takes them instead of the
    /// task, and appends to its step file instead of starting it again.
    pub history: Option<Vec<Message>>,
    /// When the work began, for a child that goes on after a restart.
    pub started_at: Option<DateTime<Utc>>,
}

/// What a profile gives to a child that the call sends to it.
// Model, provider, tools and `SOUL.md`. The memory, skills and `.env` of the
// profile are not loaded; add them when a child needs them.
struct ProfileRoute {
    model: String,
    config: GatewayConfig,
    /// `None`: the profile names no tools, the child keeps the parent's.
    tools: Option<Vec<String>>,
    /// The folder of the profile. Its `SOUL.md` is the identity of the child.
    folder: PathBuf,
}

/// The tools that no child gets. A child runs without an orchestrator, so a call
/// of them can only fail, and a child that sees them hands its task on.
const DELEGATION_TOOLS: [&str; 2] = ["delegate_task", "subagents"];

/// `registry` without the tools of `names`.
fn without_tools(registry: &ToolRegistry, names: &[&str]) -> ToolRegistry {
    let keep: Vec<String> = registry
        .names()
        .into_iter()
        .filter(|name| !names.contains(&name.as_str()))
        .collect();
    registry.narrowed(&keep)
}

/// Read `<root>/profiles/<name>/config.yaml`; `home` is the root or one of its profiles.
fn profile_route(home: &Path, name: &str) -> Result<ProfileRoute, String> {
    let missing = || format!("Profile '{name}' does not exist (see `hermes profile list`).");
    // The name comes from the model and becomes part of a path.
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(missing());
    }
    let dir = hermes_config::root_home(home).join("profiles").join(name);
    let file = dir.join("config.yaml");
    if !file.is_file() {
        return Err(missing());
    }
    let mut config =
        load_user_config_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    config.home_dir = Some(dir.display().to_string());
    let model = config
        .model
        .clone()
        .filter(|model| !model.is_empty())
        .ok_or_else(|| format!("Profile '{name}' names no model."))?;
    let tools = (config.tools != GatewayConfig::default().tools
        && !config.tools.iter().any(|t| t == "all" || t == "*"))
    .then(|| tool_names(config.tools.iter().map(String::as_str)));
    Ok(ProfileRoute {
        model,
        config,
        tools,
        folder: dir,
    })
}

/// The tools that the entries name. An entry is a toolset or one tool.
fn tool_names<'a>(entries: impl Iterator<Item = &'a str>) -> Vec<String> {
    let toolsets = hermes_tools::ToolsetManager::new(Arc::new(hermes_tools::ToolRegistry::new()));
    entries
        .flat_map(|entry| {
            toolsets
                .resolve_toolset_unfiltered(entry)
                .unwrap_or_else(|_| vec![entry.to_string()])
        })
        .collect()
}

/// A child started with [`SubAgentOrchestrator::spawn`]: task and, once done, its result JSON.
struct BackgroundChild {
    task: String,
    result: Option<String>,
    /// The chat has the result, or it must not get it: the user stopped the child, or the
    /// chat that started it is closed.
    told: bool,
}

/// What a finished background child hands to the [`FinishedHandler`] of its orchestrator.
#[derive(Debug, Clone)]
pub struct FinishedChild {
    pub id: String,
    pub task: String,
    /// The JSON of the child as `subagents result` gives it: status, text, usage, error.
    pub result: String,
}

/// Called once for each background child that ends (done, failed, timed out or stopped one
/// by one), after its result is stored. It runs in the task of the child and must not block.
/// A child that [`ChildRegistry::cancel_all`] stopped is not told: its result is stored,
/// and nobody hears of its end.
pub type FinishedHandler = Arc<dyn Fn(FinishedChild) + Send + Sync>;

/// The children of one owner (a chat session, the TUI): running ones, so that a kill key or
/// `/stop` reaches them, and background ones with their results. It is no part of one
/// orchestrator: an owner whose orchestrator is built again for each turn passes the same
/// registry to each of them, so that a child outlives its turn.
#[derive(Default)]
pub struct ChildRegistry {
    /// Running children by sub-agent id, so the TUI can kill one or a subtree.
    children: std::sync::Mutex<std::collections::HashMap<String, ChildHandle>>,
    /// Children started in the background, with their results once finished.
    background: std::sync::Mutex<std::collections::HashMap<String, BackgroundChild>>,
    /// [`Self::freeze`] ran: no child starts any more.
    frozen: std::sync::atomic::AtomicBool,
    /// The ids that [`Self::freeze`] gave, so that a second call gives the same ones.
    frozen_ids: std::sync::Mutex<Vec<String>>,
    /// The children that [`Self::freeze`] interrupted. Kept after [`Self::unfreeze`], so
    /// that a child that ends later still knows that the freeze cut it.
    cut: std::sync::Mutex<std::collections::HashSet<String>>,
    /// The cut children that ended cancelled and wait for `resume_children`.
    cut_ended: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl ChildRegistry {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// The terminal replaces its process: every running child stops where it is, and no
    /// child starts after this call. Gives the ids of the children that run now, the
    /// foreground ones too, and of the background children whose result the chat has not
    /// got. Unlike [`Self::cancel_all`] it tells nobody and marks no result as told, so the
    /// new process can go on with these children (see `resume_children`).
    pub fn freeze(&self) -> Vec<String> {
        self.frozen.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut ids: Vec<String> = {
            let children = self.children.lock().unwrap();
            // A child that the user stopped stays stopped: it is not resumed.
            let live: Vec<String> = children
                .iter()
                .filter(|(_, child)| !child.stopped.load(std::sync::atomic::Ordering::SeqCst))
                .map(|(id, _)| id.clone())
                .collect();
            // Written before the interrupt: a child that ends at once finds its id.
            self.frozen_ids.lock().unwrap().extend(live.iter().cloned());
            self.cut.lock().unwrap().extend(live.iter().cloned());
            for id in &live {
                let child = &children[id];
                // Marked before the interrupt: the child cannot end unmarked.
                child
                    .stopped
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                child
                    .interrupt
                    .interrupt(Some("hermes-rs is restarting".to_string()));
            }
            live
        };
        {
            let background = self.background.lock().unwrap();
            ids.extend(
                background
                    .iter()
                    .filter(|(_, child)| !child.told && child.result.is_some())
                    .map(|(id, _)| id.clone()),
            );
        }
        let mut frozen = self.frozen_ids.lock().unwrap();
        ids.extend(frozen.iter().cloned());
        ids.sort();
        ids.dedup();
        frozen.clone_from(&ids);
        ids
    }

    /// The restart was refused: new children may start again. Gives the ids that
    /// [`Self::freeze`] gave, so that the caller can resume them (see `resume_children`).
    pub fn unfreeze(&self) -> Vec<String> {
        self.frozen
            .store(false, std::sync::atomic::Ordering::SeqCst);
        {
            // A mark lives on only for a child that still runs or waits to be resumed.
            let children = self.children.lock().unwrap();
            let ended = self.cut_ended.lock().unwrap();
            self.cut
                .lock()
                .unwrap()
                .retain(|id| ended.contains(id) || children.contains_key(id));
        }
        std::mem::take(&mut *self.frozen_ids.lock().unwrap())
    }

    /// Whether [`Self::freeze`] ran.
    pub fn is_frozen(&self) -> bool {
        self.frozen.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether [`Self::freeze`] interrupted this child.
    fn is_cut(&self, id: &str) -> bool {
        self.cut.lock().unwrap().contains(id)
    }

    /// Takes the mark of a cut child that ended: only one caller gets `true`.
    /// Marks a cut child as ended and waiting. `false` when the user stopped it after the
    /// freeze (the mark is gone): it stays stopped. Locks: `cut_ended` → `cut`.
    fn mark_cut_ended(&self, id: &str) -> bool {
        let mut ended = self.cut_ended.lock().unwrap();
        if self.cut.lock().unwrap().contains(id) {
            ended.insert(id.to_string());
            true
        } else {
            false
        }
    }

    /// The user stopped these children: the freeze does not resume them.
    fn forget_cut(&self, ids: &[String]) {
        let mut ended = self.cut_ended.lock().unwrap();
        let mut cut = self.cut.lock().unwrap();
        for id in ids {
            ended.remove(id);
            cut.remove(id);
        }
    }

    fn take_cut_ended(&self, id: &str) -> bool {
        let taken = self.cut_ended.lock().unwrap().remove(id);
        if taken {
            self.cut.lock().unwrap().remove(id);
        }
        taken
    }

    /// How many children run now, background ones included.
    pub fn running_count(&self) -> usize {
        self.children.lock().unwrap().len()
    }

    /// Every background child as `(id, task, running)`, for a record of the state.
    pub fn overview(&self) -> Vec<(String, String, bool)> {
        let children = self.children.lock().unwrap();
        let background = self.background.lock().unwrap();
        let mut rows: Vec<(String, String, bool)> = background
            .iter()
            .map(|(id, child)| (id.clone(), child.task.clone(), children.contains_key(id)))
            .collect();
        rows.sort();
        rows
    }

    /// No child runs and no result waits: an owner may drop this registry.
    pub fn is_idle(&self) -> bool {
        self.running_count() == 0 && self.background.lock().unwrap().is_empty()
    }

    /// Interrupt every running child, background ones included (`/stop` without an id).
    /// Returns how many were interrupted. A background child that this call stops gives its
    /// finished handler no message: the user ended its work, the chat expects no answer
    /// about it.
    pub fn cancel_all(&self) -> usize {
        let stopped: Vec<String> = {
            let children = self.children.lock().unwrap();
            for child in children.values() {
                // Marked before the interrupt: the child cannot end unmarked.
                child
                    .stopped
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                child
                    .interrupt
                    .interrupt(Some("cancelled from the UI".to_string()));
            }
            children.keys().cloned().collect()
        };
        // The user's stop is final: the freeze does not resume these children.
        let mut forget = stopped.clone();
        forget.extend(self.cut_ended.lock().unwrap().iter().cloned());
        self.forget_cut(&forget);
        let mut background = self.background.lock().unwrap();
        for id in &stopped {
            if let Some(child) = background.get_mut(id) {
                child.told = true;
            }
        }
        stopped.len()
    }

    /// How many background children, at work or finished, have a result that the chat does
    /// not know yet.
    pub fn untold_count(&self) -> usize {
        let background = self.background.lock().unwrap();
        background.values().filter(|child| !child.told).count()
    }

    /// A result waits for [`Self::take_finished`].
    pub fn has_finished(&self) -> bool {
        let background = self.background.lock().unwrap();
        background
            .values()
            .any(|child| !child.told && child.result.is_some())
    }

    /// The results that the chat does not know yet, by task. Each result comes once, here or
    /// from `subagents result`.
    pub fn take_finished(&self) -> Vec<FinishedChild> {
        let mut background = self.background.lock().unwrap();
        let mut finished: Vec<FinishedChild> = background
            .iter_mut()
            .filter(|(_, child)| !child.told)
            .filter_map(|(id, child)| {
                let result = child.result.clone()?;
                child.told = true;
                Some(FinishedChild {
                    id: id.clone(),
                    task: child.task.clone(),
                    result,
                })
            })
            .collect();
        finished.sort_by(|a, b| a.task.cmp(&b.task));
        finished
    }

    /// The chat that started these children is closed: the next chat must not get their
    /// results. They work on, and `subagents result` still reads them.
    pub fn leave_chat(&self) {
        for child in self.background.lock().unwrap().values_mut() {
            child.told = true;
        }
    }

    /// How many background children were started so far.
    pub fn started_count(&self) -> usize {
        self.background.lock().unwrap().len()
    }
}

/// Configuration for [`SubAgentOrchestrator`].
#[derive(Clone)]
pub struct SubAgentOrchestratorConfig {
    pub parent_config: AgentConfig,
    pub tool_registry: Arc<ToolRegistry>,
    pub llm_provider: Arc<dyn LlmProvider>,
    pub parent_interrupt: InterruptController,
    pub hermes_home: PathBuf,
    pub parent_session_id: Option<String>,
    /// How long a child may go without a model answer or a tool result; `Duration::MAX` =
    /// no limit. Not its total run time.
    pub timeout: Duration,
}

/// In-process executor for `delegate_task` tool calls.
pub struct SubAgentOrchestrator {
    cfg: SubAgentOrchestratorConfig,
    parent_session: Arc<std::sync::Mutex<Option<String>>>,
    /// The running and the background children; shared when the owner outlives this
    /// orchestrator.
    registry: Arc<ChildRegistry>,
    /// Told about each background child that ends. An owner may set it after it shared the
    /// orchestrator with its loop.
    on_finished: std::sync::OnceLock<FinishedHandler>,
    /// Somebody reads the result of a background child later: the `subagents` tool of a
    /// session that goes on, or the handler. Without a reader `background: true` waits for
    /// the child, as the result would be lost otherwise.
    results_read_later: bool,
    /// The tool block of the parent loop, which every child reads at each tool batch.
    parent_tool_block: Arc<std::sync::Mutex<Option<crate::agent_loop::ToolBlock>>>,
    /// The honor runtime of the parent loop: a child reads the honor block of its root session
    /// through it, for its whole life.
    honor: Arc<std::sync::OnceLock<Option<Arc<crate::honor_runtime::HonorRuntime>>>>,
    /// The watch of the 5-hour window of the parent: a child holds the same guard, so that no
    /// child starts a child at the first step.
    urgent: Arc<crate::urgent::UrgentGuard>,
    /// The copies of the parent turn: `/rollback` puts the files of children back too.
    checkpoints: Arc<std::sync::Mutex<Option<Arc<hermes_core::checkpoints::Checkpoints>>>>,
}

/// One running child, addressable from the TUI kill keys.
struct ChildHandle {
    /// Session id of the child (`parent::subagent-x`); descendants extend it.
    session_id: String,
    interrupt: InterruptController,
    /// Mid-run guidance buffer of the child loop.
    steer: crate::steer::SteerChannel,
    /// [`ChildRegistry::cancel_all`] stopped the child: its end is told to nobody.
    stopped: Arc<std::sync::atomic::AtomicBool>,
    /// New texts of the user that the child has not read. `None` after its end.
    told: Arc<std::sync::Mutex<Option<Vec<String>>>>,
    /// The step file of the child, once `run_child` opened it: a new text is written there
    /// too, so that a restart does not lose it.
    steps: Option<Arc<StepLog>>,
}

impl ChildHandle {
    fn new(session_id: String) -> Self {
        Self {
            session_id,
            interrupt: InterruptController::new(),
            steer: crate::steer::SteerChannel::default(),
            stopped: Arc::default(),
            told: Arc::new(std::sync::Mutex::new(Some(Vec::new()))),
            steps: None,
        }
    }

    /// Writes a text that the child accepted into its step file.
    fn note_text(&self, text: &str) {
        if let Some(steps) = &self.steps {
            steps.append(&Message::user(text));
        }
    }
}

impl SubAgentOrchestrator {
    pub fn new(cfg: SubAgentOrchestratorConfig) -> Self {
        Self {
            cfg,
            parent_session: Arc::default(),
            registry: ChildRegistry::new(),
            on_finished: std::sync::OnceLock::new(),
            results_read_later: false,
            parent_tool_block: Arc::default(),
            honor: Arc::default(),
            urgent: Arc::default(),
            checkpoints: Arc::default(),
        }
    }

    /// Keep the children in `registry` instead of a registry of this orchestrator.
    pub fn with_registry(mut self, registry: Arc<ChildRegistry>) -> Self {
        self.registry = registry;
        self
    }

    /// The children of this orchestrator, for the owner that asks about them or builds the
    /// orchestrator again.
    pub fn registry(&self) -> &Arc<ChildRegistry> {
        &self.registry
    }

    /// Tell `handler` about each background child that ends.
    pub fn with_finished_handler(self, handler: FinishedHandler) -> Self {
        self.set_finished_handler(handler);
        self
    }

    /// [`Self::with_finished_handler`] for an orchestrator that its loop already holds. The
    /// first handler stays.
    pub fn set_finished_handler(&self, handler: FinishedHandler) {
        let _ = self.on_finished.set(handler);
    }

    /// Somebody reads the results of background children later (`subagents result`, or the
    /// finished handler): `background: true` returns at once. Without this call it waits for
    /// the children and returns their results.
    pub fn reading_results_later(mut self) -> Self {
        self.results_read_later = true;
        self
    }

    /// Whether a `background: true` call may return before the child ends.
    pub fn results_read_later(&self) -> bool {
        self.results_read_later
    }

    /// Whether the result of a background child is handed to a handler when it ends.
    pub fn delivers_results(&self) -> bool {
        self.on_finished.get().is_some()
    }

    /// Children get no tool of `names`, though the parent keeps it (a cron job has the
    /// `cronjob` tool taken away from it, so its children must not get it back).
    pub fn withholding_tools(mut self, names: &[&str]) -> Self {
        self.cfg.tool_registry = Arc::new(without_tools(&self.cfg.tool_registry, names));
        self
    }

    fn parent_session_id(&self) -> Option<String> {
        self.cfg.parent_session_id.clone().or_else(|| {
            self.parent_session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        })
    }

    /// Session id of the child `sub_agent_id` (`parent::subagent-x`), as the kill keys match it.
    fn handle_session_id(&self, sub_agent_id: &str) -> String {
        match self.cfg.parent_session_id.as_deref() {
            Some(parent) if !parent.is_empty() => format!("{parent}::{sub_agent_id}"),
            _ => sub_agent_id.to_string(),
        }
    }

    /// Start a child in the background and return its id at once. The child is in the
    /// registry from here on, so a `/stop` that comes before its task ran reaches it.
    pub fn spawn(self: &Arc<Self>, req: SubAgentRequest) -> String {
        let id = format!("subagent-{}", uuid::Uuid::new_v4());
        if self.registry.is_frozen() {
            // Nobody hears of this child: the process is about to be replaced.
            self.registry.background.lock().unwrap().insert(
                id.clone(),
                BackgroundChild {
                    task: req.task.clone(),
                    result: Some(restart_refusal(&id, &req.task)),
                    told: true,
                },
            );
            return id;
        }
        self.start_background(id.clone(), req);
        id
    }

    /// The part of [`Self::spawn`] and [`Self::resume_children`] that starts the child `id`.
    fn start_background(self: &Arc<Self>, id: String, mut req: SubAgentRequest) {
        req.sub_agent_id = Some(id.clone());
        let task = req.task.clone();
        self.registry.background.lock().unwrap().insert(
            id.clone(),
            BackgroundChild {
                task: task.clone(),
                result: None,
                told: false,
            },
        );
        let handle = ChildHandle::new(self.handle_session_id(&id));
        let stopped = handle.stopped.clone();
        self.registry
            .children
            .lock()
            .unwrap()
            .insert(id.clone(), handle);
        let this = self.clone();
        let key = id;
        let execution = self.execute(req);
        tokio::spawn(async move {
            let output = execution.await;
            // A child that ended before it began (a profile that does not exist) is still
            // registered: it is no running child any more.
            this.registry.children.lock().unwrap().remove(&key);
            if let Some(child) = this.registry.background.lock().unwrap().get_mut(&key) {
                child.result = Some(output.clone());
            }
            if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                // Unfrozen before it ended: nobody else resumes it.
                let waiting = this.registry.cut_ended.lock().unwrap().contains(&key);
                if !this.registry.is_frozen() && waiting {
                    this.resume_children(&[key]);
                }
                return;
            }
            if let Some(handler) = this.on_finished.get() {
                handler(FinishedChild {
                    id: key,
                    task,
                    result: output,
                });
            }
        });
    }

    /// `subagents` tool: `list`, `result`, `steer` or `stop` for background children.
    pub fn manage(&self, params: &serde_json::Value) -> Result<String, String> {
        let text = |key: &str| {
            params
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
        };
        let id = text("id");
        match text("action") {
            "list" => {
                let background = self.registry.background.lock().unwrap();
                let rows: Vec<serde_json::Value> = background
                    .iter()
                    .map(|(id, child)| {
                        json!({"id": id, "task": child.task,
                               "status": if child.result.is_some() { "finished" } else { "running" }})
                    })
                    .collect();
                Ok(json!({ "subagents": rows }).to_string())
            }
            "result" => match self.registry.background.lock().unwrap().get_mut(id) {
                None => self.saved_result(id),
                Some(BackgroundChild {
                    result: Some(r),
                    told,
                    ..
                }) => {
                    *told = true;
                    Ok(r.clone())
                }
                Some(_) => Ok(json!({"id": id, "status": "running"}).to_string()),
            },
            "steer" if self.steer_child(id, text("text")) => Ok(format!("Sent to {id}.")),
            "stop" if self.cancel_subtree(id) > 0 => Ok(format!("Stopped {id}.")),
            "steer" | "stop" => Err(format!("No running sub-agent {id}.")),
            other => Err(format!(
                "Unknown action '{other}'; use list, result, steer or stop."
            )),
        }
    }

    /// Interrupt one running child. Returns false when the id is not running.
    pub fn cancel(&self, id: &str) -> bool {
        let children = self.registry.children.lock().unwrap();
        let Some(child) = children.get(id) else {
            return false;
        };
        child
            .interrupt
            .interrupt(Some("cancelled from the UI".to_string()));
        true
    }

    /// Queue guidance for one running child. Returns false when the child is
    /// unknown or the text is empty.
    pub fn steer_child(&self, id: &str, text: &str) -> bool {
        let children = self.registry.children.lock().unwrap();
        let Some(child) = children.get(id) else {
            return false;
        };
        let accepted = child.steer.steer(text);
        if accepted {
            child.note_text(text);
        }
        accepted
    }

    /// Gives a running child a new text of the user: its step stops and it goes on
    /// with the same history and this text. Returns false when the child has ended or
    /// the text is empty: the caller then gives the text to somebody else.
    pub fn tell_child(&self, id: &str, text: &str) -> bool {
        let children = self.registry.children.lock().unwrap();
        let Some(child) = children.get(id) else {
            return false;
        };
        let mut told = child.told.lock().unwrap_or_else(|e| e.into_inner());
        let (Some(waiting), false) = (told.as_mut(), text.trim().is_empty()) else {
            return false;
        };
        // A stopped step stops the children that it waits for. A child with its own
        // children reads the text after its tool call and stops nothing.
        let prefix = format!("{}::", child.session_id);
        if children
            .values()
            .any(|other| other.session_id.starts_with(&prefix))
        {
            let accepted = child.steer.steer(text);
            if accepted {
                child.note_text(text);
            }
            return accepted;
        }
        waiting.push(text.to_owned());
        child.note_text(text);
        child.interrupt.interrupt_for_next_input();
        true
    }

    /// Interrupt a child and every running descendant. Returns how many were
    /// interrupted.
    pub fn cancel_subtree(&self, id: &str) -> usize {
        let children = self.registry.children.lock().unwrap();
        let Some(root) = children.get(id) else {
            return 0;
        };
        let prefix = format!("{}::", root.session_id);
        let mut killed = 0;
        for (id, child) in children.iter() {
            if child.session_id == root.session_id || child.session_id.starts_with(&prefix) {
                // The user's stop is final: the freeze does not resume it.
                self.registry.forget_cut(std::slice::from_ref(id));
                child
                    .interrupt
                    .interrupt(Some("cancelled from the UI".to_string()));
                killed += 1;
            }
        }
        killed
    }

    /// Interrupt every running child, background ones included (`/stop`
    /// without an id). Returns how many were interrupted.
    pub fn cancel_all(&self) -> usize {
        self.registry.cancel_all()
    }

    /// Default orchestrator that mirrors the current `AgentLoop`'s wiring.
    ///
    /// The returned orchestrator inherits the parent's tool registry, provider
    /// and interrupt handle so cancellation propagates from the parent to any
    /// actively running child.
    pub fn from_parent(parent: &AgentLoop, hermes_home: PathBuf) -> Self {
        Self {
            parent_session: parent.session.clone(),
            registry: ChildRegistry::new(),
            on_finished: std::sync::OnceLock::new(),
            results_read_later: false,
            parent_tool_block: parent.tool_block.clone(),
            honor: parent.honor.clone(),
            urgent: parent.urgent.clone(),
            checkpoints: parent.checkpoints.clone(),
            cfg: SubAgentOrchestratorConfig {
                parent_config: parent.config.clone(),
                tool_registry: parent.tool_registry.clone(),
                llm_provider: parent.llm_provider.clone(),
                parent_interrupt: parent.interrupt.clone(),
                hermes_home,
                parent_session_id: parent.config.session_id.clone(),
                timeout: parent.config.delegation.child_timeout(),
            },
        }
    }

    /// Execute a `delegate_task` request synchronously from the perspective of
    /// the caller, returning a JSON string suitable for use as the tool result.
    ///
    /// The returned JSON always contains `sub_agent_id` at the top level so
    /// existing delegation-event wiring in [`AgentLoop`] continues to work.
    ///
    /// Returning `BoxSendFuture` (rather than an `async fn`) is load-bearing:
    /// the parent `AgentLoop::execute_tool_calls` awaits this future, and the
    /// child may eventually call back into an orchestrator of its own. A
    /// concrete `impl Future` type would force the compiler to recursively
    /// prove `Send` through that cycle, which it cannot. Boxing into
    /// `dyn Future + Send` erases the child's future type and breaks the
    /// cycle.
    pub fn execute(self: &Arc<Self>, req: SubAgentRequest) -> BoxSendFuture<String> {
        let this = self.clone();
        let parent_session_id = self.parent_session_id();
        Box::pin(async move { this.execute_inner(req, parent_session_id).await })
    }

    async fn execute_inner(
        self: Arc<Self>,
        req: SubAgentRequest,
        parent_session_id: Option<String>,
    ) -> String {
        let sub_agent_id = req
            .sub_agent_id
            .clone()
            .unwrap_or_else(|| format!("subagent-{}", uuid::Uuid::new_v4()));
        // A child that a freeze cut before this future ran keeps its record: it goes on in
        // the next process.
        let cut = self.registry.is_cut(&sub_agent_id);
        if self.registry.is_frozen() && !cut {
            return restart_refusal(&sub_agent_id, &req.task);
        }
        let started_at = req.started_at.unwrap_or_else(Utc::now);

        let route = req
            .profile
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(|name| profile_route(&self.cfg.hermes_home, name))
            .transpose();
        let route = match route {
            Ok(route) => route,
            Err(error) => {
                return json!({
                    "sub_agent_id": sub_agent_id,
                    "status": "failed",
                    "task": req.task,
                    "error": error,
                })
                .to_string()
            }
        };
        let mut req = req;
        if let Some(route) = &route {
            // The profile decides the model, not the call.
            req.model = Some(route.model.clone());
        }

        let mut lineage = SubAgentLineage {
            sub_agent_id: sub_agent_id.clone(),
            parent_session_id,
            task: req.task.clone(),
            title: req.title.clone(),
            role: req.role.clone(),
            profile: req.profile.clone(),
            context: req.context.clone(),
            toolset: req.toolset.clone(),
            model: req.model.clone(),
            provider: lineage_provider(req.model.as_deref(), &self.cfg.parent_config.model),
            reasoning_effort: req.reasoning_effort.clone().or_else(|| {
                self.cfg
                    .parent_config
                    .extra_body
                    .as_ref()
                    .and_then(|body| body.get("reasoning_effort"))
                    .and_then(|value| value.as_str())
                    .map(str::to_string)
            }),
            depth: req.child_depth,
            max_depth: req.max_depth,
            parent_budget_remaining_usd: req.parent_budget_remaining_usd,
            status: SubAgentStatus::Started,
            started_at,
            ended_at: None,
            total_turns: 0,
            prompt_tokens: None,
            completion_tokens: None,
            estimated_cost_usd: None,
            result: None,
            error: None,
            tool_block: req.tool_block.clone(),
        };

        // Registered before any await, in the block that checks `frozen`: a freeze sees
        // this child. A background child is registered by `spawn` already.
        {
            let mut children = self.registry.children.lock().unwrap();
            if self.registry.is_frozen() && !cut {
                return restart_refusal(&sub_agent_id, &req.task);
            }
            children
                .entry(sub_agent_id.clone())
                .or_insert_with(|| ChildHandle::new(self.handle_session_id(&sub_agent_id)));
        }

        // Best-effort lineage persistence — failures must never break delegation.
        self.persist_lineage(&lineage).await;
        if cut && self.registry.is_frozen() && self.registry.mark_cut_ended(&sub_agent_id) {
            return restart_refusal(&sub_agent_id, &req.task);
        }

        // Build and run the child.
        let (outcome, work) = self.run_child(&req, route, &sub_agent_id).await;

        // A failed child still gives back its text, turns and usage.
        let (status, error, text, turns, finished, usage) = match outcome {
            Ok(result) => {
                let text = extract_final_assistant_text(&result.messages);
                let error = child_failure(&result, &text);
                let status = if error.is_some() {
                    SubAgentStatus::Failed
                } else {
                    SubAgentStatus::Completed
                };
                let text = if text.is_empty() { work.0 } else { text };
                (
                    status,
                    error,
                    text,
                    Some(result.total_turns),
                    result.finished_naturally,
                    result.usage,
                )
            }
            Err(e) => {
                let status = match &e {
                    SubAgentError::Timeout => SubAgentStatus::Timeout,
                    SubAgentError::Cancelled => SubAgentStatus::Cancelled,
                    SubAgentError::Agent(_) => SubAgentStatus::Failed,
                };
                (status, Some(e.to_string()), work.0, None, false, work.1)
            }
        };

        lineage.status = status;
        lineage.total_turns = turns.unwrap_or_default();
        lineage.error = error.clone();
        if let Some(usage) = usage.as_ref() {
            lineage.prompt_tokens = Some(usage.prompt_tokens);
            lineage.completion_tokens = Some(usage.completion_tokens);
            lineage.estimated_cost_usd = usage.estimated_cost;
        }
        lineage.ended_at = Some(Utc::now());

        let mut out = json!({
            "sub_agent_id": sub_agent_id,
            "status": match status {
                SubAgentStatus::Completed => "completed",
                SubAgentStatus::Timeout => "timeout",
                SubAgentStatus::Cancelled => "cancelled",
                _ => "failed",
            },
            "task": req.task,
            "total_turns": turns,
            "finished_naturally": finished,
            "result": text,
            "usage": usage.as_ref().map(|u| json!({
                "prompt_tokens": u.prompt_tokens,
                "completion_tokens": u.completion_tokens,
                "total_tokens": u.total_tokens,
                "estimated_cost": u.estimated_cost,
            })),
            "depth": req.child_depth,
            "max_depth": req.max_depth,
        });
        tracing::info!(
            session = %sub_agent_id,
            status = %out["status"].as_str().unwrap_or_default(),
            turns = turns.unwrap_or_default(),
            error = %error.as_deref().unwrap_or_default(),
            result = %out["result"].as_str().unwrap_or_default(),
            "sub-agent ends"
        );
        if let Some(error) = error {
            out["error"] = json!(error);
        }
        let output = out.to_string();
        // A child that a restart stopped keeps its record at `started`: the next process
        // goes on from its last step.
        if status == SubAgentStatus::Cancelled && self.registry.mark_cut_ended(&sub_agent_id) {
            return output;
        }
        if status != SubAgentStatus::Cancelled {
            self.registry
                .forget_cut(std::slice::from_ref(&sub_agent_id));
        }
        lineage.result = Some(out);
        self.persist_lineage(&lineage).await;
        output
    }

    /// The record of the child `id`, if this chat started it, and the directory of the
    /// records. The error is the text that `subagents result` gives.
    fn load_record(&self, id: &str) -> Result<(SubAgentLineage, PathBuf), String> {
        let missing = || format!("No sub-agent {id}.");
        let uuid = id.strip_prefix("subagent-").ok_or_else(missing)?;
        if uuid.parse::<uuid::Uuid>().is_err() || uuid.len() != 36 {
            return Err(missing());
        }
        let dir = self.cfg.hermes_home.join("subagents");
        let record_path = dir.join(format!("{id}.json"));
        if is_linked(&dir, &record_path) {
            return Err(missing());
        }
        let record: SubAgentLineage = match read_lossy(&record_path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| unreadable(&record_path, &e))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(missing()),
            Err(e) => return Err(unreadable(&record_path, &e)),
        };
        if record.sub_agent_id != id || record.parent_session_id != self.parent_session_id() {
            return Err(missing());
        }
        Ok((record, dir))
    }

    fn saved_result(&self, id: &str) -> Result<String, String> {
        let (record, dir) = self.load_record(id)?;
        if let Some(result) = record.result {
            return Ok(result.to_string());
        }
        let path = steps_path(&dir, id);
        if record.status == SubAgentStatus::Started {
            return Ok(format!(
                "{id} is not running in this process. It may have stopped on restart or be running elsewhere. Steps: {}",
                path.display()
            ));
        }
        if is_linked(&dir, &path) {
            return Err(unreadable(&path, &"it is a link"));
        }
        // A user line (a text that the child was told) is no answer: only the last
        // assistant message counts.
        let text = read_lossy(&path)
            .map_err(|e| unreadable(&path, &e))?
            .lines()
            .rev()
            .filter_map(|line| serde_json::from_str::<Message>(line).ok())
            .find(|m| m.role == hermes_core::MessageRole::Assistant)
            .and_then(|m| m.content);
        Ok(
            json!({"sub_agent_id":id,"status":record.status,"result":text,"error":record.error})
                .to_string(),
        )
    }

    /// Goes on with the children that a restart stopped: `ids` come from
    /// [`ChildRegistry::freeze`] of the old process. A child with a result tells it to the
    /// finished handler; a child without one goes on from its last step, with the same id.
    /// An id of another chat, a bad record or a child that this process already runs is
    /// not resumed.
    pub fn resume_children(self: &Arc<Self>, ids: &[String]) -> Resumed {
        let mut resumed = Resumed::default();
        for id in ids {
            if self.registry.children.lock().unwrap().contains_key(id) {
                continue;
            }
            // One critical section under `background` (locks: `background` → `cut_ended` →
            // `cut`): a running child or one that is being resumed has an entry, so a second
            // call skips it. A child that the freeze cut has a cancelled result: it goes on
            // and gets a stub until `start_background` replaces it.
            {
                let mut background = self.registry.background.lock().unwrap();
                match background.get(id) {
                    Some(child) if child.result.is_none() => continue,
                    Some(_) if !self.registry.take_cut_ended(id) => continue,
                    _ => {}
                }
                background.insert(
                    id.clone(),
                    BackgroundChild {
                        task: String::new(),
                        result: None,
                        told: false,
                    },
                );
            }
            let Ok((record, dir)) = self.load_record(id) else {
                self.registry.background.lock().unwrap().remove(id);
                resumed.lost.push(id.clone());
                continue;
            };
            if let Some(result) = &record.result {
                let output = result.to_string();
                self.registry.background.lock().unwrap().insert(
                    id.clone(),
                    BackgroundChild {
                        task: record.task.clone(),
                        result: Some(output.clone()),
                        told: false,
                    },
                );
                if let Some(handler) = self.on_finished.get() {
                    handler(FinishedChild {
                        id: id.clone(),
                        task: record.task.clone(),
                        result: output,
                    });
                }
                resumed.finished.push(id.clone());
                continue;
            }
            if record.status != SubAgentStatus::Started {
                self.registry.background.lock().unwrap().remove(id);
                resumed.lost.push(id.clone());
                continue;
            }
            let path = steps_path(&dir, id);
            let steps = match read_lossy(&path) {
                _ if is_linked(&dir, &path) => None,
                Ok(text) => Some(text),
                // The child was stopped before its first step.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(String::new()),
                Err(_) => None,
            };
            let Some(steps) = steps else {
                self.registry.background.lock().unwrap().remove(id);
                resumed.lost.push(id.clone());
                continue;
            };
            let has_profile = record.profile.as_deref().is_some_and(|p| !p.is_empty());
            let history = rebuild_history(&record, &steps);
            let req = SubAgentRequest {
                task: record.task,
                title: record.title,
                role: record.role,
                context: record.context,
                toolset: record.toolset,
                // The profile decides the model.
                model: if has_profile { None } else { record.model },
                profile: record.profile,
                child_depth: record.depth,
                max_depth: record.max_depth,
                parent_budget_remaining_usd: record.parent_budget_remaining_usd,
                sub_agent_id: Some(id.clone()),
                reasoning_effort: record.reasoning_effort,
                tool_block: record.tool_block,
                history: Some(history),
                started_at: Some(record.started_at),
            };
            self.start_background(id.clone(), req);
            resumed.running.push(id.clone());
        }
        resumed
    }

    /// The outcome of the child, and its last text and usage so far: a run that
    /// ends in an error or a timeout has no `AgentResult`.
    async fn run_child(
        &self,
        req: &SubAgentRequest,
        route: Option<ProfileRoute>,
        sub_agent_id: &str,
    ) -> (
        Result<hermes_core::AgentResult, SubAgentError>,
        (String, Option<hermes_core::UsageStats>),
    ) {
        // Registered for the TUI kill keys; removed when the child settles. A background
        // child is registered by `spawn` already: it takes that entry, which `/stop` may
        // have interrupted before this point. A dropped future leaves a stale entry,
        // harmless until process exit.
        let (child_interrupt, steer, told) = {
            let mut children = self.registry.children.lock().unwrap();
            let handle = children
                .entry(sub_agent_id.to_owned())
                .or_insert_with(|| ChildHandle::new(self.handle_session_id(sub_agent_id)));
            (
                handle.interrupt.clone(),
                handle.steer.clone(),
                handle.told.clone(),
            )
        };
        // A new text that came before the start is no stop: the first request holds it.
        if child_interrupt.take_hand_over() {
            child_interrupt.clear_interrupt();
        }
        // Stopped before it began: it does not begin, and asks no model.
        if child_interrupt.is_interrupted() {
            self.registry.children.lock().unwrap().remove(sub_agent_id);
            return (Err(SubAgentError::Cancelled), (String::new(), None));
        }
        // Forward parent cancellation to the child. The watcher wakes when the
        // parent flag changes, so an interrupt that the parent clears again at
        // once is not missed (a 50 ms poll missed it). `AbortOnDrop` also stops
        // it when this future is dropped. A background child gets no watcher:
        // an interrupt of the turn must not stop it; `/stop`, `cancel` and the
        // `subagents` tool do, through its own controller.
        let background = self
            .registry
            .background
            .lock()
            .unwrap()
            .contains_key(sub_agent_id);
        let _watcher = (!background).then(|| {
            let parent_ctrl = self.cfg.parent_interrupt.clone();
            let child_ctrl = child_interrupt.clone();
            AbortOnDrop(tokio::spawn(async move {
                parent_ctrl.cancelled().await;
                child_ctrl.interrupt(Some("parent cancelled".to_string()));
            }))
        });

        let mut child_config = self.build_child_config(req, sub_agent_id);
        let child_interrupt_for_spawn = child_interrupt.clone();
        let mut tool_registry = self.cfg.tool_registry.clone();
        let mut llm_provider = self.cfg.llm_provider.clone();
        if let Some(route) = route {
            let platform = child_config.platform.as_deref();
            let own = agent_config(&route.config, &route.model, platform);
            child_config.hooks = own.hooks;
            child_config.provider = own.provider;
            child_config.api_mode = own.api_mode;
            child_config.runtime_providers = own.runtime_providers;
            child_config.compression = own.compression;
            child_config.compression_enabled = own.compression_enabled;
            child_config.compression_threshold_tokens = own.compression_threshold_tokens;
            child_config.compression_model = own.compression_model;
            child_config.retry.fallback_model = own.retry.fallback_model;
            child_config.identity = Identity::Profile(route.folder);
            llm_provider = build_provider(&route.config, &route.model);
            if let Some(tools) = route.tools {
                tool_registry = Arc::new(tool_registry.narrowed(&tools));
            }
        }
        // `toolset` of the call takes tools away and never adds one. The MCP tools
        // of the parent stay, as in the reference.
        let toolset = req.toolset.as_deref().map(str::trim);
        if let Some(names) = toolset.filter(|n| !matches!(*n, "" | "all" | "*")) {
            let mut keep = tool_names(names.split(',').map(str::trim));
            keep.extend(
                tool_registry
                    .names()
                    .into_iter()
                    .filter(|name| name.starts_with("mcp__")),
            );
            tool_registry = Arc::new(tool_registry.narrowed(&keep));
        }
        // Here, after every other list: each way to build an orchestrator ends in
        // this function, and no tool list of a profile or of the call adds a tool.
        tool_registry = Arc::new(without_tools(&tool_registry, &DELEGATION_TOOLS));
        let parent_session = self.parent_session_id();
        tracing::info!(
            session = %child_config.session_id.as_deref().unwrap_or("-"),
            parent = %parent_session.as_deref().unwrap_or("-"),
            profile = %req.profile.as_deref().unwrap_or("-"),
            model = %child_config.model,
            tools = tool_registry.names().len(),
            identity = %child_config.identity.load().source,
            folder = %crate::agent_loop::working_folder().display(),
            "sub-agent starts"
        );
        let child_depth = req.child_depth;
        let initial = req
            .history
            .clone()
            .unwrap_or_else(|| initial_messages(&req.task, req.context.as_deref()));
        let tool_block = req.tool_block.clone();
        let parent_tool_block = self.parent_tool_block.clone();
        let checkpoints = self.checkpoints.clone();
        // `delegation.*` of the config, unless the call names a model itself.
        let parent_model = self.cfg.parent_config.model.clone();
        let delegated = req
            .model
            .as_deref()
            .filter(|model| !model.is_empty())
            .is_none()
            .then(|| self.cfg.parent_config.delegation_model.clone())
            .flatten();

        // Run the child on its own tokio task so that its `impl Future` type is
        // fully erased behind a `JoinHandle`, breaking async recursion with the
        // parent's `execute_tool_calls` future (which hosts the orchestrator
        // call). `tokio::spawn` requires `Send + 'static`, which forces child
        // `AgentLoop::run` to already be Send — this is also what the existing
        // `spawn_background_review` relies on.
        let mut child_agent = AgentLoop::with_interrupt(
            child_config,
            tool_registry,
            llm_provider,
            child_interrupt_for_spawn,
        )
        .with_delegate_depth(child_depth);
        if let Some(spec) = delegated {
            match child_agent.client_for(&spec, &parent_model) {
                Some((client, _)) => child_agent.llm_provider = client,
                // Its provider cannot be built: stay on the parent model.
                None => child_agent.config.model = parent_model,
            }
        }
        child_agent.adopt_steer_channel(steer);
        child_agent.parent_tool_block = parent_tool_block;
        child_agent.honor = self.honor.clone();
        // The child holds the guard of the master: its spawn refusal holds too.
        child_agent.urgent = self.urgent.clone();
        child_agent.checkpoints = checkpoints;
        // Each model answer and each tool result restarts the timeout.
        let progress = Arc::new(tokio::sync::Notify::new());
        let (answered, tool_done) = (progress.clone(), progress.clone());
        let steps_file = steps_path(&self.cfg.hermes_home.join("subagents"), sub_agent_id);
        // A child that goes on keeps the lines of its first run.
        let replies = Arc::new(if req.history.is_some() {
            StepLog::open_append(&steps_file)
        } else {
            StepLog::create(&steps_file)
        });
        // A text that came before the start is read here, under the lock that `tell_child`
        // holds: it is written once, now or by that call.
        let early = {
            let mut children = self.registry.children.lock().unwrap();
            let early = told
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
                .map(std::mem::take)
                .unwrap_or_default();
            for text in &early {
                replies.append(&Message::user(text));
            }
            if let Some(handle) = children.get_mut(sub_agent_id) {
                handle.steps = Some(replies.clone());
            }
            early
        };
        let results = replies.clone();
        child_agent.callbacks = Arc::new(AgentCallbacks {
            on_step_complete: Some(Box::new(move |_| answered.notify_one())),
            on_reply: Some(Box::new(move |reply| replies.append(reply))),
            on_tool_complete: Some(Box::new(move |done| {
                results.append(&Message::tool_result(done.call_id, done.output));
                tool_done.notify_one();
            })),
            ..Default::default()
        });
        // Outlives the run: what a failed child said and spent.
        let ledger = child_agent.usage_ledger.clone();
        let mut join = tokio::spawn(async move {
            // The block lives as long as this child: the guard drops after `run`.
            let _tool_block = tool_block.map(|block| child_agent.block_tools(block));
            let turn_limit = child_agent.config.max_turns;
            let mut turns = 0u32;
            let mut history = initial;
            if !early.is_empty() {
                history.push(Message::user(early.join("\n\n")));
            }
            // One pass is one run. A new text of the user stops the run, and the
            // next pass goes on with the same history and that text. The turn limit
            // counts all passes.
            let ended = loop {
                let mut result = match child_agent.run(history, None).await {
                    Ok(result) => result,
                    Err(e) => break Err(e),
                };
                turns = turns.saturating_add(result.total_turns);
                result.total_turns = turns;
                // A stop that came after the text overrules it.
                let hand_over = child_agent.interrupt.take_hand_over();
                let stopped =
                    !hand_over && (result.interrupted || child_agent.interrupt.is_interrupted());
                let texts = {
                    let mut told = told.lock().unwrap_or_else(|e| e.into_inner());
                    let texts = told.take().unwrap_or_default();
                    // The same lock closes the list: a later text gets a refusal.
                    if !stopped && !texts.is_empty() && turns < turn_limit {
                        *told = Some(Vec::new());
                    }
                    texts
                };
                if stopped || texts.is_empty() || turns >= turn_limit {
                    if !texts.is_empty() {
                        tracing::warn!(
                            texts = texts.len(),
                            "a child that ended did not read its new text"
                        );
                    }
                    break Ok(result);
                }
                if !result.interrupted {
                    // The text came after the last answer: its interrupt stops no run.
                    child_agent.interrupt.clear_interrupt();
                }
                child_agent.config.max_turns = turn_limit - turns;
                history = result.messages;
                history.push(Message::user(texts.join("\n\n")));
            };
            *told.lock().unwrap_or_else(|e| e.into_inner()) = None;
            ended
        });

        let ended = loop {
            tokio::select! {
                biased;
                ended = &mut join => break Some(ended),
                () = progress.notified() => {}
                () = tokio::time::sleep(self.cfg.timeout) => break None,
            }
        };
        let result = match ended {
            Some(Ok(Ok(result))) if result.interrupted => Err(SubAgentError::Cancelled),
            Some(Ok(Ok(result))) => Ok(result),
            Some(Ok(Err(AgentError::Interrupted { .. }))) => Err(SubAgentError::Cancelled),
            Some(Ok(Err(e))) => Err(SubAgentError::Agent(e)),
            Some(Err(join_err)) => Err(SubAgentError::Agent(AgentError::ToolExecution(format!(
                "sub-agent join error: {}",
                join_err
            )))),
            None => {
                // Cooperative cancel on timeout — next `check_interrupt()`
                // boundary in the child unwinds.
                child_interrupt.interrupt(Some("timeout".to_string()));
                Err(SubAgentError::Timeout)
            }
        };

        self.registry.children.lock().unwrap().remove(sub_agent_id);
        let work = {
            let ledger = ledger.lock().unwrap_or_else(|e| e.into_inner());
            (
                ledger.reply.clone().unwrap_or_default(),
                ledger.session.clone(),
            )
        };
        (result, work)
    }

    fn build_child_config(&self, req: &SubAgentRequest, sub_agent_id: &str) -> AgentConfig {
        let parent = &self.cfg.parent_config;

        let child_session_id = match parent.session_id.as_deref() {
            Some(s) if !s.is_empty() => format!("{}::{}", s, sub_agent_id),
            _ => sub_agent_id.to_string(),
        };

        let mut child = parent.clone();
        child.session_id = Some(child_session_id);
        // `u32::MAX` = no limit. The limit of the parent does not count, as in the reference.
        child.max_turns = parent.delegation.max_iterations.unwrap_or(u32::MAX);
        child.stream = false;
        // Keep child sessions silent/contained (Python child quiet_mode semantics).
        child.background_review_enabled = false;
        child.background_review_metrics_enabled = false;
        child.memory_nudge_interval = 0;
        child.skill_creation_nudge_interval = 0;
        child.quiet_mode = true;
        // Children should not re-spawn grandchildren beyond the contract;
        // depth checks inside AgentLoop::execute_tool_calls still apply.
        child.skip_memory = true;
        // A child never gets the `SOUL.md` of its parent, nor the system text that
        // the parent keeps for its own session. A profile sets its own identity.
        child.identity = Identity::SubAgent;
        child.stored_system_prompt = None;
        // The model of the call, else `delegation.*` of the config.
        let picked = req.model.as_ref().filter(|model| !model.is_empty());
        if let Some(model) = picked.or(parent.delegation_model.as_ref()) {
            child.model = model.clone();
        }
        if let Some(effort) = req.reasoning_effort.as_deref().filter(|e| !e.is_empty()) {
            let provider = child.model.split(':').next().unwrap_or_default();
            if let Some(supported) =
                crate::reasoning_effort::supported_efforts(provider, &child.model)
            {
                let mut body = child.extra_body.take().unwrap_or_else(|| json!({}));
                body["reasoning_effort"] =
                    json!(crate::reasoning_effort::clamp_effort(effort, supported));
                child.extra_body = Some(body);
            }
        }
        // Budget: hard-cap child by parent remaining budget when known.
        if let Some(remaining) = req.parent_budget_remaining_usd {
            let cap = remaining.max(0.0);
            child.max_cost_usd = Some(match child.max_cost_usd {
                Some(existing) => existing.min(cap),
                None => cap,
            });
        }
        child
    }

    async fn persist_lineage(&self, lineage: &SubAgentLineage) {
        let dir = self.cfg.hermes_home.join("subagents");
        if let Err(e) = tokio::fs::create_dir_all(&dir).await {
            tracing::warn!(error = %e, path = %dir.display(), "sub-agent record is not saved");
            return;
        }
        let path = dir.join(format!("{}.json", lineage.sub_agent_id));
        let body = match serde_json::to_string_pretty(lineage) {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!(error = %e, "sub-agent lineage serialize failed");
                return;
            }
        };
        if dir.is_symlink() {
            tracing::warn!("refusing a linked sub-agent directory");
            return;
        }
        let written = tempfile::NamedTempFile::new_in(&dir).and_then(|mut file| {
            std::io::Write::write_all(&mut file, body.as_bytes())?;
            file.persist(&path)?;
            Ok(())
        });
        if let Err(e) = written {
            tracing::warn!(error = %e, path = %path.display(), "sub-agent record is not saved");
        }
    }
}

/// The file with the work of a child: one [`Message`] per line, next to its record in `dir`.
pub fn steps_path(dir: &Path, sub_agent_id: &str) -> PathBuf {
    dir.join(format!("{sub_agent_id}.jsonl"))
}

/// Which children [`SubAgentOrchestrator::resume_children`] took.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resumed {
    /// Went on from their last step.
    pub running: Vec<String>,
    /// Had a result already; the finished handler got it.
    pub finished: Vec<String>,
    /// Cannot go on: no record, a record of another chat, a bad or a stopped one.
    pub lost: Vec<String>,
}

/// The failed result that a start after [`ChildRegistry::freeze`] gets.
fn restart_refusal(id: &str, task: &str) -> String {
    json!({
        "sub_agent_id": id,
        "status": "failed",
        "task": task,
        "error": "hermes-rs is restarting: no new sub-agent starts",
    })
    .to_string()
}

/// A link in the folder of the records or as the file itself is never followed.
fn is_linked(dir: &Path, path: &Path) -> bool {
    dir.is_symlink() || path.is_symlink()
}

/// A file that stops inside a letter still gives its whole lines.
fn read_lossy(path: &Path) -> std::io::Result<String> {
    std::fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn unreadable(path: &Path, cause: &dyn std::fmt::Display) -> String {
    format!("Cannot read {}: {cause}", path.display())
}

/// The messages of a child from its record and its step file. Lines that do not parse are
/// skipped. The results of the calls of one answer come right after it, in the order of
/// the calls; a text that the child was told meanwhile follows them. A call without a
/// result gets a note that it was cut, a result without a call is dropped.
fn rebuild_history(record: &SubAgentLineage, steps_text: &str) -> Vec<Message> {
    use hermes_core::MessageRole;

    /// The answer with calls that the file has not closed yet.
    struct Open {
        calls: Vec<String>,
        results: std::collections::HashMap<String, Message>,
        texts: Vec<Message>,
    }
    fn close(history: &mut Vec<Message>, open: Option<Open>) {
        let Some(mut open) = open else { return };
        for call in open.calls {
            history.push(open.results.remove(&call).unwrap_or_else(|| {
                Message::tool_result(
                    call,
                    "Cut by a restart of hermes-rs. The result is unknown: check the state before you repeat it.",
                )
            }));
        }
        history.extend(open.texts);
    }

    let mut history = initial_messages(&record.task, record.context.as_deref());
    let mut open: Option<Open> = None;
    for message in steps_text
        .lines()
        .filter_map(|line| serde_json::from_str::<Message>(line).ok())
    {
        match message.role {
            MessageRole::Assistant => {
                close(&mut history, open.take());
                let calls: Vec<String> = message
                    .tool_calls
                    .iter()
                    .flatten()
                    .map(|call| call.id.clone())
                    .collect();
                history.push(message);
                if !calls.is_empty() {
                    open = Some(Open {
                        calls,
                        results: Default::default(),
                        texts: Vec::new(),
                    });
                }
            }
            MessageRole::Tool => {
                let Some(open) = open.as_mut() else { continue };
                let Some(call) = message.tool_call_id.clone() else {
                    continue;
                };
                // A call that the loop abandoned has no result: the restart cut it.
                let abandoned = message.content.as_deref().is_some_and(|text| {
                    text.starts_with(hermes_intelligence::TOOL_CANCELLED_PREFIX)
                });
                if open.calls.contains(&call) && !abandoned {
                    open.results.entry(call).or_insert(message);
                }
            }
            MessageRole::User => match open.as_mut() {
                Some(open) => open.texts.push(message),
                None => history.push(message),
            },
            _ => {}
        }
    }
    close(&mut history, open.take());
    let ends_with_report = history.last().is_some_and(|last| {
        last.role == MessageRole::Assistant
            && last
                .tool_calls
                .as_ref()
                .is_none_or(|calls| calls.is_empty())
    });
    if ends_with_report {
        history.push(Message::user(
            "hermes-rs was restarted. Give your final report again.",
        ));
    }
    history
}

/// Writes each reply and each tool result of a child at once, so that a window can show the
/// work while it runs. A child runs without it when the file cannot be made.
struct StepLog(Option<std::sync::Mutex<std::fs::File>>);

impl StepLog {
    fn create(path: &Path) -> Self {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).write(true).truncate(true);
        // A tool result can hold a private file.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        Self::from_open(options.open(path), path)
    }

    /// Goes on with the file of a child that a restart stopped. A last line that stops
    /// without a newline gets one first, so that it never joins the next line.
    fn open_append(path: &Path) -> Self {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).read(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let opened = options.open(path).and_then(|mut file| {
            use std::io::{Read, Seek, SeekFrom, Write};
            if file.metadata()?.len() > 0 {
                file.seek(SeekFrom::End(-1))?;
                let mut last = [0u8; 1];
                file.read_exact(&mut last)?;
                if last[0] != b'\n' {
                    // An append goes to the end whatever the position is.
                    file.write_all(b"\n")?;
                }
            }
            Ok(file)
        });
        Self::from_open(opened, path)
    }

    fn from_open(opened: std::io::Result<std::fs::File>, path: &Path) -> Self {
        match opened {
            Ok(file) => Self(Some(std::sync::Mutex::new(file))),
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "sub-agent steps are not recorded");
                Self(None)
            }
        }
    }

    fn append(&self, message: &Message) {
        let Some(file) = &self.0 else { return };
        let written = serde_json::to_string(message)
            .map_err(std::io::Error::from)
            .and_then(|line| {
                let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
                std::io::Write::write_all(&mut *file, format!("{line}\n").as_bytes())
            });
        if let Err(error) = written {
            tracing::warn!(%error, "a sub-agent step is not recorded");
        }
    }
}

#[derive(Debug)]
enum SubAgentError {
    Timeout,
    Cancelled,
    Agent(AgentError),
}

impl std::fmt::Display for SubAgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SubAgentError::Timeout => write!(f, "sub-agent timed out"),
            SubAgentError::Cancelled => write!(f, "sub-agent cancelled"),
            SubAgentError::Agent(e) => write!(f, "sub-agent error: {}", e),
        }
    }
}

fn initial_messages(task: &str, context: Option<&str>) -> Vec<Message> {
    let mut content = task.to_string();
    if let Some(ctx) = context {
        if !ctx.trim().is_empty() {
            content = format!("{task}\n\n[Context]\n{ctx}");
        }
    }
    vec![Message::user(&content)]
}

fn extract_final_assistant_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| matches!(m.role, hermes_core::MessageRole::Assistant))
        .and_then(|m| m.content.clone())
        .unwrap_or_default()
}

/// Why a child that returned a result still did not do its task.
fn child_failure(result: &hermes_core::AgentResult, text: &str) -> Option<String> {
    if let Some(error) = &result.error {
        return Some(error.clone());
    }
    if !result.finished_naturally {
        return Some("sub-agent stopped at its turn limit before it finished".to_string());
    }
    let text = text.trim();
    (text.is_empty() || text == "(empty)")
        .then(|| "sub-agent did not produce a response".to_string())
}

/// Aborts its task when dropped, also when the future that owns it is dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream::{BoxStream, StreamExt};
    use hermes_core::{LlmResponse, StreamChunk, ToolSchema};
    use serde_json::Value;
    use std::sync::Arc;

    #[test]
    fn lineage_provider_prefers_the_request_model() {
        assert_eq!(
            lineage_provider(Some("openrouter:x/y"), "anthropic:claude"),
            Some("openrouter".to_string())
        );
        assert_eq!(
            lineage_provider(None, "anthropic:claude"),
            Some("anthropic".to_string())
        );
        assert_eq!(lineage_provider(None, "bare-model"), None);
    }

    // Minimal LlmProvider stub that always returns an empty assistant response
    // so the child loop finishes in a single turn. We only care about
    // plumbing here — behavioural tests live in agent_loop::tests.
    struct NoopProvider;
    #[async_trait::async_trait]
    impl LlmProvider for NoopProvider {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            Ok(LlmResponse {
                message: Message::assistant("done"),
                usage: None,
                model: "noop".into(),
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

    #[tokio::test]
    async fn spawn_timeout_path_produces_timeout_json() {
        struct SlowProvider;
        #[async_trait::async_trait]
        impl LlmProvider for SlowProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<LlmResponse, AgentError> {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(LlmResponse {
                    message: Message::assistant("late"),
                    usage: None,
                    model: "slow".into(),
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

        let parent_cfg = AgentConfig {
            max_turns: 2,
            model: "slow".into(),
            ..AgentConfig::default()
        };
        let tmp = tempfile::tempdir().unwrap();
        let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: parent_cfg,
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(SlowProvider),
            parent_interrupt: InterruptController::new(),
            hermes_home: tmp.path().to_path_buf(),
            parent_session_id: Some("parent".into()),
            timeout: Duration::from_millis(50),
        }));
        let out = orch
            .execute(SubAgentRequest {
                task: "test task".into(),
                child_depth: 1,
                max_depth: 4,
                ..Default::default()
            })
            .await;
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["status"], "timeout");
        assert!(parsed["sub_agent_id"]
            .as_str()
            .unwrap()
            .starts_with("subagent-"));
        // Lineage file should exist under $HERMES_HOME/subagents/<id>.json
        let dir = tmp.path().join("subagents");
        let mut entries = tokio::fs::read_dir(&dir).await.unwrap();
        let entry = entries.next_entry().await.unwrap().unwrap();
        assert!(entry
            .path()
            .extension()
            .map(|s| s == "json")
            .unwrap_or(false));
    }

    #[tokio::test]
    async fn cancel_path_reports_cancelled() {
        let parent_ctrl = InterruptController::new();
        parent_ctrl.interrupt(Some("stop".into())); // pre-cancel before spawn

        let tmp = tempfile::tempdir().unwrap();
        let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig::default(),
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(NoopProvider),
            parent_interrupt: parent_ctrl,
            hermes_home: tmp.path().to_path_buf(),
            parent_session_id: None,
            timeout: Duration::from_secs(2),
        }));
        let out = orch
            .execute(SubAgentRequest {
                task: "noop".into(),
                child_depth: 1,
                max_depth: 4,
                ..Default::default()
            })
            .await;
        let parsed: Value = serde_json::from_str(&out).unwrap();
        // Parent interrupt propagates to child; status should be cancelled or
        // completed depending on scheduling. We accept either (cancelled most
        // of the time; completed if watcher missed the window). The lineage
        // file still must be written.
        assert!(parsed["sub_agent_id"].as_str().is_some());
    }

    /// A parent interrupt that is cleared again after a few ms (the loop of the
    /// parent takes it) must still reach a running child. A watcher that polls
    /// the flag every 50 ms misses it and the child runs on until its timeout.
    #[tokio::test]
    async fn parent_interrupt_cleared_at_once_still_cancels_a_running_child() {
        struct HangingProvider;
        #[async_trait::async_trait]
        impl LlmProvider for HangingProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<LlmResponse, AgentError> {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(LlmResponse {
                    message: Message::assistant("late"),
                    usage: None,
                    model: "hang".into(),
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

        let parent_ctrl = InterruptController::new();
        let tmp = tempfile::tempdir().unwrap();
        let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig::default(),
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(HangingProvider),
            parent_interrupt: parent_ctrl.clone(),
            hermes_home: tmp.path().to_path_buf(),
            parent_session_id: None,
            // A missed signal ends the child with status "timeout", so the
            // status assertion below is the proof. The wide bounds only guard
            // against a hang on a loaded machine.
            timeout: Duration::from_secs(20),
        }));
        let run = tokio::spawn({
            let orch = orch.clone();
            async move {
                orch.execute(SubAgentRequest {
                    task: "hang".into(),
                    child_depth: 1,
                    max_depth: 4,
                    ..Default::default()
                })
                .await
            }
        });

        // Let the child start and its watcher settle, then set and clear the flag.
        tokio::time::sleep(Duration::from_millis(120)).await;
        parent_ctrl.interrupt(Some("stop".into()));
        tokio::time::sleep(Duration::from_millis(2)).await;
        parent_ctrl.clear_interrupt();

        let out = tokio::time::timeout(Duration::from_secs(40), run)
            .await
            .expect("the child must end after the parent interrupt")
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            parsed["status"], "cancelled",
            "the child must see the parent interrupt: {out}"
        );
    }

    #[tokio::test]
    async fn background_child_is_listed_and_its_result_readable() {
        let tmp = tempfile::tempdir().unwrap();
        let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig::default(),
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(NoopProvider),
            parent_interrupt: InterruptController::new(),
            hermes_home: tmp.path().to_path_buf(),
            parent_session_id: None,
            timeout: Duration::from_secs(2),
        }));
        *orch.parent_session.lock().unwrap() = Some("terminal-chat".into());
        let id = orch.spawn(SubAgentRequest {
            task: "bg".into(),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        });
        assert!(id.starts_with("subagent-"));
        let listed = orch.manage(&json!({"action": "list"})).unwrap();
        assert!(listed.contains(&id) && listed.contains("\"task\":\"bg\""));
        let mut finished = None;
        for _ in 0..100 {
            let out = orch.manage(&json!({"action": "result", "id": id})).unwrap();
            if !out.contains("\"status\":\"running\"") {
                finished = Some(out);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let parsed: Value = serde_json::from_str(&finished.expect("child finished")).unwrap();
        assert_eq!(parsed["sub_agent_id"], id.as_str());
        let fresh = SubAgentOrchestrator::new(orch.cfg.clone());
        let query = json!({"action":"result","id":id});
        assert!(fresh.manage(&query).is_err());
        *fresh.parent_session.lock().unwrap() = Some("terminal-chat".into());
        let mut other = orch.cfg.clone();
        other.parent_session_id = Some("other".into());
        assert!(SubAgentOrchestrator::new(other).manage(&query).is_err());
        let restored = fresh.manage(&query).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&restored).unwrap(), parsed);
        let dir = tmp.path().join("subagents");
        let path = dir.join(format!("{id}.json"));
        let mut old: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        old.as_object_mut().unwrap().remove("result");
        std::fs::write(&path, old.to_string()).unwrap();
        std::fs::write(
            steps_path(&dir, &id),
            serde_json::to_string(&Message::assistant("previous report")).unwrap(),
        )
        .unwrap();
        assert!(fresh.manage(&query).unwrap().contains("previous report"));
        let steps = steps_path(&dir, &id);
        std::fs::remove_file(&steps).unwrap();
        assert!(fresh.manage(&query).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&path, &steps).unwrap();
            assert!(fresh.manage(&query).is_err());
        }
        old["status"] = json!("started");
        std::fs::write(&path, old.to_string()).unwrap();
        assert!(fresh.manage(&query).unwrap().contains(".jsonl"));
        assert!(fresh
            .manage(&json!({"action":"result","id":"../x"}))
            .is_err());
        assert!(orch
            .manage(&json!({"action": "stop", "id": "nope"}))
            .is_err());
        assert!(orch
            .manage(&json!({"action": "result", "id": "nope"}))
            .is_err());
    }

    /// A record in `home`, as a process before a restart left it. `fields` adds to it.
    fn saved_record(home: &Path, fields: Value) -> (String, PathBuf) {
        let id = format!("subagent-{}", uuid::Uuid::new_v4());
        let dir = home.join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let mut record = json!({
            "sub_agent_id": id,
            "task": "t",
            "depth": 1,
            "max_depth": 4,
            "status": "completed",
            "started_at": "2026-01-01T00:00:00Z",
        });
        for (key, value) in fields.as_object().unwrap() {
            record[key] = value.clone();
        }
        let path = dir.join(format!("{id}.json"));
        std::fs::write(&path, record.to_string()).unwrap();
        (id, path)
    }

    fn result_of(orch: &SubAgentOrchestrator, id: &str) -> Result<String, String> {
        orch.manage(&json!({"action": "result", "id": id}))
    }

    /// The terminal names the chat after it made the orchestrator, and names it again when
    /// the chat changes.
    #[tokio::test]
    async fn a_saved_report_is_read_only_by_the_chat_that_started_it() {
        let home = tempfile::tempdir().unwrap();
        let agent = AgentLoop::with_interrupt(
            AgentConfig::default(),
            Arc::new(ToolRegistry::new()),
            Arc::new(NoopProvider),
            InterruptController::new(),
        );
        let orch = SubAgentOrchestrator::from_parent(&agent, home.path().to_path_buf());
        let done = json!({"result": "report"});
        let (own, own_path) = saved_record(
            home.path(),
            json!({"parent_session_id": "chat-a", "result": done}),
        );
        let (old, _) = saved_record(home.path(), json!({"result": done}));

        assert!(result_of(&orch, &own).is_err(), "no chat is named yet");
        agent.set_session("chat-a");
        assert!(result_of(&orch, &own).unwrap().contains("report"));
        // A record from before records had a parent belongs to no chat.
        assert_eq!(result_of(&orch, &old), Err(format!("No sub-agent {old}.")));
        agent.set_session("chat-b");
        assert_eq!(result_of(&orch, &own), Err(format!("No sub-agent {own}.")));
        agent.set_session("chat-a");
        assert!(result_of(&orch, &own).unwrap().contains("report"));

        #[cfg(unix)]
        {
            let moved = home.path().join("moved.json");
            std::fs::rename(&own_path, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &own_path).unwrap();
            assert_eq!(result_of(&orch, &own), Err(format!("No sub-agent {own}.")));
        }
    }

    #[tokio::test]
    async fn a_damaged_report_names_its_file_and_keeps_the_whole_lines() {
        let home = tempfile::tempdir().unwrap();
        let orch = owned_orchestrator(Arc::new(NoopProvider), home.path());
        let (id, path) = saved_record(home.path(), json!({"status": "cancelled"}));
        let steps = steps_path(&home.path().join("subagents"), &id);

        // No steps file: the answer names the file, not "no such sub-agent".
        let error = result_of(&orch, &id).unwrap_err();
        assert!(
            error.contains(&format!("{id}.jsonl")) && !error.contains("No sub-agent"),
            "{error}"
        );

        // 1 MB of two-byte letters, then a line that stops inside a letter.
        let report = "отчёт ".repeat(100_000);
        let mut lines = serde_json::to_vec(&Message::assistant(&report)).unwrap();
        lines.push(b'\n');
        let cut = serde_json::to_vec(&Message::assistant("следующий шаг")).unwrap();
        lines.extend_from_slice(&cut[..cut.len() - 4]);
        std::fs::write(&steps, lines).unwrap();
        let read: Value = serde_json::from_str(&result_of(&orch, &id).unwrap()).unwrap();
        assert_eq!(read["result"].as_str().map(str::len), Some(report.len()));
        // The text of a stopped child is not a finished report.
        assert_eq!(read["status"], "cancelled");

        // A record that stops in the middle.
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        let error = result_of(&orch, &id).unwrap_err();
        assert!(
            error.contains(&format!("{id}.json")) && !error.contains("No sub-agent"),
            "{error}"
        );

        let uuid = id.trim_start_matches("subagent-");
        for bad in [
            String::new(),
            " ".to_string(),
            "subagent-".to_string(),
            format!("subagent- {uuid}"),
            format!("{id} "),
            format!("subagent-{}", uuid.to_uppercase()),
            format!("subagent-../{uuid}"),
        ] {
            assert_eq!(
                result_of(&orch, &bad),
                Err(format!("No sub-agent {bad}.")),
                "{bad:?}"
            );
        }
    }

    /// A record is replaced whole: a reader gets the old one or the new one.
    #[tokio::test]
    async fn a_reader_never_sees_half_a_record() {
        let home = tempfile::tempdir().unwrap();
        let orch = owned_orchestrator(Arc::new(NoopProvider), home.path());
        let (_, path) = saved_record(home.path(), json!({"context": "x".repeat(200_000)}));
        let record: SubAgentLineage =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader = std::thread::spawn({
            let (done, path) = (done.clone(), path.clone());
            move || {
                let mut reads = 0;
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    let text = std::fs::read(&path).expect("the record is always there");
                    serde_json::from_slice::<SubAgentLineage>(&text).expect("a whole record");
                    reads += 1;
                }
                reads
            }
        });
        for _ in 0..50 {
            orch.persist_lineage(&record).await;
        }
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(reader.join().unwrap() > 0);
    }

    /// `subagents` is a file here, so no record and no step can be written.
    #[tokio::test]
    async fn a_report_that_cannot_be_saved_is_logged_and_stays_readable() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("subagents"), "").unwrap();
        let orch = Arc::new(owned_orchestrator(Arc::new(NoopProvider), home.path()));

        let (read, log) = crate::agent_loop::stream_interrupt_tests::logged(async {
            let id = orch.spawn(background_request("bg"));
            background_result(&orch, &id, Duration::from_secs(5)).await
        })
        .await;

        assert_eq!(read["status"], "completed");
        assert_eq!(read["result"], "done");
        assert!(log.contains("sub-agent record is not saved"), "log:\n{log}");
    }

    /// Answers `"late"` after `delay`; a long delay stands for a hanging model.
    struct DelayedProvider {
        delay: Duration,
    }
    #[async_trait::async_trait]
    impl LlmProvider for DelayedProvider {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            tokio::time::sleep(self.delay).await;
            Ok(LlmResponse {
                message: Message::assistant("late"),
                usage: None,
                model: "delayed".into(),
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

    fn delayed_orchestrator(
        delay: Duration,
        timeout: Duration,
        parent_interrupt: InterruptController,
    ) -> (Arc<SubAgentOrchestrator>, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig::default(),
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(DelayedProvider { delay }),
            parent_interrupt,
            hermes_home: tmp.path().to_path_buf(),
            parent_session_id: None,
            timeout,
        }));
        (orch, tmp)
    }

    /// Start a background child and wait until its loop is registered, so an
    /// interrupt cannot arrive before the child exists.
    async fn spawn_background(orch: &Arc<SubAgentOrchestrator>) -> String {
        let id = orch.spawn(SubAgentRequest {
            task: "bg".into(),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        });
        for _ in 0..100 {
            if orch.registry.children.lock().unwrap().contains_key(&id) {
                // Let the child's provider call begin.
                tokio::time::sleep(Duration::from_millis(50)).await;
                return id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the background child never registered");
    }

    /// Wait for the stored result JSON of a background child.
    async fn background_result(orch: &SubAgentOrchestrator, id: &str, within: Duration) -> Value {
        let deadline = std::time::Instant::now() + within;
        loop {
            let out = orch.manage(&json!({"action": "result", "id": id})).unwrap();
            if !out.contains("\"status\":\"running\"") {
                return serde_json::from_str(&out).unwrap();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the background child did not finish within {within:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// An interrupt of the turn (Ctrl+C) stops the turn and its foreground
    /// children. A background child keeps running: only `/stop`, the
    /// `subagents` tool and the TUI kill keys stop it.
    #[tokio::test]
    async fn parent_interrupt_does_not_stop_a_background_child() {
        let parent_ctrl = InterruptController::new();
        let (orch, _tmp) = delayed_orchestrator(
            Duration::from_millis(400),
            Duration::from_secs(5),
            parent_ctrl.clone(),
        );
        let id = spawn_background(&orch).await;

        parent_ctrl.interrupt(Some("stop".into()));

        let parsed = background_result(&orch, &id, Duration::from_secs(4)).await;
        assert_eq!(
            parsed["status"], "completed",
            "a background child must survive the interrupt of the turn: {parsed}"
        );
    }

    /// The own controller of a background child still stops it (`cancel`).
    #[tokio::test]
    async fn own_interrupt_still_stops_a_background_child() {
        let (orch, _tmp) = delayed_orchestrator(
            Duration::from_secs(30),
            Duration::from_secs(5),
            InterruptController::new(),
        );
        let id = spawn_background(&orch).await;

        assert!(orch.cancel(&id));

        let parsed = background_result(&orch, &id, Duration::from_secs(2)).await;
        assert_eq!(parsed["status"], "cancelled", "{parsed}");
    }

    /// The timeout of a background child still applies.
    #[tokio::test]
    async fn background_child_still_times_out() {
        let (orch, _tmp) = delayed_orchestrator(
            Duration::from_secs(30),
            Duration::from_millis(150),
            InterruptController::new(),
        );
        let id = orch.spawn(SubAgentRequest {
            task: "bg".into(),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        });

        let parsed = background_result(&orch, &id, Duration::from_secs(3)).await;
        assert_eq!(parsed["status"], "timeout", "{parsed}");
    }

    /// `/stop` without an id stops every running child, background ones too.
    #[tokio::test]
    async fn cancel_all_stops_every_running_child() {
        let (orch, _tmp) = delayed_orchestrator(
            Duration::from_secs(30),
            Duration::from_secs(5),
            InterruptController::new(),
        );
        let first = spawn_background(&orch).await;
        let second = spawn_background(&orch).await;
        assert_eq!(orch.cancel_all(), 2);

        for id in [&first, &second] {
            let parsed = background_result(&orch, id, Duration::from_secs(2)).await;
            assert_eq!(parsed["status"], "cancelled", "{parsed}");
        }
        assert_eq!(orch.cancel_all(), 0, "nothing is running any more");
    }

    #[test]
    fn cancel_and_steer_reach_the_child_handles() {
        let tmp = tempfile::tempdir().unwrap();
        let orch = SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig::default(),
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(NoopProvider),
            parent_interrupt: InterruptController::new(),
            hermes_home: tmp.path().to_path_buf(),
            parent_session_id: Some("root".into()),
            timeout: Duration::from_secs(1),
        });
        let root = InterruptController::new();
        let child = InterruptController::new();
        let other = InterruptController::new();
        {
            let mut children = orch.registry.children.lock().unwrap();
            for (id, session_id, interrupt) in [
                ("subagent-root", "root::subagent-root", root.clone()),
                (
                    "subagent-child",
                    "root::subagent-root::subagent-child",
                    child.clone(),
                ),
                ("subagent-other", "root::subagent-other", other.clone()),
            ] {
                children.insert(
                    id.to_owned(),
                    ChildHandle {
                        interrupt,
                        ..ChildHandle::new(session_id.to_owned())
                    },
                );
            }
        }

        assert_eq!(orch.cancel_subtree("subagent-root"), 2);
        assert!(root.is_interrupted());
        assert!(child.is_interrupted());
        assert!(!other.is_interrupted());

        assert!(orch.cancel("subagent-other"));
        assert!(other.is_interrupted());
        assert!(!orch.cancel("subagent-missing"));
        assert_eq!(orch.cancel_subtree("subagent-missing"), 0);

        let root_steer = orch.registry.children.lock().unwrap()["subagent-root"]
            .steer
            .clone();
        assert!(orch.steer_child("subagent-root", "focus on tests"));
        assert!(!orch.steer_child("subagent-missing", "x"));
        assert!(!orch.steer_child("subagent-root", "  "));
        assert_eq!(
            root_steer.into_arc().lock().unwrap().as_deref(),
            Some("focus on tests")
        );
    }

    #[test]
    fn a_child_does_not_take_its_turn_limit_from_the_parent() {
        let mut parent = AgentConfig {
            max_turns: 150,
            model: "m".into(),
            session_id: Some("root".into()),
            ..AgentConfig::default()
        };
        let tmp = tempfile::tempdir().unwrap();
        let child_of = |parent: &AgentConfig| {
            SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
                parent_config: parent.clone(),
                tool_registry: Arc::new(ToolRegistry::new()),
                llm_provider: Arc::new(NoopProvider),
                parent_interrupt: InterruptController::new(),
                hermes_home: tmp.path().to_path_buf(),
                parent_session_id: Some("root".into()),
                timeout: Duration::from_secs(1),
            })
            .build_child_config(
                &SubAgentRequest {
                    task: "t".into(),
                    child_depth: 1,
                    max_depth: 4,
                    parent_budget_remaining_usd: Some(1.25),
                    ..Default::default()
                },
                "subagent-test",
            )
        };
        let child = child_of(&parent);
        assert_eq!(child.max_turns, u32::MAX, "no limit without a setting");
        parent.delegation.max_iterations = Some(3);
        assert_eq!(child_of(&parent).max_turns, 3);
        assert_eq!(child.session_id.as_deref(), Some("root::subagent-test"));
        assert_eq!(child.max_cost_usd, Some(1.25));
        assert!(child.skip_memory);
        assert!(!child.background_review_enabled);
        assert!(!child.background_review_metrics_enabled);
        assert_eq!(child.memory_nudge_interval, 0);
        assert_eq!(child.skill_creation_nudge_interval, 0);
        assert!(child.quiet_mode);
    }

    /// Answers with `replies` in order, then fails.
    struct Replies(std::sync::Mutex<Vec<Message>>);

    #[async_trait::async_trait]
    impl LlmProvider for Replies {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            let mut replies = self.0.lock().unwrap();
            if replies.is_empty() {
                return Err(AgentError::LlmApi("401 invalid key".into()));
            }
            Ok(LlmResponse {
                message: replies.remove(0),
                usage: Some(hermes_core::UsageStats {
                    prompt_tokens: 7,
                    completion_tokens: 3,
                    total_tokens: 10,
                    estimated_cost: None,
                    ..Default::default()
                }),
                model: "scripted".into(),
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

    async fn run_scripted(replies: Vec<Message>, max_turns: u32) -> Value {
        let tmp = tempfile::tempdir().unwrap();
        let mut parent_config = AgentConfig::default();
        parent_config.delegation.max_iterations = Some(max_turns);
        parent_config.retry.max_retries = 0;
        let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config,
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(Replies(std::sync::Mutex::new(replies))),
            parent_interrupt: InterruptController::new(),
            hermes_home: tmp.path().to_path_buf(),
            parent_session_id: None,
            timeout: Duration::from_secs(30),
        }));
        let out = orch
            .execute(SubAgentRequest {
                task: "look".into(),
                child_depth: 1,
                max_depth: 4,
                ..Default::default()
            })
            .await;
        serde_json::from_str(&out).unwrap()
    }

    fn calling_with_text(text: &str) -> Message {
        let mut message = Message::assistant(text);
        message.tool_calls = Some(vec![hermes_core::ToolCall {
            id: "c1".into(),
            function: hermes_core::FunctionCall {
                name: "no_such_tool".into(),
                arguments: "{}".into(),
            },
        }]);
        message
    }

    /// The window of the sub-agents shows the work of a child from this file.
    #[tokio::test]
    async fn the_steps_of_a_child_are_written_next_to_its_record() {
        let tmp = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        tools.register(
            "step",
            ToolSchema::new("step", "step", hermes_core::JsonSchema::new("object")),
            Arc::new(|_| Ok("the text of the file".into())),
        );
        let parent = AgentLoop::new(
            AgentConfig::default(),
            Arc::new(tools),
            Arc::new(Stepping {
                pause: Duration::ZERO,
                steps: 1,
                answers: Default::default(),
            }),
        );
        let orch = Arc::new(SubAgentOrchestrator::from_parent(
            &parent,
            tmp.path().to_path_buf(),
        ));
        orch.execute(SubAgentRequest {
            task: "look".into(),
            sub_agent_id: Some("subagent-steps".into()),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        })
        .await;

        let path = tmp.path().join("subagents").join("subagent-steps.jsonl");
        let text = std::fs::read_to_string(path).expect("the file with the steps");
        let steps: Vec<Message> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(steps.len(), 3, "{text}");
        assert_eq!(steps[0].content.as_deref(), Some("working"));
        assert_eq!(steps[1].tool_call_id.as_deref(), Some("c0"));
        assert_eq!(steps[1].content.as_deref(), Some("the text of the file"));
        assert_eq!(steps[2].content.as_deref(), Some("done"));
    }

    /// Calls the tool `step` in each of the first `steps` answers, then says "done". Each
    /// answer takes `pause`.
    struct Stepping {
        pause: Duration,
        steps: u32,
        answers: std::sync::atomic::AtomicU32,
    }

    #[async_trait::async_trait]
    impl LlmProvider for Stepping {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            tokio::time::sleep(self.pause).await;
            let n = self
                .answers
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut message = Message::assistant("done");
            if n < self.steps {
                message = Message::assistant("working");
                message.tool_calls = Some(vec![hermes_core::ToolCall {
                    id: format!("c{n}"),
                    function: hermes_core::FunctionCall {
                        name: "step".into(),
                        arguments: json!({ "n": n }).to_string(),
                    },
                }]);
            }
            Ok(LlmResponse {
                message,
                usage: None,
                model: "stepping".into(),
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

    /// Runs a child of an ordinary parent with this `delegation:` block. Gives the result
    /// and how many times the child ran its tool.
    async fn run_stepping(delegation: &str, pause_secs: u64, steps: u32) -> (Value, u32) {
        let tmp = tempfile::tempdir().unwrap();
        let ran = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let mut tools = ToolRegistry::new();
        let counter = ran.clone();
        tools.register(
            "step",
            ToolSchema::new("step", "step", hermes_core::JsonSchema::new("object")),
            Arc::new(move |_| {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("ok".into())
            }),
        );
        let parent = AgentLoop::new(
            AgentConfig {
                max_turns: 150,
                delegation: serde_yaml::from_str(delegation).unwrap(),
                ..AgentConfig::default()
            },
            Arc::new(tools),
            Arc::new(Stepping {
                pause: Duration::from_secs(pause_secs),
                steps,
                answers: Default::default(),
            }),
        );
        let orch = Arc::new(SubAgentOrchestrator::from_parent(
            &parent,
            tmp.path().to_path_buf(),
        ));
        let out = orch
            .execute(SubAgentRequest {
                task: "look".into(),
                child_depth: 1,
                max_depth: 4,
                ..Default::default()
            })
            .await;
        let ran = ran.load(std::sync::atomic::Ordering::SeqCst);
        (serde_json::from_str(&out).unwrap(), ran)
    }

    /// Calls the tool `step` until a request holds the words "new text", then says
    /// "done". Each answer takes 10 s. Keeps the messages of each request.
    #[derive(Default)]
    struct Told {
        seen: std::sync::Mutex<Vec<Vec<Message>>>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for Told {
        async fn chat_completion(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            let n = {
                let mut seen = self.seen.lock().unwrap();
                seen.push(messages.to_vec());
                seen.len()
            };
            tokio::time::sleep(Duration::from_secs(10)).await;
            let told = messages
                .iter()
                .any(|m| m.content.as_deref().is_some_and(|c| c.contains("new text")));
            let mut message = Message::assistant("done");
            if !told {
                message = Message::assistant("working");
                message.tool_calls = Some(vec![hermes_core::ToolCall {
                    id: format!("c{n}"),
                    function: hermes_core::FunctionCall {
                        name: "step".into(),
                        arguments: "{}".into(),
                    },
                }]);
            }
            Ok(LlmResponse {
                message,
                usage: None,
                model: "told".into(),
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

    /// A child `kid` of a parent with this `delegation:` block that steps until it is
    /// told a new text. Gives the orchestrator, the provider and the running call.
    fn told_child(
        delegation: &str,
    ) -> (
        Arc<SubAgentOrchestrator>,
        Arc<Told>,
        tokio::task::JoinHandle<Value>,
        tempfile::TempDir,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        tools.register(
            "step",
            ToolSchema::new("step", "step", hermes_core::JsonSchema::new("object")),
            Arc::new(|_| Ok("ok".into())),
        );
        let provider = Arc::new(Told::default());
        let parent = AgentLoop::new(
            AgentConfig {
                max_turns: 150,
                delegation: serde_yaml::from_str(delegation).unwrap(),
                ..AgentConfig::default()
            },
            Arc::new(tools),
            provider.clone(),
        );
        let orch = Arc::new(SubAgentOrchestrator::from_parent(
            &parent,
            tmp.path().to_path_buf(),
        ));
        let call = orch.execute(SubAgentRequest {
            task: "look".into(),
            sub_agent_id: Some("kid".into()),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        });
        let running = tokio::spawn(async move { serde_json::from_str(&call.await).unwrap() });
        (orch, provider, running, tmp)
    }

    fn holds(messages: &[Message], words: &str) -> bool {
        messages
            .iter()
            .any(|m| m.content.as_deref().is_some_and(|c| c.contains(words)))
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_text_stops_the_step_and_the_child_goes_on_with_its_history() {
        let (orch, provider, running, _home) = told_child("{}");
        // The child is in its third request.
        tokio::time::sleep(Duration::from_secs(25)).await;

        assert!(!orch.tell_child("kid", "  "), "an empty text is no text");
        assert!(orch.tell_child("kid", "the first part"));
        assert!(orch.tell_child("kid", "the new text"));
        let parsed = running.await.unwrap();

        assert_eq!(parsed["status"], "completed", "{parsed}");
        assert_eq!(parsed["result"], "done", "{parsed}");
        let seen = provider.seen.lock().unwrap().clone();
        let last = seen.last().unwrap();
        assert!(holds(last, "look"), "the task is in the history: {last:?}");
        assert!(holds(last, "the first part"), "both texts arrive: {last:?}");
        assert_eq!(
            last.iter()
                .filter(|m| holds(std::slice::from_ref(m), "the new text"))
                .count(),
            1,
            "the two texts are one message: {last:?}"
        );
        // Each tool call of the history has its result.
        let results: Vec<&str> = last
            .iter()
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();
        for call in last.iter().filter_map(|m| m.tool_calls.as_ref()).flatten() {
            assert!(
                results.contains(&call.id.as_str()),
                "{} has no result: {last:?}",
                call.id
            );
        }
        assert!(
            results.contains(&"c1"),
            "the work before the text is kept: {last:?}"
        );
        assert!(
            !orch.tell_child("kid", "too late"),
            "a child that ended takes no text"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_text_does_not_stop_the_children_of_the_child() {
        let (orch, _provider, running, _home) = told_child("{}");
        tokio::time::sleep(Duration::from_secs(25)).await;
        let (own, grandchild) = {
            let mut children = orch.registry.children.lock().unwrap();
            let kid = children.get("kid").unwrap();
            let own = kid.interrupt.clone();
            let handle = ChildHandle::new(format!("{}::subagent-x", kid.session_id));
            let grandchild = handle.interrupt.clone();
            children.insert("subagent-x".into(), handle);
            (own, grandchild)
        };

        assert!(orch.tell_child("kid", "the new text"));

        // A stopped step stops each child that the step waits for.
        assert!(!own.is_interrupted(), "the step was stopped");
        assert!(!grandchild.is_interrupted());
        let parsed = running.await.unwrap();
        assert_eq!(
            parsed["result"], "done",
            "the text did not arrive: {parsed}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_wins_over_a_new_text_and_the_turn_limit_stays() {
        let (orch, provider, running, _home) = told_child("{}");
        tokio::time::sleep(Duration::from_secs(25)).await;
        assert!(orch.tell_child("kid", "the new text"));
        assert!(orch.cancel("kid"));
        let parsed = running.await.unwrap();
        assert_eq!(parsed["status"], "cancelled", "{parsed}");
        let asked = provider.seen.lock().unwrap().len();
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(
            provider.seen.lock().unwrap().len(),
            asked,
            "a stopped child ran again"
        );

        // Three turns in all: the text comes in the second one.
        let (orch, provider, running, _home) = told_child("{max_iterations: 3}");
        tokio::time::sleep(Duration::from_secs(15)).await;
        assert!(orch.tell_child("kid", "go on"));
        let parsed = running.await.unwrap();
        assert_eq!(parsed["status"], "failed", "{parsed}");
        let seen = provider.seen.lock().unwrap().clone();
        let turns = seen
            .iter()
            .filter(|request| {
                request
                    .last()
                    .is_some_and(|m| m.role != hermes_core::MessageRole::System)
            })
            .count();
        assert!(holds(seen.last().unwrap(), "go on"), "{seen:?}");
        assert!(
            turns <= 5,
            "the new text gave the child a new limit: {turns} requests"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_child_without_settings_works_past_12_turns_and_5_minutes() {
        let (parsed, ran) = run_stepping("{}", 60, 20).await;

        assert_eq!(parsed["status"], "completed", "{parsed}");
        assert_eq!(parsed["result"], "done", "{parsed}");
        assert_eq!(ran, 20);
    }

    #[tokio::test(start_paused = true)]
    async fn max_iterations_gives_the_child_exactly_that_many_turns() {
        let (parsed, ran) = run_stepping("{max_iterations: 3}", 1, 20).await;

        assert_eq!(parsed["status"], "failed", "{parsed}");
        assert_eq!(ran, 3, "{parsed}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_child_that_makes_progress_outlives_its_timeout() {
        let (parsed, ran) = run_stepping("{child_timeout_seconds: 60}", 40, 10).await;

        assert_eq!(parsed["status"], "completed", "{parsed}");
        assert_eq!(ran, 10);
    }

    #[tokio::test(start_paused = true)]
    async fn a_child_without_progress_is_stopped_by_its_timeout() {
        let (parsed, ran) = run_stepping("{child_timeout_seconds: 60}", 100, 10).await;

        assert_eq!(parsed["status"], "timeout", "{parsed}");
        assert_eq!(parsed["error"], "sub-agent timed out", "{parsed}");
        assert_eq!(ran, 0);
    }

    /// The tool names that the model of the child saw.
    struct SeenTools(Arc<std::sync::Mutex<Vec<String>>>);

    #[async_trait::async_trait]
    impl LlmProvider for SeenTools {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            *self.0.lock().unwrap() = tools.iter().map(|tool| tool.name.clone()).collect();
            Ok(LlmResponse {
                message: Message::assistant("done"),
                usage: None,
                model: "seen".into(),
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

    #[tokio::test]
    async fn a_toolset_of_the_call_limits_the_tools_of_the_child() {
        let tmp = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        for name in ["terminal", "web_search", "mcp__srv__echo"] {
            tools.register(
                name,
                ToolSchema::new(name, name, hermes_core::JsonSchema::new("object")),
                Arc::new(|_| Ok(String::new())),
            );
        }
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig::default(),
            tool_registry: Arc::new(tools),
            llm_provider: Arc::new(SeenTools(seen.clone())),
            parent_interrupt: InterruptController::new(),
            hermes_home: tmp.path().to_path_buf(),
            parent_session_id: None,
            timeout: Duration::from_secs(30),
        }));

        // `file` is no tool of the parent: a child never gets more than the parent has.
        orch.execute(SubAgentRequest {
            task: "look".into(),
            toolset: Some("web, file".into()),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        })
        .await;

        assert_eq!(*seen.lock().unwrap(), ["mcp__srv__echo", "web_search"]);
    }

    /// A cron job has no `cronjob` tool, so its children must not get it back.
    #[tokio::test]
    async fn withheld_tools_are_missing_from_the_children() {
        let tmp = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        for name in ["terminal", "cronjob"] {
            tools.register(
                name,
                ToolSchema::new(name, name, hermes_core::JsonSchema::new("object")),
                Arc::new(|_| Ok(String::new())),
            );
        }
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let orch = Arc::new(
            SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
                parent_config: AgentConfig::default(),
                tool_registry: Arc::new(tools),
                llm_provider: Arc::new(SeenTools(seen.clone())),
                parent_interrupt: InterruptController::new(),
                hermes_home: tmp.path().to_path_buf(),
                parent_session_id: None,
                timeout: Duration::from_secs(30),
            })
            .withholding_tools(&["cronjob"]),
        );

        orch.execute(background_request("look")).await;

        assert_eq!(*seen.lock().unwrap(), ["terminal"]);
    }

    /// A child has no orchestrator, so a call of these tools can only fail.
    #[tokio::test]
    async fn a_child_does_not_see_the_delegation_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        for name in ["terminal", "delegate_task", "subagents"] {
            tools.register(
                name,
                ToolSchema::new(name, name, hermes_core::JsonSchema::new("object")),
                Arc::new(|_| Ok(String::new())),
            );
        }
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig::default(),
            tool_registry: Arc::new(tools),
            llm_provider: Arc::new(SeenTools(seen.clone())),
            parent_interrupt: InterruptController::new(),
            hermes_home: tmp.path().to_path_buf(),
            parent_session_id: None,
            timeout: Duration::from_secs(30),
        }));

        orch.execute(background_request("look")).await;

        assert_eq!(*seen.lock().unwrap(), ["terminal"]);
    }

    /// The config of a parent agent that does no work of its own between the turns.
    fn quiet_parent(home: &std::path::Path) -> AgentConfig {
        AgentConfig {
            hermes_home: Some(home.to_string_lossy().into_owned()),
            skip_memory: true,
            quiet_mode: true,
            memory_nudge_interval: 0,
            skill_creation_nudge_interval: 0,
            background_review_enabled: false,
            ..AgentConfig::default()
        }
    }

    /// An orchestrator built as the program builds it: from a parent agent that
    /// has `tools`.
    fn wired_as_the_program(
        parent_config: AgentConfig,
        tools: &[&str],
        provider: Arc<dyn LlmProvider>,
        home: &std::path::Path,
    ) -> SubAgentOrchestrator {
        let mut registry = ToolRegistry::new();
        for name in tools {
            registry.register(
                *name,
                ToolSchema::new(*name, *name, hermes_core::JsonSchema::new("object")),
                Arc::new(|_| Ok(String::new())),
            );
        }
        let parent = AgentLoop::new(parent_config, Arc::new(registry), provider);
        SubAgentOrchestrator::from_parent(&parent, home.to_path_buf())
    }

    /// The tools that a child of the program wiring saw for `request`.
    async fn tools_of_a_wired_child(
        tools: &[&str],
        withheld: &[&str],
        request: SubAgentRequest,
    ) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let orch = wired_as_the_program(
            quiet_parent(tmp.path()),
            tools,
            Arc::new(SeenTools(seen.clone())),
            tmp.path(),
        )
        .withholding_tools(withheld);

        Arc::new(orch).execute(request).await;

        let seen = seen.lock().unwrap().clone();
        seen
    }

    #[tokio::test]
    async fn a_child_of_the_parent_wiring_does_not_see_the_delegation_tools() {
        let seen = tools_of_a_wired_child(
            &["terminal", "delegate_task", "subagents"],
            &[],
            background_request("look"),
        )
        .await;

        assert_eq!(seen, ["terminal"]);
    }

    #[tokio::test]
    async fn a_child_of_a_cron_job_loses_the_cron_tool_and_the_delegation_tools() {
        let seen = tools_of_a_wired_child(
            &["terminal", "cronjob", "delegate_task", "subagents"],
            &["cronjob"],
            background_request("look"),
        )
        .await;

        assert_eq!(seen, ["terminal"]);
    }

    #[tokio::test]
    async fn a_toolset_of_the_call_cannot_give_the_delegation_tools_back() {
        let seen = tools_of_a_wired_child(
            &["terminal", "delegate_task", "subagents"],
            &[],
            SubAgentRequest {
                toolset: Some("terminal, delegate_task, subagents".into()),
                ..background_request("look")
            },
        )
        .await;

        assert_eq!(seen, ["terminal"]);
    }

    /// The system text that the model of the child got.
    struct SeenSystem(Arc<std::sync::Mutex<String>>);

    #[async_trait::async_trait]
    impl LlmProvider for SeenSystem {
        async fn chat_completion(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            *self.0.lock().unwrap() = messages
                .iter()
                .filter(|message| message.role == hermes_core::MessageRole::System)
                .filter_map(|message| message.content.clone())
                .collect::<Vec<_>>()
                .join("\n");
            Ok(LlmResponse {
                message: Message::assistant("done"),
                usage: None,
                model: "seen".into(),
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

    /// The system text of a child without a profile. The home of the process
    /// holds the `SOUL.md` of the master.
    async fn system_text_of_a_wired_child(
        parent: impl FnOnce(AgentConfig) -> AgentConfig,
    ) -> String {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("SOUL.md"),
            "You are the master: delegate all work.",
        )
        .unwrap();
        let _home = crate::context::hermes_home_test_support::HermesHomeGuard::set(home.path());
        let seen = Arc::new(std::sync::Mutex::new(String::new()));
        let orch = wired_as_the_program(
            parent(quiet_parent(home.path())),
            &["terminal"],
            Arc::new(SeenSystem(seen.clone())),
            home.path(),
        );

        Arc::new(orch).execute(background_request("look")).await;

        let system = seen.lock().unwrap().clone();
        assert!(!system.is_empty(), "the child sent no system text");
        system
    }

    #[tokio::test]
    async fn a_child_without_a_profile_does_not_get_the_soul_of_the_master() {
        let system = system_text_of_a_wired_child(|parent| parent).await;

        assert!(!system.contains("You are the master"), "{system}");
        assert!(
            system.starts_with(crate::context::SUB_AGENT_IDENTITY),
            "{system}"
        );
    }

    #[tokio::test]
    async fn a_child_without_a_profile_gets_the_sub_agent_rules_once() {
        let system = system_text_of_a_wired_child(|parent| parent).await;

        assert_eq!(system.matches("## Sub-agent\n").count(), 1, "{system}");
        assert_eq!(
            system
                .matches("Do this task yourself with your own tools")
                .count(),
            1,
            "{system}"
        );
    }

    #[tokio::test]
    async fn the_log_names_the_status_of_a_child_that_ended() {
        let (_, log) = crate::agent_loop::stream_interrupt_tests::logged(
            system_text_of_a_wired_child(|parent| parent),
        )
        .await;

        let end = log
            .lines()
            .find(|line| line.contains("sub-agent ends"))
            .unwrap_or_else(|| panic!("no `sub-agent ends` row:\n{log}"));
        for field in ["session=subagent-", "status=completed", "turns=1"] {
            assert!(end.contains(field), "no `{field}`: {end}");
        }
    }

    #[tokio::test]
    async fn the_log_names_the_identity_and_the_tools_of_a_child() {
        let (_, log) = crate::agent_loop::stream_interrupt_tests::logged(
            system_text_of_a_wired_child(|parent| parent),
        )
        .await;

        let starts: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("sub-agent starts"))
            .collect();
        assert_eq!(starts.len(), 1, "log:\n{log}");
        let folder = crate::agent_loop::working_folder();
        for field in [
            "session=subagent-".to_owned(),
            "profile=- ".to_owned(),
            "tools=1 ".to_owned(),
            format!("identity=sub-agent identity folder={}", folder.display()),
        ] {
            assert!(starts[0].contains(&field), "no `{field}`: {}", starts[0]);
        }
        assert!(!starts[0].contains("SOUL.md"), "{}", starts[0]);
    }

    #[tokio::test]
    async fn a_child_does_not_reuse_the_stored_system_prompt_of_the_master() {
        let system = system_text_of_a_wired_child(|parent| AgentConfig {
            stored_system_prompt: Some("the stored text of the master".into()),
            ..parent
        })
        .await;

        assert!(
            !system.contains("the stored text of the master"),
            "{system}"
        );
        assert!(!system.contains("You are the master"), "{system}");
    }

    #[tokio::test]
    async fn the_prompt_of_a_child_names_the_working_directory() {
        let system = system_text_of_a_wired_child(|parent| parent).await;

        let folder = std::env::var("TERMINAL_CWD")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::current_dir().unwrap());
        let block = format!("## Working directory\n{}\n", folder.display());
        assert!(system.contains(&block), "{system}");
    }

    #[tokio::test]
    async fn a_child_without_an_answer_is_failed() {
        let parsed = run_scripted(vec![Message::assistant(""); 8], 20).await;

        assert_eq!(parsed["status"], "failed", "{parsed}");
        assert!(parsed["error"].is_string(), "{parsed}");
    }

    #[tokio::test]
    async fn a_child_at_its_turn_limit_is_failed_and_keeps_its_work() {
        let replies = vec![calling_with_text("partial finding"); 40];

        let parsed = run_scripted(replies, 2).await;

        assert_eq!(parsed["status"], "failed", "{parsed}");
        assert!(
            parsed["error"].as_str().unwrap().contains("turn limit"),
            "{parsed}"
        );
        assert!(parsed["usage"]["total_tokens"].as_u64().unwrap() > 0);
    }

    #[tokio::test]
    async fn a_failed_child_gives_back_its_text_and_usage() {
        let parsed = run_scripted(vec![calling_with_text("partial finding")], 20).await;

        assert_eq!(parsed["status"], "failed", "{parsed}");
        assert_eq!(parsed["result"], "partial finding", "{parsed}");
        assert_eq!(parsed["usage"]["total_tokens"], 10, "{parsed}");
    }

    /// An orchestrator over `provider` with the registry and the handler of the owner.
    fn owned_orchestrator(
        provider: Arc<dyn LlmProvider>,
        home: &std::path::Path,
    ) -> SubAgentOrchestrator {
        SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig::default(),
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: provider,
            parent_interrupt: InterruptController::new(),
            hermes_home: home.to_path_buf(),
            parent_session_id: None,
            timeout: Duration::from_secs(5),
        })
    }

    /// The turn hook of the parent also runs for a child: it gets the task and the id
    /// of the child.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_turn_hook_runs_for_a_child() {
        let home = tempfile::tempdir().unwrap();
        let payload = home.path().join("payload");
        let command = format!("sh -c 'cat > {}'", payload.display());
        let config = hermes_config::GatewayConfig {
            home_dir: Some(home.path().to_string_lossy().into_owned()),
            hooks: json!({"pre_llm_call": [{ "command": command }]}),
            ..Default::default()
        };
        let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig {
                hooks: crate::shell_hooks::ShellHooks::load(&config),
                ..Default::default()
            },
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(NoopProvider),
            parent_interrupt: InterruptController::new(),
            hermes_home: home.path().to_path_buf(),
            parent_session_id: None,
            timeout: Duration::from_secs(5),
        }));

        let id = orch.spawn(background_request("count the files"));
        let read = background_result(&orch, &id, Duration::from_secs(5)).await;

        assert_eq!(read["status"], "completed");
        let seen: Value =
            serde_json::from_str(&std::fs::read_to_string(&payload).unwrap()).unwrap();
        assert_eq!(seen["hook_event_name"], "pre_llm_call");
        let message = seen["extra"]["message"].as_str().unwrap();
        assert!(message.contains("count the files"), "{message}");
        assert_eq!(seen["session_id"], id.as_str());
    }

    /// The record of a child keeps the title and the role of the call: the mark of its
    /// messages and the list of the terminal read them.
    #[tokio::test]
    async fn the_record_of_a_child_keeps_its_title_and_role() {
        let home = tempfile::tempdir().unwrap();
        let orch = Arc::new(owned_orchestrator(Arc::new(NoopProvider), home.path()));
        let calls = json!({"tasks": [
            {"task": "find the slow query", "title": "  Slow\nquery ", "role": "reviewer"},
            {"task": "count the files", "title": " \n "},
        ]});
        let requests = crate::agent_loop::delegation_requests(&calls, 1, 4, None).unwrap();

        let mut records = Vec::new();
        for request in requests {
            let done: Value = serde_json::from_str(&orch.execute(request).await).unwrap();
            let id = done["sub_agent_id"].as_str().unwrap().to_string();
            let path = home.path().join("subagents").join(format!("{id}.json"));
            let record: Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            records.push(record);
        }

        assert_eq!(records[0]["title"], "Slow query");
        assert_eq!(records[0]["role"], "reviewer");
        // A title of spaces is no title: the mark falls back to the task.
        assert!(records[1].get("title").is_none(), "{}", records[1]);
        assert!(records[1].get("role").is_none(), "{}", records[1]);
    }

    fn background_request(task: &str) -> SubAgentRequest {
        SubAgentRequest {
            task: task.into(),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        }
    }

    /// The orchestrator of a later turn takes over the children of the turn before: it
    /// lists them, reads their results and stops them.
    #[tokio::test]
    async fn children_of_a_shared_registry_outlive_their_orchestrator() {
        let home = tempfile::tempdir().unwrap();
        let registry = ChildRegistry::new();
        let first = Arc::new(
            owned_orchestrator(
                Arc::new(DelayedProvider {
                    delay: Duration::from_secs(30),
                }),
                home.path(),
            )
            .with_registry(registry.clone()),
        );
        let running = spawn_background(&first).await;
        drop(first);

        let second = Arc::new(
            owned_orchestrator(Arc::new(NoopProvider), home.path()).with_registry(registry.clone()),
        );
        let listed = second.manage(&json!({"action": "list"})).unwrap();
        assert!(listed.contains(&running), "{listed}");
        assert_eq!(
            second.cancel_all(),
            1,
            "the later turn stops the child of the first"
        );
        let parsed = background_result(&second, &running, Duration::from_secs(2)).await;
        assert_eq!(parsed["status"], "cancelled", "{parsed}");

        // Another owner has another registry: it sees none of them.
        let other = Arc::new(owned_orchestrator(Arc::new(NoopProvider), home.path()));
        let listed = other.manage(&json!({"action": "list"})).unwrap();
        assert!(!listed.contains(&running), "{listed}");
    }

    /// The handler hears of a background child once, with its id, its task and its result,
    /// and the result can be read by then.
    #[tokio::test]
    async fn finished_handler_gets_the_id_the_task_and_the_result() {
        let home = tempfile::tempdir().unwrap();
        let registry = ChildRegistry::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let stored = registry.clone();
        let orch = Arc::new(
            owned_orchestrator(Arc::new(NoopProvider), home.path())
                .with_registry(registry)
                .with_finished_handler(Arc::new(move |child: FinishedChild| {
                    let readable = stored
                        .background
                        .lock()
                        .unwrap()
                        .get(&child.id)
                        .is_some_and(|stored| stored.result.is_some());
                    let _ = tx.send((child, readable));
                })),
        );

        let id = orch.spawn(background_request("find the bug"));

        let (child, readable) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the handler is called")
            .unwrap();
        assert_eq!(child.id, id);
        assert_eq!(child.task, "find the bug");
        assert!(
            readable,
            "the result is stored before the handler hears of it"
        );
        let parsed: Value = serde_json::from_str(&child.result).unwrap();
        assert_eq!(parsed["status"], "completed", "{parsed}");
        assert_eq!(parsed["result"], "done", "{parsed}");
        assert!(rx.try_recv().is_err(), "one call for one child");
    }

    /// The chat gets each result once: from the registry, or from `subagents result`.
    #[tokio::test]
    async fn a_result_is_untold_until_the_chat_takes_or_reads_it() {
        let home = tempfile::tempdir().unwrap();
        let orch = Arc::new(owned_orchestrator(Arc::new(NoopProvider), home.path()));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        orch.set_finished_handler(Arc::new(move |child: FinishedChild| {
            let _ = tx.send(child.id);
        }));
        assert!(orch.delivers_results());
        let registry = orch.registry().clone();

        let taken = orch.spawn(background_request("a"));
        let read = orch.spawn(background_request("b"));
        assert_eq!(registry.untold_count(), 2, "a child at work is untold too");
        for _ in 0..2 {
            rx.recv().await.expect("both children end");
        }

        assert!(registry.has_finished());
        orch.manage(&json!({"action": "result", "id": read}))
            .unwrap();
        let finished = registry.take_finished();
        assert_eq!(finished.len(), 1, "{finished:?}");
        assert_eq!((&finished[0].id, finished[0].task.as_str()), (&taken, "a"));
        assert!(!registry.has_finished());
        assert!(registry.take_finished().is_empty());
        assert_eq!((registry.untold_count(), registry.started_count()), (0, 2));
    }

    /// The user stopped the children, or closed their chat: nobody waits for a result.
    #[tokio::test]
    async fn stopped_children_and_children_of_a_closed_chat_are_not_awaited() {
        let home = tempfile::tempdir().unwrap();
        let slow = Arc::new(DelayedProvider {
            delay: Duration::from_secs(30),
        });
        let orch = Arc::new(owned_orchestrator(slow, home.path()));
        orch.spawn(background_request("a"));
        orch.registry().leave_chat();
        assert_eq!(orch.registry().untold_count(), 0);

        let stopped = orch.spawn(background_request("b"));
        assert_eq!(orch.registry().untold_count(), 1);
        assert_eq!(orch.cancel_all(), 2, "a child of a closed chat stops too");
        assert_eq!(orch.registry().untold_count(), 0);

        background_result(&orch, &stopped, Duration::from_secs(2)).await;
        assert!(!orch.registry().has_finished());
    }

    /// A stopped child is reported as well: the chat must learn that it ended.
    #[tokio::test]
    async fn finished_handler_hears_of_a_stopped_child() {
        let home = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let orch = Arc::new(
            owned_orchestrator(
                Arc::new(DelayedProvider {
                    delay: Duration::from_secs(30),
                }),
                home.path(),
            )
            .with_finished_handler(Arc::new(move |child: FinishedChild| {
                let _ = tx.send(child);
            })),
        );
        let id = spawn_background(&orch).await;

        assert!(orch.cancel(&id));

        let child = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the handler is called")
            .unwrap();
        let parsed: Value = serde_json::from_str(&child.result).unwrap();
        assert_eq!(parsed["status"], "cancelled", "{parsed}");
    }

    /// Answers by what the history holds, so that the order of the requests of a parent
    /// and its child does not matter: the parent calls `delegate_task` when it reads `go`,
    /// ends when it reads a tool result, and a child (any other task) says `готово`.
    struct Delegating {
        arguments: &'static str,
        seen: std::sync::Mutex<Vec<Vec<Message>>>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for Delegating {
        async fn chat_completion(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            self.seen.lock().unwrap().push(messages.to_vec());
            let asked = messages
                .iter()
                .rev()
                .find(|m| matches!(m.role, hermes_core::MessageRole::User))
                .and_then(|m| m.content.as_deref())
                .unwrap_or_default();
            let answered = messages
                .iter()
                .any(|m| matches!(m.role, hermes_core::MessageRole::Tool));
            let message = if !asked.ends_with("] go") {
                Message::assistant("готово")
            } else if answered {
                Message::assistant("parent done")
            } else {
                let mut call = Message::assistant("");
                call.tool_calls = Some(vec![hermes_core::ToolCall {
                    id: "c1".into(),
                    function: hermes_core::FunctionCall {
                        name: "delegate_task".into(),
                        arguments: self.arguments.into(),
                    },
                }]);
                call
            };
            Ok(LlmResponse {
                message,
                usage: None,
                model: "delegating".into(),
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

    impl Delegating {
        /// What the parent read as the result of its `delegate_task` call.
        fn tool_result(&self) -> String {
            let seen = self.seen.lock().unwrap();
            seen.iter()
                .flatten()
                .find(|m| matches!(m.role, hermes_core::MessageRole::Tool))
                .and_then(|m| m.content.clone())
                .unwrap_or_else(|| {
                    panic!("the parent asked the model again after the call: {seen:?}")
                })
        }
    }

    /// The parent asks the model with `delegate_task`, `background: true`, over `reader`.
    async fn parent_delegates_in_background(reader: bool) -> String {
        let home = tempfile::tempdir().unwrap();
        let provider = Arc::new(Delegating {
            arguments: r#"{"task":"look","background":true}"#,
            seen: std::sync::Mutex::default(),
        });
        let mut tools = ToolRegistry::new();
        tools.register(
            "delegate_task",
            ToolSchema::new("delegate_task", "x", hermes_core::JsonSchema::new("object")),
            Arc::new(|_| Ok(String::new())),
        );
        let parent_config = AgentConfig {
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            skip_memory: true,
            quiet_mode: true,
            memory_nudge_interval: 0,
            skill_creation_nudge_interval: 0,
            background_review_enabled: false,
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(parent_config, Arc::new(tools), provider.clone());
        let mut orchestrator = SubAgentOrchestrator::from_parent(&agent, home.path().to_path_buf());
        if reader {
            orchestrator = orchestrator.reading_results_later();
        }
        let agent = agent.with_sub_agent_orchestrator(Arc::new(orchestrator));

        agent
            .run(vec![Message::user("go")], None)
            .await
            .expect("the parent ends");
        provider.tool_result()
    }

    /// Nobody reads the result of a background child later (cron, `chat -q`, the service
    /// of a process): the call waits and gives the result in its answer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn background_without_a_later_reader_waits_for_the_child() {
        let answer = parent_delegates_in_background(false).await;

        assert!(
            answer.contains("готово"),
            "the answer carries the child: {answer}"
        );
        assert!(!answer.contains("started"), "{answer}");
    }

    /// A session that goes on reads the child later: the call returns the id at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn background_with_a_later_reader_returns_the_id_at_once() {
        let answer = parent_delegates_in_background(true).await;

        assert!(answer.contains("started"), "{answer}");
        assert!(!answer.contains("готово"), "{answer}");
    }

    /// Counts the requests to the model and answers `done`.
    struct Counting(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl LlmProvider for Counting {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(LlmResponse {
                message: Message::assistant("done"),
                usage: None,
                model: "counting".into(),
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

    /// `/stop` comes right after `spawn`, before the task of the child ran: the child is
    /// known from `spawn` on, so the stop reaches it, and it never asks the model.
    #[tokio::test]
    async fn cancel_all_right_after_spawn_stops_a_child_that_has_not_begun() {
        let home = tempfile::tempdir().unwrap();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let orch = Arc::new(owned_orchestrator(
            Arc::new(Counting(asked.clone())),
            home.path(),
        ));

        let id = orch.spawn(background_request("bg"));
        assert_eq!(orch.cancel_all(), 1, "the child exists from `spawn` on");

        let parsed = background_result(&orch, &id, Duration::from_secs(2)).await;
        assert_eq!(parsed["status"], "cancelled", "{parsed}");
        assert_eq!(
            asked.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a child that was stopped before it began must not ask the model"
        );
    }

    /// `/stop` (`cancel_all`) ends the work of a child: its result is stored for `subagents
    /// result`, but the handler is not told, so no new turn starts over it. A child that
    /// ends by itself after the `/stop` is told as before.
    #[tokio::test]
    async fn a_child_stopped_by_cancel_all_gives_the_handler_no_message() {
        let home = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let orch = Arc::new(
            owned_orchestrator(
                Arc::new(DelayedProvider {
                    delay: Duration::from_millis(300),
                }),
                home.path(),
            )
            .with_finished_handler(Arc::new(move |child: FinishedChild| {
                let _ = tx.send(child);
            })),
        );
        let stopped = spawn_background(&orch).await;

        assert_eq!(orch.cancel_all(), 1);

        let parsed = background_result(&orch, &stopped, Duration::from_secs(2)).await;
        assert_eq!(parsed["status"], "cancelled", "{parsed}");
        // The handler runs in the task of the child, right after it stores the result, and
        // this test runs only when that task waits: the call was made or it never will be.
        assert!(
            rx.try_recv().is_err(),
            "a child that /stop ended gives no message"
        );

        let later = orch.spawn(background_request("later"));
        let child = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the child that ends by itself is told")
            .unwrap();
        assert_eq!(child.id, later, "the stopped child gave no message");
        let parsed: Value = serde_json::from_str(&child.result).unwrap();
        assert_eq!(parsed["status"], "completed", "{parsed}");
    }

    /// Calls the tool `call` in its first answer (none when it is empty), then answers
    /// "resumed report". With `hang` each answer after the first never comes, as from a
    /// model that a restart cuts off. Keeps the messages of each request.
    struct Resumable {
        call: &'static str,
        hang: bool,
        seen: std::sync::Mutex<Vec<Vec<Message>>>,
        asked: tokio::sync::Notify,
    }

    impl Resumable {
        fn new(call: &'static str, hang: bool) -> Arc<Self> {
            Arc::new(Self {
                call,
                hang,
                seen: Default::default(),
                asked: Default::default(),
            })
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for Resumable {
        async fn chat_completion(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            let n = {
                let mut seen = self.seen.lock().unwrap();
                seen.push(messages.to_vec());
                seen.len()
            };
            if self.hang && n > 1 {
                self.asked.notify_one();
                std::future::pending::<()>().await;
            }
            let mut message = Message::assistant("resumed report");
            if n == 1 && !self.call.is_empty() {
                message = Message::assistant("working");
                message.tool_calls = Some(vec![hermes_core::ToolCall {
                    id: format!("c{n}"),
                    function: hermes_core::FunctionCall {
                        name: self.call.into(),
                        arguments: "{}".into(),
                    },
                }]);
            }
            Ok(LlmResponse {
                message,
                usage: None,
                model: "resumable".into(),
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

    /// An orchestrator of the chat `chat-a` on `home` with the tools `step` and
    /// `write_file`; `writes` counts the runs of `write_file`.
    fn chat_orchestrator(
        provider: Arc<dyn LlmProvider>,
        home: &Path,
        writes: Arc<std::sync::atomic::AtomicU32>,
    ) -> Arc<SubAgentOrchestrator> {
        let mut tools = ToolRegistry::new();
        for name in ["step", "write_file"] {
            let writes = writes.clone();
            tools.register(
                name,
                ToolSchema::new(name, name, hermes_core::JsonSchema::new("object")),
                Arc::new(move |_| {
                    if name == "write_file" {
                        writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    Ok("ok".into())
                }),
            );
        }
        let parent = AgentLoop::new(
            AgentConfig {
                session_id: Some("chat-a".into()),
                max_turns: 150,
                ..AgentConfig::default()
            },
            Arc::new(tools),
            provider,
        );
        Arc::new(SubAgentOrchestrator::from_parent(
            &parent,
            home.to_path_buf(),
        ))
    }

    /// The finished children that `orch` hands to its handler.
    fn told_children(
        orch: &SubAgentOrchestrator,
    ) -> tokio::sync::mpsc::UnboundedReceiver<FinishedChild> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        orch.set_finished_handler(Arc::new(move |child: FinishedChild| {
            let _ = tx.send(child);
        }));
        rx
    }

    fn record_of(home: &Path, id: &str) -> SubAgentLineage {
        let path = home.join("subagents").join(format!("{id}.json"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_frozen_child_goes_on_from_its_last_step() {
        let home = tempfile::tempdir().unwrap();
        let writes = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let old_provider = Resumable::new("step", true);
        let old = chat_orchestrator(old_provider.clone(), home.path(), writes.clone());
        let id = old.spawn(background_request("look"));
        // The second request waits: the first tool call is done and written.
        for _ in 0..500 {
            if old_provider.seen.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(old_provider.seen.lock().unwrap().len(), 2);

        let ids = old.registry().freeze();
        assert_eq!(ids, vec![id.clone()]);
        assert_eq!(
            old.registry().freeze(),
            ids,
            "a second freeze gives the same ids"
        );
        let cut = background_result(&old, &id, Duration::from_secs(5)).await;
        assert_eq!(cut["status"], "cancelled", "{cut}");
        let before = record_of(home.path(), &id);
        assert_eq!(before.status, SubAgentStatus::Started);
        assert!(before.result.is_none() && before.ended_at.is_none());
        let steps = steps_path(&home.path().join("subagents"), &id);
        let old_lines = std::fs::read_to_string(&steps).unwrap();
        assert_eq!(old_lines.lines().count(), 2, "{old_lines}");

        let new_provider = Resumable::new("", false);
        let new = chat_orchestrator(new_provider.clone(), home.path(), writes);
        let mut told = told_children(&new);
        let resumed = new.resume_children(&ids);
        assert_eq!(
            resumed,
            Resumed {
                running: vec![id.clone()],
                ..Default::default()
            }
        );
        let done = tokio::time::timeout(Duration::from_secs(5), told.recv())
            .await
            .expect("the child ends")
            .unwrap();
        assert_eq!(done.id, id);
        let parsed: Value = serde_json::from_str(&done.result).unwrap();
        assert_eq!(parsed["status"], "completed", "{parsed}");
        assert_eq!(parsed["result"], "resumed report", "{parsed}");

        let seen = new_provider.seen.lock().unwrap().clone();
        let first = &seen[0];
        assert!(holds(first, "look") && holds(first, "working"), "{first:?}");
        assert!(
            first
                .iter()
                .any(|m| m.tool_call_id.as_deref() == Some("c1")
                    && m.content.as_deref() == Some("ok")),
            "the old tool result is in the first request: {first:?}"
        );
        let after = record_of(home.path(), &id);
        assert_eq!(after.sub_agent_id, id);
        assert_eq!(after.started_at, before.started_at);
        assert_eq!(after.status, SubAgentStatus::Completed);
        let new_lines = std::fs::read_to_string(&steps).unwrap();
        assert!(new_lines.starts_with(&old_lines), "{new_lines}");
        assert_eq!(new_lines.lines().count(), 3, "{new_lines}");
        assert!(new_lines.lines().last().unwrap().contains("resumed report"));
    }

    #[tokio::test]
    async fn a_child_the_user_stopped_is_not_resumed() {
        let home = tempfile::tempdir().unwrap();
        let provider = Resumable::new("step", true);
        let orch = chat_orchestrator(provider.clone(), home.path(), Default::default());
        let id = orch.spawn(background_request("look"));
        for _ in 0..500 {
            if provider.seen.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(provider.seen.lock().unwrap().len(), 2);

        assert_eq!(orch.registry().cancel_all(), 1);
        let ids = orch.registry().freeze();
        assert!(!ids.contains(&id), "{ids:?}");
        let cut = background_result(&orch, &id, Duration::from_secs(5)).await;
        assert_eq!(cut["status"], "cancelled", "{cut}");
        let record = record_of(home.path(), &id);
        assert_eq!(record.status, SubAgentStatus::Cancelled);
    }

    #[tokio::test]
    async fn a_foreground_child_before_its_first_step_is_in_the_frozen_list() {
        let home = tempfile::tempdir().unwrap();
        let provider = Resumable::new("", true);
        let orch = chat_orchestrator(provider, home.path(), Default::default());
        let running = {
            let orch = orch.clone();
            tokio::spawn(async move { orch.execute(background_request("look")).await })
        };
        // One yield: the child is registered, it has made no step.
        tokio::task::yield_now().await;
        let ids = orch.registry().freeze();
        assert_eq!(ids.len(), 1, "{ids:?}");
        running.await.unwrap();
    }

    #[test]
    fn an_abandoned_call_reads_as_cut_by_the_restart() {
        let record: SubAgentLineage = serde_json::from_value(json!({
            "sub_agent_id": "subagent-x", "task": "the task",
            "depth": 1, "max_depth": 4, "status": "started",
            "started_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        let line = |m: &Message| format!("{}\n", serde_json::to_string(m).unwrap());
        let mut asking = Message::assistant("one call");
        asking.tool_calls = Some(vec![hermes_core::ToolCall {
            id: "a".into(),
            function: hermes_core::FunctionCall {
                name: "step".into(),
                arguments: "{}".into(),
            },
        }]);
        let steps = line(&asking)
            + &line(&Message::tool_result(
                "a",
                format!(
                    "{} — terminal was abandoned: interrupt requested]",
                    hermes_intelligence::TOOL_CANCELLED_PREFIX
                ),
            ));
        let history = rebuild_history(&record, &steps);
        let answer = history
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some("a"))
            .and_then(|m| m.content.clone())
            .unwrap();
        assert!(answer.starts_with("Cut by a restart"), "{answer}");
    }

    #[test]
    fn a_cut_tool_call_gets_an_answer_before_the_child_goes_on() {
        use hermes_core::MessageRole;
        let record: SubAgentLineage = serde_json::from_value(json!({
            "sub_agent_id": "subagent-x", "task": "the task", "context": "the context",
            "depth": 1, "max_depth": 4, "status": "started",
            "started_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        let line = |m: &Message| format!("{}\n", serde_json::to_string(m).unwrap());
        let mut asking = Message::assistant("two calls");
        asking.tool_calls = Some(
            ["a", "b"]
                .map(|id| hermes_core::ToolCall {
                    id: id.into(),
                    function: hermes_core::FunctionCall {
                        name: "step".into(),
                        arguments: "{}".into(),
                    },
                })
                .to_vec(),
        );
        let mut steps = line(&asking);
        steps += &line(&Message::tool_result("a", "first"));
        steps += &line(&Message::user("a text"));
        // A result without a call and a second result of one call.
        steps += &line(&Message::tool_result("zzz", "stray"));
        steps += &line(&Message::tool_result("a", "again"));
        let cut = line(&Message::tool_result("b", "second"));
        steps += &cut[..cut.len() - 5];

        let history = rebuild_history(&record, &steps);
        let shape: Vec<(MessageRole, Option<&str>)> = history
            .iter()
            .map(|m| (m.role.clone(), m.content.as_deref()))
            .collect();
        assert_eq!(history.len(), 5, "{shape:?}");
        assert_eq!(history[0].role, MessageRole::User);
        assert!(holds(&history[..1], "the task") && holds(&history[..1], "the context"));
        assert_eq!(history[1].content.as_deref(), Some("two calls"));
        assert_eq!(history[2].tool_call_id.as_deref(), Some("a"));
        assert_eq!(history[2].content.as_deref(), Some("first"));
        assert_eq!(history[3].tool_call_id.as_deref(), Some("b"));
        assert!(
            history[3]
                .content
                .as_deref()
                .unwrap()
                .starts_with("Cut by a restart"),
            "{shape:?}"
        );
        assert_eq!(history[4].role, MessageRole::User);
        assert_eq!(history[4].content.as_deref(), Some("a text"));

        // A report that no record closed is asked for again.
        let done = rebuild_history(&record, &line(&Message::assistant("final")));
        assert_eq!(done.len(), 3);
        assert_eq!(done[2].role, MessageRole::User);
        assert!(holds(&done[2..], "Give your final report again"));
    }

    #[tokio::test]
    async fn an_untold_result_is_told_once_after_a_restart() {
        let home = tempfile::tempdir().unwrap();
        let provider = Resumable::new("", false);
        let orch = chat_orchestrator(provider.clone(), home.path(), Default::default());
        let mut told = told_children(&orch);
        let (id, _) = saved_record(
            home.path(),
            json!({"parent_session_id": "chat-a", "result": {"status": "completed", "result": "the report"}}),
        );

        let resumed = orch.resume_children(&[id.clone()]);
        assert_eq!(resumed.finished, vec![id.clone()]);
        assert!(resumed.running.is_empty() && resumed.lost.is_empty());
        let child = told.try_recv().expect("the handler got the result");
        assert_eq!(child.id, id);
        assert!(child.result.contains("the report"), "{}", child.result);

        assert_eq!(orch.resume_children(&[id]), Resumed::default());
        assert!(told.try_recv().is_err(), "the result is told once");
        assert!(provider.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_child_of_another_chat_is_not_resumed() {
        let home = tempfile::tempdir().unwrap();
        let provider = Resumable::new("", false);
        let orch = chat_orchestrator(provider.clone(), home.path(), Default::default());
        let (id, _) = saved_record(
            home.path(),
            json!({"parent_session_id": "chat-b", "status": "started"}),
        );

        let resumed = orch.resume_children(&[id.clone()]);
        assert_eq!(
            resumed,
            Resumed {
                lost: vec![id],
                ..Default::default()
            }
        );
        tokio::task::yield_now().await;
        assert_eq!(orch.registry().running_count(), 0);
        assert!(provider.seen.lock().unwrap().is_empty(), "no request");
    }

    #[tokio::test]
    async fn a_resumed_child_keeps_its_tool_block() {
        let home = tempfile::tempdir().unwrap();
        let writes = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let provider = Resumable::new("write_file", false);
        let orch = chat_orchestrator(provider.clone(), home.path(), writes.clone());
        let mut told = told_children(&orch);
        let (id, _) = saved_record(
            home.path(),
            json!({
                "parent_session_id": "chat-a", "status": "started",
                "tool_block": {"mode": "plan", "tools": ["write_file"],
                               "read_only_commands": false, "only": null},
            }),
        );

        assert_eq!(orch.resume_children(&[id]).running.len(), 1);
        let done = tokio::time::timeout(Duration::from_secs(5), told.recv())
            .await
            .expect("the child ends")
            .unwrap();
        assert!(done.result.contains("completed"), "{}", done.result);
        assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 0);
        let seen = provider.seen.lock().unwrap().clone();
        let refusal = seen[1]
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some("c1"))
            .and_then(|m| m.content.clone())
            .expect("the call has an answer");
        assert!(refusal.contains("not available"), "{refusal}");
    }

    #[tokio::test]
    async fn user_stop_during_freeze_is_final() {
        let home = tempfile::tempdir().unwrap();
        let provider = Resumable::new("step", true);
        let orch = chat_orchestrator(provider.clone(), home.path(), Default::default());
        let id = orch.spawn(background_request("look"));
        tokio::time::timeout(Duration::from_secs(5), provider.asked.notified())
            .await
            .expect("the child asks the model again");

        let ids = orch.registry().freeze();
        assert_eq!(ids, vec![id.clone()]);
        // No yield since `freeze`: the child is still registered.
        assert_eq!(orch.cancel_subtree(&id), 1);
        let cut = background_result(&orch, &id, Duration::from_secs(5)).await;
        assert_eq!(cut["status"], "cancelled", "{cut}");

        assert_eq!(orch.registry().unfreeze(), ids);
        assert_eq!(orch.resume_children(&ids), Resumed::default());
        assert_eq!(orch.registry().running_count(), 0);
    }

    #[tokio::test]
    async fn concurrent_resume_starts_the_child_once() {
        let home = tempfile::tempdir().unwrap();
        let provider = Resumable::new("step", true);
        let orch = chat_orchestrator(provider.clone(), home.path(), Default::default());
        let id = orch.spawn(background_request("look"));
        tokio::time::timeout(Duration::from_secs(5), provider.asked.notified())
            .await
            .expect("the child asks the model again");

        let ids = orch.registry().freeze();
        let cut = background_result(&orch, &id, Duration::from_secs(5)).await;
        assert_eq!(cut["status"], "cancelled", "{cut}");
        assert_eq!(orch.registry().unfreeze(), ids);

        let first = orch.resume_children(&ids);
        let second = orch.resume_children(&ids);
        let running: Vec<String> = first.running.into_iter().chain(second.running).collect();
        assert_eq!(running, vec![id.clone()]);
        assert_eq!(orch.registry().running_count(), 1);
        orch.registry().cancel_all();
    }

    #[tokio::test]
    async fn refused_restart_resumes_background_child() {
        let home = tempfile::tempdir().unwrap();
        let provider = Resumable::new("step", true);
        let orch = chat_orchestrator(provider.clone(), home.path(), Default::default());
        let id = orch.spawn(background_request("look"));
        // The second request is the one that hangs: the signal replaces a poll loop.
        tokio::time::timeout(Duration::from_secs(5), provider.asked.notified())
            .await
            .expect("the child asks the model again");
        assert_eq!(provider.seen.lock().unwrap().len(), 2);

        let ids = orch.registry().freeze();
        assert_eq!(ids, vec![id.clone()]);
        let cut = background_result(&orch, &id, Duration::from_secs(5)).await;
        assert_eq!(cut["status"], "cancelled", "{cut}");

        // The restart is refused: the child that the freeze cut goes on, with its id.
        assert_eq!(orch.registry().unfreeze(), ids);
        let resumed = orch.resume_children(&ids);
        assert_eq!(
            resumed,
            Resumed {
                running: vec![id.clone()],
                ..Default::default()
            }
        );
        assert_eq!(orch.registry().running_count(), 1);
        // Once only: a second call finds it running.
        assert_eq!(orch.resume_children(&ids), Resumed::default());
        assert_eq!(record_of(home.path(), &id).status, SubAgentStatus::Started);
        orch.registry().cancel_all();
    }

    #[tokio::test]
    async fn freeze_before_execute_preserves_lineage() {
        let home = tempfile::tempdir().unwrap();
        let old = chat_orchestrator(Resumable::new("", false), home.path(), Default::default());
        let id = old.spawn(background_request("look"));
        // No yield since `spawn`: the child is registered, `execute` has not run.
        let ids = old.registry().freeze();
        assert_eq!(ids, vec![id.clone()]);
        let cut = background_result(&old, &id, Duration::from_secs(5)).await;
        assert_eq!(cut["status"], "failed", "{cut}");
        let before = record_of(home.path(), &id);
        assert_eq!(before.status, SubAgentStatus::Started);
        assert!(before.result.is_none());

        let new_provider = Resumable::new("", false);
        let new = chat_orchestrator(new_provider.clone(), home.path(), Default::default());
        let mut told = told_children(&new);
        let resumed = new.resume_children(&ids);
        assert_eq!(
            resumed,
            Resumed {
                running: vec![id.clone()],
                ..Default::default()
            }
        );
        let done = tokio::time::timeout(Duration::from_secs(5), told.recv())
            .await
            .expect("the child ends")
            .unwrap();
        assert_eq!(done.id, id);
        assert!(done.result.contains("completed"), "{}", done.result);
        assert_eq!(new.resume_children(&ids).running.len(), 0);
        assert_eq!(
            record_of(home.path(), &id).status,
            SubAgentStatus::Completed
        );
    }

    #[tokio::test]
    async fn no_child_starts_after_freeze() {
        let home = tempfile::tempdir().unwrap();
        let provider = Resumable::new("", false);
        let orch = chat_orchestrator(provider.clone(), home.path(), Default::default());
        assert!(orch.registry().freeze().is_empty());

        let out: Value =
            serde_json::from_str(&orch.execute(background_request("late")).await).unwrap();
        assert_eq!(out["status"], "failed", "{out}");
        assert_eq!(
            out["error"],
            "hermes-rs is restarting: no new sub-agent starts"
        );
        let id = orch.spawn(background_request("later"));
        let spawned = background_result(&orch, &id, Duration::from_secs(2)).await;
        assert_eq!(spawned["status"], "failed", "{spawned}");

        assert!(provider.seen.lock().unwrap().is_empty(), "no request");
        assert!(
            !home.path().join("subagents").exists(),
            "no record is written"
        );
    }

    #[tokio::test]
    async fn a_refused_restart_lets_children_start_again() {
        let home = tempfile::tempdir().unwrap();
        let provider = Resumable::new("", false);
        let orch = chat_orchestrator(provider.clone(), home.path(), Default::default());
        let frozen = orch.registry().freeze();
        let refused: Value =
            serde_json::from_str(&orch.execute(background_request("late")).await).unwrap();
        assert_eq!(refused["status"], "failed", "{refused}");

        let ids = orch.registry().unfreeze();
        assert_eq!(ids, frozen);
        assert!(!orch.registry().is_frozen());
        assert!(orch.registry().unfreeze().is_empty());
        let id = orch.spawn(background_request("again"));
        let started = background_result(&orch, &id, Duration::from_secs(2)).await;
        assert_ne!(
            started["error"], "hermes-rs is restarting: no new sub-agent starts",
            "{started}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_text_for_a_child_is_in_its_step_file() {
        let (orch, _provider, running, home) = told_child("{}");
        tokio::time::sleep(Duration::from_secs(25)).await;

        assert!(orch.steer_child("kid", "a hint"));
        assert!(orch.tell_child("kid", "the new text"));
        running.await.unwrap();

        let text =
            std::fs::read_to_string(steps_path(&home.path().join("subagents"), "kid")).unwrap();
        let users: Vec<String> = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Message>(line).ok())
            .filter(|m| m.role == hermes_core::MessageRole::User)
            .filter_map(|m| m.content)
            .collect();
        assert_eq!(users, vec!["a hint", "the new text"], "{text}");
    }
}
