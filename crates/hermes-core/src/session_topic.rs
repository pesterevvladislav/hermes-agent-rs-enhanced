//! The Telegram topic of the chat session that an agent works for.
//!
//! An agent writes to Telegram only in the topic of its session, never in the root of a private
//! chat. Its tools read the topic here, and its child processes (`hermes-rs send`) get it in
//! [`SESSION_TOPIC_ENV`].

use std::future::Future;

/// `telegram:CHAT:THREAD`. Empty: the agent works for a Telegram chat without a topic. Not set:
/// no Telegram session, for example the shell of the user.
pub const SESSION_TOPIC_ENV: &str = "HERMES_RS_SESSION_TOPIC";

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

    #[test]
    fn only_a_chat_with_a_thread_has_a_topic() {
        assert_eq!(topic_of_chat("42:7"), "telegram:42:7");
        assert_eq!(topic_of_chat("42"), "");
    }
}
