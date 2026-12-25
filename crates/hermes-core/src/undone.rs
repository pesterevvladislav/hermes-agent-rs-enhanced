//! What `/undo` took off a chat, kept for `/redo`. The CLI and the gateway share it.

use crate::types::Message;

/// The exchanges that `/undo` removed from one chat, the newest last.
#[derive(Debug, Default)]
pub struct UndoneExchanges {
    /// Per exchange: the session it came from, the history length after the undo, the
    /// removed messages.
    exchanges: Vec<(String, usize, Vec<Message>)>,
}

impl UndoneExchanges {
    /// Remember `removed`, which `/undo` cut from `session` so that `kept` messages stayed.
    pub fn push(&mut self, session: &str, kept: usize, removed: Vec<Message>) {
        self.exchanges.push((session.to_owned(), kept, removed));
    }

    /// The messages that `/redo` puts back on a history of `len` messages in `session`.
    /// The newest exchange is the one: it fits when it came from this session and the history
    /// is as long as it was after the undo. Anything else (the chat went on, or another
    /// session began) makes every kept exchange stale: they are forgotten, and None comes.
    pub fn take(&mut self, session: &str, len: usize) -> Option<Vec<Message>> {
        match self.exchanges.pop() {
            Some((from, kept, removed)) if from == session && kept == len => Some(removed),
            _ => {
                self.exchanges.clear();
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> Vec<Message> {
        vec![Message::user("q"), Message::assistant("a")]
    }

    #[test]
    fn the_newest_exchange_comes_back_when_the_history_is_as_long_as_after_the_undo() {
        let mut undone = UndoneExchanges::default();
        undone.push("s1", 2, pair());
        let back = undone.take("s1", 2).expect("the exchange fits");
        assert_eq!(back.len(), 2);
        assert!(undone.take("s1", 2).is_none());
    }

    #[test]
    fn two_undos_come_back_newest_first() {
        let mut undone = UndoneExchanges::default();
        undone.push("s1", 2, vec![Message::user("second")]);
        undone.push("s1", 1, vec![Message::user("third")]);
        let third = undone.take("s1", 1).unwrap();
        assert_eq!(third[0].content.as_deref(), Some("third"));
        let second = undone.take("s1", 2).unwrap();
        assert_eq!(second[0].content.as_deref(), Some("second"));
    }

    #[test]
    fn a_chat_that_went_on_forgets_every_exchange() {
        let mut undone = UndoneExchanges::default();
        undone.push("s1", 2, pair());
        undone.push("s1", 0, pair());
        assert!(undone.take("s1", 4).is_none());
        // The older exchange is stale too.
        assert!(undone.take("s1", 2).is_none());
    }

    #[test]
    fn another_session_gets_nothing() {
        let mut undone = UndoneExchanges::default();
        undone.push("s1", 2, pair());
        assert!(undone.take("s2", 2).is_none());
        assert!(undone.take("s1", 2).is_none());
    }
}
