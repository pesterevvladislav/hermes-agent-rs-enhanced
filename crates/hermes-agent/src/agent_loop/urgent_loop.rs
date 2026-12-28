//! The watch of the subscription window in the loop of a master chat.
//!
//! Between two model requests the loop reads how much of the window is left. At the first step
//! no new sub-agent starts. At the stop the program stops the sub-agents, writes the state into
//! the plan file and puts the chat into the mode `urgent_finalization`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hermes_core::{Message, MessageRole, ToolCall, ToolResult};
use serde_json::Value;

use super::{AgentLoop, WindowProbe};
use crate::context::ContextManager;
use crate::urgent::{self, ChildLine, Report, SectionFacts, Step, TodoLine, UrgentGuard};

/// A probe that does not answer in this time is dropped; the turn goes on.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

impl AgentLoop {
    /// The watch state of this chat. A front end that builds the loop again for each turn passes
    /// the same guard to each loop with [`AgentLoop::set_urgent`].
    pub fn urgent(&self) -> &Arc<UrgentGuard> {
        &self.urgent
    }

    /// Use the watch state of the chat instead of a fresh one.
    pub fn set_urgent(&mut self, guard: Arc<UrgentGuard>) {
        self.urgent = guard;
    }

    /// The fallback for a provider that sends no window headers.
    pub fn set_window_probe(&mut self, probe: WindowProbe) {
        self.window_probe = Some(probe);
    }

    /// What the front end shows after a turn: the plan file or the end of the window.
    pub fn take_urgent_report(&self) -> Option<Report> {
        self.urgent.take_report()
    }

    fn urgent_home(&self) -> PathBuf {
        self.config
            .hermes_home
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(hermes_config::hermes_home)
    }

    /// Reads the window and takes the step. Only the master of a chat takes a step. A sub-agent
    /// only reads the window of the same account: it returns the left share when the work must
    /// stop, and the loop then ends the sub-agent without a model request.
    pub(super) async fn urgent_check(&self, ctx: &mut ContextManager) -> Option<f64> {
        let now = chrono::Utc::now().timestamp();
        if self.delegate_depth != 0 {
            return self.urgent_child_check(now);
        }
        self.urgent
            .set_master_account(self.llm_provider.subscription_account());
        self.urgent.end_if_reset(now);
        self.urgent_read_window(now).await;
        match self.urgent.step(now) {
            Some(Step::Warn { left }) => {
                tracing::info!(left, "subscription window: first step, no new sub-agent");
                ctx.add_message(Message::user(urgent::warn_message(left)));
            }
            Some(Step::Stop { left, reset_at }) => {
                tracing::warn!(left, "subscription window: stop");
                self.urgent_stop(ctx, left, reset_at).await;
            }
            None => {}
        }
        None
    }

    /// The check of a sub-agent: the number of its own last answer, never the probe, and only
    /// when its account is the account of the master.
    fn urgent_child_check(&self, now: i64) -> Option<f64> {
        let account = self.llm_provider.subscription_account()?;
        if !self.urgent.is_master_account(&account) {
            return None;
        }
        // The provider may have no number of its own: the shared guard can already be at the
        // stop level.
        if let Some(window) = self.llm_provider.subscription_window() {
            self.urgent.observe(window, now);
        }
        let left = self.urgent.stop_due(now)?;
        tracing::warn!(left, "subscription window: a sub-agent ends at the stop");
        Some(left)
    }

    /// The last message of a sub-agent that ended at the stop. It holds the last text of the
    /// sub-agent, so the master keeps the work. Returns the error for the result.
    pub(super) fn urgent_child_end(ctx: &mut ContextManager, left: f64) -> String {
        let last = ctx
            .get_messages()
            .iter()
            .rev()
            .filter(|m| matches!(m.role, MessageRole::Assistant))
            .filter_map(|m| m.content.as_deref())
            .map(str::trim)
            .find(|text| !text.is_empty())
            .map(str::to_owned);
        let mut text = format!(
            "Stopped by the program: {left:.0} % of the 5-hour window is left. The work so far \
             is in the messages above."
        );
        if let Some(last) = last {
            text.push_str("\n\nLast text before the stop:\n");
            text.push_str(&last);
        }
        ctx.add_message(Message::assistant(text));
        format!("stopped by the program: {left:.0} % of the 5-hour window is left")
    }

    /// The header number of the last answer, else one probe a minute. A failed or slow probe is
    /// dropped: it never fails the turn.
    async fn urgent_read_window(&self, now: i64) {
        if let Some(window) = self.llm_provider.subscription_window() {
            self.urgent.observe(window, now);
            return;
        }
        let probe = match self.window_probe.clone() {
            Some(probe) => probe,
            None => {
                let Some((home, provider)) = self.llm_provider.subscription_account() else {
                    return;
                };
                let Some(probe) = urgent::account_probe(home, &provider) else {
                    return;
                };
                probe
            }
        };
        if !self.urgent.probe_due(Instant::now()) {
            return;
        }
        // The probe runs as its own task: when the time is over only the wait ends, so a late
        // probe still finishes. A dropped probe could break a token refresh.
        let task = tokio::spawn(probe());
        match tokio::time::timeout(PROBE_TIMEOUT, task).await {
            Ok(Ok(Some(window))) => self.urgent.observe(window, now),
            Ok(Ok(None)) => tracing::debug!("subscription window probe: no number"),
            Ok(Err(error)) => tracing::debug!(%error, "subscription window probe: task failed"),
            Err(_) => tracing::debug!("subscription window probe: no answer in time"),
        }
    }

    /// The stop: the sub-agents end, the plan file gets the state, the master gets one message.
    async fn urgent_stop(&self, ctx: &mut ContextManager, left: f64, reset_at: i64) {
        let chat = self.logged_session();
        let home = self.urgent_home();

        // The rows are read first: a stopped child is no longer "running" after the stop.
        let (rows, stopped) = match self.sub_agent_orchestrator.as_ref() {
            Some(orch) => {
                let rows = orch.registry().overview();
                (rows, orch.cancel_all())
            }
            None => (Vec::new(), 0),
        };
        let children: Vec<ChildLine> = rows
            .into_iter()
            .map(|(id, task, running)| ChildLine {
                id,
                task,
                status: if running {
                    "running; the program stopped it, its output so far is kept".to_string()
                } else {
                    "finished".to_string()
                },
            })
            .collect();
        let todos = self.urgent_todos(&home, &chat).await;
        let changed = self.urgent.changed_files();

        let reset = chrono::DateTime::from_timestamp(reset_at, 0)
            .map(|at| {
                at.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S %:z")
                    .to_string()
            })
            .unwrap_or_else(|| reset_at.to_string());
        let section = urgent::render_section(&SectionFacts {
            time: chrono::Local::now()
                .format("%Y-%m-%d %H:%M:%S %:z")
                .to_string(),
            left,
            reset: reset.clone(),
            todos: &todos,
            children: &children,
            changed: &changed,
            processes: &[],
        });

        let mut plan = self.urgent.plan_file(&home, &chat);
        if let Err(error) = urgent::append_section(&plan, &section) {
            tracing::warn!(%error, "plan file section: write failed, using the private plan file");
            plan = urgent::fallback_plan_file(&home, &chat);
            if let Err(error) = urgent::append_section(&plan, &section) {
                tracing::warn!(%error, "plan file section: write failed");
            }
        }
        self.urgent.enter(plan.clone(), reset_at);
        ctx.add_message(Message::user(urgent::stop_message(
            left, &reset, &plan, stopped,
        )));
    }

    /// The todo items of the chat. A list that cannot be read is an empty list.
    async fn urgent_todos(&self, home: &std::path::Path, chat: &str) -> Vec<TodoLine> {
        use hermes_tools::backends::todo::FileTodoBackend;
        use hermes_tools::tools::todo::TodoBackend;
        let backend = FileTodoBackend::new(home.join("todos.json"));
        let items = hermes_core::session_scope::SESSION
            .scope(chat.to_string(), backend.snapshot())
            .await;
        items
            .unwrap_or_default()
            .into_iter()
            .map(|item| TodoLine {
                status: item.status,
                text: item.text,
            })
            .collect()
    }

    /// The tool `urgent_finalization`: it ends the mode only when the notes are done.
    pub(super) fn urgent_finalization_call(&self, tc: &ToolCall) -> ToolResult {
        let running = self
            .sub_agent_orchestrator
            .as_ref()
            .map_or(0, |orch| orch.registry().running_count());
        match self.urgent.finalize(running) {
            Ok(text) => ToolResult::ok(&tc.id, text),
            Err(reason) => ToolResult::err(&tc.id, reason),
        }
    }

    /// A call of `write_file` or `patch` that worked: its file counts as changed by this chat.
    /// A sub-agent writes for its own task: its files are not the plan of the master.
    pub(super) fn urgent_note_write(&self, name: &str, args: &str) {
        if !matches!(name, "write_file" | "patch") {
            return;
        }
        let path = serde_json::from_str::<Value>(args)
            .ok()
            .and_then(|v| v.get("path").and_then(Value::as_str).map(PathBuf::from));
        if let Some(path) = path {
            let path = urgent::resolve(&path);
            if self.delegate_depth == 0 {
                self.urgent.note_write(path);
            } else {
                self.urgent.note_child_write(path);
            }
        }
    }
}
