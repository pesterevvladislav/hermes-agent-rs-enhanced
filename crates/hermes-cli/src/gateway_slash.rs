//! The slash commands of the CLI as a chat runs them in the gateway.
//!
//! The gateway keeps no state that these commands need (the goal, the plan, the saved
//! sessions of the host). This module holds it and answers for the chat: it implements
//! `ChatCommands` of the gateway. The logic of a command is the one of the CLI (`goal.rs`);
//! only the place of the state and the way of the answer differ.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use hermes_agent::agent_builder::build_session_provider;
use hermes_agent::steer::SteerChannel;
use hermes_config::GatewayConfig;
use hermes_core::LlmProvider;
use hermes_gateway::gateway::{GatewayRuntimeContext, SessionStopHook};
use hermes_gateway::{
    ChatCall, ChatCommands, ChatFile, ChatReply, ExtensionCommandInfo, Gateway, TurnEnd,
};
use uuid::Uuid;

use crate::app::App;
use crate::commands::{self, FileStamp, LoadedSession, SessionParts, SessionRead, SLASH_COMMANDS};
use crate::goal::{self, Goal, Judged};
use crate::plan::ActivePlan;

/// The model that judges a standing goal of a chat.
pub(crate) type JudgeProvider =
    Arc<dyn Fn(&GatewayConfig, &GatewayRuntimeContext) -> Arc<dyn LlmProvider> + Send + Sync>;

/// The commands of the CLI that this module runs for a chat, with their usage lines. A command
/// that is not in this list is still unknown to the gateway.
const RUNS: &[(&str, &str)] = &[
    (
        "/goal",
        "/goal [<objective>|show|pause|resume|clear|add|remove|subgoals]",
    ),
    ("/title", "/title [name]"),
    ("/restart", "/restart"),
    ("/history", "/history"),
    ("/save", "/save [name]"),
    ("/load", "/load [name]"),
    ("/resume", "/resume [id|latest]"),
    ("/export", "/export [name]"),
    ("/rewind", "/rewind [number]"),
    ("/queue", "/queue <prompt>"),
    ("/init", "/init [notes]"),
    ("/copy", "/copy [number]"),
    ("/paste", "/paste"),
    ("/image", "/image <path>"),
    ("/agents", "/agents"),
    ("/context", "/context"),
    ("/memory", "/memory"),
    ("/skills", "/skills [name]"),
    ("/plugins", "/plugins [name]"),
    ("/mcp", "/mcp"),
    ("/config", "/config [get <key>]"),
    ("/plan", "/plan <task>|use <path>|show"),
    ("/sync", "/sync"),
    ("/review", "/review [scope]"),
    ("/progress", "/progress"),
    ("/policy", "/policy"),
    ("/diff", "/diff [path]"),
    ("/cd", "/cd [path]"),
    ("/honor", "/honor [on|off|+N|-N]"),
    ("/score", "/score [on|off|+N|-N]"),
    ("/study", "/study [quiz]"),
];

/// The chat commands that call the model inside the handler: `/stop` ends them.
const RUNS_AGENT: &[&str] = &["/plan", "/sync", "/review", "/compress"];

/// The chat commands that change the history or the folder of the session: they wait for a
/// running turn.
const WAITS_FOR_TURN: &[&str] = &[
    "/resume",
    "/load",
    "/rewind",
    "/plan",
    "/sync",
    "/review",
    "/cd",
    "/compress",
];

/// The length of one Telegram message (Bot API `sendMessage`). A longer output of `/diff` or
/// `/config` goes as a file.
const MESSAGE_LIMIT: usize = 4096;

/// Said when a goal needs a plan review, which a chat cannot start yet.
const NO_PLAN_REVIEW: &str = "A plan review is not available in this chat";

/// The goal of one session of a chat.
struct ChatGoal {
    goal: Goal,
    /// The session that the goal belongs to (`ChatCall::session_started`): `/new` and an idle
    /// reset start another session, and the goal of the old one is gone.
    session: DateTime<Utc>,
    /// When the goal was set or woken. A turn that began before is no turn of the goal: its
    /// answer is not judged.
    armed: Instant,
    /// Counts every `/goal` command. A verdict of the judge is dropped when the number changed
    /// while the judge worked: the user acted meanwhile, and his command wins.
    rev: u64,
}

/// What the session commands keep of one session of a chat: what the app of the CLI keeps in
/// its fields (`session_id`, `session_stamp`, `title`, `active_plan`).
struct ChatSession {
    /// The session of the gateway that this belongs to (`ChatCall::session_started`).
    session: DateTime<Utc>,
    id: String,
    stamp: Option<FileStamp>,
    title: Option<String>,
    active_plan: Option<ActivePlan>,
}

/// The state that the CLI commands keep for the chats of a gateway, and their logic.
struct ChatSlash {
    config: Arc<GatewayConfig>,
    judge: JudgeProvider,
    goals: Mutex<HashMap<String, ChatGoal>>,
    sessions: Mutex<HashMap<String, ChatSession>>,
    /// The "Right:" line of a `/study quiz` question, kept until the agent answered it.
    quiz_right: Mutex<HashMap<String, String>>,
    /// Weak: the gateway holds the commands.
    gateway: Weak<Gateway>,
    /// Whether the window of the subscription stopped the chat with this session key.
    urgent_stopped: UrgentStoppedHook,
}

/// Tells whether the window of the subscription stopped the chat with a session key.
pub(crate) type UrgentStoppedHook = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The goal judge as the chat configured it: its model, provider and personality.
fn chat_judge(config: &GatewayConfig, chat: &GatewayRuntimeContext) -> Arc<dyn LlmProvider> {
    let config = crate::gateway_runtime::session_config(config, chat);
    let model = config.model.clone().unwrap_or_else(|| "gpt-4o".to_string());
    build_session_provider(&config, &model, &Uuid::new_v4().to_string())
}

/// Let the gateway run the commands of the CLI that need the state of a chat. `on_stop` is what
/// `/stop` of a chat stops besides the goal: the goal stops too, as `Ctrl+C` stops it in the CLI.
pub(crate) fn install(
    gateway: &Arc<Gateway>,
    config: &Arc<GatewayConfig>,
    on_stop: SessionStopHook,
    urgent_stopped: UrgentStoppedHook,
) {
    install_with(
        gateway,
        config,
        on_stop,
        Arc::new(chat_judge),
        urgent_stopped,
    );
}

pub(crate) fn install_with(
    gateway: &Arc<Gateway>,
    config: &Arc<GatewayConfig>,
    on_stop: SessionStopHook,
    judge: JudgeProvider,
    urgent_stopped: UrgentStoppedHook,
) {
    let slash = Arc::new(ChatSlash {
        config: config.clone(),
        judge,
        goals: Mutex::default(),
        sessions: Mutex::default(),
        quiz_right: Mutex::default(),
        gateway: Arc::downgrade(gateway),
        urgent_stopped,
    });
    let stopping = slash.clone();
    gateway.set_session_stop_hook(Arc::new(move |key| on_stop(key) + stopping.stop(key)));
    gateway.set_chat_commands(slash);
}

/// The line that tells the chat how a goal stands after a turn.
fn status_line(goal: &Goal) -> String {
    let glyph = if goal.is_active() {
        "↻"
    } else if goal.is_open() {
        "⏸"
    } else {
        "✓"
    };
    format!("{glyph} {}", goal.summary().trim_end())
}

impl ChatSlash {
    fn goals(&self) -> MutexGuard<'_, HashMap<String, ChatGoal>> {
        self.goals.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `/stop` of the chat `key` pauses its active goal. Returns 1 when it did.
    fn stop(&self, key: &str) -> usize {
        let mut goals = self.goals();
        match goals.get_mut(key).filter(|entry| entry.goal.is_active()) {
            Some(entry) => {
                entry.goal.pause("Interrupted");
                entry.rev += 1;
                1
            }
            None => 0,
        }
    }

    /// `/goal`: the command of the CLI on the goal of this session. A new objective or a resume
    /// also queues the first prompt of the goal.
    fn goal_command(&self, call: &ChatCall, args: &str) -> ChatReply {
        let key = &call.context.session_key;
        let mut goals = self.goals();
        let entry = goals
            .remove(key)
            .filter(|entry| entry.session == call.session_started);
        let (armed, rev) = entry
            .as_ref()
            .map_or((Instant::now(), 0), |entry| (entry.armed, entry.rev));
        let mut goal = entry.map(|entry| entry.goal);
        let (mut text, starts) =
            goal::command_starting(&mut goal, args, goal::limit_of(&self.config));
        // While the window holds the chat, a new goal or a resume pauses at once: no turn starts.
        let held = starts && (self.urgent_stopped)(key);
        if held {
            let reason = crate::i18n::active_text("urgent.goalPaused", &[]);
            if let Some(goal) = goal.as_mut() {
                goal.pause(&reason);
                // The summary of the paused goal holds the reason.
                text = goal.summary().trim_end().to_owned();
            }
        }
        let next_turn = goal
            .as_ref()
            .filter(|goal| starts && !held && goal.is_active())
            .map(Goal::next_prompt);
        if let Some(goal) = goal {
            goals.insert(
                key.clone(),
                ChatGoal {
                    goal,
                    session: call.session_started,
                    armed: if starts { Instant::now() } else { armed },
                    rev: rev + 1,
                },
            );
        }
        ChatReply {
            text: text.trim_end().to_owned(),
            next_turn,
            ..ChatReply::default()
        }
    }

    /// A copy of the goal that the turn of `call` has to judge, and its revision; None when the
    /// session has no active goal, or the goal was set after the turn began.
    fn goal_to_judge(&self, call: &ChatCall) -> Option<(Goal, u64)> {
        let goals = self.goals();
        let entry = goals.get(&call.context.session_key)?;
        (entry.session == call.session_started
            && entry.goal.is_active()
            && call.turn_started >= entry.armed)
            .then(|| (entry.goal.clone(), entry.rev))
    }

    /// Keep the judged `goal`, unless a `/goal` command or the end of the session came meanwhile.
    fn keep_judged(&self, call: &ChatCall, goal: Goal, rev: u64) -> bool {
        let mut goals = self.goals();
        match goals.get_mut(&call.context.session_key) {
            Some(entry) if entry.session == call.session_started && entry.rev == rev => {
                entry.goal = goal;
                true
            }
            _ => false,
        }
    }

    /// The folder of the saved sessions: the one that the CLI reads.
    fn sessions_dir(&self) -> PathBuf {
        crate::app::config_home(&self.config).join("sessions")
    }

    /// Run `f` on what the session commands keep of the session of `call`. A session of the
    /// gateway that began later (`/new`, an idle reset) starts it again, with a new id.
    fn with_session<R>(&self, call: &ChatCall, f: impl FnOnce(&mut ChatSession) -> R) -> R {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let entry = sessions
            .entry(call.context.session_key.clone())
            .or_insert_with(|| ChatSession::new(call.session_started));
        if entry.session != call.session_started {
            *entry = ChatSession::new(call.session_started);
        }
        f(entry)
    }

    /// The goal of the session of `call`, as a saved session file holds it.
    fn goal_of(&self, call: &ChatCall) -> Option<Goal> {
        self.goals()
            .get(&call.context.session_key)
            .filter(|entry| entry.session == call.session_started)
            .map(|entry| entry.goal.clone())
    }

    /// `/save [name]`: the session of the chat into the sessions folder.
    fn save_command(&self, call: &ChatCall, words: &[&str]) -> ChatReply {
        let config = crate::gateway_runtime::session_config(&self.config, &call.context);
        let model = config.model.clone().unwrap_or_else(|| "gpt-4o".to_string());
        let goal = self.goal_of(call);
        let dir = self.sessions_dir();
        let language = config.display.language.clone().unwrap_or_default();
        // A name that another chat or the CLI already holds is not overwritten.
        if let Some(name) = words.first() {
            if !call.admin
                && dir.join(format!("{name}.json")).exists()
                && !self.own_sessions(call).iter().any(|own| own == name)
            {
                return text_reply(format!("Session '{name}' exists. Use another name."));
            }
        }
        let mut said = Vec::new();
        let result = self.with_session(call, |session| {
            commands::save_session(
                &mut session.id,
                &mut session.stamp,
                words,
                &dir,
                &language,
                &SessionParts {
                    model: &model,
                    personality: config.personality.as_deref(),
                    title: session.title.as_deref(),
                    goal: goal.as_ref(),
                    active_plan: session.active_plan.as_ref(),
                    messages: &call.messages,
                    owner: Some(&call.context.session_key),
                },
                &mut said,
            )
        });
        if let Err(error) = result {
            said.push(error.to_string());
        }
        text_reply(said.join("\n"))
    }

    /// `/load name` and `/resume spec`: take over the saved session `name`; its messages
    /// replace the history of the chat.
    fn load_command(&self, call: &ChatCall, name: &str) -> ChatReply {
        if !call.admin && !self.own_sessions(call).iter().any(|own| own == name) {
            return text_reply(format!("Session '{name}' not found."));
        }
        match commands::read_session_file(&self.sessions_dir(), name) {
            Err(error) => text_reply(error.to_string()),
            Ok(SessionRead::Refused(said)) => text_reply(said),
            Ok(SessionRead::Loaded(loaded)) => self.take_over(call, *loaded),
        }
    }

    fn take_over(&self, call: &ChatCall, loaded: LoadedSession) -> ChatReply {
        let said = loaded.report();
        let key = &call.context.session_key;
        {
            let mut goals = self.goals();
            let rev = goals.remove(key).map_or(0, |entry| entry.rev) + 1;
            if let Some(goal) = loaded.goal {
                goals.insert(
                    key.clone(),
                    ChatGoal {
                        goal,
                        session: call.session_started,
                        armed: Instant::now(),
                        rev,
                    },
                );
            }
        }
        self.with_session(call, |session| {
            session.id = loaded.id;
            session.stamp = loaded.stamp;
            session.title = loaded.title;
            session.active_plan = loaded.active_plan;
        });
        ChatReply {
            text: said,
            messages: Some(loaded.messages),
            ..ChatReply::default()
        }
    }

    /// `/resume [id|latest]`: without an argument the list of the saved sessions, as the
    /// CLI says it where it has no window to pick from.
    fn resume_command(&self, call: &ChatCall, words: &[&str]) -> ChatReply {
        let dir = self.sessions_dir();
        let Some(spec) = words.first().copied() else {
            return self.listing(call);
        };
        let current = self.with_session(call, |session| session.id.clone());
        if call.admin {
            return match commands::resume_target(&dir, spec, &current) {
                Ok(id) => self.load_command(call, &id),
                Err(said) => text_reply(said),
            };
        }
        // Only the sessions of this chat are looked at, so no other id is ever named.
        let mut own = self.own_sessions(call);
        own.retain(|name| match spec {
            "latest" => *name != current,
            _ => name.starts_with(spec),
        });
        let found = own
            .iter()
            .find(|name| *name == spec)
            .or_else(|| own.first().filter(|_| spec == "latest" || own.len() == 1));
        match found {
            Some(name) => self.load_command(call, name),
            None => text_reply(format!("Session '{spec}' not found.")),
        }
    }

    /// The saved sessions that this chat wrote, the newest first.
    fn own_sessions(&self, call: &ChatCall) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.sessions_dir()) else {
            return Vec::new();
        };
        let mut own: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let name = path
                    .file_name()?
                    .to_str()?
                    .strip_suffix(".json")?
                    .to_owned();
                let text = std::fs::read_to_string(&path).ok()?;
                let data: serde_json::Value = serde_json::from_str(&text).ok()?;
                (data["owner"] == call.context.session_key.as_str())
                    .then(|| (entry.metadata().and_then(|m| m.modified()).ok(), name))
            })
            .collect();
        own.sort_by(|a, b| b.cmp(a));
        own.into_iter().map(|(_, name)| name).collect()
    }

    /// `/load` and `/resume` without an argument: all sessions for an admin, else the own ones.
    fn listing(&self, call: &ChatCall) -> ChatReply {
        if call.admin {
            return text_reply(commands::load_listing(&self.sessions_dir()).join("\n"));
        }
        let own = self.own_sessions(call);
        if own.is_empty() {
            return text_reply("No saved sessions found.".to_owned());
        }
        let rows: Vec<String> = own.iter().map(|name| format!("  • {name}")).collect();
        text_reply(format!(
            "Saved sessions:\n{}\n\nUsage: /load <session-name>",
            rows.join("\n")
        ))
    }

    /// `/rewind [number]`: without a number the prompts of the user to pick from; with the
    /// number the chat goes back to before that message.
    fn rewind_command(&self, call: &ChatCall, words: &[&str]) -> ChatReply {
        let prompts = commands::rewind_prompts(&call.messages);
        if prompts.is_empty() {
            return text_reply("Nothing to rewind. Use /undo.".to_owned());
        }
        let Some(word) = words.first() else {
            let rows: Vec<String> = prompts
                .iter()
                .enumerate()
                .map(|(i, prompt)| format!("{}. {prompt}", i + 1))
                .collect();
            return text_reply(format!(
                "Rewind to before message:\n{}\nUse /rewind <number>",
                rows.join("\n")
            ));
        };
        let Some(idx) = word
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| commands::nth_prompt(&call.messages, n))
        else {
            return text_reply(format!(
                "Use /rewind <number>, from 1 to {}.",
                prompts.len()
            ));
        };
        let mut messages = call.messages.clone();
        let home = crate::app::config_home(&self.config);
        let report = commands::cut_history(&home, &call.context.session_key, &mut messages, idx);
        let number = word.parse::<usize>().unwrap_or_default();
        let mut text = report.map(|report| report + "\n").unwrap_or_default();
        text.push_str(&format!("[Rewound to before message {number}]"));
        ChatReply {
            text,
            messages: Some(messages),
            ..ChatReply::default()
        }
    }

    /// `/export [name]`: the chat as a Markdown file under `<home>/exports`, sent to the chat. A
    /// chat names no path: it would write any file of this computer.
    fn export_command(&self, call: &ChatCall, words: &[&str]) -> ChatReply {
        let config = crate::gateway_runtime::session_config(&self.config, &call.context);
        let translator =
            crate::i18n::Translator::new(config.display.language.as_deref().unwrap_or_default());
        let id = self.with_session(call, |session| session.id.clone());
        let home = crate::app::config_home(&self.config);
        // A person in a chat names the file. The folder is always `<home>/exports`.
        let name = words.join(" ");
        let named = home.join("exports").join(&name).display().to_string();
        let mut target = Vec::new();
        if !words.is_empty() {
            let plain = std::path::Path::new(&name).file_name() == Some(name.as_ref());
            if !plain || std::fs::create_dir_all(home.join("exports")).is_err() {
                return text_reply(translator.text("export.nameOnly", &[]));
            }
            target.push(named.as_str());
        }
        match commands::export_session(&id, &target, &home, &call.messages, &translator) {
            Ok((path, said)) => ChatReply {
                text: said,
                file: Some(ChatFile {
                    path,
                    caption: None,
                }),
                ..ChatReply::default()
            },
            Err(error) => text_reply(error.to_string()),
        }
    }
}

impl ChatSession {
    fn new(session: DateTime<Utc>) -> Self {
        Self {
            session,
            id: Uuid::new_v4().to_string(),
            stamp: None,
            title: None,
            active_plan: None,
        }
    }
}

impl ChatSlash {
    /// Run `command` with the handler of the CLI on an [`App`] that holds the state of the
    /// chat. The chat gets what the handler said, and keeps what it changed.
    async fn app_command(&self, call: &ChatCall, command: &str, words: &[&str]) -> ChatReply {
        let config = crate::gateway_runtime::session_config(&self.config, &call.context);
        let registry = crate::gateway_runtime::chat_registry(&config, self.gateway.upgrade()).await;
        let control = call.context.control.clone();
        let (id, active_plan, stamp) = self.with_session(call, |session| {
            (
                session.id.clone(),
                session.active_plan.clone(),
                session.stamp,
            )
        });
        let mut app = App::for_chat(
            config,
            registry,
            (self.judge)(&self.config, &call.context),
            id,
            SteerChannel::from_arc(control.steer_buffer()),
        );
        app.messages = call.messages.clone();
        app.active_plan = active_plan;
        app.session_stamp = stamp;
        let goal = self
            .goals()
            .get(&call.context.session_key)
            .filter(|entry| entry.session == call.session_started)
            .map(|entry| (entry.goal.clone(), entry.rev));
        app.goal = goal.as_ref().map(|(goal, _)| goal.clone());
        // The owner proof of a chat rests on the admin check of the sender, made by the gateway.
        app.honor_ui.chat = true;
        app.honor_ui.owner_input = call.sender_is_admin;

        let interrupt = app.interrupt_controller.clone();
        let done = {
            let run = commands::handle_slash_command(&mut app, command, words);
            tokio::pin!(run);
            tokio::select! {
                done = &mut run => done,
                () = control.cancel.cancelled() => {
                    interrupt.interrupt(None);
                    run.await
                }
            }
        };

        self.with_session(call, |session| {
            session.id.clone_from(&app.session_id);
            session.active_plan.clone_from(&app.active_plan);
            session.stamp = app.session_stamp;
        });
        // A `/goal` that ran meanwhile wins.
        if let (Some(changed), Some((_, rev))) = (app.goal.take(), goal) {
            if let Some(entry) = self.goals().get_mut(&call.context.session_key) {
                if entry.rev == rev {
                    entry.goal = changed;
                }
            }
        }

        let mut said = app
            .said
            .as_ref()
            .map(|said| said.lock().unwrap_or_else(|e| e.into_inner()).join("\n"))
            .unwrap_or_default();
        if let Err(error) = done {
            said = format!("{said}\n{error}").trim().to_owned();
        }
        if said.is_empty() {
            said = "Done.".to_owned();
        }
        // The bot has one process folder; a folder per chat needs one in each tool.
        if command == "/cd" && !words.is_empty() {
            said = format!("{said}\nEvery chat of this bot now works in this folder.");
        }
        let quiz = app.honor_ui.quiz.take();
        let messages = (app.messages != call.messages).then_some(app.messages);
        let reply = match command {
            "/diff" | "/config" => {
                long_output(&crate::app::config_home(&self.config), &command[1..], said)
            }
            "/study" if quiz.is_some() => {
                // The question runs as a normal turn; the lesson's "Right:" line follows the
                // answer of the agent (see `after_turn`).
                let (question, right) = quiz.unwrap_or_default();
                if let Ok(mut map) = self.quiz_right.lock() {
                    map.insert(
                        call.context.session_key.clone(),
                        crate::i18n::active_text("study.right", &[&right]),
                    );
                }
                ChatReply {
                    next_turn: Some(question),
                    ..ChatReply::default()
                }
            }
            _ => text_reply(said),
        };
        ChatReply { messages, ..reply }
    }
}

/// A reply that only says `text`.
fn text_reply(text: String) -> ChatReply {
    ChatReply {
        text,
        ..ChatReply::default()
    }
}

/// The turn that shows the model an image of this computer.
fn attached(call: &ChatCall, path: &Path) -> ChatReply {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // The turn runtime attaches only a picture that was registered here, for this chat.
    hermes_gateway::media::register_photo(&call.context.platform, &call.context.chat_id, path);
    ChatReply {
        text: format!("Attached image: {name}"),
        next_turn: Some(crate::tui::images::image_note(path)),
        ..ChatReply::default()
    }
}

/// `text` as a file under `<home>/outputs`, when it is too long for one message.
fn long_output(home: &Path, name: &str, text: String) -> ChatReply {
    if text.chars().count() <= MESSAGE_LIMIT {
        return text_reply(text);
    }
    let path = home
        .join("outputs")
        .join(format!("{name}-{}.txt", Uuid::new_v4()));
    match hermes_gateway::session::write_private(&path, text.as_bytes()) {
        Ok(()) => ChatReply {
            text: "The output is in the file.".to_owned(),
            file: Some(ChatFile {
                path,
                caption: None,
            }),
            ..ChatReply::default()
        },
        Err(e) => {
            tracing::warn!("no file for a long output: {e}");
            text_reply(text)
        }
    }
}

#[async_trait]
impl ChatCommands for ChatSlash {
    fn commands(&self) -> Vec<ExtensionCommandInfo> {
        SLASH_COMMANDS
            .iter()
            .filter_map(|(name, description)| {
                let (_, usage) = RUNS.iter().find(|(run, _)| run == name)?;
                Some(ExtensionCommandInfo {
                    usage: (*usage).to_string(),
                    description: (*description).to_string(),
                })
            })
            .collect()
    }

    async fn run(&self, call: &ChatCall, command: &str, args: &str) -> ChatReply {
        let words: Vec<&str> = args.split_whitespace().collect();
        match command {
            "/goal" => self.goal_command(call, args),
            "/restart" => text_reply(
                "Restart the gateway from a shell: hermes-rs gateway restart --detach".to_string(),
            ),
            "/title" => {
                let name = words.join(" ");
                text_reply(self.with_session(call, |session| {
                    commands::title_command(&mut session.title, &name, &call.messages)
                }))
            }
            "/history" => text_reply(crate::extra_commands::history(&call.messages)),
            "/save" => self.save_command(call, &words),
            "/load" => match words.first() {
                None => self.listing(call),
                Some(name) => self.load_command(call, name),
            },
            "/resume" => self.resume_command(call, &words),
            "/export" => self.export_command(call, &words),
            "/rewind" => self.rewind_command(call, &words),
            "/queue" if words.is_empty() => text_reply("Usage: /queue <prompt>".to_owned()),
            "/queue" => ChatReply {
                text: "Queued for the next turn.".to_owned(),
                next_turn: Some(args.trim().to_owned()),
                ..ChatReply::default()
            },
            "/init" => {
                let prompt = std::env::current_dir()
                    .map_err(|e| e.to_string())
                    .and_then(|cwd| {
                        crate::extra_commands::init_prompt(&cwd, args.trim())
                            .map_err(|e| e.to_string())
                    });
                match prompt {
                    Ok(prompt) => ChatReply {
                        text: "Reading the project to write AGENTS.md.".to_owned(),
                        next_turn: Some(prompt),
                        ..ChatReply::default()
                    },
                    Err(error) => text_reply(error),
                }
            }
            "/copy" => match crate::extra_commands::nth_answer(&call.messages, &words) {
                Ok((_, answer)) => {
                    // A longer fence holds an answer that has fences of its own.
                    let fence = if answer.contains("```") {
                        "````"
                    } else {
                        "```"
                    };
                    text_reply(format!("{fence}\n{answer}\n{fence}"))
                }
                Err(said) => text_reply(said),
            },
            "/paste" => {
                let home = crate::app::config_home(&self.config);
                match crate::tui::clipboard::save_image(&home).await {
                    Some(path) => attached(call, &path),
                    None => text_reply(
                        "The clipboard of the computer that runs the bot holds no image."
                            .to_owned(),
                    ),
                }
            }
            "/image" => match crate::tui::images::image_path(args) {
                Some(path) => attached(call, &path),
                None => text_reply(
                    "Usage: /image <path to an image file on the computer that runs the bot>"
                        .to_owned(),
                ),
            },
            // The gateway names `/compress` itself (help and menu), so it is not in `RUNS`.
            "/compress" => self.app_command(call, command, &words).await,
            _ if RUNS.iter().any(|(run, _)| *run == command) => {
                self.app_command(call, command, &words).await
            }
            _ => text_reply(format!("Command {command} is not available in this chat.")),
        }
    }

    fn runs_agent(&self, command: &str) -> bool {
        RUNS_AGENT.contains(&command)
    }

    fn waiting_commands(&self) -> Vec<&'static str> {
        WAITS_FOR_TURN.to_vec()
    }

    fn model_name(&self, chat: &GatewayRuntimeContext) -> String {
        crate::gateway_runtime::session_config(&self.config, chat)
            .model
            .unwrap_or_default()
    }

    fn model_error(&self, chat: &GatewayRuntimeContext) -> Option<String> {
        let config = crate::gateway_runtime::session_config(&self.config, chat);
        let model = config.model.clone().unwrap_or_default();
        crate::model_catalog::validate(&config, &model)
            .and_then(|()| hermes_agent::agent_builder::validate_provider(&config, &model))
            .err()
            .map(|error| error.to_string())
    }

    /// The judge of the goal reads the answer of the turn; the chat hears the verdict and an
    /// active goal queues its next prompt. Like the CLI: a failed turn pauses the goal.
    async fn after_turn(&self, call: &ChatCall, end: TurnEnd) -> ChatReply {
        // The "Right:" line of `/study quiz` comes after the answer of the agent, as in the
        // terminal.
        let right = self
            .quiz_right
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&call.context.session_key));
        let answered = matches!(end, TurnEnd::Answered(_));
        let mut reply = self.judge_goal_turn(call, end).await;
        if let Some(right) = right.filter(|_| answered) {
            reply.text = if reply.text.is_empty() {
                right
            } else {
                format!("{right}\n{}", reply.text)
            };
        }
        reply
    }

    fn drop_turn_state(&self, session_key: &str) {
        if let Ok(mut map) = self.quiz_right.lock() {
            map.remove(session_key);
        }
    }
}

impl ChatSlash {
    /// The judge of a standing goal at the end of a turn.
    async fn judge_goal_turn(&self, call: &ChatCall, end: TurnEnd) -> ChatReply {
        let Some((mut goal, rev)) = self.goal_to_judge(call) else {
            return ChatReply::default();
        };
        // Honor stopped the goal in this turn: it waits for /goal resume.
        let honor_paused = self.config.honor.enabled
            && hermes_agent::honor_runtime::goal_paused(
                &crate::app::config_home(&self.config),
                &call.context.session_key,
            )
            .unwrap_or(false);
        if honor_paused {
            goal.pause("Paused by honor");
            let text = status_line(&goal);
            if !self.keep_judged(call, goal, rev) {
                return ChatReply::default();
            }
            return ChatReply {
                text,
                ..ChatReply::default()
            };
        }
        // The window of the subscription stopped the chat: the goal waits for /goal resume.
        if (self.urgent_stopped)(&call.context.session_key) {
            goal.pause(&crate::i18n::active_text("urgent.goalPaused", &[]));
            let text = status_line(&goal);
            if !self.keep_judged(call, goal, rev) {
                return ChatReply::default();
            }
            return ChatReply {
                text,
                ..ChatReply::default()
            };
        }
        match end {
            TurnEnd::Failed => goal.pause("Agent request failed"),
            TurnEnd::Answered(answer) => {
                let provider = (self.judge)(&self.config, &call.context);
                let limit = Duration::from_secs(self.config.terminal.timeout);
                let judged = goal::judge(
                    &mut goal,
                    &*provider,
                    &answer,
                    limit,
                    std::future::pending(),
                )
                .await;
                match judged {
                    // Nothing cancels this wait; the goal stays as it was.
                    Judged::Cancelled => return ChatReply::default(),
                    Judged::Verdict(Some(_)) => goal.pause(NO_PLAN_REVIEW),
                    Judged::Verdict(None) => {}
                }
            }
        }
        let text = status_line(&goal);
        let next_turn = goal.is_active().then(|| goal.next_prompt());
        if !self.keep_judged(call, goal, rev) {
            return ChatReply::default();
        }
        ChatReply {
            text,
            next_turn,
            ..ChatReply::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::time::Duration;

    use async_trait::async_trait;
    use hermes_config::PlatformConfig;
    use hermes_core::{
        AgentError, GatewayError, LlmResponse, Message, ParseMode, PlatformAdapter, StreamChunk,
        ToolSchema,
    };
    use hermes_gateway::all_commands;
    use hermes_gateway::commands::extension_commands;
    use hermes_gateway::gateway::{IncomingMessage, StreamingMessageHandlerWithContext};
    use hermes_gateway::platforms::telegram::telegram_menu_commands;
    use tokio::sync::{mpsc, Notify};

    use super::*;
    use crate::commands::SLASH_COMMANDS;
    use crate::gateway_runtime::build_gateway;

    /// A chat that keeps what the bot sent to it, as `(chat_id, text)`.
    #[derive(Default)]
    struct Chat {
        shown: Mutex<Vec<(String, String)>>,
        /// The files that the bot sent, as `(chat_id, path, caption)`.
        files: Mutex<Vec<(String, String, Option<String>)>>,
    }

    impl Chat {
        fn texts(&self) -> Vec<String> {
            self.shown
                .lock()
                .unwrap()
                .iter()
                .map(|(_, text)| text.clone())
                .collect()
        }

        fn take(&self) -> Vec<String> {
            let shown = std::mem::take(&mut *self.shown.lock().unwrap());
            shown.into_iter().map(|(_, text)| text).collect()
        }
    }

    #[async_trait]
    impl PlatformAdapter for Chat {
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
            self.shown
                .lock()
                .unwrap()
                .push((chat_id.to_string(), text.to_string()));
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
            chat_id: &str,
            file_path: &str,
            caption: Option<&str>,
        ) -> Result<(), GatewayError> {
            self.files.lock().unwrap().push((
                chat_id.to_string(),
                file_path.to_string(),
                caption.map(str::to_string),
            ));
            Ok(())
        }

        fn is_running(&self) -> bool {
            true
        }

        fn platform_name(&self) -> &str {
            "telegram"
        }
    }

    /// The judge: it gives the verdicts of its script in order and keeps the reports it got.
    struct ScriptedJudge {
        verdicts: Mutex<VecDeque<String>>,
        reports: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl LlmProvider for ScriptedJudge {
        async fn chat_completion(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            let asked = messages
                .last()
                .and_then(|message| message.content.clone())
                .unwrap_or_default();
            self.reports.lock().unwrap().push(asked);
            let verdict = self
                .verdicts
                .lock()
                .unwrap()
                .pop_front()
                .expect("the script has a verdict for this request");
            // A model call that never ends: only `/stop` gets out of it.
            if verdict == "HANG" {
                std::future::pending::<()>().await;
            }
            Ok(LlmResponse {
                message: Message::assistant(verdict),
                usage: None,
                model: "test".into(),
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
        ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
            use futures::StreamExt;
            futures::stream::empty().boxed()
        }
    }

    /// The config of a gateway whose home is `home`: the files of the commands never reach the
    /// home of the real user.
    fn config_with(home: &std::path::Path, honor: bool) -> Arc<GatewayConfig> {
        let mut config = GatewayConfig {
            home_dir: Some(home.display().to_string()),
            ..GatewayConfig::default()
        };
        config.honor.enabled = honor;
        config.platforms.insert(
            "telegram".to_string(),
            PlatformConfig {
                enabled: true,
                allowed_users: vec!["5".to_string()],
                ..Default::default()
            },
        );
        Arc::new(config)
    }

    fn message_in(chat_id: &str, text: &str) -> IncomingMessage {
        IncomingMessage {
            platform: "telegram".into(),
            chat_id: chat_id.into(),
            user_id: "5".into(),
            text: text.into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        }
    }

    /// A gateway as `hermes gateway` builds it, with the chat commands of the CLI and an agent
    /// that answers `answer to: <last message>` (waits for `release` on the text `hold`, and fails
    /// on a text that ends in `boom`). `prompts` keeps every last message that the agent got.
    struct Rig {
        gateway: Arc<Gateway>,
        chat: Arc<Chat>,
        inbound: mpsc::Sender<IncomingMessage>,
        prompts: Arc<Mutex<Vec<String>>>,
        judge: Arc<ScriptedJudge>,
        release: Arc<Notify>,
        home: tempfile::TempDir,
    }

    impl Rig {
        async fn new(verdicts: &[&str]) -> Self {
            Self::with_honor(verdicts, false).await
        }

        async fn with_honor(verdicts: &[&str], honor: bool) -> Self {
            Self::build(verdicts, honor, Arc::new(|_| false)).await
        }

        async fn build(verdicts: &[&str], honor: bool, urgent_stopped: UrgentStoppedHook) -> Self {
            let home = tempfile::tempdir().unwrap();
            let config = config_with(home.path(), honor);
            let gateway = build_gateway(&config);
            let chat = Arc::new(Chat::default());
            let judge = Arc::new(ScriptedJudge {
                verdicts: Mutex::new(verdicts.iter().map(|v| v.to_string()).collect()),
                reports: Mutex::new(Vec::new()),
            });
            let provider = judge.clone();
            install_with(
                &gateway,
                &config,
                Arc::new(|_| 0),
                Arc::new(move |_, _| provider.clone()),
                urgent_stopped,
            );
            let prompts = Arc::new(Mutex::new(Vec::new()));
            let release = Arc::new(Notify::new());
            let handler: StreamingMessageHandlerWithContext = {
                let (prompts, release) = (prompts.clone(), release.clone());
                Arc::new(move |messages, _ctx, _on_text| {
                    let last = messages
                        .last()
                        .and_then(|message| message.content.clone())
                        .unwrap_or_default();
                    prompts.lock().unwrap().push(last.clone());
                    let release = release.clone();
                    Box::pin(async move {
                        match last.as_str() {
                            "hold" => release.notified().await,
                            text if text.ends_with("boom") => {
                                return Err(GatewayError::Platform("boom".into()))
                            }
                            _ => {}
                        }
                        Ok(format!("answer to: {last}"))
                    })
                })
            };
            gateway.set_streaming_handler_with_context(handler).await;
            let (inbound, rx) = mpsc::channel(16);
            gateway
                .register_adapter_with_inbound("telegram", chat.clone(), rx)
                .await;
            Self {
                gateway,
                chat,
                inbound,
                prompts,
                judge,
                release,
                home,
            }
        }

        /// A message of the chat `42` through the pump, as Telegram delivers it.
        async fn say(&self, text: &str) {
            self.inbound.send(message_in("42", text)).await.unwrap();
        }

        /// The one answer of the gateway to a command that it answers at once.
        async fn ask_in(&self, chat_id: &str, text: &str) -> String {
            self.chat.take();
            self.gateway
                .route_message(&message_in(chat_id, text))
                .await
                .unwrap();
            let mut answers = self.chat.take();
            assert_eq!(answers.len(), 1, "answers to {text}: {answers:?}");
            answers.remove(0)
        }

        async fn ask(&self, text: &str) -> String {
            self.ask_in("42", text).await
        }

        /// Wait until the chat has shown a text that holds `part`.
        async fn shows(&self, part: &str) {
            for _ in 0..1000 {
                if self.chat.texts().iter().any(|text| text.contains(part)) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("the chat never showed {part:?}: {:?}", self.chat.texts());
        }

        fn prompts(&self) -> Vec<String> {
            self.prompts.lock().unwrap().clone()
        }
    }

    /// A `/study quiz` answer line dies with `/new`, `/reset` and an interrupted question.
    #[test]
    fn the_quiz_line_is_dropped_with_the_turn_state() {
        let home = tempfile::tempdir().unwrap();
        let slash = ChatSlash {
            config: config_with(home.path(), false),
            judge: Arc::new(chat_judge),
            goals: Mutex::default(),
            sessions: Mutex::default(),
            quiz_right: Mutex::default(),
            gateway: Weak::new(),
            urgent_stopped: Arc::new(|_| false),
        };
        for key in ["a", "b"] {
            slash
                .quiz_right
                .lock()
                .unwrap()
                .insert(key.into(), "Right: x".into());
        }
        slash.drop_turn_state("a");
        let left: Vec<String> = slash.quiz_right.lock().unwrap().keys().cloned().collect();
        assert_eq!(left, ["b"]);
    }

    /// `/compress` of a chat keeps what the old messages said, in a summary.
    #[tokio::test]
    async fn compress_replaces_old_messages_with_a_summary() {
        let rig = Rig::new(&["SUMMARY OF THE OLD TALK"; 4]).await;
        for n in 0..20 {
            rig.ask(&format!("turn {n} {}", "word ".repeat(800))).await;
        }

        let said = rig.ask("/compress").await;
        assert!(said.contains("сжато"), "{said}");

        let sessions = rig.gateway.session_manager();
        let key = sessions.compose_session_key("telegram", "42", "5");
        let history = sessions.get_messages(&key).await;
        assert!(history.len() < 40, "{} messages", history.len());
        assert!(
            history.iter().any(|message| message
                .content
                .as_deref()
                .is_some_and(|text| text.contains("SUMMARY OF THE OLD TALK"))),
            "no summary in the history"
        );
    }

    /// `/model` names the model of the chat and refuses a name that cannot run.
    #[tokio::test]
    async fn model_shows_the_current_one_and_refuses_an_unknown_one() {
        let rig = Rig::new(&[]).await;
        let said = rig.ask("/model").await;
        assert!(said.contains("openai:gpt-4o"), "{said}");

        let said = rig.ask("/model nosuchprovider:some-model").await;
        assert!(said.starts_with('❌'), "{said}");
        let said = rig.ask("/model").await;
        assert!(said.contains("openai:gpt-4o"), "{said}");

        let said = rig.ask("/model ollama:llama3").await;
        assert!(said.contains("ollama:llama3"), "{said}");
        let said = rig.ask("/model").await;
        assert!(said.contains("ollama:llama3"), "{said}");
    }

    #[tokio::test]
    async fn a_chat_is_told_that_it_cannot_set_a_config_key() {
        let rig = Rig::new(&[]).await;
        let said = rig.ask("/config set model x/y").await;
        assert!(said.contains("cannot"), "{said}");
    }

    #[cfg(unix)]
    #[test]
    fn the_file_of_a_long_output_is_for_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let reply = long_output(home.path(), "diff", "x".repeat(MESSAGE_LIMIT + 1));
        let file = std::fs::metadata(reply.file.unwrap().path).unwrap();
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
    }

    #[tokio::test]
    async fn every_cli_command_works_in_gateway() {
        // `/sync` and `/review` run a turn of their own on the model of this rig.
        let rig = Rig::new(&["ok"; 8]).await;
        let menu = telegram_menu_commands(&all_commands(), &extension_commands());
        let mut broken = Vec::new();
        for (command, _) in SLASH_COMMANDS {
            rig.chat.take();
            rig.gateway
                .route_message(&message_in("42", command))
                .await
                .unwrap();
            let answers = rig.chat.take();
            match answers.first() {
                None => broken.push(format!("{command}: no answer")),
                Some(text) if text.starts_with("Unknown command") => {
                    broken.push(format!("{command}: {text}"))
                }
                Some(text) if text.contains("is not available in this chat") => {
                    broken.push(format!("{command}: {text}"))
                }
                Some(_) => {}
            }
            let name = command.trim_start_matches('/');
            if !menu.iter().any(|entry| entry.command == name) {
                broken.push(format!("{command}: not in the Telegram menu"));
            }
        }
        assert!(
            broken.is_empty(),
            "commands of the CLI that the gateway does not run:\n{}",
            broken.join("\n")
        );
    }

    #[tokio::test]
    async fn a_state_command_answers_from_the_files_of_the_bot() {
        let rig = Rig::new(&[]).await;
        assert!(rig.ask("/config").await.contains("model"));
        let help = rig.ask("/agents").await;
        assert!(!help.is_empty() && !help.contains("not available"));
    }

    #[tokio::test]
    async fn copy_sends_the_last_answer_as_code() {
        let rig = Rig::new(&[]).await;
        assert_eq!(rig.ask("/copy").await, "There is no answer to copy yet.");
        rig.say("hello").await;
        rig.shows("answer to: hello").await;
        assert_eq!(rig.ask("/copy").await, "```\nanswer to: hello\n```");
    }

    #[tokio::test]
    async fn image_gives_the_next_turn_the_path_of_the_file() {
        let rig = Rig::new(&[]).await;
        let picture = rig.home.path().join("cat.png");
        std::fs::write(&picture, b"png").unwrap();
        rig.say(&format!("/image {}", picture.display())).await;
        rig.shows("Attached image: cat.png").await;
        rig.shows("answer to: [The user attached an image: cat.png]")
            .await;
        assert!(rig.prompts()[0].contains("vision_analyze"));
    }

    #[tokio::test]
    async fn init_runs_a_turn_that_writes_the_rules_file() {
        let rig = Rig::new(&[]).await;
        rig.say("/init keep it short").await;
        rig.shows("Reading the project to write AGENTS.md.").await;
        rig.shows("answer to: ").await;
        assert!(rig.prompts()[0].contains("keep it short"));
    }

    #[tokio::test]
    async fn stop_ends_a_long_plan_turn() {
        let rig = Rig::new(&["HANG"]).await;
        rig.say("/plan add a button").await;
        // The command holds the chat like a turn: `/stop` finds it.
        for _ in 0..1000 {
            if !rig.judge.reports.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(rig.gateway.active_work().len(), 1);
        rig.say("/stop").await;
        rig.shows("Stopped").await;
        for _ in 0..1000 {
            if rig.gateway.active_work().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the plan turn still runs: {:?}", rig.chat.texts());
    }

    #[tokio::test]
    async fn goal_is_set_shown_paused_resumed_and_cleared_in_a_chat() {
        let rig = Rig::new(&[]).await;
        assert_eq!(rig.ask("/goal").await, "No goal set");
        assert_eq!(
            rig.ask("/goal ship the release").await,
            "Goal active (0/20) ship the release"
        );
        assert_eq!(
            rig.ask("/goal show").await,
            "Goal active (0/20) ship the release"
        );
        assert_eq!(
            rig.ask("/goal pause").await,
            "Goal paused (0/20) ship the release Paused by user"
        );
        assert_eq!(
            rig.ask("/goal resume").await,
            "Goal active (0/20) ship the release"
        );
        assert_eq!(rig.ask("/goal clear").await, "Goal cleared");
        assert_eq!(rig.ask("/goal").await, "No goal set");
    }

    #[tokio::test]
    async fn the_goal_of_a_chat_is_not_the_goal_of_another_chat() {
        let rig = Rig::new(&[]).await;
        rig.ask_in("42", "/goal ship the release").await;
        assert_eq!(rig.ask_in("43", "/goal").await, "No goal set");
        assert_eq!(
            rig.ask_in("42", "/goal").await,
            "Goal active (0/20) ship the release"
        );
    }

    #[tokio::test]
    async fn a_new_session_has_no_goal() {
        let rig = Rig::new(&[]).await;
        rig.ask("/goal ship the release").await;
        rig.ask("/new").await;
        assert_eq!(rig.ask("/goal").await, "No goal set");
    }

    #[tokio::test]
    async fn stop_pauses_the_goal_and_says_that_it_stopped_something() {
        let rig = Rig::new(&[]).await;
        rig.ask("/goal ship the release").await;
        assert!(rig.ask("/stop").await.contains("Stopped"));
        assert_eq!(
            rig.ask("/goal").await,
            "Goal paused (0/20) ship the release Interrupted"
        );
    }

    #[tokio::test]
    async fn a_goal_runs_turn_after_turn_until_the_judge_says_done() {
        let rig = Rig::new(&["CONTINUE\nstill working", "DONE\nshipped"]).await;
        rig.say("/goal ship it").await;
        rig.shows("↻ Goal active (1/20) ship it").await;
        rig.shows("✓ Goal done (2/20) ship it shipped").await;
        let prompts = rig.prompts();
        assert_eq!(prompts.len(), 2, "{prompts:?}");
        for prompt in &prompts {
            assert!(prompt.starts_with("Work on this standing goal"), "{prompt}");
            assert!(prompt.contains("ship it"), "{prompt}");
        }
        let reports = rig.judge.reports.lock().unwrap().clone();
        assert!(reports[0].contains("answer to: Work on this standing goal"));
        // The goal is done: no third turn starts.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(rig.prompts().len(), 2);
    }

    #[tokio::test]
    async fn a_goal_paused_by_honor_does_not_continue_in_a_chat() {
        let rig = Rig::with_honor(&["CONTINUE\nstill working"], true).await;
        // Honor paused the goal of the chat during the turn.
        let state = hermes_agent::honor_runtime::StepState {
            step: -25,
            blocked: true,
            paused: true,
            fired: true,
        };
        let home = crate::app::config_home(&config_with(rig.home.path(), true));
        hermes_agent::honor_runtime::save_state(&home, "telegram:42", &state).unwrap();
        rig.say("/goal ship it").await;
        rig.shows("Goal paused (0/20) ship it").await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(rig.prompts().len(), 1, "{:?}", rig.prompts());
    }

    #[tokio::test]
    async fn a_goal_does_not_continue_after_the_stop_of_the_window() {
        // The window is open when the goal is set (the first call) and holds the chat when the
        // turn ends (every later call).
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rig = Rig::build(
            &["CONTINUE\nstill working"],
            false,
            Arc::new(move |key| {
                key == "telegram:42" && calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0
            }),
        )
        .await;
        rig.say("/goal ship it").await;
        // This text is the event of the end of the turn: the goal is judged and paused, and its
        // reply queues no next turn.
        rig.shows("Goal paused (0/20) ship it").await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(rig.prompts().len(), 1, "{:?}", rig.prompts());
    }

    /// While the window holds the chat, a new goal and a resume pause at once and start no
    /// turn; the other commands of the goal work as before.
    #[tokio::test]
    async fn a_goal_waits_while_the_window_holds_the_chat() {
        let rig = Rig::build(&[], false, Arc::new(|key| key == "telegram:42")).await;
        let set = rig.ask("/goal ship it").await;
        assert!(set.contains("Goal paused (0/20) ship it"), "{set}");
        assert!(
            set.contains(&crate::i18n::active_text("urgent.goalPaused", &[])),
            "{set}"
        );
        let resumed = rig.ask("/goal resume").await;
        assert!(resumed.contains("Goal paused"), "{resumed}");
        assert!(
            rig.prompts().is_empty(),
            "no turn starts: {:?}",
            rig.prompts()
        );
        let shown = rig.ask("/goal status").await;
        assert!(shown.contains("Goal paused (0/20) ship it"), "{shown}");
        let cleared = rig.ask("/goal clear").await;
        assert!(cleared.contains("Goal cleared"), "{cleared}");
    }

    #[tokio::test]
    async fn a_failed_turn_pauses_the_goal() {
        let rig = Rig::new(&[]).await;
        rig.say("/goal boom").await;
        rig.shows("⏸ Goal paused (0/20) boom Agent request failed")
            .await;
        assert_eq!(rig.prompts().len(), 1);
    }

    #[tokio::test]
    async fn a_goal_set_during_a_turn_is_not_judged_by_that_turn() {
        let rig = Rig::new(&["DONE\nshipped"]).await;
        rig.say("hold").await;
        // The agent has the first message and waits.
        for _ in 0..1000 {
            if !rig.prompts().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        rig.say("/goal ship it").await;
        rig.shows("Goal active (0/20) ship it").await;
        rig.release.notify_one();
        rig.shows("✓ Goal done (1/20) ship it shipped").await;
        // The judge saw the answer to the goal prompt, not the answer of the turn that ran
        // before the goal.
        let reports = rig.judge.reports.lock().unwrap().clone();
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert!(
            reports[0].contains("answer to: Work on this standing goal"),
            "{}",
            reports[0]
        );
    }

    impl Rig {
        /// One turn of the chat `42`: the message, its answer, and a history that holds both.
        async fn talk(&self, text: &str) {
            let answer = format!("answer to: {text}");
            self.say(text).await;
            self.shows(&answer).await;
            for _ in 0..1000 {
                if self.ask("/history").await.contains(&answer) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("the history of the chat never held {answer:?}");
        }

        fn sessions(&self) -> std::path::PathBuf {
            self.home.path().join("sessions")
        }
    }

    #[tokio::test]
    async fn title_is_shown_and_set_in_a_chat() {
        let rig = Rig::new(&[]).await;
        assert_eq!(rig.ask("/title").await, "Title: (none yet)");
        assert_eq!(rig.ask("/title Release plan").await, "Title: Release plan");
        assert_eq!(rig.ask("/title").await, "Title: Release plan");
        // The title belongs to the session of one chat.
        assert_eq!(rig.ask_in("43", "/title").await, "Title: (none yet)");
    }

    #[tokio::test]
    async fn title_without_a_name_is_the_first_message_of_the_chat() {
        let rig = Rig::new(&[]).await;
        rig.talk("fix the build").await;
        assert_eq!(rig.ask("/title").await, "Title: fix the build");
    }

    #[tokio::test]
    async fn history_shows_the_messages_of_the_chat() {
        let rig = Rig::new(&[]).await;
        assert_eq!(rig.ask("/history").await, "No messages yet.");
        rig.talk("hello").await;
        assert_eq!(
            rig.ask("/history").await,
            "1. You: hello\n2. Hermes: answer to: hello"
        );
    }

    #[tokio::test]
    async fn a_saved_chat_comes_back_with_load_and_with_resume() {
        let rig = Rig::new(&[]).await;
        rig.talk("remember apples").await;
        rig.ask("/title Fruit").await;
        let path = rig.sessions().join("fruit.json");
        assert_eq!(
            rig.ask("/save fruit").await,
            format!("Session saved to {}", path.display())
        );
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("remember apples"), "{saved}");
        assert!(saved.contains("\"title\": \"Fruit\""), "{saved}");

        rig.ask("/new").await;
        assert_eq!(rig.ask("/history").await, "No messages yet.");
        let listing = rig.ask("/load").await;
        assert!(listing.contains("Saved sessions:"), "{listing}");
        assert!(listing.contains("  • fruit"), "{listing}");
        assert_eq!(
            rig.ask("/load fruit").await,
            "Loaded session 'fruit' (2 messages)"
        );
        assert_eq!(
            rig.ask("/history").await,
            "1. You: remember apples\n2. Hermes: answer to: remember apples"
        );
        assert_eq!(rig.ask("/title").await, "Title: Fruit");

        // The same file by `/resume`.
        assert_eq!(
            rig.ask("/resume fruit").await,
            "Loaded session 'fruit' (2 messages)"
        );
        assert_eq!(
            rig.ask("/resume latest").await,
            "Loaded session 'fruit' (2 messages)"
        );
        assert_eq!(
            rig.ask("/load nothing").await,
            "Session 'nothing' not found."
        );
        assert_eq!(
            rig.ask("/save ../outside").await,
            "Invalid session name '../outside'."
        );
    }

    #[tokio::test]
    async fn undo_is_put_back_by_redo() {
        let rig = Rig::new(&[]).await;
        rig.talk("first").await;
        assert_eq!(rig.ask("/redo").await, "Nothing to redo.");
        assert!(rig
            .ask("/undo")
            .await
            .contains("Removed 2 message(s) from current session."));
        assert_eq!(rig.ask("/history").await, "No messages yet.");
        assert_eq!(rig.ask("/redo").await, "↪️ Put back 2 message(s).");
        assert_eq!(
            rig.ask("/history").await,
            "1. You: first\n2. Hermes: answer to: first"
        );
        assert_eq!(rig.ask("/redo").await, "Nothing to redo.");
    }

    #[tokio::test]
    async fn redo_does_nothing_after_the_chat_went_on() {
        let rig = Rig::new(&[]).await;
        rig.talk("first").await;
        rig.ask("/undo").await;
        rig.talk("second").await;
        assert_eq!(rig.ask("/redo").await, "Nothing to redo.");
        assert_eq!(
            rig.ask("/history").await,
            "1. You: second\n2. Hermes: answer to: second"
        );
    }

    #[tokio::test]
    async fn rewind_lists_the_prompts_and_cuts_the_chat_before_one() {
        let rig = Rig::new(&[]).await;
        assert_eq!(rig.ask("/rewind").await, "Nothing to rewind. Use /undo.");
        rig.talk("first").await;
        rig.talk("second").await;
        let list = rig.ask("/rewind").await;
        assert!(list.contains("1. first"), "{list}");
        assert!(list.contains("2. second"), "{list}");
        assert!(list.contains("/rewind <number>"), "{list}");
        assert_eq!(rig.ask("/rewind 2").await, "[Rewound to before message 2]");
        assert_eq!(
            rig.ask("/history").await,
            "1. You: first\n2. Hermes: answer to: first"
        );
        let wrong = rig.ask("/rewind 9").await;
        assert!(wrong.contains("/rewind <number>"), "{wrong}");
    }

    #[tokio::test]
    async fn queue_runs_its_prompt_after_the_running_turn() {
        let rig = Rig::new(&[]).await;
        assert_eq!(rig.ask("/queue").await, "Usage: /queue <prompt>");
        rig.say("hold").await;
        for _ in 0..1000 {
            if !rig.prompts().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        rig.say("/queue next job").await;
        rig.shows("Queued for the next turn.").await;
        assert_eq!(rig.prompts(), ["hold"]);
        rig.release.notify_one();
        rig.shows("answer to: next job").await;
        assert_eq!(rig.prompts(), ["hold", "next job"]);
    }

    #[tokio::test]
    async fn clear_starts_a_new_session_and_is_in_the_menu() {
        let rig = Rig::new(&[]).await;
        rig.talk("first").await;
        rig.ask("/clear").await;
        assert_eq!(rig.ask("/history").await, "No messages yet.");
        let menu = telegram_menu_commands(&all_commands(), &extension_commands());
        assert!(menu.iter().any(|entry| entry.command == "clear"));
    }

    #[tokio::test]
    async fn export_sends_the_chat_as_a_markdown_file() {
        let rig = Rig::new(&[]).await;
        rig.talk("export me").await;
        let said = rig.ask("/export").await;
        let files = rig.chat.files.lock().unwrap().clone();
        assert_eq!(files.len(), 1, "{files:?}");
        let (chat_id, path, _) = &files[0];
        assert_eq!(chat_id, "42");
        assert!(
            path.starts_with(&rig.home.path().join("exports").display().to_string()),
            "{path}"
        );
        assert_eq!(said, format!("Chat exported to {path}"));
        let markdown = std::fs::read_to_string(path).unwrap();
        assert!(markdown.contains("## User\n\nexport me"), "{markdown}");
        assert!(
            markdown.contains("## Assistant\n\nanswer to: export me"),
            "{markdown}"
        );
    }

    #[tokio::test]
    async fn a_chat_reads_only_its_own_saved_sessions() {
        let rig = Rig::new(&[]).await;
        rig.talk("my secret").await;
        rig.ask("/save mine").await;
        for command in [
            "/load",
            "/resume",
            "/load mine",
            "/resume mine",
            "/resume latest",
        ] {
            let said = rig.ask_in("43", command).await;
            assert!(!said.contains("Loaded session"), "{command}: {said}");
            assert!(!said.contains("• mine"), "{command}: {said}");
        }
        let said = rig.ask_in("43", "/save mine").await;
        assert!(!said.contains("Session saved"), "{said}");
        assert!(rig.ask("/load").await.contains("mine"));
        assert!(rig.ask("/resume mine").await.contains("Loaded session"));
        assert!(rig.ask("/save mine").await.contains("Session saved"));
    }

    /// A person in a chat names the file, never the folder: the export stays in `exports`.
    #[tokio::test]
    async fn export_from_a_chat_writes_only_into_the_exports_folder() {
        let rig = Rig::new(&[]).await;
        rig.talk("export me").await;
        let outside = rig.home.path().join("outside.md");

        for path in [outside.display().to_string(), "../outside.md".to_string()] {
            let said = rig.ask(&format!("/export {path}")).await;
            assert!(said.contains("file name"), "{said}");
        }
        assert!(!outside.exists());
        assert!(rig.chat.files.lock().unwrap().is_empty());

        rig.ask("/export my chat.md").await;
        let files = rig.chat.files.lock().unwrap().clone();
        let kept = rig.home.path().join("exports/my chat.md");
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(files[0].1, kept.display().to_string());
        assert!(kept.is_file());
    }
}
