//! Inbound messaging for `hermes gateway start`: platform adapters feed the
//! gateway, and every routed message runs one agent turn.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use hermes_agent::agent_builder::{
    bridge_session_tools, build_agent_config, build_session_provider, parse_model_string,
};
use hermes_agent::agent_loop::{AgentConfig, ToolRegistry as AgentToolRegistry};
use hermes_agent::steer::SteerChannel;
use hermes_agent::sub_agent_orchestrator::{
    ChildRegistry, FinishedChild, FinishedHandler, SubAgentOrchestrator,
};
use hermes_agent::urgent::{Report, UrgentGuard};
use hermes_agent::{AgentCallbacks, AgentLoop, InterruptController};
use hermes_config::GatewayConfig;
use hermes_core::approval_chat::{current_approval_chat, ApprovalChat, APPROVAL_CHAT};
use hermes_core::tool_cancel::current_tool_cancel;
use hermes_core::traits::{ChoiceAnswer, ChoiceOption, ChoiceQuestion};
use hermes_core::{AgentError, GatewayError, LlmProvider, Message, MessageRole, ToolError};
use hermes_cron::CronCompletionEvent;
use hermes_environments::LocalBackend;
use hermes_gateway::gateway::{
    GatewayConfig as RuntimeGatewayConfig, GatewayRuntimeContext, IncomingMessage, MessageHandler,
    StreamingMessageHandlerWithContext,
};
use hermes_gateway::stream::TurnReporter;
use hermes_gateway::turn_control::TurnControl;
use hermes_gateway::{DmManager, Gateway, SessionManager};
use hermes_intelligence::display::{cut_chars, masked_tool_row};
use hermes_skills::{FileSkillStore, SkillManager};
use hermes_tools::tools::clarify::{clarify_reply, register_clarify, ClarifyBackend, Question};
use hermes_tools::ToolRegistry;
use tokio::sync::broadcast::{error::RecvError, Receiver};
use tokio::sync::oneshot;
use uuid::Uuid;

/// Everything the gateway process keeps alive while platforms are connected.
pub struct Messaging {
    pub gateway: Arc<Gateway>,
    pub registered: Vec<String>,
    pub errors: Vec<(String, String)>,
    pub tasks: Vec<tokio::task::JoinHandle<()>>,
    /// The sub-agents of the chats.
    pub children: Arc<SessionChildren>,
}

/// How long `Messaging::stop` waits for the running turns to end.
const STOP_TURNS_LIMIT: Duration = Duration::from_secs(5);

impl Messaging {
    /// What a stop of the bot would cut now, one line for each piece of work.
    pub fn active_work(&self) -> Vec<String> {
        let mut work = self.gateway.active_work();
        let children = self.children.running_count();
        if children > 0 {
            work.push(format!("{children} sub-agent(s)"));
        }
        work
    }

    /// Stop the bot: interrupt the running turns and wait until they end, so that the chats
    /// keep what the turns did, then end the platform tasks. A turn that does not end is left
    /// after `STOP_TURNS_LIMIT`; `cut` (a second Ctrl+C) ends the wait sooner.
    pub async fn stop(self, cut: impl std::future::Future<Output = ()>) {
        self.stop_within(STOP_TURNS_LIMIT, cut).await;
    }

    async fn stop_within(self, limit: Duration, cut: impl std::future::Future<Output = ()>) {
        tokio::select! {
            _ = self.gateway.stop_turns(limit) => {}
            _ = cut => {}
        }
        for task in self.tasks {
            task.abort();
        }
    }
}

/// Longest command in the text that replaces a closed card, in characters.
const CARD_END_COMMAND_CHARS: usize = 1000;

/// Reason shown when the check gave none (the Python `default_reason`).
const DEFAULT_REASON: &str = "dangerous command";

/// How long a time limit reads in a card: 300 -> "5 minutes", 90 -> "90 seconds",
/// 7200 -> "2 hours" (the Python `format_approval_window`).
fn approval_window(seconds: u64) -> String {
    let (count, unit) = if seconds != 0 && seconds.is_multiple_of(3600) {
        (seconds / 3600, "hour")
    } else if seconds != 0 && seconds.is_multiple_of(60) {
        (seconds / 60, "minute")
    } else {
        (seconds, "second")
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

/// A backquote fence longer than any run of backquotes in the text, so that the text
/// cannot close it.
fn code_fence(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat((longest + 1).max(3))
}

/// The card of a dangerous command up to the reason, as Markdown source.
fn approval_card_head(command: &str, reason: &str) -> String {
    let fence = code_fence(command);
    let reason = if reason.trim().is_empty() {
        DEFAULT_REASON
    } else {
        reason
    };
    format!(
        "⚠️ **Hermes wants to run a command that needs your OK**\n{fence}\n{command}\n{fence}\nWhy it was flagged: {reason}\n\n"
    )
}

/// `text` as inline code; a text with a backquote in it stays plain, as no fence of
/// one backquote can hold it.
fn inline_code(text: &str) -> String {
    if text.contains('`') {
        text.to_owned()
    } else {
        format!("`{text}`")
    }
}

/// What "Always Allow" remembers, for the card: the start of each command, and the
/// folder.
fn always_rule(request: &hermes_tools::approval::ApprovalRequest) -> String {
    let starts: Vec<String> = request
        .prefixes
        .iter()
        .map(|start| inline_code(start))
        .collect();
    format!(
        "{} in {}",
        starts.join(", "),
        inline_code(&request.folder.to_string_lossy())
    )
}

/// The question about a dangerous command: the card, its buttons and the text that
/// replaces the card at each end. The texts of the end have no line about the time and
/// show at most `CARD_END_COMMAND_CHARS` characters of the command. `always` is what
/// "Always Allow" would remember: with it the card has that button and says so.
fn approval_question(
    command: &str,
    reason: &str,
    timeout: Duration,
    always: Option<&str>,
) -> hermes_core::traits::ChoiceQuestion {
    let window = approval_window(timeout.as_secs());
    let end_head = approval_card_head(&cut_chars(command, CARD_END_COMMAND_CHARS), reason);
    let ended = |verdict: &str| format!("{end_head}{verdict}");
    let option = |label: &str, value: &str, verdict: &str| ChoiceOption {
        label: label.to_string(),
        value: value.to_string(),
        done: ended(verdict),
    };
    let mut options = vec![
        option("Allow Once", "once", "— ✅ Allowed once"),
        option(
            "Allow Session",
            "session",
            "— ✅ This command is allowed for this chat session",
        ),
    ];
    if let Some(rule) = always {
        options.push(option(
            "Always Allow",
            "always",
            &format!("— ✅ Always allowed: {rule}"),
        ));
    }
    options.push(option("Deny", "deny", "— ❌ Denied"));
    let remembers = always
        .map(|rule| format!("Always Allow: {rule}\n\n"))
        .unwrap_or_default();
    ChoiceQuestion {
        text: format!(
            "{}{remembers}If you don't answer within {window} it will NOT run.",
            approval_card_head(command, reason)
        ),
        options,
        timeout,
        timed_out: ended(&format!(
            "— ⌛ Approval timed out after {window}. The command was NOT run."
        )),
        cancelled: ended("— ⚡ Interrupted. The command was NOT run."),
        closed_as: Default::default(),
    }
}

/// The commands that the user allowed for one chat session, and which session that was.
struct AllowedCommands {
    /// `created_at` of the session: a reset of the chat changes it.
    since: Option<DateTime<Utc>>,
    commands: HashSet<String>,
}

/// Asks the chat of the running turn through buttons before a dangerous command runs.
struct ChatApproval {
    gateway: Arc<Gateway>,
    /// How long a card waits for an answer (`approval.timeout`).
    timeout: Duration,
    /// The card offers "Always Allow" (`approval.allow_permanent`).
    allow_permanent: bool,
    /// "Allow Session" answers per session key. The approval manager lives for one turn
    /// only, so the chat remembers them here.
    allowed: Mutex<HashMap<String, AllowedCommands>>,
}

impl ChatApproval {
    fn new(gateway: Arc<Gateway>, timeout: Duration, allow_permanent: bool) -> Self {
        Self {
            gateway,
            timeout,
            allow_permanent,
            allowed: Mutex::new(HashMap::new()),
        }
    }

    /// True when the user allowed exactly this command for this session of the chat. The
    /// memory of an earlier session (`/new`, `/reset`, automatic reset) is dropped.
    fn is_allowed(&self, key: &str, since: Option<DateTime<Utc>>, command: &str) -> bool {
        let mut allowed = self.allowed.lock().unwrap();
        match allowed.get(key) {
            Some(known) if known.since == since => known.commands.contains(command),
            Some(_) => {
                allowed.remove(key);
                false
            }
            None => false,
        }
    }

    fn allow(&self, key: &str, since: Option<DateTime<Utc>>, command: &str) {
        let mut allowed = self.allowed.lock().unwrap();
        let known = allowed
            .entry(key.to_string())
            .or_insert_with(|| AllowedCommands {
                since,
                commands: HashSet::new(),
            });
        if known.since != since {
            *known = AllowedCommands {
                since,
                commands: HashSet::new(),
            };
        }
        known.commands.insert(command.to_string());
    }
}

#[async_trait::async_trait]
impl hermes_tools::approval::ApprovalBackend for ChatApproval {
    async fn confirm(
        &self,
        request: &hermes_tools::approval::ApprovalRequest,
    ) -> hermes_tools::approval::ApprovalChoice {
        use hermes_tools::approval::ApprovalChoice;
        let (command, description) = (request.command.as_str(), request.description.as_str());
        let Some(ApprovalChat {
            platform,
            chat_id,
            session_key,
        }) = current_approval_chat()
        else {
            return ApprovalChoice::Unavailable;
        };
        // The chat turned /yolo on: it is not asked.
        if self.gateway.session_yolo(&session_key).await {
            return ApprovalChoice::Once;
        }
        let Some(adapter) = self.gateway.get_adapter(&platform).await else {
            return ApprovalChoice::Unavailable;
        };
        let since = self
            .gateway
            .session_manager()
            .get_session(&session_key)
            .await
            .map(|session| session.created_at);
        if self.is_allowed(&session_key, since, command) {
            return ApprovalChoice::Session;
        }

        // "Always Allow" needs a start of the command to remember.
        let always =
            (self.allow_permanent && !request.prefixes.is_empty()).then(|| always_rule(request));
        let question = approval_question(command, description, self.timeout, always.as_deref());
        // The card is settled in its own task: when the turn is interrupted, `confirm` is
        // dropped, and the guard cancels the question, which closes the card.
        let cancel = hermes_core::tool_cancel::current_tool_cancel().child_token();
        let guard = cancel.clone().drop_guard();
        let typed = self.gateway.expect_approval(&session_key);
        let close_card = cancel.clone();
        let mut asking =
            tokio::spawn(async move { adapter.ask_choice(&chat_id, &question, &cancel).await });
        // A button of the card, or `/approve` and `/deny` as a message.
        let asked = tokio::select! {
            asked = &mut asking => asked,
            Ok(allow) = typed => {
                close_card.cancel();
                // The card closes in its task; the typed answer wins.
                asking
                    .await
                    .map(|_| ChoiceAnswer::Chosen(if allow { "once" } else { "deny" }.to_string()))
            }
        };
        guard.disarm();
        // The card task is lost: nobody could be asked.
        let Ok(answer) = asked else {
            return ApprovalChoice::Unavailable;
        };

        match answer {
            ChoiceAnswer::Chosen(value) if value == "once" => ApprovalChoice::Once,
            ChoiceAnswer::Chosen(value) if value == "session" => {
                self.allow(&session_key, since, command);
                ApprovalChoice::Session
            }
            // A card without the button never answers `always`.
            ChoiceAnswer::Chosen(value) if value == "always" && always.is_some() => {
                ApprovalChoice::Always
            }
            ChoiceAnswer::TimedOut => ApprovalChoice::TimedOut,
            ChoiceAnswer::Unavailable => ApprovalChoice::Unavailable,
            // "deny", an unknown button or an interrupt: never run the command
            _ => ApprovalChoice::Deny,
        }
    }
}

/// The button whose answer is the next text of the chat.
const OTHER: &str = "Другое";

/// The choices that a typed reply names: a number or a label, and for a question with
/// several answers a list of them ("1, 3" or "1 3"). None when it names none: the text is
/// free text then (Python `_coerce_text_response_detailed`).
fn picked(question: &Question, text: &str) -> Option<Vec<String>> {
    let one = |token: &str| {
        let token = token.trim();
        let numbered = token.parse::<usize>().ok();
        numbered
            .and_then(|n| question.choices.get(n.checked_sub(1)?))
            .or_else(|| {
                let token = token.to_lowercase();
                question
                    .choices
                    .iter()
                    .find(|choice| choice.to_lowercase() == token)
            })
            .cloned()
    };
    if let Some(choice) = one(text) {
        return Some(vec![choice]);
    }
    if !question.multi_select {
        return None;
    }
    let tokens: Vec<&str> = if text.contains(',') {
        text.split(',').filter(|t| !t.trim().is_empty()).collect()
    } else {
        text.split_whitespace().collect()
    };
    let mut choices = Vec::new();
    for token in tokens {
        let choice = one(token)?;
        if !choices.contains(&choice) {
            choices.push(choice);
        }
    }
    (!choices.is_empty()).then_some(choices)
}

/// `clarify` of a chat turn: a card with a button per choice and «Другое». A platform
/// without buttons gets the choices as a numbered text and answers with a message.
pub struct ChatClarify {
    gateway: Arc<Gateway>,
    timeout: Duration,
}

impl ChatClarify {
    pub fn new(gateway: Arc<Gateway>, timeout: Duration) -> Self {
        Self { gateway, timeout }
    }

    /// The next text of the session; None on the time limit or an interrupt of the turn.
    pub(crate) async fn typed(&self, expected: oneshot::Receiver<String>) -> Option<String> {
        let cancel = current_tool_cancel();
        tokio::select! {
            _ = cancel.cancelled() => None,
            text = tokio::time::timeout(self.timeout, expected) => text.ok()?.ok(),
        }
    }

    /// The answer to one question, several values when it takes several; None when nobody
    /// answered.
    pub(crate) async fn answer(
        &self,
        chat: &ApprovalChat,
        question: &Question,
    ) -> Option<Vec<String>> {
        let adapter = self.gateway.get_adapter(&chat.platform).await?;
        let mut card = question.question.clone();
        for (number, choice) in question.choices.iter().enumerate() {
            card.push_str(&format!("\n{}. {choice}", number + 1));
        }
        if question.multi_select {
            card.push_str("\n\nМожно несколько: напишите номера, например «1, 3».");
        }
        let done = |end: &str| format!("{}\n\n{end}", question.question);
        let mut options: Vec<ChoiceOption> = question
            .choices
            .iter()
            .enumerate()
            .map(|(number, choice)| ChoiceOption {
                label: (number + 1).to_string(),
                value: number.to_string(),
                done: done(&format!("✅ {choice}")),
            })
            .collect();
        options.push(ChoiceOption {
            label: OTHER.to_string(),
            value: "other".to_string(),
            done: done("✍️ Напишите ответ следующим сообщением."),
        });
        let closed = done("⌛ Без ответа.");
        let asked = ChoiceQuestion {
            text: card.clone(),
            options,
            timeout: self.timeout,
            timed_out: closed.clone(),
            cancelled: closed,
            closed_as: Default::default(),
        };
        // As for an approval card: an interrupt drops this call, the guard closes the card.
        let cancel = current_tool_cancel().child_token();
        let guard = cancel.clone().drop_guard();
        let chat_id = chat.chat_id.clone();
        let closed_as = asked.closed_as.clone();
        // A number or a name of a choice typed while the buttons are open answers too.
        let typed_pick = self.gateway.expect_text_if(&chat.session_key, {
            let question = question.clone();
            move |text| picked(&question, text).is_some()
        });
        let card_cancel = cancel.clone();
        let mut pressed =
            tokio::spawn(async move { adapter.ask_choice(&chat_id, &asked, &card_cancel).await });
        let answer = tokio::select! {
            answer = &mut pressed => answer,
            Ok(text) = typed_pick => {
                let choices = picked(question, &text)?;
                let _ = closed_as.set(done(&format!("✅ {}", choices.join(", "))));
                cancel.cancel();
                let _ = pressed.await;
                guard.disarm();
                return Some(choices);
            }
        };
        guard.disarm();
        let typed_answer = |text: String| picked(question, &text).unwrap_or_else(|| vec![text]);
        match answer.ok()? {
            ChoiceAnswer::Chosen(value) if value == "other" => {
                let expected = self.gateway.expect_text(&chat.session_key);
                self.typed(expected).await.map(typed_answer)
            }
            ChoiceAnswer::Chosen(value) => {
                let choice = question.choices.get(value.parse::<usize>().ok()?)?;
                Some(vec![choice.clone()])
            }
            ChoiceAnswer::Unavailable => {
                let expected = self.gateway.expect_text(&chat.session_key);
                let card = format!("{card}\n\nОтветьте номером или своим текстом.");
                self.gateway
                    .send_message(&chat.platform, &chat.chat_id, &card, None)
                    .await
                    .ok()?;
                self.typed(expected).await.map(typed_answer)
            }
            ChoiceAnswer::TimedOut | ChoiceAnswer::Cancelled => None,
        }
    }
}

#[async_trait::async_trait]
impl ClarifyBackend for ChatClarify {
    async fn ask(&self, question: &str, choices: Option<&[String]>) -> Result<String, ToolError> {
        self.ask_all(&[Question {
            question: question.to_owned(),
            choices: choices.unwrap_or_default().to_vec(),
            multi_select: false,
        }])
        .await
    }

    async fn ask_all(&self, questions: &[Question]) -> Result<String, ToolError> {
        let Some(chat) = current_approval_chat() else {
            return Err(ToolError::ExecutionFailed(
                "nobody can answer in this run: decide yourself".to_string(),
            ));
        };
        let mut answers = Vec::new();
        for question in questions {
            // An unanswered question ends the form: the rest is not asked.
            let Some(answer) = self.answer(&chat, question).await else {
                break;
            };
            answers.push(Some(answer));
        }
        Ok(clarify_reply(questions, &answers))
    }
}

/// Longest task in the message that tells the chat about a finished child, in characters.
const FINISHED_TASK_CHARS: usize = 200;

/// First line of that message.
const FINISHED_HEAD: &str = "[Background sub-agent finished]";

/// The sub-agent registries of the chat sessions, by session key. A background child outlives
/// the turn that started it, and a later turn of the chat lists it and reads it: so a
/// registry belongs to the session, not to the agent of one turn. The watch of the window
/// (`UrgentGuard`) belongs to the session for the same reason: each turn builds a new agent,
/// and a guard of the agent would stop the chat again in each turn.
pub struct SessionChildren {
    registries: Mutex<HashMap<String, Arc<ChildRegistry>>>,
    /// The watch of each chat with the start time of the session it watches: `/new` and an
    /// idle reset start another session, which gets a new watch.
    guards: Mutex<HashMap<String, (DateTime<Utc>, Arc<UrgentGuard>)>>,
    /// The steps of the watch, as in `limits` of the config; `0` turns a step off.
    stop_at: u32,
    warn_at: u32,
}

impl Default for SessionChildren {
    fn default() -> Self {
        Self::with_limits(
            hermes_agent::urgent::DEFAULT_STOP_AT,
            hermes_agent::urgent::DEFAULT_WARN_AT,
        )
    }
}

impl SessionChildren {
    fn with_limits(stop_at: u32, warn_at: u32) -> Self {
        Self {
            registries: Mutex::default(),
            guards: Mutex::default(),
            stop_at,
            warn_at,
        }
    }

    /// `turn_in` for a session whose start time does not matter to the test.
    #[cfg(test)]
    fn turn(&self, key: &str, on_finished: FinishedHandler) -> TurnChildren {
        self.turn_in(key, DateTime::default(), on_finished)
    }

    /// What the agent of a turn of the session `key` needs: the registry and the watch of the
    /// session, and `on_finished` for the children that end. `started` is the time when the
    /// session began: another time means a new conversation and a new watch.
    fn turn_in(
        &self,
        key: &str,
        started: DateTime<Utc>,
        on_finished: FinishedHandler,
    ) -> TurnChildren {
        let mut registries = self.registries.lock().unwrap_or_else(|e| e.into_inner());
        // A turn holds its registry. One that no turn holds and that has no child says nothing.
        registries.retain(|_, r| Arc::strong_count(r) > 1 || !r.is_idle());
        let registry = registries.entry(key.to_string()).or_default().clone();
        let guard = {
            let mut guards = self.guards.lock().unwrap_or_else(|e| e.into_inner());
            let now = Utc::now().timestamp();
            // A watch that no turn holds, that has not stopped the chat, sees no window and
            // holds no recorded write says nothing.
            guards.retain(|_, (_, g)| {
                Arc::strong_count(g) > 1
                    || g.is_stopped()
                    || g.current(now).is_some()
                    || !g.changed_files().is_empty()
            });
            let entry = guards.entry(key.to_string()).or_insert_with(|| {
                (
                    started,
                    Arc::new(UrgentGuard::new(self.stop_at, self.warn_at)),
                )
            });
            if entry.0 != started {
                // The old guard may hold a report that nobody has shown (the turn was
                // interrupted, then a new conversation began): the new guard gets it. The
                // end of a window is no news for a new conversation.
                let fresh = Arc::new(UrgentGuard::new(self.stop_at, self.warn_at));
                if let Some(report @ (Report::Finished(_) | Report::Unfinished(_))) =
                    entry.1.take_report()
                {
                    fresh.leave_report(report);
                }
                *entry = (started, fresh);
            }
            entry.1.clone()
        };
        TurnChildren {
            registry,
            guard,
            on_finished,
        }
    }

    /// Whether the window stopped the chat `key` and the stop still holds.
    fn urgent_stopped(&self, key: &str) -> bool {
        let guards = self.guards.lock().unwrap_or_else(|e| e.into_inner());
        let now = Utc::now().timestamp();
        guards.get(key).is_some_and(|(_, guard)| guard.holds(now))
    }

    /// How many children of all sessions run now.
    fn running_count(&self) -> usize {
        let registries = self.registries.lock().unwrap_or_else(|e| e.into_inner());
        registries.values().map(|r| r.running_count()).sum()
    }

    /// `/stop` of the chat `key`: interrupt every child of the session, background ones
    /// included. Returns how many children it interrupted.
    pub fn stop(&self, key: &str) -> usize {
        let registry = self
            .registries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned();
        registry.map_or(0, |registry| registry.cancel_all())
    }
}

/// The CLI commands of the chats (the goals) are run by `gateway_slash`, and `/stop` of a chat
/// stops the children of its session too. Gives the registries of those children.
fn wire_chat_commands(gateway: &Arc<Gateway>, config: &Arc<GatewayConfig>) -> Arc<SessionChildren> {
    let children = Arc::new(SessionChildren::with_limits(
        config.limits.stop_at,
        config.limits.warn_at,
    ));
    let stopping = children.clone();
    let watching = children.clone();
    crate::gateway_slash::install(
        gateway,
        config,
        Arc::new(move |key| stopping.stop(key)),
        Arc::new(move |key| watching.urgent_stopped(key)),
    );
    children
}

/// What a chat turn gives its agent so that background children outlive the turn.
#[derive(Clone)]
pub struct TurnChildren {
    registry: Arc<ChildRegistry>,
    guard: Arc<UrgentGuard>,
    on_finished: FinishedHandler,
}

/// What a turn reaches outside its agent: the chats of the gateway (`clarify` and
/// `send_message` use them) and the children of its session.
#[derive(Clone, Default)]
pub struct TurnLinks {
    pub gateway: Option<Arc<Gateway>>,
    pub children: Option<TurnChildren>,
}

/// The text of the message that puts the result of a finished child into the chat of its
/// session. The agent reads it as a message of the user and answers in the chat.
pub(crate) fn finished_message(child: &FinishedChild) -> String {
    let task: String = child
        .task
        .replace('\n', " ")
        .chars()
        .take(FINISHED_TASK_CHARS)
        .collect();
    format!(
        "{FINISHED_HEAD}\nid: {}\ntask: {}\nresult:\n{}",
        child.id, task, child.result
    )
}

/// The tasks in a text made of [`finished_message`]s. Empty for any other text.
pub(crate) fn finished_tasks(text: &str) -> Vec<&str> {
    let mut tasks = Vec::new();
    if text.starts_with(FINISHED_HEAD) {
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if line == FINISHED_HEAD {
                // The task stands after the id.
                tasks.extend(lines.nth(1).and_then(|line| line.strip_prefix("task: ")));
            }
        }
    }
    tasks
}

/// The handler that puts the result of a finished child into the chat that it was started
/// from, as a message of our own: it waits for the running turn and runs as a new turn.
fn finished_handler(
    gateway: &Arc<Gateway>,
    platform: String,
    chat_id: String,
    user_id: String,
) -> FinishedHandler {
    // Weak: a child that outlives the bot must not keep the gateway alive.
    let gateway = Arc::downgrade(gateway);
    Arc::new(move |child: FinishedChild| {
        let Some(gateway) = gateway.upgrade() else {
            return;
        };
        let message = IncomingMessage {
            platform: platform.clone(),
            chat_id: chat_id.clone(),
            user_id: user_id.clone(),
            text: finished_message(&child),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        if !gateway.deliver_internal(message) {
            tracing::debug!(id = %child.id, "the bot stops: the result of a child was not delivered");
        }
    })
}

/// Longest argument of a tool row in the chat, in characters.
const ROW_DETAIL_MAX_CHARS: usize = 200;

/// One row of a tool call for the chat: `💻 $ ls -la`, finished `💻 $ ls -la  0.4s`.
fn chat_row(
    name: &str,
    args: &serde_json::Value,
    result: Option<&str>,
    is_error: bool,
    elapsed: Option<Duration>,
) -> String {
    let mut row = masked_tool_row(name, args, result, is_error);
    row.detail = cut_chars(&row.detail, ROW_DETAIL_MAX_CHARS);
    row.plain(elapsed)
}

/// Callbacks that tell the chat about the course of the turn: a row for each tool call (when
/// the call starts, and again with time and failure when it ends; never the output of the
/// tool), the notes of the agent (context compaction, retries), what the turn does now,
/// and the reasoning of the model when `show_reasoning` is on.
fn turn_callbacks(reporter: TurnReporter, show_reasoning: bool) -> AgentCallbacks {
    // The end of a call does not repeat its arguments; the row needs them again.
    let args_of_call = Arc::new(Mutex::new(HashMap::<String, serde_json::Value>::new()));
    // The last step that the agent finished, and the calls that run now: after the last
    // call of a step the turn waits for the next API call.
    let step = Arc::new(AtomicU32::new(0));
    let running = Arc::new(AtomicUsize::new(0));
    reporter.activity("starting API call #1");

    let started = reporter.clone();
    let started_args = args_of_call.clone();
    let started_running = running.clone();
    let finished = reporter.clone();
    let finished_step = step.clone();
    let thinking = reporter.clone();
    let status = reporter;
    AgentCallbacks {
        on_thinking: if show_reasoning {
            Some(Box::new(move |text| thinking.thinking(text)))
        } else {
            None
        },
        on_tool_start: Some(Box::new(move |call_id, name, args| {
            started_args
                .lock()
                .unwrap()
                .insert(call_id.to_string(), args.clone());
            started_running.fetch_add(1, Ordering::SeqCst);
            started.tool(call_id, chat_row(name, args, None, false, None));
            started.activity(&format!("running {name}"));
        })),
        on_tool_complete: Some(Box::new(move |done| {
            let args = args_of_call
                .lock()
                .unwrap()
                .remove(done.call_id)
                .unwrap_or(serde_json::Value::Null);
            let row = chat_row(
                done.name,
                &args,
                Some(done.output),
                done.is_error,
                Some(done.elapsed),
            );
            finished.tool(done.call_id, row);
            let before =
                running.update(Ordering::SeqCst, Ordering::SeqCst, |n| n.saturating_sub(1));
            if before <= 1 {
                let next = finished_step.load(Ordering::SeqCst) + 1;
                finished.activity(&format!("starting API call #{next}"));
            }
        })),
        on_step_complete: Some(Box::new(move |n| step.store(n, Ordering::SeqCst))),
        status_callback: Some(Arc::new(move |kind, text| match kind {
            "lifecycle" => status.note(text),
            "activity" => status.activity(text),
            _ => {}
        })),
        ..Default::default()
    }
}

/// Run one agent turn over the session messages and return the reply text. `reporter`
/// gets the course of the turn (the chat shows it while the turn runs); `show_reasoning`
/// lets the reasoning of the model into it. `control` interrupts the agent and gives it
/// steer text; when the agent ends through the interrupt, the turn is no error: it returns
/// what the agent said and marks `control` interrupted. `links` reach the chats of the
/// gateway and the children of the session.
pub async fn run_turn(
    config: &GatewayConfig,
    messages: Vec<Message>,
    on_text: Option<Arc<dyn Fn(String) + Send + Sync>>,
    reporter: Option<TurnReporter>,
    show_reasoning: bool,
    control: TurnControl,
    links: TurnLinks,
) -> Result<String, AgentError> {
    let model = config.model.clone().unwrap_or_else(|| "gpt-4o".to_string());
    let chat = hermes_core::approval_chat::current_approval_chat();
    let session_id = provider_session_id(links.gateway.as_deref(), chat.as_ref()).await;
    let registry = chat_registry(config, links.gateway).await;
    let tools = Arc::new(bridge_session_tools(&registry, config, &model, &session_id));
    let mut turn_config = chat_agent_config(config, &model);
    turn_config.session_id = Some(session_id.clone());
    let (agent, interrupt) = turn_agent(
        turn_config,
        tools,
        build_session_provider(config, &model, &session_id),
        &control,
        reporter,
        show_reasoning,
        links.children,
    );
    if let Some(chat) = &chat {
        agent.set_session(&chat.session_key);
    }
    // `/rollback files` of the chat puts back what this turn changes.
    if config.terminal.backend == hermes_config::TerminalBackendType::Local {
        if let (Some(chat), Some(home)) = (chat.as_ref(), &config.home_dir) {
            agent.checkpoint_turn(hermes_core::checkpoints::Checkpoints::new(
                home.as_ref(),
                &chat.session_key,
                &messages,
            ));
        }
    }
    // The text of a sender who counts as the owner may cost a ban; any other turn never does.
    agent.set_owner_typed(control.owner_typed());
    let mut messages = messages;
    attach_turn_photos(&mut messages, &model, &control, chat.as_ref());
    run_agent(agent, interrupt, messages, on_text, control).await
}

/// `attach_saved_photos` for a turn, and the changed user message goes to the history of the
/// chat: with the picture and the short text it replaces the saved note, so every later
/// request sends the same first message, also after a restart of the gateway.
fn attach_turn_photos(
    messages: &mut [Message],
    model: &str,
    control: &TurnControl,
    chat: Option<&hermes_core::approval_chat::ApprovalChat>,
) {
    let changed = attach_saved_photos(messages, model, chat);
    let Some(message) = messages
        .iter_mut()
        .rev()
        .find(|m| m.role == MessageRole::User)
        .filter(|m| changed || !m.images.is_empty())
    else {
        return;
    };
    // The send time is part of the message that the history keeps: later requests then read the
    // same text as this one. The agent keeps a stamp that is already there.
    hermes_agent::agent_loop::stamp_turn_message(std::slice::from_mut(message));
    control.keep_user_message(message.clone());
}

/// Turn the note of a photo that the chat adapter saved into a native picture, when the model
/// can see. Only a file that the adapter itself registered for this chat counts: a message that
/// merely writes the note attaches nothing, and neither does a path of another chat. The note
/// then makes room for a plain line. A model that cannot see keeps the note, but with the
/// stored copy in place of the saved file when the `vision_analyze` tool exists; without the
/// tool the text stays as it is. True when the message changed.
fn attach_saved_photos(
    messages: &mut [Message],
    model: &str,
    chat: Option<&hermes_core::approval_chat::ApprovalChat>,
) -> bool {
    const MARK: &str = "Examine it with the vision_analyze tool using image_url: ";
    let Some(chat) = chat else {
        return false;
    };
    let sees = hermes_agent::images::model_sees_images(model);
    if !sees && !crate::tui::images::vision_tool_available() {
        return false;
    }
    let Some(message) = messages
        .iter_mut()
        .rev()
        .find(|m| m.role == MessageRole::User)
    else {
        return false;
    };
    let Some(text) = message.content.clone() else {
        return false;
    };
    let mut kept = String::new();
    let mut rest = text.as_str();
    let mut changed = false;
    while let Some(at) = rest.find(MARK) {
        let after = &rest[at + MARK.len()..];
        let Some(end) = after.find(']') else { break };
        let path = std::path::Path::new(&after[..end]);
        let attached =
            hermes_gateway::media::is_registered_photo(&chat.platform, &chat.chat_id, path)
                .then(|| {
                    hermes_agent::images::attach_file(&hermes_config::hermes_home(), path).ok()
                })
                .flatten();
        match attached {
            Some(image) if sees => {
                // Drop the whole note up to the saved-at clause and keep a short line.
                kept.push_str(&rest[..at]);
                kept.push_str("The picture is attached.");
                message.images.push(image);
                changed = true;
            }
            Some(image) => {
                // A model that cannot see reads the stored copy through the tool.
                kept.push_str(&rest[..at + MARK.len()]);
                kept.push_str(&image.path);
                changed = true;
            }
            None => kept.push_str(&rest[..at + MARK.len() + end]),
        }
        rest = &after[end..];
    }
    kept.push_str(rest);
    if changed {
        message.content = Some(kept);
    }
    changed
}

/// The id that the provider gets for this turn: the one of the conversation of the chat, so
/// that its turns share the prompt cache; a new one for a turn without a chat.
async fn provider_session_id(
    gateway: Option<&Gateway>,
    chat: Option<&hermes_core::approval_chat::ApprovalChat>,
) -> String {
    let known = match (gateway, chat) {
        (Some(gateway), Some(chat)) => gateway.conversation_id(&chat.session_key).await,
        _ => None,
    };
    known.unwrap_or_else(|| Uuid::new_v4().to_string())
}

/// The agent config of a turn in the chat of this task: it knows the topic of its session.
pub(crate) fn chat_agent_config(config: &GatewayConfig, model: &str) -> AgentConfig {
    let mut agent_config = build_agent_config(config, model, Some("telegram"));
    agent_config.session_topic = current_approval_chat()
        .filter(|chat| chat.platform == "telegram")
        .map(|chat| hermes_core::session_topic::topic_of_chat(&chat.chat_id));
    agent_config
}

/// The agent of one turn, with the interrupt that stops it and the steer buffer of `control`.
/// It has a sub-agent orchestrator: without one `delegate_task` starts nothing. With
/// `children` the orchestrator keeps its children in the registry of the session, tells the
/// chat when a background child ends, and lets `background: true` return at once; without
/// them a background call waits for its children, as nobody would read the result.
fn turn_agent(
    config: AgentConfig,
    tools: Arc<AgentToolRegistry>,
    provider: Arc<dyn LlmProvider>,
    control: &TurnControl,
    reporter: Option<TurnReporter>,
    show_reasoning: bool,
    children: Option<TurnChildren>,
) -> (AgentLoop, InterruptController) {
    let interrupt = InterruptController::new();
    // The lineage files of the children go to the home of the config, as in `config_home`.
    let home = config
        .hermes_home
        .as_deref()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(hermes_config::hermes_home);
    let mut agent = AgentLoop::with_interrupt(config, tools, provider, interrupt.clone());
    // Before the orchestrator: it copies the watch of its parent.
    if let Some(children) = &children {
        agent.set_urgent(children.guard.clone());
    }
    agent.adopt_steer_channel(SteerChannel::from_arc(control.steer_buffer()));
    if let Some(reporter) = reporter {
        agent = agent.with_callbacks(turn_callbacks(reporter, show_reasoning));
    }
    let mut orchestrator = SubAgentOrchestrator::from_parent(&agent, home);
    if let Some(children) = children {
        orchestrator = orchestrator
            .with_registry(children.registry)
            .with_finished_handler(children.on_finished)
            .reading_results_later();
    }
    (
        agent.with_sub_agent_orchestrator(Arc::new(orchestrator)),
        interrupt,
    )
}

/// Run `agent` until it ends. When `control.cancel` fires, the agent is interrupted once and
/// still runs to its end: the agent stops its tools itself (it kills their process group), and a
/// dropped future would leave them running.
async fn run_agent(
    agent: AgentLoop,
    interrupt: InterruptController,
    messages: Vec<Message>,
    on_text: Option<Arc<dyn Fn(String) + Send + Sync>>,
    control: TurnControl,
) -> Result<String, AgentError> {
    let on_chunk = on_text.map(|on_text| {
        Box::new(move |chunk: hermes_core::StreamChunk| {
            if let Some(text) = chunk.delta.and_then(|delta| delta.content) {
                on_text(text);
            }
        }) as Box<dyn Fn(hermes_core::StreamChunk) + Send + Sync>
    });
    let asked = messages
        .iter()
        .rev()
        .find(|m| m.role == MessageRole::User)
        .and_then(|m| m.content.clone());
    // The pinned future borrows the agent: it ends with this block.
    let outcome = {
        let run = agent.run_stream(messages, None, on_chunk);
        tokio::pin!(run);
        tokio::select! {
            biased;
            _ = control.cancel.cancelled() => {
                interrupt.interrupt(None);
                run.await
            }
            outcome = &mut run => outcome,
        }
    };
    // The stop of the window or its end: the chat reads the path of the plan file. An
    // interrupted turn shows only the interrupt notice, so it leaves the report in the guard
    // for the next turn.
    let interrupted = match &outcome {
        Ok(result) => result.interrupted,
        Err(error) => matches!(error, AgentError::Interrupted { .. }),
    };
    let raw_report = if interrupted {
        None
    } else {
        agent.take_urgent_report()
    };
    let pauses = raw_report
        .as_ref()
        .is_some_and(crate::urgent_ui::pauses_goal);
    let report = raw_report.map(|report| crate::urgent_ui::report_text(&report));
    if let Ok(result) = &outcome {
        control.keep_messages(added_after(&result.messages, asked.as_deref()).to_vec());
    }
    let reply = match outcome {
        Ok(result) if result.interrupted => {
            control.mark_interrupted();
            Ok(last_assistant_text(this_turn(&result.messages)))
        }
        Ok(result) => Ok(turn_reply(&result.messages, result.error.as_deref())),
        Err(AgentError::Interrupted { .. }) => {
            control.mark_interrupted();
            Ok(String::new())
        }
        Err(error) => {
            if matches!(error, AgentError::Refused { .. }) {
                control.mark_declined();
            }
            Err(error)
        }
    };
    match (reply, report) {
        (Ok(text), Some(report)) if text.is_empty() => Ok(report),
        (Ok(text), Some(report)) => Ok(format!("{text}\n\n{report}")),
        // A turn that failed after the stop (the model answers 429) still gives the path.
        (Err(error), Some(report)) if pauses && !matches!(error, AgentError::Refused { .. }) => {
            Ok(format!("{error}\n\n{report}"))
        }
        (reply, _) => reply,
    }
}

/// The chat reply of a finished turn: the answer, then why it is not complete.
fn turn_reply(messages: &[Message], error: Option<&str>) -> String {
    let Some(error) = error else {
        return last_assistant_text(messages);
    };
    let answer = last_assistant_text(this_turn(messages));
    if answer.is_empty() || answer == error {
        error.to_string()
    } else {
        format!("{answer}\n\n{error}")
    }
}

/// The messages after the one the user asked with. The agent loop adds user messages of
/// its own (nudges), so the last one is not always it.
fn added_after<'a>(messages: &'a [Message], asked: Option<&str>) -> &'a [Message] {
    let at = messages
        .iter()
        .rposition(|m| m.role == MessageRole::User && m.content.as_deref() == asked);
    at.map_or_else(|| this_turn(messages), |at| &messages[at + 1..])
}

/// The messages after the last message of the user: an older answer is not the
/// answer of this turn.
fn this_turn(messages: &[Message]) -> &[Message] {
    match messages.iter().rposition(|m| m.role == MessageRole::User) {
        Some(at) => &messages[at + 1..],
        None => messages,
    }
}

/// The text of the last assistant message; empty when there is none.
fn last_assistant_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| m.role == MessageRole::Assistant)
        .and_then(|m| m.content.clone())
        .unwrap_or_default()
}

/// The tools of a chat turn: `turn_registry` with a `clarify` and a `send_message` that
/// reach the chats of `gateway`.
pub(crate) async fn chat_registry(
    config: &GatewayConfig,
    gateway: Option<Arc<Gateway>>,
) -> Arc<ToolRegistry> {
    let registry = turn_registry(config).await;
    if let Some(gateway) = gateway {
        let timeout = Duration::from_secs(config.approval.timeout);
        register_clarify(
            &registry,
            Arc::new(ChatClarify::new(gateway.clone(), timeout)),
        );
        crate::live_messaging::register_live_send_message_tool(&registry, gateway);
    }
    registry
}

/// The tools of a chat turn or of a cron run: built-ins, cron jobs and MCP servers.
pub async fn turn_registry(config: &GatewayConfig) -> Arc<ToolRegistry> {
    let registry = Arc::new(ToolRegistry::new());
    registry.disable(&config.tools_config.disabled);
    let backend: Arc<dyn hermes_core::TerminalBackend> = Arc::new(LocalBackend::default());
    let skills_dir = FileSkillStore::dir_in(config.home_dir.as_deref());
    let skills = Arc::new(FileSkillStore::new(skills_dir));
    let skill_provider: Arc<dyn hermes_core::SkillProvider> = Arc::new(SkillManager::new(skills));
    hermes_tools::register_builtin_tools(&registry, backend, skill_provider);
    hermes_cron::register_cronjob_tool(&registry, &crate::app::config_home(config));
    hermes_mcp::register_configured_tools(config, &registry).await;
    registry
}

/// Send the result of each finished cron job to the chat that the job was made for. With no
/// `gateway` (`hermes serve` has no chats) the log says that the result was not sent.
pub async fn deliver_cron_results(
    gateway: Option<Arc<Gateway>>,
    config: GatewayConfig,
    mut finished: Receiver<CronCompletionEvent>,
) {
    loop {
        let event = match finished.recv().await {
            Ok(event) => event,
            Err(RecvError::Lagged(missed)) => {
                tracing::warn!(missed, "cron results were not sent to their chats");
                continue;
            }
            Err(RecvError::Closed) => break,
        };
        if let Err(error) = deliver_cron_result(gateway.as_deref(), &config, &event).await {
            tracing::warn!(job = %event.job_id, %error, "cron result was not sent");
        }
    }
}

async fn deliver_cron_result(
    gateway: Option<&Gateway>,
    config: &GatewayConfig,
    event: &CronCompletionEvent,
) -> Result<(), String> {
    let Some(deliver) = &event.deliver else {
        return Ok(());
    };
    let Some(platform) = deliver.target.platform_name() else {
        return Ok(());
    };
    let chat_id = deliver
        .platform
        .clone()
        .or_else(|| hermes_config::home_channels::home_channel(config, platform))
        .ok_or_else(|| format!("no chat id and no home_channel for {platform}"))?;
    let gateway = gateway.ok_or("this program has no chat connection")?;
    let name = event.job_name.as_deref().unwrap_or(&event.job_id);
    let text = match &event.error {
        Some(error) => format!("⏰ Cron job {name} failed: {error}"),
        None => format!(
            "⏰ {name}\n\n{}",
            event.output.as_deref().unwrap_or("(no output)")
        ),
    };
    gateway
        .send_message(platform, &chat_id, &text, None)
        .await
        .map_err(|e| e.to_string())
}

/// The gateway of a test: its sessions live in memory only.
#[cfg(test)]
pub(crate) fn build_gateway(config: &GatewayConfig) -> Arc<Gateway> {
    gateway_over(config, SessionManager::new(config.session.clone()))
}

/// The sessions of the bot: they stay in `<home>/gateway/sessions`, and each member of a
/// group has an own one unless the platform says `group_sessions_per_user: false`.
fn stored_sessions(config: &GatewayConfig) -> SessionManager {
    let shared = config
        .platforms
        .iter()
        .filter(|(_, platform)| !platform.group_sessions_per_user)
        .map(|(name, _)| name.clone());
    let folder = std::path::Path::new(&crate::app::config_home(config)).join("gateway/sessions");
    SessionManager::with_group_isolation(config.session.clone(), shared).with_store(folder)
}

/// The gateway as `hermes gateway` runs it: access lists from the enabled platform
/// blocks, group messages only from listed users, and the reasoning shown as
/// `display.show_reasoning` says.
fn gateway_over(config: &GatewayConfig, sessions: SessionManager) -> Arc<Gateway> {
    Arc::new(Gateway::new(
        Arc::new(sessions),
        DmManager::from_platforms(&config.platforms),
        RuntimeGatewayConfig {
            streaming_enabled: true,
            restrict_groups: true,
            show_reasoning: config.display.show_reasoning,
            home_dir: Some(crate::app::config_home(config)),
            ..RuntimeGatewayConfig::default()
        },
    ))
}

/// The configuration of one turn: what the chat set with /model, /provider and
/// /personality goes over the configured values.
pub(crate) fn session_config(
    config: &GatewayConfig,
    chat: &GatewayRuntimeContext,
) -> GatewayConfig {
    let configured = config.model.as_deref().unwrap_or("gpt-4o");
    let model = chat.model.as_deref().unwrap_or(configured);
    let model = match &chat.provider {
        Some(provider) => format!("{provider}:{}", parse_model_string(model).1),
        // A bare model name stays with the configured provider.
        None if !model.contains(':') => format!("{}:{model}", parse_model_string(configured).0),
        None => model.to_string(),
    };
    GatewayConfig {
        model: Some(model),
        personality: chat
            .personality
            .clone()
            .or_else(|| config.personality.clone()),
        ..config.clone()
    }
}

/// Build the gateway, connect every enabled platform and start polling.
pub async fn start_messaging(config: Arc<GatewayConfig>) -> Result<Messaging, AgentError> {
    let sessions = stored_sessions(&config);
    // Taken before a platform connects: a turn of this run is never taken for a cut one.
    let cut = sessions.take_cut_turns().await;
    let gateway = gateway_over(&config, sessions);
    let children = wire_chat_commands(&gateway, &config);
    let all_children = children.clone();
    let cfg = config.clone();
    // Weak: the gateway holds its handlers.
    let sent_through = Arc::downgrade(&gateway);
    let handler: MessageHandler = Arc::new(move |messages| {
        let cfg = cfg.clone();
        let sent_through = sent_through.clone();
        Box::pin(async move {
            // No chat is named here, so a question cannot reach anyone, and a result of a
            // child has no chat to enter: such a turn has no session children.
            run_turn(
                &cfg,
                messages,
                None,
                None,
                false,
                TurnControl::default(),
                TurnLinks {
                    gateway: sent_through.upgrade(),
                    children: None,
                },
            )
            .await
            .map_err(|e| GatewayError::Platform(e.to_string()))
        })
    });
    gateway.set_message_handler(handler).await;
    let cfg = config.clone();
    let sent_through = Arc::downgrade(&gateway);
    let streaming: StreamingMessageHandlerWithContext = Arc::new(move |messages, ctx, on_text| {
        let cfg = session_config(&cfg, &ctx);
        let gateway = sent_through.upgrade();
        // The children of this chat session; a result goes back into this chat.
        let session_children = gateway.as_ref().map(|gateway| {
            children.turn_in(
                &ctx.session_key,
                ctx.session_started,
                finished_handler(
                    gateway,
                    ctx.platform.clone(),
                    ctx.chat_id.clone(),
                    ctx.user_id.clone(),
                ),
            )
        });
        Box::pin(async move {
            // The approval card goes to the chat that started this turn.
            APPROVAL_CHAT
                .scope(
                    ApprovalChat {
                        platform: ctx.platform,
                        chat_id: ctx.chat_id,
                        session_key: ctx.session_key,
                    },
                    run_turn(
                        &cfg,
                        messages,
                        Some(on_text),
                        ctx.reporter,
                        ctx.reasoning,
                        ctx.control,
                        TurnLinks {
                            gateway,
                            children: session_children,
                        },
                    ),
                )
                .await
                .map_err(|e| GatewayError::Platform(e.to_string()))
        })
    });
    gateway.set_streaming_handler_with_context(streaming).await;
    hermes_tools::configure(&config);
    // The CLI works in the folder where it starts; only the gateway has this key.
    if let Some(dir) = config.terminal.workdir.as_deref().map(str::trim) {
        if !matches!(dir, "" | "." | "auto" | "cwd") {
            let target = match dir.strip_prefix("~/") {
                Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
                None => std::path::PathBuf::from(dir),
            };
            if let Err(e) = std::env::set_current_dir(&target) {
                tracing::warn!(folder = dir, error = %e, "terminal.cwd is not usable");
            }
        }
    }
    hermes_tools::approval::set_approval_backend(Some(Arc::new(ChatApproval::new(
        gateway.clone(),
        Duration::from_secs(config.approval.timeout),
        config.approval.allow_permanent,
    ))));

    // A stale session is reset by the next message anyway; the watcher frees its memory.
    let watched = gateway.clone();
    let mut tasks = vec![tokio::spawn(async move {
        watched.session_expiry_watcher(300).await;
    })];
    let mut summary =
        hermes_gateway::platform_registry::register_platforms(&gateway, &config, &mut tasks)
            .await?;
    // The API server has no polling task: starting it opens its port.
    if let Some(adapter) = gateway.get_adapter("api_server").await {
        if let Err(e) = adapter.start().await {
            summary.registered.retain(|name| name != "api_server");
            summary
                .errors
                .push(("api_server".to_string(), e.to_string()));
        }
    }
    let woken = gateway.resume_cut_turns(cut);
    if woken > 0 {
        tracing::info!(
            chats = woken,
            "going on with the turns that the last run cut"
        );
    }
    Ok(Messaging {
        gateway,
        registered: summary.registered,
        errors: summary.errors,
        tasks,
        children: all_children,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_config::PlatformConfig;
    use hermes_gateway::gateway::IncomingMessage;
    use hermes_gateway::stream::TurnEvent;
    use tokio::sync::mpsc::UnboundedReceiver;

    #[test]
    fn a_failed_turn_tells_the_chat_why() {
        let answer = |text: &str| vec![Message::assistant(text)];
        assert_eq!(turn_reply(&answer("done"), None), "done");
        assert_eq!(turn_reply(&answer(""), Some("no answer")), "no answer");
        assert_eq!(
            turn_reply(&answer("half"), Some("cut off")),
            "half\n\ncut off"
        );
        // The limit failure is the answer already.
        assert_eq!(turn_reply(&answer("cut off"), Some("cut off")), "cut off");
    }

    fn config_with_telegram(allowed: &[&str]) -> GatewayConfig {
        let mut config = GatewayConfig::default();
        config.platforms.insert(
            "telegram".to_string(),
            PlatformConfig {
                enabled: true,
                allowed_users: allowed.iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            },
        );
        config
    }

    fn group_message(user_id: &str) -> IncomingMessage {
        IncomingMessage {
            platform: "telegram".into(),
            chat_id: "-100".into(),
            user_id: user_id.into(),
            text: "hi".into(),
            message_id: None,
            is_dm: false,
            reply_to_message_id: None,
        }
    }

    #[tokio::test]
    async fn gateway_admits_only_users_listed_for_their_platform() {
        let gateway = build_gateway(&config_with_telegram(&["5"]));
        assert!(gateway.is_user_authorized("5", "telegram").await);
        assert!(!gateway.is_user_authorized("9", "telegram").await);
        assert!(!gateway.is_user_authorized("5", "discord").await);
    }

    #[tokio::test]
    async fn gateway_group_message_of_a_stranger_stops_before_the_handler() {
        let gateway = build_gateway(&config_with_telegram(&["5"]));
        // No handler is set: a listed user hits the missing handler, a stranger is dropped.
        assert!(gateway.route_message(&group_message("9")).await.is_ok());
        assert!(gateway.route_message(&group_message("5")).await.is_err());
    }

    /// The callbacks of a turn (reasoning off) and the events that they report.
    fn row_log() -> (AgentCallbacks, UnboundedReceiver<TurnEvent>) {
        let (reporter, events) = TurnReporter::channel();
        (turn_callbacks(reporter, false), events)
    }

    /// Everything reported so far, in order.
    fn events_of(events: &mut UnboundedReceiver<TurnEvent>) -> Vec<TurnEvent> {
        std::iter::from_fn(|| events.try_recv().ok()).collect()
    }

    /// The `(call_id, row)` pairs reported so far, in order.
    fn rows_of(events: &mut UnboundedReceiver<TurnEvent>) -> Vec<(String, String)> {
        events_of(events)
            .into_iter()
            .filter_map(|event| match event {
                TurnEvent::Tool { call_id, row } => Some((call_id, row)),
                _ => None,
            })
            .collect()
    }

    /// One call of `terminal` that took 0.4 s: its start, then its end with `output`.
    fn run_terminal(callbacks: &AgentCallbacks, command: &str, output: &str) {
        let args = serde_json::json!({ "command": command });
        (callbacks.on_tool_start.as_ref().unwrap())("call-1", "terminal", &args);
        (callbacks.on_tool_complete.as_ref().unwrap())(&hermes_agent::ToolDone {
            call_id: "call-1",
            name: "terminal",
            output,
            is_error: false,
            elapsed: Duration::from_millis(400),
        });
    }

    #[test]
    fn row_callbacks_send_the_start_and_the_end_of_a_call_as_two_rows() {
        let (callbacks, mut log) = row_log();
        run_terminal(&callbacks, "ls -la", "total 0");
        let rows = rows_of(&mut log);
        // Same call id, same command; only the end has the time.
        assert_eq!(
            rows,
            vec![
                ("call-1".to_string(), "💻 $ ls -la".to_string()),
                ("call-1".to_string(), "💻 $ ls -la  0.4s".to_string()),
            ]
        );
    }

    #[test]
    fn row_callbacks_mark_a_failed_command_with_its_exit_code() {
        let (callbacks, mut log) = row_log();
        run_terminal(
            &callbacks,
            "make test",
            "{\"result\":\"boom\\n[exit code: 2]\"}",
        );
        let rows = rows_of(&mut log);
        assert_eq!(
            rows[0].1, "💻 $ make test",
            "a running call is not failed yet"
        );
        assert_eq!(rows[1].1, "✗ $ make test  0.4s [exit 2]");
        assert!(!rows[1].1.contains("boom"), "{rows:?}");
    }

    #[test]
    fn row_callbacks_cut_a_long_detail_without_panicking_on_russian_letters() {
        let (callbacks, mut log) = row_log();
        run_terminal(&callbacks, &format!("echo {}", "ж".repeat(300)), "ok");
        let rows = rows_of(&mut log);
        // "💻 $ " is 4 characters; the detail is cut to 200 characters, the last is `…`.
        for (_, row) in &rows {
            assert!(row.starts_with("💻 $ echo жжж"), "{row}");
        }
        assert_eq!(rows[0].1.chars().count(), 4 + ROW_DETAIL_MAX_CHARS);
        assert!(rows[0].1.ends_with('…'), "{}", rows[0].1);
        assert!(rows[1].1.ends_with("…  0.4s"), "{}", rows[1].1);
    }

    #[test]
    fn row_callbacks_never_put_the_tool_output_into_a_row() {
        let (callbacks, mut log) = row_log();
        run_terminal(
            &callbacks,
            "cat notes.txt",
            "SECRET-OUTPUT line one\nline two",
        );
        for (_, row) in rows_of(&mut log).iter() {
            assert!(!row.contains("SECRET-OUTPUT"), "{row}");
        }
    }

    /// The texts of the activity events reported so far.
    fn activities_of(events: &mut UnboundedReceiver<TurnEvent>) -> Vec<String> {
        events_of(events)
            .into_iter()
            .filter_map(|event| match event {
                TurnEvent::Activity(text) => Some(text),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn turn_callbacks_report_the_reasoning_only_when_it_is_on() {
        let (reporter, mut events) = TurnReporter::channel();
        let on = turn_callbacks(reporter, true);
        (on.on_thinking.as_ref().expect("reasoning is on"))("Let me think");
        assert!(events_of(&mut events).contains(&TurnEvent::Thinking("Let me think".into())));

        let (off, mut events) = row_log();
        assert!(off.on_thinking.is_none(), "reasoning is off");
        assert!(!events_of(&mut events)
            .iter()
            .any(|event| matches!(event, TurnEvent::Thinking(_))));
    }

    #[test]
    fn turn_callbacks_turn_a_lifecycle_status_into_a_note_and_an_activity_status_into_the_activity()
    {
        let (callbacks, mut events) = row_log();
        let status = callbacks.status_callback.as_ref().unwrap();
        status(
            "lifecycle",
            "Context compacted: 80 → 20 messages\nhttps://api.example/bot123456:ABCDEFGHIJKLMNOPQRSTUVWXYZ012345/getMe",
        );
        status("activity", "no answer for 30s");
        status("verbose", "not for the chat");
        assert_eq!(
            events_of(&mut events),
            vec![
                TurnEvent::Activity("starting API call #1".into()),
                // One line, without the address (it holds the bot token).
                TurnEvent::Note("Context compacted: 80 → 20 messages <url>".into()),
                TurnEvent::Activity("no answer for 30s".into()),
            ]
        );
    }

    #[test]
    fn turn_callbacks_name_the_running_call_and_then_the_next_api_call() {
        let (callbacks, mut events) = row_log();
        assert_eq!(activities_of(&mut events), ["starting API call #1"]);
        (callbacks.on_step_complete.as_ref().unwrap())(1);

        let args = serde_json::json!({ "command": "ls" });
        let start = callbacks.on_tool_start.as_ref().unwrap();
        let complete = callbacks.on_tool_complete.as_ref().unwrap();
        let done = |call_id: &'static str| hermes_agent::ToolDone {
            call_id,
            name: "terminal",
            output: "ok",
            is_error: false,
            elapsed: Duration::from_millis(400),
        };
        start("a", "terminal", &args);
        start("b", "terminal", &args);
        assert_eq!(
            activities_of(&mut events),
            ["running terminal", "running terminal"]
        );
        // Two calls run at once: the turn waits for the API only after the last of them.
        complete(&done("a"));
        assert!(activities_of(&mut events).is_empty());
        complete(&done("b"));
        assert_eq!(activities_of(&mut events), ["starting API call #2"]);
    }

    #[test]
    fn gateway_shows_the_reasoning_as_the_display_settings_say() {
        let mut config = GatewayConfig::default();
        assert!(config.display.show_reasoning, "the Python default is on");
        assert!(build_gateway(&config).config().show_reasoning);
        config.display.show_reasoning = false;
        assert!(!build_gateway(&config).config().show_reasoning);
    }

    // --- The control of a turn: interrupt, steer text, stop of the bot. ---

    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;

    use futures::stream::{self, BoxStream, StreamExt};
    use hermes_core::{
        FunctionCallDelta, JsonSchema, LlmResponse, ParseMode, PlatformAdapter, StreamChunk,
        StreamDelta, ToolCallDelta, ToolSchema,
    };
    use tokio::sync::Notify;

    /// What the fake model does at one request.
    enum Step {
        /// Says the text and ends the answer.
        Say(&'static str),
        /// Says the text and then waits for ever, as a model that stalls.
        SayThenStall(&'static str),
        /// Asks for one call of the tool `probe`.
        CallProbe,
    }

    /// A model that follows a script and keeps the messages of every request.
    struct ScriptedProvider {
        steps: Mutex<VecDeque<Step>>,
        requests: Mutex<Vec<Vec<Message>>>,
    }

    impl ScriptedProvider {
        fn new(steps: Vec<Step>) -> Arc<Self> {
            Arc::new(Self {
                steps: Mutex::new(steps.into()),
                requests: Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<Vec<Message>> {
            self.requests.lock().unwrap().clone()
        }
    }

    fn chunk(
        content: Option<&str>,
        calls: Option<Vec<ToolCallDelta>>,
        end: Option<&str>,
    ) -> StreamChunk {
        StreamChunk {
            delta: Some(StreamDelta {
                content: content.map(str::to_string),
                tool_calls: calls,
                extra: None,
            }),
            finish_reason: end.map(str::to_string),
            usage: None,
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for ScriptedProvider {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            Err(AgentError::Io("the script is for the stream".into()))
        }

        fn chat_completion_stream(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            self.requests.lock().unwrap().push(messages.to_vec());
            let step = self
                .steps
                .lock()
                .unwrap()
                .pop_front()
                .expect("the script has a step for this request");
            match step {
                Step::Say(text) => stream::iter(vec![
                    Ok(chunk(Some(text), None, None)),
                    Ok(chunk(None, None, Some("stop"))),
                ])
                .boxed(),
                Step::SayThenStall(text) => stream::iter(vec![Ok(chunk(Some(text), None, None))])
                    .chain(stream::pending())
                    .boxed(),
                Step::CallProbe => {
                    let call = ToolCallDelta {
                        index: 0,
                        id: Some("call-1".into()),
                        function: Some(FunctionCallDelta {
                            name: Some("probe".into()),
                            arguments: Some("{}".into()),
                        }),
                    };
                    stream::iter(vec![Ok(chunk(None, Some(vec![call]), Some("tool_calls")))])
                        .boxed()
                }
            }
        }
    }

    /// The tool `probe`, with the signals of its start and its end. With `wait_for_cancel`
    /// it runs until the cancel token of its batch fires, as `sleep 30` does.
    fn probe_tools(wait_for_cancel: bool) -> (Arc<AgentToolRegistry>, Arc<Notify>, Arc<Notify>) {
        let (started, ended) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (on_start, on_end) = (started.clone(), ended.clone());
        let mut tools = AgentToolRegistry::new();
        tools.register(
            "probe",
            ToolSchema::new("probe", "A probe", JsonSchema::new("object")),
            Arc::new(move |_args| {
                on_start.notify_one();
                if wait_for_cancel {
                    let cancel = hermes_core::tool_cancel::current_tool_cancel();
                    // A tool that nobody cancels ends by itself, so that a red run cannot hang
                    // the runtime that waits for this thread when it is dropped.
                    tokio::task::block_in_place(|| {
                        let wait =
                            tokio::time::timeout(Duration::from_secs(10), cancel.cancelled());
                        let _ = tokio::runtime::Handle::current().block_on(wait);
                    });
                }
                on_end.notify_one();
                Ok("probe done".to_string())
            }),
        );
        (Arc::new(tools), started, ended)
    }

    /// The agent of a turn over the fake `provider`; it keeps no file outside `home`.
    fn scripted_agent(
        provider: &Arc<ScriptedProvider>,
        tools: Arc<AgentToolRegistry>,
        control: &TurnControl,
        home: &tempfile::TempDir,
    ) -> (AgentLoop, InterruptController) {
        let config = AgentConfig {
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            ..AgentConfig::default()
        };
        turn_agent(config, tools, provider.clone(), control, None, false, None)
    }

    fn nothing_to_stream() -> Option<Arc<dyn Fn(String) + Send + Sync>> {
        Some(Arc::new(|_| {}))
    }

    /// Fails the test instead of hanging when the turn never ends. It is no time limit: the
    /// tests never assert how long a turn took.
    async fn ends<T>(turn: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(30), turn)
            .await
            .expect("the turn ends")
    }

    #[tokio::test]
    async fn a_turn_gives_its_tool_call_and_result_to_the_history() {
        let home = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![Step::CallProbe, Step::Say("done")]);
        let control = TurnControl::default();
        let (tools, _, _) = probe_tools(false);
        let (agent, interrupt) = scripted_agent(&provider, tools, &control, &home);
        let history = vec![
            Message::user("before"),
            Message::assistant("old answer"),
            Message::user("go"),
        ];
        let result = ends(run_agent(
            agent,
            interrupt,
            history,
            nothing_to_stream(),
            control.clone(),
        ))
        .await;
        assert_eq!(result.unwrap(), "done");

        let added = control.take_messages();

        assert!(added
            .iter()
            .all(|m| m.content.as_deref() != Some("old answer")));
        assert!(added.iter().any(|m| m.tool_calls.is_some()), "{added:?}");
        assert!(
            added
                .iter()
                .any(|m| m.tool_call_id.as_deref() == Some("call-1")),
            "{added:?}"
        );
    }

    #[tokio::test]
    async fn a_stalled_stream_ends_on_cancel_and_keeps_the_text_so_far() {
        let home = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![Step::SayThenStall("Нача")]);
        let control = TurnControl::default();
        let (agent, interrupt) = scripted_agent(
            &provider,
            Arc::new(AgentToolRegistry::new()),
            &control,
            &home,
        );
        let said = Arc::new(Notify::new());
        let on_text: Arc<dyn Fn(String) + Send + Sync> = {
            let said = said.clone();
            Arc::new(move |_| said.notify_one())
        };
        let cancel_after_text = async {
            said.notified().await;
            control.cancel.cancel();
        };
        let (result, ()) = ends(async {
            tokio::join!(
                run_agent(
                    agent,
                    interrupt,
                    vec![Message::user("go")],
                    Some(on_text),
                    control.clone()
                ),
                cancel_after_text
            )
        })
        .await;
        assert_eq!(result.unwrap(), "Нача");
        assert!(control.was_interrupted());
    }

    #[tokio::test]
    async fn a_token_that_fired_before_the_start_ends_the_turn_without_a_request() {
        let home = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![Step::SayThenStall("never asked")]);
        let control = TurnControl::default();
        control.cancel.cancel();
        let (agent, interrupt) = scripted_agent(
            &provider,
            Arc::new(AgentToolRegistry::new()),
            &control,
            &home,
        );
        let result = ends(run_agent(
            agent,
            interrupt,
            vec![Message::user("go")],
            nothing_to_stream(),
            control.clone(),
        ))
        .await;
        assert_eq!(result.unwrap(), "");
        assert!(control.was_interrupted());
        assert!(
            provider.requests().is_empty(),
            "a stopped turn asks no model"
        );
    }

    #[tokio::test]
    async fn an_interrupt_before_the_first_text_gives_no_answer_of_an_older_turn() {
        let home = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![Step::SayThenStall("never asked")]);
        let control = TurnControl::default();
        control.cancel.cancel();
        let (agent, interrupt) = scripted_agent(
            &provider,
            Arc::new(AgentToolRegistry::new()),
            &control,
            &home,
        );
        let history = vec![
            Message::user("first question"),
            Message::assistant("old answer"),
            Message::user("second question"),
        ];
        let result = ends(run_agent(
            agent,
            interrupt,
            history,
            nothing_to_stream(),
            control.clone(),
        ))
        .await;
        assert_eq!(result.unwrap(), "");
        assert!(control.was_interrupted());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_running_tool_ends_on_cancel() {
        let home = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![Step::CallProbe]);
        let control = TurnControl::default();
        let (tools, started, ended) = probe_tools(true);
        let (agent, interrupt) = scripted_agent(&provider, tools, &control, &home);
        let cancel_when_running = async {
            started.notified().await;
            control.cancel.cancel();
        };
        let (result, ()) = ends(async {
            tokio::join!(
                run_agent(
                    agent,
                    interrupt,
                    vec![Message::user("go")],
                    nothing_to_stream(),
                    control.clone()
                ),
                cancel_when_running
            )
        })
        .await;
        assert_eq!(result.unwrap(), "");
        assert!(control.was_interrupted());
        // The tool itself stopped: its wait on the cancel token is over.
        ends(ended.notified()).await;
        assert_eq!(
            provider.requests().len(),
            1,
            "no request after the interrupt"
        );
    }

    #[tokio::test]
    async fn steer_text_in_the_buffer_reaches_the_last_tool_result_of_the_next_request() {
        let home = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![Step::CallProbe, Step::Say("done")]);
        let control = TurnControl::default();
        assert!(control.push_steer("go left"));
        let (tools, _, _) = probe_tools(false);
        let (agent, interrupt) = scripted_agent(&provider, tools, &control, &home);
        let result = ends(run_agent(
            agent,
            interrupt,
            vec![Message::user("go")],
            nothing_to_stream(),
            control.clone(),
        ))
        .await;
        assert_eq!(result.unwrap(), "done");
        assert!(!control.was_interrupted());
        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        let tool_text = requests[1]
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::Tool)
            .and_then(|m| m.content.clone())
            .expect("the second request carries the tool result");
        assert!(tool_text.starts_with("probe done"), "{tool_text}");
        assert!(
            tool_text.ends_with("go left\n[/OUT-OF-BAND USER MESSAGE]"),
            "{tool_text}"
        );
        assert_eq!(control.take_steer(), None, "the agent took the text");
    }

    #[tokio::test]
    async fn a_turn_without_an_interrupt_returns_its_answer_and_leaves_the_flag() {
        let home = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(vec![Step::Say("Готово")]);
        let control = TurnControl::default();
        let (agent, interrupt) = scripted_agent(
            &provider,
            Arc::new(AgentToolRegistry::new()),
            &control,
            &home,
        );
        let streamed = Arc::new(Mutex::new(String::new()));
        let on_text: Arc<dyn Fn(String) + Send + Sync> = {
            let streamed = streamed.clone();
            Arc::new(move |text| streamed.lock().unwrap().push_str(&text))
        };
        let result = ends(run_agent(
            agent,
            interrupt,
            vec![Message::user("go")],
            Some(on_text),
            control.clone(),
        ))
        .await;
        assert_eq!(result.unwrap(), "Готово");
        assert_eq!(*streamed.lock().unwrap(), "Готово");
        assert!(!control.was_interrupted());
    }

    /// The agent of a chat turn can start children: without an orchestrator `delegate_task`
    /// starts nothing and `subagents` fails.
    #[test]
    fn gateway_turn_agent_has_a_sub_agent_orchestrator() {
        let home = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider::new(Vec::new());
        let (agent, _) = scripted_agent(
            &provider,
            Arc::new(AgentToolRegistry::new()),
            &TurnControl::default(),
            &home,
        );

        assert!(agent.sub_agent_orchestrator().is_some());
    }

    /// A platform that takes every message and shows nothing.
    struct QuietAdapter;

    #[async_trait::async_trait]
    impl PlatformAdapter for QuietAdapter {
        async fn start(&self) -> Result<(), GatewayError> {
            Ok(())
        }

        async fn stop(&self) -> Result<(), GatewayError> {
            Ok(())
        }

        async fn send_message(
            &self,
            _chat_id: &str,
            _text: &str,
            _parse_mode: Option<ParseMode>,
        ) -> Result<(), GatewayError> {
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
            "telegram"
        }
    }

    /// A bot whose one turn runs now: it answers only after `control.cancel` fired (when
    /// `obeys` is false, never). `ended` is set when the turn is over.
    async fn bot_with_a_running_turn(obeys: bool) -> (Messaging, Arc<AtomicBool>) {
        let gateway = build_gateway(&config_with_telegram(&["5"]));
        gateway
            .register_adapter("telegram", Arc::new(QuietAdapter))
            .await;
        let ended = Arc::new(AtomicBool::new(false));
        let started = Arc::new(Notify::new());
        let handler: StreamingMessageHandlerWithContext = {
            let (ended, started) = (ended.clone(), started.clone());
            Arc::new(move |_messages, ctx, _on_text| {
                let (ended, started) = (ended.clone(), started.clone());
                Box::pin(async move {
                    started.notify_one();
                    if obeys {
                        ctx.control.cancel.cancelled().await;
                        // Wrapping up takes a while: `stop` has to wait for it.
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        ctx.control.mark_interrupted();
                        ended.store(true, Ordering::SeqCst);
                        Ok("stopped".to_string())
                    } else {
                        std::future::pending().await
                    }
                })
            })
        };
        gateway.set_streaming_handler_with_context(handler).await;
        let message = IncomingMessage {
            platform: "telegram".into(),
            chat_id: "42".into(),
            user_id: "5".into(),
            text: "hi".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };
        let routing = gateway.clone();
        tokio::spawn(async move { routing.route_message(&message).await });
        started.notified().await;
        let messaging = Messaging {
            children: Default::default(),
            gateway,
            registered: Vec::new(),
            errors: Vec::new(),
            tasks: Vec::new(),
        };
        (messaging, ended)
    }

    /// A platform that keeps what was sent to which chat.
    #[derive(Default)]
    struct SentAdapter(Mutex<Vec<(String, String)>>);

    #[async_trait::async_trait]
    impl PlatformAdapter for SentAdapter {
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
            self.0.lock().unwrap().push((chat_id.into(), text.into()));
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
            "telegram"
        }
    }

    #[tokio::test]
    async fn the_result_of_a_cron_job_reaches_its_chat() {
        let mut config = config_with_telegram(&["5"]);
        config.platforms.get_mut("telegram").unwrap().home_channel = Some("7".into());
        let gateway = build_gateway(&config);
        let sent = Arc::new(SentAdapter::default());
        gateway.register_adapter("telegram", sent.clone()).await;

        let dir = tempfile::tempdir().unwrap();
        let mut scheduler = hermes_cron::cron_scheduler_for_data_dir(dir.path().into());
        let (finished, chats) = tokio::sync::broadcast::channel(4);
        scheduler.set_completion_broadcast(finished);
        // A job with a chat id, one for the home channel and one that stays local.
        for deliver in ["telegram:42", "telegram", "local"] {
            let mut job = hermes_cron::CronJob::new("0 9 * * *", "say hello");
            job.name = Some(deliver.into());
            job.deliver = hermes_cron::DeliverConfig::parse(deliver);
            let id = scheduler.create_job(job).await.unwrap();
            scheduler.run_job(&id).await.unwrap();
        }
        drop(scheduler);
        ends(deliver_cron_results(Some(gateway), config, chats)).await;

        let sent = sent.0.lock().unwrap();
        let chat_ids: Vec<&str> = sent.iter().map(|(chat, _)| chat.as_str()).collect();
        assert_eq!(chat_ids, ["42", "7"]);
        assert!(sent[0].1.contains("telegram:42"), "{}", sent[0].1);
        assert!(sent[0].1.contains("minimal stub LLM"), "{}", sent[0].1);
    }

    #[tokio::test]
    async fn stop_interrupts_the_running_turn_and_waits_for_its_end() {
        let (messaging, ended) = bot_with_a_running_turn(true).await;
        messaging.stop(std::future::pending()).await;
        assert!(
            ended.load(Ordering::SeqCst),
            "stop returned before the turn ended"
        );
    }

    #[tokio::test]
    async fn stop_leaves_a_turn_that_does_not_end_after_the_limit() {
        let (messaging, ended) = bot_with_a_running_turn(false).await;
        ends(messaging.stop_within(Duration::from_millis(50), std::future::pending())).await;
        assert!(!ended.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_second_signal_cuts_the_wait_and_the_platform_tasks_end() {
        let (mut messaging, _) = bot_with_a_running_turn(false).await;
        let task = tokio::spawn(std::future::pending::<()>());
        let watch = task.abort_handle();
        messaging.tasks.push(task);
        // The limit is an hour: only the cut can end the wait before `ends` gives up.
        ends(messaging.stop_within(Duration::from_secs(3600), std::future::ready(()))).await;
        tokio::task::yield_now().await;
        assert!(watch.is_finished());
    }
}

/// The question about a dangerous command, through a fake platform with buttons.
#[cfg(test)]
mod approval_tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;

    use hermes_config::PlatformConfig;
    use hermes_core::tool_cancel::{CancellationToken, TOOL_CANCEL};
    use hermes_core::traits::{ChoiceAnswer, ChoiceQuestion};
    use hermes_core::{ParseMode, PlatformAdapter};
    use hermes_tools::approval::{ApprovalBackend, ApprovalChoice};

    /// A platform with buttons: it keeps every question and answers from a script. With
    /// no answer left it waits for the cancel, as a card that nobody presses.
    struct CardAdapter {
        asked: Mutex<Vec<(String, ChoiceQuestion)>>,
        answers: Mutex<VecDeque<ChoiceAnswer>>,
        cancelled: AtomicBool,
        /// The texts that `send_message` put into the chats.
        sent: Mutex<Vec<(String, String)>>,
    }

    impl CardAdapter {
        fn new(answers: Vec<ChoiceAnswer>) -> Arc<Self> {
            Arc::new(Self {
                asked: Mutex::new(Vec::new()),
                answers: Mutex::new(answers.into()),
                cancelled: AtomicBool::new(false),
                sent: Mutex::new(Vec::new()),
            })
        }

        fn questions(&self) -> Vec<ChoiceQuestion> {
            self.asked
                .lock()
                .unwrap()
                .iter()
                .map(|(_, question)| question.clone())
                .collect()
        }
    }

    #[async_trait::async_trait]
    impl PlatformAdapter for CardAdapter {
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
            self.sent
                .lock()
                .unwrap()
                .push((chat_id.into(), text.into()));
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
            "telegram"
        }

        async fn ask_choice(
            &self,
            chat_id: &str,
            question: &ChoiceQuestion,
            cancel: &CancellationToken,
        ) -> ChoiceAnswer {
            self.asked
                .lock()
                .unwrap()
                .push((chat_id.to_string(), question.clone()));
            let next = self.answers.lock().unwrap().pop_front();
            match next {
                Some(answer) => answer,
                None => {
                    cancel.cancelled().await;
                    self.cancelled.store(true, Ordering::SeqCst);
                    ChoiceAnswer::Cancelled
                }
            }
        }
    }

    /// A gateway with the fake platform and a session in the chats 42 and 43 of user 5.
    struct Chats {
        gateway: Arc<Gateway>,
        adapter: Arc<CardAdapter>,
        approval: ChatApproval,
        key_42: String,
        key_43: String,
    }

    async fn chats(answers: Vec<ChoiceAnswer>, timeout: Duration) -> Chats {
        chats_with(answers, timeout, false).await
    }

    /// `chats` over a card that offers "Always Allow" when `allow_permanent` is set.
    async fn chats_with(
        answers: Vec<ChoiceAnswer>,
        timeout: Duration,
        allow_permanent: bool,
    ) -> Chats {
        let mut config = GatewayConfig::default();
        config.platforms.insert(
            "telegram".to_string(),
            PlatformConfig {
                enabled: true,
                allowed_users: vec!["5".to_string()],
                ..Default::default()
            },
        );
        let gateway = build_gateway(&config);
        let adapter = CardAdapter::new(answers);
        gateway.register_adapter("telegram", adapter.clone()).await;
        let sessions = gateway.session_manager();
        for chat in ["42", "43"] {
            sessions.get_or_create_session("telegram", chat, "5").await;
        }
        Chats {
            approval: ChatApproval::new(gateway.clone(), timeout, allow_permanent),
            key_42: sessions.compose_session_key("telegram", "42", "5"),
            key_43: sessions.compose_session_key("telegram", "43", "5"),
            gateway,
            adapter,
        }
    }

    const FIVE_MINUTES: Duration = Duration::from_secs(300);

    /// The question of a turn that runs `command` in `/work/a`.
    fn request(command: &str, reason: &str) -> hermes_tools::approval::ApprovalRequest {
        hermes_tools::approval::ApprovalRequest {
            command: command.to_string(),
            description: reason.to_string(),
            folder: std::path::PathBuf::from("/work/a"),
            prefixes: hermes_tools::approval::always_prefixes(command),
        }
    }

    impl Chats {
        /// `confirm` as the turn of a chat calls it.
        async fn confirm(&self, chat: &str, command: &str, reason: &str) -> ApprovalChoice {
            self.confirm_request(chat, &request(command, reason)).await
        }

        async fn confirm_request(
            &self,
            chat: &str,
            request: &hermes_tools::approval::ApprovalRequest,
        ) -> ApprovalChoice {
            let key = if chat == "42" {
                &self.key_42
            } else {
                &self.key_43
            };
            APPROVAL_CHAT
                .scope(
                    ApprovalChat {
                        platform: "telegram".to_string(),
                        chat_id: chat.to_string(),
                        session_key: key.clone(),
                    },
                    self.approval.confirm(request),
                )
                .await
        }
    }

    /// `ask_all` as the turn of chat 42 calls it, with one question of three choices.
    async fn ask_chat_42(chats: &Chats) -> serde_json::Value {
        let clarify = ChatClarify::new(chats.gateway.clone(), FIVE_MINUTES);
        let question = Question {
            question: "Какая база?".to_string(),
            choices: ["postgres", "sqlite", "mysql"].map(String::from).to_vec(),
            multi_select: false,
        };
        let chat = ApprovalChat {
            platform: "telegram".to_string(),
            chat_id: "42".to_string(),
            session_key: chats.key_42.clone(),
        };
        let reply = APPROVAL_CHAT
            .scope(chat, clarify.ask_all(&[question]))
            .await
            .expect("clarify");
        serde_json::from_str(&reply).expect("json")
    }

    #[tokio::test]
    async fn a_question_of_a_chat_turn_gets_three_buttons_and_other() {
        let chats = chats(vec![ChoiceAnswer::Chosen("1".into())], FIVE_MINUTES).await;

        let reply = ask_chat_42(&chats).await;

        assert_eq!(reply["responses"][0]["user_response"], "sqlite");
        assert_eq!(reply["outcome"], "answered");
        let asked = chats.adapter.questions();
        let labels: Vec<_> = asked[0].options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["1", "2", "3", "Другое"]);
        assert!(asked[0].text.contains("2. sqlite"), "{}", asked[0].text);
    }

    #[tokio::test]
    async fn send_message_of_a_chat_turn_reaches_the_chat() {
        let chats = chats(Vec::new(), FIVE_MINUTES).await;
        let mut config = GatewayConfig::default();
        config.approval.timeout = 1;
        let registry = chat_registry(&config, Some(chats.gateway.clone())).await;
        let reply = registry
            .dispatch_async(
                "send_message",
                serde_json::json!({"channel": "telegram:43", "message": "Готово"}),
            )
            .await;

        let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["status"], "delivered", "{reply}");
        assert_eq!(
            chats.adapter.sent.lock().unwrap().clone(),
            vec![("43".to_string(), "Готово".to_string())]
        );
    }

    #[tokio::test]
    async fn other_takes_the_next_text_of_the_chat() {
        let chats = chats(vec![ChoiceAnswer::Chosen("other".into())], FIVE_MINUTES).await;
        let (inbound, rx) = tokio::sync::mpsc::channel(1);
        chats
            .gateway
            .register_adapter_with_inbound("telegram", chats.adapter.clone(), rx)
            .await;
        let typed = async {
            // The waiter opens after the press of the button.
            while chats.adapter.questions().is_empty() {
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            inbound
                .send(hermes_gateway::gateway::IncomingMessage {
                    platform: "telegram".into(),
                    chat_id: "42".into(),
                    user_id: "5".into(),
                    text: "sqlite".into(),
                    message_id: None,
                    is_dm: true,
                    reply_to_message_id: None,
                })
                .await
                .unwrap();
        };

        let (reply, ()) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(5), ask_chat_42(&chats)),
            typed
        );

        let reply = reply.expect("the text answers the question");
        assert_eq!(reply["responses"][0]["user_response"], "sqlite");
    }

    /// A typed number, or several numbers, answers the card while its buttons are open.
    #[tokio::test]
    async fn typed_numbers_answer_the_open_card() {
        for (multi_select, text, expected) in [
            (false, "2", serde_json::json!("sqlite")),
            (false, "MySQL", serde_json::json!("mysql")),
            (true, "1, 3", serde_json::json!(["postgres", "mysql"])),
            (true, "3 1", serde_json::json!(["mysql", "postgres"])),
        ] {
            // No button is pressed: the card waits.
            let chats = chats(vec![], FIVE_MINUTES).await;
            let (inbound, rx) = tokio::sync::mpsc::channel(1);
            chats
                .gateway
                .register_adapter_with_inbound("telegram", chats.adapter.clone(), rx)
                .await;
            let typed = async {
                while chats.adapter.questions().is_empty() {
                    tokio::task::yield_now().await;
                }
                inbound
                    .send(hermes_gateway::gateway::IncomingMessage {
                        platform: "telegram".into(),
                        chat_id: "42".into(),
                        user_id: "5".into(),
                        text: text.into(),
                        message_id: None,
                        is_dm: true,
                        reply_to_message_id: None,
                    })
                    .await
                    .unwrap();
            };
            let clarify = ChatClarify::new(chats.gateway.clone(), FIVE_MINUTES);
            let question = Question {
                question: "Какая база?".to_string(),
                choices: ["postgres", "sqlite", "mysql"].map(String::from).to_vec(),
                multi_select,
            };
            let chat = ApprovalChat {
                platform: "telegram".to_string(),
                chat_id: "42".to_string(),
                session_key: chats.key_42.clone(),
            };
            let asked = APPROVAL_CHAT.scope(chat, clarify.ask_all(std::slice::from_ref(&question)));

            let (reply, ()) =
                tokio::join!(tokio::time::timeout(Duration::from_secs(5), asked), typed);

            let reply = reply.expect("the text answers the question").unwrap();
            let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
            let response = &reply["responses"][0]["user_response"];
            assert_eq!(response, &expected, "{text}: {reply}");
        }
    }

    #[tokio::test]
    async fn a_typed_approve_or_deny_answers_the_waiting_card() {
        for (allow, expected) in [(true, ApprovalChoice::Once), (false, ApprovalChoice::Deny)] {
            // No button is pressed: the card waits.
            let chats = chats(vec![], FIVE_MINUTES).await;

            let (choice, ()) = tokio::join!(
                chats.confirm("42", "rm -rf /tmp/x", "recursive delete"),
                async {
                    while !chats.gateway.answer_approval(&chats.key_42, allow) {
                        tokio::task::yield_now().await;
                    }
                }
            );

            assert_eq!(choice, expected);
        }
    }

    #[tokio::test]
    async fn an_unpressed_card_is_a_cancelled_question() {
        let chats = chats(vec![ChoiceAnswer::TimedOut], FIVE_MINUTES).await;

        let reply = ask_chat_42(&chats).await;

        assert_eq!(reply["outcome"], "cancelled");
        assert_eq!(reply["responses"][0]["status"], "unanswered");
    }

    #[test]
    fn a_time_limit_reads_as_the_python_card_says() {
        assert_eq!(approval_window(300), "5 minutes");
        assert_eq!(approval_window(90), "90 seconds");
        assert_eq!(approval_window(7200), "2 hours");
        assert_eq!(approval_window(60), "1 minute");
        assert_eq!(approval_window(3600), "1 hour");
        assert_eq!(approval_window(1), "1 second");
        assert_eq!(approval_window(0), "0 seconds");
    }

    #[test]
    fn the_fence_is_longer_than_any_run_of_backquotes_in_the_text() {
        assert_eq!(code_fence("ls -la"), "```");
        assert_eq!(code_fence("echo `date`"), "```");
        assert_eq!(code_fence("echo ```x```"), "````");
        assert_eq!(code_fence("a ```` b ` c"), "`````");
    }

    #[tokio::test]
    async fn a_chat_in_yolo_mode_is_not_asked() {
        // Two answers: a yolo chat that is asked anyway takes one and fails at once.
        let deny = || ChoiceAnswer::Chosen("deny".into());
        let chats = chats(vec![deny(), deny()], FIVE_MINUTES).await;
        chats
            .gateway
            .route_message(&hermes_gateway::gateway::IncomingMessage {
                platform: "telegram".into(),
                chat_id: "42".into(),
                user_id: "5".into(),
                text: "/yolo".into(),
                message_id: None,
                is_dm: true,
                reply_to_message_id: None,
            })
            .await
            .unwrap();

        let in_yolo = chats
            .confirm("42", "rm -rf build", "recursive delete")
            .await;
        let other = chats
            .confirm("43", "rm -rf build", "recursive delete")
            .await;

        assert_eq!(in_yolo, ApprovalChoice::Once);
        assert_eq!(other, ApprovalChoice::Deny, "the other chat is still asked");
    }

    #[tokio::test]
    async fn the_card_names_the_command_the_reason_the_time_and_three_buttons() {
        let chats = chats(vec![ChoiceAnswer::Chosen("once".into())], FIVE_MINUTES).await;

        let choice = chats
            .confirm("42", "rm -rf /tmp/x", "recursive delete")
            .await;

        assert_eq!(choice, ApprovalChoice::Once);
        let asked = chats.adapter.asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].0, "42");
        let question = &asked[0].1;
        assert_eq!(
            question.text,
            "⚠️ **Hermes wants to run a command that needs your OK**\n```\nrm -rf /tmp/x\n```\n\
             Why it was flagged: recursive delete\n\n\
             If you don't answer within 5 minutes it will NOT run."
        );
        let buttons: Vec<_> = question
            .options
            .iter()
            .map(|o| (o.label.as_str(), o.value.as_str()))
            .collect();
        assert_eq!(
            buttons,
            [
                ("Allow Once", "once"),
                ("Allow Session", "session"),
                ("Deny", "deny")
            ]
        );
        assert_eq!(question.timeout, FIVE_MINUTES);
    }

    #[tokio::test]
    async fn the_time_limit_of_the_card_is_the_one_given_to_the_approval() {
        let chats = chats(
            vec![ChoiceAnswer::Chosen("deny".into())],
            Duration::from_secs(90),
        )
        .await;

        chats
            .confirm("42", "rm -rf /tmp/x", "recursive delete")
            .await;

        let question = &chats.adapter.questions()[0];
        assert_eq!(question.timeout, Duration::from_secs(90));
        assert!(question
            .text
            .ends_with("If you don't answer within 90 seconds it will NOT run."));
        assert!(question.timed_out.contains("timed out after 90 seconds"));
    }

    #[tokio::test]
    async fn an_empty_reason_reads_as_a_dangerous_command() {
        let chats = chats(vec![ChoiceAnswer::Chosen("deny".into())], FIVE_MINUTES).await;

        chats.confirm("42", "rm -rf /tmp/x", "  ").await;

        let question = &chats.adapter.questions()[0];
        assert!(question
            .text
            .contains("Why it was flagged: dangerous command\n"));
    }

    #[tokio::test]
    async fn the_text_of_each_end_has_no_time_line_and_tells_how_it_ended() {
        let chats = chats(vec![ChoiceAnswer::Chosen("deny".into())], FIVE_MINUTES).await;

        chats
            .confirm("42", "rm -rf /tmp/x", "recursive delete")
            .await;

        let question = &chats.adapter.questions()[0];
        let head =
            "⚠️ **Hermes wants to run a command that needs your OK**\n```\nrm -rf /tmp/x\n```\n\
                    Why it was flagged: recursive delete\n\n";
        let done: Vec<_> = question.options.iter().map(|o| o.done.clone()).collect();
        assert_eq!(
            done,
            [
                format!("{head}— ✅ Allowed once"),
                format!("{head}— ✅ This command is allowed for this chat session"),
                format!("{head}— ❌ Denied"),
            ]
        );
        assert_eq!(
            question.timed_out,
            format!("{head}— ⌛ Approval timed out after 5 minutes. The command was NOT run.")
        );
        assert_eq!(
            question.cancelled,
            format!("{head}— ⚡ Interrupted. The command was NOT run.")
        );
        assert!(!question.timed_out.contains("If you don't answer"));
    }

    #[tokio::test]
    async fn a_long_command_is_whole_in_the_card_and_cut_in_the_end_text() {
        let chats = chats(vec![ChoiceAnswer::Chosen("deny".into())], FIVE_MINUTES).await;
        let command = format!("echo {}", "x".repeat(2500));

        chats.confirm("42", &command, "long").await;

        let question = &chats.adapter.questions()[0];
        assert!(
            question.text.contains(&command),
            "the card shows the whole command"
        );
        for end in [
            &question.options[0].done,
            &question.timed_out,
            &question.cancelled,
        ] {
            assert!(!end.contains(&command));
            let shown = end.split('\n').nth(2).unwrap();
            assert_eq!(shown.chars().count(), 1000);
            assert!(shown.ends_with('…'));
        }
    }

    #[tokio::test]
    async fn a_command_with_backquotes_gets_a_fence_that_it_cannot_close() {
        let chats = chats(vec![ChoiceAnswer::Chosen("deny".into())], FIVE_MINUTES).await;
        let command = "echo ```x``` ````y````";

        chats.confirm("42", command, "shell").await;

        let question = &chats.adapter.questions()[0];
        assert!(question
            .text
            .contains(&format!("`````\n{command}\n`````\n")));
        assert!(question
            .timed_out
            .contains(&format!("`````\n{command}\n`````\n")));
    }

    #[tokio::test]
    async fn the_answers_of_the_chat_become_the_choices_of_the_approval() {
        let chats = chats_with(
            vec![
                ChoiceAnswer::Chosen("once".into()),
                ChoiceAnswer::Chosen("session".into()),
                ChoiceAnswer::Chosen("deny".into()),
                ChoiceAnswer::Chosen("always".into()),
                ChoiceAnswer::Chosen("no-such-button".into()),
                ChoiceAnswer::TimedOut,
                ChoiceAnswer::Cancelled,
                ChoiceAnswer::Unavailable,
            ],
            FIVE_MINUTES,
            true,
        )
        .await;

        let mut choices = Vec::new();
        for n in 0..8 {
            choices.push(
                chats
                    .confirm("42", &format!("rm -rf /tmp/{n}"), "delete")
                    .await,
            );
        }

        assert_eq!(
            choices,
            [
                ApprovalChoice::Once,
                ApprovalChoice::Session,
                ApprovalChoice::Deny,
                ApprovalChoice::Always,
                // a button that the card does not have never allows anything
                ApprovalChoice::Deny,
                ApprovalChoice::TimedOut,
                ApprovalChoice::Deny,
                // no buttons on the platform: nobody could be asked
                ApprovalChoice::Unavailable,
            ]
        );
    }

    /// The buttons of a card as `(label, value)`.
    fn buttons(question: &ChoiceQuestion) -> Vec<(&str, &str)> {
        question
            .options
            .iter()
            .map(|o| (o.label.as_str(), o.value.as_str()))
            .collect()
    }

    #[tokio::test]
    async fn approval_card_offers_always_allow_with_the_prefix_and_folder() {
        let chats = chats_with(
            vec![ChoiceAnswer::Chosen("always".into())],
            FIVE_MINUTES,
            true,
        )
        .await;

        let choice = chats
            .confirm("42", "cd /x && rm -rf /tmp/x", "recursive delete")
            .await;

        assert_eq!(choice, ApprovalChoice::Always);
        let question = &chats.adapter.questions()[0];
        assert_eq!(
            buttons(question),
            [
                ("Allow Once", "once"),
                ("Allow Session", "session"),
                ("Always Allow", "always"),
                ("Deny", "deny"),
            ]
        );
        // What the button remembers: the start of each command and the folder.
        assert!(
            question
                .text
                .contains("Always Allow: `cd`, `rm` in `/work/a`\n"),
            "{}",
            question.text
        );
        assert!(question.text.ends_with("it will NOT run."));
        let always = &question.options[2].done;
        assert!(
            always.ends_with("— ✅ Always allowed: `cd`, `rm` in `/work/a`"),
            "{always}"
        );
        // The time line stays out of every end text.
        assert!(!always.contains("If you don't answer"));
    }

    #[tokio::test]
    async fn approval_card_hides_always_when_allow_permanent_is_false() {
        let chats = chats_with(
            vec![ChoiceAnswer::Chosen("always".into())],
            FIVE_MINUTES,
            false,
        )
        .await;

        let choice = chats
            .confirm("42", "rm -rf /tmp/x", "recursive delete")
            .await;

        // The answer of a button that the card does not have never remembers anything.
        assert_eq!(choice, ApprovalChoice::Deny);
        let question = &chats.adapter.questions()[0];
        assert_eq!(
            buttons(question),
            [
                ("Allow Once", "once"),
                ("Allow Session", "session"),
                ("Deny", "deny"),
            ]
        );
        assert!(!question.text.contains("Always Allow"), "{}", question.text);
    }

    #[tokio::test]
    async fn approval_card_has_no_always_allow_when_nothing_can_be_remembered() {
        let chats = chats_with(
            vec![ChoiceAnswer::Chosen("deny".into())],
            FIVE_MINUTES,
            true,
        )
        .await;
        let mut nothing = request("rm -rf /tmp/x", "recursive delete");
        nothing.prefixes.clear();

        chats.confirm_request("42", &nothing).await;

        let question = &chats.adapter.questions()[0];
        assert_eq!(buttons(question).len(), 3);
        assert!(!question.text.contains("Always Allow"), "{}", question.text);
    }

    #[tokio::test]
    async fn approval_card_has_no_always_allow_for_a_line_with_a_redirection_or_substitution() {
        // No rule ever allows such a line, so the button would save a rule that
        // changes nothing: the card has no "Always Allow" at all.
        for command in [
            "sudo make test 2>&1 | tail",
            "rm -rf build > log",
            "sudo echo $(id)",
            "sudo echo `id`",
            "sudo diff <(a) b",
        ] {
            let chats = chats_with(
                vec![ChoiceAnswer::Chosen("once".into())],
                FIVE_MINUTES,
                true,
            )
            .await;

            let choice = chats.confirm("42", command, "run shell command").await;

            assert_eq!(choice, ApprovalChoice::Once, "{command}");
            let question = &chats.adapter.questions()[0];
            assert_eq!(
                buttons(question),
                [
                    ("Allow Once", "once"),
                    ("Allow Session", "session"),
                    ("Deny", "deny"),
                ],
                "{command}"
            );
            assert!(
                !question.text.contains("Always Allow"),
                "{command}: {}",
                question.text
            );
        }
    }

    #[tokio::test]
    async fn a_path_with_a_backquote_is_not_wrapped_in_code() {
        let chats = chats_with(
            vec![ChoiceAnswer::Chosen("deny".into())],
            FIVE_MINUTES,
            true,
        )
        .await;
        let mut odd = request("rm -rf /tmp/x", "recursive delete");
        odd.folder = std::path::PathBuf::from("/work/a`b");

        chats.confirm_request("42", &odd).await;

        let question = &chats.adapter.questions()[0];
        assert!(
            question.text.contains("Always Allow: `rm` in /work/a`b\n"),
            "{}",
            question.text
        );
    }

    #[tokio::test]
    async fn allow_session_is_remembered_for_the_exact_command_in_the_chat() {
        let chats = chats(
            vec![
                ChoiceAnswer::Chosen("session".into()),
                ChoiceAnswer::Chosen("deny".into()),
            ],
            FIVE_MINUTES,
        )
        .await;

        let first = chats.confirm("42", "rm -rf /tmp/x", "delete").await;
        let again = chats.confirm("42", "rm -rf /tmp/x", "delete").await;
        let other = chats.confirm("42", "rm -rf /tmp/y", "delete").await;

        assert_eq!(first, ApprovalChoice::Session);
        assert_eq!(
            again,
            ApprovalChoice::Session,
            "the same command asks nothing"
        );
        assert_eq!(other, ApprovalChoice::Deny, "another command asks");
        assert_eq!(chats.adapter.questions().len(), 2);
    }

    #[tokio::test]
    async fn allow_once_is_not_remembered() {
        let chats = chats(
            vec![
                ChoiceAnswer::Chosen("once".into()),
                ChoiceAnswer::Chosen("deny".into()),
            ],
            FIVE_MINUTES,
        )
        .await;

        chats.confirm("42", "rm -rf /tmp/x", "delete").await;
        let again = chats.confirm("42", "rm -rf /tmp/x", "delete").await;

        assert_eq!(again, ApprovalChoice::Deny);
        assert_eq!(chats.adapter.questions().len(), 2);
    }

    #[tokio::test]
    async fn allow_session_does_not_reach_another_chat() {
        let chats = chats(
            vec![
                ChoiceAnswer::Chosen("session".into()),
                ChoiceAnswer::Chosen("deny".into()),
            ],
            FIVE_MINUTES,
        )
        .await;

        chats.confirm("42", "rm -rf /tmp/x", "delete").await;
        let other_chat = chats.confirm("43", "rm -rf /tmp/x", "delete").await;

        assert_eq!(other_chat, ApprovalChoice::Deny);
        let asked = chats.adapter.asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        assert_eq!(asked[1].0, "43");
    }

    #[tokio::test]
    async fn allow_session_is_forgotten_when_the_chat_is_reset() {
        let chats = chats(
            vec![
                ChoiceAnswer::Chosen("session".into()),
                ChoiceAnswer::Chosen("once".into()),
            ],
            FIVE_MINUTES,
        )
        .await;
        assert_eq!(
            chats.confirm("42", "rm -rf /tmp/x", "delete").await,
            ApprovalChoice::Session
        );

        // `/new` and `/reset` start the session again: `created_at` changes.
        tokio::time::sleep(Duration::from_millis(5)).await;
        chats
            .gateway
            .session_manager()
            .reset_session(&chats.key_42)
            .await;
        let after_reset = chats.confirm("42", "rm -rf /tmp/x", "delete").await;

        assert_eq!(after_reset, ApprovalChoice::Once, "the old answer is gone");
        assert_eq!(chats.adapter.questions().len(), 2);
    }

    #[tokio::test]
    async fn without_a_chat_or_a_platform_nothing_is_allowed() {
        let chats = chats(vec![ChoiceAnswer::Chosen("once".into())], FIVE_MINUTES).await;

        // Outside a turn of a chat (the CLI): no chat to ask.
        let outside = chats
            .approval
            .confirm(&request("rm -rf /tmp/x", "delete"))
            .await;
        // A turn of a platform that is not connected.
        let unknown = APPROVAL_CHAT
            .scope(
                ApprovalChat {
                    platform: "discord".to_string(),
                    chat_id: "42".to_string(),
                    session_key: "k".to_string(),
                },
                chats.approval.confirm(&request("rm -rf /tmp/x", "delete")),
            )
            .await;

        assert_eq!(outside, ApprovalChoice::Unavailable);
        assert_eq!(unknown, ApprovalChoice::Unavailable);
        assert!(chats.adapter.questions().is_empty());
    }

    /// Wait until the fake platform saw the cancel.
    async fn cancelled(adapter: &CardAdapter) -> bool {
        for _ in 0..200 {
            if adapter.cancelled.load(Ordering::SeqCst) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    #[tokio::test]
    async fn a_dropped_confirm_still_settles_the_card() {
        let chats = chats(Vec::new(), FIVE_MINUTES).await;

        // The turn is interrupted: `approve_with` drops the `confirm` future.
        let waited = tokio::time::timeout(
            Duration::from_millis(100),
            chats.confirm("42", "rm -rf /tmp/x", "delete"),
        )
        .await;

        assert!(waited.is_err(), "nobody answered");
        assert!(cancelled(&chats.adapter).await, "the card was left open");
    }

    #[tokio::test]
    async fn an_interrupt_of_the_tools_closes_the_card_and_denies() {
        let chats = chats(Vec::new(), FIVE_MINUTES).await;
        let interrupt = CancellationToken::new();

        let asking = TOOL_CANCEL.scope(
            interrupt.clone(),
            chats.confirm("42", "rm -rf /tmp/x", "delete"),
        );
        let (choice, _) = tokio::join!(asking, async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            interrupt.cancel();
        });

        assert_eq!(choice, ApprovalChoice::Deny);
        assert!(cancelled(&chats.adapter).await);
    }

    // --- A whole turn: fake model -> real terminal tool -> approval -> chat ---

    use futures::stream::{self, BoxStream, StreamExt};
    use hermes_core::{
        FunctionCallDelta, LlmResponse, StreamChunk, StreamDelta, ToolCallDelta, ToolHandler as _,
        ToolSchema,
    };

    /// A model that asks for one `terminal` call per command at its first request, and says
    /// "done" at the next. It keeps the messages of every request.
    struct AsksForCommands {
        commands: Vec<String>,
        requests: Mutex<Vec<Vec<Message>>>,
    }

    impl AsksForCommands {
        fn new(commands: Vec<String>) -> Arc<Self> {
            Arc::new(Self {
                commands,
                requests: Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for AsksForCommands {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            Err(AgentError::Io("the script is for the stream".into()))
        }

        fn chat_completion_stream(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            let first = {
                let mut requests = self.requests.lock().unwrap();
                requests.push(messages.to_vec());
                requests.len() == 1
            };
            let (content, tool_calls, end) = if first {
                let calls = self
                    .commands
                    .iter()
                    .enumerate()
                    .map(|(index, command)| ToolCallDelta {
                        index: index as u32,
                        id: Some(format!("call-{index}")),
                        function: Some(FunctionCallDelta {
                            name: Some("terminal".into()),
                            arguments: Some(serde_json::json!({ "command": command }).to_string()),
                        }),
                    })
                    .collect();
                (None, Some(calls), "tool_calls")
            } else {
                (Some("done".to_string()), None, "stop")
            };
            stream::iter(vec![Ok(StreamChunk {
                delta: Some(StreamDelta {
                    content,
                    tool_calls,
                    extra: None,
                }),
                finish_reason: Some(end.into()),
                usage: None,
            })])
            .boxed()
        }
    }

    /// The approval backend is process-wide: the tests of a whole turn take turns.
    static APPROVAL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Holds the chat approval installed for one test; removes it again when the test ends.
    struct InstalledApproval {
        _turn: tokio::sync::MutexGuard<'static, ()>,
    }

    impl Drop for InstalledApproval {
        fn drop(&mut self) {
            hermes_tools::approval::set_approval_backend(None);
        }
    }

    async fn install_chat_approval(chats: &Chats) -> InstalledApproval {
        let turn = APPROVAL_LOCK.lock().await;
        hermes_tools::approval::set_approval_backend(Some(Arc::new(ChatApproval::new(
            chats.gateway.clone(),
            FIVE_MINUTES,
            false,
        ))));
        InstalledApproval { _turn: turn }
    }

    /// The real `terminal` tool, bridged to the agent as `run_turn` bridges it.
    fn terminal_tools() -> Arc<AgentToolRegistry> {
        let tools = ToolRegistry::new();
        let handler =
            hermes_tools::tools::terminal::TerminalHandler::new(Arc::new(LocalBackend::default()));
        tools.register(
            "terminal",
            "terminal",
            handler.schema(),
            Arc::new(handler),
            Arc::new(|| true),
            vec![],
            true,
            "terminal",
            "",
            None,
        );
        Arc::new(bridge_session_tools(
            &tools,
            &GatewayConfig::default(),
            "gpt-4o",
            "test-session",
        ))
    }

    /// One turn as the streaming handler of `start_messaging` runs it (the pieces that
    /// `run_turn` calls, over a fake model): in the chat 42, or outside any chat.
    async fn run_chat_turn(
        chats: &Chats,
        model: &Arc<AsksForCommands>,
        control: &TurnControl,
        in_chat: bool,
    ) -> Result<String, AgentError> {
        let home = tempfile::tempdir().unwrap();
        let config = AgentConfig {
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            ..AgentConfig::default()
        };
        let (agent, interrupt) = turn_agent(
            config,
            terminal_tools(),
            model.clone(),
            control,
            None,
            false,
            None,
        );
        let turn = run_agent(
            agent,
            interrupt,
            vec![Message::user("clean up")],
            Some(Arc::new(|_| {})),
            control.clone(),
        );
        let chat = in_chat.then(|| ApprovalChat {
            platform: "telegram".to_string(),
            chat_id: "42".to_string(),
            session_key: chats.key_42.clone(),
        });
        tokio::time::timeout(
            Duration::from_secs(30),
            hermes_core::approval_chat::scope_approval_chat(chat, turn),
        )
        .await
        .expect("the turn ends")
    }

    /// A folder with a file in it, and the command that removes it (it needs a confirmation).
    fn removable(dir: &tempfile::TempDir, name: &str) -> (std::path::PathBuf, String) {
        let folder = dir.path().join(name);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("file"), "x").unwrap();
        let command = format!("rm -r {}", folder.display());
        (folder, command)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_card_of_a_dangerous_command_reaches_the_chat_of_the_turn_and_the_command_runs() {
        let chats = chats(vec![ChoiceAnswer::Chosen("once".into())], FIVE_MINUTES).await;
        let _installed = install_chat_approval(&chats).await;
        let dir = tempfile::tempdir().unwrap();
        let (folder, command) = removable(&dir, "build");
        let model = AsksForCommands::new(vec![command.clone()]);

        let answer = run_chat_turn(&chats, &model, &TurnControl::default(), true).await;

        assert_eq!(answer.unwrap(), "done");
        let asked = chats.adapter.asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "one card");
        assert_eq!(asked[0].0, "42", "the card went to the chat of the turn");
        assert!(asked[0].1.text.contains(&command));
        assert!(!folder.exists(), "the command ran after the answer");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_calls_of_one_answer_both_ask_the_chat_of_the_turn() {
        let chats = chats(
            vec![
                ChoiceAnswer::Chosen("once".into()),
                ChoiceAnswer::Chosen("once".into()),
            ],
            FIVE_MINUTES,
        )
        .await;
        let _installed = install_chat_approval(&chats).await;
        let dir = tempfile::tempdir().unwrap();
        let (first, first_command) = removable(&dir, "build-a");
        let (second, second_command) = removable(&dir, "build-b");
        let model = AsksForCommands::new(vec![first_command, second_command]);

        let answer = run_chat_turn(&chats, &model, &TurnControl::default(), true).await;

        assert_eq!(answer.unwrap(), "done");
        let asked: Vec<String> = chats
            .adapter
            .asked
            .lock()
            .unwrap()
            .iter()
            .map(|(chat, _)| chat.clone())
            .collect();
        assert_eq!(asked, ["42", "42"]);
        assert!(!first.exists() && !second.exists(), "both commands ran");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn without_a_chat_the_command_is_not_run_and_the_model_reads_that_nobody_was_asked() {
        let chats = chats(vec![ChoiceAnswer::Chosen("once".into())], FIVE_MINUTES).await;
        let _installed = install_chat_approval(&chats).await;
        let dir = tempfile::tempdir().unwrap();
        let (folder, command) = removable(&dir, "build");
        let model = AsksForCommands::new(vec![command]);

        let answer = run_chat_turn(&chats, &model, &TurnControl::default(), false).await;

        assert_eq!(answer.unwrap(), "done");
        assert!(chats.adapter.questions().is_empty(), "nobody to ask");
        assert!(folder.exists(), "the command was not run");
        let requests = model.requests.lock().unwrap();
        let told = requests[1]
            .iter()
            .filter(|m| m.role == MessageRole::Tool)
            .filter_map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(told.contains("not a refusal by the user"), "{told}");
        assert!(!told.contains("denied"), "{told}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_interrupt_while_the_card_is_open_ends_the_turn_and_cancels_the_question() {
        // No answer in the script: the card stays open until the cancel.
        let chats = chats(Vec::new(), FIVE_MINUTES).await;
        let _installed = install_chat_approval(&chats).await;
        let dir = tempfile::tempdir().unwrap();
        let (folder, command) = removable(&dir, "build");
        let model = AsksForCommands::new(vec![command]);
        let control = TurnControl::default();
        let interrupt_when_asked = async {
            for _ in 0..1000 {
                if !chats.adapter.questions().is_empty() {
                    control.cancel.cancel();
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the card never reached the chat");
        };

        let (answer, ()) = tokio::join!(
            run_chat_turn(&chats, &model, &control, true),
            interrupt_when_asked
        );

        assert_eq!(answer.unwrap(), "");
        assert!(control.was_interrupted());
        assert!(cancelled(&chats.adapter).await, "the card was left open");
        assert!(folder.exists(), "the command was not run");
    }
}

/// Sub-agents in a chat turn: the agent has an orchestrator, a child answers the call, a
/// background child lives in the session and outlives its turn, and its result comes back
/// into the chat.
#[cfg(test)]
mod children_tests {
    use super::*;
    use futures::stream::{self, BoxStream, StreamExt};
    use hermes_core::{
        FunctionCall, FunctionCallDelta, JsonSchema, LlmResponse, ParseMode, PlatformAdapter,
        StreamChunk, StreamDelta, ToolCall, ToolCallDelta, ToolSchema,
    };
    use tokio::sync::{mpsc, Notify};

    /// A model whose answer is a function of the history. The turn itself streams, a child
    /// does not: `child_delay` slows only the requests of children.
    struct HistoryModel {
        respond: Box<dyn Fn(&[Message]) -> Message + Send + Sync>,
        child_delay: Duration,
        requests: Mutex<Vec<Vec<Message>>>,
    }

    impl HistoryModel {
        fn new(
            child_delay: Duration,
            respond: impl Fn(&[Message]) -> Message + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                respond: Box::new(respond),
                child_delay,
                requests: Mutex::new(Vec::new()),
            })
        }

        fn answer(&self, messages: &[Message]) -> Message {
            self.requests.lock().unwrap().push(messages.to_vec());
            (self.respond)(messages)
        }

        /// What the turn read as the result of its call `call_id`.
        fn tool_result(&self, call_id: &str) -> Option<String> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .flatten()
                .find(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some(call_id))
                .and_then(|m| m.content.clone())
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for HistoryModel {
        async fn chat_completion(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            tokio::time::sleep(self.child_delay).await;
            Ok(LlmResponse {
                message: self.answer(messages),
                usage: None,
                model: "history".into(),
                finish_reason: Some("stop".into()),
            })
        }

        fn chat_completion_stream(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            let message = self.answer(messages);
            if message.content.as_deref() == Some(FAIL) {
                let error = AgentError::Config("the model is not reachable".to_string());
                return stream::iter(vec![Err(error)]).boxed();
            }
            let chunk = |content, tool_calls, finish: Option<&str>| StreamChunk {
                delta: Some(StreamDelta {
                    content,
                    tool_calls,
                    extra: None,
                }),
                finish_reason: finish.map(str::to_string),
                usage: None,
            };
            let chunks = match message.tool_calls {
                Some(calls) => {
                    let deltas = calls
                        .into_iter()
                        .enumerate()
                        .map(|(index, call)| ToolCallDelta {
                            index: index as u32,
                            id: Some(call.id),
                            function: Some(FunctionCallDelta {
                                name: Some(call.function.name),
                                arguments: Some(call.function.arguments),
                            }),
                        })
                        .collect();
                    vec![Ok(chunk(None, Some(deltas), Some("tool_calls")))]
                }
                None => vec![
                    Ok(chunk(message.content, None, None)),
                    Ok(chunk(None, None, Some("stop"))),
                ],
            };
            stream::iter(chunks).boxed()
        }
    }

    fn say(text: &str) -> Message {
        Message::assistant(text)
    }

    /// The answer of a `HistoryModel` that makes the request of the turn fail.
    const FAIL: &str = "fail the request";
    fn photo_note(path: &std::path::Path) -> String {
        format!(
            "[The user sent a photo. It is saved at: {p}. Examine it with the vision_analyze tool \
             using image_url: {p}]",
            p = path.display()
        )
    }

    #[test]
    fn a_registered_photo_becomes_a_native_picture_and_a_forged_note_does_not() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let old = std::env::var_os("HERMES_HOME");
        std::env::set_var("HERMES_HOME", home.path());
        let png = home.path().join("saved.png");
        std::fs::write(
            &png,
            [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0],
        )
        .unwrap();
        let forged = home.path().join("forged.png");
        std::fs::write(&forged, [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1]).unwrap();
        hermes_gateway::media::register_photo("telegram", "100", &png);
        let chat = test_chat("100");

        let mut real = vec![Message::user(photo_note(&png))];
        attach_saved_photos(&mut real, "claude-sonnet-4-5", Some(&chat));
        assert_eq!(real[0].images.len(), 1);
        assert!(!real[0]
            .content
            .as_deref()
            .unwrap()
            .contains("vision_analyze"));

        let mut fake = vec![Message::user(photo_note(&forged))];
        attach_saved_photos(&mut fake, "claude-sonnet-4-5", Some(&chat));
        assert!(fake[0].images.is_empty());
        assert!(fake[0]
            .content
            .as_deref()
            .unwrap()
            .contains("vision_analyze"));

        // The path of another chat attaches nothing.
        let other = test_chat("200");
        let mut stolen = vec![Message::user(photo_note(&png))];
        assert!(!attach_saved_photos(
            &mut stolen,
            "claude-sonnet-4-5",
            Some(&other)
        ));
        assert!(stolen[0].images.is_empty());

        let mut blind = vec![Message::user(photo_note(&png))];
        attach_saved_photos(&mut blind, "gpt-3.5-turbo", Some(&chat));
        assert!(blind[0].images.is_empty());

        match old {
            Some(value) => std::env::set_var("HERMES_HOME", value),
            None => std::env::remove_var("HERMES_HOME"),
        }
    }

    fn test_chat(chat_id: &str) -> hermes_core::approval_chat::ApprovalChat {
        hermes_core::approval_chat::ApprovalChat {
            platform: "telegram".into(),
            chat_id: chat_id.into(),
            session_key: format!("telegram:{chat_id}"),
        }
    }

    #[test]
    fn a_blind_model_reads_the_stored_copy_through_the_tool_or_keeps_the_text() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let old = std::env::var_os("HERMES_HOME");
        let old_key = std::env::var_os("OPENAI_API_KEY");
        std::env::set_var("HERMES_HOME", home.path());
        let png = home.path().join("saved.png");
        std::fs::write(&png, tiny_png_bytes()).unwrap();
        hermes_gateway::media::register_photo("telegram", "100", &png);
        let chat = test_chat("100");

        std::env::set_var("OPENAI_API_KEY", "test-key");
        let mut with_tool = vec![Message::user(photo_note(&png))];
        assert!(attach_saved_photos(
            &mut with_tool,
            "gpt-3.5-turbo",
            Some(&chat)
        ));
        let text = with_tool[0].content.clone().unwrap();
        assert!(with_tool[0].images.is_empty());
        assert!(
            text.contains(&home.path().join("images").display().to_string()),
            "{text}"
        );
        assert!(text.contains("vision_analyze"));

        std::env::remove_var("OPENAI_API_KEY");
        let mut without = vec![Message::user(photo_note(&png))];
        assert!(!attach_saved_photos(
            &mut without,
            "gpt-3.5-turbo",
            Some(&chat)
        ));
        assert_eq!(
            without[0].content.as_deref(),
            Some(photo_note(&png).as_str())
        );

        match old_key {
            Some(value) => std::env::set_var("OPENAI_API_KEY", value),
            None => std::env::remove_var("OPENAI_API_KEY"),
        }
        match old {
            Some(value) => std::env::set_var("HERMES_HOME", value),
            None => std::env::remove_var("HERMES_HOME"),
        }
    }

    /// A real tiny PNG, so that the content check of the stored copy accepts it.
    fn tiny_png_bytes() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(2, 2, image::Rgb([9, 9, 9])))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn a_saved_photo_stays_a_picture_in_every_later_request() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let old = std::env::var_os("HERMES_HOME");
        std::env::set_var("HERMES_HOME", home.path());
        let png = home.path().join("saved.png");
        std::fs::write(&png, tiny_png_bytes()).unwrap();
        hermes_gateway::media::register_photo("telegram", "100", &png);
        let chat = test_chat("100");

        let model = HistoryModel::new(Duration::ZERO, |_| say("seen"));
        // Turn 1: the runner turns the note into a picture and hands the message to the history.
        let control = TurnControl::default();
        let mut first = vec![Message::user(photo_note(&png))];
        attach_turn_photos(&mut first, "claude-sonnet-4-5", &control, Some(&chat));
        let (tools, _) = chat_tools();
        let (agent, interrupt) = agent_over(&model, tools, &control, &home, None);
        runtime
            .block_on(ends(run_agent(
                agent,
                interrupt,
                first,
                None,
                control.clone(),
            )))
            .unwrap();
        let kept = control
            .take_user_message()
            .expect("the changed message is kept");
        assert_eq!(kept.images.len(), 1);
        // Turn 2: the history of the chat holds the kept message. Nothing is looked up in the
        // registry of photos for it, so a restart of the gateway changes nothing.
        let history = vec![kept, say("seen"), Message::user("and now?")];
        let control = TurnControl::default();
        let mut second = history.clone();
        attach_turn_photos(&mut second, "claude-sonnet-4-5", &control, Some(&chat));
        let (tools, _) = chat_tools();
        let (agent, interrupt) = agent_over(&model, tools, &control, &home, None);
        runtime
            .block_on(ends(run_agent(agent, interrupt, second, None, control)))
            .unwrap();

        let requests = model.requests.lock().unwrap();
        let first_user = |request: &Vec<Message>| {
            request
                .iter()
                .find(|m| m.role == MessageRole::User)
                .unwrap()
                .clone()
        };
        let bytes = |request: &Vec<Message>| serde_json::to_vec(&first_user(request)).unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(bytes(&requests[0]), bytes(&requests[1]));
        assert_eq!(first_user(&requests[1]).images.len(), 1);
        assert!(!first_user(&requests[1])
            .content
            .as_deref()
            .unwrap()
            .contains("vision_analyze"));
        match old {
            Some(value) => std::env::set_var("HERMES_HOME", value),
            None => std::env::remove_var("HERMES_HOME"),
        }
    }

    fn call(id: &str, name: &str, arguments: &str) -> Message {
        Message::assistant_with_tool_calls(
            None,
            vec![ToolCall {
                id: id.into(),
                function: FunctionCall {
                    name: name.into(),
                    arguments: arguments.into(),
                },
            }],
        )
    }

    /// The text of the last user message: the task of a child, or what the turn was asked.
    fn asked(messages: &[Message]) -> &str {
        messages
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::User)
            .and_then(|m| m.content.as_deref())
            .unwrap_or_default()
    }

    /// How many tool results the history has.
    fn results(messages: &[Message]) -> usize {
        messages
            .iter()
            .filter(|m| m.role == MessageRole::Tool)
            .count()
    }

    const BACKGROUND: &str = r#"{"task":"look","background":true}"#;

    /// The tools of the agent of a chat turn that matter here: `delegate_task` and `subagents`
    /// as the gateway registers them (they fail: the loop answers them from its
    /// orchestrator), and `probe`, a tool that runs until the turn is cancelled.
    fn chat_tools() -> (Arc<AgentToolRegistry>, Arc<Notify>) {
        let started = Arc::new(Notify::new());
        let mut tools = AgentToolRegistry::new();
        for name in ["delegate_task", "subagents"] {
            tools.register(
                name,
                ToolSchema::new(name, "stub", JsonSchema::new("object")),
                Arc::new(|_| {
                    Err(ToolError::ExecutionFailed(
                        "delegate_task needs a sub-agent orchestrator; none is attached, no child was started."
                            .into(),
                    ))
                }),
            );
        }
        let on_start = started.clone();
        tools.register(
            "probe",
            ToolSchema::new("probe", "stub", JsonSchema::new("object")),
            Arc::new(move |_| {
                on_start.notify_one();
                let cancel = hermes_core::tool_cancel::current_tool_cancel();
                // A tool that nobody cancels ends by itself: a red run cannot hang.
                tokio::task::block_in_place(|| {
                    let wait = tokio::time::timeout(Duration::from_secs(10), cancel.cancelled());
                    let _ = tokio::runtime::Handle::current().block_on(wait);
                });
                Ok("probe done".to_string())
            }),
        );
        (Arc::new(tools), started)
    }

    /// The agent of a chat turn over `model`; it keeps no file outside `home`.
    fn agent_over(
        model: &Arc<HistoryModel>,
        tools: Arc<AgentToolRegistry>,
        control: &TurnControl,
        home: &tempfile::TempDir,
        children: Option<TurnChildren>,
    ) -> (AgentLoop, InterruptController) {
        let config = AgentConfig {
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            skip_memory: true,
            quiet_mode: true,
            memory_nudge_interval: 0,
            skill_creation_nudge_interval: 0,
            background_review_enabled: false,
            ..AgentConfig::default()
        };
        turn_agent(config, tools, model.clone(), control, None, false, children)
    }

    /// Fails the test instead of hanging when the turn never ends.
    async fn ends<T>(turn: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(30), turn)
            .await
            .expect("the turn ends")
    }

    /// One turn of `model` over a user message `text`, with the tools of `chat_tools`.
    async fn run_chat_turn(
        model: &Arc<HistoryModel>,
        text: &str,
        children: Option<TurnChildren>,
    ) -> String {
        let home = tempfile::tempdir().unwrap();
        let control = TurnControl::default();
        let (tools, _) = chat_tools();
        let (agent, interrupt) = agent_over(model, tools, &control, &home, children);
        ends(run_agent(
            agent,
            interrupt,
            vec![Message::user(text)],
            Some(Arc::new(|_| {})),
            control,
        ))
        .await
        .expect("the turn ends")
    }

    fn noop_handler() -> FinishedHandler {
        Arc::new(|_| {})
    }

    /// A model for the turns of a chat: `start` runs a background child, `list` lists the
    /// children, a child (`look`) answers `готово`.
    fn chat_model(child_delay: Duration) -> Arc<HistoryModel> {
        HistoryModel::new(child_delay, |messages| {
            let text = asked(messages);
            if text.ends_with("look") {
                return say("готово");
            }
            let (tool, arguments) = if text.ends_with("start") {
                ("delegate_task", BACKGROUND)
            } else {
                ("subagents", r#"{"action":"list"}"#)
            };
            match results(messages) {
                0 => call("c1", tool, arguments),
                _ => say("ok"),
            }
        })
    }

    /// The id that a background call answered with.
    fn started_id(answer: &str) -> String {
        let parsed: serde_json::Value = serde_json::from_str(answer).expect(answer);
        parsed["started"][0].as_str().expect(answer).to_string()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gateway_turn_runs_a_delegated_child_and_returns_its_answer() {
        let model = HistoryModel::new(Duration::ZERO, |messages| {
            if !asked(messages).ends_with("go") {
                return say("готово");
            }
            match results(messages) {
                0 => call("c1", "delegate_task", r#"{"task":"look"}"#),
                _ => say("parent done"),
            }
        });

        let reply = run_chat_turn(&model, "go", None).await;

        assert_eq!(reply, "parent done");
        let answer = model.tool_result("c1").expect("the call has an answer");
        assert!(answer.contains("готово"), "the child answered: {answer}");
        assert!(!answer.contains("pending"), "{answer}");
        assert!(
            !answer.contains("needs a sub-agent orchestrator"),
            "{answer}"
        );
    }

    /// A turn without a session (no chat to answer later) waits for a background child.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_turn_without_a_session_waits_for_a_background_child() {
        let model = chat_model(Duration::ZERO);

        run_chat_turn(&model, "start", None).await;

        let answer = model.tool_result("c1").expect("the call has an answer");
        assert!(answer.contains("готово"), "{answer}");
        assert!(!answer.contains("started"), "{answer}");
    }

    /// The model answers with an error after the stop: the chat still gets the path of the plan
    /// file, and a turn without a stop keeps its error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_turn_still_gives_the_path() {
        let sessions = SessionChildren::default();
        let folder = tempfile::tempdir().unwrap();
        let plan = folder.path().join("plan.md");
        let model = HistoryModel::new(Duration::ZERO, |_| say(FAIL));

        let stopped = sessions.turn("chat-a", noop_handler());
        stopped
            .guard
            .enter(plan.clone(), Utc::now().timestamp() + 3600);
        let reply = run_failed_turn(&model, Some(stopped))
            .await
            .expect("a stopped chat gets the path instead of the error");
        assert!(reply.contains("not reachable"), "{reply}");
        assert_eq!(
            reply.matches(plan.display().to_string().as_str()).count(),
            1,
            "{reply}"
        );

        let plain = sessions.turn("chat-b", noop_handler());
        let error = run_failed_turn(&model, Some(plain))
            .await
            .expect_err("a turn without a stop keeps its error");
        assert!(error.to_string().contains("not reachable"), "{error}");
    }

    /// The raw result of one turn of `model`.
    async fn run_failed_turn(
        model: &Arc<HistoryModel>,
        children: Option<TurnChildren>,
    ) -> Result<String, AgentError> {
        let home = tempfile::tempdir().unwrap();
        let control = TurnControl::default();
        let (tools, _) = chat_tools();
        let (agent, interrupt) = agent_over(model, tools, &control, &home, children);
        ends(run_agent(
            agent,
            interrupt,
            vec![Message::user("hello")],
            Some(Arc::new(|_| {})),
            control,
        ))
        .await
    }

    /// A new conversation of the chat gets a new watch, but a report that the old watch
    /// still held (the turn was cut, then `/new`) is not lost.
    #[test]
    fn a_new_conversation_keeps_the_untold_report() {
        let sessions = SessionChildren::default();
        let first = sessions.turn_in("chat-a", DateTime::default(), noop_handler());
        let plan = std::path::PathBuf::from("/work/plan.md");
        first
            .guard
            .enter(plan.clone(), Utc::now().timestamp() + 3600);
        first.guard.end_turn();

        let second = sessions.turn_in("chat-a", Utc::now(), noop_handler());
        assert!(!Arc::ptr_eq(&first.guard, &second.guard));
        assert_eq!(second.guard.take_report(), Some(Report::Unfinished(plan)));
        assert!(!second.guard.is_stopped());
    }

    /// A chat stops once per window: the watch of the window belongs to the chat, not to the
    /// agent of one turn, and the answer ends with the path of the plan file.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_chat_stops_once_per_window_and_gets_the_path() {
        let sessions = SessionChildren::default();
        let first = sessions.turn("chat-a", noop_handler());
        let second = sessions.turn("chat-a", noop_handler());
        assert!(Arc::ptr_eq(&first.guard, &second.guard));
        let other = sessions.turn("chat-b", noop_handler());
        assert!(!Arc::ptr_eq(&first.guard, &other.guard));
        assert!(!sessions.urgent_stopped("chat-a"));

        let folder = tempfile::tempdir().unwrap();
        let plan = folder.path().join("plan.md");
        first
            .guard
            .enter(plan.clone(), Utc::now().timestamp() + 3600);
        assert!(sessions.urgent_stopped("chat-a"));
        assert!(!sessions.urgent_stopped("chat-b"));

        let model = HistoryModel::new(Duration::ZERO, |_| say("ok"));
        let path = plan.display().to_string();
        let reply = run_chat_turn(&model, "hello", Some(first)).await;
        assert!(reply.starts_with("ok\n\n"), "{reply}");
        assert_eq!(reply.matches(path.as_str()).count(), 1, "{reply}");
        // The report comes once: the next read of the same guard has nothing pending.
        assert!(second.guard.take_report().is_none());

        let reply = run_chat_turn(&model, "hello", Some(other)).await;
        assert_eq!(reply, "ok");
    }

    /// With less than 5 % left the loop stops the chat itself, and two turns of the window
    /// bring one report with the path, not one report per turn.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_chat_with_less_than_five_percent_left_reports_once() {
        let sessions = SessionChildren::default();
        let first = sessions.turn("chat-a", noop_handler());
        let second = sessions.turn("chat-a", noop_handler());
        let now = Utc::now().timestamp();
        first.guard.observe(
            hermes_core::SubscriptionWindow {
                left_percent: 4.0,
                reset_at: now + 3600,
            },
            now,
        );
        let model = HistoryModel::new(Duration::ZERO, |_| say("ok"));
        let one = run_chat_turn(&model, "hello", Some(first)).await;
        let two = run_chat_turn(&model, "hello again", Some(second)).await;
        let marker = ".md";
        let reports = one.matches(marker).count() + two.matches(marker).count();
        assert_eq!(reports, 1, "one report in two turns: {one:?} then {two:?}");
    }

    /// A new conversation of a chat (`/new`, an idle reset) gets a new watch with the same
    /// limits; a watch that holds a recorded write or a stop is not dropped meanwhile.
    #[test]
    fn a_new_conversation_gets_its_own_watch() {
        let sessions = SessionChildren::default();
        let started = Utc::now();
        let old = sessions.turn_in("chat-a", started, noop_handler());
        let same = sessions.turn_in("chat-a", started, noop_handler());
        assert!(Arc::ptr_eq(&old.guard, &same.guard));
        old.guard.enter(
            std::path::PathBuf::from("/work/plan.md"),
            Utc::now().timestamp() + 3600,
        );
        assert!(sessions.urgent_stopped("chat-a"));

        let later = started + chrono::Duration::seconds(5);
        let fresh = sessions.turn_in("chat-a", later, noop_handler());
        assert!(!Arc::ptr_eq(&old.guard, &fresh.guard));
        assert!(
            !fresh.guard.is_stopped(),
            "the new conversation is not stopped"
        );
        assert!(!sessions.urgent_stopped("chat-a"));

        // No turn holds this watch, but it has a recorded write: it stays.
        let writer = sessions.turn_in("chat-b", started, noop_handler());
        writer.guard.note_write_in(
            std::path::PathBuf::from("/work/app/notes.txt"),
            std::path::Path::new("/work/app"),
        );
        let weak = Arc::downgrade(&writer.guard);
        drop(writer);
        drop(sessions.turn_in("chat-c", started, noop_handler()));
        assert!(weak.upgrade().is_some(), "a watch with a write is kept");
    }

    /// An interrupted turn shows only the interrupt notice. The report of the stop stays in
    /// the watch for the next turn, which shows the path once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_interrupted_turn_leaves_the_report_to_the_next_one() {
        let sessions = SessionChildren::default();
        let folder = tempfile::tempdir().unwrap();
        let plan = folder.path().join("plan.md");
        let path = plan.display().to_string();
        let model = HistoryModel::new(Duration::ZERO, |_| say("ok"));
        let first = sessions.turn("chat-a", noop_handler());
        first
            .guard
            .enter(plan.clone(), Utc::now().timestamp() + 3600);
        first.guard.end_turn();

        let home = tempfile::tempdir().unwrap();
        let control = TurnControl::default();
        // The turn is interrupted before its first request.
        control.cancel.cancel();
        let (tools, _) = chat_tools();
        let (agent, interrupt) = agent_over(&model, tools, &control, &home, Some(first));
        let reply = ends(run_agent(
            agent,
            interrupt,
            vec![Message::user("hello")],
            Some(Arc::new(|_| {})),
            control.clone(),
        ))
        .await
        .expect("an interrupted turn is no error");
        assert!(control.was_interrupted(), "the turn was interrupted");
        assert!(
            !reply.contains(&path),
            "no path in the interrupt notice: {reply:?}"
        );

        let next = sessions.turn("chat-a", noop_handler());
        let reply = run_chat_turn(&model, "hello", Some(next)).await;
        assert_eq!(reply.matches(path.as_str()).count(), 1, "{reply:?}");
    }

    /// Turn one starts a background child; turn two of the same chat lists it. Another chat
    /// does not see it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn background_child_of_one_turn_is_listed_in_the_next_turn() {
        let sessions = SessionChildren::default();
        let first = chat_model(Duration::ZERO);
        let children = sessions.turn("chat-a", noop_handler());
        assert_eq!(run_chat_turn(&first, "start", Some(children)).await, "ok");
        let started = first.tool_result("c1").expect("the call has an answer");
        let id = started_id(&started);
        assert!(
            started.contains("arrives as a new message"),
            "the model is told that the result comes by itself: {started}"
        );

        let second = chat_model(Duration::ZERO);
        let children = sessions.turn("chat-a", noop_handler());
        run_chat_turn(&second, "list", Some(children)).await;
        let listed = second.tool_result("c1").expect("the call has an answer");
        assert!(listed.contains(&id), "the next turn lists {id}: {listed}");

        let other = chat_model(Duration::ZERO);
        let children = sessions.turn("chat-b", noop_handler());
        run_chat_turn(&other, "list", Some(children)).await;
        let listed = other.tool_result("c1").expect("the call has an answer");
        assert!(
            !listed.contains(&id),
            "another chat sees no child: {listed}"
        );
    }

    /// The turn is interrupted while its background child still runs: the child ends its
    /// work and hands its result to the handler.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn background_child_survives_an_interrupt_of_its_turn() {
        let sessions = SessionChildren::default();
        let (tx, mut finished) = mpsc::unbounded_channel();
        let handler: FinishedHandler = Arc::new(move |child| {
            let _ = tx.send(child);
        });
        let model = HistoryModel::new(Duration::from_millis(300), |messages| {
            if asked(messages).ends_with("look") {
                return say("готово");
            }
            match results(messages) {
                0 => call("c1", "delegate_task", BACKGROUND),
                1 => call("c2", "probe", "{}"),
                _ => say("parent done"),
            }
        });
        let home = tempfile::tempdir().unwrap();
        let control = TurnControl::default();
        let (tools, probe_started) = chat_tools();
        let (agent, interrupt) = agent_over(
            &model,
            tools,
            &control,
            &home,
            Some(sessions.turn("chat-a", handler)),
        );
        let cancel_when_probing = async {
            probe_started.notified().await;
            control.cancel.cancel();
        };

        let (reply, ()) = ends(async {
            tokio::join!(
                run_agent(
                    agent,
                    interrupt,
                    vec![Message::user("start")],
                    Some(Arc::new(|_| {})),
                    control.clone(),
                ),
                cancel_when_probing
            )
        })
        .await;

        assert_eq!(reply.unwrap(), "");
        assert!(control.was_interrupted(), "the turn was interrupted");
        let child = ends(finished.recv()).await.expect("the child ended");
        let parsed: serde_json::Value = serde_json::from_str(&child.result).unwrap();
        assert_eq!(parsed["status"], "completed", "{parsed}");
        assert_eq!(parsed["result"], "готово", "{parsed}");
    }

    /// Each chat topic is a session of its own: one without a child keeps no record. A turn
    /// that still runs keeps its registry, so `/stop` reaches a child that it starts later.
    #[test]
    fn a_chat_without_a_child_keeps_no_record_of_it() {
        let sessions = SessionChildren::default();
        let records = |sessions: &SessionChildren| sessions.registries.lock().unwrap().len();

        drop(sessions.turn("chat-a", noop_handler()));
        let running = sessions.turn("chat-b", noop_handler());
        assert_eq!(
            records(&sessions),
            1,
            "the ended turn of chat-a left nothing"
        );
        drop(sessions.turn("chat-c", noop_handler()));
        assert_eq!(records(&sessions), 2, "chat-b has a turn");
        drop(running);
    }

    /// `/stop` of a chat stops the children of its session and of no other. The child is
    /// known from the call that started it: the stop needs no wait for its task.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_of_a_chat_stops_the_children_of_its_session_only() {
        let sessions = SessionChildren::default();
        // The child waits long for its model: only the stop can end it in time.
        let model = chat_model(Duration::from_secs(30));
        run_chat_turn(
            &model,
            "start",
            Some(sessions.turn("chat-a", noop_handler())),
        )
        .await;

        assert_eq!(sessions.stop("chat-b"), 0, "another chat has no child");
        assert_eq!(sessions.stop("chat-a"), 1);

        // The stopped child ends in a moment: the session has no child then.
        ends(async {
            while sessions.stop("chat-a") > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }

    /// After `/stop` the chat has no child and no new turn: the end of a child that `/stop`
    /// stopped is no news that the model should answer (in the TUI `/stop` starts nothing).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_of_a_chat_ends_its_children_and_starts_no_new_turn() {
        let mut config = GatewayConfig::default();
        config.platforms.insert(
            "telegram".to_string(),
            hermes_config::PlatformConfig {
                enabled: true,
                allowed_users: vec!["5".to_string()],
                ..Default::default()
            },
        );
        let config = Arc::new(config);
        let gateway = build_gateway(&config);
        gateway.register_adapter("telegram", Arc::new(Silent)).await;
        let sessions = wire_chat_commands(&gateway, &config);
        // Every run of the agent of the gateway: the last text and the session key.
        let (tx, mut turns) = mpsc::unbounded_channel();
        let handler: StreamingMessageHandlerWithContext = Arc::new(move |messages, ctx, _| {
            let last = messages.last().and_then(|m| m.content.clone());
            let _ = tx.send((last.unwrap_or_default(), ctx.session_key));
            Box::pin(async { Ok("noted".to_string()) })
        });
        gateway.set_streaming_handler_with_context(handler).await;
        let chat = |text: &str| IncomingMessage {
            platform: "telegram".into(),
            chat_id: "42".into(),
            user_id: "5".into(),
            text: text.into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        };

        // The first message gives the key of the session of the chat.
        gateway.route_message(&chat("hi")).await.unwrap();
        let (_, key) = ends(turns.recv()).await.expect("the first turn ran");
        // A turn of this chat starts a background child that waits long for its model.
        let model = chat_model(Duration::from_secs(30));
        let children = sessions.turn(
            &key,
            finished_handler(&gateway, "telegram".into(), "42".into(), "5".into()),
        );
        run_chat_turn(&model, "start", Some(children)).await;

        gateway.route_message(&chat("/stop")).await.unwrap();

        // The child ends: the registry of the session has no child any more.
        ends(async {
            while sessions.stop(&key) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        // A message of the child would start its turn at once: give it time to come.
        tokio::time::sleep(Duration::from_millis(500)).await;
        if let Ok((text, _)) = turns.try_recv() {
            panic!("/stop started a new turn: {text}");
        }
    }

    /// The task line holds the first 200 characters of the task: no fewer, no marker.
    #[test]
    fn finished_message_takes_the_first_200_characters_of_the_task() {
        let task: String = ('a'..='z').cycle().take(250).collect();

        let text = finished_message(&FinishedChild {
            id: "subagent-1".into(),
            task: task.clone(),
            result: "r".into(),
        });

        let line = text.lines().nth(2).expect("a task line");
        assert_eq!(line, format!("task: {}", &task[..200]));
    }

    #[test]
    fn finished_tasks_reads_the_tasks_back_from_joined_messages() {
        let message = |task: &str, result: &str| {
            finished_message(&FinishedChild {
                id: "subagent-1".into(),
                task: task.into(),
                result: result.into(),
            })
        };
        let text = [
            message("fix\nthe types", "a\ntask: b"),
            message("review", ""),
        ]
        .join("\n\n");
        assert_eq!(finished_tasks(&text), ["fix the types", "review"]);
        assert!(finished_tasks("task: a message of the user").is_empty());
    }

    #[test]
    fn finished_message_names_the_id_the_task_and_the_whole_result() {
        let long_task = format!("first line\n{}", "x".repeat(300));
        let text = finished_message(&FinishedChild {
            id: "subagent-1".into(),
            task: long_task,
            result: "{\"status\":\"completed\",\n\"result\":\"готово\"}".into(),
        });

        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("[Background sub-agent finished]"));
        assert_eq!(lines.next(), Some("id: subagent-1"));
        let task = lines.next().expect("a task line");
        assert!(task.starts_with("task: first line x"), "{task}");
        assert_eq!(task.chars().count(), "task: ".len() + FINISHED_TASK_CHARS);
        assert!(
            !task.ends_with('…'),
            "the first 200 characters, no marker: {task}"
        );
        assert_eq!(lines.next(), Some("result:"));
        assert_eq!(
            lines.collect::<Vec<_>>().join("\n"),
            "{\"status\":\"completed\",\n\"result\":\"готово\"}"
        );
    }

    /// A platform that takes every message and shows nothing.
    struct Silent;

    #[async_trait::async_trait]
    impl PlatformAdapter for Silent {
        async fn start(&self) -> Result<(), GatewayError> {
            Ok(())
        }

        async fn stop(&self) -> Result<(), GatewayError> {
            Ok(())
        }

        async fn send_message(
            &self,
            _chat_id: &str,
            _text: &str,
            _parse_mode: Option<ParseMode>,
        ) -> Result<(), GatewayError> {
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
            "telegram"
        }
    }

    /// The result of a background child enters the chat that started it as a new turn: the
    /// handler of the gateway gets the history of the chat with the message of the child.
    #[tokio::test]
    async fn finished_child_reaches_the_chat_of_its_session_as_a_turn() {
        let mut config = GatewayConfig::default();
        config.platforms.insert(
            "telegram".to_string(),
            hermes_config::PlatformConfig {
                enabled: true,
                allowed_users: vec!["5".to_string()],
                ..Default::default()
            },
        );
        let gateway = build_gateway(&config);
        gateway.register_adapter("telegram", Arc::new(Silent)).await;
        let (tx, mut turns) = mpsc::unbounded_channel();
        let handler: StreamingMessageHandlerWithContext = Arc::new(move |messages, ctx, _| {
            let _ = tx.send((messages, ctx.chat_id, ctx.user_id));
            Box::pin(async { Ok("noted".to_string()) })
        });
        gateway.set_streaming_handler_with_context(handler).await;

        let on_finished = finished_handler(&gateway, "telegram".into(), "42".into(), "5".into());
        on_finished(FinishedChild {
            id: "subagent-7".into(),
            task: "look".into(),
            result: "{\"status\":\"completed\",\"result\":\"готово\"}".into(),
        });

        let (messages, chat_id, user_id) = ends(turns.recv()).await.expect("a turn ran");
        assert_eq!((chat_id.as_str(), user_id.as_str()), ("42", "5"));
        let last = messages.last().expect("the history is not empty");
        assert_eq!(last.role, MessageRole::User);
        let text = last.content.as_deref().unwrap_or_default();
        assert!(
            text.starts_with("[Background sub-agent finished]"),
            "{text}"
        );
        assert!(text.contains("id: subagent-7"), "{text}");
        assert!(text.contains("готово"), "{text}");
    }
}

/// Timings of the work of one chat turn and of saving a long history:
/// `HERMES_HOME=$(mktemp -d) cargo test -p hermes-cli --lib speed -- --ignored --nocapture`
#[cfg(test)]
mod speed {
    use super::*;
    use hermes_agent::session_persistence::SessionPersistence;
    use std::time::Instant;

    fn ms(since: Instant, runs: u32) -> f64 {
        since.elapsed().as_secs_f64() * 1000.0 / f64::from(runs)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "prints timings"]
    async fn print_the_costs_of_a_chat_turn() {
        let home = tempfile::tempdir().unwrap();
        let model = "openai:gpt-4o";
        let config = GatewayConfig {
            home_dir: Some(home.path().display().to_string()),
            model: Some(model.into()),
            ..Default::default()
        };

        let start = Instant::now();
        let mut registry = turn_registry(&config).await;
        println!("turn_registry, first: {:.3} ms", ms(start, 1));
        let start = Instant::now();
        for _ in 0..50 {
            registry = turn_registry(&config).await;
        }
        println!("turn_registry: {:.3} ms", ms(start, 50));
        let start = Instant::now();
        for _ in 0..50 {
            let tools = Arc::new(bridge_session_tools(&registry, &config, model, "s"));
            let provider = build_session_provider(&config, model, "s");
            let _agent = turn_agent(
                chat_agent_config(&config, model),
                tools,
                provider,
                &TurnControl::default(),
                None,
                false,
                None,
            );
        }
        println!("tools + provider + agent: {:.3} ms", ms(start, 50));

        let store = SessionPersistence::new(home.path());
        for count in [200, 1000] {
            let history: Vec<Message> = (0..count)
                .map(|i| Message::user(format!("{i} {}", "слово ".repeat(330))))
                .collect();
            let id = format!("s{count}");
            let save = |messages: &[Message]| {
                store
                    .persist_session(&id, messages, None, None, None, None)
                    .unwrap()
            };
            save(&history);
            let start = Instant::now();
            for _ in 0..10 {
                save(&history);
            }
            println!("save {count} messages again: {:.3} ms", ms(start, 10));
            let start = Instant::now();
            for _ in 0..10 {
                store.load_session(&id).unwrap();
            }
            println!("load {count} messages: {:.3} ms", ms(start, 10));
            let start = Instant::now();
            for _ in 0..100 {
                std::hint::black_box(history.to_vec());
            }
            println!("copy {count} messages: {:.3} ms", ms(start, 100));
        }
        let start = Instant::now();
        for _ in 0..50 {
            store.ensure_db().unwrap();
        }
        println!("ensure_db: {:.3} ms", ms(start, 50));
    }
}
