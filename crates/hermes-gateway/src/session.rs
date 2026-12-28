//! Session management (Requirement 7.3-7.6).
//!
//! Provides per-user and per-chat session tracking with configurable
//! reset policies, cross-platform session continuity, and group-session
//! per-user isolation.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Local, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;
use tracing::warn;
use uuid::Uuid;

use hermes_config::session::{SessionResetPolicy, SessionType};
use hermes_core::types::{Message, MessageRole};

// ---------------------------------------------------------------------------
// Re-export session types from hermes-config for convenience
// ---------------------------------------------------------------------------

pub use hermes_config::session::{
    DailyReset, IdleReset, SessionConfig, SessionResetPolicy as ResetPolicy,
};

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

/// A conversation session, tracking messages and metadata for a user/chat.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    /// Unique session identifier.
    pub id: String,

    /// Platform this session belongs to (e.g., "telegram", "discord").
    pub platform: String,

    /// Chat or channel identifier on the platform.
    pub chat_id: String,

    /// User identifier on the platform.
    pub user_id: String,

    /// All messages in this session.
    pub messages: Vec<Message>,

    /// When this session was created.
    pub created_at: DateTime<Utc>,

    /// When this session was last active.
    pub last_active_at: DateTime<Utc>,

    /// The reset policy for this session (may override global defaults).
    pub reset_policy: SessionResetPolicy,

    /// The type of this session (DM, Group, Thread).
    pub session_type: SessionType,

    /// What the chat set with its commands (`/model`, `/yolo` ...), as the gateway wrote it.
    /// It is kept here so that it is stored with the session.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub settings: serde_json::Value,

    /// The turn that runs now. Found in a stored session, it is a turn that a restart cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_turn: Option<RunningTurn>,

    /// The reset policy dropped messages and the chat has not heard of it yet.
    #[serde(default)]
    pub policy_reset: bool,

    /// The id that the model provider knows this conversation by: the same for each turn, new
    /// after a reset. It names nothing of the chat, so it may leave the machine.
    #[serde(default = "new_conversation_id")]
    pub conversation_id: String,
}

fn new_conversation_id() -> String {
    Uuid::new_v4().to_string()
}

/// Who started a turn: the rest of the address is in the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningTurn {
    pub user_id: String,
    pub is_dm: bool,
}

/// Whether the clock passed `at_hour` between `last` and `now` (both local time).
fn passed_hour(last: NaiveDateTime, now: NaiveDateTime, at_hour: u8) -> bool {
    let Some(today) = now.date().and_hms_opt(u32::from(at_hour), 0, 0) else {
        return false;
    };
    let latest = if now < today {
        today - chrono::Duration::days(1)
    } else {
        today
    };
    last < latest
}

impl Session {
    /// Create a new session with the given parameters.
    pub fn new(
        platform: impl Into<String>,
        chat_id: impl Into<String>,
        user_id: impl Into<String>,
        session_type: SessionType,
        reset_policy: SessionResetPolicy,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4().to_string(),
            platform: platform.into(),
            chat_id: chat_id.into(),
            user_id: user_id.into(),
            messages: Vec::new(),
            created_at: now,
            last_active_at: now,
            reset_policy,
            session_type,
            settings: serde_json::Value::Null,
            running_turn: None,
            policy_reset: false,
            conversation_id: new_conversation_id(),
        }
    }

    /// Touch the session, updating `last_active_at` to now.
    pub fn touch(&mut self) {
        self.last_active_at = Utc::now();
    }

    /// Drop the messages and begin anew.
    fn reset(&mut self) {
        self.messages.clear();
        self.conversation_id = new_conversation_id();
        self.created_at = Utc::now();
        self.last_active_at = self.created_at;
    }

    /// `reset` by the reset policy: the chat hears of it when something was dropped.
    fn reset_by_policy(&mut self) {
        self.policy_reset |= !self.messages.is_empty();
        self.reset();
    }

    /// Check whether this session should be reset based on its reset policy
    /// and the current time.
    pub fn should_reset(&self) -> bool {
        let idle = |minutes: u64| {
            let elapsed = Utc::now().signed_duration_since(self.last_active_at);
            elapsed.num_minutes() >= minutes as i64
        };
        // The hour of the config is the hour of the user's clock.
        let daily = |at_hour: u8| {
            passed_hour(
                self.last_active_at.with_timezone(&Local).naive_local(),
                Local::now().naive_local(),
                at_hour,
            )
        };
        match &self.reset_policy {
            SessionResetPolicy::None => false,
            SessionResetPolicy::Idle { timeout_minutes } => idle(*timeout_minutes),
            SessionResetPolicy::Daily { at_hour } => daily(*at_hour),
            SessionResetPolicy::Both {
                daily: DailyReset { at_hour },
                idle: IdleReset { timeout_minutes },
            } => idle(*timeout_minutes) || daily(*at_hour),
        }
    }
}

// ---------------------------------------------------------------------------
// SessionContext (dynamic system prompt building)
// ---------------------------------------------------------------------------

/// Dynamic context assembled per-session for prompt construction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionContext {
    pub session_id: String,
    pub platform: String,
    pub user_id: String,
    pub system_prompt_parts: Vec<String>,
    pub metadata: HashMap<String, String>,
}

impl SessionContext {
    pub fn new(session: &Session) -> Self {
        Self {
            session_id: session.id.clone(),
            platform: session.platform.clone(),
            user_id: session.user_id.clone(),
            system_prompt_parts: Vec::new(),
            metadata: HashMap::new(),
        }
    }

    /// Add a section to the system prompt.
    pub fn add_prompt_part(&mut self, part: impl Into<String>) {
        self.system_prompt_parts.push(part.into());
    }

    /// Set a metadata value.
    pub fn set_metadata(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.metadata.insert(key.into(), value.into());
    }

    /// Build the assembled system prompt from all parts.
    pub fn build_session_context_prompt(&self) -> String {
        let mut prompt = String::new();

        prompt.push_str(&format!(
            "[Platform: {} | User: {}]\n\n",
            self.platform, self.user_id
        ));

        for (i, part) in self.system_prompt_parts.iter().enumerate() {
            if i > 0 {
                prompt.push_str("\n\n");
            }
            prompt.push_str(part);
        }

        if !self.metadata.is_empty() {
            prompt.push_str("\n\n[Context metadata]\n");
            for (key, value) in &self.metadata {
                prompt.push_str(&format!("- {}: {}\n", key, value));
            }
        }

        prompt
    }
}

// ---------------------------------------------------------------------------
// PII Redaction
// ---------------------------------------------------------------------------

/// A rule for redacting PII from text.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedactionRule {
    pub name: String,
    pub pattern: String,
    pub replacement: String,
}

impl RedactionRule {
    pub fn new(
        name: impl Into<String>,
        pattern: impl Into<String>,
        replacement: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            pattern: pattern.into(),
            replacement: replacement.into(),
        }
    }
}

/// Common built-in redaction rules.
pub fn default_redaction_rules() -> Vec<RedactionRule> {
    // Order matters: more specific patterns first to avoid partial matches
    vec![
        RedactionRule::new(
            "email",
            r"[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}",
            "[EMAIL]",
        ),
        RedactionRule::new(
            "credit_card",
            r"\b\d{4}[\s-]?\d{4}[\s-]?\d{4}[\s-]?\d{4}\b",
            "[CREDIT_CARD]",
        ),
        RedactionRule::new("ssn", r"\b\d{3}-\d{2}-\d{4}\b", "[SSN]"),
        RedactionRule::new(
            "ip_address",
            r"\b\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}\b",
            "[IP_ADDR]",
        ),
        RedactionRule::new("phone", r"\+\d[\d\s\-()]{7,}\d", "[PHONE]"),
    ]
}

/// Apply redaction rules to a text, returning the redacted version.
pub fn redact_pii(text: &str, rules: &[RedactionRule]) -> String {
    let mut result = text.to_string();
    for rule in rules {
        if let Ok(re) = regex::Regex::new(&rule.pattern) {
            result = re
                .replace_all(&result, rule.replacement.as_str())
                .to_string();
        }
    }
    result
}

// ---------------------------------------------------------------------------
// SessionManager
// ---------------------------------------------------------------------------

/// Manages all active sessions, providing creation, retrieval, and
/// cross-platform session continuity.
pub struct SessionManager {
    sessions: RwLock<HashMap<String, Session>>,
    config: SessionConfig,

    /// Index: (user_id) -> Set of session IDs for cross-platform continuity.
    /// This allows the same user on different platforms to share context.
    user_sessions: RwLock<HashMap<String, Vec<String>>>,

    /// Whether group sessions use per-user isolation.
    group_sessions_per_user: bool,

    /// Platforms whose groups share one session although `group_sessions_per_user` is on.
    shared_group_platforms: HashSet<String>,

    /// Folder with one file per session. `None`: the sessions live in memory only.
    store: Option<PathBuf>,

    /// Counts the changes that go to the store, so that an older one never replaces a newer.
    changes: AtomicU64,

    /// The lock of each file of the store, with the number of the change that it holds.
    files: std::sync::Mutex<HashMap<PathBuf, Arc<std::sync::Mutex<u64>>>>,
}

/// A change of a session file: taken under the lock of the sessions, written outside of it.
struct StoreWrite {
    key: String,
    path: PathBuf,
    change: u64,
    /// `None`: the session has nothing to keep, the file goes.
    text: Option<Vec<u8>>,
    file: Arc<std::sync::Mutex<u64>>,
}

impl StoreWrite {
    fn run(self) {
        let mut written = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if *written > self.change {
            return;
        }
        let saved = match &self.text {
            Some(text) => write_private(&self.path, text),
            None => match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        };
        match saved {
            Ok(()) => *written = self.change,
            Err(e) => {
                warn!(session = %self.key, file = %self.path.display(), error = %e, "the chat session was not stored")
            }
        }
    }
}

pub use hermes_core::private_file::write_private;

impl SessionManager {
    /// Create a new `SessionManager` with the given config.
    pub fn new(config: SessionConfig) -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            config,
            user_sessions: RwLock::new(HashMap::new()),
            group_sessions_per_user: false,
            shared_group_platforms: HashSet::new(),
            store: None,
            changes: AtomicU64::new(0),
            files: std::sync::Mutex::default(),
        }
    }

    /// Create a `SessionManager` where each member of a group has an own session, except on
    /// the platforms `shared`.
    pub fn with_group_isolation(
        config: SessionConfig,
        shared: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            group_sessions_per_user: true,
            shared_group_platforms: shared.into_iter().collect(),
            ..Self::new(config)
        }
    }

    /// Keep the sessions in the folder `dir` and go on with those that are there. A file that
    /// cannot be read is a line in the log, never a reason not to start.
    pub fn with_store(mut self, dir: PathBuf) -> Self {
        let mut sessions = HashMap::new();
        let mut user_sessions: HashMap<String, Vec<String>> = HashMap::new();
        let files = match std::fs::read_dir(&dir) {
            Ok(entries) => entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                warn!(folder = %dir.display(), error = %e, "cannot read the stored chat sessions");
                Vec::new()
            }
        };
        for path in files {
            let read = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|text| {
                    serde_json::from_slice::<(String, Session)>(&text).map_err(|e| e.to_string())
                });
            match read {
                Ok((key, mut session)) => {
                    // The policy of the config counts now, not the one of the last run.
                    session.reset_policy =
                        self.effective_reset_policy(&session.platform, session.session_type);
                    user_sessions
                        .entry(session.user_id.clone())
                        .or_default()
                        .push(key.clone());
                    sessions.insert(key, session);
                }
                Err(e) => {
                    warn!(file = %path.display(), error = %e, "a stored chat session was skipped");
                }
            }
        }
        self.sessions = RwLock::new(sessions);
        self.user_sessions = RwLock::new(user_sessions);
        self.store = Some(dir);
        self
    }

    /// The file of the session `key`: a chat id can hold any character, so the name is a hash.
    fn file_of(&self, key: &str) -> Option<PathBuf> {
        let hash: String = Sha256::digest(key)
            .iter()
            .take(16)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Some(self.store.as_ref()?.join(format!("{hash}.json")))
    }

    /// What the store has to write for `session`; `None` without a store. Call it under the
    /// lock of the sessions: the order of the calls is the order of the changes. A session with
    /// nothing to keep has no file.
    // Every change writes the whole session, about twice per turn; append to a log
    // per session if chats with megabytes of history slow the bot down.
    fn snapshot(&self, key: &str, session: &Session) -> Option<StoreWrite> {
        let path = self.file_of(key)?;
        let empty = session.messages.is_empty()
            && session.settings.is_null()
            && session.running_turn.is_none()
            && !session.policy_reset;
        let text = if empty {
            None
        } else {
            match serde_json::to_vec(&(key, session)) {
                Ok(text) => Some(text),
                Err(e) => {
                    warn!(session = key, error = %e, "the chat session was not stored");
                    return None;
                }
            }
        };
        Some(self.write_of(key, path, text))
    }

    fn write_of(&self, key: &str, path: PathBuf, text: Option<Vec<u8>>) -> StoreWrite {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        StoreWrite {
            key: key.to_string(),
            change: self.changes.fetch_add(1, Ordering::Relaxed) + 1,
            file: files.entry(path.clone()).or_default().clone(),
            path,
            text,
        }
    }

    /// Write changes to the store, outside of the lock of the sessions: a slow disk must not
    /// stop the other chats.
    async fn store(&self, writes: impl IntoIterator<Item = StoreWrite>) {
        for write in writes {
            if let Err(e) = tokio::task::spawn_blocking(move || write.run()).await {
                warn!(error = %e, "a chat session was not stored");
            }
        }
    }

    /// Change the session `key` and store it. None when there is no such session.
    async fn change<R>(&self, key: &str, change: impl FnOnce(&mut Session) -> R) -> Option<R> {
        let (result, write) = {
            let mut sessions = self.sessions.write().await;
            let session = sessions.get_mut(key)?;
            (change(session), self.snapshot(key, session))
        };
        self.store(write).await;
        Some(result)
    }

    /// Keep what the chat of `key` set with its commands.
    pub async fn set_settings(&self, key: &str, settings: serde_json::Value) {
        let known = self.sessions.read().await;
        if known.get(key).is_none_or(|s| s.settings == settings) {
            return;
        }
        drop(known);
        self.change(key, |session| session.settings = settings)
            .await;
    }

    /// The settings of every session that has some, by session key. For the start of the
    /// gateway, before anything else uses the sessions.
    pub fn stored_settings(&self) -> Vec<(String, serde_json::Value)> {
        let Ok(sessions) = self.sessions.try_read() else {
            return Vec::new();
        };
        sessions
            .iter()
            .filter(|(_, session)| !session.settings.is_null())
            .map(|(key, session)| (key.clone(), session.settings.clone()))
            .collect()
    }

    /// Say which turn runs in the session `key`; `None` when it ended.
    pub async fn set_running_turn(&self, key: &str, turn: Option<RunningTurn>) {
        self.change(key, |session| session.running_turn = turn)
            .await;
    }

    /// The sessions whose turn was cut by the end of the last run. Their marks are gone from
    /// the store before anyone acts on them, so a turn that kills the bot is not tried again.
    pub async fn take_cut_turns(&self) -> Vec<(Session, RunningTurn)> {
        let mut sessions = self.sessions.write().await;
        let mut cut = Vec::new();
        let mut writes = Vec::new();
        for (key, session) in sessions.iter_mut() {
            if let Some(turn) = session.running_turn.take() {
                writes.extend(self.snapshot(key, session));
                cut.push((session.clone(), turn));
            }
        }
        drop(sessions);
        self.store(writes).await;
        cut
    }

    /// Whether the reset policy dropped the messages of `key` since the last call.
    pub async fn take_policy_reset(&self, key: &str) -> bool {
        let sessions = self.sessions.read().await;
        if !sessions.get(key).is_some_and(|s| s.policy_reset) {
            return false;
        }
        drop(sessions);
        self.change(key, |session| std::mem::take(&mut session.policy_reset))
            .await
            .unwrap_or_default()
    }

    /// Whether the members of the group `chat_id` have one session together.
    pub fn is_shared_group(&self, platform: &str, chat_id: &str) -> bool {
        // As in the reference, a topic of a group is one conversation of all its members.
        let topic = platform == "telegram" && chat_id.contains(':');
        Self::infer_session_type(chat_id) == SessionType::Group
            && (topic
                || !self.group_sessions_per_user
                || self.shared_group_platforms.contains(platform))
    }

    /// Determine the effective reset policy for a session, applying
    /// per-platform and per-session-type overrides.
    fn effective_reset_policy(
        &self,
        platform: &str,
        session_type: SessionType,
    ) -> SessionResetPolicy {
        // Per-session-type override takes highest precedence
        if let Some(policy) = self.config.session_type_overrides.get(&session_type) {
            return policy.clone();
        }
        // Per-platform override next
        if let Some(policy) = self.config.platform_overrides.get(platform) {
            return policy.clone();
        }
        // Global default
        self.config.reset_policy.clone()
    }

    /// Compose the canonical session key for platform/chat/user.
    pub fn compose_session_key(&self, platform: &str, chat_id: &str, user_id: &str) -> String {
        if Self::infer_session_type(chat_id) == SessionType::Group
            && !self.is_shared_group(platform, chat_id)
        {
            format!("{}:{}:{}", platform, chat_id, user_id)
        } else {
            format!("{}:{}", platform, chat_id)
        }
    }

    /// Get or create a session for the given platform, chat, and user.
    ///
    /// If a session exists for this (platform, chat_id, user_id) triple,
    /// return it (after checking whether it should be reset).
    /// Otherwise, create a new session.
    pub async fn get_or_create_session(
        &self,
        platform: &str,
        chat_id: &str,
        user_id: &str,
    ) -> Session {
        let session_type = Self::infer_session_type(chat_id);
        let reset_policy = self.effective_reset_policy(platform, session_type);

        let session_key = self.compose_session_key(platform, chat_id, user_id);

        let mut sessions = self.sessions.write().await;

        if let Some(session) = sessions.get_mut(&session_key) {
            let mut write = None;
            // Check if reset is needed
            if session.should_reset() {
                // Reset: clear messages but keep the session alive
                session.reset_by_policy();
                write = self.snapshot(&session_key, session);
            } else {
                session.touch();
            }
            let session = session.clone();
            drop(sessions);
            self.store(write).await;
            return session;
        }

        // Create new session
        let session = Session::new(platform, chat_id, user_id, session_type, reset_policy);
        let session_clone = session.clone();

        sessions.insert(session_key.clone(), session);

        // Track user -> session mapping for cross-platform continuity
        let mut user_sessions = self.user_sessions.write().await;
        user_sessions
            .entry(user_id.to_string())
            .or_default()
            .push(session_key.clone());

        session_clone
    }

    /// Reset a session by ID, clearing all messages.
    pub async fn reset_session(&self, session_id: &str) {
        self.change(session_id, Session::reset).await;
    }

    /// The id that the model provider knows the conversation of a session by.
    pub async fn conversation_id(&self, session_id: &str) -> Option<String> {
        let sessions = self.sessions.read().await;
        sessions.get(session_id).map(|s| s.conversation_id.clone())
    }

    /// Add a message to a session.
    pub async fn add_message(&self, session_id: &str, message: Message) {
        self.add_messages(session_id, vec![message]).await;
    }

    /// Add several messages to a session with one write to the store.
    pub async fn add_messages(&self, session_id: &str, messages: Vec<Message>) {
        self.change(session_id, |session| {
            session.messages.extend(messages);
            session.touch();
        })
        .await;
    }

    /// Retrieve all messages for a session.
    pub async fn get_messages(&self, session_id: &str) -> Vec<Message> {
        let sessions = self.sessions.read().await;
        sessions
            .get(session_id)
            .map(|s| s.messages.clone())
            .unwrap_or_default()
    }

    /// Replace all messages for a session.
    pub async fn replace_messages(&self, session_id: &str, messages: Vec<Message>) -> bool {
        self.change(session_id, |session| {
            session.messages = messages;
            session.touch();
        })
        .await
        .is_some()
    }

    /// Replace the user message at `position` of the session `key` with `changed`, in one
    /// change under the lock of the sessions. It happens only when the session still holds the
    /// conversation `conversation_id` and the message there is a user message whose text is
    /// still `original`. False when something else was there.
    pub async fn replace_user_message(
        &self,
        key: &str,
        conversation_id: &str,
        position: usize,
        original: Option<&str>,
        changed: Message,
    ) -> bool {
        self.change(key, |session| {
            if session.conversation_id != conversation_id {
                return false;
            }
            match session.messages.get_mut(position) {
                Some(slot)
                    if slot.role == MessageRole::User && slot.content.as_deref() == original =>
                {
                    *slot = changed;
                    session.touch();
                    true
                }
                _ => false,
            }
        })
        .await
        .unwrap_or(false)
    }

    /// Pop the latest message from a session.
    pub async fn pop_last_message(&self, session_id: &str) -> Option<Message> {
        self.change(session_id, |session| {
            let popped = session.messages.pop();
            if popped.is_some() {
                session.touch();
            }
            popped
        })
        .await
        .flatten()
    }

    /// Get a session by its ID.
    pub async fn get_session(&self, session_id: &str) -> Option<Session> {
        let sessions = self.sessions.read().await;
        sessions.get(session_id).cloned()
    }

    /// Find all sessions for a given user across all platforms
    /// (cross-platform session continuity).
    pub async fn get_user_sessions(&self, user_id: &str) -> Vec<Session> {
        let user_sessions = self.user_sessions.read().await;
        let session_ids = user_sessions.get(user_id).cloned().unwrap_or_default();
        drop(user_sessions);

        let sessions = self.sessions.read().await;
        session_ids
            .iter()
            .filter_map(|id| sessions.get(id).cloned())
            .collect()
    }

    /// Get the global messages from all sessions for a user across platforms
    /// (cross-platform session continuity).
    pub async fn get_cross_platform_messages(&self, user_id: &str) -> Vec<Message> {
        let user_sessions = self.get_user_sessions(user_id).await;
        let mut all_messages: Vec<Message> = Vec::new();
        for session in &user_sessions {
            all_messages.extend(session.messages.clone());
        }
        // Sort by created_at to maintain chronological order
        all_messages
    }

    /// Remove a session entirely.
    pub async fn remove_session(&self, session_id: &str) {
        let mut sessions = self.sessions.write().await;
        let Some(session) = sessions.remove(session_id) else {
            return;
        };
        let gone = self
            .file_of(session_id)
            .map(|path| self.write_of(session_id, path, None));
        // Clean up user_sessions index
        let mut user_sessions = self.user_sessions.write().await;
        if let Some(ids) = user_sessions.get_mut(&session.user_id) {
            ids.retain(|id| id != session_id);
        }
        drop(user_sessions);
        drop(sessions);
        self.store(gone).await;
    }

    /// Return the number of active sessions.
    pub async fn session_count(&self) -> usize {
        self.sessions.read().await.len()
    }

    /// All active session keys (`platform:chat_id` or per-user variant).
    pub async fn list_session_keys(&self) -> Vec<String> {
        self.sessions.read().await.keys().cloned().collect()
    }

    /// Check whether a session should be reset and perform reset if needed.
    /// Called periodically or before each interaction.
    pub async fn check_and_reset_if_needed(&self, session_id: &str) -> bool {
        let write = {
            let mut sessions = self.sessions.write().await;
            match sessions.get_mut(session_id) {
                Some(session) if session.should_reset() => {
                    session.reset_by_policy();
                    self.snapshot(session_id, session)
                }
                _ => return false,
            }
        };
        self.store(write).await;
        true
    }

    /// Build a `SessionContext` for the given session, populating it with
    /// metadata from the session's state.
    pub async fn build_session_context(&self, session_id: &str) -> Option<SessionContext> {
        let sessions = self.sessions.read().await;
        sessions.get(session_id).map(|session| {
            let mut ctx = SessionContext::new(session);
            ctx.set_metadata("session_type", format!("{:?}", session.session_type));
            ctx.set_metadata("message_count", session.messages.len().to_string());
            ctx.set_metadata("created_at", session.created_at.to_rfc3339());
            ctx
        })
    }

    /// Flush all in-memory sessions (e.g., before shutdown or persistence).
    ///
    /// Returns all sessions that were flushed.
    pub async fn flush_memories(&self) -> Vec<Session> {
        let mut sessions = self.sessions.write().await;
        let all: Vec<Session> = sessions.values().cloned().collect();
        sessions.clear();

        let mut user_sessions = self.user_sessions.write().await;
        user_sessions.clear();

        all
    }

    /// Reset the sessions that are due according to their reset policy: the messages go, the
    /// entry stays, so that the next message of the chat can tell it.
    ///
    /// Returns the number of sessions that lost messages.
    /// `running` names the sessions with a turn in work: they stay.
    pub async fn expire_idle_sessions(&self, running: impl Fn(&str) -> bool) -> usize {
        let mut sessions = self.sessions.write().await;
        let mut expired = 0;
        let mut writes = Vec::new();
        for (key, session) in sessions.iter_mut() {
            if !session.messages.is_empty() && session.should_reset() && !running(key) {
                session.reset_by_policy();
                writes.extend(self.snapshot(key, session));
                expired += 1;
            }
        }
        drop(sessions);
        self.store(writes).await;
        expired
    }

    /// Infer the session type from the chat_id format.
    /// By convention, DMs have negative or small numeric IDs,
    /// groups have positive IDs. Override as needed.
    fn infer_session_type(chat_id: &str) -> SessionType {
        // Simple heuristic: if the chat_id starts with a '-' or contains
        // a group-like prefix, treat as group; otherwise DM.
        if chat_id.starts_with('-') || chat_id.contains("group") {
            SessionType::Group
        } else {
            SessionType::Dm
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn session_new() {
        let session = Session::new(
            "telegram",
            "chat123",
            "user456",
            SessionType::Dm,
            SessionResetPolicy::default(),
        );
        assert_eq!(session.platform, "telegram");
        assert_eq!(session.chat_id, "chat123");
        assert_eq!(session.user_id, "user456");
        assert!(session.messages.is_empty());
    }

    #[test]
    fn session_touch_updates_last_active() {
        let mut session = Session::new(
            "discord",
            "ch1",
            "u1",
            SessionType::Dm,
            SessionResetPolicy::None,
        );
        let before = session.last_active_at;
        session.touch();
        assert!(session.last_active_at >= before);
    }

    #[tokio::test]
    async fn session_manager_get_or_create() {
        let config = SessionConfig::default();
        let manager = SessionManager::new(config);
        let session = manager
            .get_or_create_session("telegram", "chat1", "user1")
            .await;
        assert_eq!(session.platform, "telegram");
        assert_eq!(session.chat_id, "chat1");
    }

    #[tokio::test]
    async fn session_manager_add_and_get_messages() {
        let config = SessionConfig::default();
        let manager = SessionManager::new(config);
        let session = manager
            .get_or_create_session("telegram", "chat1", "user1")
            .await;
        // SessionManager uses "platform:chat_id" as the map key, not the UUID id
        let sid = format!("{}:{}", session.platform, session.chat_id);

        manager.add_message(&sid, Message::user("hello")).await;
        manager
            .add_message(&sid, Message::assistant("hi there"))
            .await;

        let msgs = manager.get_messages(&sid).await;
        assert_eq!(msgs.len(), 2);
    }

    #[test]
    fn test_session_context_build_prompt() {
        let session = Session::new(
            "telegram",
            "chat1",
            "user1",
            SessionType::Dm,
            SessionResetPolicy::default(),
        );
        let mut ctx = SessionContext::new(&session);
        ctx.add_prompt_part("You are a helpful assistant.");
        ctx.add_prompt_part("Always be concise.");
        ctx.set_metadata("language", "en".to_string());

        let prompt = ctx.build_session_context_prompt();
        assert!(prompt.contains("telegram"));
        assert!(prompt.contains("user1"));
        assert!(prompt.contains("helpful assistant"));
        assert!(prompt.contains("concise"));
        assert!(prompt.contains("language: en"));
    }

    #[test]
    fn test_redact_pii() {
        let rules = default_redaction_rules();
        let text = "Contact me at john@example.com or call +1-555-123-4567.";
        let redacted = redact_pii(text, &rules);
        assert!(redacted.contains("[EMAIL]"));
        assert!(redacted.contains("[PHONE]"));
        assert!(!redacted.contains("john@example.com"));
    }

    #[test]
    fn test_redact_pii_ssn() {
        let rules = default_redaction_rules();
        let text = "My SSN is 123-45-6789.";
        let redacted = redact_pii(text, &rules);
        assert!(redacted.contains("[SSN]"));
        assert!(!redacted.contains("123-45-6789"));
    }

    #[tokio::test]
    async fn test_flush_memories() {
        let config = SessionConfig::default();
        let manager = SessionManager::new(config);
        manager
            .get_or_create_session("telegram", "chat1", "user1")
            .await;
        manager
            .get_or_create_session("discord", "chat2", "user2")
            .await;

        assert_eq!(manager.session_count().await, 2);
        let flushed = manager.flush_memories().await;
        assert_eq!(flushed.len(), 2);
        assert_eq!(manager.session_count().await, 0);
    }

    #[tokio::test]
    async fn test_build_session_context() {
        let config = SessionConfig::default();
        let manager = SessionManager::new(config);
        let session = manager
            .get_or_create_session("telegram", "chat1", "user1")
            .await;
        let sid = format!("{}:{}", session.platform, session.chat_id);

        let ctx = manager.build_session_context(&sid).await;
        assert!(ctx.is_some());
        let ctx = ctx.unwrap();
        assert_eq!(ctx.platform, "telegram");
        assert_eq!(ctx.user_id, "user1");
    }

    fn stored_in(dir: &Path) -> SessionManager {
        SessionManager::new(SessionConfig::default()).with_store(dir.to_path_buf())
    }

    fn files_in(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn a_stored_session_comes_back_and_a_reset_replaces_its_copy() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("sessions");
        let key = "telegram:42";
        let manager = stored_in(&dir);
        let first = manager.get_or_create_session("telegram", "42", "5").await;
        manager.add_message(key, Message::user("hello")).await;
        manager
            .set_settings(key, serde_json::json!({"model": "second:m"}))
            .await;

        let again = stored_in(&dir);
        assert_eq!(again.get_messages(key).await, vec![Message::user("hello")]);
        let session = again.get_session(key).await.unwrap();
        assert_eq!(
            (session.id, session.created_at),
            (first.id, first.created_at)
        );
        assert_eq!(
            again.stored_settings(),
            [(key.to_string(), serde_json::json!({"model": "second:m"}))]
        );
        assert_eq!(again.get_user_sessions("5").await.len(), 1);

        again.reset_session(key).await;
        assert!(stored_in(&dir).get_messages(key).await.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stored_sessions_are_for_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("sessions");
        let manager = stored_in(&dir);
        manager.get_or_create_session("telegram", "42", "5").await;
        manager
            .add_message("telegram:42", Message::user("secret"))
            .await;

        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let files = files_in(&dir);
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!((mode(&dir), mode(&files[0])), (0o700, 0o600));
    }

    #[tokio::test]
    async fn a_damaged_file_is_skipped_and_the_other_sessions_load() {
        let home = tempfile::tempdir().unwrap();
        let manager = stored_in(home.path());
        manager.get_or_create_session("telegram", "42", "5").await;
        manager
            .add_message("telegram:42", Message::user("hello"))
            .await;
        std::fs::write(home.path().join("broken.json"), "{\"half\":").unwrap();

        let again = stored_in(home.path());
        assert_eq!(again.session_count().await, 1);
        assert_eq!(again.get_messages("telegram:42").await.len(), 1);
        // The owner can still look at it.
        assert!(home.path().join("broken.json").exists());
    }

    #[tokio::test]
    async fn a_cut_turn_is_given_out_once_even_after_another_crash() {
        let home = tempfile::tempdir().unwrap();
        let turn = RunningTurn {
            user_id: "5".into(),
            is_dm: true,
        };
        let manager = stored_in(home.path());
        manager.get_or_create_session("telegram", "42", "5").await;
        manager
            .set_running_turn("telegram:42", Some(turn.clone()))
            .await;

        let after_crash = stored_in(home.path());
        let cut = after_crash.take_cut_turns().await;
        assert_eq!(cut.len(), 1);
        assert_eq!(cut[0].1, turn);
        // The bot dies again at once: the next start finds no mark.
        assert!(stored_in(home.path()).take_cut_turns().await.is_empty());
    }

    #[test]
    fn a_daily_reset_fires_once_after_the_hour_has_passed() {
        let at = |text: &str| NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap();
        let last = at("2026-12-23 22:00");
        assert!(!passed_hour(last, at("2026-12-24 03:59"), 4));
        assert!(passed_hour(last, at("2026-12-24 04:00"), 4));
        // The first message of the day comes long after the hour.
        assert!(passed_hour(last, at("2026-12-24 17:30"), 4));
        // The chat was active after the hour: not again on this day.
        assert!(!passed_hour(
            at("2026-12-24 04:01"),
            at("2026-12-24 23:59"),
            4
        ));
        assert!(passed_hour(
            at("2026-12-24 03:00"),
            at("2026-12-24 04:30"),
            4
        ));
    }

    #[tokio::test]
    async fn a_policy_reset_is_told_once_and_only_when_messages_were_dropped() {
        let config = SessionConfig {
            reset_policy: SessionResetPolicy::Idle { timeout_minutes: 0 },
            ..SessionConfig::default()
        };
        let manager = SessionManager::new(config);
        let key = "telegram:42";
        manager.get_or_create_session("telegram", "42", "5").await;
        manager.get_or_create_session("telegram", "42", "5").await;
        assert!(!manager.take_policy_reset(key).await);

        manager.add_message(key, Message::user("hello")).await;
        assert_eq!(manager.expire_idle_sessions(|_| true).await, 0);
        assert_eq!(manager.expire_idle_sessions(|_| false).await, 1);
        assert!(manager.get_messages(key).await.is_empty());
        assert!(manager.take_policy_reset(key).await);
        assert!(!manager.take_policy_reset(key).await);
    }

    #[test]
    fn group_members_have_own_sessions_except_in_topics_and_on_shared_platforms() {
        let manager =
            SessionManager::with_group_isolation(SessionConfig::default(), ["slack".to_string()]);
        let key = |platform, chat| manager.compose_session_key(platform, chat, "5");
        assert_eq!(key("telegram", "-100"), "telegram:-100:5");
        assert_eq!(key("telegram", "-100:7"), "telegram:-100:7");
        assert_eq!(key("telegram", "42"), "telegram:42");
        assert_eq!(key("slack", "-100"), "slack:-100");
        assert!(!manager.is_shared_group("telegram", "-100"));
        assert!(manager.is_shared_group("telegram", "-100:7"));
        assert!(manager.is_shared_group("slack", "-100"));
        assert!(!manager.is_shared_group("slack", "42"));
    }

    #[tokio::test]
    async fn session_manager_reset_clears_messages() {
        let config = SessionConfig::default();
        let manager = SessionManager::new(config);
        let session = manager
            .get_or_create_session("telegram", "chat1", "user1")
            .await;
        let sid = format!("{}:{}", session.platform, session.chat_id);

        manager.add_message(&sid, Message::user("hello")).await;
        assert_eq!(manager.get_messages(&sid).await.len(), 1);

        manager.reset_session(&sid).await;
        assert!(manager.get_messages(&sid).await.is_empty());
    }

    #[tokio::test]
    async fn the_provider_knows_a_conversation_by_one_id_until_a_reset() {
        let manager = SessionManager::new(SessionConfig::default());
        manager
            .get_or_create_session("telegram", "chat1", "user1")
            .await;
        let first = manager.conversation_id("telegram:chat1").await.unwrap();
        let again = manager
            .get_or_create_session("telegram", "chat1", "user1")
            .await;
        assert_eq!(again.conversation_id, first);
        assert!(!first.contains("chat1"), "{first}");

        manager.reset_session("telegram:chat1").await;
        assert_ne!(
            manager.conversation_id("telegram:chat1").await.unwrap(),
            first
        );
    }
}
