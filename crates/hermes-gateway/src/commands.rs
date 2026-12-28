//! Gateway slash command handler.
//!
//! Processes user-issued slash commands from messaging platforms
//! (Telegram, Discord, Slack, etc.) and returns responses or actions.
//!
//! In-process extensions (Python `register_command` parity) register via
//! [`register_slash_command_extension`]; each handler returns `None` if it
//! does not own the command. Extensions run **before** built-ins so custom
//! commands can be handled without forking core routing.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Instant;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use hermes_core::Message;

use crate::gateway::GatewayRuntimeContext;

/// The reply to `/stop` when something was stopped.
pub(crate) const STOPPED_REPLY: &str = "⚡ Stopped. You can continue this session.";
/// The reply to `/stop` when nothing runs.
pub(crate) const NOTHING_TO_STOP_REPLY: &str =
    "No active task to stop. You can continue this session.";

/// Result of processing a gateway slash command.
#[derive(Debug, Clone)]
pub enum GatewayCommandResult {
    /// Send a text reply to the user.
    Reply(String),
    /// Reset the session and send a reply.
    ResetSession(String),
    /// `/new`: a session in a topic of its own where the chat has topics, else a reset in
    /// place. `topic` is the name of the topic; empty: the default name.
    NewSession { topic: String },
    /// Switch the model and send a reply.
    SwitchModel { model: String, reply: String },
    /// `/model` without a name: say the model of the chat.
    ShowModel,
    /// Switch the personality and send a reply.
    SwitchPersonality { name: String, reply: String },
    /// Stop the currently running agent task.
    StopAgent(String),
    /// Correct the running turn. With no turn the text runs as an ordinary message.
    Steer { text: String },
    /// Show usage statistics.
    ShowUsage(String),
    /// Show insights about the conversation.
    ShowInsights(String),
    /// List, enable, or disable tools.
    ListTools { filter: Option<String> },
    /// Enable a specific tool.
    EnableTool { name: String },
    /// Disable a specific tool.
    DisableTool { name: String },
    /// List or switch sessions.
    ListSessions,
    /// Switch to a specific session.
    SwitchSession { session_id: String },
    /// Show or set usage budget.
    ShowBudget { new_budget: Option<f64> },
    /// Toggle verbose mode.
    ToggleVerbose(String),
    /// Toggle YOLO (auto-approve) mode.
    ToggleYolo(String),
    /// Set the home/working directory.
    SetHome { path: String, reply: String },
    /// Make this chat the home chat of its platform: scheduled results come here.
    SetHomeChat,
    /// Answer the dangerous command question of this chat (`/approve`, `/deny`).
    AnswerApproval(bool),
    /// Show status information.
    ShowStatus(String),
    /// Show help text.
    ShowHelp(String),
    /// Trigger background task.
    BackgroundTask { prompt: String },
    /// BTW (side conversation) task.
    BtwTask { prompt: String },
    /// Toggle reasoning display.
    ToggleReasoning(String),
    /// Retry the last message.
    Retry,
    /// Undo the last exchange.
    Undo,
    /// Put back what the last undo removed.
    Redo,
    /// Approve a user for DM access.
    ApproveUser { user_id: String },
    /// Deny and revoke a user from DM access.
    DenyUser { user_id: String },
    /// Reload MCP server registry/state.
    ReloadMcp,
    /// Switch active provider.
    SwitchProvider { provider: String, reply: String },
    /// Switch active profile.
    SwitchProfile { profile: String, reply: String },
    /// Show or switch current branch.
    SwitchBranch { branch: Option<String> },
    /// Rollback conversation messages.
    Rollback { steps: usize },
    /// Put back the files that the last turns of this chat changed.
    RollbackFiles { turns: usize },
    /// Check for updates.
    CheckUpdate,
    /// A command that the program around the gateway runs for this chat (see [`ChatCommands`]).
    Chat { command: String, args: String },
    /// Unknown command.
    Unknown(String),
    /// No-op (command handled internally).
    Noop,
}

/// Metadata about a slash command.
pub struct CommandInfo {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub description: &'static str,
    pub usage: &'static str,
}

/// Help line for a dynamically registered slash command (owned strings).
#[derive(Debug, Clone)]
pub struct ExtensionCommandInfo {
    pub usage: String,
    pub description: String,
}

/// Extend gateway slash routing (mirrors Python plugin `register_command`).
pub trait SlashCommandExtension: Send + Sync {
    /// Return [`Some`]`(result)` when this extension handles `cmd` (lowercased token, e.g. `"/foo"`).
    fn try_dispatch(&self, cmd: &str, args: &str) -> Option<GatewayCommandResult>;

    /// Optional extra rows appended after built-in [`all_commands`] in `/help`.
    fn extension_help_entries(&self) -> Vec<ExtensionCommandInfo> {
        vec![]
    }
}

static SLASH_EXTENSIONS: OnceLock<RwLock<Vec<Arc<dyn SlashCommandExtension>>>> = OnceLock::new();

/// The chat that a [`ChatCommands`] call belongs to.
#[derive(Debug, Clone)]
pub struct ChatCall {
    /// Session key, platform, chat, user and what `/model`, `/provider` and `/personality`
    /// set for this chat.
    pub context: GatewayRuntimeContext,
    /// When the session of the chat started. `/new` and an idle reset change it: what a
    /// command kept for the old session is dead then.
    pub session_started: DateTime<Utc>,
    /// When the turn that ended began (for `after_turn`); the time of the call otherwise.
    pub turn_started: Instant,
    /// The history of the session now.
    pub messages: Vec<Message>,
    /// The sender is a configured admin of the platform.
    pub admin: bool,
    /// The sender may give the proof of the owner: a configured admin, or with no admin
    /// configured a user of the `allowed_users` of the config.
    pub sender_is_admin: bool,
}

/// A file that a chat command gives to the chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatFile {
    pub path: PathBuf,
    pub caption: Option<String>,
}

/// What a [`ChatCommands`] call asks the gateway to do.
#[derive(Debug, Clone, Default)]
pub struct ChatReply {
    /// The text for the chat. Empty: say nothing.
    pub text: String,
    /// The text of a message of our own that starts a turn after everything that waits in
    /// the session (a standing goal's next prompt).
    pub next_turn: Option<String>,
    /// The history that replaces the one of the session (a loaded session, a rewind).
    pub messages: Option<Vec<Message>>,
    /// A file that goes to the chat after the text.
    pub file: Option<ChatFile>,
}

/// How a turn of the chat ended, for [`ChatCommands::after_turn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnEnd {
    /// The agent answered; the text is its last message.
    Answered(String),
    /// The turn ended in an error.
    Failed,
}

/// Commands that need what only the program around the gateway has: the session files, the
/// goal judge, the folders of the host. The gateway asks it when the text is a command that no
/// built-in command is (`handle_command` gives [`GatewayCommandResult::Chat`]).
#[async_trait]
pub trait ChatCommands: Send + Sync {
    /// One row for each command that it runs: the Telegram menu and `/help` list them.
    fn commands(&self) -> Vec<ExtensionCommandInfo>;

    /// Run `command` (lower case, with the slash) for the chat of `call`.
    async fn run(&self, call: &ChatCall, command: &str, args: &str) -> ChatReply;

    /// The commands (with the slash) that change the history of the session: while a turn runs
    /// they wait for its end, as `/undo` does. The other commands run beside the turn.
    /// `command` runs the agent inside [`Self::run`]. The gateway then counts it as a turn
    /// of the chat: `/stop` cancels `ChatCall::context.control`.
    fn runs_agent(&self, _command: &str) -> bool {
        false
    }

    fn waiting_commands(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// The model (`provider:model`) that a turn of `chat` runs on, for `/model`.
    fn model_name(&self, chat: &GatewayRuntimeContext) -> String {
        chat.model.clone().unwrap_or_default()
    }

    /// Why a turn of `chat` cannot run on its model, None when it can.
    fn model_error(&self, _chat: &GatewayRuntimeContext) -> Option<String> {
        None
    }

    /// A turn of the chat ended and its answer is delivered; a turn that the chat interrupted
    /// does not come here.
    async fn after_turn(&self, call: &ChatCall, end: TurnEnd) -> ChatReply;

    /// The chat dropped its turn state: `/new`, `/reset`, or a turn that was interrupted and
    /// gets no `after_turn`. What a command kept for the answer of that turn is dead.
    fn drop_turn_state(&self, _session_key: &str) {}
}

/// The rows of the commands that [`ChatCommands`] of a gateway run (process-wide, like the
/// extensions: the Telegram menu is built from them).
static CHAT_COMMAND_ROWS: RwLock<Vec<ExtensionCommandInfo>> = RwLock::new(Vec::new());

/// Add the rows of the chat commands (a row with the name of an earlier row replaces it): the
/// program that runs them tells them again at each start.
pub(crate) fn register_chat_command_rows(rows: Vec<ExtensionCommandInfo>) {
    let mut known = CHAT_COMMAND_ROWS
        .write()
        .expect("chat command rows poisoned");
    for row in rows {
        let name = row_name(&row);
        match known.iter_mut().find(|old| row_name(old) == name) {
            Some(old) => *old = row,
            None => known.push(row),
        }
    }
}

/// The command name of a row: its usage up to the first blank, lower case.
fn row_name(row: &ExtensionCommandInfo) -> String {
    row.usage
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_lowercase()
}

fn is_chat_command(cmd: &str) -> bool {
    CHAT_COMMAND_ROWS
        .read()
        .expect("chat command rows poisoned")
        .iter()
        .any(|row| row_name(row) == cmd)
}

/// The chat commands that wait for the running turn (`ChatCommands::waiting_commands`).
static WAITING_CHAT_COMMANDS: RwLock<Vec<&'static str>> = RwLock::new(Vec::new());

/// Remember which chat commands wait for the running turn.
pub(crate) fn register_waiting_chat_commands(commands: Vec<&'static str>) {
    let mut known = WAITING_CHAT_COMMANDS
        .write()
        .expect("waiting chat commands poisoned");
    for command in commands {
        if !known.contains(&command) {
            known.push(command);
        }
    }
}

/// Whether `cmd` is a chat command that waits for the running turn.
pub(crate) fn is_waiting_chat_command(cmd: &str) -> bool {
    WAITING_CHAT_COMMANDS
        .read()
        .expect("waiting chat commands poisoned")
        .contains(&cmd)
}

fn slash_extensions() -> &'static RwLock<Vec<Arc<dyn SlashCommandExtension>>> {
    SLASH_EXTENSIONS.get_or_init(|| RwLock::new(Vec::new()))
}

/// Register an in-process slash command handler (process-wide, idempotent-safe to call at startup).
pub fn register_slash_command_extension(ext: Arc<dyn SlashCommandExtension>) {
    slash_extensions()
        .write()
        .expect("slash extensions poisoned")
        .push(ext);
}

/// The rows of every registered slash command extension, in the order of registration, then
/// the rows of the chat commands.
pub fn extension_commands() -> Vec<ExtensionCommandInfo> {
    let mut rows: Vec<ExtensionCommandInfo> = match SLASH_EXTENSIONS.get() {
        Some(lock) => lock
            .read()
            .expect("slash extensions poisoned")
            .iter()
            .flat_map(|ext| ext.extension_help_entries())
            .collect(),
        None => Vec::new(),
    };
    rows.extend(
        CHAT_COMMAND_ROWS
            .read()
            .expect("chat command rows poisoned")
            .iter()
            .cloned(),
    );
    rows
}

fn build_help_text() -> String {
    let mut help = String::from("📖 **Available Commands:**\n\n");
    for cmd_info in all_commands() {
        help.push_str(&format!(
            "  `{}` — {}\n",
            cmd_info.usage, cmd_info.description
        ));
    }
    for e in extension_commands() {
        help.push_str(&format!("  `{}` — {}\n", e.usage, e.description));
    }
    help
}

/// All registered gateway slash commands.
pub fn all_commands() -> Vec<CommandInfo> {
    vec![
        CommandInfo {
            name: "/new",
            aliases: &[],
            description: "Start a new conversation; in a private Telegram chat in a new topic",
            usage: "/new [topic name]",
        },
        CommandInfo {
            name: "/reset",
            aliases: &[],
            description: "Reset the current session",
            usage: "/reset",
        },
        CommandInfo {
            name: "/clear",
            aliases: &[],
            description: "Alias for /new",
            usage: "/clear",
        },
        CommandInfo {
            name: "/model",
            aliases: &[],
            description: "Show or switch the LLM model",
            usage: "/model [name]",
        },
        CommandInfo {
            name: "/personality",
            aliases: &["/persona"],
            description: "Show or switch personality",
            usage: "/personality [name]",
        },
        CommandInfo {
            name: "/retry",
            aliases: &[],
            description: "Retry the last message",
            usage: "/retry",
        },
        CommandInfo {
            name: "/undo",
            aliases: &[],
            description: "Undo the last exchange",
            usage: "/undo",
        },
        CommandInfo {
            name: "/redo",
            aliases: &[],
            description: "Put back what the last /undo removed",
            usage: "/redo",
        },
        CommandInfo {
            name: "/compress",
            aliases: &[],
            description: "Compress conversation context",
            usage: "/compress",
        },
        CommandInfo {
            name: "/usage",
            aliases: &["/cost"],
            description: "Show token usage and cost",
            usage: "/usage",
        },
        CommandInfo {
            name: "/stop",
            aliases: &["/cancel"],
            description: "Stop the running turn at once and drop the messages that wait",
            usage: "/stop",
        },
        // Rows of their own, not aliases: the Telegram menu lists names only.
        CommandInfo {
            name: "/quit",
            aliases: &[],
            description: "Stop the running turn like /stop; the bot and this session stay",
            usage: "/quit",
        },
        CommandInfo {
            name: "/exit",
            aliases: &[],
            description: "Alias for /quit",
            usage: "/exit",
        },
        CommandInfo {
            name: "/steer",
            aliases: &[],
            description: "Correct the running turn without stopping it; the text reaches the agent after its next tool call",
            usage: "/steer <prompt>",
        },
        CommandInfo {
            name: "/background",
            aliases: &["/bg"],
            description: "Run a task in the background",
            usage: "/background <prompt>",
        },
        CommandInfo {
            name: "/btw",
            aliases: &[],
            description: "Side conversation without context",
            usage: "/btw <prompt>",
        },
        CommandInfo {
            name: "/reasoning",
            aliases: &["/think"],
            description: "Toggle reasoning display",
            usage: "/reasoning",
        },
        CommandInfo {
            name: "/verbose",
            aliases: &[],
            description: "Hide or show the tool rows",
            usage: "/verbose",
        },
        CommandInfo {
            name: "/yolo",
            aliases: &[],
            description: "Toggle auto-approve mode",
            usage: "/yolo",
        },
        CommandInfo {
            name: "/sethome",
            aliases: &[],
            description: "Make this chat the home chat, or set the working directory",
            usage: "/sethome [path]",
        },
        CommandInfo {
            name: "/status",
            aliases: &[],
            description: "Show current status",
            usage: "/status",
        },
        CommandInfo {
            name: "/approve",
            aliases: &[],
            description: "Allow the waiting command, or authorize a user id (admin only)",
            usage: "/approve [user_id]",
        },
        CommandInfo {
            name: "/deny",
            aliases: &[],
            description: "Refuse the waiting command, or revoke a user id (admin only)",
            usage: "/deny [user_id]",
        },
        CommandInfo {
            name: "/reload_mcp",
            aliases: &["/mcp_reload"],
            description: "Reload MCP tool/server registrations",
            usage: "/reload_mcp",
        },
        CommandInfo {
            name: "/provider",
            aliases: &[],
            description: "Show or switch provider",
            usage: "/provider [name]",
        },
        CommandInfo {
            name: "/profile",
            aliases: &[],
            description: "Show or switch profile",
            usage: "/profile [name]",
        },
        CommandInfo {
            name: "/branch",
            aliases: &[],
            description: "Show or switch branch context",
            usage: "/branch [name]",
        },
        CommandInfo {
            name: "/rollback",
            aliases: &[],
            description: "Rollback N latest messages (default 2), or the files of N turns",
            usage: "/rollback [steps] | /rollback files [turns]",
        },
        CommandInfo {
            name: "/update",
            aliases: &[],
            description: "Check for updates",
            usage: "/update",
        },
        CommandInfo {
            name: "/tools",
            aliases: &[],
            description: "List, enable, or disable tools",
            usage: "/tools [list|enable|disable] [name]",
        },
        CommandInfo {
            name: "/sessions",
            aliases: &[],
            description: "List or switch sessions",
            usage: "/sessions [id]",
        },
        CommandInfo {
            name: "/budget",
            aliases: &[],
            description: "Show or set usage budget",
            usage: "/budget [amount]",
        },
        CommandInfo {
            name: "/insights",
            aliases: &[],
            description: "Show conversation insights",
            usage: "/insights",
        },
        CommandInfo {
            name: "/help",
            aliases: &["/commands"],
            description: "Show this help message",
            usage: "/help",
        },
    ]
}

/// The command of a chat text: its token (lower case, with the slash, without the `@bot_name`
/// that a group client adds) and the trimmed arguments. None for an ordinary text. A text that
/// begins with a path (`/home/x look`) and a lone `/` are ordinary texts too.
pub(crate) fn split_command(text: &str) -> Option<(String, &str)> {
    let text = text.trim();
    if !text.starts_with('/') {
        return None;
    }
    let (token, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let token = token.split('@').next().unwrap_or(token).to_lowercase();
    if token.len() == 1 || token[1..].contains('/') {
        return None;
    }
    Some((token, args.trim()))
}

/// Parse and dispatch a gateway slash command.
pub fn handle_command(input: &str) -> GatewayCommandResult {
    let Some((cmd, args)) = split_command(input) else {
        return GatewayCommandResult::Unknown(format!("Not a command: {}", input.trim()));
    };

    if let Some(lock) = SLASH_EXTENSIONS.get() {
        for ext in lock.read().expect("slash extensions poisoned").iter() {
            if let Some(res) = ext.try_dispatch(cmd.as_str(), args) {
                return res;
            }
        }
    }

    // A built-in command always wins: the chat commands only answer what it does not know.
    let result = dispatch_builtin_command(cmd.as_str(), args);
    if matches!(result, GatewayCommandResult::Unknown(_)) && is_chat_command(&cmd) {
        return GatewayCommandResult::Chat {
            command: cmd,
            args: args.to_string(),
        };
    }
    result
}

fn dispatch_builtin_command(cmd: &str, args: &str) -> GatewayCommandResult {
    match cmd {
        "/new" => GatewayCommandResult::NewSession {
            topic: args.to_string(),
        },
        "/reset" | "/clear" => GatewayCommandResult::ResetSession("🔄 Session reset.".to_string()),
        "/model" => {
            if args.is_empty() {
                GatewayCommandResult::ShowModel
            } else {
                GatewayCommandResult::SwitchModel {
                    model: args.to_string(),
                    reply: format!("🔀 Model switched to: {}", args),
                }
            }
        }
        "/personality" | "/persona" => {
            if args.is_empty() {
                GatewayCommandResult::Reply("Use /personality <name> to switch.".to_string())
            } else {
                GatewayCommandResult::SwitchPersonality {
                    name: args.to_string(),
                    reply: format!("🎭 Personality switched to: {}", args),
                }
            }
        }
        "/retry" => GatewayCommandResult::Retry,
        "/undo" => GatewayCommandResult::Undo,
        "/redo" => GatewayCommandResult::Redo,
        "/approve" => {
            if args.is_empty() {
                GatewayCommandResult::AnswerApproval(true)
            } else {
                GatewayCommandResult::ApproveUser {
                    user_id: args.to_string(),
                }
            }
        }
        "/deny" => {
            if args.is_empty() {
                GatewayCommandResult::AnswerApproval(false)
            } else {
                GatewayCommandResult::DenyUser {
                    user_id: args.to_string(),
                }
            }
        }
        // The program that runs the agent writes the summary (`ChatCommands`).
        "/compress" => GatewayCommandResult::Chat {
            command: cmd.to_string(),
            args: args.to_string(),
        },
        "/usage" | "/cost" => {
            GatewayCommandResult::ShowUsage("Usage statistics will be shown.".to_string())
        }
        "/stop" | "/cancel" | "/quit" | "/exit" => {
            GatewayCommandResult::StopAgent(STOPPED_REPLY.to_string())
        }
        "/steer" => {
            if args.is_empty() {
                GatewayCommandResult::Reply("Usage: /steer <prompt>".to_string())
            } else {
                GatewayCommandResult::Steer {
                    text: args.to_string(),
                }
            }
        }
        "/background" | "/bg" => {
            if args.is_empty() {
                GatewayCommandResult::Reply("Usage: /background <prompt>".to_string())
            } else {
                GatewayCommandResult::BackgroundTask {
                    prompt: args.to_string(),
                }
            }
        }
        "/btw" => {
            if args.is_empty() {
                GatewayCommandResult::Reply("Usage: /btw <prompt>".to_string())
            } else {
                GatewayCommandResult::BtwTask {
                    prompt: args.to_string(),
                }
            }
        }
        "/reasoning" | "/think" => {
            GatewayCommandResult::ToggleReasoning("🧠 Reasoning display toggled.".to_string())
        }
        "/verbose" => GatewayCommandResult::ToggleVerbose("📝 Verbose mode toggled.".to_string()),
        "/yolo" => GatewayCommandResult::ToggleYolo(
            "🤠 YOLO mode toggled. Auto-approving all actions.".to_string(),
        ),
        "/sethome" => {
            if args.is_empty() {
                GatewayCommandResult::SetHomeChat
            } else {
                GatewayCommandResult::SetHome {
                    path: args.to_string(),
                    reply: format!("🏠 Home directory set to: {}", args),
                }
            }
        }
        "/status" => {
            GatewayCommandResult::ShowStatus("Status information will be shown.".to_string())
        }
        "/reload_mcp" | "/mcp_reload" => GatewayCommandResult::ReloadMcp,
        "/provider" => {
            if args.is_empty() {
                GatewayCommandResult::Reply(
                    "Current provider shown in status. Use /provider <name> to switch.".to_string(),
                )
            } else {
                GatewayCommandResult::SwitchProvider {
                    provider: args.to_string(),
                    reply: format!("🔌 Provider switched to: {}", args),
                }
            }
        }
        "/profile" => {
            if args.is_empty() {
                GatewayCommandResult::Reply(
                    "Current profile shown in status. Use /profile <name> to switch.".to_string(),
                )
            } else {
                GatewayCommandResult::SwitchProfile {
                    profile: args.to_string(),
                    reply: format!("👤 Profile switched to: {}", args),
                }
            }
        }
        "/branch" => {
            if args.is_empty() {
                GatewayCommandResult::SwitchBranch { branch: None }
            } else {
                GatewayCommandResult::SwitchBranch {
                    branch: Some(args.to_string()),
                }
            }
        }
        "/rollback" => {
            let mut words = args.split_whitespace();
            if words.next() == Some("files") {
                let turns = words.next().and_then(|n| n.parse().ok()).unwrap_or(1);
                GatewayCommandResult::RollbackFiles { turns }
            } else if args.is_empty() {
                GatewayCommandResult::Rollback { steps: 2 }
            } else {
                let parsed = args.parse::<usize>().unwrap_or(2).max(1);
                GatewayCommandResult::Rollback { steps: parsed }
            }
        }
        "/update" => GatewayCommandResult::CheckUpdate,
        "/tools" => {
            let tokens: Vec<&str> = args.split_whitespace().collect();
            match tokens.as_slice() {
                [] => GatewayCommandResult::ListTools { filter: None },
                ["list", rest @ ..] => GatewayCommandResult::ListTools {
                    filter: if rest.is_empty() {
                        None
                    } else {
                        Some(rest.join(" "))
                    },
                },
                ["enable", rest @ ..] if !rest.is_empty() => GatewayCommandResult::EnableTool {
                    name: rest.join(" "),
                },
                ["disable", rest @ ..] if !rest.is_empty() => GatewayCommandResult::DisableTool {
                    name: rest.join(" "),
                },
                ["enable"] | ["disable"] => GatewayCommandResult::Reply(
                    "Usage: /tools [list] [filter] | /tools enable <name> | /tools disable <name>"
                        .to_string(),
                ),
                [only] => GatewayCommandResult::ListTools {
                    filter: Some((*only).to_string()),
                },
                _ => GatewayCommandResult::Reply(
                    "Usage: /tools [list] [filter] | /tools enable <name> | /tools disable <name>"
                        .to_string(),
                ),
            }
        }
        "/sessions" => {
            if args.is_empty() {
                GatewayCommandResult::ListSessions
            } else {
                GatewayCommandResult::SwitchSession {
                    session_id: args.to_string(),
                }
            }
        }
        "/budget" => {
            if args.is_empty() {
                GatewayCommandResult::ShowBudget { new_budget: None }
            } else {
                match args.trim().parse::<f64>() {
                    Ok(v) if v.is_finite() && v >= 0.0 => GatewayCommandResult::ShowBudget {
                        new_budget: Some(v),
                    },
                    _ => GatewayCommandResult::Reply(
                        "Usage: /budget [amount] — amount must be a non-negative number."
                            .to_string(),
                    ),
                }
            }
        }
        "/insights" => GatewayCommandResult::ShowInsights(
            "📌 Conversation insights will be shown here.".to_string(),
        ),
        "/help" | "/commands" => GatewayCommandResult::ShowHelp(build_help_text()),
        _ => GatewayCommandResult::Unknown(format!(
            "Unknown command: {}. Type /help for available commands.",
            cmd
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static SLASH_EXT_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn slash_extension_dispatches_before_builtin_and_merges_help() {
        let _g = SLASH_EXT_TEST_LOCK
            .lock()
            .expect("slash ext test lock poisoned");
        struct E;
        impl SlashCommandExtension for E {
            fn try_dispatch(&self, cmd: &str, args: &str) -> Option<GatewayCommandResult> {
                if cmd == "/__hermes_ext_ping__" {
                    Some(GatewayCommandResult::Reply(format!("pong:{args}")))
                } else {
                    None
                }
            }

            fn extension_help_entries(&self) -> Vec<ExtensionCommandInfo> {
                vec![ExtensionCommandInfo {
                    usage: "/__hermes_ext_ping__".into(),
                    description: "test extension".into(),
                }]
            }
        }
        register_slash_command_extension(Arc::new(E));

        match handle_command("/__hermes_ext_ping__ hi") {
            GatewayCommandResult::Reply(s) => assert_eq!(s, "pong:hi"),
            other => panic!("expected Reply, got {:?}", other),
        }
        match handle_command("/new") {
            GatewayCommandResult::NewSession { .. } => {}
            other => panic!("expected builtin NewSession, got {:?}", other),
        }
        match handle_command("/help") {
            GatewayCommandResult::ShowHelp(h) => {
                assert!(h.contains("/__hermes_ext_ping__"));
                assert!(h.contains("test extension"));
            }
            other => panic!("expected ShowHelp, got {:?}", other),
        }
    }

    #[test]
    fn test_new_command() {
        match handle_command("/new Trip plans") {
            GatewayCommandResult::NewSession { topic } => assert_eq!(topic, "Trip plans"),
            other => panic!("Expected NewSession, got {:?}", other),
        }
    }

    #[test]
    fn test_model_switch() {
        match handle_command("/model gpt-4o") {
            GatewayCommandResult::SwitchModel { model, .. } => {
                assert_eq!(model, "gpt-4o");
            }
            other => panic!("Expected SwitchModel, got {:?}", other),
        }
    }

    #[test]
    fn test_help_command() {
        match handle_command("/help") {
            GatewayCommandResult::ShowHelp(text) => {
                assert!(text.contains("Available Commands"));
            }
            other => panic!("Expected ShowHelp, got {:?}", other),
        }
    }

    #[test]
    fn test_unknown_command() {
        match handle_command("/xyz123") {
            GatewayCommandResult::Unknown(_) => {}
            other => panic!("Expected Unknown, got {:?}", other),
        }
    }

    #[test]
    fn split_command_reads_the_command_in_one_way() {
        let table: [(&str, Option<(&str, &str)>); 14] = [
            ("/stop", Some(("/stop", ""))),
            ("/Stop@my_bot now", Some(("/stop", "now"))),
            ("/home/x look", None),
            ("/", None),
            ("/@my_bot", None),
            ("text", None),
            ("", None),
            ("/steer a\nb", Some(("/steer", "a\nb"))),
            ("/steer\na b", Some(("/steer", "a b"))),
            ("  /new  ", Some(("/new", ""))),
            ("  /MODEL \t gpt-4o  ", Some(("/model", "gpt-4o"))),
            ("/model@my_bot gpt-4o", Some(("/model", "gpt-4o"))),
            ("/a/b", None),
            ("hello /stop", None),
        ];
        for (text, want) in table {
            let got = split_command(text);
            assert_eq!(
                got.as_ref().map(|(token, args)| (token.as_str(), *args)),
                want,
                "{text:?}"
            );
        }
    }

    #[test]
    fn command_with_the_name_of_the_bot_and_a_line_break_runs() {
        match handle_command("/Stop@my_bot") {
            GatewayCommandResult::StopAgent(_) => {}
            other => panic!("Expected StopAgent, got {:?}", other),
        }
        match handle_command("/steer\nuse rg") {
            GatewayCommandResult::Steer { text } => assert_eq!(text, "use rg"),
            other => panic!("Expected Steer, got {:?}", other),
        }
        match handle_command("/stpo@my_bot") {
            GatewayCommandResult::Unknown(text) => {
                assert!(text.starts_with("Unknown command: /stpo."))
            }
            other => panic!("Expected Unknown, got {:?}", other),
        }
        match handle_command("/home/x look") {
            GatewayCommandResult::Unknown(text) => assert_eq!(text, "Not a command: /home/x look"),
            other => panic!("Expected Unknown, got {:?}", other),
        }
    }

    #[test]
    fn test_background_without_args() {
        match handle_command("/background") {
            GatewayCommandResult::Reply(msg) => {
                assert!(msg.contains("Usage"));
            }
            other => panic!("Expected Reply, got {:?}", other),
        }
    }

    #[test]
    fn test_background_with_args() {
        match handle_command("/background check disk space") {
            GatewayCommandResult::BackgroundTask { prompt } => {
                assert_eq!(prompt, "check disk space");
            }
            other => panic!("Expected BackgroundTask, got {:?}", other),
        }
    }

    #[test]
    fn test_case_insensitive() {
        match handle_command("/NEW") {
            GatewayCommandResult::NewSession { .. } => {}
            other => panic!("Expected NewSession, got {:?}", other),
        }
    }

    #[test]
    fn test_alias_commands() {
        match handle_command("/clear") {
            GatewayCommandResult::ResetSession(_) => {}
            other => panic!("Expected ResetSession for /clear, got {:?}", other),
        }
        match handle_command("/cancel") {
            GatewayCommandResult::StopAgent(_) => {}
            other => panic!("Expected StopAgent for /cancel, got {:?}", other),
        }
    }

    #[test]
    fn test_admin_commands() {
        match handle_command("/approve alice") {
            GatewayCommandResult::ApproveUser { user_id } => assert_eq!(user_id, "alice"),
            other => panic!("Expected ApproveUser, got {:?}", other),
        }
        match handle_command("/deny bob") {
            GatewayCommandResult::DenyUser { user_id } => assert_eq!(user_id, "bob"),
            other => panic!("Expected DenyUser, got {:?}", other),
        }
        // Without a user id they answer the waiting command; /sethome takes this chat.
        for (text, allow) in [("/approve", true), ("/deny", false)] {
            assert!(matches!(
                handle_command(text),
                GatewayCommandResult::AnswerApproval(answer) if answer == allow
            ));
        }
        assert!(matches!(
            handle_command("/sethome"),
            GatewayCommandResult::SetHomeChat
        ));
    }

    #[test]
    fn test_profile_provider_and_rollback_commands() {
        match handle_command("/provider openai") {
            GatewayCommandResult::SwitchProvider { provider, .. } => assert_eq!(provider, "openai"),
            other => panic!("Expected SwitchProvider, got {:?}", other),
        }
        match handle_command("/profile prod") {
            GatewayCommandResult::SwitchProfile { profile, .. } => assert_eq!(profile, "prod"),
            other => panic!("Expected SwitchProfile, got {:?}", other),
        }
        match handle_command("/rollback 5") {
            GatewayCommandResult::Rollback { steps } => assert_eq!(steps, 5),
            other => panic!("Expected Rollback, got {:?}", other),
        }
    }

    #[test]
    fn test_tools_list_enable_disable() {
        match handle_command("/tools") {
            GatewayCommandResult::ListTools { filter } => assert!(filter.is_none()),
            other => panic!("Expected ListTools, got {:?}", other),
        }
        match handle_command("/tools list") {
            GatewayCommandResult::ListTools { filter } => assert!(filter.is_none()),
            other => panic!("Expected ListTools, got {:?}", other),
        }
        match handle_command("/tools list grep") {
            GatewayCommandResult::ListTools { filter } => {
                assert_eq!(filter.as_deref(), Some("grep"))
            }
            other => panic!("Expected ListTools with filter, got {:?}", other),
        }
        match handle_command("/tools enable fs_read") {
            GatewayCommandResult::EnableTool { name } => assert_eq!(name, "fs_read"),
            other => panic!("Expected EnableTool, got {:?}", other),
        }
        match handle_command("/tools disable shell") {
            GatewayCommandResult::DisableTool { name } => assert_eq!(name, "shell"),
            other => panic!("Expected DisableTool, got {:?}", other),
        }
        match handle_command("/tools enable") {
            GatewayCommandResult::Reply(msg) => assert!(msg.contains("Usage")),
            other => panic!("Expected Reply for bare enable, got {:?}", other),
        }
        match handle_command("/tools my_filter") {
            GatewayCommandResult::ListTools { filter } => {
                assert_eq!(filter.as_deref(), Some("my_filter"))
            }
            other => panic!("Expected ListTools with shorthand filter, got {:?}", other),
        }
    }

    #[test]
    fn test_sessions_and_budget_and_insights() {
        match handle_command("/sessions") {
            GatewayCommandResult::ListSessions => {}
            other => panic!("Expected ListSessions, got {:?}", other),
        }
        match handle_command("/sessions abc-123") {
            GatewayCommandResult::SwitchSession { session_id } => assert_eq!(session_id, "abc-123"),
            other => panic!("Expected SwitchSession, got {:?}", other),
        }
        match handle_command("/sessions multi word id") {
            GatewayCommandResult::SwitchSession { session_id } => {
                assert_eq!(session_id, "multi word id")
            }
            other => panic!("Expected SwitchSession, got {:?}", other),
        }
        match handle_command("/budget") {
            GatewayCommandResult::ShowBudget { new_budget } => assert!(new_budget.is_none()),
            other => panic!("Expected ShowBudget (show), got {:?}", other),
        }
        match handle_command("/budget 12.5") {
            GatewayCommandResult::ShowBudget { new_budget } => assert_eq!(new_budget, Some(12.5)),
            other => panic!("Expected ShowBudget (set), got {:?}", other),
        }
        match handle_command("/budget -1") {
            GatewayCommandResult::Reply(msg) => assert!(msg.contains("Usage")),
            other => panic!("Expected Reply for invalid budget, got {:?}", other),
        }
        match handle_command("/budget nan") {
            GatewayCommandResult::Reply(msg) => assert!(msg.contains("Usage")),
            other => panic!("Expected Reply for invalid budget, got {:?}", other),
        }
        match handle_command("/insights") {
            GatewayCommandResult::ShowInsights(s) => assert!(!s.is_empty()),
            other => panic!("Expected ShowInsights, got {:?}", other),
        }
    }

    #[test]
    fn steer_takes_its_text_and_the_help_lists_it_with_the_new_stop_text() {
        match handle_command("/steer  use rg instead ") {
            GatewayCommandResult::Steer { text } => assert_eq!(text, "use rg instead"),
            other => panic!("Expected Steer, got {:?}", other),
        }
        match handle_command("/steer") {
            GatewayCommandResult::Reply(text) => assert_eq!(text, "Usage: /steer <prompt>"),
            other => panic!("Expected the usage line, got {:?}", other),
        }
        match handle_command("/help") {
            GatewayCommandResult::ShowHelp(help) => {
                assert!(
                    help.contains("`/steer <prompt>` — Correct the running turn"),
                    "{help}"
                );
                assert!(
                    help.contains("`/stop` — Stop the running turn at once"),
                    "{help}"
                );
            }
            other => panic!("Expected ShowHelp, got {:?}", other),
        }
    }

    #[test]
    fn a_chat_command_answers_only_what_no_built_in_command_knows() {
        let row = |usage: &str, description: &str| ExtensionCommandInfo {
            usage: usage.into(),
            description: description.into(),
        };
        register_chat_command_rows(vec![
            row("/probe_rows [x]", "a row of the probe"),
            row(
                "/status",
                "a chat row must not win over the built-in /status",
            ),
        ]);
        // The same row again replaces the first one: no double entry.
        register_chat_command_rows(vec![row("/probe_rows [x]", "a row of the probe")]);

        match handle_command("/Probe_Rows@my_bot  a b") {
            GatewayCommandResult::Chat { command, args } => {
                assert_eq!((command.as_str(), args.as_str()), ("/probe_rows", "a b"))
            }
            other => panic!("Expected Chat, got {:?}", other),
        }
        match handle_command("/status") {
            GatewayCommandResult::ShowStatus(_) => {}
            other => panic!("the built-in command wins, got {:?}", other),
        }
        match handle_command("/not_in_any_row") {
            GatewayCommandResult::Unknown(_) => {}
            other => panic!("Expected Unknown, got {:?}", other),
        }
        let rows = extension_commands();
        assert_eq!(
            rows.iter()
                .filter(|row| row.usage == "/probe_rows [x]")
                .count(),
            1,
            "{rows:?}"
        );
        match handle_command("/help") {
            GatewayCommandResult::ShowHelp(help) => {
                assert!(
                    help.contains("`/probe_rows [x]` — a row of the probe"),
                    "{help}"
                )
            }
            other => panic!("Expected ShowHelp, got {:?}", other),
        }
    }

    #[test]
    fn clear_is_an_entry_of_its_own_and_redo_is_known() {
        let all = all_commands();
        let clear = all
            .iter()
            .find(|info| info.name == "/clear")
            .expect("/clear has its own entry, the Telegram menu lists names only");
        assert_eq!(clear.usage, "/clear");
        let reset = all.iter().find(|info| info.name == "/reset").unwrap();
        assert!(!reset.aliases.contains(&"/clear"));
        assert!(all.iter().any(|info| info.name == "/redo"));
        match handle_command("/clear") {
            GatewayCommandResult::ResetSession(_) => {}
            other => panic!("Expected ResetSession, got {:?}", other),
        }
        match handle_command("/redo") {
            GatewayCommandResult::Redo => {}
            other => panic!("Expected Redo, got {:?}", other),
        }
    }
}
