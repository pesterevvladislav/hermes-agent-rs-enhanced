//! Real session search backend using rusqlite with FTS5.

use async_trait::async_trait;
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tokio::task::JoinSet;

use crate::tools::session_search::SessionSearchBackend;
use hermes_core::ToolError;

/// Deleted messages leave the search index too (https://sqlite.org/fts5.html). The run that
/// adds this trigger also rebuilds the index, which still holds the rows deleted before it.
pub fn ensure_fts_delete_trigger(conn: &Connection) -> rusqlite::Result<()> {
    let known: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'trigger' AND name = 'messages_ad')",
        [],
        |row| row.get(0),
    )?;
    if known {
        return Ok(());
    }
    conn.execute_batch(
        "BEGIN IMMEDIATE;
         CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
             INSERT INTO messages_fts(messages_fts, rowid, content, session_id, role)
             VALUES ('delete', old.id, old.content, old.session_id, old.role);
         END;
         INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');
         COMMIT;",
    )
}

const MAX_SESSION_CHARS: usize = 100_000;
const MAX_SUMMARY_TOKENS: usize = 10_000;
const HIDDEN_SESSION_SOURCES: &[&str] = &["tool", "internal"];

/// Longest query, as in the Python original.
const MAX_QUERY_CHARS: usize = 2_048;

/// The answer to a query without a hit.
const NO_HITS: &str = "No matching sessions found. All words must be in one message by default: \
    broaden with OR (alpha OR beta), use a quoted phrase for an exact match, exclude with NOT, \
    or match the start of a word with deploy*.";

/// Real session search backend using SQLite FTS5.
pub struct SqliteSessionSearchBackend {
    conn: Mutex<Connection>,
    /// The folder where the terminal app saves each chat as `<id>.json`.
    chats_dir: PathBuf,
}

fn is_operator(unit: &str) -> bool {
    matches!(unit, "AND" | "OR" | "NOT")
}

/// The words and the quoted phrases of a query in the FTS5 syntax. Each one is quoted, so that
/// `ABC-123` or `TODO:` is text and not syntax. AND, OR, NOT between two words and a `*` at the
/// end of a word keep their meaning.
fn match_units(query: &str) -> Vec<String> {
    let query: String = query.chars().take(MAX_QUERY_CHARS).collect();
    let parts: Vec<&str> = query.split('"').collect();
    let mut units: Vec<String> = Vec::new();
    let has_text = |text: &str| text.chars().any(char::is_alphanumeric);
    for (i, part) in parts.iter().enumerate() {
        // A quote without its pair opens no phrase.
        if i % 2 == 1 && i + 1 < parts.len() {
            if has_text(part) {
                units.push(format!("\"{part}\""));
            }
            continue;
        }
        for word in part.split_whitespace() {
            if is_operator(word) {
                if units.last().is_some_and(|unit| is_operator(unit)) {
                    units.pop();
                }
                if !units.is_empty() {
                    units.push(word.to_string());
                }
            } else if has_text(word) {
                let star = if word.ends_with('*') { "*" } else { "" };
                units.push(format!("\"{}\"{star}", word.trim_end_matches('*')));
            }
        }
    }
    if units.last().is_some_and(|unit| is_operator(unit)) {
        units.pop();
    }
    units
}

/// The query for sessions with any of the words. `None` for one word, and for a query where
/// the user already chose OR or NOT.
fn any_word_query(units: &[String]) -> Option<String> {
    if units.iter().any(|unit| unit == "OR" || unit == "NOT") {
        return None;
    }
    let words: Vec<&str> = units
        .iter()
        .map(String::as_str)
        .filter(|unit| *unit != "AND")
        .collect();
    (words.len() > 1).then(|| words.join(" OR "))
}

/// The messages of a chat file of the terminal app. `None` for another JSON file of the same
/// folder: only the terminal app writes the roles with a capital letter.
fn chat_messages(chat: &Value) -> Option<&Vec<Value>> {
    let messages = chat["messages"].as_array()?;
    let is_chat = !messages.is_empty()
        && messages.iter().all(|message| {
            matches!(
                message["role"].as_str(),
                Some("System" | "User" | "Assistant" | "Tool")
            )
        });
    is_chat.then_some(messages)
}

/// The calls of the search in a chat. Their answers repeat the query and the text of other
/// chats: as hits they would hide the real ones.
fn search_calls(messages: &[Value]) -> HashSet<&str> {
    messages
        .iter()
        .filter_map(|message| message["tool_calls"].as_array())
        .flatten()
        .filter(|call| call["name"] == "session_search")
        .filter_map(|call| call["id"].as_str())
        .collect()
}

/// The time of the first message with a time, in the format of the database.
fn chat_start(messages: &[Value]) -> Option<String> {
    let sent_at = messages.iter().find_map(|m| m["sent_at"].as_str())?;
    chrono::DateTime::parse_from_str(sent_at, "%a %Y-%m-%d %H:%M:%S %:z")
        .ok()
        .map(|time| time.to_utc().to_rfc3339())
}

/// The session is not in the database, or it is there as the import wrote it. After a write
/// of another program (the server continued the chat) the file does not replace it.
fn is_ours(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT NOT EXISTS(
             SELECT 1 FROM sessions s LEFT JOIN session_files f ON f.session_id = s.id
             WHERE s.id = ?1 AND s.updated_at IS NOT f.updated_at)",
        [id],
        |row| row.get(0),
    )
}

fn forget_chat(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM messages WHERE session_id = ?1", [id])?;
    conn.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
    conn.execute("DELETE FROM session_files WHERE session_id = ?1", [id])?;
    Ok(())
}

/// Bring the chat files of the terminal app into the database: new and changed files are read,
/// the chats of deleted files go. `current` is not read: it changes with each step, and the
/// search leaves it out.
fn import_chats(conn: &mut Connection, dir: &Path, current: Option<&str>) -> rusqlite::Result<()> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    let mut files = HashMap::new();
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok((modified, len)) =
            std::fs::metadata(&path).and_then(|meta| Ok((meta.modified()?, meta.len())))
        else {
            continue;
        };
        let updated_at = chrono::DateTime::<chrono::Utc>::from(modified).to_rfc3339();
        files.insert(
            id.to_string(),
            (path, format!("{updated_at} {len}"), updated_at),
        );
    }

    let known: HashMap<String, String> = conn
        .prepare("SELECT session_id, stamp FROM session_files")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;

    for id in known.keys().filter(|id| !files.contains_key(*id)) {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if is_ours(&tx, id)? {
            forget_chat(&tx, id)?;
        }
        tx.commit()?;
    }

    for (id, (path, stamp, updated_at)) in files {
        if known.get(&id) == Some(&stamp) || current == Some(id.as_str()) || !is_ours(conn, &id)? {
            continue;
        }
        let chat: Value = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !is_ours(&tx, &id)? {
            continue;
        }
        forget_chat(&tx, &id)?;
        // A file that is no chat is remembered too, so that it is read one time only.
        tx.execute(
            "INSERT INTO session_files (session_id, stamp, updated_at) VALUES (?1, ?2, ?3)",
            [&id, &stamp, &updated_at],
        )?;
        if let Some(messages) = chat_messages(&chat) {
            tx.execute(
                "INSERT INTO sessions (id, model, platform, created_at, updated_at, title, message_count)
                 VALUES (?1, ?2, 'cli', ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    id,
                    chat["session_info"]["model"].as_str(),
                    chat_start(messages).unwrap_or_else(|| updated_at.clone()),
                    updated_at,
                    chat["title"].as_str(),
                    messages.len() as i64,
                ],
            )?;
            let mut insert = tx.prepare(
                "INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let searches = search_calls(messages);
            for message in messages {
                let answers = message["tool_call_id"].as_str();
                let is_search = answers.is_some_and(|call| searches.contains(call));
                insert.execute(rusqlite::params![
                    id,
                    message["role"].as_str().map(str::to_lowercase),
                    message["content"].as_str().filter(|_| !is_search),
                    answers,
                    message.get("tool_calls").map(Value::to_string),
                    updated_at,
                ])?;
            }
        }
        tx.commit()?;
    }
    Ok(())
}

#[derive(Clone)]
struct SessionSummaryClient {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
}

#[derive(Clone)]
struct SummaryTask {
    session_id: String,
    source: String,
    when: Option<String>,
    model: Option<String>,
    /// The text around the best hit.
    snippet: String,
    conversation_text: String,
}

impl SqliteSessionSearchBackend {
    fn ensure_parent_session_column(conn: &Connection) -> Result<(), ToolError> {
        match conn.execute(
            "ALTER TABLE sessions ADD COLUMN parent_session_id TEXT",
            rusqlite::params![],
        ) {
            Ok(_) => Ok(()),
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("duplicate column name") {
                    Ok(())
                } else {
                    Err(ToolError::ExecutionFailed(format!(
                        "Failed to ensure parent_session_id column: {}",
                        e
                    )))
                }
            }
        }
    }

    fn resolve_to_parent(conn: &Connection, session_id: &str) -> String {
        let mut visited = HashSet::new();
        let mut sid = session_id.to_string();
        loop {
            if sid.is_empty() || !visited.insert(sid.clone()) {
                break;
            }
            let parent = conn
                .query_row(
                    "SELECT parent_session_id FROM sessions WHERE id = ?1",
                    rusqlite::params![sid.clone()],
                    |r| r.get::<_, Option<String>>(0),
                )
                .ok()
                .flatten()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty());
            match parent {
                Some(next) => sid = next,
                None => break,
            }
        }
        sid
    }

    fn format_conversation(messages: &[(String, String, Option<String>)]) -> String {
        let mut parts = Vec::new();
        for (role_raw, content_raw, tool_calls_raw) in messages {
            let role_upper = role_raw.to_uppercase();
            let mut content = content_raw.clone();

            if role_upper == "TOOL" {
                if content.chars().count() > 500 {
                    let head: String = content.chars().take(250).collect();
                    let tail: String = content
                        .chars()
                        .rev()
                        .take(250)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect();
                    content = format!("{head}\n...[truncated]...\n{tail}");
                }
                parts.push(format!("[TOOL]: {content}"));
                continue;
            }

            if role_upper == "ASSISTANT" {
                if let Some(raw) = tool_calls_raw {
                    let mut names = Vec::new();
                    if let Ok(v) = serde_json::from_str::<Value>(raw) {
                        if let Some(arr) = v.as_array() {
                            for tc in arr {
                                let name = tc
                                    .get("name")
                                    .and_then(|x| x.as_str())
                                    .or_else(|| {
                                        tc.get("function")
                                            .and_then(|f| f.get("name"))
                                            .and_then(|x| x.as_str())
                                    })
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                if let Some(n) = name {
                                    names.push(n.to_string());
                                }
                            }
                        }
                    }
                    if !names.is_empty() {
                        parts.push(format!("[ASSISTANT]: [Called: {}]", names.join(", ")));
                    }
                }
                if !content.trim().is_empty() {
                    parts.push(format!("[ASSISTANT]: {content}"));
                }
                continue;
            }

            parts.push(format!("[{role_upper}]: {content}"));
        }
        parts.join("\n\n")
    }

    fn truncate_around_matches(full_text: &str, query: &str, max_chars: usize) -> String {
        if full_text.chars().count() <= max_chars {
            return full_text.to_string();
        }
        let text_lower = full_text.to_lowercase();
        let first_match = query
            .to_lowercase()
            .split_whitespace()
            .filter_map(|term| text_lower.find(term))
            .min()
            .unwrap_or(0);
        // Positions are counted in characters: a byte index can be inside a letter.
        let first_match = text_lower[..first_match].chars().count();
        let total = full_text.chars().count();
        let start = first_match
            .saturating_sub(max_chars / 2)
            .min(total - max_chars);
        let body: String = full_text.chars().skip(start).take(max_chars).collect();
        let prefix = if start > 0 {
            "...[earlier conversation truncated]...\n\n"
        } else {
            ""
        };
        let suffix = if start + max_chars < total {
            "\n\n...[later conversation truncated]..."
        } else {
            ""
        };
        format!("{prefix}{body}{suffix}")
    }

    fn summary_client_from_env() -> Option<SessionSummaryClient> {
        let model = std::env::var("HERMES_SESSION_SEARCH_SUMMARY_MODEL")
            .ok()
            .or_else(|| std::env::var("HERMES_MODEL").ok())
            .unwrap_or_else(|| "gpt-4o-mini".to_string());
        let model = model
            .split(':')
            .next_back()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("gpt-4o-mini")
            .to_string();

        let base_url = std::env::var("HERMES_SESSION_SEARCH_SUMMARY_BASE_URL")
            .ok()
            .or_else(|| std::env::var("OPENAI_BASE_URL").ok())
            .unwrap_or_else(|| "https://api.openai.com/v1".to_string())
            .trim()
            .trim_end_matches('/')
            .to_string();

        let mut api_key = std::env::var("HERMES_SESSION_SEARCH_SUMMARY_API_KEY")
            .ok()
            .or_else(|| std::env::var("OPENAI_API_KEY").ok())
            .unwrap_or_default();
        if api_key.trim().is_empty() && base_url.to_lowercase().contains("openrouter.ai") {
            api_key = std::env::var("OPENROUTER_API_KEY").unwrap_or_default();
        }
        if api_key.trim().is_empty() {
            return None;
        }

        Some(SessionSummaryClient {
            client: reqwest::Client::new(),
            base_url,
            api_key,
            model,
        })
    }

    async fn summarize_one(
        summary_client: &SessionSummaryClient,
        query: &str,
        task: &SummaryTask,
    ) -> Option<String> {
        let system_prompt = "You are reviewing a past conversation transcript to help recall what happened. Summarize the conversation with a focus on the search topic. Include: 1) user goal, 2) actions and outcomes, 3) key decisions/solutions, 4) specific commands/files/URLs/errors, 5) unresolved items. Be thorough but concise and factual in past tense.";
        let user_prompt = format!(
            "Search topic: {query}\nSession source: {}\nSession date: {}\n\nCONVERSATION TRANSCRIPT:\n{}\n\nSummarize this conversation with focus on: {query}",
            task.source,
            task.when.clone().unwrap_or_else(|| "unknown".to_string()),
            task.conversation_text,
        );

        let url = format!("{}/chat/completions", summary_client.base_url);
        for attempt in 0..3 {
            let request_body = json!({
                "model": summary_client.model,
                "messages": [
                    {"role": "system", "content": system_prompt},
                    {"role": "user", "content": user_prompt},
                ],
                "temperature": 0.1,
                "max_tokens": MAX_SUMMARY_TOKENS,
            });
            let mut req = summary_client
                .client
                .post(&url)
                .bearer_auth(summary_client.api_key.trim())
                .timeout(Duration::from_secs(60))
                .json(&request_body);
            if summary_client
                .base_url
                .to_lowercase()
                .contains("openrouter.ai")
            {
                req = req
                    .header("HTTP-Referer", "https://hermes-agent.nousresearch.com")
                    .header("X-OpenRouter-Title", "Hermes Agent");
            }
            let resp = req.send().await;
            if let Ok(ok_resp) = resp {
                if let Ok(v) = ok_resp.json::<Value>().await {
                    let text = v
                        .get("choices")
                        .and_then(|c| c.get(0))
                        .and_then(|x| x.get("message"))
                        .and_then(|m| m.get("content"))
                        .and_then(|c| c.as_str())
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string();
                    if !text.is_empty() {
                        return Some(text);
                    }
                }
            }
            if attempt < 2 {
                tokio::time::sleep(Duration::from_secs((attempt + 1) as u64)).await;
            }
        }
        None
    }

    /// Open or create the sessions database at the given path.
    pub fn new(db_path: &str) -> Result<Self, ToolError> {
        if let Some(parent) = std::path::Path::new(db_path).parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                ToolError::ExecutionFailed(format!("Failed to create session db directory: {}", e))
            })?;
        }
        let conn = Connection::open(db_path).map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to open sessions DB: {}", e))
        })?;
        // The database holds whole conversations.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(db_path, std::fs::Permissions::from_mode(0o600)).map_err(
                |e| ToolError::ExecutionFailed(format!("Failed to protect sessions DB: {}", e)),
            )?;
        }

        // Align with session persistence schema used by the agent loop.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                model TEXT,
                platform TEXT DEFAULT 'cli',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                title TEXT,
                message_count INTEGER DEFAULT 0,
                parent_session_id TEXT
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
            CREATE TABLE IF NOT EXISTS session_files (
                session_id TEXT PRIMARY KEY,
                stamp TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id);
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
        .map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to ensure session schema: {}", e))
        })?;

        Self::ensure_parent_session_column(&conn)?;
        ensure_fts_delete_trigger(&conn).map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to ensure session schema: {}", e))
        })?;

        Ok(Self {
            conn: Mutex::new(conn),
            chats_dir: Path::new(db_path).with_file_name("sessions"),
        })
    }

    /// The sessions with a hit for the FTS5 query `match_query`, best first, and their number
    /// before the ones without messages are left out.
    fn find_sessions(
        conn: &Connection,
        match_query: &str,
        query: &str,
        role_filter: Option<&str>,
        limit: usize,
        current_session_id: Option<&str>,
    ) -> Result<(Vec<SummaryTask>, usize), ToolError> {
        let hidden_placeholders = HIDDEN_SESSION_SOURCES
            .iter()
            .map(|_| "?".to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let mut sql = String::from(
            "SELECT m.session_id, s.created_at, s.platform, s.model, m.id, bm25(messages_fts) AS rank
             FROM messages_fts
             JOIN messages m ON m.id = messages_fts.rowid
             LEFT JOIN sessions s ON s.id = m.session_id
             WHERE messages_fts MATCH ?1
               AND m.content IS NOT NULL
               AND m.content != ''
               AND COALESCE(s.platform, '') NOT IN (",
        );
        sql.push_str(&hidden_placeholders);
        sql.push(')');

        let mut role_values = Vec::new();
        if let Some(raw_roles) = role_filter {
            for role in raw_roles
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                role_values.push(role.to_string());
            }
            if !role_values.is_empty() {
                let placeholders = (0..role_values.len())
                    .map(|_| "?".to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                sql.push_str(&format!(" AND m.role IN ({})", placeholders));
            }
        }
        // No LIMIT: the hits of the current session can be the first hundred rows.
        sql.push_str(" ORDER BY rank");

        let failed = |e: rusqlite::Error| {
            ToolError::ExecutionFailed(format!("Session search query failed: {}", e))
        };
        let mut stmt = conn.prepare(&sql).map_err(failed)?;

        let mut values: Vec<rusqlite::types::Value> =
            vec![rusqlite::types::Value::Text(match_query.to_string())];
        values.extend(
            HIDDEN_SESSION_SOURCES
                .iter()
                .map(|s| rusqlite::types::Value::Text((*s).to_string())),
        );
        values.extend(role_values.into_iter().map(rusqlite::types::Value::Text));
        let params = rusqlite::params_from_iter(values.iter());

        let rows = stmt
            .query_map(params, |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?
                        .unwrap_or_else(|| "cli".to_string()),
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(failed)?;

        let mut seen = HashSet::new();
        let current_lineage_root =
            current_session_id.map(|sid| Self::resolve_to_parent(conn, sid.trim()));
        let mut tasks = Vec::new();
        for row in rows {
            let (raw_session_id, started_at, source, model, message_id) = row.map_err(failed)?;
            let resolved_session_id = Self::resolve_to_parent(conn, &raw_session_id);
            if let Some(ref current_root) = current_lineage_root {
                if &resolved_session_id == current_root {
                    continue;
                }
            }
            if !seen.insert(resolved_session_id.clone()) {
                continue;
            }

            let mut msg_stmt = conn
                .prepare(
                    "SELECT role, COALESCE(content, ''), tool_calls
                     FROM messages WHERE session_id = ?1 ORDER BY id ASC",
                )
                .map_err(failed)?;
            let msg_rows = msg_stmt
                .query_map(rusqlite::params![resolved_session_id.clone()], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(failed)?;
            let messages: Vec<(String, String, Option<String>)> = msg_rows.flatten().collect();
            if messages.is_empty() {
                continue;
            }
            let snippet = conn
                .query_row(
                    "SELECT snippet(messages_fts, 0, '>>>', '<<<', '...', 40)
                     FROM messages_fts WHERE messages_fts MATCH ?1 AND rowid = ?2",
                    rusqlite::params![match_query, message_id],
                    |r| r.get(0),
                )
                .map_err(failed)?;
            let transcript = Self::format_conversation(&messages);
            let transcript = Self::truncate_around_matches(&transcript, query, MAX_SESSION_CHARS);
            tasks.push(SummaryTask {
                session_id: resolved_session_id,
                source,
                when: started_at,
                model,
                snippet,
                conversation_text: transcript,
            });
            if tasks.len() >= limit {
                break;
            }
        }
        Ok((tasks, seen.len()))
    }

    /// Open or create the default sessions database at ~/.hermes/sessions.db.
    pub fn default_path() -> Result<Self, ToolError> {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        let hermes_dir = std::path::Path::new(&home).join(".hermes");
        std::fs::create_dir_all(&hermes_dir).map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to create ~/.hermes: {}", e))
        })?;
        let db_path = hermes_dir.join("sessions.db");
        Self::new(db_path.to_str().unwrap_or("sessions.db"))
    }

    /// Index a message into the FTS5 table.
    pub fn index_message(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        timestamp: &str,
    ) -> Result<(), ToolError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        conn.execute(
            "INSERT INTO messages (session_id, role, content, created_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![session_id, role, content, timestamp],
        )
        .map_err(|e| ToolError::ExecutionFailed(format!("Failed to index message: {}", e)))?;
        Ok(())
    }
}

#[async_trait]
impl SessionSearchBackend for SqliteSessionSearchBackend {
    async fn search(
        &self,
        query: Option<&str>,
        role_filter: Option<&str>,
        limit: usize,
        current_session_id: Option<&str>,
    ) -> Result<String, ToolError> {
        let query = query.map(str::trim).unwrap_or("");
        let limit = limit.min(5).max(1);

        let mut message = None;
        let (tasks, sessions_searched, recent_payload): (Vec<SummaryTask>, usize, Option<Value>) = {
            let mut conn = self
                .conn
                .lock()
                .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
            if let Err(error) = import_chats(&mut conn, &self.chats_dir, current_session_id) {
                tracing::warn!(%error, "the search does not have all terminal chats");
            }

            // Recent-mode parity: no query means list recent sessions metadata.
            if query.is_empty() {
                let placeholders = HIDDEN_SESSION_SOURCES
                    .iter()
                    .map(|_| "?")
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "SELECT id, title, platform, created_at, updated_at, message_count
                     FROM sessions
                     WHERE (parent_session_id IS NULL OR parent_session_id = '')
                       AND COALESCE(platform, '') NOT IN ({})
                     ORDER BY updated_at DESC
                     LIMIT ?",
                    placeholders
                );
                let mut stmt = conn.prepare(&sql).map_err(|e| {
                    ToolError::ExecutionFailed(format!(
                        "Failed to prepare recent sessions query: {}",
                        e
                    ))
                })?;
                let mut params_values: Vec<rusqlite::types::Value> = HIDDEN_SESSION_SOURCES
                    .iter()
                    .map(|s| rusqlite::types::Value::Text((*s).to_string()))
                    .collect();
                params_values.push(rusqlite::types::Value::Integer(limit as i64));
                let params = rusqlite::params_from_iter(params_values.iter());
                let rows = stmt
                    .query_map(params, |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<String>>(2)?
                                .unwrap_or_else(|| "cli".to_string()),
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, i64>(5).unwrap_or(0),
                        ))
                    })
                    .map_err(|e| {
                        ToolError::ExecutionFailed(format!("Recent sessions query failed: {}", e))
                    })?;

                let current_lineage_root =
                    current_session_id.map(|sid| Self::resolve_to_parent(&conn, sid.trim()));
                let mut results = Vec::new();
                for row in rows.flatten() {
                    let (session_id, title, source, started_at, last_active, message_count) = row;
                    if let Some(ref current_root) = current_lineage_root {
                        if current_root == &session_id {
                            continue;
                        }
                    }
                    let preview: String = conn
                        .query_row(
                            "SELECT COALESCE(content, '') FROM messages
                             WHERE session_id = ?1 AND content IS NOT NULL
                             ORDER BY id DESC LIMIT 1",
                            rusqlite::params![session_id.clone()],
                            |r| r.get::<_, String>(0),
                        )
                        .unwrap_or_default();
                    let preview = if preview.chars().count() > 200 {
                        format!("{}…", preview.chars().take(200).collect::<String>())
                    } else {
                        preview
                    };
                    results.push(json!({
                        "session_id": session_id,
                        "title": title,
                        "source": source,
                        "started_at": started_at,
                        "last_active": last_active,
                        "message_count": message_count,
                        "preview": preview,
                    }));
                }
                let payload = json!({
                    "success": true,
                    "mode": "recent",
                    "results": results,
                    "count": results.len(),
                    "message": format!(
                        "Showing {} most recent sessions. Use a keyword query to search specific topics.",
                        results.len()
                    ),
                });
                (Vec::new(), 0, Some(payload))
            } else {
                let units = match_units(query);
                let find = |match_query: &str| {
                    Self::find_sessions(
                        &conn,
                        match_query,
                        query,
                        role_filter,
                        limit,
                        current_session_id,
                    )
                };
                let (mut tasks, mut searched) = match units.is_empty() {
                    true => (Vec::new(), 0),
                    false => find(&units.join(" "))?,
                };
                if tasks.is_empty() {
                    if let Some(any_word) = any_word_query(&units) {
                        (tasks, searched) = find(&any_word)?;
                        if !tasks.is_empty() {
                            message = Some(
                                "No message has all the words. These sessions have some of them.",
                            );
                        }
                    }
                }
                if tasks.is_empty() {
                    message = Some(NO_HITS);
                }
                (tasks, searched, None)
            }
        };

        if let Some(payload) = recent_payload {
            return Ok(payload.to_string());
        }

        let summary_client = Self::summary_client_from_env();
        let mut summaries = Vec::new();
        if let Some(summary_client) = summary_client {
            let mut join_set = JoinSet::new();
            for (idx, task) in tasks.iter().cloned().enumerate() {
                let summary_client = summary_client.clone();
                let q = query.to_string();
                join_set.spawn(async move {
                    let summary = Self::summarize_one(&summary_client, &q, &task).await;
                    (idx, task, summary)
                });
            }
            let mut ordered: Vec<Option<(SummaryTask, Option<String>)>> = vec![None; tasks.len()];
            while let Some(joined) = join_set.join_next().await {
                if let Ok((idx, task, summary)) = joined {
                    if idx < ordered.len() {
                        ordered[idx] = Some((task, summary));
                    }
                }
            }
            for item in ordered.into_iter().flatten() {
                let (task, maybe_summary) = item;
                let summary = maybe_summary.unwrap_or_else(|| {
                    let preview = if task.conversation_text.chars().count() > 500 {
                        format!(
                            "{}\n…[truncated]",
                            task.conversation_text.chars().take(500).collect::<String>()
                        )
                    } else if task.conversation_text.trim().is_empty() {
                        "No preview available.".to_string()
                    } else {
                        task.conversation_text.clone()
                    };
                    format!("[Raw preview — summarization unavailable]\n{preview}")
                });
                summaries.push(json!({
                    "session_id": task.session_id,
                    "when": task.when,
                    "source": task.source,
                    "model": task.model,
                    "snippet": task.snippet,
                    "summary": summary,
                }));
            }
        } else {
            for task in tasks {
                let preview = if task.conversation_text.chars().count() > 500 {
                    format!(
                        "{}\n…[truncated]",
                        task.conversation_text.chars().take(500).collect::<String>()
                    )
                } else if task.conversation_text.trim().is_empty() {
                    "No preview available.".to_string()
                } else {
                    task.conversation_text.clone()
                };
                summaries.push(json!({
                    "session_id": task.session_id,
                    "when": task.when,
                    "source": task.source,
                    "model": task.model,
                    "snippet": task.snippet,
                    "summary": format!("[Raw preview — summarization unavailable]\n{}", preview),
                }));
            }
        }

        let mut found = json!({
            "success": true,
            "query": query,
            "results": summaries,
            "count": summaries.len(),
            "sessions_searched": sessions_searched,
        });
        if let Some(message) = message {
            found["message"] = message.into();
        }
        Ok(found.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Home(tempfile::TempDir);

    impl Home {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            std::fs::create_dir(home.path().join("sessions")).unwrap();
            Self(home)
        }

        fn backend(&self) -> SqliteSessionSearchBackend {
            let db = self.0.path().join("sessions.db");
            SqliteSessionSearchBackend::new(db.to_str().unwrap()).unwrap()
        }

        fn chat_path(&self, id: &str) -> std::path::PathBuf {
            self.0.path().join("sessions").join(format!("{id}.json"))
        }

        /// A chat file as the terminal app writes it.
        fn save_chat(&self, id: &str, texts: &[&str]) {
            let mut messages = vec![json!({
                "role": "User",
                "content": texts[0],
                "sent_at": "Fri 2026-01-02 15:00:00 +00:00",
            })];
            messages.push(json!({
                "role": "Assistant",
                "content": null,
                "tool_calls": [{"id": "call_1", "name": "terminal", "arguments": "{}"}],
            }));
            for text in &texts[1..] {
                messages.push(json!({"role": "Tool", "content": text, "tool_call_id": "call_1"}));
            }
            let chat = json!({
                "session_info": {"session_id": id, "model": "test:model", "message_count": messages.len(),
                                 "created_at": "2026-01-02T15:00:00+00:00"},
                "title": "a chat",
                "message_format": "full",
                "messages": messages,
            });
            std::fs::write(self.chat_path(id), chat.to_string()).unwrap();
        }
    }

    async fn find(
        backend: &SqliteSessionSearchBackend,
        query: &str,
        current: Option<&str>,
    ) -> Value {
        let found = backend.search(Some(query), None, 3, current).await.unwrap();
        serde_json::from_str(&found).unwrap()
    }

    fn ids(found: &Value) -> Vec<&str> {
        let results = found["results"].as_array().unwrap();
        results
            .iter()
            .map(|result| result["session_id"].as_str().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn a_terminal_chat_is_found_until_its_file_is_deleted() {
        let home = Home::new();
        let backend = home.backend();
        let start = "x ".repeat(400);
        home.save_chat("chat-a", &[&start, "the plan of ABC-123 is ready"]);

        let found = find(&backend, "ABC-123", None).await;
        assert_eq!(ids(&found), ["chat-a"], "{found}");
        let result = &found["results"][0];
        assert_eq!(result["model"], "test:model");
        assert_eq!(result["when"], "2026-01-02T15:00:00+00:00");
        // The start of the chat does not show why it was found.
        let snippet = result["snippet"].as_str().unwrap_or_default();
        assert!(snippet.contains("is ready"), "{found}");

        home.save_chat("chat-a", &["hello", "nothing here", "zebra"]);
        assert!(ids(&find(&backend, "ABC-123", None).await).is_empty());
        assert_eq!(ids(&find(&backend, "zebra", None).await), ["chat-a"]);

        std::fs::remove_file(home.chat_path("chat-a")).unwrap();
        assert!(ids(&find(&backend, "zebra", None).await).is_empty());
    }

    #[tokio::test]
    async fn the_list_of_recent_sessions_has_the_terminal_chats() {
        let home = Home::new();
        home.save_chat("chat-a", &["hello"]);
        // A log of another program in the same folder is no chat.
        let log = json!({"messages": [{"role": "user", "content": "hello"}]});
        std::fs::write(home.chat_path("log"), log.to_string()).unwrap();
        std::fs::write(home.chat_path("broken"), "{").unwrap();

        let recent = home.backend().search(None, None, 3, None).await.unwrap();
        let recent: Value = serde_json::from_str(&recent).unwrap();
        assert_eq!(ids(&recent), ["chat-a"], "{recent}");
    }

    #[tokio::test]
    async fn the_current_chat_does_not_hide_the_others() {
        let home = Home::new();
        let backend = home.backend();
        home.save_chat("current", &["zebra"; 60]);
        home.save_chat("other", &["a long text about many things and one zebra"]);

        // It got into the index while another chat was open.
        find(&backend, "zebra", None).await;
        let found = find(&backend, "zebra", Some("current")).await;
        assert_eq!(ids(&found), ["other"], "{found}");
    }

    #[tokio::test]
    async fn a_chat_with_some_of_the_words_is_found_and_no_hit_says_what_to_do() {
        let home = Home::new();
        let backend = home.backend();
        home.save_chat("chat-a", &["план ABC_123 готов"]);

        let found = find(&backend, "ABC_123 telegram topic", None).await;
        assert_eq!(ids(&found), ["chat-a"], "{found}");
        assert!(found["message"].is_string(), "{found}");

        let found = find(&backend, "telegram", None).await;
        assert_eq!(found["count"], 0);
        let message = found["message"].as_str().unwrap_or_default();
        assert!(message.contains("OR"), "{found}");

        // An operator of the user is kept.
        let found = find(&backend, "план NOT готов", None).await;
        assert_eq!(found["count"], 0, "{found}");
    }

    #[tokio::test]
    async fn the_answer_of_an_old_search_is_no_hit() {
        let home = Home::new();
        let backend = home.backend();
        let chat = json!({
            "session_info": {"session_id": "chat-a", "model": "test:model"},
            "messages": [
                {"role": "User", "content": "hello"},
                {"role": "Assistant", "content": null, "tool_calls": [
                    {"id": "call_1", "name": "session_search", "arguments": "{\"query\":\"zebra\"}"},
                    {"id": "call_2", "name": "terminal", "arguments": "{}"},
                ]},
                {"role": "Tool", "content": "{\"count\":0,\"query\":\"zebra\"}", "tool_call_id": "call_1"},
                {"role": "Tool", "content": "a giraffe", "tool_call_id": "call_2"},
            ],
        });
        std::fs::write(home.chat_path("chat-a"), chat.to_string()).unwrap();

        assert!(ids(&find(&backend, "zebra", None).await).is_empty());
        assert_eq!(ids(&find(&backend, "giraffe", None).await), ["chat-a"]);
    }

    #[tokio::test]
    async fn a_chat_that_another_program_continued_is_not_overwritten() {
        let home = Home::new();
        let backend = home.backend();
        home.save_chat("chat-a", &["hello"]);
        find(&backend, "hello", None).await;
        backend
            .index_message("chat-a", "user", "zebra", "2026-01-03T00:00:00+00:00")
            .unwrap();
        backend
            .conn
            .lock()
            .unwrap()
            .execute("UPDATE sessions SET updated_at = '2026-01-03'", [])
            .unwrap();

        home.save_chat("chat-a", &["hello", "more"]);
        assert_eq!(ids(&find(&backend, "zebra", None).await), ["chat-a"]);
        std::fs::remove_file(home.chat_path("chat-a")).unwrap();
        assert_eq!(ids(&find(&backend, "zebra", None).await), ["chat-a"]);
    }

    #[test]
    fn a_long_cyrillic_transcript_is_cut_around_the_match() {
        let text = format!("{}зебра{}", "я".repeat(501), "ю".repeat(500));
        // 51 bytes before the match are inside a letter.
        let cut = SqliteSessionSearchBackend::truncate_around_matches(&text, "зебра", 102);
        assert!(cut.contains("зебра"), "{cut}");
        assert!(cut.contains("[earlier conversation truncated]"), "{cut}");
        assert!(cut.contains("[later conversation truncated]"), "{cut}");
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_reads_the_database() {
        use std::os::unix::fs::PermissionsExt;
        let home = Home::new();
        home.backend();
        let meta = std::fs::metadata(home.0.path().join("sessions.db")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }
}
