//! The chat of the turn that runs now, so that the confirmation card of a
//! dangerous command goes to the user who started the turn.
//!
//! A spawned task inherits no task-locals. The agent loop runs every tool in a
//! task of its own, so it reads the chat before the spawn and scopes it again
//! inside the task, the same way as the cancel token of the batch.

use std::future::Future;

/// Where the running turn came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalChat {
    pub platform: String,
    pub chat_id: String,
    pub session_key: String,
}

tokio::task_local! {
    /// Set around a turn of a chat. A turn without a chat (the CLI, a sub-agent,
    /// a scheduled job) leaves it unset: nobody can be asked there.
    pub static APPROVAL_CHAT: ApprovalChat;
}

/// The chat of the running turn, or `None` outside any turn of a chat.
pub fn current_approval_chat() -> Option<ApprovalChat> {
    APPROVAL_CHAT.try_with(Clone::clone).ok()
}

/// Run `future` with `chat` in scope; without a chat it runs as it is.
pub async fn scope_approval_chat<F: Future>(chat: Option<ApprovalChat>, future: F) -> F::Output {
    match chat {
        Some(chat) => APPROVAL_CHAT.scope(chat, future).await,
        None => future.await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(id: &str) -> ApprovalChat {
        ApprovalChat {
            platform: "telegram".into(),
            chat_id: id.into(),
            session_key: format!("key-{id}"),
        }
    }

    #[test]
    fn outside_a_turn_of_a_chat_there_is_no_chat() {
        assert_eq!(current_approval_chat(), None);
    }

    #[tokio::test]
    async fn a_scoped_chat_is_seen_inside_and_gone_after() {
        let seen = scope_approval_chat(Some(chat("42")), async { current_approval_chat() }).await;
        assert_eq!(seen, Some(chat("42")));
        assert_eq!(current_approval_chat(), None);
    }

    #[tokio::test]
    async fn without_a_chat_nothing_is_scoped() {
        let seen = scope_approval_chat(None, async { current_approval_chat() }).await;
        assert_eq!(seen, None);
    }

    #[tokio::test]
    async fn a_spawned_task_has_no_chat_until_it_is_scoped_again() {
        let carried = APPROVAL_CHAT
            .scope(chat("42"), async {
                let chat = current_approval_chat();
                let bare = tokio::spawn(async { current_approval_chat() });
                let scoped =
                    tokio::spawn(scope_approval_chat(chat, async { current_approval_chat() }));
                (bare.await.unwrap(), scoped.await.unwrap())
            })
            .await;
        assert_eq!(carried, (None, Some(chat("42"))));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_chat_is_visible_in_a_nested_block_on() {
        let seen = scope_approval_chat(Some(chat("42")), async {
            // The shape of the tool registry: sync handler, nested block_on.
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async { current_approval_chat() })
            })
        })
        .await;
        assert_eq!(seen, Some(chat("42")));
    }
}
