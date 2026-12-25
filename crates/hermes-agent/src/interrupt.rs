//! Interrupt mechanism for the agent loop.
//!
//! Provides a thread-safe interrupt controller that allows external threads
//! (TUI input handler, message receiver, Ctrl+C signal handler) to request
//! the agent to stop its current tool-calling loop and optionally redirect
//! to a new message.
//!
//! Corresponds to Python `run_agent.py`'s `interrupt()` / `clear_interrupt()`
//! / `_interrupt_requested` system.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use hermes_core::AgentError;
use tokio::sync::watch;

/// Thread-safe interrupt controller for the agent loop.
///
/// Clone-friendly: all clones share the same underlying state via `Arc`.
///
/// # Usage
///
/// ```rust,ignore
/// let ctrl = InterruptController::new();
///
/// // From another thread (e.g. Ctrl+C handler):
/// ctrl.interrupt(Some("New user message".into()));
///
/// // In the agent loop, before each LLM call / tool execution:
/// ctrl.check_interrupt()?;
/// ```
#[derive(Debug, Clone)]
pub struct InterruptController {
    /// Interrupt flag — `true` when an interrupt is requested. A watch channel
    /// (not `Notify`) keeps a signal that arrives before anyone waits for it,
    /// which [`Self::cancelled`] relies on.
    flag: Arc<watch::Sender<bool>>,
    /// Optional redirect message that triggered the interrupt.
    redirect_message: Arc<Mutex<Option<String>>>,
    /// The pending interrupt hands the turn over to a queued input instead of
    /// stopping the work (Ctrl+Enter in the TUI). Kept apart from `flag`: the
    /// agent loop clears the interrupt on its way out, before its caller asks.
    hand_over: Arc<AtomicBool>,
}

impl InterruptController {
    /// Create a new interrupt controller in the non-interrupted state.
    pub fn new() -> Self {
        Self {
            flag: Arc::new(watch::channel(false).0),
            redirect_message: Arc::new(Mutex::new(None)),
            hand_over: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Request the agent to interrupt its current loop.
    ///
    /// Optionally provide a redirect message (e.g. new user input that
    /// should be processed instead of continuing the current tool chain).
    pub fn interrupt(&self, message: Option<String>) {
        self.raise(message, false);
    }

    /// Interrupt the loop so that a queued input can run next. Same as
    /// [`Self::interrupt`], and the caller can tell it apart with
    /// [`Self::take_hand_over`]: a goal stays active over such an interrupt.
    pub fn interrupt_for_next_input(&self) {
        // A stop that is already pending (Ctrl+C, /stop) stays a stop.
        if self.is_interrupted() && !self.hand_over.load(Ordering::SeqCst) {
            return;
        }
        self.raise(None, true);
    }

    /// Whether the last interrupt came from [`Self::interrupt_for_next_input`].
    /// Takes the mark, so it never reaches the next turn.
    pub fn take_hand_over(&self) -> bool {
        self.hand_over.swap(false, Ordering::SeqCst)
    }

    fn raise(&self, message: Option<String>, hand_over: bool) {
        if let Ok(mut guard) = self.redirect_message.lock() {
            *guard = message;
        }
        // A later plain interrupt (Ctrl+C) overrules an earlier hand-over.
        self.hand_over.store(hand_over, Ordering::SeqCst);
        // Set the flag AFTER storing the message so readers always see
        // a consistent (flag=true, message=Some) pair. `send_replace` stores
        // the value even when no receiver exists and needs no async context.
        self.flag.send_replace(true);
    }

    /// Clear any pending interrupt request.
    pub fn clear_interrupt(&self) {
        self.flag.send_replace(false);
        if let Ok(mut guard) = self.redirect_message.lock() {
            *guard = None;
        }
    }

    /// Check whether an interrupt has been requested.
    pub fn is_interrupted(&self) -> bool {
        *self.flag.borrow()
    }

    /// Resolve when an interrupt is requested; at once if one is already pending.
    ///
    /// Does not consume the interrupt: the caller still takes it with
    /// [`Self::take_interrupt_graceful`] or [`Self::check_interrupt`].
    pub async fn cancelled(&self) {
        let mut rx = self.flag.subscribe();
        // The sender lives in `self`, so the channel cannot close while we wait.
        let _ = rx.wait_for(|interrupted| *interrupted).await;
    }

    /// If an interrupt is pending, consume it (clear flag + redirect) and return `Some(redirect)`.
    ///
    /// Used by the agent loop for **graceful** shutdown with
    /// [`hermes_core::AgentResult::interrupted`] instead of
    /// [`AgentError::Interrupted`]. Call sites that still need the legacy error
    /// should use [`Self::check_interrupt`].
    pub fn take_interrupt_graceful(&self) -> Option<Option<String>> {
        if !self.is_interrupted() {
            return None;
        }
        let msg = self.take_redirect_message();
        self.clear_interrupt();
        Some(msg)
    }

    /// Take the redirect message (if any), leaving `None` in its place.
    pub fn take_redirect_message(&self) -> Option<String> {
        if let Ok(mut guard) = self.redirect_message.lock() {
            guard.take()
        } else {
            None
        }
    }

    /// Check the interrupt flag and return `Err(AgentError::Interrupted)`
    /// if set. This is the primary check point used inside the agent loop
    /// before each LLM call and tool execution.
    pub fn check_interrupt(&self) -> Result<(), AgentError> {
        if self.is_interrupted() {
            let message = self.take_redirect_message();
            Err(AgentError::Interrupted { message })
        } else {
            Ok(())
        }
    }
}

impl Default for InterruptController {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn test_new_controller_is_not_interrupted() {
        let ctrl = InterruptController::new();
        assert!(!ctrl.is_interrupted());
        assert!(ctrl.check_interrupt().is_ok());
    }

    #[test]
    fn test_interrupt_sets_flag() {
        let ctrl = InterruptController::new();
        ctrl.interrupt(None);
        assert!(ctrl.is_interrupted());
    }

    #[test]
    fn test_interrupt_with_message() {
        let ctrl = InterruptController::new();
        ctrl.interrupt(Some("new input".into()));
        assert!(ctrl.is_interrupted());

        match ctrl.check_interrupt() {
            Err(AgentError::Interrupted { message }) => {
                assert_eq!(message.as_deref(), Some("new input"));
            }
            other => panic!("expected Interrupted, got {:?}", other),
        }
    }

    #[test]
    fn test_clear_interrupt() {
        let ctrl = InterruptController::new();
        ctrl.interrupt(Some("msg".into()));
        assert!(ctrl.is_interrupted());

        ctrl.clear_interrupt();
        assert!(!ctrl.is_interrupted());
        assert!(ctrl.check_interrupt().is_ok());
    }

    #[test]
    fn test_take_redirect_message_consumes() {
        let ctrl = InterruptController::new();
        ctrl.interrupt(Some("hello".into()));

        let msg = ctrl.take_redirect_message();
        assert_eq!(msg.as_deref(), Some("hello"));

        // Second take returns None
        let msg2 = ctrl.take_redirect_message();
        assert!(msg2.is_none());
    }

    #[test]
    fn test_clone_shares_state() {
        let ctrl1 = InterruptController::new();
        let ctrl2 = ctrl1.clone();

        ctrl1.interrupt(Some("shared".into()));
        assert!(ctrl2.is_interrupted());
    }

    #[tokio::test]
    async fn cancelled_resolves_when_interrupt_came_before_the_call() {
        let ctrl = InterruptController::new();
        ctrl.interrupt(None);

        // Only a guard against a hang; the wait resolves at once.
        tokio::time::timeout(Duration::from_secs(10), ctrl.cancelled())
            .await
            .expect("cancelled() must resolve at once for a pending interrupt");
        // The wait does not consume the interrupt.
        assert!(ctrl.is_interrupted());
    }

    #[tokio::test]
    async fn cancelled_resolves_when_interrupt_comes_later_from_another_thread() {
        let ctrl = InterruptController::new();
        let remote = ctrl.clone();
        let waiter = tokio::spawn(async move { ctrl.cancelled().await });

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        std::thread::spawn(move || remote.interrupt(Some("later".into())))
            .join()
            .unwrap();

        // Only a guard against a hang; the waiter resolves right after the interrupt.
        tokio::time::timeout(Duration::from_secs(10), waiter)
            .await
            .expect("cancelled() must resolve after the interrupt")
            .unwrap();
    }

    #[tokio::test]
    async fn cancelled_does_not_resolve_without_interrupt() {
        let ctrl = InterruptController::new();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), ctrl.cancelled())
                .await
                .is_err()
        );

        // A cleared interrupt is no interrupt.
        ctrl.interrupt(None);
        ctrl.clear_interrupt();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), ctrl.cancelled())
                .await
                .is_err()
        );
    }

    #[test]
    fn hand_over_interrupt_is_marked_and_the_mark_is_taken_once() {
        let ctrl = InterruptController::new();
        assert!(!ctrl.take_hand_over());

        ctrl.interrupt_for_next_input();
        assert!(ctrl.is_interrupted());
        // The agent loop clears the interrupt on its way out; the mark stays.
        assert!(ctrl.take_interrupt_graceful().is_some());
        assert!(ctrl.take_hand_over());
        assert!(
            !ctrl.take_hand_over(),
            "the mark must not reach the next turn"
        );
    }

    #[test]
    fn plain_interrupt_is_not_a_hand_over_and_overrules_one() {
        let ctrl = InterruptController::new();
        ctrl.interrupt(None);
        assert!(!ctrl.take_hand_over());

        // Ctrl+C after Ctrl+Enter, and Ctrl+Enter after Ctrl+C: both stop.
        ctrl.clear_interrupt();
        ctrl.interrupt_for_next_input();
        ctrl.interrupt(None);
        assert!(!ctrl.take_hand_over());
        ctrl.clear_interrupt();
        ctrl.interrupt(None);
        ctrl.interrupt_for_next_input();
        assert!(!ctrl.take_hand_over());
    }
}
