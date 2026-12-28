//! A Telegram topic that belongs to a chat of a terminal: the bot reads the topic, the terminal
//! owns the chat. The bot puts the message into the topic store and starts no chat of its own.

use std::path::Path;

use hermes_core::AgentError;
use hermes_tools::topic_store::{self, TopicMessage, TopicStore};
use tracing::warn;

use crate::gateway::IncomingMessage;
use crate::turn_control::{classify_busy, BusyInput};

/// The answer to a command that only the terminal can run.
pub(crate) const TERMINAL_ONLY: &str =
    "This topic belongs to a terminal chat. Only /stop and /steer work here: run other commands in the terminal.";
/// The answer to a message without a text, such as a photo or a voice message.
pub(crate) const TEXT_ONLY: &str = "Only a text reaches the terminal chat of this topic.";
/// The answer when the message could not be saved.
pub(crate) const NOT_SAVED: &str =
    "The message did not reach the terminal chat of this topic. Send it again.";

/// What the bot does with a message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ForTerminal {
    /// The topic belongs to no terminal chat: the bot handles the message itself.
    No,
    /// The terminal chat gets the message.
    Stored,
    /// The terminal chat does not get the message: the bot says why.
    Refused(&'static str),
}

/// Give `msg` to the terminal chat that owns its topic. `home` is the home of the bot.
/// `allowed`: the sender may talk to the bot. A message of another person reaches no chat.
pub(crate) fn hand_to_terminal(home: &Path, msg: &IncomingMessage, allowed: bool) -> ForTerminal {
    if !allowed || msg.platform != "telegram" || !topic_store::is_private_topic(&msg.chat_id) {
        return ForTerminal::No;
    }
    match stored(home, msg) {
        Ok(verdict) => verdict,
        // The owner of the topic is not known: a chat of the bot here would do the request of
        // the terminal chat in another folder.
        Err(error) => {
            warn!(chat_id = %msg.chat_id, %error, "a message of a private topic is not saved");
            ForTerminal::Refused(NOT_SAVED)
        }
    }
}

fn stored(home: &Path, msg: &IncomingMessage) -> Result<ForTerminal, AgentError> {
    let store = TopicStore::open(home)?;
    if !store
        .owner(&msg.chat_id)?
        .is_some_and(|owner| !owner.session_id.is_empty())
    {
        return Ok(ForTerminal::No);
    }
    match classify_busy(&msg.text) {
        BusyInput::Text if msg.text.trim().is_empty() => {
            return Ok(ForTerminal::Refused(TEXT_ONLY))
        }
        BusyInput::Text | BusyInput::Steer(_) => {}
        // `/exit` and `/quit` stop a turn of the bot, but they close a terminal.
        BusyInput::Stop if msg.text.trim_start().to_lowercase().starts_with("/stop") => {}
        BusyInput::Stop | BusyInput::Reset | BusyInput::Now | BusyInput::Wait(_) => {
            return Ok(ForTerminal::Refused(TERMINAL_ONLY))
        }
    }
    let number = |id: &Option<String>| id.as_deref().and_then(|id| id.parse::<i64>().ok());
    let reply_to = number(&msg.reply_to_message_id);
    let child_id = match reply_to {
        Some(id) => store.child_of(&msg.chat_id, id)?,
        None => None,
    };
    // False is a repeated update: the chat has the message already.
    store.add(&TopicMessage {
        address: msg.chat_id.clone(),
        incoming: true,
        author: msg.user_id.clone(),
        child_id,
        message_id: number(&msg.message_id),
        reply_to,
        text: msg.text.clone(),
        ..Default::default()
    })?;
    Ok(ForTerminal::Stored)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(chat: &str, id: &str, text: &str) -> IncomingMessage {
        IncomingMessage {
            platform: "telegram".into(),
            chat_id: chat.into(),
            user_id: "42".into(),
            text: text.into(),
            message_id: Some(id.into()),
            is_dm: true,
            reply_to_message_id: None,
        }
    }

    #[test]
    fn a_message_of_a_terminal_topic_goes_to_the_store_and_each_chat_gets_its_own() {
        let home = tempfile::tempdir().unwrap();
        let store = TopicStore::open(home.path()).unwrap();
        let cwd = Path::new("/work");
        store.claim("42:7", "a", home.path(), cwd).unwrap();
        store.claim("42:8", "b", home.path(), cwd).unwrap();
        store.claim_for_gateway("42:9").unwrap();
        let hand = |msg: &IncomingMessage| hand_to_terminal(home.path(), msg, true);
        let texts = |chat: &str| -> Vec<String> {
            let taken = store.take(chat).unwrap();
            taken.into_iter().map(|message| message.text).collect()
        };

        // A person who may not talk to the bot puts nothing into the store.
        let stranger = message("42:7", "90", "run it");
        assert_eq!(
            hand_to_terminal(home.path(), &stranger, false),
            ForTerminal::No
        );
        assert!(texts("a").is_empty());

        assert_eq!(hand(&message("42:7", "1", "for a")), ForTerminal::Stored);
        assert_eq!(hand(&message("42:8", "2", "for b")), ForTerminal::Stored);
        // A repeated update is dropped: the chat gets the text one time.
        assert_eq!(hand(&message("42:7", "1", "for a")), ForTerminal::Stored);
        assert_eq!(hand(&message("42:7", "3", "/stop")), ForTerminal::Stored);
        assert_eq!(
            hand(&message("42:7", "4", "/steer use the other file")),
            ForTerminal::Stored
        );
        // A reply to a message of a sub-agent names that sub-agent.
        let sent = hermes_tools::topic_store::Sent {
            address: "42:7".into(),
            author: "coder".into(),
            message_ids: vec![50],
            text: "done".into(),
        };
        let child = hermes_core::session_topic::SessionChat {
            session: "a::subagent-1".into(),
            home: Some(home.path().to_path_buf()),
            cwd: cwd.to_path_buf(),
            telegram: false,
            note_key: None,
        };
        let _open = hermes_tools::topic_store::lock_chat(home.path(), "a").unwrap();
        assert!(store.record_sent(&child, &sent).unwrap());
        let mut reply = message("42:7", "5", "why?");
        reply.reply_to_message_id = Some("50".into());
        assert_eq!(hand(&reply), ForTerminal::Stored);
        let taken = store.take("a").unwrap();
        let got: Vec<_> = taken.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(got, ["for a", "/stop", "/steer use the other file", "why?"]);
        assert!(taken.iter().all(|m| m.incoming));
        assert_eq!(taken[0].message_id, Some(1));
        assert_eq!(taken[3].child_id.as_deref(), Some("subagent-1"));
        assert_eq!(taken[0].child_id, None);
        assert_eq!(texts("b"), ["for b"]);

        // A command of the terminal, and a message without a text, reach no chat.
        for text in ["/new", "/exit", "/model x", "/status", "/nosuchcommand"] {
            let refused = hand(&message("42:7", "6", text));
            assert_eq!(refused, ForTerminal::Refused(TERMINAL_ONLY), "{text}");
        }
        assert_eq!(
            hand(&message("42:7", "7", "  ")),
            ForTerminal::Refused(TEXT_ONLY)
        );
        assert!(texts("a").is_empty());

        // The bot serves these itself: its own topic, a topic without an owner, a group, a
        // chat without a topic, another platform.
        for chat in ["42:9", "42:10", "-100:7", "42"] {
            assert_eq!(hand(&message(chat, "8", "hi")), ForTerminal::No, "{chat}");
        }
        let mut other = message("42:7", "9", "hi");
        other.platform = "discord".into();
        assert_eq!(hand(&other), ForTerminal::No);
    }

    #[test]
    fn a_store_that_cannot_be_read_gives_the_message_to_no_chat() {
        let home = tempfile::tempdir().unwrap();
        TopicStore::open(home.path())
            .unwrap()
            .claim("42:7", "a", home.path(), Path::new("/work"))
            .unwrap();
        let file = home.path().join("telegram_topics.db");
        std::fs::remove_file(&file).unwrap();
        for extra in ["telegram_topics.db-wal", "telegram_topics.db-shm"] {
            let _ = std::fs::remove_file(home.path().join(extra));
        }
        std::fs::write(&file, "this is no database").unwrap();
        assert_eq!(
            hand_to_terminal(home.path(), &message("42:7", "1", "hi"), true),
            ForTerminal::Refused(NOT_SAVED)
        );
    }
}
