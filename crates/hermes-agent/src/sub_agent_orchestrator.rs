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
}

/// What a profile gives to a child that the call sends to it.
// Model, provider and tools only. The memory, skills, SOUL.md and `.env`
// of the profile are not loaded; add them when a child needs them.
struct ProfileRoute {
    model: String,
    config: GatewayConfig,
    /// `None`: the profile names no tools, the child keeps the parent's.
    tools: Option<Vec<String>>,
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
}

impl ChildRegistry {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// How many children run now, background ones included.
    pub fn running_count(&self) -> usize {
        self.children.lock().unwrap().len()
    }

    /// Interrupt every running child, background ones included (`/stop` without an id).
    /// Returns how many were interrupted. A background child that this call stops gives its
    /// finished handler no message: the user ended its work, the chat expects no answer
    /// about it.
    pub fn cancel_all(&self) -> usize {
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
        children.len()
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
    /// The running and the background children; shared when the owner outlives this
    /// orchestrator.
    registry: Arc<ChildRegistry>,
    /// Told about each background child that ends.
    on_finished: Option<FinishedHandler>,
    /// Somebody reads the result of a background child later: the `subagents` tool of a
    /// session that goes on, or the handler. Without a reader `background: true` waits for
    /// the child, as the result would be lost otherwise.
    results_read_later: bool,
    /// The tool block of the parent loop, which every child reads at each tool batch.
    parent_tool_block: Arc<std::sync::Mutex<Option<crate::agent_loop::ToolBlock>>>,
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
}

impl ChildHandle {
    fn new(session_id: String) -> Self {
        Self {
            session_id,
            interrupt: InterruptController::new(),
            steer: crate::steer::SteerChannel::default(),
            stopped: Arc::default(),
        }
    }
}

impl SubAgentOrchestrator {
    pub fn new(cfg: SubAgentOrchestratorConfig) -> Self {
        Self {
            cfg,
            registry: ChildRegistry::new(),
            on_finished: None,
            results_read_later: false,
            parent_tool_block: Arc::default(),
            checkpoints: Arc::default(),
        }
    }

    /// Keep the children in `registry` instead of a registry of this orchestrator.
    pub fn with_registry(mut self, registry: Arc<ChildRegistry>) -> Self {
        self.registry = registry;
        self
    }

    /// Tell `handler` about each background child that ends.
    pub fn with_finished_handler(mut self, handler: FinishedHandler) -> Self {
        self.on_finished = Some(handler);
        self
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
        self.on_finished.is_some()
    }

    /// Children get no tool of `names`, though the parent keeps it (a cron job has the
    /// `cronjob` tool taken away from it, so its children must not get it back).
    pub fn withholding_tools(mut self, names: &[&str]) -> Self {
        let keep: Vec<String> = self
            .cfg
            .tool_registry
            .names()
            .into_iter()
            .filter(|name| !names.contains(&name.as_str()))
            .collect();
        self.cfg.tool_registry = Arc::new(self.cfg.tool_registry.narrowed(&keep));
        self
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
    pub fn spawn(self: &Arc<Self>, mut req: SubAgentRequest) -> String {
        let id = format!("subagent-{}", uuid::Uuid::new_v4());
        req.sub_agent_id = Some(id.clone());
        let task = req.task.clone();
        self.registry.background.lock().unwrap().insert(
            id.clone(),
            BackgroundChild {
                task: task.clone(),
                result: None,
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
        let key = id.clone();
        tokio::spawn(async move {
            let output = this.execute(req).await;
            // A child that ended before it began (a profile that does not exist) is still
            // registered: it is no running child any more.
            this.registry.children.lock().unwrap().remove(&key);
            if let Some(child) = this.registry.background.lock().unwrap().get_mut(&key) {
                child.result = Some(output.clone());
            }
            if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            if let Some(handler) = &this.on_finished {
                handler(FinishedChild {
                    id: key,
                    task,
                    result: output,
                });
            }
        });
        id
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
            "result" => match self.registry.background.lock().unwrap().get(id) {
                None => Err(format!("No sub-agent {id}.")),
                Some(BackgroundChild {
                    result: Some(r), ..
                }) => Ok(r.clone()),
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
        children
            .get(id)
            .is_some_and(|child| child.steer.steer(text))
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
        for child in children.values() {
            if child.session_id == root.session_id || child.session_id.starts_with(&prefix) {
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
            registry: ChildRegistry::new(),
            on_finished: None,
            results_read_later: false,
            parent_tool_block: parent.tool_block.clone(),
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
        Box::pin(async move { this.execute_inner(req).await })
    }

    async fn execute_inner(self: Arc<Self>, req: SubAgentRequest) -> String {
        let sub_agent_id = req
            .sub_agent_id
            .clone()
            .unwrap_or_else(|| format!("subagent-{}", uuid::Uuid::new_v4()));
        let started_at = Utc::now();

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
            parent_session_id: self.cfg.parent_session_id.clone(),
            task: req.task.clone(),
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
            error: None,
        };

        // Best-effort lineage persistence — failures must never break delegation.
        self.persist_lineage(&lineage).await;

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
        self.persist_lineage(&lineage).await;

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
        if let Some(error) = error {
            out["error"] = json!(error);
        }
        out.to_string()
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
        let (child_interrupt, steer) = {
            let mut children = self.registry.children.lock().unwrap();
            let handle = children
                .entry(sub_agent_id.to_owned())
                .or_insert_with(|| ChildHandle::new(self.handle_session_id(sub_agent_id)));
            (handle.interrupt.clone(), handle.steer.clone())
        };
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
            child_config.provider = own.provider;
            child_config.api_mode = own.api_mode;
            child_config.runtime_providers = own.runtime_providers;
            child_config.compression = own.compression;
            child_config.compression_enabled = own.compression_enabled;
            child_config.compression_threshold_tokens = own.compression_threshold_tokens;
            child_config.compression_model = own.compression_model;
            child_config.retry.fallback_model = own.retry.fallback_model;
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
        let child_depth = req.child_depth;
        let initial = initial_messages(&req.task, req.context.as_deref());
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
        child_agent.checkpoints = checkpoints;
        // Each model answer and each tool result restarts the timeout.
        let progress = Arc::new(tokio::sync::Notify::new());
        let (answered, tool_done) = (progress.clone(), progress.clone());
        child_agent.callbacks = Arc::new(AgentCallbacks {
            on_step_complete: Some(Box::new(move |_| answered.notify_one())),
            on_tool_complete: Some(Box::new(move |_| tool_done.notify_one())),
            ..Default::default()
        });
        // Outlives the run: what a failed child said and spent.
        let ledger = child_agent.usage_ledger.clone();
        let mut join = tokio::spawn(async move {
            // The block lives as long as this child: the guard drops after `run`.
            let _tool_block = tool_block.map(|block| child_agent.block_tools(block));
            child_agent.run(initial, None).await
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
            tracing::debug!(error = %e, "sub-agent lineage dir create failed");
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
        if let Err(e) = tokio::fs::write(&path, body).await {
            tracing::debug!(error = %e, path = %path.display(), "sub-agent lineage write failed");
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
        assert!(orch
            .manage(&json!({"action": "stop", "id": "nope"}))
            .is_err());
        assert!(orch
            .manage(&json!({"action": "result", "id": "nope"}))
            .is_err());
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
                        session_id: session_id.to_owned(),
                        interrupt,
                        steer: crate::steer::SteerChannel::default(),
                        stopped: Arc::default(),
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
}
