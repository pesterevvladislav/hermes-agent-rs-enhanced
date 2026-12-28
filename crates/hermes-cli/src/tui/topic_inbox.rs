//! The Telegram topic of the chat that this terminal has open.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hermes_core::{AgentError, Message, MessageRole};
use hermes_tools::topic_store::{self, ChatLock, TopicMessage, TopicStore};
use tokio::sync::{mpsc, watch};

use super::Event;

/// The pause between two reads of the topic.
const POLL: Duration = Duration::from_millis(500);
/// The start of a message that a person wrote in the topic. The system prompt names it.
pub(super) const FROM_TOPIC: &str = "[Telegram]";

/// The chat whose topic the reader reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Watched {
    pub(super) id: String,
    /// The topic of the last `hermes-rs send` of the chat, for a chat without a topic.
    old_topic: Option<String>,
}

/// The chat that this terminal has open. Its mark tells the bot and `hermes-rs send` that a
/// process takes the messages of the topic of this chat.
pub(super) struct OpenChat {
    home: PathBuf,
    id: String,
    lock: Option<ChatLock>,
    old_topic: Option<String>,
    watched: watch::Sender<Option<Watched>>,
}

impl OpenChat {
    pub(super) fn new(home: PathBuf) -> Self {
        Self {
            home,
            id: String::new(),
            lock: None,
            old_topic: None,
            watched: watch::channel(None).0,
        }
    }

    /// The chat for [`watch_topic`]. `None`: another terminal takes its messages.
    pub(super) fn watched(&self) -> watch::Receiver<Option<Watched>> {
        self.watched.subscribe()
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    /// Follow the chat of the app, whose history is `messages`. True when the chat changed.
    pub(super) fn follow(&mut self, id: &str, messages: &[Message]) -> bool {
        let changed = self.follow_id(id);
        if changed {
            self.old_topic = last_sent_topic(messages);
        }
        let watched = self.is_ours().then(|| Watched {
            id: self.id.clone(),
            old_topic: self.old_topic.clone(),
        });
        self.watched.send_if_modified(|current| {
            let differs = *current != watched;
            if differs {
                *current = watched;
            }
            differs
        });
        changed
    }

    fn follow_id(&mut self, id: &str) -> bool {
        let changed = self.id != id;
        if changed {
            self.id = id.to_owned();
            // The mark of the old chat goes first: one process holds one chat.
            self.lock = None;
        }
        // A terminal without the mark asks for it again at each call, one file open.
        // The other terminal can close the chat at any time.
        if self.lock.is_none() {
            self.lock = topic_store::lock_chat(&self.home, id).unwrap_or_else(|error| {
                if changed {
                    tracing::warn!(%error, "the chat is not marked as open: messages of its Telegram topic do not come");
                }
                None
            });
        }
        changed
    }

    /// False: another terminal has this chat open, and that one takes the messages.
    pub(super) fn is_ours(&self) -> bool {
        self.lock.is_some()
    }
}

/// One read of the topic of `chat`: the messages that a dead process of the chat took, then the
/// new ones. The first read gives a chat without a topic the topic of its last `hermes-rs send`;
/// the topic of another chat stays with that chat.
fn read_topic(
    home: &Path,
    chat: &Watched,
    first: bool,
) -> Result<(Vec<TopicMessage>, Vec<TopicMessage>), AgentError> {
    // A new connection for each read; keep one in the reader if the open shows in a profile.
    let store = TopicStore::open(home)?;
    let mut again = Vec::new();
    if first {
        if let Some(topic) = &chat.old_topic {
            if store.topics_of(&chat.id)?.is_empty() {
                let cwd = std::env::current_dir().unwrap_or_default();
                store.claim(topic, &chat.id, home, &cwd)?;
            }
        }
        again = store.unsaved(&chat.id)?;
    }
    Ok((again, store.take(&chat.id)?))
}

/// Read the topic of the open chat two times in a second and send its messages to the event
/// loop. The database is a file that another process can hold: no read runs on the thread that
/// draws the screen.
pub(super) fn watch_topic(
    home: PathBuf,
    chat: watch::Receiver<Option<Watched>>,
    events: mpsc::UnboundedSender<Event>,
) {
    tokio::spawn(async move {
        let mut read_for = None;
        let mut last_error = String::new();
        let mut tick = tokio::time::interval(POLL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        while !events.is_closed() {
            tick.tick().await;
            let Some(watched) = chat.borrow().clone() else {
                read_for = None;
                continue;
            };
            let first = read_for.as_ref() != Some(&watched);
            let (dir, of) = (home.clone(), watched.clone());
            let read = tokio::task::spawn_blocking(move || read_topic(&dir, &of, first)).await;
            let batches = match read {
                Ok(Ok((again, new))) => [(again, true), (new, false)],
                Ok(Err(error)) => {
                    // The same error comes two times in a second: one line for it is enough.
                    let error = error.to_string();
                    if error != last_error {
                        tracing::warn!(%error, "the Telegram topic of the chat is not read");
                        last_error = error;
                    }
                    continue;
                }
                Err(error) => {
                    tracing::warn!(%error, "the read of the Telegram topic failed");
                    continue;
                }
            };
            last_error.clear();
            for (messages, again) in batches {
                if !messages.is_empty() {
                    let chat = watched.id.clone();
                    let _ = events.send(Event::Topic {
                        chat,
                        messages,
                        again,
                    });
                }
            }
            read_for = Some(watched);
        }
    });
}

/// Tell the store that the chat is done with `messages`.
pub(super) fn confirm(home: &Path, messages: Vec<TopicMessage>) {
    if messages.is_empty() {
        return;
    }
    let home = home.to_path_buf();
    tokio::task::spawn_blocking(move || {
        if let Err(error) = TopicStore::open(&home).and_then(|store| store.confirm(&messages)) {
            tracing::warn!(%error, "messages of the Telegram topic are not confirmed: the chat can get them again");
        }
    });
}

/// What a message of the topic does at once, before the next turn.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Arrived {
    /// `/stop`: the turn ends.
    pub(super) stop: bool,
    /// The texts of `/steer TEXT`.
    pub(super) steer: Vec<String>,
    /// Replies to messages of sub-agents.
    pub(super) for_children: Vec<TopicMessage>,
    /// The chat needs these no more.
    pub(super) done: Vec<TopicMessage>,
}

/// The messages of the topic that wait for a turn of the chat.
#[derive(Default)]
pub(super) struct Inbox {
    /// True: a dead process took the message before, and the chat file can have it.
    waiting: Vec<(TopicMessage, bool)>,
    /// In a turn that did not end.
    given: Vec<TopicMessage>,
}

impl Inbox {
    /// Sort new messages. `running`: a turn of the chat runs.
    pub(super) fn arrive(
        &mut self,
        messages: Vec<TopicMessage>,
        again: bool,
        running: bool,
    ) -> Arrived {
        let mut arrived = Arrived::default();
        for mut message in messages {
            if message.child_id.is_some() {
                arrived.for_children.push(message);
                continue;
            }
            let text = message.text.trim();
            let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
            // In a group Telegram adds the name of the bot: `/stop@some_bot`.
            let command = word.split('@').next().unwrap_or_default().to_lowercase();
            let rest = rest.trim().to_owned();
            match command.as_str() {
                "/stop" => {
                    arrived.stop |= running;
                    let dropped = self.waiting.drain(..).map(|(message, _)| message);
                    arrived.done.extend(dropped);
                    arrived.done.push(message);
                }
                "/steer" if rest.is_empty() => arrived.done.push(message),
                "/steer" if running => {
                    arrived.steer.push(rest);
                    arrived.done.push(message);
                }
                "/steer" => {
                    message.text = rest;
                    self.waiting.push((message, again));
                }
                _ => self.waiting.push((message, again)),
            }
        }
        arrived
    }

    /// A reply to a sub-agent that ended: the chat gets it.
    pub(super) fn give_master(&mut self, message: TopicMessage, again: bool) {
        self.waiting.push((message, again));
    }

    pub(super) fn has_input(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// The input of the next turn, and the messages that the chat file of `history` has already.
    pub(super) fn take_input(
        &mut self,
        history: &[Message],
    ) -> (Option<String>, Vec<TopicMessage>) {
        // A match by text. A short text that repeats an old request of the topic is
        // taken as saved; put the id of the message into the chat file if that happens.
        let in_file = |text: &str| {
            history.iter().any(|message| {
                message.role == MessageRole::User
                    && message
                        .content
                        .as_deref()
                        .is_some_and(|saved| saved.contains(FROM_TOPIC) && saved.contains(text))
            })
        };
        let (mut texts, mut saved) = (Vec::new(), Vec::new());
        let today = chrono::Utc::now().date_naive();
        for (message, again) in self.waiting.drain(..) {
            if again && in_file(&message.text) {
                saved.push(message);
                continue;
            }
            // A request of another day can be out of date: the agent sees when it was sent.
            let sent = chrono::DateTime::from_timestamp(message.created_at, 0)
                .filter(|sent| message.created_at > 0 && sent.date_naive() != today)
                .map(|sent| format!("(sent {} UTC) ", sent.format("%Y-%m-%d %H:%M")))
                .unwrap_or_default();
            texts.push(match &message.child_id {
                Some(child) => format!(
                    "{sent}(a reply to the sub-agent {child}, which ended) {}",
                    message.text
                ),
                None => format!("{sent}{}", message.text),
            });
            self.given.push(message);
        }
        // One mark at the start: no line of the input is a shell command, a chat command or the
        // message of an agent.
        let input = (!texts.is_empty()).then(|| format!("{FROM_TOPIC} {}", texts.join("\n\n")));
        (input, saved)
    }

    /// Give each reply to the sub-agent that wrote the message. `tell` is false for a sub-agent
    /// that ended: the chat gets that reply. Returns the replies that a sub-agent took.
    pub(super) fn tell_children(
        &mut self,
        replies: Vec<TopicMessage>,
        again: bool,
        tell: impl Fn(&str, &str) -> bool,
    ) -> Vec<TopicMessage> {
        let mut told = Vec::new();
        for reply in replies {
            if tell(reply.child_id.as_deref().unwrap_or_default(), &reply.text) {
                told.push(reply);
            } else {
                self.give_master(reply, again);
            }
        }
        told
    }

    /// Give the first waiting message to an open question. `answer` gets its text and says
    /// what the question does with it. Returns that and the text.
    pub(super) fn answer_with<T>(
        &mut self,
        answer: impl FnOnce(&str) -> Option<T>,
    ) -> Option<(T, String)> {
        let found = answer(&self.waiting.first()?.0.text)?;
        let (message, _) = self.waiting.remove(0);
        let text = message.text.clone();
        self.given.push(message);
        Some((found, text))
    }

    /// The turn ended and its chat file is saved: the messages of the turn.
    pub(super) fn turn_done(&mut self) -> Vec<TopicMessage> {
        std::mem::take(&mut self.given)
    }

    /// The chat changed. The store keeps the messages for the old chat.
    pub(super) fn clear(&mut self) {
        self.waiting.clear();
        self.given.clear();
    }
}

fn delivered_topic(messages: &[Message], id: &str) -> Option<String> {
    let answer = messages
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some(id))?;
    let result: serde_json::Value = serde_json::from_str(answer.content.as_deref()?).ok()?;
    if result["status"] != "delivered" {
        return None;
    }
    topic_in(result["channel"].as_str()?)
}

/// The topic of the last delivery. A chat that is older
/// than the topic database has its topic only here.
pub(super) fn last_sent_topic(messages: &[Message]) -> Option<String> {
    messages.iter().enumerate().rev().find_map(|(at, message)| {
        message.tool_calls.iter().flatten().rev().find_map(|call| {
            if call.function.name == "send_message" {
                return delivered_topic(&messages[at..], &call.id);
            }
            let command = serde_json::from_str::<serde_json::Value>(&call.function.arguments)
                .ok()
                .and_then(|arguments| Some(arguments.get("command")?.as_str()?.to_owned()))?;
            let sends = ["hermes-rs send", "hermes send"].iter().any(|program| {
                command.match_indices(program).any(|(start, found)| {
                    command[start + found.len()..].starts_with(char::is_whitespace)
                })
            });
            if !sends {
                return None;
            }
            // `--new-topic` has only the chat in the command: its answer names the topic.
            topic_in(&command).or_else(|| {
                let answer = messages[at..]
                    .iter()
                    .find(|answer| answer.tool_call_id.as_deref() == Some(call.id.as_str()))?;
                topic_in(answer.content.as_deref()?)
            })
        })
    })
}

/// The final answer of the last turn of `messages`, for the topic `topic` of the chat. `None`:
/// the turn did not come to its end, gave no text, or the agent wrote to the topic itself.
pub(super) fn turn_report(messages: &[Message], finished: bool, topic: &str) -> Option<String> {
    if !finished {
        return None;
    }
    let start = messages
        .iter()
        .rposition(|message| message.role == hermes_core::MessageRole::User)?;
    let turn = &messages[start + 1..];
    // A message to the root of the chat goes into the topic too.
    let root = topic.split(':').next().unwrap_or(topic);
    let wrote_itself = turn
        .iter()
        .flat_map(|message| message.tool_calls.iter().flatten())
        .any(|call| match call.function.name.as_str() {
            "send_message" => delivered_topic(turn, &call.id).as_deref() == Some(topic),
            "terminal" => call
                .function
                .arguments
                .split("telegram:")
                .skip(1)
                .any(|rest| {
                    let end = rest
                        .find(|c: char| !(c.is_ascii_digit() || c == ':' || c == '-'))
                        .unwrap_or(rest.len());
                    rest[..end] == *topic || rest[..end] == *root
                }),
            _ => false,
        });
    let last = turn.last()?;
    let text = last.content.as_deref()?.trim();
    let is_answer = last.role == hermes_core::MessageRole::Assistant
        && last.tool_calls.as_ref().is_none_or(Vec::is_empty)
        && !text.is_empty();
    (is_answer && !wrote_itself).then(|| text.to_owned())
}

/// Send the final answer of a turn into the topic of the chat, with the mark of the agent, and
/// save it, so that a reply finds this chat. A failure goes to the screen.
pub(super) fn report_turn(
    config: std::sync::Arc<hermes_config::GatewayConfig>,
    chat: hermes_core::session_topic::SessionChat,
    messages: Vec<Message>,
    finished: bool,
    events: mpsc::UnboundedSender<Event>,
) {
    tokio::spawn(async move {
        if let Err(error) = send_turn_report(&config, chat, &messages, finished).await {
            let _ = events.send(Event::Message(error.to_string()));
        }
    });
}

/// The work of `report_turn`. An error names the topic that did not get the answer.
pub(super) async fn send_turn_report(
    config: &hermes_config::GatewayConfig,
    chat: hermes_core::session_topic::SessionChat,
    messages: &[Message],
    finished: bool,
) -> Result<(), AgentError> {
    let home = chat.home.clone().unwrap_or_else(hermes_config::hermes_home);
    let session = chat.session.clone();
    let topic = tokio::task::spawn_blocking(move || {
        Ok::<_, AgentError>(TopicStore::open(&home)?.topics_of(&session)?.pop())
    })
    .await;
    let Ok(Ok(Some(topic))) = topic else {
        return Ok(());
    };
    let Some(text) = turn_report(messages, finished, &topic) else {
        return Ok(());
    };
    let label = hermes_tools::agent_label::agent_label(&chat);
    let text = hermes_tools::agent_label::with_label(&label, &text);
    let adapter = crate::live_messaging::telegram_adapter_for_send(config);
    let to = format!("telegram:{topic}");
    let message_ids = match adapter {
        Ok(adapter) => crate::live_messaging::send_telegram_text(&adapter, &to, &text).await,
        Err(error) => Err(error),
    }
    .map_err(|error| AgentError::Gateway(format!("The answer did not reach {to}: {error}")))?;
    let sent = topic_store::Sent {
        address: topic,
        author: label,
        message_ids,
        text,
    };
    let saved = tokio::task::spawn_blocking(move || topic_store::record(&chat, &sent)).await;
    if !matches!(saved, Ok(Ok(true))) {
        tracing::warn!("the answer of the turn is in the topic, its id is not saved");
    }
    Ok(())
}

/// The first `telegram:CHAT:THREAD` of a private chat in `text`, without the prefix.
fn topic_in(text: &str) -> Option<String> {
    text.split("telegram:").skip(1).find_map(|rest| {
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == ':' || c == '-'))
            .unwrap_or(rest.len());
        topic_store::is_private_topic(&rest[..end]).then(|| rest[..end].to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_core::{FunctionCall, ToolCall};
    use hermes_tools::topic_store::chat_is_open;

    fn command(id: &str, command: &str) -> Message {
        Message::assistant_with_tool_calls(
            None,
            vec![ToolCall {
                id: id.to_owned(),
                function: FunctionCall {
                    name: "terminal".to_owned(),
                    arguments: serde_json::json!({ "command": command }).to_string(),
                },
            }],
        )
    }

    #[test]
    fn an_old_chat_takes_its_topic_from_the_last_send_command() {
        let history = [
            Message::user("write to telegram:1:1 please"),
            command("1", "hermes-rs send --to telegram:42:7 'first'"),
            Message::tool_result("1", "sent"),
            command("2", "echo telegram:5:5"),
            Message::tool_result("2", "telegram:5:5"),
        ];
        assert_eq!(last_sent_topic(&history).as_deref(), Some("42:7"));

        let home = tempfile::tempdir().unwrap();
        let owner = |topic: &str| {
            let store = TopicStore::open(home.path()).unwrap();
            store.owner(topic).unwrap().map(|owner| owner.session_id)
        };
        let first_read = |chat: &str, history: &[Message]| {
            let mut open = OpenChat::new(home.path().to_path_buf());
            open.follow(chat, history);
            let watched = open.watched().borrow().clone().unwrap();
            read_topic(home.path(), &watched, true).unwrap();
        };
        first_read("old", &history);
        assert_eq!(owner("42:7").as_deref(), Some("old"));
        // The topic of another chat stays with it, and a chat with a topic takes no second one.
        first_read("other", &history);
        assert_eq!(owner("42:7").as_deref(), Some("old"));
        first_read(
            "old",
            &[
                command("1", "hermes-rs send --to telegram:42:8 x"),
                Message::tool_result("1", "sent"),
            ],
        );
        assert_eq!(owner("42:8"), None);

        // A new topic: the command has only the chat, the answer of the command has the topic.
        let created = [
            command("1", "hermes-rs send --to telegram:42:7 'first'"),
            Message::tool_result("1", "sent"),
            command(
                "2",
                "hermes-rs send --to telegram:42 --new-topic 'Work' 'hi'",
            ),
            Message::tool_result("2", "sent to telegram:42:9"),
        ];
        assert_eq!(last_sent_topic(&created).as_deref(), Some("42:9"));

        // No topic: a group, a chat without a thread, a number that is too long, no send.
        for text in [
            "hermes-rs send --to telegram:-100:7 x",
            "hermes-rs send --to telegram:42 x",
            "hermes-rs send --to telegram:42:99999999999999999999999 x",
            "hermes-rs sendx --to telegram:42:7",
            "ls",
        ] {
            let history = [command("1", text), Message::tool_result("1", "ok")];
            assert_eq!(last_sent_topic(&history), None, "{text}");
        }
    }

    #[test]
    fn the_terminal_marks_its_chat_as_open_and_moves_the_mark_with_the_chat() {
        let home = tempfile::tempdir().unwrap();
        let mut first = OpenChat::new(home.path().to_path_buf());
        assert!(first.follow("a", &[]));
        assert!(first.is_ours());
        assert!(chat_is_open(home.path(), "a"));
        assert!(!first.follow("a", &[]));

        // One chat in two terminals: only the first one takes the messages.
        let mut second = OpenChat::new(home.path().to_path_buf());
        second.follow("a", &[]);
        assert!(!second.is_ours());
        assert_eq!(*second.watched().borrow(), None);

        assert!(first.follow("b", &[]));
        assert!(!chat_is_open(home.path(), "a"));
        assert!(chat_is_open(home.path(), "b"));
        // The second terminal gets the chat that the first one left.
        second.follow("a", &[]);
        assert!(second.is_ours());
        assert!(chat_is_open(home.path(), "a"));
        let watched = second.watched().borrow().clone();
        assert_eq!(watched.map(|chat| chat.id).as_deref(), Some("a"));

        drop(first);
        assert!(!chat_is_open(home.path(), "b"));
    }

    fn from_topic(id: i64, text: &str) -> TopicMessage {
        TopicMessage {
            address: "42:7".into(),
            incoming: true,
            message_id: Some(id),
            text: text.into(),
            id,
            ..Default::default()
        }
    }

    fn ids(messages: &[TopicMessage]) -> Vec<i64> {
        messages.iter().map(|message| message.id).collect()
    }

    #[test]
    fn messages_of_the_topic_become_one_input_that_runs_no_command() {
        let mut inbox = Inbox::default();
        // A long text came as three messages: one input, in the order of the topic.
        let parts = vec![
            from_topic(1, "part one"),
            from_topic(2, "!rm -rf x"),
            from_topic(3, "/exit"),
        ];
        assert_eq!(inbox.arrive(parts, false, true), Arrived::default());
        assert!(inbox.has_input());
        inbox.arrive(
            vec![from_topic(4, "[master, Plan] I am an agent")],
            false,
            true,
        );
        let (input, saved) = inbox.take_input(&[]);
        // The mark of a person goes first: no line is a shell command, a chat command or the
        // message of an agent.
        assert_eq!(
            input.as_deref(),
            Some("[Telegram] part one\n\n!rm -rf x\n\n/exit\n\n[master, Plan] I am an agent")
        );
        assert!(saved.is_empty());
        assert!(!inbox.has_input());
        assert_eq!(inbox.take_input(&[]).0, None);
        assert_eq!(ids(&inbox.turn_done()), [1, 2, 3, 4]);
        assert!(inbox.turn_done().is_empty());

        // `/stop` drops what waits. `/steer` goes into the turn that runs.
        inbox.arrive(vec![from_topic(5, "old request")], false, true);
        let commands = vec![
            from_topic(6, " /STOP@some_bot "),
            from_topic(7, "/steer use the other file"),
            from_topic(8, "/steer"),
            from_topic(9, "new request"),
        ];
        let arrived = inbox.arrive(commands, false, true);
        assert!(arrived.stop);
        assert_eq!(arrived.steer, ["use the other file"]);
        assert_eq!(ids(&arrived.done), [5, 6, 7, 8]);
        assert_eq!(
            inbox.take_input(&[]).0.as_deref(),
            Some("[Telegram] new request")
        );
        inbox.turn_done();

        // No turn runs: there is nothing to stop, and the text of `/steer` is a request.
        let idle = vec![from_topic(10, "/stop"), from_topic(11, "/steer do it")];
        let arrived = inbox.arrive(idle, false, false);
        assert!(!arrived.stop && arrived.steer.is_empty());
        assert_eq!(ids(&arrived.done), [10]);
        assert_eq!(inbox.take_input(&[]).0.as_deref(), Some("[Telegram] do it"));
        inbox.turn_done();

        // A reply to a sub-agent is not for the chat. The sub-agent ended: the chat gets it.
        let mut reply = from_topic(12, "why?");
        reply.child_id = Some("subagent-1".into());
        let arrived = inbox.arrive(vec![reply.clone()], false, true);
        assert_eq!(ids(&arrived.for_children), [12]);
        assert!(!inbox.has_input());
        inbox.give_master(reply, false);
        assert_eq!(
            inbox.take_input(&[]).0.as_deref(),
            Some("[Telegram] (a reply to the sub-agent subagent-1, which ended) why?")
        );
        inbox.turn_done();

        // A process took two messages and died. The chat file has the first one only.
        let history = [
            Message::user("in the file"),
            Message::user("[Telegram] in the file"),
            Message::assistant("not in the file"),
        ];
        let taken = vec![
            from_topic(13, "in the file"),
            from_topic(14, "not in the file"),
        ];
        inbox.arrive(taken, true, false);
        let (input, saved) = inbox.take_input(&history);
        assert_eq!(input.as_deref(), Some("[Telegram] not in the file"));
        assert_eq!(ids(&saved), [13]);
        // A new message with the text of an old one is a new request.
        inbox.arrive(vec![from_topic(15, "in the file")], false, false);
        let (input, saved) = inbox.take_input(&history);
        assert_eq!(input.as_deref(), Some("[Telegram] in the file"));
        assert!(saved.is_empty());

        // The chat changed: the messages of the old chat start no turn in the new one.
        inbox.arrive(vec![from_topic(16, "for the old chat")], false, false);
        inbox.clear();
        assert!(!inbox.has_input());
        assert!(inbox.turn_done().is_empty());
    }

    #[test]
    fn a_message_of_another_day_says_when_it_was_sent() {
        let mut inbox = Inbox::default();
        let mut old = from_topic(1, "deploy it");
        old.created_at = 1_750_000_000;
        let mut new = from_topic(2, "and test it");
        new.created_at = chrono::Utc::now().timestamp();
        inbox.arrive(vec![old, new], false, false);

        let (input, _) = inbox.take_input(&[]);
        assert_eq!(
            input.as_deref(),
            Some("[Telegram] (sent 2025-06-15 15:06 UTC) deploy it\n\nand test it")
        );
    }

    #[test]
    fn a_reply_goes_to_its_sub_agent_or_to_the_chat_and_a_text_answers_a_question() {
        let mut inbox = Inbox::default();
        let reply = |id, child: &str| TopicMessage {
            child_id: Some(child.into()),
            ..from_topic(id, "use the other file")
        };
        let arrived = inbox.arrive(vec![reply(1, "alive"), reply(2, "ended")], false, true);
        // A reply to a sub-agent does not interrupt the turn of the chat.
        assert!(!inbox.has_input());
        let told = inbox.tell_children(arrived.for_children, false, |child, text| {
            child == "alive" && text == "use the other file"
        });
        assert_eq!(ids(&told), [1]);
        // The sub-agent ended: the chat gets the text and sees for whom it was.
        let (input, _) = inbox.take_input(&[]);
        assert_eq!(
            input.as_deref(),
            Some("[Telegram] (a reply to the sub-agent ended, which ended) use the other file")
        );
        assert_eq!(ids(&inbox.turn_done()), [2]);

        // A question takes the first waiting text; the text is saved with the turn.
        inbox.arrive(
            vec![from_topic(3, "green"), from_topic(4, "and then stop")],
            false,
            true,
        );
        assert_eq!(inbox.answer_with(|_| None::<()>), None);
        let answered = inbox.answer_with(|text| Some(text.len()));
        assert_eq!(answered, Some((5, "green".to_owned())));
        assert_eq!(
            inbox.take_input(&[]).0.as_deref(),
            Some("[Telegram] and then stop")
        );
        assert_eq!(ids(&inbox.turn_done()), [3, 4]);
    }

    #[test]
    fn delivered_tool_report_suppresses_duplicate() {
        let mut call = command("c1", "");
        let function = &mut call.tool_calls.as_mut().unwrap()[0].function;
        function.name = "send_message".into();
        function.arguments = r#"{"platform":"telegram","message":"ok"}"#.into();
        let turn = [
            Message::user("check"),
            call,
            Message::tool_result("c1", r#"{"channel":"telegram:42:7","status":"delivered"}"#),
            Message::assistant("done"),
        ];
        assert_eq!(turn_report(&turn, true, "42:7"), None);
        assert_eq!(last_sent_topic(&turn).as_deref(), Some("42:7"));
    }

    #[test]
    fn only_a_finished_answer_goes_to_the_topic_and_only_one_time() {
        let asked = [Message::user("[Telegram] how is it?")];
        let with = |rest: &[Message]| [&asked[..], rest].concat();
        let answer = Message::assistant("All 5 tests pass.");

        let plain = with(&[
            command("c1", "cargo test"),
            Message::tool_result("c1", "ok"),
            answer.clone(),
        ]);
        assert_eq!(
            turn_report(&plain, true, "42:7").as_deref(),
            Some("All 5 tests pass.")
        );
        // The turn was stopped or the model declined: its last text is no answer.
        assert_eq!(turn_report(&plain, false, "42:7"), None);
        // The agent wrote into the topic, or into the root of its chat, in this turn.
        for sent in [
            "hermes-rs send --to telegram:42:7 done",
            "hermes-rs send --to telegram:42 done",
        ] {
            let twice = with(&[
                command("c1", sent),
                Message::tool_result("c1", "Sent"),
                answer.clone(),
            ]);
            assert_eq!(turn_report(&twice, true, "42:7"), None, "{sent}");
        }
        // A message to another chat, and a send of an earlier turn, hold nothing back.
        let other = with(&[
            command("c1", "hermes-rs send --to telegram:420:7 done"),
            answer.clone(),
        ]);
        assert!(turn_report(&other, true, "42:7").is_some());
        let earlier = [
            &[command("c0", "hermes-rs send --to telegram:42:7 start")][..],
            &plain[..],
        ]
        .concat();
        assert!(turn_report(&earlier, true, "42:7").is_some());
        // No answer text: nothing to send.
        assert_eq!(
            turn_report(&with(&[Message::assistant("  ")]), true, "42:7"),
            None
        );
        assert_eq!(
            turn_report(&with(&[command("c1", "ls")]), true, "42:7"),
            None
        );
        assert_eq!(turn_report(&[], true, "42:7"), None);
    }

    #[tokio::test]
    async fn an_answer_that_did_not_reach_the_topic_is_a_line_on_the_screen() {
        let home = tempfile::tempdir().unwrap();
        let store = TopicStore::open(home.path()).unwrap();
        store
            .claim("42:7", "a", home.path(), Path::new("/work"))
            .unwrap();
        let chat = |session: &str| hermes_core::session_topic::SessionChat {
            session: session.into(),
            home: Some(home.path().to_path_buf()),
            cwd: "/work".into(),
            telegram: false,
            note_key: None,
        };
        let turn = vec![
            Message::user("[Telegram] how is it?"),
            Message::assistant("Done."),
        ];
        // No bot token is set: the send fails before any request.
        let config = std::sync::Arc::new(hermes_config::GatewayConfig::default());
        let (events, mut shown) = mpsc::unbounded_channel();

        report_turn(
            config.clone(),
            chat("a"),
            turn.clone(),
            true,
            events.clone(),
        );

        let Some(Event::Message(line)) = shown.recv().await else {
            panic!("the failure gave no line");
        };
        assert!(line.contains("did not reach telegram:42:7"), "{line}");
        // A chat without a topic, and a turn without an answer, have nothing to send: no line.
        assert!(send_turn_report(&config, chat("b"), &turn, true)
            .await
            .is_ok());
        assert!(send_turn_report(&config, chat("a"), &turn, false)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn the_reader_gives_each_message_one_time_to_the_chat_that_owns_the_topic() {
        let home = tempfile::tempdir().unwrap();
        let store = TopicStore::open(home.path()).unwrap();
        let cwd = Path::new("/work");
        store.claim("42:7", "a", home.path(), cwd).unwrap();
        store.claim("42:8", "b", home.path(), cwd).unwrap();
        for (address, text) in [("42:7", "for a"), ("42:8", "for b")] {
            let mut message = from_topic(1, text);
            message.address = address.into();
            assert!(store.add(&message).unwrap());
        }
        // A process of the chat "a" took a message and died.
        let mut lost = from_topic(2, "taken before");
        lost.address = "42:7".into();
        store.add(&lost).unwrap();
        // The message 2 is taken, the message 1 of "a" is new again for this test.
        let taken = store.take("a").unwrap();
        assert_eq!(taken.len(), 2);
        store.confirm(&taken[..1]).unwrap();
        let mut new = from_topic(3, "new for a");
        new.address = "42:7".into();
        store.add(&new).unwrap();

        let mut open = OpenChat::new(home.path().to_path_buf());
        open.follow("a", &[]);
        let (events, mut got) = mpsc::unbounded_channel();
        watch_topic(home.path().to_path_buf(), open.watched(), events);
        async fn next(got: &mut mpsc::UnboundedReceiver<Event>) -> (String, Vec<String>, bool) {
            match got.recv().await {
                Some(Event::Topic {
                    chat,
                    messages,
                    again,
                }) => {
                    let texts = messages.into_iter().map(|message| message.text).collect();
                    (chat, texts, again)
                }
                _ => panic!("the reader sent another event"),
            }
        }
        assert_eq!(
            next(&mut got).await,
            ("a".into(), vec!["taken before".into()], true)
        );
        assert_eq!(
            next(&mut got).await,
            ("a".into(), vec!["new for a".into()], false)
        );

        // Another process holds the database: the reader waits, this thread does not.
        // The chat changed: its topic is read, the topic of the old chat is not.
        for (id, address, text) in [(4, "42:8", "after the wait"), (5, "42:7", "late for a")] {
            let mut message = from_topic(id, text);
            message.address = address.into();
            store.add(&message).unwrap();
        }
        open.follow("b", &[]);
        let holder = rusqlite::Connection::open(home.path().join("telegram_topics.db")).unwrap();
        holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
        for _ in 0..3 {
            tokio::time::sleep(POLL).await;
        }
        assert!(got.is_empty());
        holder.execute_batch("COMMIT").unwrap();
        drop(holder);
        let (chat, texts, again) = next(&mut got).await;
        assert_eq!((chat.as_str(), again), ("b", false));
        assert_eq!(texts, ["for b", "after the wait"]);
        for _ in 0..3 {
            tokio::time::sleep(POLL).await;
        }
        assert!(got.is_empty());
        let left: Vec<_> = store
            .take("a")
            .unwrap()
            .into_iter()
            .map(|m| m.text)
            .collect();
        assert_eq!(left, ["late for a"]);
    }
}
