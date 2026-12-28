//! Control of the turns that run in the gateway: the interrupt, the steer text, the registry
//! of the running turns and the per-session queue of the messages that wait for them.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use hermes_core::Message;

use crate::commands::{all_commands, is_waiting_chat_command, split_command};
use crate::gateway::IncomingMessage;

/// A chat hears at most once per this time that its message interrupts the turn.
const ACK_INTERVAL: Duration = Duration::from_secs(30);

/// The place of the user message that a turn sent, as it was when the turn began.
#[derive(Debug, Clone)]
pub(crate) struct UserAnchor {
    /// The conversation of the session: `/new` and a reset give the session a new one.
    pub conversation_id: String,
    /// The index of the message in the history.
    pub position: usize,
    /// The text of the message before the runner changed it.
    pub content: Option<String>,
}

/// The handle of one running turn. Clones act on the same turn.
#[derive(Debug, Clone, Default)]
pub struct TurnControl {
    /// Fires when the turn has to stop: a new message, `/stop`, or the end of the bot. The
    /// runner of the agent watches it and interrupts the agent.
    pub cancel: CancellationToken,
    /// Text of `/steer` that the agent has not taken yet. The runner of the agent shares
    /// this buffer with the agent, which takes the text after its next tool call.
    steer: Arc<Mutex<Option<String>>>,
    /// Set by the runner when the agent really ended through the interrupt.
    interrupted: Arc<AtomicBool>,
    /// Set by the runner when the model declined the request of the turn.
    declined: Arc<AtomicBool>,
    /// Set when the handler of the agent has returned: what is left of the turn is the
    /// delivery of the answer, and nothing is left to interrupt or to steer.
    ended: Arc<AtomicBool>,
    /// What the agent added to the chat in this turn. The history keeps the tool calls
    /// with their results from it.
    messages: Arc<Mutex<Vec<Message>>>,
    /// The user message of the turn after the runner changed it, when it did.
    user_message: Arc<Mutex<Option<Message>>>,
    /// Which message of which conversation is the user message of the turn: the replacement
    /// of `user_message` goes only there.
    anchor: Arc<Mutex<Option<UserAnchor>>>,
    /// The text of the turn comes from a sender who counts as the owner (see
    /// `DmManager::is_owner_on`); set by the gateway before the turn runs.
    owner_typed: Arc<AtomicBool>,
}

impl TurnControl {
    pub fn set_owner_typed(&self, typed: bool) {
        self.owner_typed.store(typed, Ordering::SeqCst);
    }

    /// The text of the turn may cost a ban: the owner typed it.
    pub fn owner_typed(&self) -> bool {
        self.owner_typed.load(Ordering::SeqCst)
    }

    pub fn keep_messages(&self, messages: Vec<Message>) {
        if let Ok(mut kept) = self.messages.lock() {
            *kept = messages;
        }
    }

    /// The user message of the turn as the runner changed it (a note of a saved photo turned
    /// into a picture). The history replaces the message it saved with this one, so every
    /// later request sends the same message.
    pub fn keep_user_message(&self, message: Message) {
        if let Ok(mut kept) = self.user_message.lock() {
            *kept = Some(message);
        }
    }

    pub fn take_user_message(&self) -> Option<Message> {
        self.user_message
            .lock()
            .ok()
            .and_then(|mut kept| kept.take())
    }

    pub(crate) fn set_anchor(&self, anchor: Option<UserAnchor>) {
        if let Ok(mut slot) = self.anchor.lock() {
            *slot = anchor;
        }
    }

    pub(crate) fn anchor(&self) -> Option<UserAnchor> {
        self.anchor.lock().ok().and_then(|slot| slot.clone())
    }

    pub fn take_messages(&self) -> Vec<Message> {
        self.messages
            .lock()
            .map(|mut kept| std::mem::take(&mut *kept))
            .unwrap_or_default()
    }

    /// The buffer of the steer text, for the runner that hands it to the agent.
    pub fn steer_buffer(&self) -> Arc<Mutex<Option<String>>> {
        self.steer.clone()
    }

    /// Add `text` to the steer text, after a line break. False for a text of white space.
    pub fn push_steer(&self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        let Ok(mut buffer) = self.steer.lock() else {
            return false;
        };
        *buffer = Some(match buffer.take() {
            Some(before) if !before.is_empty() => format!("{before}\n{text}"),
            _ => text.to_string(),
        });
        true
    }

    /// Take the steer text that the agent did not use.
    pub fn take_steer(&self) -> Option<String> {
        self.steer.lock().ok()?.take()
    }

    /// The agent ended through the interrupt: that is no error for the chat.
    pub fn mark_interrupted(&self) {
        self.interrupted.store(true, Ordering::SeqCst);
    }

    /// Whether the agent ended through the interrupt.
    pub fn was_interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }

    /// The model declined the request: its text must not stay in the history.
    pub fn mark_declined(&self) {
        self.declined.store(true, Ordering::SeqCst);
    }

    pub(crate) fn was_declined(&self) -> bool {
        self.declined.load(Ordering::SeqCst)
    }

    /// The handler of the agent returned. The runner has decided `was_interrupted` by now, so
    /// a cancel from now on cannot turn the finished answer into an interrupted one.
    pub(crate) fn mark_ended(&self) {
        self.ended.store(true, Ordering::SeqCst);
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct Turns {
    /// The turns of each key, the newest last; the HTTP API runs two of one key. No entry
    /// stays without a turn.
    running: HashMap<String, Vec<TurnControl>>,
    /// When a chat last heard that its message interrupts the turn; it outlives the turn.
    last_ack: HashMap<String, Instant>,
    /// Steer text that was left over when the turn ended: the next message of the session.
    leftover: HashMap<String, String>,
    /// The bot stops: the running turns are cancelled and no new turn starts.
    closing: bool,
}

/// The running turns, by session key.
#[derive(Default)]
pub struct TurnRegistry {
    turns: Mutex<Turns>,
    /// Woken when the last running turn is gone.
    emptied: Notify,
}

/// A running turn in the registry. The entry goes away with the guard, also after an error
/// or a panic of the turn.
pub struct TurnGuard {
    registry: Arc<TurnRegistry>,
    key: String,
    control: TurnControl,
    /// The turn answers a message of our own (see `SessionQueue::push_internal`).
    internal: bool,
}

impl TurnGuard {
    pub fn control(&self) -> TurnControl {
        self.control.clone()
    }

    /// The turn answers a message of our own, not a message of a chat user.
    pub(crate) fn is_internal(&self) -> bool {
        self.internal
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        let mut turns = self.registry.lock();
        if let Some(running) = turns.running.get_mut(&self.key) {
            running.retain(|other| !Arc::ptr_eq(&other.interrupted, &self.control.interrupted));
            if running.is_empty() {
                turns.running.remove(&self.key);
            }
        }
        if let Some(text) = self.control.take_steer() {
            turns.leftover.insert(self.key.clone(), text);
        }
        if turns.running.is_empty() {
            self.registry.emptied.notify_waiters();
        }
    }
}

impl TurnRegistry {
    fn lock(&self) -> std::sync::MutexGuard<'_, Turns> {
        // A panic never leaves the maps half changed: every change is one call.
        self.turns.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Register a turn of the session `key`. None when the bot is stopping.
    pub fn start(self: &Arc<Self>, key: &str) -> Option<TurnGuard> {
        let mut turns = self.lock();
        if turns.closing {
            return None;
        }
        let control = TurnControl::default();
        let running = turns.running.entry(key.to_string()).or_default();
        running.push(control.clone());
        Some(TurnGuard {
            registry: self.clone(),
            key: key.to_string(),
            control,
            internal: false,
        })
    }

    /// The control of the newest turn that runs for `key` now. A turn whose agent has ended
    /// and whose answer is still being delivered does not run any more.
    pub fn control_of(&self, key: &str) -> Option<TurnControl> {
        newest_running(&self.lock(), key).cloned()
    }

    /// Give the newest running turn of `key` steer text. False when no turn runs or the text
    /// is empty.
    pub fn steer(&self, key: &str, text: &str) -> bool {
        // Under the lock: a turn that ends meanwhile still gets the text as a leftover.
        newest_running(&self.lock(), key).is_some_and(|control| control.push_steer(text))
    }

    /// Cancel every running turn of `key` and drop the steer texts. False when no turn runs.
    pub fn stop(&self, key: &str) -> bool {
        let turns = self.lock();
        let mut stopped = false;
        for control in turns.running.get(key).into_iter().flatten() {
            control.take_steer();
            if !control.has_ended() {
                control.cancel.cancel();
                stopped = true;
            }
        }
        stopped
    }

    /// Whether the chat of `key` is due to hear that its message interrupts the turn;
    /// asking counts as telling it.
    pub fn ack_due(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut turns = self.lock();
        match turns.last_ack.get(key) {
            Some(before) if now.duration_since(*before) < ACK_INTERVAL => false,
            _ => {
                turns.last_ack.insert(key.to_string(), now);
                true
            }
        }
    }

    /// The steer text that the turn of `key` left over.
    pub fn take_leftover(&self, key: &str) -> Option<String> {
        self.lock().leftover.remove(key)
    }

    /// The bot stops: cancel every running turn; no new turn starts after this.
    pub fn shutdown(&self) {
        let mut turns = self.lock();
        turns.closing = true;
        for control in turns.running.values().flatten() {
            control.cancel.cancel();
        }
    }

    pub fn is_closing(&self) -> bool {
        self.lock().closing
    }

    /// The sessions whose turns run now.
    pub fn running_keys(&self) -> Vec<String> {
        self.lock().running.keys().cloned().collect()
    }

    pub fn running_count(&self) -> usize {
        self.lock().running.values().map(Vec::len).sum()
    }

    /// Wait until no turn runs, for at most `limit`. True when the registry is empty.
    pub async fn wait_empty(&self, limit: Duration) -> bool {
        let empty = async {
            loop {
                // Created before the check: a turn that ends in between wakes it.
                let emptied = self.emptied.notified();
                if self.lock().running.is_empty() {
                    return;
                }
                emptied.await;
            }
        };
        tokio::time::timeout(limit, empty).await.is_ok()
    }
}

fn newest_running<'a>(turns: &'a Turns, key: &str) -> Option<&'a TurnControl> {
    let running = turns.running.get(key)?;
    running.iter().rev().find(|control| !control.has_ended())
}

/// What a message means while a turn of its session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BusyInput {
    /// An ordinary text: it interrupts the turn and runs next.
    Text,
    /// `/stop`: end the turn and drop what waits.
    Stop,
    /// `/new`, `/reset`: end the turn and drop what waits; the command runs next.
    Reset,
    /// `/steer TEXT` (the text may be empty).
    Steer(String),
    /// A command that runs at once, beside the turn. An unknown one is answered at once too.
    Now,
    /// Any other known command: the chat is told to wait. Holds its name, without the slash.
    Wait(String),
}

/// Commands that never wait for the turn.
const RUN_AT_ONCE: &[&str] = &[
    "/help",
    "/status",
    "/usage",
    "/insights",
    "/reasoning",
    "/verbose",
    "/approve",
    "/deny",
    "/background",
    "/btw",
];

/// The kind of `text` for a chat whose turn runs. No side effects.
pub(crate) fn classify_busy(text: &str) -> BusyInput {
    // A path such as `/home/x` is no command: it is an ordinary text.
    let Some((token, args)) = split_command(text) else {
        return BusyInput::Text;
    };
    let known = all_commands()
        .into_iter()
        .find(|info| info.name == token || info.aliases.contains(&token.as_str()));
    // An unknown token is a typing error or a command of an extension: it is answered at once
    // and never ends the turn. A chat command that changes the history waits for the turn.
    let Some(command) = known else {
        return if is_waiting_chat_command(&token) {
            BusyInput::Wait(token.trim_start_matches('/').to_string())
        } else {
            BusyInput::Now
        };
    };
    match command.name {
        "/stop" | "/quit" | "/exit" => BusyInput::Stop,
        "/new" | "/reset" | "/clear" => BusyInput::Reset,
        "/steer" => BusyInput::Steer(args.to_string()),
        name if RUN_AT_ONCE.contains(&name) => BusyInput::Now,
        _ => BusyInput::Wait(token.trim_start_matches('/').to_string()),
    }
}

/// A message that waits, with the verdict of the access check that the pump made for its sender.
struct Queued {
    message: IncomingMessage,
    /// False for a sender who may not talk to the bot: his text starts no turn and joins no
    /// other text; `route_message` refuses it.
    allowed: bool,
    /// A message of our own, not of a chat user (the result of a background sub-agent): it
    /// passes no access check, joins no other text and no other text joins it.
    internal: bool,
}

/// What `SessionQueue::admit` did with a message, and what is left for the pump to do.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Admitted {
    /// The message waits in the queue.
    Queued,
    /// An ordinary text: it waits and the running turn was cancelled. `ack` tells whether the
    /// chat is due to hear that.
    Interrupts { ack: bool },
    /// `/stop`: what waited is dropped and the turn, if one ran, is cancelled.
    Stopped,
    /// `/steer TEXT` went into the running turn.
    Steered,
    /// `/steer` without a text, while a turn runs.
    SteerUsage,
    /// A command that runs beside the running turn.
    Now,
    /// Any other known command while a turn runs: the chat is told to wait.
    Wait(String),
}

/// The messages of one session that wait for their turn, in order. Its lock is the one lock that
/// decides between the queue and the running turn: the worker takes a message and registers its
/// turn, and the pump admits a message, each in one critical section of it. The lock order is the
/// queue, then the registry; nothing waits under either of them.
#[derive(Default)]
pub(crate) struct SessionQueue {
    items: Mutex<VecDeque<Queued>>,
    ready: Notify,
    closed: AtomicBool,
}

impl SessionQueue {
    fn items(&self) -> std::sync::MutexGuard<'_, VecDeque<Queued>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Put `message` before everything that waits: the steer text that the turn left over.
    pub fn push_front(&self, message: IncomingMessage) {
        self.items().push_front(Queued {
            message,
            allowed: true,
            internal: false,
        });
        self.ready.notify_one();
    }

    /// Queue a message of our own after everything that waits. It never acts on the running
    /// turn: no cancel, no answer to the chat. When its place comes, an ordinary turn runs
    /// over it, as over a text of the user.
    pub fn push_internal(&self, message: IncomingMessage) {
        self.items().push_back(Queued {
            message,
            allowed: true,
            internal: true,
        });
        self.ready.notify_one();
    }

    /// No message comes any more: `next_turn` ends once the queue is empty.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.ready.notify_one();
    }

    /// `close` was called.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Decide what a message of the session `key` does, with the running turn and with what
    /// waits, in one critical section. `allowed` is the verdict of the access check, made before
    /// (nothing may wait under the lock): a message of a stranger only waits.
    pub fn admit(
        &self,
        turns: &TurnRegistry,
        key: &str,
        message: &IncomingMessage,
        allowed: bool,
    ) -> Admitted {
        let mut items = self.items();
        let enqueue = |items: &mut VecDeque<Queued>| {
            items.push_back(Queued {
                message: message.clone(),
                allowed,
                internal: false,
            });
            self.ready.notify_one();
            Admitted::Queued
        };
        if !allowed {
            return enqueue(&mut items);
        }
        let running = turns.control_of(key);
        let waiting = !items.is_empty();
        match classify_busy(&message.text) {
            BusyInput::Text => {
                let admitted = enqueue(&mut items);
                let Some(control) = running else {
                    return admitted;
                };
                control.cancel.cancel();
                // The bot stops: the text is dropped, so nothing is promised to the chat.
                Admitted::Interrupts {
                    ack: !turns.is_closing() && turns.ack_due(key),
                }
            }
            // With nothing to stop and nothing that waits, `/stop` is an ordinary message: the
            // worker answers it when its turn comes.
            BusyInput::Stop if running.is_some() || waiting => {
                items.clear();
                turns.stop(key);
                Admitted::Stopped
            }
            BusyInput::Reset => {
                items.clear();
                let admitted = enqueue(&mut items);
                turns.stop(key);
                admitted
            }
            BusyInput::Steer(text) if running.is_some() => {
                if text.is_empty() {
                    Admitted::SteerUsage
                } else if turns.steer(key, &text) {
                    Admitted::Steered
                } else {
                    // The turn ended on the way: the text is the next message.
                    enqueue(&mut items)
                }
            }
            BusyInput::Now if running.is_some() => Admitted::Now,
            BusyInput::Wait(name) if running.is_some() => Admitted::Wait(name),
            _ => enqueue(&mut items),
        }
    }

    /// The next message; waits for one. For an ordinary text of an allowed sender it registers
    /// the turn and takes the texts of the same user that wait behind it, in the same critical
    /// section: a message that the pump admits from now on sees the turn. None when the queue
    /// is closed and empty.
    pub async fn next_turn(
        &self,
        turns: &Arc<TurnRegistry>,
        key: &str,
    ) -> Option<(IncomingMessage, Option<TurnGuard>)> {
        loop {
            let ready = self.ready.notified();
            if let Some(taken) = self.take(turns, key) {
                return Some(taken);
            }
            if self.closed.load(Ordering::SeqCst) {
                return None;
            }
            ready.await;
        }
    }

    fn take(
        &self,
        turns: &Arc<TurnRegistry>,
        key: &str,
    ) -> Option<(IncomingMessage, Option<TurnGuard>)> {
        let mut items = self.items();
        while let Some(Queued {
            message,
            allowed,
            internal,
        }) = items.pop_front()
        {
            if turns.is_closing() {
                // The bot stops: what waits is dropped and nothing new starts.
                continue;
            }
            // With no turn running `/steer TEXT` has nothing to steer: TEXT is an ordinary message.
            let message = match classify_busy(&message.text) {
                BusyInput::Steer(text) if !text.is_empty() => IncomingMessage { text, ..message },
                _ => message,
            };
            if !allowed || !matches!(classify_busy(&message.text), BusyInput::Text) {
                return Some((message, None));
            }
            let Some(mut turn) = turns.start(key) else {
                continue;
            };
            turn.internal = internal;
            // Quick messages, or a long paste that the platform split, are one turn. A message
            // of our own is a turn of its own.
            let following = if internal {
                Vec::new()
            } else {
                take_following_texts(&mut items, &message.user_id)
            };
            let message = if following.is_empty() {
                message
            } else {
                let mut parts = vec![message.text.clone()];
                parts.extend(following);
                IncomingMessage {
                    text: parts.join("\n\n"),
                    ..message
                }
            };
            return Some((message, Some(turn)));
        }
        None
    }
}

/// The ordinary texts of `user_id` that wait at the head of `items`, taken out of it: a command,
/// or the text of another user, ends them.
fn take_following_texts(items: &mut VecDeque<Queued>, user_id: &str) -> Vec<String> {
    let mut texts = Vec::new();
    while let Some(next) = items.front() {
        if next.internal
            || next.message.user_id != user_id
            || split_command(&next.message.text).is_some()
        {
            break;
        }
        texts.extend(items.pop_front().map(|queued| queued.message.text));
    }
    texts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steer_text_is_trimmed_joined_by_a_line_break_and_taken_once() {
        let control = TurnControl::default();
        assert!(!control.push_steer("  \n"));
        assert!(control.push_steer(" first "));
        assert!(control.push_steer("second"));
        assert_eq!(control.take_steer().as_deref(), Some("first\nsecond"));
        assert_eq!(control.take_steer(), None);
    }

    #[test]
    fn guard_removes_the_turn_when_it_drops() {
        let registry = Arc::new(TurnRegistry::default());
        let guard = registry.start("k").expect("the bot runs");
        assert!(registry.control_of("k").is_some());
        assert_eq!(registry.running_count(), 1);
        drop(guard);
        assert!(registry.control_of("k").is_none());
        assert_eq!(registry.running_count(), 0);
    }

    /// The HTTP API runs two turns of one key: the one that ends first leaves the other's entry.
    #[test]
    fn guard_of_an_older_turn_leaves_the_entry_of_the_newer_turn() {
        let registry = Arc::new(TurnRegistry::default());
        let first = registry.start("k").unwrap();
        let second = registry.start("k").unwrap();
        drop(first);
        let control = registry
            .control_of("k")
            .expect("the second turn still runs");
        assert!(Arc::ptr_eq(
            &control.interrupted,
            &second.control().interrupted
        ));
        assert_eq!(registry.running_count(), 1);
        drop(second);
        assert!(registry.control_of("k").is_none());
        assert_eq!(registry.running_count(), 0);
    }

    #[test]
    fn guard_removes_the_turn_when_the_turn_panics() {
        let registry = Arc::new(TurnRegistry::default());
        let inner = registry.clone();
        let result = std::panic::catch_unwind(move || {
            let _guard = inner.start("k").expect("the bot runs");
            panic!("the handler broke");
        });
        assert!(result.is_err());
        assert!(registry.control_of("k").is_none());
    }

    #[test]
    fn steer_that_the_agent_did_not_take_is_left_over_when_the_turn_ends() {
        let registry = Arc::new(TurnRegistry::default());
        let guard = registry.start("k").unwrap();
        assert!(registry.steer("k", "go left"));
        assert!(!registry.steer("other", "nobody runs"));
        drop(guard);
        assert_eq!(registry.take_leftover("k").as_deref(), Some("go left"));
        assert_eq!(registry.take_leftover("k"), None);
        // Nothing runs now: a steer is refused and the caller treats it as a message.
        assert!(!registry.steer("k", "late"));
    }

    #[test]
    fn stop_cancels_every_turn_of_the_key() {
        let registry = Arc::new(TurnRegistry::default());
        let first = registry.start("k").unwrap();
        let second = registry.start("k").unwrap();
        assert!(registry.stop("k"));
        assert!(first.control().cancel.is_cancelled());
        assert!(second.control().cancel.is_cancelled());
    }

    #[test]
    fn stop_cancels_the_turn_and_drops_its_steer_text() {
        let registry = Arc::new(TurnRegistry::default());
        let guard = registry.start("k").unwrap();
        let control = guard.control();
        registry.steer("k", "go left");
        assert!(registry.stop("k"));
        assert!(control.cancel.is_cancelled());
        drop(guard);
        assert_eq!(registry.take_leftover("k"), None);
        assert!(!registry.stop("k"), "no turn runs now");
    }

    #[tokio::test(start_paused = true)]
    async fn ack_comes_once_per_thirty_seconds_and_outlives_the_turn() {
        let registry = Arc::new(TurnRegistry::default());
        assert!(registry.ack_due("k"));
        // A new turn of the same session does not reset the clock.
        drop(registry.start("k"));
        assert!(!registry.ack_due("k"));
        assert!(registry.ack_due("other"));
        tokio::time::advance(Duration::from_secs(29)).await;
        assert!(!registry.ack_due("k"));
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(registry.ack_due("k"));
    }

    #[test]
    fn shutdown_cancels_every_turn_and_refuses_new_ones() {
        let registry = Arc::new(TurnRegistry::default());
        let a = registry.start("a").unwrap();
        let b = registry.start("b").unwrap();
        registry.shutdown();
        assert!(a.control().cancel.is_cancelled() && b.control().cancel.is_cancelled());
        assert!(registry.is_closing());
        assert!(registry.start("c").is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn wait_empty_ends_when_the_last_turn_ends_or_at_the_limit() {
        let registry = Arc::new(TurnRegistry::default());
        assert!(registry.wait_empty(Duration::from_secs(5)).await);
        let guard = registry.start("k").unwrap();
        assert!(!registry.wait_empty(Duration::from_secs(5)).await);
        let waiting = {
            let registry = registry.clone();
            tokio::spawn(async move { registry.wait_empty(Duration::from_secs(5)).await })
        };
        tokio::task::yield_now().await;
        drop(guard);
        assert!(waiting.await.unwrap());
    }

    #[test]
    fn busy_input_follows_the_table_of_the_commands() {
        use BusyInput::*;
        assert_eq!(classify_busy("hello there"), Text);
        assert_eq!(classify_busy("  fix it  "), Text);
        assert_eq!(classify_busy("/stop"), Stop);
        assert_eq!(classify_busy("/CANCEL"), Stop);
        for reset in ["/new", "/reset", "/clear"] {
            assert_eq!(classify_busy(reset), Reset, "{reset}");
        }
        assert_eq!(classify_busy("/steer"), Steer(String::new()));
        assert_eq!(classify_busy("/steer  use rg "), Steer("use rg".into()));
        for now in [
            "/help",
            "/commands",
            "/status",
            "/usage",
            "/cost",
            "/insights",
            "/reasoning",
            "/think",
            "/verbose",
            "/approve 5",
            "/deny 5",
            "/background do it",
            "/bg do it",
            "/btw why",
        ] {
            assert_eq!(classify_busy(now), Now, "{now}");
        }
        assert_eq!(classify_busy("/model gpt"), Wait("model".into()));
        assert_eq!(classify_busy("/Retry"), Wait("retry".into()));
        assert_eq!(classify_busy("/redo"), Wait("redo".into()));
        // A path is no command.
        assert_eq!(classify_busy("/home/x/notes.txt look"), Text);
        // The name of the bot after `@` is no part of the command.
        assert_eq!(classify_busy("/stop@my_bot"), Stop);
        assert_eq!(
            classify_busy("/Steer@my_bot  use rg"),
            Steer("use rg".into())
        );
        assert_eq!(classify_busy("/status@my_bot"), Now);
        assert_eq!(classify_busy("/model@my_bot gpt"), Wait("model".into()));
        // A typing error runs beside the turn: it is answered, the turn goes on.
        assert_eq!(classify_busy("/stpo"), Now);
        assert_eq!(classify_busy("/Stpo now"), Now);
    }

    #[test]
    fn a_chat_command_that_changes_the_history_waits_only_when_it_is_registered_so() {
        use BusyInput::*;
        // No chat command is known here: it runs beside the turn, like a typing error.
        assert_eq!(classify_busy("/waiting_probe_a"), Now);
        crate::commands::register_waiting_chat_commands(vec!["/waiting_probe_a"]);
        assert_eq!(
            classify_busy("/Waiting_Probe_A@my_bot x"),
            Wait("waiting_probe_a".into())
        );
        assert_eq!(classify_busy("/waiting_probe_b"), Now);
    }

    fn message(user: &str, text: &str) -> IncomingMessage {
        IncomingMessage {
            platform: "test".into(),
            chat_id: "c".into(),
            user_id: user.into(),
            text: text.into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        }
    }

    fn queued(user: &str, text: &str) -> Queued {
        Queued {
            message: message(user, text),
            allowed: true,
            internal: false,
        }
    }

    const FINISHED: &str =
        "[Background sub-agent finished]\nid: subagent-1\ntask: look\nresult:\nok";

    fn admit(queue: &SessionQueue, registry: &TurnRegistry, text: &str) -> Admitted {
        queue.admit(registry, "k", &message("u", text), true)
    }

    fn waiting(queue: &SessionQueue) -> usize {
        queue.items().len()
    }

    #[tokio::test]
    async fn queue_keeps_order_drops_on_stop_and_ends_when_closed() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        assert_eq!(admit(&queue, &registry, "/model one"), Admitted::Queued);
        assert_eq!(admit(&queue, &registry, "/model two"), Admitted::Queued);
        queue.push_front(message("u", "/model zero"));
        let (first, turn) = queue.next_turn(&registry, "k").await.unwrap();
        assert_eq!(first.text, "/model zero");
        assert!(turn.is_none(), "a command starts no turn");
        assert_eq!(waiting(&queue), 2);
        assert_eq!(admit(&queue, &registry, "/stop"), Admitted::Stopped);
        assert_eq!(waiting(&queue), 0);
        assert_eq!(admit(&queue, &registry, "/model three"), Admitted::Queued);
        queue.close();
        assert_eq!(
            queue.next_turn(&registry, "k").await.unwrap().0.text,
            "/model three"
        );
        assert!(queue.next_turn(&registry, "k").await.is_none());
    }

    #[test]
    fn following_texts_stop_at_a_command_or_another_user() {
        let mut items: VecDeque<Queued> = [
            ("u", "b"),
            ("u", "c"),
            ("u", "/status"),
            ("u", "d"),
            ("v", "e"),
        ]
        .into_iter()
        .map(|(user, text)| queued(user, text))
        .collect();
        assert_eq!(take_following_texts(&mut items, "u"), ["b", "c"]);
        assert!(
            take_following_texts(&mut items, "u").is_empty(),
            "a command ends the join"
        );
        assert_eq!(items.len(), 3);
    }

    #[test]
    fn a_path_is_an_ordinary_text_for_the_join() {
        let mut items: VecDeque<Queued> = ["b", "/home/x look", "/stpo"]
            .into_iter()
            .map(|text| queued("u", text))
            .collect();
        assert_eq!(take_following_texts(&mut items, "u"), ["b", "/home/x look"]);
        assert_eq!(items.len(), 1, "a mistyped command ends the join");
    }

    #[tokio::test]
    async fn the_worker_registers_the_turn_and_joins_the_texts_in_one_step() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        assert_eq!(admit(&queue, &registry, "first"), Admitted::Queued);
        assert_eq!(admit(&queue, &registry, "second"), Admitted::Queued);
        let (joined, turn) = queue.next_turn(&registry, "k").await.unwrap();
        let turn = turn.expect("an ordinary text starts a turn");
        assert_eq!(joined.text, "first\n\nsecond");
        assert!(!turn.control().cancel.is_cancelled());
        // A text that comes now sees the turn: it interrupts it, and waits.
        assert_eq!(
            admit(&queue, &registry, "third"),
            Admitted::Interrupts { ack: true }
        );
        assert!(turn.control().cancel.is_cancelled());
        assert_eq!(waiting(&queue), 1);
    }

    #[tokio::test]
    async fn stop_behind_a_waiting_text_drops_it_and_starts_no_turn() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        assert_eq!(admit(&queue, &registry, "run it"), Admitted::Queued);
        assert_eq!(admit(&queue, &registry, "/stop"), Admitted::Stopped);
        assert_eq!(waiting(&queue), 0);
        assert_eq!(registry.running_count(), 0);
    }

    #[test]
    fn stop_with_nothing_running_and_nothing_waiting_is_an_ordinary_message() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        assert_eq!(admit(&queue, &registry, "/stop"), Admitted::Queued);
        assert_eq!(waiting(&queue), 1);
    }

    #[tokio::test]
    async fn reset_behind_a_waiting_text_drops_it_and_waits_itself() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        assert_eq!(admit(&queue, &registry, "run it"), Admitted::Queued);
        assert_eq!(admit(&queue, &registry, "/new"), Admitted::Queued);
        assert_eq!(waiting(&queue), 1);
        let (reset, turn) = queue.next_turn(&registry, "k").await.unwrap();
        assert_eq!(reset.text, "/new");
        assert!(turn.is_none());
    }

    #[tokio::test]
    async fn steer_with_a_waiting_text_and_no_turn_is_an_ordinary_message() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        assert_eq!(admit(&queue, &registry, "run it"), Admitted::Queued);
        assert_eq!(admit(&queue, &registry, "/steer more"), Admitted::Queued);
        assert_eq!(waiting(&queue), 2);
        let (first, turn) = queue.next_turn(&registry, "k").await.unwrap();
        assert_eq!(first.text, "run it");
        drop(turn);
        let (steer, turn) = queue.next_turn(&registry, "k").await.unwrap();
        assert_eq!(steer.text, "more");
        assert!(turn.is_some());
    }

    #[tokio::test]
    async fn text_of_a_stranger_starts_no_turn_joins_nothing_and_disturbs_no_one() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        let stranger = message("x", "let me in");
        assert_eq!(
            queue.admit(&registry, "k", &stranger, false),
            Admitted::Queued
        );
        assert_eq!(
            queue.admit(&registry, "k", &message("x", "and in"), false),
            Admitted::Queued
        );
        let (taken, turn) = queue.next_turn(&registry, "k").await.unwrap();
        assert_eq!(taken.text, "let me in", "nothing joins it");
        assert!(turn.is_none());
        assert_eq!(registry.running_count(), 0);
        assert_eq!(waiting(&queue), 1);

        // Beside a running turn a stranger neither interrupts it nor stops it.
        let running = registry.start("k").unwrap();
        for text in ["interrupt", "/stop"] {
            assert_eq!(
                queue.admit(&registry, "k", &message("x", text), false),
                Admitted::Queued
            );
        }
        assert!(!running.control().cancel.is_cancelled());
        assert_eq!(waiting(&queue), 3);
    }

    #[test]
    fn no_ack_while_the_bot_stops() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        let _running = registry.start("k").unwrap();
        registry.shutdown();
        assert_eq!(
            admit(&queue, &registry, "late text"),
            Admitted::Interrupts { ack: false }
        );
    }

    #[test]
    fn a_turn_that_delivers_its_answer_does_not_run_any_more() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        let turn = registry.start("k").unwrap();
        let control = turn.control();
        control.mark_ended();
        assert!(registry.control_of("k").is_none());
        assert!(!registry.steer("k", "too late"));
        assert!(!registry.stop("k"));
        assert!(!control.cancel.is_cancelled());
        // It still counts for the end of the bot: the answer has to be delivered.
        assert_eq!(registry.running_count(), 1);

        // A text only waits; `/stop` has nothing to stop; `/steer TEXT` is the next message.
        assert_eq!(admit(&queue, &registry, "next"), Admitted::Queued);
        assert!(!control.cancel.is_cancelled());
        assert_eq!(admit(&queue, &registry, "/steer more"), Admitted::Queued);
        queue.items().clear();
        assert_eq!(admit(&queue, &registry, "/stop"), Admitted::Queued);
        assert_eq!(waiting(&queue), 1);
        assert!(!control.cancel.is_cancelled());
    }

    /// The result of a background child comes while a turn runs. It must not act on the
    /// turn: no cancel, no line in the chat. The worker takes it after the turn ends.
    #[tokio::test]
    async fn internal_message_waits_for_the_running_turn() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        let running = registry.start("k").unwrap();

        queue.push_internal(message("u", FINISHED));

        assert!(
            !running.control().cancel.is_cancelled(),
            "the result of a child does not interrupt the turn"
        );
        assert_eq!(waiting(&queue), 1);

        drop(running);
        let (taken, turn) = queue.next_turn(&registry, "k").await.unwrap();
        assert_eq!(taken.text, FINISHED);
        let turn = turn.expect("an ordinary turn runs over it");
        assert!(turn.is_internal());
        assert_eq!(registry.running_count(), 1);
    }

    #[tokio::test]
    async fn internal_message_joins_no_text_and_no_text_joins_it() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        assert_eq!(admit(&queue, &registry, "first"), Admitted::Queued);
        assert_eq!(admit(&queue, &registry, "second"), Admitted::Queued);
        queue.push_internal(message("u", FINISHED));
        assert_eq!(admit(&queue, &registry, "third"), Admitted::Queued);

        let (user, turn) = queue.next_turn(&registry, "k").await.unwrap();
        assert_eq!(user.text, "first\n\nsecond");
        assert!(!turn.unwrap().is_internal());
        let (internal, turn) = queue.next_turn(&registry, "k").await.unwrap();
        assert_eq!(internal.text, FINISHED);
        assert!(turn.unwrap().is_internal());
        let (user, turn) = queue.next_turn(&registry, "k").await.unwrap();
        assert_eq!(user.text, "third");
        assert!(!turn.unwrap().is_internal());
    }

    /// `/stop` drops what waits, the result of a stopped child too.
    #[test]
    fn stop_drops_a_waiting_internal_message() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        let _running = registry.start("k").unwrap();
        queue.push_internal(message("u", FINISHED));

        assert_eq!(admit(&queue, &registry, "/stop"), Admitted::Stopped);

        assert_eq!(waiting(&queue), 0);
    }

    /// The bot stops: nothing new starts, a waiting internal message is dropped.
    #[tokio::test]
    async fn internal_message_is_dropped_while_the_bot_stops() {
        let registry = Arc::new(TurnRegistry::default());
        let queue = SessionQueue::default();
        queue.push_internal(message("u", FINISHED));
        registry.shutdown();
        queue.close();

        assert!(queue.next_turn(&registry, "k").await.is_none());
    }
}
