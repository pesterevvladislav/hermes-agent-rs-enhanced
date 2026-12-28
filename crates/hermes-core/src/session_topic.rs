//! The Telegram topic of the chat session that an agent works for.
//!
//! An agent writes to Telegram only in the topic of its session, never in the root of a private
//! chat. Its tools read the topic here, and its child processes (`hermes-rs send`) get it in
//! [`SESSION_TOPIC_ENV`].

use std::future::Future;
use std::path::PathBuf;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// `telegram:CHAT:THREAD`. Empty: the agent works for a Telegram chat without a topic. Not set:
/// no Telegram session, for example the shell of the user.
pub const SESSION_TOPIC_ENV: &str = "HERMES_RS_SESSION_TOPIC";

/// The chat whose agent runs a command: the JSON of [`SessionChat`]. Not set: no agent.
pub const SESSION_CHAT_ENV: &str = "HERMES_RS_SESSION_CHAT";

/// Between the id of a chat and the id of its sub-agent in a session id.
const CHILD_SEPARATOR: &str = "::";

/// Starts the session id of the background review of a chat.
pub const REVIEW_PREFIX: &str = "review-";

/// The chat whose agent runs a command. `hermes-rs send` learns here who writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionChat {
    /// The session of the call. A sub-agent has `<chat>::<sub-agent>`.
    pub session: String,
    /// The home of the profile. `None`: the default home.
    #[serde(default)]
    pub home: Option<PathBuf>,
    /// The work folder of the chat, not of the command.
    pub cwd: PathBuf,
    /// The chat is in Telegram: the gateway serves it, no terminal.
    #[serde(default)]
    pub telegram: bool,
    /// Set when the command cannot write files: it prints what it would save after this key, and
    /// the agent process saves it. The text of a file cannot hold the key of a running process.
    #[serde(default)]
    pub note_key: Option<String>,
}

impl SessionChat {
    /// The chat of the running tool call.
    pub fn current() -> Option<Self> {
        static NOTE_KEY: OnceLock<String> = OnceLock::new();
        Some(Self {
            session: crate::session_scope::current_session()?,
            home: std::env::var_os("HERMES_HOME").map(PathBuf::from),
            cwd: std::env::current_dir().ok()?,
            telegram: current_session_topic().is_some(),
            note_key: crate::read_only::commands_are_read_only().then(|| {
                NOTE_KEY
                    .get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
                    .clone()
            }),
        })
    }

    /// The chat of the agent that started this process.
    pub fn from_env() -> Option<Self> {
        serde_json::from_str(&std::env::var(SESSION_CHAT_ENV).ok()?).ok()
    }

    /// The id of the chat. A sub-agent and the background review work for this chat.
    pub fn chat_id(&self) -> &str {
        chat_of_session(&self.session)
    }

    /// The id of the sub-agent that makes the call.
    pub fn child_id(&self) -> Option<&str> {
        self.session
            .rsplit_once(CHILD_SEPARATOR)
            .map(|(_, child)| child)
    }
}

/// The chat that a session works for: a sub-agent is `chat::child`, the background review is
/// `review-chat`. The session of the chat itself comes back unchanged.
pub fn chat_of_session(session: &str) -> &str {
    let chat = session
        .split_once(CHILD_SEPARATOR)
        .map_or(session, |(chat, _)| chat);
    chat.strip_prefix(REVIEW_PREFIX).unwrap_or(chat)
}

tokio::task_local! {
    /// Set by the agent loop around each tool call; the values are those of the variable.
    static SESSION_TOPIC: String;
}

/// The value of [`SESSION_TOPIC_ENV`] for a session in the Telegram chat `CHAT[:THREAD]`.
pub fn topic_of_chat(chat_id: &str) -> String {
    if chat_id.contains(':') {
        format!("telegram:{chat_id}")
    } else {
        String::new()
    }
}

/// The topic of the running tool call, or `None` outside a Telegram session.
pub fn current_session_topic() -> Option<String> {
    SESSION_TOPIC.try_with(Clone::clone).ok()
}

/// Run `future` with `topic` in scope; without a topic it runs as it is.
pub async fn scope_session_topic<F: Future>(topic: Option<String>, future: F) -> F::Output {
    match topic {
        Some(topic) => SESSION_TOPIC.scope(topic, future).await,
        None => future.await,
    }
}

/// Where a send to the Telegram chat `to` (`CHAT[:THREAD]`) goes when the sender works for the
/// session `topic`. The root of the chat of the session means its topic. The root of any other
/// private chat is refused: the error tells the rule.
pub fn send_address(to: &str, topic: Option<&str>) -> Result<String, String> {
    let to = to.trim();
    let Some(topic) = topic else {
        return Ok(to.to_string());
    };
    let topic = topic.trim().strip_prefix("telegram:").unwrap_or_default();
    if topic.split_once(':').is_some_and(|(chat, _)| chat == to) {
        return Ok(topic.to_string());
    }
    // The id of a group is negative, a channel can have a name.
    if to.parse::<i64>().is_ok_and(|id| id > 0) {
        return Err(format!(
            "telegram:{to} is the root of a private chat: an agent sends only to the topic of its session. The final answer reaches the chat without a send."
        ));
    }
    Ok(to.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_send_of_an_agent_never_goes_to_the_root_of_a_private_chat() {
        let topic = Some("telegram:42:7");
        // The root of the chat of the session means its topic.
        assert_eq!(send_address("42", topic).unwrap(), "42:7");
        // Another private chat, or a session without a topic: refused.
        assert!(send_address("43", topic)
            .unwrap_err()
            .contains("telegram:43"));
        assert!(send_address("42", Some("")).is_err());
        // A named topic, a group and a channel stay as they are.
        assert_eq!(send_address("42:9", topic).unwrap(), "42:9");
        assert_eq!(send_address("-1001", Some("")).unwrap(), "-1001");
        assert_eq!(send_address("@news", topic).unwrap(), "@news");
    }

    #[test]
    fn the_shell_of_the_user_sends_where_it_wants() {
        assert_eq!(send_address("42", None).unwrap(), "42");
    }

    #[tokio::test]
    async fn a_command_of_a_sub_agent_names_its_chat() {
        assert_eq!(SessionChat::current(), None);
        let seen = crate::session_scope::SESSION
            .scope("chat-1::subagent-2".into(), async {
                SessionChat::current().unwrap()
            })
            .await;
        assert_eq!(seen.chat_id(), "chat-1");
        assert_eq!(seen.child_id(), Some("subagent-2"));
        assert_eq!(seen.note_key, None);
        assert!(!seen.telegram);
        assert_eq!(seen.cwd, std::env::current_dir().unwrap());

        let planning = crate::read_only::READ_ONLY_COMMANDS
            .scope(
                true,
                crate::session_scope::SESSION.scope("review-chat-1".into(), async {
                    SessionChat::current().unwrap()
                }),
            )
            .await;
        assert_eq!(planning.chat_id(), "chat-1");
        assert_eq!(planning.child_id(), None);
        assert!(planning.note_key.is_some_and(|key| key.len() == 32));
    }

    #[test]
    fn only_a_chat_with_a_thread_has_a_topic() {
        assert_eq!(topic_of_chat("42:7"), "telegram:42:7");
        assert_eq!(topic_of_chat("42"), "");
    }
}
