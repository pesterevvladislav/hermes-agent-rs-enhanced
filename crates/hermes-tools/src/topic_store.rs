//! The Telegram topics of terminal chats: which chat owns a topic, and the messages in it.
//!
//! One bot token has one reader, the gateway. It puts a message for the topic of a terminal chat
//! here, and the process of that chat takes it from here. All profiles of a home share the bot,
//! so the file is in the root home. An address is `CHAT:THREAD`.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use hermes_core::session_topic::SessionChat;
use hermes_core::AgentError;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

const FILE: &str = "telegram_topics.db";

/// The longest text in a note of a read-only command. The output of a command has a limit too.
const MAX_NOTE_CHARS: usize = 2000;

/// The owner of a topic that the gateway serves with a session of its own.
const GATEWAY: &str = "";

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS topics (
        address TEXT PRIMARY KEY,
        session_id TEXT NOT NULL,
        home TEXT NOT NULL,
        cwd TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS topics_session ON topics(session_id);
    CREATE TABLE IF NOT EXISTS messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        address TEXT NOT NULL,
        incoming INTEGER NOT NULL,
        author TEXT NOT NULL,
        child_id TEXT,
        message_id INTEGER,
        reply_to INTEGER,
        text TEXT NOT NULL,
        waiting INTEGER NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS messages_address ON messages(address, message_id);
    CREATE INDEX IF NOT EXISTS messages_waiting ON messages(address) WHERE waiting = 1;
";

/// The terminal chat that owns a topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicOwner {
    pub address: String,
    pub session_id: String,
    /// The home of the profile of the chat.
    pub home: PathBuf,
    /// The work folder of the chat.
    pub cwd: PathBuf,
}

/// One message of a topic.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TopicMessage {
    pub address: String,
    /// Written by a person in Telegram, not by an agent.
    pub incoming: bool,
    /// The name of the person, or the label of the agent.
    pub author: String,
    /// The sub-agent that wrote the message, or the one whose message a person answers.
    pub child_id: Option<String>,
    /// The id of the message in Telegram.
    pub message_id: Option<i64>,
    pub reply_to: Option<i64>,
    pub text: String,
    /// The row of a saved message, for [`TopicStore::confirm`].
    pub id: i64,
    /// When the store got the message, in seconds of Unix time.
    pub created_at: i64,
}

/// A new incoming message.
const NEW: i64 = 1;
/// A process took the message and did not save it in its chat file yet.
const TAKEN: i64 = 2;

/// What an agent sent to Telegram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sent {
    /// `CHAT[:THREAD]`
    pub address: String,
    /// The label of the agent.
    pub author: String,
    /// Telegram splits a long text into more than one message.
    pub message_ids: Vec<i64>,
    pub text: String,
}

/// The mark of a chat that a terminal has open. The system drops it when the process ends.
#[derive(Debug)]
pub struct ChatLock {
    _file: File,
}

/// Mark the chat as open in this process. `None`: another process has it open.
pub fn lock_chat(home: &Path, chat_id: &str) -> Result<Option<ChatLock>, AgentError> {
    let path = lock_path(home, chat_id)?;
    let error = |e: std::io::Error| AgentError::Io(format!("{}: {e}", path.display()));
    hermes_core::private_file::append_private(&path, b"").map_err(error)?;
    let file = File::open(&path).map_err(error)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(ChatLock { _file: file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(error(e)),
    }
}

/// A process has the chat open. Writes nothing.
pub fn chat_is_open(home: &Path, chat_id: &str) -> bool {
    lock_path(home, chat_id)
        .ok()
        .and_then(|path| File::open(path).ok())
        .is_some_and(|file| matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)))
}

fn lock_path(home: &Path, chat_id: &str) -> Result<PathBuf, AgentError> {
    if !crate::agent_label::is_file_name(chat_id) {
        return Err(AgentError::Io(format!("'{chat_id}' is no id of a chat")));
    }
    Ok(home.join("locks").join(format!("{chat_id}.lock")))
}

/// Call before a command of `chat` creates a topic, and keep the answer until the topic is
/// saved. It waits for another such command of the chat, then refuses when the chat has a topic:
/// a chat has one topic, a reply in a second one would reach no chat.
pub fn one_new_topic(chat: &SessionChat) -> Result<Option<File>, AgentError> {
    let home = chat.home.clone().unwrap_or_else(hermes_config::hermes_home);
    let chat_id = chat.chat_id();
    if !crate::agent_label::is_file_name(chat_id) {
        return Err(AgentError::Io(format!("'{chat_id}' is no id of a chat")));
    }
    let path = home.join("locks").join(format!("{chat_id}.topic.lock"));
    // A read-only command cannot write the lock file or the database, it goes on
    // without the check. Its topic is saved by the agent process later.
    let lock = hermes_core::private_file::append_private(&path, b"")
        .ok()
        .and_then(|_| File::open(&path).ok());
    if let Some(file) = &lock {
        file.lock()
            .map_err(|e| AgentError::Io(format!("{}: {e}", path.display())))?;
    }
    let topics = TopicStore::open(&home).and_then(|store| store.topics_of(chat_id));
    match topics.unwrap_or_default().pop() {
        Some(topic) => Err(AgentError::Config(format!(
            "this chat has the topic telegram:{topic} already: send to it"
        ))),
        None => Ok(lock),
    }
}

/// Save what the agent of `chat` sent. `Ok(false)`: a reply to it will not reach the chat.
pub fn record(chat: &SessionChat, sent: &Sent) -> Result<bool, AgentError> {
    let home = chat.home.clone().unwrap_or_else(hermes_config::hermes_home);
    TopicStore::open(&home)?.record_sent(chat, sent)
}

/// [`record`] for a command that an agent runs. A read-only command cannot write the database:
/// it prints a note on stderr, and [`save_notes`] saves it in the agent process.
pub fn record_from_command(chat: &SessionChat, sent: Sent) -> Result<bool, AgentError> {
    let Some(key) = &chat.note_key else {
        return record(chat, &sent);
    };
    eprintln!("{}", note_line(key, sent)?);
    Ok(true)
}

fn note_line(key: &str, mut sent: Sent) -> Result<String, AgentError> {
    if let Some((cut, _)) = sent.text.char_indices().nth(MAX_NOTE_CHARS) {
        sent.text.truncate(cut);
    }
    let json = serde_json::to_vec(&sent).map_err(|e| AgentError::Io(e.to_string()))?;
    let data = base64::engine::general_purpose::STANDARD.encode(json);
    Ok(format!("{key}{data}"))
}

/// Save the notes in the output of a read-only command and take them out of the output.
pub fn save_notes(output: String) -> String {
    let Some(chat) = SessionChat::current() else {
        return output;
    };
    let Some(key) = chat.note_key.as_deref() else {
        return output;
    };
    let (rest, notes) = split_notes(key, &output);
    for sent in notes {
        match record(&chat, &sent) {
            Ok(true) => {}
            Ok(false) => {
                tracing::info!(address = %sent.address, "a reply in this topic does not reach the chat");
            }
            Err(e) => tracing::warn!("cannot save a sent Telegram message: {e}"),
        }
    }
    rest.unwrap_or(output)
}

/// The output without its notes (`None`: it has no note), and the notes.
fn split_notes(key: &str, output: &str) -> (Option<String>, Vec<Sent>) {
    let mut parts = output.split(key);
    let mut rest = parts.next().unwrap_or_default().to_string();
    let mut notes = Vec::new();
    let mut found = false;
    for part in parts {
        found = true;
        let end = part
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')))
            .unwrap_or(part.len());
        let (data, after) = part.split_at(end);
        let sent = base64::engine::general_purpose::STANDARD
            .decode(data)
            .ok()
            .and_then(|json| serde_json::from_slice(&json).ok());
        match sent {
            Some(sent) => notes.push(sent),
            None => tracing::warn!("a note about a sent Telegram message is damaged"),
        }
        // The output can be a JSON string: the end of the line is two characters there.
        rest.push_str(
            after
                .strip_prefix('\n')
                .or_else(|| after.strip_prefix("\\n"))
                .unwrap_or(after),
        );
    }
    (found.then_some(rest), notes)
}

/// A topic of a private chat: `CHAT:THREAD` with the positive id of a person. The topics of a
/// group belong to all its members.
pub fn is_private_topic(address: &str) -> bool {
    address.split_once(':').is_some_and(|(chat, thread)| {
        chat.parse::<i64>().is_ok_and(|id| id > 0) && thread.parse::<i64>().is_ok_and(|id| id > 0)
    })
}

pub struct TopicStore {
    conn: Connection,
}

fn failed(e: rusqlite::Error) -> AgentError {
    AgentError::Io(format!("{FILE}: {e}"))
}

impl TopicStore {
    /// The store of the root home of `home`. Creates the file, readable for the owner only.
    pub fn open(home: &Path) -> Result<Self, AgentError> {
        let path = hermes_config::root_home(home).join(FILE);
        // SQLite gives its side files the mode of the main file.
        hermes_core::private_file::append_private(&path, b"")
            .map_err(|e| AgentError::Io(format!("{}: {e}", path.display())))?;
        let conn = Connection::open(&path).map_err(failed)?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(failed)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(failed)?;
        conn.execute_batch(SCHEMA).map_err(failed)?;
        Ok(Self { conn })
    }

    /// Make `session_id` the owner of a free topic. `false`: the topic belongs to another chat.
    pub fn claim(
        &self,
        address: &str,
        session_id: &str,
        home: &Path,
        cwd: &Path,
    ) -> Result<bool, AgentError> {
        self.conn
            .execute(
                "INSERT INTO topics (address, session_id, home, cwd) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(address) DO UPDATE SET home = excluded.home, cwd = excluded.cwd
                 WHERE session_id = excluded.session_id",
                params![address, session_id, path_value(home), path_value(cwd)],
            )
            .map(|changed| changed > 0)
            .map_err(failed)
    }

    /// Keep a free topic for the gateway, so that no terminal chat takes it later.
    pub fn claim_for_gateway(&self, address: &str) -> Result<bool, AgentError> {
        self.claim(address, GATEWAY, Path::new(""), Path::new(""))
    }

    /// The terminal chat that owns `address`. `None`: the topic is free or of the gateway.
    pub fn owner(&self, address: &str) -> Result<Option<TopicOwner>, AgentError> {
        self.conn
            .query_row(
                "SELECT address, session_id, home, cwd FROM topics
                 WHERE address = ?1 AND session_id <> ?2",
                params![address, GATEWAY],
                owner_of_row,
            )
            .optional()
            .map_err(failed)
    }

    /// The topics of a chat, the newest last.
    pub fn topics_of(&self, session_id: &str) -> Result<Vec<String>, AgentError> {
        let mut query = self
            .conn
            .prepare_cached("SELECT address FROM topics WHERE session_id = ?1 ORDER BY rowid")
            .map_err(failed)?;
        let rows = query
            .query_map([session_id], |row| row.get(0))
            .map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    /// The chat is deleted: its topics have no owner, and their messages wait for no chat.
    pub fn release(&self, session_id: &str) -> Result<(), AgentError> {
        let topics = "SELECT address FROM topics WHERE session_id = ?1";
        for change in [
            format!("UPDATE messages SET waiting = 0 WHERE address IN ({topics})"),
            "DELETE FROM topics WHERE session_id = ?1".to_string(),
        ] {
            self.conn.execute(&change, [session_id]).map_err(failed)?;
        }
        Ok(())
    }

    /// The chat runs in another folder now.
    pub fn move_chat(&self, session_id: &str, home: &Path, cwd: &Path) -> Result<(), AgentError> {
        self.conn
            .execute(
                "UPDATE topics SET home = ?2, cwd = ?3 WHERE session_id = ?1",
                params![session_id, path_value(home), path_value(cwd)],
            )
            .map(drop)
            .map_err(failed)
    }

    /// Save a message. An incoming one waits until the chat takes it. `false`: the store has
    /// this incoming message of the topic already (a repeated or an edited update), nothing is
    /// saved.
    pub fn add(&self, message: &TopicMessage) -> Result<bool, AgentError> {
        self.conn
            .execute(
                "INSERT INTO messages
                 (address, incoming, author, child_id, message_id, reply_to, text, waiting, created_at)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?2, unixepoch()
                 WHERE NOT ?2 OR NOT EXISTS (
                     SELECT 1 FROM messages
                     WHERE address = ?1 AND message_id = ?5 AND incoming = 1)",
                params![
                    message.address,
                    message.incoming,
                    message.author,
                    message.child_id,
                    message.message_id,
                    message.reply_to,
                    message.text
                ],
            )
            .map(|added| added > 0)
            .map_err(failed)
    }

    /// The new messages of the chat, the oldest first. Each one is given out one time. It
    /// waits for [`Self::confirm`]: without it [`Self::unsaved`] gives it again.
    pub fn take(&self, session_id: &str) -> Result<Vec<TopicMessage>, AgentError> {
        let mut query = self
            .conn
            .prepare_cached(
                "UPDATE messages SET waiting = ?2
                 WHERE waiting = ?3 AND address IN (SELECT address FROM topics WHERE session_id = ?1)
                 RETURNING id, address, incoming, author, child_id, message_id, reply_to, text,
                           created_at",
            )
            .map_err(failed)?;
        let rows = query
            .query_map(params![session_id, TAKEN, NEW], message_of_row)
            .map_err(failed)?;
        let mut taken: Vec<TopicMessage> = rows.collect::<Result<_, _>>().map_err(failed)?;
        // `RETURNING` has no order of its own.
        taken.sort_by_key(|message| message.id);
        Ok(taken)
    }

    /// The chat file holds these messages now.
    pub fn confirm(&self, messages: &[TopicMessage]) -> Result<(), AgentError> {
        let mut query = self
            .conn
            .prepare_cached("UPDATE messages SET waiting = 0 WHERE id = ?1")
            .map_err(failed)?;
        for message in messages {
            query.execute([message.id]).map_err(failed)?;
        }
        Ok(())
    }

    /// The messages that a process of the chat took and did not confirm, the oldest first: that
    /// process ended before it saved them. The caller holds the lock of the chat.
    pub fn unsaved(&self, session_id: &str) -> Result<Vec<TopicMessage>, AgentError> {
        let mut query = self
            .conn
            .prepare_cached(
                "SELECT id, address, incoming, author, child_id, message_id, reply_to, text,
                        created_at
                 FROM messages
                 WHERE waiting = ?2 AND address IN (SELECT address FROM topics WHERE session_id = ?1)
                 ORDER BY id",
            )
            .map_err(failed)?;
        let rows = query
            .query_map(params![session_id, TAKEN], message_of_row)
            .map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    /// The topics with a message that no chat file holds yet.
    pub fn waiting(&self) -> Result<Vec<TopicOwner>, AgentError> {
        let mut query = self
            .conn
            .prepare_cached(
                "SELECT address, session_id, home, cwd FROM topics
                 WHERE session_id <> ?1
                   AND address IN (SELECT address FROM messages WHERE waiting <> 0)
                 ORDER BY rowid",
            )
            .map_err(failed)?;
        let rows = query.query_map([GATEWAY], owner_of_row).map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    /// The sub-agent that wrote the message `message_id`.
    pub fn child_of(&self, address: &str, message_id: i64) -> Result<Option<String>, AgentError> {
        self.conn
            .query_row(
                "SELECT child_id FROM messages
                 WHERE address = ?1 AND message_id = ?2 AND incoming = 0",
                params![address, message_id],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(failed)
    }

    /// The last `limit` messages in the topics of the chat, the oldest first.
    pub fn recent(&self, session_id: &str, limit: usize) -> Result<Vec<TopicMessage>, AgentError> {
        let mut query = self
            .conn
            .prepare_cached(
                "SELECT id, address, incoming, author, child_id, message_id, reply_to, text,
                        created_at
                 FROM messages
                 WHERE address IN (SELECT address FROM topics WHERE session_id = ?1)
                 ORDER BY id DESC LIMIT ?2",
            )
            .map_err(failed)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = query
            .query_map(params![session_id, limit], message_of_row)
            .map_err(failed)?;
        let mut found: Vec<TopicMessage> = rows.collect::<Result<_, _>>().map_err(failed)?;
        found.reverse();
        Ok(found)
    }

    /// Save what the agent of `chat` sent: the chat gets the topic when it is free, and a reply
    /// to the message of a sub-agent finds that sub-agent. `false`: a reply does not reach this
    /// chat, nothing is saved. The topic belongs to another chat, it is no topic of a private
    /// chat, or no terminal has the chat open (a cron job, a one-off question).
    pub fn record_sent(&self, chat: &SessionChat, sent: &Sent) -> Result<bool, AgentError> {
        if !is_private_topic(&sent.address) {
            return Ok(false);
        }
        let owned = if chat.telegram {
            self.claim_for_gateway(&sent.address)?
        } else {
            let home = chat.home.clone().unwrap_or_else(hermes_config::hermes_home);
            chat_is_open(&home, chat.chat_id())
                && self.claim(&sent.address, chat.chat_id(), &home, &chat.cwd)?
        };
        if !owned {
            return Ok(false);
        }
        // Each part of a long text can get the reply, the first one has the text.
        for (part, message_id) in sent.message_ids.iter().enumerate() {
            self.add(&TopicMessage {
                address: sent.address.clone(),
                author: sent.author.clone(),
                child_id: chat.child_id().map(str::to_string),
                message_id: Some(*message_id),
                text: if part == 0 { sent.text.as_str() } else { "" }.to_string(),
                ..TopicMessage::default()
            })?;
        }
        Ok(true)
    }
}

/// A path as a database value. A name that is no text goes in as its bytes: a name with a
/// replaced byte is another folder.
fn path_value(path: &Path) -> rusqlite::types::Value {
    match path.to_str() {
        Some(text) => text.to_string().into(),
        None => path.as_os_str().as_encoded_bytes().to_vec().into(),
    }
}

fn path_of_row(row: &rusqlite::Row<'_>, column: &str) -> rusqlite::Result<PathBuf> {
    let bytes = row.get_ref(column)?.as_bytes()?;
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(bytes).into()
    };
    #[cfg(not(unix))]
    let path = String::from_utf8_lossy(bytes).into_owned().into();
    Ok(path)
}

fn owner_of_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TopicOwner> {
    Ok(TopicOwner {
        address: row.get("address")?,
        session_id: row.get("session_id")?,
        home: path_of_row(row, "home")?,
        cwd: path_of_row(row, "cwd")?,
    })
}

fn message_of_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TopicMessage> {
    Ok(TopicMessage {
        address: row.get("address")?,
        incoming: row.get("incoming")?,
        author: row.get("author")?,
        child_id: row.get("child_id")?,
        message_id: row.get("message_id")?,
        reply_to: row.get("reply_to")?,
        text: row.get("text")?,
        id: row.get("id")?,
        created_at: row.get("created_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOLDER: &str = "/home/user/project";

    fn incoming(address: &str, text: &str) -> TopicMessage {
        TopicMessage {
            address: address.into(),
            incoming: true,
            author: "user".into(),
            text: text.into(),
            ..TopicMessage::default()
        }
    }

    fn sent(address: &str, message_ids: &[i64], text: &str) -> Sent {
        Sent {
            address: address.into(),
            author: "master".into(),
            message_ids: message_ids.into(),
            text: text.into(),
        }
    }

    fn texts(messages: Vec<TopicMessage>) -> Vec<String> {
        messages.into_iter().map(|m| m.text).collect()
    }

    #[test]
    fn a_topic_has_one_owner() {
        let dir = tempfile::tempdir().unwrap();
        let store = TopicStore::open(dir.path()).unwrap();
        let cwd = Path::new(FOLDER);
        assert!(store.claim("42:7", "a", dir.path(), cwd).unwrap());
        assert!(!store.claim("42:7", "b", dir.path(), cwd).unwrap());
        assert!(!store.claim_for_gateway("42:7").unwrap());
        // The same chat can come back from another folder.
        let moved = Path::new("/home/user/other");
        assert!(store.claim("42:7", "a", dir.path(), moved).unwrap());
        let owner = store.owner("42:7").unwrap().unwrap();
        assert_eq!(owner.session_id, "a");
        assert_eq!(owner.cwd, moved);

        // A topic of the gateway has no terminal chat and cannot get one.
        assert!(store.claim_for_gateway("42:8").unwrap());
        assert_eq!(store.owner("42:8").unwrap(), None);
        assert!(!store.claim("42:8", "a", dir.path(), cwd).unwrap());
        assert_eq!(store.topics_of("a").unwrap(), ["42:7"]);
    }

    #[test]
    fn a_deleted_chat_owns_no_topic_and_another_chat_gets_no_old_message() {
        let dir = tempfile::tempdir().unwrap();
        let store = TopicStore::open(dir.path()).unwrap();
        let cwd = Path::new(FOLDER);
        for (address, chat) in [("42:7", "a"), ("42:8", "b")] {
            assert!(store.claim(address, chat, dir.path(), cwd).unwrap());
            let message = TopicMessage {
                address: address.into(),
                incoming: true,
                message_id: Some(1),
                text: format!("for {chat}"),
                ..TopicMessage::default()
            };
            assert!(store.add(&message).unwrap());
        }

        store.release("a").unwrap();

        assert_eq!(store.owner("42:7").unwrap(), None);
        let waiting = store.waiting().unwrap();
        assert_eq!(waiting.len(), 1, "{waiting:?}");
        assert_eq!(waiting[0].session_id, "b");
        // The next chat of the topic does not get the request of the deleted chat.
        assert!(store.claim("42:7", "c", dir.path(), cwd).unwrap());
        assert!(store.take("c").unwrap().is_empty());
        assert_eq!(texts(store.take("b").unwrap()), ["for b"]);
    }

    #[test]
    fn each_message_reaches_its_chat_one_time() {
        let dir = tempfile::tempdir().unwrap();
        let writer = TopicStore::open(dir.path()).unwrap();
        // A profile reads the store of its root home.
        let reader = TopicStore::open(&dir.path().join("profiles").join("coder")).unwrap();
        let cwd = Path::new(FOLDER);
        writer.claim("42:7", "a", dir.path(), cwd).unwrap();
        writer.claim("42:8", "b", dir.path(), cwd).unwrap();
        for (address, text) in [("42:7", "one"), ("42:8", "other"), ("42:7", "two")] {
            writer.add(&incoming(address, text)).unwrap();
        }
        assert_eq!(writer.waiting().unwrap().len(), 2);
        let taken = reader.take("a").unwrap();
        assert_eq!(texts(taken.clone()), ["one", "two"]);
        assert!(reader.take("a").unwrap().is_empty());
        assert!(writer.take("a").unwrap().is_empty());
        // The chat waits until its file holds the messages.
        assert_eq!(writer.waiting().unwrap().len(), 2);
        reader.confirm(&taken).unwrap();
        assert_eq!(writer.waiting().unwrap()[0].session_id, "b");
        assert_eq!(texts(writer.take("b").unwrap()), ["other"]);
    }

    #[test]
    fn a_repeated_update_is_dropped_and_a_message_that_was_not_saved_comes_again() {
        let dir = tempfile::tempdir().unwrap();
        let store = TopicStore::open(dir.path()).unwrap();
        store
            .claim("42:7", "a", dir.path(), Path::new(FOLDER))
            .unwrap();
        let update = TopicMessage {
            message_id: Some(5),
            ..incoming("42:7", "do it")
        };
        // Telegram gives the same update again after a restart of the reader. An edit of an
        // old message has the id of that message.
        assert!(store.add(&update).unwrap());
        assert!(!store.add(&update).unwrap());
        let edited = TopicMessage {
            text: "do it now".into(),
            ..update.clone()
        };
        assert!(!store.add(&edited).unwrap());
        // The same id in another topic is another message.
        let other = TopicMessage {
            address: "42:8".into(),
            ..update.clone()
        };
        assert!(store.add(&other).unwrap());
        let taken = store.take("a").unwrap();
        assert_eq!(texts(taken.clone()), ["do it"]);
        assert!(taken[0].created_at > 0);
        // A second reader of the same chat gets nothing.
        assert!(store.take("a").unwrap().is_empty());

        // The process ended before it saved the chat: the message still waits.
        assert_eq!(store.waiting().unwrap().len(), 1);
        let next = TopicStore::open(dir.path()).unwrap();
        assert_eq!(texts(next.unsaved("a").unwrap()), ["do it"]);
        assert!(next.unsaved("b").unwrap().is_empty());

        // The chat file has the message: it comes no more, and its update stays known.
        next.confirm(&taken).unwrap();
        assert!(next.unsaved("a").unwrap().is_empty());
        assert!(next.waiting().unwrap().is_empty());
        assert!(!next.add(&update).unwrap());
    }

    #[test]
    fn a_sent_message_keeps_its_writer() {
        let dir = tempfile::tempdir().unwrap();
        let store = TopicStore::open(dir.path()).unwrap();
        let chat = |session: &str| SessionChat {
            session: session.into(),
            home: Some(dir.path().into()),
            cwd: FOLDER.into(),
            telegram: false,
            note_key: None,
        };
        let child = chat("a::subagent-1");
        // A chat that no terminal has open cannot take a topic.
        assert!(!store
            .record_sent(&child, &sent("42:7", &[10, 11], "done"))
            .unwrap());
        let _a = lock_chat(dir.path(), "a").unwrap().unwrap();
        let _b = lock_chat(dir.path(), "b").unwrap().unwrap();
        assert!(store
            .record_sent(&child, &sent("42:7", &[10, 11], "done"))
            .unwrap());
        assert!(store
            .record_sent(&chat("a"), &sent("42:7", &[12], "plan"))
            .unwrap());
        assert!(!store
            .record_sent(&chat("b"), &sent("42:7", &[13], "mine"))
            .unwrap());
        // The root of a chat and the topic of a group have no owner.
        for address in ["42", "-1001:7", "@news"] {
            assert!(!store
                .record_sent(&chat("a"), &sent(address, &[14], "news"))
                .unwrap());
        }

        // The topic belongs to the chat, not to its sub-agent.
        assert_eq!(store.owner("42:7").unwrap().unwrap().session_id, "a");
        assert_eq!(
            store.child_of("42:7", 11).unwrap().as_deref(),
            Some("subagent-1")
        );
        assert_eq!(store.child_of("42:7", 12).unwrap(), None);
        assert_eq!(store.child_of("42:7", 13).unwrap(), None);
        assert_eq!(store.child_of("42:8", 11).unwrap(), None);
        // A sent message waits for nobody.
        assert!(store.take("a").unwrap().is_empty());
        assert_eq!(texts(store.recent("a", 2).unwrap()), ["", "plan"]);
        assert!(store.recent("b", 5).unwrap().is_empty());
    }

    #[test]
    fn a_chat_is_open_in_one_process() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!chat_is_open(dir.path(), "a"));
        let first = lock_chat(dir.path(), "a").unwrap().unwrap();
        assert!(chat_is_open(dir.path(), "a"));
        assert!(!chat_is_open(dir.path(), "b"));
        assert!(lock_chat(dir.path(), "a").unwrap().is_none());
        drop(first);
        assert!(!chat_is_open(dir.path(), "a"));
        assert!(lock_chat(dir.path(), "a").unwrap().is_some());
        // An id is no path.
        assert!(lock_chat(dir.path(), "../a").is_err());
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the lock keeps HERMES_HOME for this test until it ends
    async fn a_read_only_command_leaves_its_message_to_the_agent_process() {
        use hermes_core::{read_only::READ_ONLY_COMMANDS, session_scope::SESSION};
        let dir = tempfile::tempdir().unwrap();
        let _home = crate::approval::HomeScope::set(dir.path());
        let _open = lock_chat(dir.path(), "a").unwrap().unwrap();
        let output = READ_ONLY_COMMANDS
            .scope(
                true,
                SESSION.scope("a::subagent-1".into(), async {
                    let key = SessionChat::current().unwrap().note_key.unwrap();
                    let line = note_line(&key, sent("42:7", &[10], "план")).unwrap();
                    let other = "0".repeat(32);
                    // The terminal tool can give the output as JSON.
                    let text =
                        serde_json::json!({ "stderr": format!("a\n{line}\nb\n{other}e30=") });
                    (save_notes(text.to_string()), other)
                }),
            )
            .await;
        let (output, other) = output;
        assert_eq!(
            output,
            serde_json::json!({ "stderr": format!("a\nb\n{other}e30=") }).to_string()
        );
        let store = TopicStore::open(dir.path()).unwrap();
        assert_eq!(texts(store.recent("a", 5).unwrap()), ["план"]);
        assert_eq!(
            store.child_of("42:7", 10).unwrap().as_deref(),
            Some("subagent-1")
        );
        // A command that can write files has no key: its output stays.
        let plain = SESSION
            .scope("a".into(), async { save_notes("text".into()) })
            .await;
        assert_eq!(plain, "text");
    }

    /// A name with a changed byte is another folder: the chat must start in its own one.
    #[cfg(unix)]
    #[test]
    fn a_folder_with_a_name_that_is_no_text_stays_the_same_folder() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let store = TopicStore::open(dir.path()).unwrap();
        let cwd = Path::new(std::ffi::OsStr::from_bytes(b"/work/\xff"));
        store.claim("42:7", "a", dir.path(), cwd).unwrap();
        assert_eq!(store.owner("42:7").unwrap().unwrap().cwd, cwd);
        store.move_chat("a", cwd, Path::new(FOLDER)).unwrap();
        assert_eq!(store.owner("42:7").unwrap().unwrap().home, cwd);
    }

    /// A note is one line of a command: a long text is cut by characters and keeps the ids, and
    /// a damaged note leaves the output of the command whole.
    #[test]
    fn a_long_note_keeps_its_ids_and_a_damaged_note_keeps_the_output() {
        let long = "я".repeat(MAX_NOTE_CHARS + 5);
        let line = note_line("KEY", sent("42:7", &[10, 11], &long)).unwrap();
        let (rest, notes) = split_notes("KEY", &format!("a\n{line}\nb"));
        assert_eq!(rest.as_deref(), Some("a\nb"));
        assert_eq!(notes[0].message_ids, [10, 11]);
        assert_eq!(notes[0].text.chars().count(), MAX_NOTE_CHARS);

        let (rest, notes) = split_notes("KEY", "a\nKEY!!\nb");
        assert_eq!(rest.as_deref(), Some("a\n!!\nb"));
        assert!(notes.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_of_the_home_can_read_the_messages() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = TopicStore::open(dir.path()).unwrap();
        store.add(&incoming("42:7", "private")).unwrap();
        for name in [FILE.to_string(), format!("{FILE}-wal")] {
            let mode = std::fs::metadata(dir.path().join(&name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
    }
}
