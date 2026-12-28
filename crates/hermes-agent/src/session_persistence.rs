//! Session persistence — save and load conversation sessions.
//!
//! Provides SQLite-backed session storage with FTS5 indexing for search,
//! human-readable markdown session logs, and trajectory format for RL training.
//!
//! Corresponds to Python `run_agent.py`'s `_persist_session`, `_save_session_log`,
//! and `_save_trajectory` methods.

use std::path::{Path, PathBuf};

use chrono::Utc;
use hermes_core::{AgentError, Message, MessageRole};

// ---------------------------------------------------------------------------
// SessionPersistence
// ---------------------------------------------------------------------------

/// Join leading consecutive system messages (Python `_cached_system_prompt` / Anthropic prefix parity for persistence).
pub fn leading_system_prompt_for_persist(messages: &[Message]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for m in messages {
        if m.role != MessageRole::System {
            break;
        }
        if let Some(c) = m
            .content
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(c.to_string());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// The stored columns of one message: role, content, tool_call_id, tool_calls, reasoning_content,
/// reasoning_signature, finish_reason, sent_at, images (JSON, `None` without pictures).
type MessageRow = [Option<String>; 9];

fn message_row(msg: &Message) -> MessageRow {
    let role = match msg.role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    };
    [
        Some(role.to_string()),
        msg.content.clone(),
        msg.tool_call_id.clone(),
        msg.tool_calls
            .as_ref()
            .map(|tc| serde_json::to_string(tc).unwrap_or_default()),
        msg.reasoning_content.clone(),
        msg.reasoning_signature.clone(),
        msg.finish_reason.clone(),
        msg.sent_at.clone(),
        (!msg.images.is_empty()).then(|| serde_json::to_string(&msg.images).unwrap_or_default()),
    ]
}

/// The version of the schema, kept in `PRAGMA user_version`: a database that has it needs no
/// schema statements. Raise it when the schema changes. A database of another build may say a
/// higher number; it keeps working. The honor tables have their own
/// version (`HONOR_SCHEMA_VERSION`), created at the first use of honor.
const SCHEMA_VERSION: i64 = 1;

/// The columns that were added to the tables after their first version.
const COLUMNS: [(&str, &str, &str); 6] = [
    ("sessions", "system_prompt", "TEXT"),
    ("messages", "reasoning_content", "TEXT"),
    ("messages", "reasoning_signature", "TEXT"),
    ("messages", "finish_reason", "TEXT"),
    ("messages", "sent_at", "TEXT"),
    ("messages", "images", "TEXT"),
];

/// The version of the honor tables, kept in the table `honor_schema`.
const HONOR_SCHEMA_VERSION: i64 = 1;

/// Manages session persistence to SQLite and markdown log files.
pub struct SessionPersistence {
    /// Path to the SQLite database file.
    db_path: PathBuf,
    /// Directory for session log files.
    sessions_dir: PathBuf,
    /// Directory for trajectory files.
    trajectories_dir: PathBuf,
}

impl SessionPersistence {
    /// Create a new persistence manager rooted at the given hermes home directory.
    pub fn new(hermes_home: impl AsRef<Path>) -> Self {
        let home = hermes_home.as_ref();
        Self {
            db_path: home.join("sessions.db"),
            sessions_dir: home.join("sessions"),
            trajectories_dir: home.join("trajectories"),
        }
    }

    /// Ensure the SQLite database and tables exist.
    pub fn ensure_db(&self) -> Result<(), AgentError> {
        self.open().map(drop)
    }

    /// The one connection of an operation, with the tables of this build. rusqlite already
    /// makes it wait 5 s for a lock.
    pub(crate) fn open(&self) -> Result<rusqlite::Connection, AgentError> {
        if let Some(parent) = self.db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AgentError::Io(format!("Failed to create db directory: {e}")))?;
        }

        let conn = rusqlite::Connection::open(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|e| AgentError::Io(format!("Failed to read sessions db: {e}")))?;
        if version < SCHEMA_VERSION {
            Self::create_schema(&conn, true)?;
        } else if version > SCHEMA_VERSION && !Self::schema_is_complete(&conn)? {
            // Another build made this database: it keeps its version, but the
            // tables and columns of this build must exist.
            Self::create_schema(&conn, false)?;
        }
        Ok(conn)
    }

    fn schema_is_complete(conn: &rusqlite::Connection) -> Result<bool, AgentError> {
        for (table, column, _) in COLUMNS {
            let known = conn
                .prepare(&format!("PRAGMA table_info({table})"))
                .and_then(|mut stmt| {
                    stmt.query_map([], |row| row.get::<_, String>(1))?
                        .collect::<Result<Vec<_>, _>>()
                })
                .map_err(|e| AgentError::Io(format!("Failed to read {table}: {e}")))?;
            if !known.iter().any(|name| name == column) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Makes the tables and columns of this build. `mark` also sets the schema version and
    /// the WAL mode; a database of a newer build keeps its version.
    fn create_schema(conn: &rusqlite::Connection, mark: bool) -> Result<(), AgentError> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                model TEXT,
                platform TEXT DEFAULT 'cli',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                title TEXT,
                message_count INTEGER DEFAULT 0,
                system_prompt TEXT
            );

            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT,
                tool_call_id TEXT,
                tool_calls TEXT,
                created_at TEXT NOT NULL,
                FOREIGN KEY (session_id) REFERENCES sessions(id)
            );

            CREATE INDEX IF NOT EXISTS idx_messages_session
                ON messages(session_id);

            CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                content,
                session_id UNINDEXED,
                role UNINDEXED,
                content='messages',
                content_rowid='id'
            );

            CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
                INSERT INTO messages_fts(rowid, content, session_id, role)
                VALUES (new.id, new.content, new.session_id, new.role);
            END;",
        )
        .map_err(|e| AgentError::Io(format!("Failed to create tables: {e}")))?;

        for (table, column, kind) in COLUMNS {
            Self::add_column(conn, table, column, kind)?;
        }
        hermes_tools::backends::session_search::ensure_fts_delete_trigger(conn)
            .map_err(|e| AgentError::Io(format!("Failed to clean the search index: {e}")))?;

        if !mark {
            return Ok(());
        }

        // WAL lets readers and one writer work at the same time. The mode stays in the file;
        // the switch fails while another connection holds it, and then the schema keeps its
        // old version, so that the next call tries again.
        match conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0)) {
            Ok(mode) if mode == "wal" => {
                conn.pragma_update(None, "user_version", SCHEMA_VERSION)
                    .map_err(|e| AgentError::Io(format!("Failed to mark the schema: {e}")))?
            }
            Ok(mode) => tracing::warn!("sessions.db keeps its {mode} journal"),
            Err(e) => tracing::warn!("sessions.db keeps its rollback journal: {e}"),
        }

        Ok(())
    }

    fn add_column(
        conn: &rusqlite::Connection,
        table: &str,
        column: &str,
        kind: &str,
    ) -> Result<(), AgentError> {
        let add = format!("ALTER TABLE {table} ADD COLUMN {column} {kind}");
        if let Err(e) = conn.execute(&add, []) {
            if !e.to_string().contains("duplicate column") {
                return Err(AgentError::Io(format!(
                    "Failed to migrate {table}.{column}: {e}"
                )));
            }
        }
        Ok(())
    }

    /// The connection of the honor code: the tables of honor are created at the first call,
    /// so that a database that never saw honor has none. Their version is kept apart from the
    /// schema of the sessions, in the table `honor_schema`.
    pub(crate) fn open_honor(&self) -> Result<rusqlite::Connection, AgentError> {
        let conn = self.open()?;
        let known: Option<i64> = conn
            .query_row("SELECT version FROM honor_schema", [], |row| row.get(0))
            .ok();
        if known.unwrap_or(0) < HONOR_SCHEMA_VERSION {
            Self::create_honor_schema(&conn)?;
        }
        Ok(conn)
    }

    fn create_honor_schema(conn: &rusqlite::Connection) -> Result<(), AgentError> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS honor_facts (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                event_id TEXT NOT NULL UNIQUE,
                session_id TEXT NOT NULL,
                action_id TEXT NOT NULL,
                result_id TEXT NOT NULL,
                agent_id TEXT NOT NULL,
                project_id TEXT,
                effort TEXT NOT NULL,
                rule_id TEXT NOT NULL,
                rule_version INTEGER NOT NULL,
                rule_group TEXT NOT NULL,
                rule_specificity INTEGER NOT NULL,
                rule_weight INTEGER NOT NULL,
                related_result_id TEXT,
                corrects INTEGER NOT NULL DEFAULT 0,
                occurred_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_honor_facts_session
                ON honor_facts(session_id);

            CREATE TABLE IF NOT EXISTS honor_queue (
                fact_seq INTEGER PRIMARY KEY,
                queued_at TEXT NOT NULL,
                FOREIGN KEY (fact_seq) REFERENCES honor_facts(seq)
            );

            CREATE TABLE IF NOT EXISTS honor_state (
                session_id TEXT PRIMARY KEY,
                steps TEXT NOT NULL DEFAULT '',
                score INTEGER NOT NULL DEFAULT 0,
                blocked INTEGER NOT NULL DEFAULT 0,
                paused INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS honor_debts (
                session_id TEXT NOT NULL,
                event_id TEXT NOT NULL,
                rule_id TEXT NOT NULL,
                reason TEXT NOT NULL,
                opened_ms INTEGER NOT NULL,
                closed_ms INTEGER,
                lesson_file TEXT,
                announced INTEGER NOT NULL DEFAULT 0,
                repeat INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (session_id, event_id)
            );

            CREATE TABLE IF NOT EXISTS honor_reminded (
                session_id TEXT NOT NULL,
                lesson_key TEXT NOT NULL,
                PRIMARY KEY (session_id, lesson_key)
            );

            CREATE TABLE IF NOT EXISTS honor_schema (version INTEGER NOT NULL);",
        )
        .map_err(|e| AgentError::Io(format!("Failed to create honor tables: {e}")))?;
        Self::add_column(conn, "honor_state", "tracker", "TEXT")?;
        Self::add_column(
            conn,
            "honor_state",
            "pause_fired",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        conn.execute_batch(&format!(
            "DELETE FROM honor_schema; INSERT INTO honor_schema (version) VALUES ({HONOR_SCHEMA_VERSION});"
        ))
        .map_err(|e| AgentError::Io(format!("Failed to mark the honor tables: {e}")))?;
        Ok(())
    }

    /// Persist a session's messages to SQLite.
    pub fn persist_session(
        &self,
        session_id: &str,
        messages: &[Message],
        model: Option<&str>,
        platform: Option<&str>,
        title: Option<&str>,
        system_prompt: Option<&str>,
    ) -> Result<(), AgentError> {
        let mut conn = self.open()?;
        // One transaction: the old history stays until the new one is complete, and another
        // process cannot write between the delete and the inserts.
        let conn = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| AgentError::Io(format!("Failed to lock sessions db: {e}")))?;

        let now = Utc::now().to_rfc3339();

        // Upsert session record
        conn.execute(
            "INSERT INTO sessions (id, model, platform, created_at, updated_at, title, message_count, system_prompt)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                updated_at = ?4,
                message_count = ?6,
                title = COALESCE(?5, sessions.title),
                system_prompt = COALESCE(?7, sessions.system_prompt)",
            rusqlite::params![
                session_id,
                model.unwrap_or("unknown"),
                platform.unwrap_or("cli"),
                now,
                title,
                messages.len() as i64,
                system_prompt,
            ],
        )
        .map_err(|e| AgentError::Io(format!("Failed to upsert session: {e}")))?;

        // Batch insert messages
        self.flush_messages_to_session_db(&conn, session_id, messages)?;

        conn.commit()
            .map_err(|e| AgentError::Io(format!("Failed to save session: {e}")))
    }

    /// Write the messages that the database does not have yet. The rows that already match
    /// the history stay. From the first difference on (compression, rollback) they are replaced.
    fn flush_messages_to_session_db(
        &self,
        conn: &rusqlite::Connection,
        session_id: &str,
        messages: &[Message],
    ) -> Result<(), AgentError> {
        let stored = Self::stored_rows(conn, session_id)
            .map_err(|e| AgentError::Io(format!("Failed to read old messages: {e}")))?;
        let same = stored
            .iter()
            .zip(messages)
            .take_while(|((_, row), message)| *row == message_row(message))
            .count();
        if let Some((first_changed, _)) = stored.get(same) {
            conn.execute(
                "DELETE FROM messages WHERE session_id = ?1 AND id >= ?2",
                rusqlite::params![session_id, first_changed],
            )
            .map_err(|e| AgentError::Io(format!("Failed to clear old messages: {e}")))?;
        }

        let now = Utc::now().to_rfc3339();

        let mut stmt = conn
            .prepare(
                "INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, created_at,
                                       reasoning_content, reasoning_signature, finish_reason,
                                       sent_at, images)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )
            .map_err(|e| AgentError::Io(format!("Failed to prepare insert: {e}")))?;

        for msg in &messages[same..] {
            let [role, content, tool_call_id, tool_calls, reasoning, signature, finish, sent_at, images] =
                message_row(msg);
            stmt.execute(rusqlite::params![
                session_id,
                role,
                content,
                tool_call_id,
                tool_calls,
                now,
                reasoning,
                signature,
                finish,
                sent_at,
                images,
            ])
            .map_err(|e| AgentError::Io(format!("Failed to insert message: {e}")))?;
        }

        Ok(())
    }

    /// The rows of a session with their ids, in the order of the history.
    fn stored_rows(
        conn: &rusqlite::Connection,
        session_id: &str,
    ) -> rusqlite::Result<Vec<(i64, MessageRow)>> {
        let mut stmt = conn.prepare(
            "SELECT id, role, content, tool_call_id, tool_calls,
                    reasoning_content, reasoning_signature, finish_reason, sent_at, images
             FROM messages WHERE session_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(rusqlite::params![session_id], |row| {
            let mut columns = MessageRow::default();
            for (i, column) in columns.iter_mut().enumerate() {
                *column = row.get(i + 1)?;
            }
            Ok((row.get(0)?, columns))
        })?;
        rows.collect()
    }

    /// Save a human-readable session log as markdown.
    pub fn save_session_log(
        &self,
        session_id: &str,
        messages: &[Message],
        model: Option<&str>,
    ) -> Result<PathBuf, AgentError> {
        std::fs::create_dir_all(&self.sessions_dir)
            .map_err(|e| AgentError::Io(format!("Failed to create sessions dir: {e}")))?;

        let timestamp = Utc::now().format("%Y-%m-%d_%H%M%S");
        let filename = format!("{timestamp}-{session_id}.md");
        let path = self.sessions_dir.join(&filename);

        let mut content = String::new();
        content.push_str(&format!("# Session: {session_id}\n\n"));
        if let Some(m) = model {
            content.push_str(&format!("Model: {m}\n"));
        }
        content.push_str(&format!(
            "Date: {}\n\n---\n\n",
            Utc::now().format("%Y-%m-%d %H:%M:%S UTC")
        ));

        for msg in messages {
            let role_label = match msg.role {
                MessageRole::System => "🔧 System",
                MessageRole::User => "👤 User",
                MessageRole::Assistant => "🤖 Assistant",
                MessageRole::Tool => "🔨 Tool",
            };

            content.push_str(&format!("### {role_label}\n\n"));

            if let Some(ref text) = msg.content {
                content.push_str(text);
                content.push_str("\n\n");
            }

            if let Some(ref tool_calls) = msg.tool_calls {
                for tc in tool_calls {
                    content.push_str(&format!(
                        "**Tool call:** `{}({})`\n\n",
                        tc.function.name, tc.function.arguments
                    ));
                }
            }
        }

        std::fs::write(&path, &content)
            .map_err(|e| AgentError::Io(format!("Failed to write session log: {e}")))?;

        Ok(path)
    }

    /// Save messages in trajectory format for RL training.
    pub fn save_trajectory(
        &self,
        session_id: &str,
        messages: &[Message],
        user_query: &str,
        completed: bool,
    ) -> Result<PathBuf, AgentError> {
        std::fs::create_dir_all(&self.trajectories_dir)
            .map_err(|e| AgentError::Io(format!("Failed to create trajectories dir: {e}")))?;

        let timestamp = Utc::now().format("%Y-%m-%d_%H%M%S");
        let filename = format!("{timestamp}-{session_id}.json");
        let path = self.trajectories_dir.join(&filename);

        let trajectory = serde_json::json!({
            "session_id": session_id,
            "user_query": user_query,
            "completed": completed,
            "timestamp": Utc::now().to_rfc3339(),
            "messages": messages,
            "turn_count": messages.iter().filter(|m| m.role == MessageRole::Assistant).count(),
        });

        let json_str = serde_json::to_string_pretty(&trajectory)
            .map_err(|e| AgentError::Io(format!("Failed to serialize trajectory: {e}")))?;

        std::fs::write(&path, &json_str)
            .map_err(|e| AgentError::Io(format!("Failed to write trajectory: {e}")))?;

        Ok(path)
    }

    /// Load persisted full system prompt for prefix-cache continuity (Python `sessions.system_prompt`).
    pub fn get_system_prompt(&self, session_id: &str) -> Result<Option<String>, AgentError> {
        let conn = self.open()?;
        let mut stmt = conn
            .prepare("SELECT system_prompt FROM sessions WHERE id = ?1")
            .map_err(|e| AgentError::Io(format!("Failed to prepare query: {e}")))?;
        match stmt.query_row(rusqlite::params![session_id], |r| {
            r.get::<_, Option<String>>(0)
        }) {
            Ok(s) => Ok(s.filter(|t| !t.trim().is_empty())),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(AgentError::Io(format!("Failed to read system_prompt: {e}"))),
        }
    }

    /// Load a previous session from SQLite.
    pub fn load_session(&self, session_id: &str) -> Result<Vec<Message>, AgentError> {
        // Also adds the columns that an older database does not have yet.
        let conn = self.open()?;

        let mut stmt = conn
            .prepare(
                "SELECT role, content, tool_call_id, tool_calls,
                        reasoning_content, reasoning_signature, finish_reason, sent_at, images
                 FROM messages
                 WHERE session_id = ?1
                 ORDER BY id ASC",
            )
            .map_err(|e| AgentError::Io(format!("Failed to prepare query: {e}")))?;

        let messages = stmt
            .query_map(rusqlite::params![session_id], |row| {
                let role_str: String = row.get(0)?;
                let content: Option<String> = row.get(1)?;
                let tool_call_id: Option<String> = row.get(2)?;
                let tool_calls_json: Option<String> = row.get(3)?;

                let role = match role_str.as_str() {
                    "system" => MessageRole::System,
                    "user" => MessageRole::User,
                    "assistant" => MessageRole::Assistant,
                    "tool" => MessageRole::Tool,
                    _ => MessageRole::User,
                };

                let tool_calls = tool_calls_json.and_then(|json| serde_json::from_str(&json).ok());

                Ok(Message {
                    role,
                    content,
                    tool_calls,
                    tool_call_id,
                    name: None,
                    reasoning_content: row.get(4)?,
                    cache_control: None,
                    reasoning_signature: row.get(5)?,
                    finish_reason: row.get(6)?,
                    sent_at: row.get(7)?,
                    images: row
                        .get::<_, Option<String>>(8)?
                        .and_then(|json| serde_json::from_str(&json).ok())
                        .unwrap_or_default(),
                })
            })
            .map_err(|e| AgentError::Io(format!("Failed to query messages: {e}")))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| AgentError::Io(format!("Failed to read messages: {e}")))?;

        Ok(messages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_core::Message;

    #[test]
    fn test_persist_and_load_session() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());

        let messages = vec![
            Message::system("You are helpful"),
            Message::user("Hello"),
            Message::assistant("Hi there!"),
        ];

        sp.persist_session(
            "test-session-1",
            &messages,
            Some("gpt-4o"),
            None,
            Some("Test"),
            Some("cached system blob"),
        )
        .unwrap();

        assert_eq!(
            sp.get_system_prompt("test-session-1").unwrap().as_deref(),
            Some("cached system blob")
        );

        let loaded = sp.load_session("test-session-1").unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].role, MessageRole::System);
        assert_eq!(loaded[1].content.as_deref(), Some("Hello"));
        assert_eq!(loaded[2].content.as_deref(), Some("Hi there!"));
    }

    #[test]
    fn test_save_session_log() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());

        let messages = vec![Message::user("What is 2+2?"), Message::assistant("4")];

        let path = sp
            .save_session_log("log-test", &messages, Some("gpt-4o"))
            .unwrap();

        assert!(path.exists());
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("What is 2+2?"));
        assert!(content.contains("👤 User"));
        assert!(content.contains("🤖 Assistant"));
    }

    #[test]
    fn test_save_trajectory() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());

        let messages = vec![
            Message::user("Build a website"),
            Message::assistant("Sure, I'll help with that."),
        ];

        let path = sp
            .save_trajectory("traj-test", &messages, "Build a website", true)
            .unwrap();

        assert!(path.exists());
        let content = std::fs::read_to_string(&path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(parsed["completed"], true);
        assert_eq!(parsed["user_query"], "Build a website");
    }

    #[test]
    fn test_load_nonexistent_session() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());
        sp.ensure_db().unwrap();

        let loaded = sp.load_session("nonexistent").unwrap();
        assert!(loaded.is_empty());
    }

    #[test]
    fn a_failed_write_keeps_the_old_history() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());
        let old = vec![Message::user("first"), Message::assistant("second")];
        sp.persist_session("s", &old, None, None, None, None)
            .unwrap();
        rusqlite::Connection::open(tmp.path().join("sessions.db"))
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fail_boom BEFORE INSERT ON messages WHEN new.content = 'boom'
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
            .unwrap();

        let new = vec![Message::user("third"), Message::assistant("boom")];
        assert!(sp
            .persist_session("s", &new, None, None, None, None)
            .is_err());

        let loaded = sp.load_session("s").unwrap();
        let text: Vec<_> = loaded.iter().filter_map(|m| m.content.as_deref()).collect();
        assert_eq!(text, ["first", "second"]);
    }

    #[test]
    fn the_session_database_uses_wal() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());
        sp.persist_session("s", &[Message::user("hi")], None, None, None, None)
            .unwrap();
        let mode: String = rusqlite::Connection::open(tmp.path().join("sessions.db"))
            .unwrap()
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn thoughts_signature_and_finish_reason_survive_a_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());
        let mut answer = Message::assistant("done");
        answer.reasoning_content = Some("let me see".into());
        answer.reasoning_signature = Some("sig-1".into());
        answer.finish_reason = Some("length".into());
        answer.sent_at = Some("Wed 2026-12-23 04:00:00 +00:00".into());
        sp.persist_session("s", std::slice::from_ref(&answer), None, None, None, None)
            .unwrap();

        assert_eq!(sp.load_session("s").unwrap(), vec![answer]);
    }

    #[test]
    fn pictures_survive_a_reload_and_old_rows_load_without_them() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());
        let mut with = Message::user("look");
        with.images = vec![hermes_core::ImageAttachment {
            path: "/home/user/images/abc.png".into(),
            media_type: "image/png".into(),
        }];
        sp.persist_session(
            "img",
            &[Message::user("old"), with.clone()],
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let loaded = sp.load_session("img").unwrap();
        assert!(loaded[0].images.is_empty());
        assert_eq!(loaded[1].images, with.images);
        // A message without pictures serializes as before.
        let json = serde_json::to_string(&loaded[0]).unwrap();
        assert!(!json.contains("images"), "{json}");
        // An old json file without the field loads.
        let old: Message = serde_json::from_str(r#"{"role":"user","content":"x"}"#).unwrap();
        assert!(old.images.is_empty());
    }

    #[test]
    fn test_persist_replaces_messages() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());

        let messages1 = vec![Message::user("First")];
        sp.persist_session("replace-test", &messages1, None, None, None, None)
            .unwrap();

        let messages2 = vec![
            Message::user("First"),
            Message::assistant("Response"),
            Message::user("Second"),
        ];
        sp.persist_session("replace-test", &messages2, None, None, None, None)
            .unwrap();

        let loaded = sp.load_session("replace-test").unwrap();
        assert_eq!(loaded.len(), 3);
    }

    fn database(sp: &SessionPersistence) -> rusqlite::Connection {
        sp.ensure_db().unwrap();
        rusqlite::Connection::open(&sp.db_path).unwrap()
    }

    /// Rows of the search index that hold `word`.
    fn indexed(sp: &SessionPersistence, word: &str) -> i64 {
        database(sp)
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                [word],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[test]
    fn the_search_index_drops_deleted_messages() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());
        sp.persist_session("s", &[Message::user("zebra")], None, None, None, None)
            .unwrap();
        sp.persist_session("s", &[Message::user("giraffe")], None, None, None, None)
            .unwrap();
        assert_eq!(indexed(&sp, "zebra"), 0);
        assert_eq!(indexed(&sp, "giraffe"), 1);
    }

    #[test]
    fn an_old_database_gets_its_search_index_rebuilt_once() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());
        sp.persist_session("s", &[Message::user("zebra")], None, None, None, None)
            .unwrap();
        // A database of the build before: no delete trigger, so the index kept the row.
        database(&sp)
            .execute_batch(
                "DROP TRIGGER messages_ad; DELETE FROM messages; PRAGMA user_version = 0;",
            )
            .unwrap();
        assert_eq!(indexed(&sp, "zebra"), 0);
    }

    /// The row ids of a session, in the order of the history.
    fn row_ids(sp: &SessionPersistence) -> Vec<i64> {
        let conn = database(sp);
        let mut stmt = conn
            .prepare("SELECT id FROM messages WHERE session_id = 's' ORDER BY id")
            .unwrap();
        let ids = stmt.query_map([], |row| row.get(0)).unwrap();
        ids.map(Result::unwrap).collect()
    }

    #[test]
    fn a_save_writes_only_the_messages_that_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());
        let save = |messages: &[Message]| {
            sp.persist_session("s", messages, None, None, None, None)
                .unwrap();
        };
        let history = [
            Message::user("one"),
            Message::assistant("two"),
            Message::user("three"),
        ];
        save(&history[..2]);
        let first = row_ids(&sp);

        save(&history);
        assert_eq!(row_ids(&sp)[..2], first[..]);

        // A compressed or rolled back history replaces the rows from the first change on.
        let rolled_back = [Message::user("one"), Message::user("other")];
        save(&rolled_back);
        assert_eq!(row_ids(&sp)[0], first[0]);
        let loaded = sp.load_session("s").unwrap();
        let texts: Vec<_> = loaded.iter().filter_map(|m| m.content.as_deref()).collect();
        assert_eq!(texts, ["one", "other"]);
    }

    #[test]
    fn a_database_of_another_build_gets_the_missing_columns() {
        let tmp = tempfile::tempdir().unwrap();
        // The tables as an older build made them, marked with a higher version.
        let conn = rusqlite::Connection::open(tmp.path().join("sessions.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, model TEXT, platform TEXT DEFAULT 'cli',
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL, title TEXT,
                message_count INTEGER DEFAULT 0);
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL,
                role TEXT NOT NULL, content TEXT, tool_call_id TEXT, tool_calls TEXT,
                created_at TEXT NOT NULL);
             PRAGMA user_version = 5;",
        )
        .unwrap();
        drop(conn);

        let sp = SessionPersistence::new(tmp.path());
        let mut thought = Message::assistant("answer");
        thought.reasoning_content = Some("thinking".into());
        thought.finish_reason = Some("stop".into());
        sp.persist_session(
            "dev",
            &[Message::user("hi"), thought],
            None,
            None,
            None,
            Some("sys"),
        )
        .unwrap();

        let loaded = sp.load_session("dev").unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[1].reasoning_content.as_deref(), Some("thinking"));
        assert_eq!(loaded[1].finish_reason.as_deref(), Some("stop"));
        assert_eq!(sp.get_system_prompt("dev").unwrap().as_deref(), Some("sys"));
    }

    #[test]
    fn a_ready_database_gets_no_schema_statements_again() {
        let tmp = tempfile::tempdir().unwrap();
        let sp = SessionPersistence::new(tmp.path());
        sp.ensure_db().unwrap();
        database(&sp)
            .execute_batch("DROP INDEX idx_messages_session")
            .unwrap();
        sp.persist_session("s", &[Message::user("hi")], None, None, None, None)
            .unwrap();
        let indexes: i64 = database(&sp)
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_messages_session'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexes, 0);
    }
}
