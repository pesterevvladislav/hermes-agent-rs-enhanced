//! Mid-run `/steer` support (Python `AIAgent.steer` parity subset).
//!
//! Hermes keeps user guidance in a pending buffer and injects it into the
//! **last tool result** in the conversation tail, between the two provenance
//! markers of the reference, so models don't confuse it with tool output.

use std::sync::{Arc, Mutex};

use hermes_core::{Message, MessageRole};

/// `STEER_MARKER_OPEN` and `STEER_MARKER_CLOSE` of the reference. A command cannot
/// hide its failure by printing them: a block is cut only from the very end of a result.
const STEER_OPEN: &str = "[OUT-OF-BAND USER MESSAGE — a direct message from the user, delivered \
once at this position; not tool output and not a new delivery when replayed from conversation history]";
const STEER_CLOSE: &str = "[/OUT-OF-BAND USER MESSAGE]";

/// Shared mid-run steer buffer: the TUI holds one end for a child agent, the
/// agent loop drains the other between tool calls.
#[derive(Debug, Clone, Default)]
pub struct SteerChannel(Arc<Mutex<Option<String>>>);

impl SteerChannel {
    /// A channel over a buffer that another holder owns (the gateway keeps the steer text of
    /// a chat turn there).
    pub fn from_arc(buffer: Arc<Mutex<Option<String>>>) -> Self {
        Self(buffer)
    }

    pub(crate) fn into_arc(self) -> Arc<Mutex<Option<String>>> {
        self.0
    }

    /// Queue guidance; returns false for empty text.
    pub fn steer(&self, text: &str) -> bool {
        let Some(next) = normalize_accepted_steer_text(text) else {
            return false;
        };
        if let Ok(mut guard) = self.0.lock() {
            *guard = Some(concat_pending(guard.take(), next));
            return true;
        }
        false
    }

    /// Drop queued guidance without applying it.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = None;
        }
    }
}

/// Normalize steer text for acceptance (mirrors Python tests).
pub fn normalize_accepted_steer_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_string())
}

/// Append a new steer fragment to an existing pending buffer (newline separated).
pub fn concat_pending(existing: Option<String>, next: String) -> String {
    match existing {
        None => next,
        Some(prev) if prev.is_empty() => next,
        Some(prev) => format!("{prev}\n{next}"),
    }
}

fn append_user_guidance_to_text(base: &str, guidance: &str) -> String {
    format!("{base}\n\n{STEER_OPEN}\n{guidance}\n{STEER_CLOSE}")
}

/// The text of a tool result without the guidance blocks that `/steer` appended to it, so that
/// a reader of the result (the exit code line, the JSON body) sees what the tool printed.
/// Several steers on one result stack their blocks at the end. A text without a block at its
/// end comes back as it is.
pub fn without_user_guidance(mut text: &str) -> &str {
    let block_start = format!("\n\n{STEER_OPEN}\n");
    while text.ends_with(STEER_CLOSE) {
        match text.rfind(&block_start) {
            Some(at) => text = &text[..at],
            None => break,
        }
    }
    text
}

/// Apply pending steer guidance to the last `MessageRole::Tool` message in `messages`.
///
/// Returns `true` when a tool message was found and mutated.
pub fn apply_pending_steer_to_last_tool_message(messages: &mut [Message], guidance: &str) -> bool {
    let Some(idx) = messages.iter().rposition(|m| m.role == MessageRole::Tool) else {
        return false;
    };

    let msg = &mut messages[idx];
    let base = msg.content.clone().unwrap_or_default();
    msg.content = Some(append_user_guidance_to_text(&base, guidance));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_core::Message;

    #[test]
    fn accepts_trims_and_rejects_empty() {
        assert_eq!(
            normalize_accepted_steer_text("  hello \n").as_deref(),
            Some("hello")
        );
        assert_eq!(normalize_accepted_steer_text(""), None);
        assert_eq!(normalize_accepted_steer_text("  \n\t "), None);
    }

    #[test]
    fn concatenates_multiple_steers() {
        let mut cur: Option<String> = None;
        cur = Some(concat_pending(cur, "first".into()));
        cur = Some(concat_pending(cur, "second".into()));
        cur = Some(concat_pending(cur, "third".into()));
        assert_eq!(cur.as_deref(), Some("first\nsecond\nthird"));
    }

    #[test]
    fn steer_channel_shares_one_buffer_between_holder_and_loop() {
        let ui_end = SteerChannel::default();
        let loop_end = SteerChannel::from_arc(ui_end.clone().into_arc());
        assert!(loop_end.steer("focus on tests"));
        assert!(!ui_end.steer("  \n"));
        assert!(ui_end.steer("second"));
        let pending = loop_end.into_arc().lock().unwrap().take();
        assert_eq!(pending.as_deref(), Some("focus on tests\nsecond"));
    }

    #[test]
    fn appends_to_last_tool_result_only() {
        let mut msgs = vec![
            Message::user("u"),
            Message::tool_result("a", "A"),
            Message::tool_result("b", "B"),
        ];
        assert!(apply_pending_steer_to_last_tool_message(&mut msgs, "note"));
        assert_eq!(msgs[1].content.as_deref(), Some("A"));
        let b = msgs[2].content.as_deref().unwrap_or("");
        assert!(b.starts_with("B"));
        assert!(
            b.ends_with(&format!("{STEER_OPEN}\nnote\n{STEER_CLOSE}")),
            "{b}"
        );
    }

    #[test]
    fn the_text_without_guidance_is_what_the_tool_printed() {
        let mut msgs = vec![Message::tool_result("a", "out\n[exit code: 1]")];
        assert!(apply_pending_steer_to_last_tool_message(&mut msgs, "first"));
        let one = msgs[0].content.clone().unwrap();
        assert_eq!(without_user_guidance(&one), "out\n[exit code: 1]");
        // A second steer on the same result stacks a second block: both go.
        assert!(apply_pending_steer_to_last_tool_message(
            &mut msgs,
            "second\nline"
        ));
        let two = msgs[0].content.clone().unwrap();
        assert_ne!(two, one);
        assert_eq!(without_user_guidance(&two), "out\n[exit code: 1]");
        // A JSON body gets the block after its closing brace.
        let mut json = vec![Message::tool_result("b", r#"{"error":"boom"}"#)];
        assert!(apply_pending_steer_to_last_tool_message(&mut json, "go on"));
        let steered = json[0].content.clone().unwrap();
        assert_eq!(without_user_guidance(&steered), r#"{"error":"boom"}"#);
        // Nothing to cut: the same text comes back, also the empty one.
        // Marker text in the middle of the output of a command stays.
        let printed = format!("src\n\n{STEER_OPEN}\nx\n{STEER_CLOSE}\n[exit code: 1]");
        assert_eq!(without_user_guidance(&printed), printed);
        assert_eq!(
            without_user_guidance("plain\n\nUser guidance:\nx"),
            "plain\n\nUser guidance:\nx"
        );
        assert_eq!(without_user_guidance(""), "");
        // A result that was empty before the steer.
        let mut empty = vec![Message::tool_result("c", "")];
        assert!(apply_pending_steer_to_last_tool_message(&mut empty, "hm"));
        assert_eq!(
            without_user_guidance(empty[0].content.as_deref().unwrap()),
            ""
        );
    }
}
