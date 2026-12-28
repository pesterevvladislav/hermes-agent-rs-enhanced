//! A chat whose terminal is closed. The bot starts `hermes chat --resume=ID --from-topic`, and
//! that process runs one turn of the chat for the messages that wait in its topic.

use std::future::Future;
use std::path::Path;

use hermes_core::{AgentError, AgentResult, Message};
use hermes_tools::topic_store::{self, TopicStore};

use super::topic_inbox::{send_turn_report, Inbox};
use crate::commands::{read_session_file, save_session, SessionParts, SessionRead};

/// What the turn left in the chat.
#[derive(Debug)]
pub(crate) struct Continued {
    /// The id under which the chat is saved.
    pub id: String,
    pub messages: Vec<Message>,
    /// The model gave a whole answer.
    pub finished: bool,
}

/// Run one turn of the saved chat `id` of `home` for the messages of its topic. `run` gets the
/// history with the new request and gives the result of the agent.
///
/// `None`: a terminal has the chat open, or no message waits.
pub(crate) async fn continue_chat<F, Fut>(
    home: &Path,
    id: &str,
    model: &str,
    language: &str,
    run: F,
) -> Result<Option<Continued>, AgentError>
where
    F: FnOnce(Vec<Message>) -> Fut,
    Fut: Future<Output = Result<AgentResult, AgentError>>,
{
    // One process writes the chat file: a terminal that has the chat open reads the topic itself.
    let Some(_lock) = topic_store::lock_chat(home, id)? else {
        return Ok(None);
    };
    let sessions = home.join("sessions");
    // The file is read before a message is taken: a deleted chat keeps its messages waiting,
    // and no empty chat appears under its id.
    let loaded = match read_session_file(&sessions, id)? {
        SessionRead::Refused(why) => return Err(AgentError::Config(why)),
        SessionRead::Loaded(loaded) => *loaded,
    };
    let store = TopicStore::open(home)?;
    let mut inbox = Inbox::default();
    let mut done = Vec::new();
    // First the messages that a dead process took, then the new ones.
    for (messages, again) in [(store.unsaved(id)?, true), (store.take(id)?, false)] {
        let arrived = inbox.arrive(messages, again, false);
        done.extend(arrived.done);
        // No sub-agent runs in a new process: the chat gets each reply to a sub-agent.
        inbox.tell_children(arrived.for_children, again, |_, _| false);
    }
    let (input, saved) = inbox.take_input(&loaded.messages);
    done.extend(saved);
    store.confirm(&done)?;
    let Some(input) = input else {
        return Ok(None);
    };

    let mut messages = loaded.messages;
    messages.push(Message::user(&input));
    let result = run(messages.clone()).await;
    let finished = match &result {
        Ok(result) => {
            messages.clone_from(&result.messages);
            result.finished_naturally && !result.interrupted
        }
        // The request stays in the chat although the turn failed.
        Err(_) => false,
    };
    let (mut id, mut stamp) = (loaded.id, loaded.stamp);
    let parts = SessionParts {
        model,
        // The load never reads the personality of a file.
        personality: None,
        title: loaded.title.as_deref(),
        goal: loaded.goal.as_ref(),
        active_plan: loaded.active_plan.as_ref(),
        messages: &messages,
        // A chat of the terminal: in a messenger only an admin loads it.
        owner: None,
    };
    save_session(
        &mut id,
        &mut stamp,
        &[],
        &sessions,
        language,
        &parts,
        &mut Vec::new(),
    )?;
    // The chat file has the messages now: they never come again.
    store.confirm(&inbox.turn_done())?;
    result?;
    Ok(Some(Continued {
        id,
        messages,
        finished,
    }))
}

/// `hermes chat --resume=ID --from-topic`: one turn of the closed chat `id`, then the answer goes
/// to its topic. An error ends the process: the bot that started it tells the topic.
pub(crate) async fn run_from_topic<F, Fut>(
    config: &hermes_config::GatewayConfig,
    id: &str,
    model: &str,
    run: F,
) -> Result<(), AgentError>
where
    F: FnOnce(Vec<Message>) -> Fut,
    Fut: Future<Output = Result<AgentResult, AgentError>>,
{
    let home = crate::app::config_home(config);
    let language = config.display.language.as_deref().unwrap_or_default();
    let Some(continued) = continue_chat(&home, id, model, language, run).await? else {
        return Ok(());
    };
    let chat = hermes_core::session_topic::SessionChat {
        session: continued.id,
        home: Some(home),
        cwd: std::env::current_dir().unwrap_or_default(),
        telegram: false,
        note_key: None,
    };
    send_turn_report(config, chat, &continued.messages, continued.finished).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_tools::topic_store::TopicMessage;

    fn save(home: &Path, id: &str, messages: &[Message]) {
        let (mut id, mut stamp) = (id.to_owned(), None);
        let parts = SessionParts {
            model: "m",
            personality: None,
            title: Some("Plan"),
            goal: None,
            active_plan: None,
            messages,
            owner: None,
        };
        let sessions = home.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        save_session(
            &mut id,
            &mut stamp,
            &[],
            &sessions,
            "",
            &parts,
            &mut Vec::new(),
        )
        .unwrap();
    }

    fn texts(home: &Path, id: &str) -> Vec<String> {
        let SessionRead::Loaded(loaded) = read_session_file(&home.join("sessions"), id).unwrap()
        else {
            panic!("the chat {id} is not saved");
        };
        let text = |message: &Message| message.content.clone().unwrap_or_default();
        loaded.messages.iter().map(text).collect()
    }

    fn incoming(store: &TopicStore, id: i64, text: &str) {
        let message = TopicMessage {
            address: "42:7".into(),
            incoming: true,
            author: "1".into(),
            message_id: Some(id),
            text: text.into(),
            ..Default::default()
        };
        assert!(store.add(&message).unwrap());
    }

    async fn answer(mut messages: Vec<Message>) -> Result<AgentResult, AgentError> {
        messages.push(Message::assistant("done"));
        Ok(AgentResult {
            messages,
            finished_naturally: true,
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn the_messages_of_a_closed_chat_run_one_turn_that_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        save(
            home,
            "a",
            &[Message::user("hi"), Message::assistant("hello")],
        );
        let store = TopicStore::open(home).unwrap();
        store.claim("42:7", "a", home, Path::new("/work")).unwrap();
        // Twenty messages make one turn. A text that starts with `--` is text.
        incoming(&store, 1, "--help me");
        for number in 2..=20 {
            incoming(&store, number, &format!("part {number}"));
        }

        // A terminal has the chat open: it reads the topic itself.
        let open = topic_store::lock_chat(home, "a").unwrap().unwrap();
        let none = continue_chat(home, "a", "m", "", answer).await.unwrap();
        assert!(none.is_none());
        assert_eq!(texts(home, "a"), ["hi", "hello"]);
        drop(open);

        let continued = continue_chat(home, "a", "m", "", answer).await.unwrap();
        let continued = continued.expect("the turn ran");
        assert!(continued.finished);
        assert_eq!(continued.id, "a");
        let saved = texts(home, "a");
        assert_eq!(saved.len(), 4);
        assert!(saved[2].starts_with("[Telegram] --help me\n\npart 2\n\n"));
        assert!(saved[2].ends_with("part 20"));
        assert_eq!(saved[3], "done");
        // The chat lock is free again, and each message is done: no second turn.
        assert!(!topic_store::chat_is_open(home, "a"));
        assert!(store.unsaved("a").unwrap().is_empty());
        let none = continue_chat(home, "a", "m", "", answer).await.unwrap();
        assert!(none.is_none());
        // The chat that ran without a terminal keeps its topic, and a terminal that opens it
        // again gets the same one.
        assert_eq!(store.topics_of("a").unwrap(), ["42:7"]);
        assert!(store.claim("42:7", "a", home, Path::new("/work")).unwrap());

        // A turn that failed keeps the request in the chat, and the request does not come again.
        incoming(&store, 21, "again");
        let failed = |_| async { Err(AgentError::LlmApi("no model".into())) };
        let error = continue_chat(home, "a", "m", "", failed).await.unwrap_err();
        assert!(error.to_string().contains("no model"));
        assert_eq!(texts(home, "a")[4], "[Telegram] again");
        assert!(store.unsaved("a").unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_deleted_chat_is_an_error_and_no_new_chat() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let store = TopicStore::open(home).unwrap();
        store
            .claim("42:7", "gone", home, Path::new("/work"))
            .unwrap();
        incoming(&store, 1, "do it");

        let error = continue_chat(home, "gone", "m", "", answer)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not found"), "{error}");
        assert!(!home.join("sessions/gone.json").exists());
        // The message waits: the caller reports the error and ends the wait.
        assert_eq!(store.take("gone").unwrap().len(), 1);
    }
}
