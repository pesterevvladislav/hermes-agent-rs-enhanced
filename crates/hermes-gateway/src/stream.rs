//! Streaming output management for progressive message updates.
//!
//! Provides two layers:
//!
//! 1. **`StreamManager`** — a shared registry of active `StreamHandle`s, keyed
//!    by stream ID, for managing multiple concurrent streams.
//!
//! 2. **`StreamConsumer`** — a single-stream lifecycle manager modelled after
//!    the Python `GatewayStreamConsumer`.  It accumulates deltas, enforces
//!    rate-limited edit intervals, handles flood-control backoff, cursor
//!    animation, segment breaks (tool boundaries), and fallback delivery.

use std::borrow::Cow;
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::sync::LazyLock;
use std::time::Duration;

use hermes_core::{GatewayError, PlatformAdapter};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::RwLock;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::markdown_split::split_markdown;

// ---------------------------------------------------------------------------
// StreamSegmentEvent
// ---------------------------------------------------------------------------

/// Events that flow through the stream pipeline.
///
/// Maps to the Python sentinels `_DONE`, `_NEW_SEGMENT`, `_COMMENTARY`, and
/// plain string deltas.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamSegmentEvent {
    /// A chunk of streamed text.
    Delta(String),
    /// Tool boundary — finalize the current message and start a fresh one so
    /// subsequent text appears below any tool-progress messages.
    SegmentBreak,
    /// A completed interim commentary message (e.g. "I'll inspect the repo
    /// first.") emitted between tool iterations.
    Commentary(String),
    /// The stream is complete.
    Done,
}

// ---------------------------------------------------------------------------
// StreamConfig
// ---------------------------------------------------------------------------

/// Configuration for streaming behaviour.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamConfig {
    /// Interval in milliseconds between progressive edit operations.
    #[serde(default = "default_edit_interval_ms")]
    pub edit_interval_ms: u64,

    /// Number of buffered characters before forcing a flush.
    #[serde(default = "default_buffer_threshold")]
    pub buffer_threshold: usize,

    /// Maximum length of a single message before splitting.
    #[serde(default = "default_max_message_length")]
    pub max_message_length: usize,

    /// Cursor glyph appended to the message while streaming is in progress.
    /// Removed on the final flush.
    #[serde(default = "default_cursor")]
    pub cursor: String,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            edit_interval_ms: default_edit_interval_ms(),
            buffer_threshold: default_buffer_threshold(),
            max_message_length: default_max_message_length(),
            cursor: default_cursor(),
        }
    }
}

fn default_edit_interval_ms() -> u64 {
    // The default of the Python gateway (`DEFAULT_STREAMING_EDIT_INTERVAL`): about what
    // Telegram lets one message take.
    800
}

fn default_buffer_threshold() -> usize {
    50
}

fn default_max_message_length() -> usize {
    4096
}

fn default_cursor() -> String {
    " ▉".to_string()
}

// ---------------------------------------------------------------------------
// StreamHandle
// ---------------------------------------------------------------------------

/// Handle to an active streaming session, tracking the platform, chat,
/// message ID, and accumulated content.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamHandle {
    /// Unique identifier for this stream.
    pub id: String,

    /// Platform name (e.g., "telegram").
    pub platform: String,

    /// Chat/channel identifier.
    pub chat_id: String,

    /// The message ID on the platform (set after the first edit).
    pub message_id: Option<String>,

    /// Accumulated content so far.
    pub content: String,

    /// Characters since last edit (buffer counter).
    pub buffered_since_edit: usize,

    /// When this stream was created.
    pub created_at: chrono::DateTime<chrono::Utc>,

    /// When the last edit was performed.
    pub last_edit_at: Option<chrono::DateTime<chrono::Utc>>,

    /// Whether edit operations are still supported for this stream.
    #[serde(default = "default_true")]
    pub edit_supported: bool,

    /// Whether the final response should be sent via fallback (new message)
    /// because progressive edits stopped working mid-stream.
    #[serde(default)]
    pub fallback_final_send: bool,

    /// The visible text prefix already delivered to the user before edits
    /// stopped working.  Used by the fallback path to send only the unseen
    /// continuation.
    #[serde(default)]
    pub fallback_prefix: String,

    /// Consecutive flood-control edit failures.
    #[serde(default)]
    pub flood_strikes: u8,

    /// Maximum flood strikes before permanently disabling edits.
    #[serde(default = "default_max_flood_strikes")]
    pub max_flood_strikes: u8,

    /// Adaptive edit interval (milliseconds) — doubles on each flood strike.
    #[serde(default = "default_edit_interval_ms")]
    pub current_edit_interval_ms: u64,

    /// Whether at least one message was successfully sent or edited.
    #[serde(default)]
    pub already_sent: bool,

    /// Whether the definitive final response has been delivered.
    #[serde(default)]
    pub final_response_sent: bool,

    /// Text of the last successfully sent/edited message.  Used to skip
    /// redundant edits when content hasn't changed.
    #[serde(default)]
    pub last_sent_text: String,
}

fn default_true() -> bool {
    true
}

fn default_max_flood_strikes() -> u8 {
    3
}

impl StreamHandle {
    /// Create a new stream handle.
    pub fn new(platform: impl Into<String>, chat_id: impl Into<String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            platform: platform.into(),
            chat_id: chat_id.into(),
            message_id: None,
            content: String::new(),
            buffered_since_edit: 0,
            created_at: chrono::Utc::now(),
            last_edit_at: None,
            edit_supported: true,
            fallback_final_send: false,
            fallback_prefix: String::new(),
            flood_strikes: 0,
            max_flood_strikes: default_max_flood_strikes(),
            current_edit_interval_ms: default_edit_interval_ms(),
            already_sent: false,
            final_response_sent: false,
            last_sent_text: String::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// StreamManager
// ---------------------------------------------------------------------------

/// Manages streaming output sessions with progressive editing.
pub struct StreamManager {
    /// Active stream handles, keyed by stream ID.
    streams: RwLock<HashMap<String, StreamHandle>>,

    /// Configuration for edit intervals and thresholds.
    config: StreamConfig,
}

impl StreamManager {
    /// Create a new `StreamManager` with the given configuration.
    pub fn new(config: StreamConfig) -> Self {
        Self {
            streams: RwLock::new(HashMap::new()),
            config,
        }
    }

    /// Create a `StreamManager` with default configuration.
    pub fn with_defaults() -> Self {
        Self::new(StreamConfig::default())
    }

    /// Start a new streaming session. Returns a `StreamHandle` for tracking.
    pub async fn start_stream(&self, platform: &str, chat_id: &str) -> StreamHandle {
        let handle = StreamHandle::new(platform, chat_id);
        let id = handle.id.clone();
        self.streams.write().await.insert(id, handle.clone());
        handle
    }

    /// Update a streaming session with new content.
    ///
    /// Returns `true` if the content should be flushed (edited on platform)
    /// based on the buffer threshold or edit interval.
    pub async fn update_stream(&self, stream_id: &str, new_content: &str) -> Option<bool> {
        let mut streams = self.streams.write().await;
        let handle = streams.get_mut(stream_id)?;

        handle.content.push_str(new_content);
        handle.buffered_since_edit += new_content.len();

        let now = chrono::Utc::now();
        let should_flush = if let Some(last_edit) = handle.last_edit_at {
            let elapsed_ms = (now - last_edit).num_milliseconds() as u64;
            elapsed_ms >= self.config.edit_interval_ms
                || handle.buffered_since_edit >= self.config.buffer_threshold
        } else {
            handle.buffered_since_edit >= self.config.buffer_threshold
        };

        if should_flush {
            handle.buffered_since_edit = 0;
            handle.last_edit_at = Some(now);
        }

        Some(should_flush)
    }

    /// Mark a streaming session as finished. Returns the final content.
    ///
    /// Removes the stream handle from the manager.
    pub async fn finish_stream(&self, stream_id: &str) -> Option<String> {
        let mut streams = self.streams.write().await;
        streams.remove(stream_id).map(|h| h.content)
    }

    /// Get the current content of a stream without finishing it.
    pub async fn get_stream_content(&self, stream_id: &str) -> Option<String> {
        let streams = self.streams.read().await;
        streams.get(stream_id).map(|h| h.content.clone())
    }

    /// Set the message ID for a stream (after the first platform edit).
    pub async fn set_message_id(&self, stream_id: &str, message_id: &str) {
        let mut streams = self.streams.write().await;
        if let Some(handle) = streams.get_mut(stream_id) {
            handle.message_id = Some(message_id.to_string());
        }
    }

    /// Check if the content exceeds the maximum message length.
    pub fn should_split(&self, content: &str) -> bool {
        utf16_len(content) > self.config.max_message_length
    }

    /// Split content at the maximum message length boundary.
    /// Returns a vector of string chunks.
    pub fn split_content(&self, content: &str) -> Vec<String> {
        split_message(content, self.config.max_message_length)
    }

    /// Get the number of active streams.
    pub async fn active_stream_count(&self) -> usize {
        self.streams.read().await.len()
    }

    /// Get the config reference.
    pub fn config(&self) -> &StreamConfig {
        &self.config
    }
}

// ---------------------------------------------------------------------------
// Text limits
// ---------------------------------------------------------------------------

/// Length of `text` in UTF-16 units, the unit of the 4096 limit of Telegram: an emoji is 2.
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// End of the longest prefix of `text` that holds at most `max_units` UTF-16 units.
fn prefix_end(text: &str, max_units: usize) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        units += c.len_utf16();
        if units > max_units {
            return i;
        }
    }
    text.len()
}

/// Start of the longest suffix of `text` that holds at most `max_units` UTF-16 units.
fn suffix_start(text: &str, max_units: usize) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices().rev() {
        units += c.len_utf16();
        if units > max_units {
            return i + c.len_utf8();
        }
    }
    0
}

/// `text` cut to at most `max_units` UTF-16 units, never inside a letter.
pub fn truncate_utf16(text: &str, max_units: usize) -> &str {
    &text[..prefix_end(text, max_units)]
}

/// Split a message into parts of at most `max_units` UTF-16 units, preferring to break
/// after a line break. The parts joined give `text` back.
pub fn split_message(text: &str, max_units: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = text;
    while utf16_len(rest) > max_units {
        let mut end = prefix_end(rest, max_units);
        if end == 0 {
            // One letter is wider than the limit: send it whole so the loop advances.
            end = rest.chars().next().map_or(1, char::len_utf8);
        }
        let cut = match rest[..end].rfind('\n') {
            // A part of only white space is refused by the chat: cut at `end` instead.
            Some(pos) if !rest[..=pos].trim().is_empty() => pos + 1,
            _ => end,
        };
        parts.push(rest[..cut].to_string());
        rest = &rest[cut..];
    }
    if !rest.is_empty() || parts.is_empty() {
        parts.push(rest.to_string());
    }
    parts
}

// ---------------------------------------------------------------------------
// The message of a running turn
// ---------------------------------------------------------------------------

static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://\S+").unwrap());
static BOT_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:bot)?\d{6,}:[A-Za-z0-9_-]{20,}").unwrap());
static HOME_DIR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:/home|/Users)/[^/\s]+|/root\b").unwrap());

/// Longest error text the chat gets, in characters.
const CHAT_ERROR_MAX_CHARS: usize = 300;

/// A note of a turn as the chat may read it: one line without URLs (the Bot API address
/// holds the bot token), tokens, keys or the home directory. Not cut.
pub fn chat_note_text(note: &str) -> String {
    let text = URL.replace_all(note, "<url>");
    let text = BOT_TOKEN.replace_all(&text, "<token>");
    let text = HOME_DIR.replace_all(&text, "~");
    let text = hermes_intelligence::Redactor::new().redact(&text);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// An error as the chat may read it: the note text, cut to `CHAT_ERROR_MAX_CHARS`.
pub fn chat_error_text(error: &str) -> String {
    let line = chat_note_text(error);
    if line.chars().count() <= CHAT_ERROR_MAX_CHARS {
        return line;
    }
    let mut cut: String = line.chars().take(CHAT_ERROR_MAX_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// What a running turn tells the chat. One channel keeps the order of the events.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnEvent {
    /// A piece of the text of the agent: the answer, or the text before a tool call.
    Text(String),
    /// A piece of the reasoning of the model.
    Thinking(String),
    /// A tool call started (a new `call_id`) or finished (a known one): its row now.
    Tool { call_id: String, row: String },
    /// A note of the turn (for example a context compaction): a row of its own.
    Note(String),
    /// What the turn does now (for example the API call it waits for). It is kept for the
    /// "Working" note and never edits the message of the turn.
    Activity(String),
    /// The turn ended.
    Done,
}

/// Where a running turn reports to its chat. Clones report into the same turn; the events
/// reach the chat in the order in which they were reported.
#[derive(Debug, Clone)]
pub struct TurnReporter {
    events: UnboundedSender<TurnEvent>,
    hidden_tools: bool,
}

impl TurnReporter {
    /// A reporter and the end that receives what it reports.
    pub fn channel() -> (Self, UnboundedReceiver<TurnEvent>) {
        let (events, receiver) = tokio::sync::mpsc::unbounded_channel();
        let reporter = Self {
            events,
            hidden_tools: false,
        };
        (reporter, receiver)
    }

    /// `/verbose` of the chat: the tool rows do not reach it.
    pub fn hide_tools(&mut self) {
        self.hidden_tools = true;
    }

    /// The row of the call `call_id` is `row` now.
    pub fn tool(&self, call_id: &str, row: String) {
        if self.hidden_tools {
            return;
        }
        self.send(TurnEvent::Tool {
            call_id: call_id.to_string(),
            row,
        });
    }

    /// The model reasoned `text` (a piece of its reasoning).
    pub fn thinking(&self, text: &str) {
        self.send(TurnEvent::Thinking(text.to_string()));
    }

    /// A note for the chat, cleaned as an error text is (`chat_note_text`).
    pub fn note(&self, text: &str) {
        let note = chat_note_text(text);
        if !note.is_empty() {
            self.send(TurnEvent::Note(note));
        }
    }

    /// The turn does `text` now. The last text is the detail of the "Working" note.
    pub fn activity(&self, text: &str) {
        self.send(TurnEvent::Activity(text.to_string()));
    }

    /// A piece of the answer text.
    pub(crate) fn text(&self, chunk: String) {
        self.send(TurnEvent::Text(chunk));
    }

    /// The turn ended.
    pub(crate) fn done(&self) {
        self.send(TurnEvent::Done);
    }

    fn send(&self, event: TurnEvent) {
        // A turn whose message is gone has nobody to tell.
        let _ = self.events.send(event);
    }
}

/// Put a backslash before every ASCII punctuation character, so that a Markdown renderer
/// shows `text` as it is. Tool rows and notes are such literal text.
pub fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    for c in text.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Text for an answer that came back empty, as the Python gateway shows it.
const EMPTY_ANSWER: &str = "(empty)";

/// How often the typing action is sent, as in the Python gateway.
const TYPING_INTERVAL: Duration = Duration::from_secs(2);
/// Longest wait for one typing request, as in the Python gateway.
const TYPING_REQUEST_TIMEOUT: Duration = Duration::from_millis(1500);
/// Running time between two "Working" notes, as in the Python gateway.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(180);

/// Show the typing action at once and then every `TYPING_INTERVAL`, until the future
/// is dropped. A failed or slow request is a debug line: it never stops the turn.
async fn keep_typing(adapter: &dyn PlatformAdapter, chat_id: &str) -> Infallible {
    loop {
        match tokio::time::timeout(TYPING_REQUEST_TIMEOUT, adapter.send_typing(chat_id)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => debug!(error = %e, "could not send the typing action"),
            Err(_) => debug!("the typing action timed out"),
        }
        tokio::time::sleep(TYPING_INTERVAL).await;
    }
}

/// Run `work` with the typing action on in the same task: it ends with `work`, also
/// when `work` is dropped, and its request never blocks `work`.
pub(crate) async fn with_typing<T>(
    adapter: &dyn PlatformAdapter,
    chat_id: &str,
    work: impl Future<Output = T>,
) -> T {
    tokio::select! {
        // Typing first: its request goes out before the first message of the turn.
        biased;
        never = keep_typing(adapter, chat_id) => match never {},
        out = work => out,
    }
}

/// Start of the row of a note.
const NOTE_PREFIX: &str = "ℹ️ ";

/// The last line of the history of a turn that the user interrupted: it tells the model that
/// the answer before it is not whole.
pub(crate) const INTERRUPTED_MARK: &str = "[This response was interrupted by the user.]";

/// A part of the course of a turn that stays in the chat.
#[derive(Debug)]
enum Block {
    /// The row of a tool call, found again by its id. Holds the row as the tool printed it:
    /// it is escaped when a message is built, so that the history keeps the raw row.
    Row { call_id: String, text: String },
    /// A note of the turn.
    Note(String),
    /// Text of the agent, or the error that ended the turn.
    Text(String),
    /// The reasoning of the model, or a part of it. A reasoning that does not fit one
    /// message goes on in the next one: `first` is false there, and the part has no title.
    Reasoning { text: String, first: bool },
}

impl Block {
    fn text(&self) -> &str {
        match self {
            Block::Row { text, .. }
            | Block::Note(text)
            | Block::Text(text)
            | Block::Reasoning { text, .. } => text,
        }
    }

    /// The block as the chat shows it: a row is escaped on a platform that renders Markdown,
    /// the reasoning gets its title and, in Markdown, its code block.
    fn shown(&self, markdown: bool) -> Cow<'_, str> {
        match self {
            Block::Row { text, .. } if markdown => Cow::Owned(escape_markdown(text)),
            Block::Reasoning { text, first } => Cow::Owned(reasoning_part(text, *first, markdown)),
            _ => Cow::Borrowed(self.text()),
        }
    }

    fn is_text(&self) -> bool {
        matches!(self, Block::Text(_))
    }

    fn is_reasoning(&self) -> bool {
        matches!(self, Block::Reasoning { .. })
    }

    /// A text and the reasoning have a blank line around them.
    fn is_spaced(&self) -> bool {
        self.is_text() || self.is_reasoning()
    }
}

/// Rows and notes follow each other after one line break; a text and the reasoning have a
/// blank line around them.
fn join_blocks<'a>(blocks: impl IntoIterator<Item = &'a Block>, markdown: bool) -> String {
    let mut out = String::new();
    let mut previous_is_spaced = None;
    for block in blocks {
        if let Some(previous_is_spaced) = previous_is_spaced {
            let spaced_between = block.is_spaced() || previous_is_spaced;
            out.push_str(if spaced_between { "\n\n" } else { "\n" });
        }
        out.push_str(&block.shown(markdown));
        previous_is_spaced = Some(block.is_spaced());
    }
    out
}

/// The reasoning, or a part of it, as a block of the chat. `first` is false for the
/// continuation of a reasoning: it has no title. On a platform that renders Markdown it is
/// a code block, so that nothing in the reasoning is taken for markup.
fn reasoning_part(text: &str, first: bool, markdown: bool) -> String {
    match (markdown, first) {
        (true, true) => {
            let fence = code_fence(text);
            format!("💭 **Reasoning:**\n{fence}\n{text}\n{fence}")
        }
        (true, false) => {
            let fence = code_fence(text);
            format!("{fence}\n{text}\n{fence}")
        }
        (false, true) => format!("💭 Reasoning:\n{text}"),
        (false, false) => text.to_string(),
    }
}

/// A fence for a Markdown code block that holds `text`: longer than any run of backquotes
/// in it, so that the text cannot end the block.
fn code_fence(text: &str) -> String {
    let (mut longest, mut run) = (0, 0);
    for c in text.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    "`".repeat(longest.max(2) + 1)
}

/// One chat message of a turn.
#[derive(Default)]
struct Msg {
    /// None: not sent yet, or gone.
    id: Option<String>,
    /// The turn does not touch the message any more: it is gone from the chat, or it was
    /// sent as it stays, or it shows the answer.
    gone: bool,
    blocks: Vec<Block>,
    /// What the chat shows now.
    shown: String,
}

/// The chat messages that show a turn while it runs, and at its end. The turn keeps its
/// blocks (tool rows, notes, text of the agent) in the order in which they happened. A
/// message that has no room for the next block is closed and the block starts a new one,
/// so nothing is cut away. Only the last message has a live tail: the draft of the text
/// the agent writes now, or the reasoning of the model. A message is sent at the first
/// flush that has something to show, then edited in place at most once per edit interval.
/// Its state is kept, so a failed send or edit never loses the last state. On a platform
/// that edits, a "Working" note of its own comes every `HEARTBEAT_INTERVAL` of a running
/// turn.
pub(crate) struct TurnMessage<'a> {
    adapter: &'a dyn PlatformAdapter,
    chat_id: &'a str,
    /// The platform can edit what it sent (`can_edit_sent`).
    editable: bool,
    /// The platform renders Markdown (`renders_markdown`).
    markdown: bool,
    /// The platform gave no id for a message, so nothing that it sent can be edited.
    blind: bool,
    limit: usize,
    interval: Duration,
    /// In the order of the chat; only the last one takes new blocks and the tail.
    msgs: Vec<Msg>,
    /// The text that the agent writes now.
    draft: String,
    /// The reasoning of the model that is not in a block yet: the live tail of the last
    /// message, kept whole.
    reasoning: String,
    /// `reasoning` goes on a reasoning whose first part is a block already: no title.
    reasoning_continued: bool,
    /// The last send or edit; before the first send, the first event of the turn.
    last_edit: Option<Instant>,
    dirty: bool,
    /// What the turn does now, for the "Working" note.
    activity: Option<String>,
    started: Instant,
    /// When the next "Working" note is due.
    heartbeat_at: Instant,
    /// The "Working" note in the chat, edited at the next beat.
    heartbeat_id: Option<String>,
    /// The chat refused a send or an edit for a rate limit: nothing goes out before this.
    paused_until: Option<Instant>,
}

/// The longest pause that the end of a turn waits out: `MAX_FLOOD_WAIT_SECS` of the
/// Telegram adapter.
const MAX_FLOOD_PAUSE: Duration = Duration::from_secs(300);

/// The wait that a refused send or edit names (`retry_after=30s` of the Telegram adapter).
fn retry_after(error: &GatewayError) -> Option<Duration> {
    let text = error.to_string();
    let rest = text.split_once("retry_after=")?.1;
    let secs = rest.split(|c: char| !c.is_ascii_digit()).next()?;
    secs.parse().ok().map(Duration::from_secs)
}

/// Telegram says so when the message was deleted or cannot be edited any more.
fn message_is_gone(error: &GatewayError) -> bool {
    let text = error.to_string().to_lowercase();
    [
        "message to edit not found",
        "message can't be edited",
        "message_id_invalid",
    ]
    .iter()
    .any(|gone| text.contains(gone))
}

/// Telegram refuses an edit that changes nothing; the message shows the text already.
fn edit_changed_nothing(error: &GatewayError) -> bool {
    error
        .to_string()
        .to_lowercase()
        .contains("message is not modified")
}

impl<'a> TurnMessage<'a> {
    pub(crate) fn new(
        adapter: &'a dyn PlatformAdapter,
        chat_id: &'a str,
        config: &StreamConfig,
    ) -> Self {
        let now = Instant::now();
        Self {
            adapter,
            chat_id,
            editable: adapter.can_edit_sent(),
            markdown: adapter.renders_markdown(),
            blind: false,
            limit: config.max_message_length,
            interval: Duration::from_millis(config.edit_interval_ms),
            msgs: Vec::new(),
            draft: String::new(),
            reasoning: String::new(),
            reasoning_continued: false,
            last_edit: None,
            dirty: false,
            activity: None,
            started: now,
            heartbeat_at: now + HEARTBEAT_INTERVAL,
            heartbeat_id: None,
            paused_until: None,
        }
    }

    /// Keep the pause that a refused send or edit asks for.
    fn keep_pause(&mut self, error: &GatewayError) {
        if let Some(wait) = retry_after(error) {
            self.paused_until = Some(Instant::now() + wait);
        }
    }

    /// Wait for the end of the pause, when it is a short one. True when it waited.
    async fn wait_out_pause(&self) -> bool {
        let now = Instant::now();
        match self.paused_until {
            Some(until) if until > now && until - now <= MAX_FLOOD_PAUSE => {
                tokio::time::sleep_until(until).await;
                true
            }
            _ => false,
        }
    }

    /// `edit` for the end of a turn: no later flush repeats it, so a rate limit is waited out.
    async fn last_edit_of(&mut self, i: usize, text: &str) -> bool {
        self.wait_out_pause().await;
        if self.edit(i, text).await {
            return true;
        }
        // The rate limit that this edit met.
        self.wait_out_pause().await && self.edit(i, text).await
    }

    /// Apply the events of the turn until it ends, sending and editing the messages and
    /// the "Working" note on the way. A platform that cannot edit shows no course of the
    /// turn: only the end of the turn counts there.
    pub(crate) async fn run(&mut self, mut events: UnboundedReceiver<TurnEvent>) {
        loop {
            let edit_at = self.next_edit_at();
            let event = tokio::select! {
                // Queued events first: an edit shows all of them at once.
                biased;
                event = events.recv() => event,
                () = tokio::time::sleep_until(edit_at.unwrap_or_else(Instant::now)), if edit_at.is_some() => {
                    self.flush().await;
                    continue;
                }
                () = tokio::time::sleep_until(self.heartbeat_at), if self.editable => {
                    self.heartbeat().await;
                    continue;
                }
            };
            match event {
                Some(TurnEvent::Done) | None => break,
                // A platform that cannot edit shows nothing on the way, but the turn is
                // still kept: the history of an interrupted turn needs it. No flush runs
                // there (`next_edit_at`), so nothing is sent.
                Some(TurnEvent::Text(text)) => {
                    // The reasoning before the text stays in the chat above it. A draft
                    // that is under way keeps its place: the reasoning waits for the next
                    // call, the end or the failure of the turn.
                    if self.draft.is_empty() {
                        self.commit_reasoning();
                    }
                    self.draft.push_str(&text);
                    self.mark_dirty();
                }
                Some(TurnEvent::Thinking(text)) => {
                    self.reasoning.push_str(&text);
                    self.mark_dirty();
                }
                Some(TurnEvent::Tool { call_id, row }) => {
                    if !self.update_row(&call_id, &row) {
                        // The text before a call and the reasoning of the call stay in the
                        // chat, above its row.
                        self.close_draft();
                        self.commit_reasoning();
                        self.push_block(Block::Row { call_id, text: row });
                    }
                    self.mark_dirty();
                }
                Some(TurnEvent::Note(note)) => {
                    let text = format!("{NOTE_PREFIX}{}", self.literal(&note));
                    let repeated = self
                        .msgs
                        .iter()
                        .rev()
                        .find_map(|msg| msg.blocks.last())
                        .is_some_and(|block| matches!(block, Block::Note(last) if *last == text));
                    if !repeated {
                        // The draft stays: the agent goes on writing it after the note.
                        self.push_split(&text, Block::Note);
                    }
                    self.mark_dirty();
                }
                Some(TurnEvent::Activity(text)) => {
                    self.activity = Some(text).filter(|text| !text.trim().is_empty());
                }
            }
            // The live reasoning stays whole: what the message has no room for becomes
            // blocks now, before a flush could cut it.
            self.spill_reasoning();
        }
    }

    /// `text` as the chat shows it literally: escaped where the platform renders Markdown.
    fn literal(&self, text: &str) -> String {
        if self.markdown {
            escape_markdown(text)
        } else {
            text.to_string()
        }
    }

    /// Room that blocks may fill in a message. The rest is for the live tail and for the
    /// rows of the message that grow when their call ends.
    fn fill_limit(&self) -> usize {
        (self.limit - self.limit / 4).max(1)
    }

    /// Replace the row of the call `call_id`, in the message that holds it. False when
    /// the call has no row yet.
    fn update_row(&mut self, call_id: &str, row: &str) -> bool {
        for block in self.msgs.iter_mut().flat_map(|msg| msg.blocks.iter_mut()) {
            if let Block::Row { call_id: id, text } = block {
                if id == call_id {
                    *text = row.to_string();
                    return true;
                }
            }
        }
        false
    }

    /// Move the draft into the course of the turn as a block of text.
    fn close_draft(&mut self) {
        let draft = std::mem::take(&mut self.draft);
        self.push_split(draft.trim(), Block::Text);
    }

    /// Cut `text` into parts of at most `limit` UTF-16 units. A chat that renders Markdown
    /// gets a code block that the cut splits as a code block in both parts.
    fn cut(&self, text: &str, limit: usize) -> Vec<String> {
        if self.markdown {
            split_markdown(text, limit)
        } else {
            split_message(text, limit)
        }
    }

    /// Add `text` as blocks made by `make`, each part of it short enough for a message.
    fn push_split(&mut self, text: &str, make: fn(String) -> Block) {
        for part in self.cut(text, self.fill_limit()) {
            let part = part.trim_matches(['\n', '\r']);
            if !part.trim().is_empty() {
                self.push_block(make(part.to_string()));
            }
        }
    }

    /// Add a block to the last message when it has room, else to a new message: a full
    /// message is closed and never cut.
    fn push_block(&mut self, block: Block) {
        let fill = self.fill_limit();
        let fits = self.msgs.last().is_some_and(|msg| {
            if msg.gone {
                return false;
            }
            let Some(last) = msg.blocks.last() else {
                return true;
            };
            let gap = if block.is_spaced() || last.is_spaced() {
                2
            } else {
                1
            };
            utf16_len(&join_blocks(&msg.blocks, self.markdown))
                + gap
                + utf16_len(&block.shown(self.markdown))
                <= fill
        });
        if !fits {
            self.msgs.push(Msg::default());
        }
        if let Some(msg) = self.msgs.last_mut() {
            msg.blocks.push(block);
        }
    }

    /// Units that the blocks of the last message take with the gap before the next block;
    /// 0 when the next block starts a message.
    fn last_used(&self) -> usize {
        match self.msgs.last() {
            Some(msg) if !msg.gone && !msg.blocks.is_empty() => {
                utf16_len(&join_blocks(&msg.blocks, self.markdown)) + 2
            }
            _ => 0,
        }
    }

    /// Room in units for the text of one part of `text`, a reasoning that is shown with
    /// its title (`first`) or without it, in a message that is empty.
    fn reasoning_budget(&self, text: &str, first: bool) -> usize {
        let overhead =
            utf16_len(&reasoning_part(text, first, self.markdown)).saturating_sub(utf16_len(text));
        self.fill_limit().saturating_sub(overhead).max(1)
    }

    /// The live reasoning becomes blocks of the turn, where it was written: above the
    /// row, the text or the note that follows it. A reasoning longer than a message is
    /// cut into the parts of a message each.
    fn commit_reasoning(&mut self) {
        let reasoning = std::mem::take(&mut self.reasoning);
        let mut first = !std::mem::take(&mut self.reasoning_continued);
        let mut rest = reasoning.trim();
        while !rest.trim().is_empty() {
            let budget = self.reasoning_budget(rest, first);
            let part = split_message(rest, budget)
                .into_iter()
                .next()
                .unwrap_or_default();
            rest = &rest[part.len()..];
            let text = part.trim_matches(['\n', '\r']);
            if !text.trim().is_empty() {
                self.push_block(Block::Reasoning {
                    text: text.to_string(),
                    first,
                });
                first = false;
            }
        }
    }

    /// The live reasoning whole, as the first message of an answer holds it. None when the
    /// model did not reason.
    fn take_reasoning_block(&mut self) -> Option<String> {
        let reasoning = std::mem::take(&mut self.reasoning);
        let first = !std::mem::take(&mut self.reasoning_continued);
        let text = reasoning.trim();
        (!text.is_empty()).then(|| reasoning_part(text, first, self.markdown))
    }

    /// Keep the live reasoning whole while the model thinks. It is the tail of the last
    /// message as long as it fits there. A reasoning that does not fit after the blocks of
    /// the message starts a new message; one that does not fit a message goes on in the
    /// next: the part that fills a message becomes a block and the rest is the tail of the
    /// message after it.
    fn spill_reasoning(&mut self) {
        loop {
            // The white space around the reasoning is not shown, but the rest keeps all of
            // its text: the next chunk of the stream goes on after it.
            let start = self.reasoning.len() - self.reasoning.trim_start().len();
            let text = self.reasoning.trim();
            if text.is_empty() {
                return;
            }
            let first = !self.reasoning_continued;
            let used = self.last_used();
            let shown = utf16_len(&reasoning_part(text, first, self.markdown));
            if used + shown <= self.fill_limit() {
                return;
            }
            if used > 0 {
                self.msgs.push(Msg::default());
                continue;
            }
            let text = text.to_string();
            let budget = self.reasoning_budget(&text, first);
            let part = split_message(&text, budget)
                .into_iter()
                .next()
                .unwrap_or_default();
            let block = part.trim_matches(['\n', '\r']);
            if !block.trim().is_empty() {
                self.push_block(Block::Reasoning {
                    text: block.to_string(),
                    first,
                });
            }
            self.reasoning.drain(..start + part.len());
            self.reasoning_continued = true;
        }
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        // The first send goes out one interval after the first event, so that its
        // notification has words and not one letter.
        self.last_edit.get_or_insert_with(Instant::now);
    }

    /// When the next send or edit may go out; None when there is nothing to show or the
    /// platform cannot edit what it sent.
    fn next_edit_at(&self) -> Option<Instant> {
        if !self.dirty || !self.editable || self.blind {
            return None;
        }
        let due = self.last_edit? + self.interval;
        Some(self.paused_until.map_or(due, |until| due.max(until)))
    }

    /// The live tail of the last message: the end of the draft in `room` UTF-16 units, or
    /// else the whole reasoning (`spill_reasoning` keeps it short enough for the message).
    /// None when there is nothing to show.
    fn tail(&self, room: usize) -> Option<String> {
        let draft = self.draft.trim();
        if !draft.is_empty() {
            if utf16_len(draft) <= room {
                return Some(draft.to_string());
            }
            // The end of a long draft shows what the agent writes now.
            let keep = room.checked_sub(1).filter(|keep| *keep > 0)?;
            return Some(format!("…{}", &draft[suffix_start(draft, keep)..]));
        }
        let text = self.reasoning.trim();
        if text.is_empty() {
            return None;
        }
        Some(reasoning_part(
            text,
            !self.reasoning_continued,
            self.markdown,
        ))
    }

    /// What message `i` shows now: its blocks, and under them the live tail when it is
    /// the last message.
    fn message_text(&self, i: usize) -> String {
        let blocks = join_blocks(&self.msgs[i].blocks, self.markdown);
        let text = if i + 1 < self.msgs.len() {
            blocks
        } else {
            let gap = if blocks.is_empty() { 0 } else { 2 };
            let room = self.limit.saturating_sub(utf16_len(&blocks) + gap);
            match self.tail(room) {
                Some(tail) if blocks.is_empty() => tail,
                Some(tail) => format!("{blocks}\n\n{tail}"),
                None => blocks,
            }
        };
        // A row that grew past its reserve is cut: the chat refuses a longer text.
        truncate_utf16(&text, self.limit).to_string()
    }

    /// True when a message has to be sent or edited to show the state.
    fn pending(&self) -> bool {
        let last_gone = self.msgs.last().is_none_or(|msg| msg.gone);
        if last_gone && !self.blind && self.tail(self.limit).is_some() {
            return true;
        }
        self.msgs.iter().enumerate().any(|(i, msg)| {
            let text = self.message_text(i);
            !msg.gone && !text.trim().is_empty() && (msg.id.is_none() || msg.shown != text)
        })
    }

    /// One send or edit, the first message that does not show its state yet. More are
    /// left to the next flushes, one interval apart.
    async fn flush(&mut self) {
        self.dirty = false;
        let last_gone = self.msgs.last().is_none_or(|msg| msg.gone);
        if last_gone && self.tail(self.limit).is_some() {
            self.msgs.push(Msg::default());
        }
        for i in 0..self.msgs.len() {
            if self.msgs[i].gone {
                continue;
            }
            let text = self.message_text(i);
            if text.trim().is_empty() {
                continue;
            }
            if self.msgs[i].id.is_none() {
                self.send_first(i, &text).await;
            } else if self.msgs[i].shown != text {
                self.edit(i, &text).await;
            } else {
                continue;
            }
            break;
        }
        self.dirty = self.pending();
    }

    /// Send message `i` for the first time. A refused send keeps the state dirty, so the
    /// next flush tries again. A lost connection does not say whether the chat took the
    /// message, and a second send could show it twice.
    async fn send_first(&mut self, i: usize, text: &str) {
        let result = self
            .adapter
            .send_message_with_id(self.chat_id, text, None)
            .await;
        self.last_edit = Some(Instant::now());
        match result {
            Ok(Some(id)) => {
                self.msgs[i].id = Some(id);
                self.msgs[i].shown = text.to_string();
            }
            Ok(None) => {
                warn!("the platform gave no id for a message of the turn");
                self.cannot_edit(i, text);
            }
            Err(e @ GatewayError::ConnectionFailed(_)) => {
                warn!(error = %e, "a message of the turn may or may not be in the chat");
                self.cannot_edit(i, text);
            }
            Err(e) => {
                warn!(error = %e, "could not send a message of the turn");
                self.keep_pause(&e);
            }
        }
    }

    /// Message `i` counts as in the chat, with no id to edit it by: the rest of the turn
    /// is not shown live.
    fn cannot_edit(&mut self, i: usize, text: &str) {
        self.msgs[i].gone = true;
        self.msgs[i].shown = text.to_string();
        self.blind = true;
    }

    /// The "Working" note. It is a message of its own, because an edit gives no
    /// notification and the answer must be a new message; it stays in the chat after the
    /// turn. A failed note is a debug line.
    async fn heartbeat(&mut self) {
        let minutes = (self.heartbeat_at - self.started).as_secs() / 60;
        self.heartbeat_at += HEARTBEAT_INTERVAL;
        if self
            .paused_until
            .is_some_and(|until| until > Instant::now())
        {
            return;
        }
        let mut text = format!("⏳ Working — {minutes} min");
        if let Some(activity) = &self.activity {
            text.push_str(" — ");
            text.push_str(activity);
        }
        let text = self.literal(&text);
        if let Some(id) = &self.heartbeat_id {
            match self.adapter.edit_message(self.chat_id, id, &text).await {
                Ok(()) => return,
                Err(e) => debug!(error = %e, "could not edit the working note, sending it again"),
            }
        }
        match self
            .adapter
            .send_message_with_id(self.chat_id, &text, None)
            .await
        {
            Ok(id) => self.heartbeat_id = id,
            Err(e) => debug!(error = %e, "could not send the working note"),
        }
    }

    /// Put `text` into message `i`. True when the message shows `text` now. A failed edit
    /// keeps the state dirty, so the next one tries again; a message that is gone is not
    /// edited any more. False at once when the message was not sent.
    async fn edit(&mut self, i: usize, text: &str) -> bool {
        let Some(id) = self.msgs.get(i).and_then(|msg| msg.id.clone()) else {
            return false;
        };
        if self.msgs[i].shown == text {
            return true;
        }
        let result = self.adapter.edit_message(self.chat_id, &id, text).await;
        self.last_edit = Some(Instant::now());
        match result {
            Ok(()) => {
                self.msgs[i].shown = text.to_string();
                true
            }
            Err(e) if edit_changed_nothing(&e) => {
                self.msgs[i].shown = text.to_string();
                true
            }
            Err(e) if message_is_gone(&e) => {
                warn!(error = %e, "a message of the turn is gone");
                self.msgs[i].id = None;
                self.msgs[i].gone = true;
                false
            }
            Err(e) => {
                warn!(error = %e, "could not edit a message of the turn");
                self.keep_pause(&e);
                self.dirty = true;
                false
            }
        }
    }

    /// Bring every message of the turn to its blocks alone, without the live tail: a
    /// message that was never sent is sent as a new message, one in the chat is edited.
    /// True when the chat shows all of them.
    async fn settle(&mut self) -> bool {
        let mut shown = true;
        for i in 0..self.msgs.len() {
            if self.msgs[i].gone {
                continue;
            }
            let text = join_blocks(&self.msgs[i].blocks, self.markdown);
            if text.trim().is_empty() {
                continue;
            }
            if self.msgs[i].id.is_some() {
                shown &= self.last_edit_of(i, &text).await;
                continue;
            }
            self.wait_out_pause().await;
            match self.adapter.send_message(self.chat_id, &text, None).await {
                // In the chat now (or maybe, after a lost connection), and nothing is
                // known to edit it with.
                Ok(()) | Err(GatewayError::ConnectionFailed(_)) => {
                    self.msgs[i].gone = true;
                    self.msgs[i].shown = text;
                }
                Err(e) => {
                    warn!(error = %e, "could not send a message of the turn");
                    shown = false;
                }
            }
        }
        shown
    }

    /// Deliver the answer of a finished turn whole. Without tool calls, notes, text or a
    /// reasoning that filled a message before the answer, the message becomes the first part
    /// of the answer, with the whole reasoning above it. Otherwise it keeps the course of the
    /// turn (an edit gives no notification), the reasoning that is left joins it as a block,
    /// and the answer comes as new messages. With no message of the turn in the chat, or one
    /// that cannot be edited, every part is a new message.
    pub(crate) async fn deliver(&mut self, response: &str) -> Result<(), GatewayError> {
        if !self.editable {
            if !response.trim().is_empty() {
                self.adapter
                    .send_message(self.chat_id, response, None)
                    .await?;
            }
            return Ok(());
        }
        // The chat refuses a text of only white space ("message text is empty").
        let body = if response.trim().is_empty() {
            EMPTY_ANSWER
        } else {
            response
        };
        // What was written before is no part of the answer any more.
        self.draft.clear();
        let mut parts = if self.msgs.iter().all(|msg| msg.blocks.is_empty()) {
            let answer = match self.take_reasoning_block() {
                Some(reasoning) => format!("{reasoning}\n\n{body}"),
                None => body.to_string(),
            };
            let mut parts = self.cut(&answer, self.limit).into_iter();
            let first = parts.next().unwrap_or_default();
            let last = self.msgs.len().saturating_sub(1);
            if self.last_edit_of(last, &first).await {
                // The message shows the answer now: nothing of the turn may overwrite it.
                self.msgs[last].gone = true;
            } else if self.msgs.get(last).is_none_or(|msg| msg.shown != first) {
                // Not sent yet: a message that shows `first` without an id is not repeated.
                self.adapter
                    .send_message(self.chat_id, &first, None)
                    .await?;
            }
            parts
        } else {
            self.commit_reasoning();
            self.settle().await;
            self.cut(body, self.limit).into_iter()
        };
        for part in parts.by_ref() {
            // A white space tail (a line of the limit, then a line break) is no message.
            if part.trim().is_empty() {
                continue;
            }
            self.adapter.send_message(self.chat_id, &part, None).await?;
        }
        Ok(())
    }

    /// Tell the chat that the turn failed: the course of the turn stays, the text written
    /// so far too, and the error text follows them. When no message of the turn can take
    /// it (nothing was sent yet, the platform cannot edit, or the edit failed) the error is
    /// a new message, because the chat would show nothing at all.
    pub(crate) async fn fail(&mut self, error: &str) {
        let note = format!("⚠️ Error: {}", self.literal(error));
        if !self.editable {
            if let Err(e) = self.adapter.send_message(self.chat_id, &note, None).await {
                warn!(error = %e, "could not tell the chat about the failed turn");
            }
            return;
        }
        self.end_with_note(&note).await;
    }

    /// Close the course of the turn with `note`: the draft joins the course, the note goes
    /// under it. When no message of the turn can take the note, it is a new message.
    async fn end_with_note(&mut self, note: &str) {
        self.close_draft();
        // The reasoning stays above the note.
        self.commit_reasoning();
        self.push_split(note, Block::Text);
        if !self.settle().await {
            if let Err(e) = self.adapter.send_message(self.chat_id, note, None).await {
                warn!(error = %e, "could not tell the chat about the ended turn");
            }
        }
    }

    /// The turn was interrupted, which is no error: the course of the turn and the text
    /// written so far stay in the chat whole, and `notice` follows them. A turn that showed
    /// nothing gets no message. A platform that cannot edit never showed the course: it gets
    /// the text of the agent and the notice, or nothing when there is no text.
    ///
    /// Returns the turn as the history of the session keeps it, whatever the platform shows:
    /// the rows and the texts in order (no reasoning, no notes), then `INTERRUPTED_MARK`.
    pub(crate) async fn interrupt(&mut self, notice: &str) -> String {
        self.close_draft();
        let course = join_blocks(
            self.msgs
                .iter()
                .flat_map(|msg| &msg.blocks)
                .filter(|block| !matches!(block, Block::Note(_)) && !block.is_reasoning()),
            false,
        );
        let history = if course.is_empty() {
            INTERRUPTED_MARK.to_string()
        } else {
            format!("{course}\n\n{INTERRUPTED_MARK}")
        };
        let note = self.literal(notice);
        if !self.editable {
            let texts = join_blocks(
                self.msgs
                    .iter()
                    .flat_map(|msg| &msg.blocks)
                    .filter(|block| block.is_text()),
                false,
            );
            if !texts.is_empty() {
                for part in split_message(&format!("{texts}\n\n{note}"), self.limit) {
                    if let Err(e) = self.adapter.send_message(self.chat_id, &part, None).await {
                        warn!(error = %e, "could not tell the chat about the interrupted turn");
                    }
                }
            }
            return history;
        }
        // A message with only the live tail (the reasoning) has no block, but it is in the
        // chat: the reasoning stays there and the notice follows it. A turn whose reasoning
        // was never sent showed nothing: it gets no message.
        if self
            .msgs
            .iter()
            .any(|msg| !msg.blocks.is_empty() || msg.id.is_some())
        {
            self.end_with_note(&note).await;
        }
        history
    }
}

// ---------------------------------------------------------------------------
// StreamConsumer
// ---------------------------------------------------------------------------

/// Single-stream lifecycle manager — the Rust analogue of
/// `GatewayStreamConsumer` in Python.
///
/// Accumulates deltas, enforces rate-limited edit intervals, handles
/// flood-control backoff, cursor animation, segment breaks (tool boundaries),
/// and fallback delivery when progressive edits stop working.
///
/// This struct is *transport-agnostic*: it decides **what** to display and
/// **when** to flush, but the actual send/edit calls remain the caller's
/// responsibility (via the returned decisions from `should_flush`,
/// `get_display_text`, `needs_new_message`, etc.).
#[derive(Debug)]
pub struct StreamConsumer {
    config: StreamConfig,
    chat_id: String,
    platform: String,
    message_id: Option<String>,
    accumulated: String,
    already_sent: bool,
    edit_supported: bool,
    last_edit_time: Option<Instant>,
    last_sent_text: String,
    fallback_final_send: bool,
    fallback_prefix: String,
    flood_strikes: u8,
    max_flood_strikes: u8,
    current_edit_interval_ms: u64,
    final_response_sent: bool,
}

impl StreamConsumer {
    /// Create a new consumer for a single stream.
    pub fn new(platform: &str, chat_id: &str, config: StreamConfig) -> Self {
        let interval = config.edit_interval_ms;
        Self {
            config,
            chat_id: chat_id.to_string(),
            platform: platform.to_string(),
            message_id: None,
            accumulated: String::new(),
            already_sent: false,
            edit_supported: true,
            last_edit_time: None,
            last_sent_text: String::new(),
            fallback_final_send: false,
            fallback_prefix: String::new(),
            flood_strikes: 0,
            max_flood_strikes: default_max_flood_strikes(),
            current_edit_interval_ms: interval,
            final_response_sent: false,
        }
    }

    // -- Accessors ----------------------------------------------------------

    pub fn chat_id(&self) -> &str {
        &self.chat_id
    }

    pub fn platform(&self) -> &str {
        &self.platform
    }

    pub fn message_id(&self) -> Option<&str> {
        self.message_id.as_deref()
    }

    pub fn accumulated(&self) -> &str {
        &self.accumulated
    }

    pub fn already_sent(&self) -> bool {
        self.already_sent
    }

    pub fn final_response_sent(&self) -> bool {
        self.final_response_sent
    }

    pub fn edit_supported(&self) -> bool {
        self.edit_supported
    }

    pub fn fallback_final_send(&self) -> bool {
        self.fallback_final_send
    }

    pub fn flood_strikes(&self) -> u8 {
        self.flood_strikes
    }

    pub fn current_edit_interval_ms(&self) -> u64 {
        self.current_edit_interval_ms
    }

    pub fn config(&self) -> &StreamConfig {
        &self.config
    }

    // -- Delta / segment lifecycle ------------------------------------------

    /// Accumulate a text delta.
    pub fn on_delta(&mut self, text: &str) {
        if !text.is_empty() {
            self.accumulated.push_str(text);
        }
    }

    /// Finalize the current segment.  The caller should deliver the current
    /// `accumulated` text as a final (cursor-less) edit, then call
    /// `reset_segment` before feeding subsequent deltas.
    pub fn on_segment_break(&mut self) {
        // Nothing to mutate here — the caller inspects `accumulated` and
        // decides how to flush.  This is intentionally a no-op hook so that
        // higher-level orchestrators can pattern-match on it.
    }

    /// Signal that the stream is done.
    pub fn mark_done(&mut self) {
        if self.already_sent && !self.accumulated.is_empty() {
            self.final_response_sent = true;
        }
    }

    // -- Flush decision -----------------------------------------------------

    /// Should the caller flush an edit right now?
    ///
    /// Returns `true` when enough time has elapsed since the last edit *or*
    /// the buffer has grown past the threshold.
    pub fn should_flush(&self) -> bool {
        if self.accumulated.is_empty() {
            return false;
        }
        if !self.edit_supported {
            return false;
        }

        if self.accumulated.len() >= self.config.buffer_threshold {
            return true;
        }

        match self.last_edit_time {
            Some(last) => {
                let elapsed = last.elapsed().as_millis() as u64;
                elapsed >= self.current_edit_interval_ms
            }
            None => self.accumulated.len() >= self.config.buffer_threshold,
        }
    }

    // -- Display text -------------------------------------------------------

    /// Return the text to display.  Appends the cursor when `is_final` is
    /// false.
    pub fn get_display_text(&self, is_final: bool) -> String {
        if is_final || self.config.cursor.is_empty() {
            self.accumulated.clone()
        } else {
            format!("{}{}", self.accumulated, self.config.cursor)
        }
    }

    /// The visible prefix already delivered to the user — the last sent text
    /// with the cursor stripped.
    fn visible_prefix(&self) -> String {
        let prefix = &self.last_sent_text;
        if !self.config.cursor.is_empty() && prefix.ends_with(&self.config.cursor) {
            prefix[..prefix.len() - self.config.cursor.len()].to_string()
        } else {
            prefix.clone()
        }
    }

    /// Return only the portion of `final_text` the user has **not** already
    /// seen.  Used by the fallback path to avoid re-sending visible content.
    pub fn continuation_text(&self, final_text: &str) -> String {
        let prefix = if self.fallback_prefix.is_empty() {
            self.visible_prefix()
        } else {
            self.fallback_prefix.clone()
        };
        if !prefix.is_empty() && final_text.starts_with(&prefix) {
            final_text[prefix.len()..].trim_start().to_string()
        } else {
            final_text.to_string()
        }
    }

    // -- Edit result callbacks ----------------------------------------------

    /// Record a successful edit.  Resets flood strikes and updates tracking.
    pub fn mark_edit_success(&mut self, message_id: &str) {
        self.message_id = Some(message_id.to_string());
        self.already_sent = true;
        self.last_sent_text = self.get_display_text(false);
        self.last_edit_time = Some(Instant::now());
        self.flood_strikes = 0;
    }

    /// Record a failed edit.
    ///
    /// When `is_flood` is true, uses adaptive backoff: doubles the edit
    /// interval and increments the flood-strike counter.  After
    /// `max_flood_strikes` consecutive flood failures, permanently disables
    /// progressive edits and enters fallback mode.
    ///
    /// Non-flood failures immediately enter fallback mode.
    pub fn mark_edit_failed(&mut self, is_flood: bool) {
        if is_flood {
            self.flood_strikes += 1;
            self.current_edit_interval_ms = (self.current_edit_interval_ms * 2).min(10_000);

            if self.flood_strikes < self.max_flood_strikes {
                self.last_edit_time = Some(Instant::now());
                return;
            }
        }

        self.fallback_prefix = self.visible_prefix();
        self.fallback_final_send = true;
        self.edit_supported = false;
        self.already_sent = true;
    }

    // -- Segment management -------------------------------------------------

    /// Does the consumer need the caller to start a new message (i.e., there
    /// is no current `message_id` to edit)?
    pub fn needs_new_message(&self) -> bool {
        self.message_id.is_none()
    }

    /// Reset segment state after a segment break or commentary delivery.
    /// Clears `message_id`, `accumulated`, `last_sent_text`, and the
    /// fallback fields so the next delta starts a fresh message.
    pub fn reset_segment(&mut self) {
        self.message_id = None;
        self.accumulated.clear();
        self.last_sent_text.clear();
        self.fallback_final_send = false;
        self.fallback_prefix.clear();
    }

    /// Variant of `reset_segment` that preserves the `"__no_edit__"` sentinel
    /// — used on segment breaks when the platform never returned a real
    /// message ID.
    pub fn reset_segment_preserve_no_edit(&mut self) {
        if self.message_id.as_deref() == Some("__no_edit__") {
            return;
        }
        self.reset_segment();
    }

    /// Whether the last sent text matches `text`, meaning an edit would be
    /// redundant.
    pub fn is_redundant_edit(&self, text: &str) -> bool {
        !self.last_sent_text.is_empty() && self.last_sent_text == text
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- StreamConfig -------------------------------------------------------

    #[test]
    fn stream_config_default() {
        let config = StreamConfig::default();
        assert_eq!(config.edit_interval_ms, 800);
        assert_eq!(config.buffer_threshold, 50);
        assert_eq!(config.max_message_length, 4096);
        assert_eq!(config.cursor, " ▉");
    }

    // -- StreamSegmentEvent -------------------------------------------------

    #[test]
    fn segment_event_variants() {
        let delta = StreamSegmentEvent::Delta("hello".into());
        assert_eq!(delta, StreamSegmentEvent::Delta("hello".into()));
        assert_ne!(delta, StreamSegmentEvent::SegmentBreak);
        assert_ne!(delta, StreamSegmentEvent::Done);

        let commentary = StreamSegmentEvent::Commentary("thinking…".into());
        assert_eq!(
            commentary,
            StreamSegmentEvent::Commentary("thinking…".into()),
        );
    }

    // -- StreamHandle -------------------------------------------------------

    #[test]
    fn stream_handle_new() {
        let handle = StreamHandle::new("telegram", "chat123");
        assert_eq!(handle.platform, "telegram");
        assert_eq!(handle.chat_id, "chat123");
        assert!(handle.message_id.is_none());
        assert!(handle.content.is_empty());
        assert!(handle.edit_supported);
        assert!(!handle.already_sent);
        assert!(!handle.final_response_sent);
        assert!(!handle.fallback_final_send);
        assert_eq!(handle.flood_strikes, 0);
        assert_eq!(handle.max_flood_strikes, 3);
        assert_eq!(handle.current_edit_interval_ms, 800);
        assert!(handle.last_sent_text.is_empty());
    }

    // -- StreamManager ------------------------------------------------------

    #[tokio::test]
    async fn stream_manager_start_and_finish() {
        let manager = StreamManager::with_defaults();
        let handle = manager.start_stream("telegram", "chat1").await;
        let id = handle.id.clone();

        let content = manager.get_stream_content(&id).await;
        assert_eq!(content, Some(String::new()));

        let final_content = manager.finish_stream(&id).await;
        assert_eq!(final_content, Some(String::new()));

        assert!(manager.get_stream_content(&id).await.is_none());
    }

    #[tokio::test]
    async fn stream_manager_update_and_flush() {
        let manager = StreamManager::new(StreamConfig {
            edit_interval_ms: 0,
            buffer_threshold: 5,
            max_message_length: 4096,
            cursor: default_cursor(),
        });

        let handle = manager.start_stream("telegram", "chat1").await;
        let id = handle.id.clone();

        let should_flush = manager.update_stream(&id, "hi").await;
        assert!(should_flush.is_some());

        let should_flush = manager.update_stream(&id, "hello world!").await;
        assert_eq!(should_flush, Some(true));
    }

    #[test]
    fn stream_manager_split_content_short() {
        let config = StreamConfig {
            max_message_length: 100,
            ..Default::default()
        };
        let manager = StreamManager::new(config);
        let chunks = manager.split_content("short message");
        assert_eq!(chunks.len(), 1);
    }

    #[test]
    fn stream_manager_split_content_long() {
        let config = StreamConfig {
            max_message_length: 10,
            ..Default::default()
        };
        let manager = StreamManager::new(config);
        let long = "abcdefghij\nklmnopqrst";
        let chunks = manager.split_content(long);
        assert!(chunks.len() >= 2);
    }

    // -- StreamConsumer -----------------------------------------------------

    #[test]
    fn consumer_new_defaults() {
        let c = StreamConsumer::new("telegram", "chat1", StreamConfig::default());
        assert_eq!(c.platform(), "telegram");
        assert_eq!(c.chat_id(), "chat1");
        assert!(c.message_id().is_none());
        assert!(c.accumulated().is_empty());
        assert!(!c.already_sent());
        assert!(!c.final_response_sent());
        assert!(c.edit_supported());
        assert!(!c.fallback_final_send());
        assert_eq!(c.flood_strikes(), 0);
        assert_eq!(c.current_edit_interval_ms(), 800);
    }

    #[test]
    fn consumer_on_delta_accumulates() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        c.on_delta("Hello");
        c.on_delta(", world!");
        assert_eq!(c.accumulated(), "Hello, world!");
    }

    #[test]
    fn consumer_empty_delta_ignored() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        c.on_delta("");
        assert!(c.accumulated().is_empty());
    }

    #[test]
    fn consumer_display_text_with_cursor() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        c.on_delta("streaming");
        assert_eq!(c.get_display_text(false), "streaming ▉");
        assert_eq!(c.get_display_text(true), "streaming");
    }

    #[test]
    fn consumer_display_text_no_cursor() {
        let config = StreamConfig {
            cursor: String::new(),
            ..Default::default()
        };
        let mut c = StreamConsumer::new("tg", "c1", config);
        c.on_delta("streaming");
        assert_eq!(c.get_display_text(false), "streaming");
        assert_eq!(c.get_display_text(true), "streaming");
    }

    #[test]
    fn consumer_mark_edit_success() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        c.on_delta("hello");
        c.mark_edit_success("msg_42");

        assert_eq!(c.message_id(), Some("msg_42"));
        assert!(c.already_sent());
        assert_eq!(c.flood_strikes(), 0);
        assert_eq!(c.last_sent_text, "hello ▉");
    }

    #[test]
    fn consumer_flood_backoff() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        c.on_delta("text");
        c.mark_edit_success("msg_1");

        // First flood strike — doubles interval, does NOT disable edits.
        c.mark_edit_failed(true);
        assert_eq!(c.flood_strikes(), 1);
        assert_eq!(c.current_edit_interval_ms(), 1600);
        assert!(c.edit_supported());

        // Second flood strike
        c.mark_edit_failed(true);
        assert_eq!(c.flood_strikes(), 2);
        assert_eq!(c.current_edit_interval_ms(), 3200);
        assert!(c.edit_supported());

        // Third strike — disables edits, enters fallback
        c.mark_edit_failed(true);
        assert_eq!(c.flood_strikes(), 3);
        assert!(!c.edit_supported());
        assert!(c.fallback_final_send());
    }

    #[test]
    fn consumer_non_flood_failure_immediate_fallback() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        c.on_delta("text");
        c.mark_edit_success("msg_1");

        c.mark_edit_failed(false);
        assert!(!c.edit_supported());
        assert!(c.fallback_final_send());
        assert!(c.already_sent());
    }

    #[test]
    fn consumer_continuation_text() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        c.on_delta("Hello world, ");
        c.mark_edit_success("msg_1");

        // Simulate fallback — the visible prefix is "Hello world, " (cursor stripped).
        c.mark_edit_failed(false);

        let full = "Hello world, this is the rest";
        let cont = c.continuation_text(full);
        assert_eq!(cont, "this is the rest");
    }

    #[test]
    fn consumer_continuation_no_prefix() {
        let c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        let cont = c.continuation_text("brand new text");
        assert_eq!(cont, "brand new text");
    }

    #[test]
    fn consumer_needs_new_message() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        assert!(c.needs_new_message());

        c.mark_edit_success("msg_1");
        assert!(!c.needs_new_message());
    }

    #[test]
    fn consumer_reset_segment() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        c.on_delta("data");
        c.mark_edit_success("msg_1");
        c.fallback_final_send = true;
        c.fallback_prefix = "prefix".to_string();

        c.reset_segment();

        assert!(c.message_id().is_none());
        assert!(c.accumulated().is_empty());
        assert!(c.last_sent_text.is_empty());
        assert!(!c.fallback_final_send());
        assert!(c.fallback_prefix.is_empty());
    }

    #[test]
    fn consumer_reset_segment_preserve_no_edit() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        c.message_id = Some("__no_edit__".to_string());
        c.on_delta("data");

        c.reset_segment_preserve_no_edit();
        assert_eq!(c.message_id(), Some("__no_edit__"));
        assert!(!c.accumulated().is_empty());
    }

    #[test]
    fn consumer_is_redundant_edit() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        assert!(!c.is_redundant_edit("anything"));

        c.on_delta("hello");
        c.mark_edit_success("msg_1");
        assert!(c.is_redundant_edit("hello ▉"));
        assert!(!c.is_redundant_edit("hello world ▉"));
    }

    #[test]
    fn consumer_should_flush_empty() {
        let c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        assert!(!c.should_flush());
    }

    #[test]
    fn consumer_should_flush_buffer_threshold() {
        let config = StreamConfig {
            buffer_threshold: 5,
            ..Default::default()
        };
        let mut c = StreamConsumer::new("tg", "c1", config);
        c.on_delta("hi");
        // 2 chars < threshold 5 and no prior edit → no flush
        assert!(!c.should_flush());

        c.on_delta("hello");
        // 7 chars ≥ threshold 5 → flush
        assert!(c.should_flush());
    }

    #[test]
    fn consumer_should_flush_not_when_edits_disabled() {
        let config = StreamConfig {
            buffer_threshold: 2,
            ..Default::default()
        };
        let mut c = StreamConsumer::new("tg", "c1", config);
        c.on_delta("lots of text");
        c.edit_supported = false;
        assert!(!c.should_flush());
    }

    #[test]
    fn consumer_mark_done() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        c.on_delta("response");
        c.already_sent = true;
        c.mark_done();
        assert!(c.final_response_sent());
    }

    #[test]
    fn consumer_mark_done_no_content() {
        let mut c = StreamConsumer::new("tg", "c1", StreamConfig::default());
        c.already_sent = true;
        c.mark_done();
        assert!(!c.final_response_sent());
    }

    // -- Text limits ----------------------------------------------------------

    #[test]
    fn split_message_counts_utf16_units_and_loses_nothing() {
        // 2 units per emoji, 1 per Cyrillic letter, 4 bytes and 2 bytes in UTF-8.
        let text = format!("{}\n{}", "🙂".repeat(3000), "ж".repeat(5000));
        let parts = split_message(&text, 4096);
        assert_eq!(parts.concat(), text);
        assert!(
            parts.iter().all(|part| utf16_len(part) <= 4096),
            "{parts:?}"
        );
        assert!(parts.len() >= 3);
        assert_eq!(split_message("", 4096), vec![String::new()]);
    }

    #[test]
    fn split_message_prefers_a_line_break_and_survives_a_wide_letter() {
        let parts = split_message("aaaa\nbbbb\ncc", 6);
        assert_eq!(parts, vec!["aaaa\n", "bbbb\n", "cc"]);
        assert_eq!(split_message("🙂🙂", 1).concat(), "🙂🙂");
    }

    #[test]
    fn split_message_makes_no_part_of_only_white_space() {
        // A line of exactly the limit, a line break, a longer line: a cut at the break
        // would leave the part "\n", which the chat refuses.
        let text = "aaaa\nbbbbbb";
        let parts = split_message(text, 4);
        assert_eq!(parts.concat(), text);
        assert!(
            parts.iter().all(|part| !part.trim().is_empty()),
            "{parts:?}"
        );
    }

    #[test]
    fn truncate_utf16_does_not_cut_inside_an_emoji() {
        assert_eq!(truncate_utf16("a🙂b", 2), "a");
        assert_eq!(truncate_utf16("a🙂b", 3), "a🙂");
        assert_eq!(truncate_utf16("abc", 10), "abc");
    }

    // -- escape_markdown, code_fence ----------------------------------------------

    #[test]
    fn escape_markdown_puts_a_backslash_before_every_ascii_punctuation() {
        assert_eq!(
            escape_markdown("💻 $ rg 'a_*b*' [x](y)  0.4s"),
            "💻 \\$ rg \\'a\\_\\*b\\*\\' \\[x\\]\\(y\\)  0\\.4s"
        );
        assert_eq!(escape_markdown("Привет 🙂"), "Привет 🙂");
        assert_eq!(escape_markdown(""), "");
    }

    #[test]
    fn code_fence_is_longer_than_any_run_of_backquotes() {
        assert_eq!(code_fence("no quotes"), "```");
        assert_eq!(code_fence("a ` b ``` c"), "````");
        assert_eq!(code_fence("`````x``"), "``````");
    }

    // -- chat_error_text ----------------------------------------------------------

    #[test]
    fn chat_error_has_no_token_url_or_home_path() {
        let text = chat_error_text(
            "Telegram API request failed: https://api.telegram.org/bot123456:ABCDEFGHIJKLMNOPQRSTUVWXYZ012345/getMe\n\
             and 654321:ZYXWVUTSRQPONMLKJIHGFEDCBA98765 read /Users/bob/.hermes/auth.json, key sk-abcdefghijklmnopqrstuvwxyz",
        );
        assert!(!text.contains('\n'));
        for secret in [
            "123456:",
            "654321:",
            "api.telegram.org",
            "/Users/bob",
            "sk-abcdef",
            "http",
        ] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        assert!(text.contains("Telegram API request failed"), "{text}");
    }

    #[test]
    fn chat_error_is_cut_on_a_character_boundary() {
        let text = chat_error_text(&"ошибка ".repeat(200));
        assert_eq!(text.chars().count(), CHAT_ERROR_MAX_CHARS);
        assert!(text.ends_with('…'));
    }

    // -- The message of a running turn ------------------------------------------

    use std::collections::VecDeque;
    use std::sync::Mutex as StdMutex;

    use hermes_core::traits::ParseMode;

    /// A chat that records `edit:TEXT` and `send:TEXT` in order, with the time of each.
    #[derive(Default)]
    struct FakeChat {
        calls: StdMutex<Vec<(Instant, String)>>,
        /// The next edits fail with these errors, one error per edit.
        edit_errors: StdMutex<VecDeque<GatewayError>>,
        /// The next sends that return an id fail with these errors, one per send.
        send_id_errors: StdMutex<VecDeque<GatewayError>>,
        /// The chat takes the message, but the request for its id times out.
        loses_replies: bool,
        /// A platform that cannot edit what it sent.
        plain: bool,
        /// The platform renders Markdown.
        markdown: bool,
        /// The texts in the chat, in the order of the messages; the id of a message is
        /// its place in this list.
        chat: StdMutex<Vec<String>>,
        /// Every typing request fails.
        typing_fails: bool,
        /// Every typing request waits for ever.
        typing_hangs: bool,
    }

    impl FakeChat {
        fn log(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(_, call)| call.clone())
                .collect()
        }

        /// What the chat shows now, message by message.
        fn texts(&self) -> Vec<String> {
            self.chat.lock().unwrap().clone()
        }

        fn fail_edits(&self, errors: Vec<GatewayError>) {
            *self.edit_errors.lock().unwrap() = errors.into();
        }

        fn fail_sends_with_id(&self, errors: Vec<GatewayError>) {
            *self.send_id_errors.lock().unwrap() = errors.into();
        }

        fn typing_count(&self) -> usize {
            self.log().iter().filter(|call| *call == "typing").count()
        }

        fn record(&self, call: String) {
            self.calls.lock().unwrap().push((Instant::now(), call));
        }
    }

    #[async_trait::async_trait]
    impl PlatformAdapter for FakeChat {
        async fn start(&self) -> Result<(), GatewayError> {
            Ok(())
        }
        async fn stop(&self) -> Result<(), GatewayError> {
            Ok(())
        }
        async fn send_message(
            &self,
            _chat_id: &str,
            text: &str,
            _parse_mode: Option<ParseMode>,
        ) -> Result<(), GatewayError> {
            self.record(format!("send:{text}"));
            self.chat.lock().unwrap().push(text.to_string());
            Ok(())
        }
        async fn send_message_with_id(
            &self,
            _chat_id: &str,
            text: &str,
            _parse_mode: Option<ParseMode>,
        ) -> Result<Option<String>, GatewayError> {
            self.record(format!("send+id:{text}"));
            if let Some(error) = self.send_id_errors.lock().unwrap().pop_front() {
                return Err(error);
            }
            let mut chat = self.chat.lock().unwrap();
            chat.push(text.to_string());
            if self.loses_replies {
                return Err(GatewayError::ConnectionFailed("timed out".into()));
            }
            Ok(Some((chat.len() - 1).to_string()))
        }
        fn can_edit_sent(&self) -> bool {
            !self.plain
        }
        fn renders_markdown(&self) -> bool {
            self.markdown
        }
        async fn send_typing(&self, _chat_id: &str) -> Result<(), GatewayError> {
            self.record("typing".into());
            if self.typing_hangs {
                std::future::pending::<()>().await;
            }
            if self.typing_fails {
                return Err(GatewayError::SendFailed("HTTP 500".into()));
            }
            Ok(())
        }
        async fn edit_message(
            &self,
            _chat_id: &str,
            message_id: &str,
            text: &str,
        ) -> Result<(), GatewayError> {
            self.record(format!("edit:{text}"));
            if let Some(error) = self.edit_errors.lock().unwrap().pop_front() {
                return Err(error);
            }
            let place: usize = message_id.parse().expect("an id of this chat");
            self.chat.lock().unwrap()[place] = text.to_string();
            Ok(())
        }
        async fn send_file(
            &self,
            _chat_id: &str,
            _file_path: &str,
            _caption: Option<&str>,
        ) -> Result<(), GatewayError> {
            Ok(())
        }
        fn is_running(&self) -> bool {
            true
        }
        fn platform_name(&self) -> &str {
            "fake"
        }
    }

    fn interval(ms: u64) -> StreamConfig {
        StreamConfig {
            edit_interval_ms: ms,
            ..Default::default()
        }
    }

    fn tool(call_id: &str, row: &str) -> TurnEvent {
        TurnEvent::Tool {
            call_id: call_id.into(),
            row: row.into(),
        }
    }

    /// Run the events through a `TurnMessage`; `pause_ms` of (paused) time pass after
    /// each event, 0 sends them all at once.
    async fn run_events<'a>(
        chat: &'a FakeChat,
        config: &StreamConfig,
        events: Vec<TurnEvent>,
        pause_ms: u64,
    ) -> TurnMessage<'a> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut message = TurnMessage::new(chat, "chat", config);
        let feed = async {
            for event in events {
                tx.send(event).unwrap();
                if pause_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(pause_ms)).await;
                }
            }
            tx.send(TurnEvent::Done).unwrap();
        };
        tokio::join!(message.run(rx), feed);
        message
    }

    /// Send the events at once, let `wait_ms` of (paused) time pass, end the turn.
    async fn run_for<'a>(
        chat: &'a FakeChat,
        config: &StreamConfig,
        events: Vec<TurnEvent>,
        wait_ms: u64,
    ) -> TurnMessage<'a> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut message = TurnMessage::new(chat, "chat", config);
        let feed = async {
            for event in events {
                tx.send(event).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            tx.send(TurnEvent::Done).unwrap();
        };
        tokio::join!(message.run(rx), feed);
        message
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_edits_at_most_once_per_interval() {
        let chat = FakeChat::default();
        let events = (0..20).map(|n| TurnEvent::Text(format!("{n} "))).collect();
        let message = run_events(&chat, &interval(800), events, 100).await;
        drop(message);

        let calls = chat.calls.lock().unwrap();
        assert!(
            calls.len() >= 2,
            "the draft is shown while it grows: {calls:?}"
        );
        for pair in calls.windows(2) {
            assert!(
                pair[1].0 - pair[0].0 >= Duration::from_millis(800),
                "two edits closer than the interval: {calls:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_nothing_before_one_interval_after_the_first_event() {
        let chat = FakeChat::default();
        let start = Instant::now();
        let events = vec![TurnEvent::Text("П".into()), TurnEvent::Text("ривет".into())];
        let message = run_for(&chat, &interval(800), events, 3000).await;
        drop(message);

        let calls = chat.calls.lock().unwrap();
        // One send with the words of the interval, not one with the first letter.
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].1, "send+id:Привет");
        assert!(
            calls[0].0 - start >= Duration::from_millis(800),
            "{calls:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_does_not_edit_an_unchanged_text() {
        let chat = FakeChat::default();
        let events = vec![TurnEvent::Text("Привет".into())];
        let mut message = run_events(&chat, &interval(800), events, 2000).await;
        message.deliver("Привет").await.unwrap();
        assert_eq!(chat.log(), vec!["send+id:Привет"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_the_last_state_again_after_a_failed_edit() {
        let chat = FakeChat::default();
        chat.fail_edits(vec![GatewayError::SendFailed("HTTP 500".into())]);
        let events = vec![TurnEvent::Text("a".into()), TurnEvent::Text("b".into())];
        let mut message = run_events(&chat, &interval(800), events, 1500).await;
        // The edit to "ab" failed; the retry carries what the draft is now.
        message.deliver("ab").await.unwrap();
        assert_eq!(chat.log(), vec!["send+id:a", "edit:ab", "edit:ab"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_the_first_message_again_after_a_failed_send() {
        let chat = FakeChat::default();
        chat.fail_sends_with_id(vec![GatewayError::SendFailed("HTTP 500".into())]);
        let events = vec![TurnEvent::Text("a".into())];
        let mut message = run_for(&chat, &interval(800), events, 3000).await;
        message.deliver("ab").await.unwrap();
        // The retry is the first message; the answer then edits it.
        assert_eq!(chat.log(), vec!["send+id:a", "send+id:a", "edit:ab"]);
    }

    /// The platform may have taken a message whose request timed out: a second send
    /// would show it twice.
    #[tokio::test(start_paused = true)]
    async fn a_timeout_after_delivery_sends_no_second_message() {
        for wait_ms in [1000, 3000] {
            let chat = FakeChat {
                loses_replies: true,
                ..FakeChat::default()
            };
            let events = vec![TurnEvent::Text("ab".into())];
            let mut message = run_for(&chat, &interval(800), events, wait_ms).await;
            message.deliver("ab").await.unwrap();
            assert_eq!(
                chat.texts(),
                vec!["ab"],
                "after {wait_ms} ms: {:?}",
                chat.log()
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_delivers_the_answer_when_the_first_send_failed() {
        let chat = FakeChat::default();
        chat.fail_sends_with_id(vec![GatewayError::SendFailed("HTTP 500".into())]);
        let events = vec![TurnEvent::Text("a".into())];
        // The turn ends before the retry is due.
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        message.deliver("ab").await.unwrap();
        assert_eq!(chat.log(), vec!["send+id:a", "send:ab"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_takes_not_modified_as_shown() {
        let chat = FakeChat::default();
        chat.fail_edits(vec![GatewayError::SendFailed(
            "Telegram API returned HTTP 400: Bad Request: message is not modified".into(),
        )]);
        let events = vec![TurnEvent::Text("a".into())];
        let mut message = run_events(&chat, &interval(800), events, 2000).await;
        message.deliver("ab").await.unwrap();
        assert_eq!(
            chat.log(),
            vec!["send+id:a", "edit:ab"],
            "no new message for the same text"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_the_answer_when_the_message_is_gone() {
        let chat = FakeChat::default();
        chat.fail_edits(vec![GatewayError::SendFailed(
            "Telegram API returned HTTP 400: Bad Request: message to edit not found".into(),
        )]);
        let events = vec![TurnEvent::Text("a".into())];
        let mut message = run_events(&chat, &interval(800), events, 2000).await;
        message.deliver("Привет").await.unwrap();
        message.fail("late").await;
        // After the loss nothing edits the dead message again.
        assert_eq!(
            chat.log(),
            vec![
                "send+id:a",
                "edit:Привет",
                "send:Привет",
                "send:⚠️ Error: late"
            ]
        );
    }

    fn rate_limited(secs: u64) -> GatewayError {
        GatewayError::SendFailed(format!(
            "Rate limited, attempt 1 (retry_after={secs}s): Too Many Requests"
        ))
    }

    /// The live edits stop for the time that Telegram names, and go on after it.
    #[tokio::test(start_paused = true)]
    async fn a_rate_limit_pauses_the_live_edits_for_its_time() {
        let chat = FakeChat::default();
        chat.fail_edits(vec![rate_limited(30)]);
        let events = (0..100).map(|n| TurnEvent::Text(format!("{n} "))).collect();
        drop(run_events(&chat, &interval(800), events, 500).await);

        let calls = chat.calls.lock().unwrap();
        let edits: Vec<Instant> = calls
            .iter()
            .filter(|(_, call)| call.starts_with("edit:"))
            .map(|(at, _)| *at)
            .collect();
        assert!(edits.len() >= 2, "the edits go on after the pause");
        assert!(edits[1] - edits[0] >= Duration::from_secs(30), "{edits:?}");
    }

    /// The last edit meets a rate limit: the answer waits and replaces the draft, so the chat
    /// does not show the draft and the answer.
    #[tokio::test(start_paused = true)]
    async fn the_answer_waits_out_a_rate_limit_and_replaces_the_draft() {
        let chat = FakeChat::default();
        chat.fail_edits(vec![rate_limited(30)]);
        let events = vec![TurnEvent::Text("a".into())];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        message.deliver("ab").await.unwrap();
        assert_eq!(chat.texts(), vec!["ab"], "{:?}", chat.log());
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_rows_and_sends_the_answer_as_a_new_message() {
        let chat = FakeChat::default();
        let events = vec![
            tool("c1", "💻 $ ls"),
            tool("c2", "📖 Read a.txt"),
            tool("c2", "✗ Read a.txt  0.1s [not found]"),
            tool("c1", "💻 $ ls  0.4s"),
            TurnEvent::Text("черновик".into()),
        ];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        message.deliver("Готово").await.unwrap();
        // Rows keep the order in which the calls started; the draft is not in them.
        assert_eq!(
            chat.log(),
            vec![
                "send+id:💻 $ ls  0.4s\n✗ Read a.txt  0.1s [not found]\n\nчерновик",
                "edit:💻 $ ls  0.4s\n✗ Read a.txt  0.1s [not found]",
                "send:Готово"
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_a_tool_row_first_and_the_answer_as_a_new_message() {
        let chat = FakeChat::default();
        let start = Instant::now();
        let events = vec![tool("c1", "💻 $ ls")];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        message.deliver("Готово").await.unwrap();
        let calls = chat.calls.lock().unwrap();
        assert_eq!(calls[0].1, "send+id:💻 $ ls");
        assert!(
            calls[0].0 - start >= Duration::from_millis(800),
            "{calls:?}"
        );
        // The row stays; the answer is a message of its own, so that it notifies.
        assert_eq!(calls[1].1, "send:Готово");
        assert_eq!(calls.len(), 2, "{calls:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_shows_the_draft_under_the_rows() {
        let chat = FakeChat::default();
        let events = vec![tool("c1", "💻 $ ls"), TurnEvent::Text("черновик".into())];
        let message = run_events(&chat, &interval(800), events, 1000).await;
        drop(message);
        assert_eq!(chat.log().last().unwrap(), "edit:💻 $ ls\n\nчерновик");
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_names_the_error_under_the_rows() {
        let chat = FakeChat::default();
        let events = vec![tool("c1", "💻 $ ls  0.4s")];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        message.fail("boom").await;
        assert_eq!(
            chat.log(),
            vec![
                "send+id:💻 $ ls  0.4s",
                "edit:💻 $ ls  0.4s\n\n⚠️ Error: boom"
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_the_error_as_a_message_when_nothing_was_shown() {
        let chat = FakeChat::default();
        let mut message = run_events(&chat, &interval(800), vec![], 0).await;
        message.fail("boom").await;
        assert_eq!(chat.log(), vec!["send:⚠️ Error: boom"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_says_so_when_the_answer_is_empty() {
        let chat = FakeChat::default();
        let mut message = run_events(&chat, &interval(800), vec![], 0).await;
        message.deliver("").await.unwrap();
        assert_eq!(chat.log(), vec!["send:(empty)"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_takes_an_answer_of_only_white_space_as_empty() {
        let chat = FakeChat::default();
        let mut message = run_events(&chat, &interval(800), vec![], 0).await;
        message.deliver(" \n").await.unwrap();
        assert_eq!(chat.log(), vec!["send:(empty)"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_no_part_of_only_white_space() {
        let config = StreamConfig {
            max_message_length: 4,
            ..interval(800)
        };
        // The cut at the line break would leave the part "\n"; the rest must still arrive.
        let chat = FakeChat::default();
        let mut message = run_events(&chat, &config, vec![], 0).await;
        message.deliver("aaaa\nbbbbbb").await.unwrap();
        assert_eq!(chat.log(), vec!["send:aaaa", "send:\nbbb", "send:bbb"]);
        // A white space tail is a part of its own: it is dropped.
        let chat = FakeChat::default();
        let mut message = run_events(&chat, &config, vec![], 0).await;
        message.deliver("aaaa\n").await.unwrap();
        assert_eq!(chat.log(), vec!["send:aaaa"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_without_edit_support_sends_only_the_answer_and_the_error() {
        let chat = FakeChat {
            plain: true,
            ..Default::default()
        };
        let events = vec![TurnEvent::Text("черновик".into()), tool("c1", "💻 $ ls")];
        // A long turn on a platform that cannot edit: no draft, no row, no "Working" note.
        let mut message = run_for(&chat, &interval(800), events, 400_000).await;
        assert!(chat.log().is_empty(), "{:?}", chat.log());
        message.deliver("Привет").await.unwrap();
        message.deliver("").await.unwrap();
        // With nothing else in the chat the error is the only sign of the failed turn.
        message.fail("boom").await;
        assert_eq!(chat.log(), vec!["send:Привет", "send:⚠️ Error: boom"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_one_working_note_and_edits_it_every_three_minutes() {
        let chat = FakeChat::default();
        let message = run_for(&chat, &interval(800), vec![], 400_000).await;
        drop(message);
        // 180 s: the note; 360 s: the same note, edited. Not a note per beat.
        assert_eq!(
            chat.log(),
            vec!["send+id:⏳ Working — 3 min", "edit:⏳ Working — 6 min"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_no_working_note_before_three_minutes() {
        let chat = FakeChat::default();
        let message = run_for(&chat, &interval(800), vec![], 170_000).await;
        drop(message);
        assert!(chat.log().is_empty(), "{:?}", chat.log());
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_a_new_working_note_when_its_edit_fails() {
        let chat = FakeChat::default();
        chat.fail_edits(vec![GatewayError::SendFailed("HTTP 500".into())]);
        let message = run_for(&chat, &interval(800), vec![], 400_000).await;
        drop(message);
        assert_eq!(
            chat.log(),
            vec![
                "send+id:⏳ Working — 3 min",
                "edit:⏳ Working — 6 min",
                "send+id:⏳ Working — 6 min"
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_survives_a_failed_working_note() {
        let chat = FakeChat::default();
        chat.fail_sends_with_id(vec![GatewayError::SendFailed("HTTP 500".into())]);
        let events = vec![TurnEvent::Text("a".into())];
        let mut message = run_for(&chat, &interval(800), events, 200_000).await;
        message.deliver("a!").await.unwrap();
        // The draft went out as the first message; the failed note is a debug line.
        assert_eq!(chat.log()[0], "send+id:a");
        assert!(chat
            .log()
            .contains(&"send+id:⏳ Working — 3 min".to_string()));
        assert_eq!(chat.log().last().unwrap(), "edit:a!");
    }

    #[tokio::test(start_paused = true)]
    async fn the_working_note_names_the_last_activity_and_the_activity_edits_nothing() {
        let chat = FakeChat::default();
        let events = vec![
            TurnEvent::Activity("waiting for the model".into()),
            TurnEvent::Activity("starting API call #9".into()),
        ];
        let message = run_for(&chat, &interval(800), events, 400_000).await;
        drop(message);
        // The activity never made a message of the turn, only the note has it.
        assert_eq!(
            chat.log(),
            vec![
                "send+id:⏳ Working — 3 min — starting API call #9",
                "edit:⏳ Working — 6 min — starting API call #9"
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_working_note_has_no_detail_without_an_activity() {
        let chat = FakeChat::default();
        let events = vec![TurnEvent::Activity("  ".into())];
        let message = run_for(&chat, &interval(800), events, 200_000).await;
        drop(message);
        assert_eq!(chat.log(), vec!["send+id:⏳ Working — 3 min"]);
    }

    // -- the course of the turn ---------------------------------------------------

    fn limited(max_message_length: usize) -> StreamConfig {
        StreamConfig {
            max_message_length,
            edit_interval_ms: 800,
            ..Default::default()
        }
    }

    fn thinking(text: &str) -> TurnEvent {
        TurnEvent::Thinking(text.into())
    }

    fn note(text: &str) -> TurnEvent {
        TurnEvent::Note(text.into())
    }

    fn markdown_chat() -> FakeChat {
        FakeChat {
            markdown: true,
            ..Default::default()
        }
    }

    /// `n` rows, `💻 $ command 0` and so on, with the events that start their calls.
    fn command_rows(n: usize) -> (Vec<String>, Vec<TurnEvent>) {
        let rows: Vec<String> = (0..n).map(|i| format!("💻 $ command {i}")).collect();
        let events = rows
            .iter()
            .enumerate()
            .map(|(i, row)| tool(&format!("c{i}"), row))
            .collect();
        (rows, events)
    }

    #[test]
    fn reporter_sends_the_events_in_order_and_cleans_a_note() {
        let (reporter, mut events) = TurnReporter::channel();
        reporter.tool("c1", "💻 $ ls".into());
        reporter.thinking("думаю");
        reporter.note(
            "  Context\ncompacted https://api.telegram.org/bot123456:ABCDEFGHIJKLMNOPQRSTUVWXYZ012345/getMe  ",
        );
        reporter.note("  \n ");
        reporter.activity("starting API call #2");
        reporter.text("ответ".into());
        reporter.done();
        let got: Vec<TurnEvent> = std::iter::from_fn(|| events.try_recv().ok()).collect();
        assert_eq!(
            got,
            vec![
                tool("c1", "💻 $ ls"),
                thinking("думаю"),
                note("Context compacted <url>"),
                TurnEvent::Activity("starting API call #2".into()),
                TurnEvent::Text("ответ".into()),
                TurnEvent::Done,
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_text_before_a_tool_call_in_the_chat() {
        let chat = FakeChat::default();
        let events = vec![
            TurnEvent::Text("Сначала посмотрю.".into()),
            tool("c1", "💻 $ ls"),
            TurnEvent::Text("Теперь прочитаю.".into()),
            tool("c2", "📖 Read a.txt"),
            tool("c1", "💻 $ ls  0.4s"),
            TurnEvent::Text("черновик".into()),
        ];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        message.deliver("Готово").await.unwrap();
        let course = "Сначала посмотрю.\n\n💻 $ ls  0.4s\n\nТеперь прочитаю.\n\n📖 Read a.txt";
        // Text and rows in the order in which they happened; the draft of the answer is
        // only a tail of the message, and the answer comes as a new message.
        assert_eq!(
            chat.log(),
            vec![
                format!("send+id:{course}\n\nчерновик"),
                format!("edit:{course}"),
                "send:Готово".to_string(),
            ]
        );
        assert_eq!(chat.texts(), vec![course, "Готово"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_starts_a_new_message_instead_of_cutting_the_rows() {
        let chat = FakeChat::default();
        let (rows, events) = command_rows(40);
        let mut message = run_for(&chat, &limited(400), events, 20_000).await;
        message.deliver("Готово").await.unwrap();
        let texts = chat.texts();
        assert!(texts.len() >= 3, "{texts:?}");
        assert_eq!(texts.last().unwrap(), "Готово");
        for text in &texts {
            assert!(utf16_len(text) <= 400, "{}: {text}", utf16_len(text));
        }
        // Every row once, in order, none replaced by a count.
        let shown: Vec<&str> = texts[..texts.len() - 1]
            .iter()
            .flat_map(|text| text.lines())
            .collect();
        assert_eq!(shown, rows);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_edits_a_row_in_the_message_that_holds_it() {
        let chat = FakeChat::default();
        let (rows, mut events) = command_rows(40);
        // The first call ends long after the message of its row was closed.
        events.push(tool("c0", "✗ $ command 0  0.4s [exit 2]"));
        let mut message = run_events(&chat, &limited(400), events, 1000).await;
        message.deliver("Готово").await.unwrap();
        let texts = chat.texts();
        assert_eq!(
            texts[0].lines().next().unwrap(),
            "✗ $ command 0  0.4s [exit 2]"
        );
        let shown: Vec<&str> = texts[..texts.len() - 1]
            .iter()
            .flat_map(|text| text.lines())
            .collect();
        assert_eq!(shown.len(), rows.len(), "each row once: {shown:?}");
        assert_eq!(&shown[1..], &rows[1..]);
        for text in &texts {
            assert!(utf16_len(text) <= 400, "{}: {text}", utf16_len(text));
        }
        assert_eq!(texts.last().unwrap(), "Готово");
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_splits_a_long_text_before_a_tool_call_and_loses_nothing() {
        let chat = FakeChat::default();
        let long = (0..60)
            .map(|n| format!("строка номер {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let events = vec![TurnEvent::Text(long.clone()), tool("c1", "💻 $ ls")];
        let mut message = run_for(&chat, &limited(400), events, 20_000).await;
        message.deliver("Готово").await.unwrap();
        let texts = chat.texts();
        assert!(texts.len() >= 3, "{texts:?}");
        for text in &texts {
            assert!(utf16_len(text) <= 400, "{}: {text}", utf16_len(text));
        }
        let squash = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let shown = texts[..texts.len() - 1].join("\n");
        assert_eq!(squash(&shown), squash(&format!("{long}\n💻 $ ls")));
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_shows_only_the_end_of_a_long_draft() {
        let chat = FakeChat::default();
        let draft = format!("{}{}", "Привет 🙂 ".repeat(100), "КОНЕЦ");
        let events = vec![tool("c1", "💻 $ ls  0.4s"), TurnEvent::Text(draft.clone())];
        let message = run_for(&chat, &limited(200), events, 1000).await;
        drop(message);
        let text = &chat.texts()[0];
        assert!(utf16_len(text) <= 200, "{}", utf16_len(text));
        assert!(text.starts_with("💻 $ ls  0.4s\n\n…"), "{text}");
        assert!(text.ends_with("КОНЕЦ"), "{text}");

        // Without rows the draft gets the whole room.
        let chat = FakeChat::default();
        let message = run_for(&chat, &limited(200), vec![TurnEvent::Text(draft)], 1000).await;
        drop(message);
        let text = &chat.texts()[0];
        assert!(text.starts_with('…') && text.ends_with("КОНЕЦ"), "{text}");
        assert!(utf16_len(text) <= 200);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_shows_the_whole_reasoning_while_the_model_thinks() {
        let chat = FakeChat::default();
        let reasoning: String = (1..=20).map(|n| format!("мысль {n}\n")).collect();
        let message = run_for(&chat, &interval(800), vec![thinking(&reasoning)], 1000).await;
        drop(message);
        let all: Vec<String> = (1..=20).map(|n| format!("мысль {n}")).collect();
        // No line is left out and no `…` stands for the lines that were.
        assert_eq!(
            chat.texts(),
            vec![format!("💭 Reasoning:\n{}", all.join("\n"))]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_puts_the_whole_reasoning_above_the_answer() {
        let chat = FakeChat::default();
        let reasoning: String = (1..=20).map(|n| format!("мысль {n}\n")).collect();
        let mut message = run_for(&chat, &interval(800), vec![thinking(&reasoning)], 1000).await;
        message.deliver("Готово").await.unwrap();
        let all: Vec<String> = (1..=20).map(|n| format!("мысль {n}")).collect();
        // The message of the reasoning became the answer: one message, two requests.
        assert_eq!(
            chat.texts(),
            vec![format!("💭 Reasoning:\n{}\n\nГотово", all.join("\n"))]
        );
        assert!(
            !chat.texts()[0].contains("more lines"),
            "{:?}",
            chat.texts()
        );
        assert_eq!(chat.log().len(), 2, "{:?}", chat.log());
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_reasoning_of_a_call_above_its_tool_row() {
        let chat = FakeChat::default();
        let events = vec![thinking("думаю"), tool("c1", "💻 $ ls")];
        let mut message = run_events(&chat, &interval(800), events, 1000).await;
        message.deliver("Готово").await.unwrap();
        assert_eq!(
            chat.log(),
            vec![
                "send+id:💭 Reasoning:\nдумаю",
                "edit:💭 Reasoning:\nдумаю\n\n💻 $ ls",
                "send:Готово"
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_reasoning_after_the_last_tool_where_it_was() {
        let chat = FakeChat::default();
        let events = vec![
            thinking("до вызова"),
            tool("c1", "💻 $ ls"),
            thinking("после вызова"),
        ];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        let course = "💭 Reasoning:\nдо вызова\n\n💻 $ ls\n\n💭 Reasoning:\nпосле вызова";
        assert_eq!(chat.texts(), vec![course]);
        message.deliver("Готово").await.unwrap();
        // The reasoning stays in the message where it was seen: the answer does not take it.
        assert_eq!(chat.texts(), vec![course, "Готово"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_reasoning_above_the_streamed_answer() {
        let chat = FakeChat::default();
        let events = vec![thinking("думаю"), TurnEvent::Text("Отв".into())];
        let message = run_for(&chat, &interval(800), events, 1000).await;
        drop(message);
        // The first token of the answer does not hide the reasoning.
        assert_eq!(chat.texts(), vec!["💭 Reasoning:\nдумаю\n\nОтв"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_puts_each_reasoning_above_its_own_tool_row() {
        let chat = FakeChat::default();
        let events = vec![
            thinking("первая мысль"),
            tool("c1", "💻 $ ls"),
            thinking("вторая мысль"),
            tool("c2", "📖 Read a.txt"),
        ];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        message.deliver("Готово").await.unwrap();
        assert_eq!(
            chat.texts(),
            vec![
                "💭 Reasoning:\nпервая мысль\n\n💻 $ ls\n\n💭 Reasoning:\nвторая мысль\n\n📖 Read a.txt",
                "Готово"
            ]
        );
    }

    /// `n` lines of reasoning, `мысль 1` and so on.
    fn reasoning_lines(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("мысль {i}")).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_continues_a_long_reasoning_in_the_next_message() {
        let chat = FakeChat::default();
        let lines = reasoning_lines(60);
        let mut message = run_for(
            &chat,
            &limited(200),
            vec![thinking(&lines.join("\n"))],
            20_000,
        )
        .await;
        message.deliver("Готово").await.unwrap();
        let texts = chat.texts();
        assert!(texts.len() >= 4, "{texts:?}");
        assert_eq!(texts.last().unwrap(), "Готово");
        let parts = &texts[..texts.len() - 1];
        for part in parts {
            assert!(utf16_len(part) <= 200, "{}: {part}", utf16_len(part));
            assert!(!part.contains('…'), "{part}");
        }
        // The title is in the first part only.
        assert!(parts[0].starts_with("💭 Reasoning:\n"), "{}", parts[0]);
        for part in &parts[1..] {
            assert!(!part.contains("Reasoning"), "{part}");
        }
        // Every line, once, in order.
        let shown: Vec<&str> = parts
            .iter()
            .flat_map(|part| part.lines())
            .filter(|line| *line != "💭 Reasoning:")
            .collect();
        assert_eq!(shown, lines);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_continues_markdown_reasoning_in_its_own_code_block() {
        let chat = markdown_chat();
        let lines = reasoning_lines(60);
        let mut message = run_for(
            &chat,
            &limited(200),
            vec![thinking(&lines.join("\n"))],
            20_000,
        )
        .await;
        message.deliver("Готово").await.unwrap();
        let texts = chat.texts();
        assert!(texts.len() >= 4, "{texts:?}");
        let parts = &texts[..texts.len() - 1];
        for part in parts {
            assert!(utf16_len(part) <= 200, "{}: {part}", utf16_len(part));
            // Closed: the part opens with a fence (after the title) and ends with it.
            assert!(part.trim_end().ends_with("```"), "{part:?}");
            assert_eq!(part.matches("```").count(), 2, "{part:?}");
        }
        assert!(
            parts[0].starts_with("💭 **Reasoning:**\n```\n"),
            "{}",
            parts[0]
        );
        for part in &parts[1..] {
            assert!(part.starts_with("```\n"), "{part:?}");
        }
        let shown: Vec<&str> = parts
            .iter()
            .flat_map(|part| part.lines())
            .filter(|line| *line != "💭 **Reasoning:**" && *line != "```")
            .collect();
        assert_eq!(shown, lines);
    }

    /// The lines of the reasoning that a turn shows above its answer, when the model
    /// streams the reasoning as `chunks`, one event each, into messages of 200 units.
    /// The title and the fences are left out, and so are the empty lines.
    async fn streamed_reasoning_lines(chat: &FakeChat, chunks: &[String]) -> Vec<String> {
        let events = chunks.iter().map(|chunk| thinking(chunk)).collect();
        let mut message = run_for(chat, &limited(200), events, 20_000).await;
        message.deliver("Готово").await.unwrap();
        let texts = chat.texts();
        assert!(texts.len() >= 4, "{texts:?}");
        assert_eq!(texts.last().unwrap(), "Готово");
        for part in &texts[..texts.len() - 1] {
            assert!(utf16_len(part) <= 200, "{}: {part}", utf16_len(part));
        }
        texts[..texts.len() - 1]
            .iter()
            .flat_map(|part| part.lines())
            .filter(|line| !matches!(*line, "💭 Reasoning:" | "💭 **Reasoning:**" | "```" | ""))
            .map(str::to_string)
            .collect()
    }

    /// The lines of a reasoning that was streamed as `chunks`: what the model wrote.
    fn written_reasoning_lines(chunks: &[String]) -> Vec<String> {
        chunks
            .concat()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Chunks of a reasoning: one line each, with its line break.
    fn line_chunks() -> Vec<String> {
        (1..=60).map(|i| format!("мысль {i}\n")).collect()
    }

    /// Chunks of a reasoning that end in a space: the next chunk goes on after it.
    fn spaced_chunks() -> Vec<String> {
        (1..=60).map(|i| format!("мысль {i}\nещё {i} ")).collect()
    }

    /// Chunks of a reasoning that end in a blank line between two paragraphs.
    fn paragraph_chunks() -> Vec<String> {
        (1..=60).map(|i| format!("абзац {i}\n\n")).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_each_line_of_a_reasoning_that_streams_in_chunks() {
        let chunks = line_chunks();
        let shown = streamed_reasoning_lines(&FakeChat::default(), &chunks).await;
        assert_eq!(shown, written_reasoning_lines(&chunks));
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_space_that_ends_a_reasoning_chunk() {
        let chunks = spaced_chunks();
        let shown = streamed_reasoning_lines(&FakeChat::default(), &chunks).await;
        assert_eq!(shown, written_reasoning_lines(&chunks));
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_paragraphs_of_a_reasoning_that_streams_in_chunks() {
        let chunks = paragraph_chunks();
        let shown = streamed_reasoning_lines(&FakeChat::default(), &chunks).await;
        assert_eq!(shown, written_reasoning_lines(&chunks));
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_streamed_reasoning_chunks_apart_in_a_markdown_chat() {
        for chunks in [line_chunks(), spaced_chunks(), paragraph_chunks()] {
            let shown = streamed_reasoning_lines(&markdown_chat(), &chunks).await;
            assert_eq!(shown, written_reasoning_lines(&chunks));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_puts_markdown_reasoning_into_a_code_block_longer_than_its_backquotes() {
        let chat = markdown_chat();
        let events = vec![thinking("run ```ls``` now")];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        let block = "💭 **Reasoning:**\n````\nrun ```ls``` now\n````";
        assert_eq!(chat.texts(), vec![block]);
        // The answer is not escaped: it is Markdown of the model.
        message.deliver("Готово **жирный**").await.unwrap();
        assert_eq!(chat.texts(), vec![format!("{block}\n\nГотово **жирный**")]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_escapes_rows_and_notes_but_not_the_text_on_a_markdown_platform() {
        let chat = markdown_chat();
        let events = vec![
            TurnEvent::Text("Смотрю *файл*_".into()),
            tool("c1", "💻 $ rg 'a_*b*' [x](y)"),
            note("Context compacted: 80 → 20 messages"),
        ];
        let message = run_for(&chat, &interval(800), events, 1000).await;
        drop(message);
        assert_eq!(
            chat.texts(),
            vec![
                "Смотрю *файл*_\n\n💻 \\$ rg \\'a\\_\\*b\\*\\' \\[x\\]\\(y\\)\nℹ️ Context compacted\\: 80 → 20 messages"
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_escapes_the_working_note_on_a_markdown_platform() {
        let chat = markdown_chat();
        let events = vec![TurnEvent::Activity("starting API call #2".into())];
        let message = run_for(&chat, &interval(800), events, 181_000).await;
        drop(message);
        assert_eq!(
            chat.log(),
            vec!["send+id:⏳ Working — 3 min — starting API call \\#2"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_shows_a_note_as_a_row_once_and_keeps_the_draft() {
        let chat = FakeChat::default();
        let events = vec![
            TurnEvent::Text("Пишу".into()),
            note("Context compacted: 80 → 20 messages"),
            note("Context compacted: 80 → 20 messages"),
            TurnEvent::Text(" дальше".into()),
        ];
        let message = run_events(&chat, &interval(800), events, 1000).await;
        drop(message);
        let compacted = "ℹ️ Context compacted: 80 → 20 messages";
        assert_eq!(
            chat.log(),
            vec![
                "send+id:Пишу".to_string(),
                format!("edit:{compacted}\n\nПишу"),
                format!("edit:{compacted}\n\nПишу дальше"),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_the_rows_of_a_fast_turn_before_the_answer() {
        let chat = FakeChat::default();
        let events = vec![tool("c1", "💻 $ ls"), note("Context compacted")];
        // The turn ends before the first interval is over.
        let mut message = run_for(&chat, &interval(800), events, 100).await;
        message.deliver("Готово").await.unwrap();
        assert_eq!(
            chat.log(),
            vec!["send:💻 $ ls\nℹ️ Context compacted", "send:Готово"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_text_and_the_rows_when_the_turn_fails() {
        let chat = FakeChat::default();
        let events = vec![
            TurnEvent::Text("Сначала посмотрю.".into()),
            tool("c1", "💻 $ ls  0.4s"),
            TurnEvent::Text("пишу ответ".into()),
        ];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        message.fail("boom").await;
        let course = "Сначала посмотрю.\n\n💻 $ ls  0.4s\n\nпишу ответ";
        assert_eq!(
            chat.log(),
            vec![
                format!("send+id:{course}"),
                format!("edit:{course}\n\n⚠️ Error: boom"),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_course_and_ends_with_the_notice_when_interrupted() {
        let chat = FakeChat::default();
        let events = vec![
            TurnEvent::Text("Сначала посмотрю.".into()),
            tool("c1", "💻 $ ls  0.4s"),
            TurnEvent::Text("пишу ответ".into()),
        ];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        let history = message.interrupt("⚡ Interrupted").await;
        let course = "Сначала посмотрю.\n\n💻 $ ls  0.4s\n\nпишу ответ";
        // No error line: the course and the started text stay, the notice follows them.
        assert_eq!(
            chat.log(),
            vec![
                format!("send+id:{course}"),
                format!("edit:{course}\n\n⚡ Interrupted"),
            ]
        );
        assert_eq!(
            history,
            format!("{course}\n\n[This response was interrupted by the user.]")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_no_message_when_an_interrupted_turn_showed_nothing() {
        let chat = FakeChat::default();
        let mut message = run_for(&chat, &interval(800), vec![], 1000).await;
        let history = message.interrupt("⚡ Interrupted").await;
        assert!(chat.log().is_empty(), "{:?}", chat.log());
        assert_eq!(history, "[This response was interrupted by the user.]");
    }

    /// A long code block cut for a chat that renders Markdown stays a code block in every
    /// part; a chat that does not render Markdown gets the plain cut.
    #[tokio::test(start_paused = true)]
    async fn turn_message_delivers_a_long_code_block_as_code_blocks_in_a_markdown_chat() {
        let code: Vec<String> = (0..30).map(|i| format!("let value_{i} = {i};")).collect();
        let answer = format!("```rust\n{}\n```", code.join("\n"));
        let config = limited(200);

        let chat = markdown_chat();
        let mut message = TurnMessage::new(&chat, "chat", &config);
        message.deliver(&answer).await.unwrap();
        let texts = chat.texts();
        assert!(texts.len() >= 2, "{texts:?}");
        for part in &texts {
            assert!(part.starts_with("```"), "{part:?}");
            assert!(part.trim_end().ends_with("```"), "{part:?}");
            assert!(utf16_len(part) <= 200, "{part:?}");
        }

        let plain_text = FakeChat::default();
        let mut message = TurnMessage::new(&plain_text, "chat", &config);
        message.deliver(&answer).await.unwrap();
        assert_eq!(plain_text.texts(), split_message(&answer, 200));
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_a_continued_reasoning_above_the_tool_row() {
        let chat = FakeChat::default();
        let lines = reasoning_lines(60);
        let events = vec![thinking(&lines.join("\n")), tool("c1", "💻 $ ls")];
        let mut message = run_for(&chat, &limited(200), events, 20_000).await;
        message.deliver("Готово").await.unwrap();
        let texts = chat.texts();
        assert_eq!(texts.last().unwrap(), "Готово");
        // The row follows the last line of the reasoning, and no line is lost.
        let shown: Vec<&str> = texts[..texts.len() - 1]
            .iter()
            .flat_map(|text| text.lines())
            .filter(|line| !line.is_empty() && *line != "💭 Reasoning:")
            .collect();
        let mut expected: Vec<&str> = lines.iter().map(String::as_str).collect();
        expected.push("💻 $ ls");
        assert_eq!(shown, expected);
        for text in &texts {
            assert!(utf16_len(text) <= 200, "{}: {text}", utf16_len(text));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_starts_a_new_message_for_a_reasoning_that_does_not_fit_after_the_rows() {
        let chat = FakeChat::default();
        let (rows, mut events) = command_rows(5);
        let lines = reasoning_lines(12);
        events.push(thinking(&lines.join("\n")));
        let mut message = run_for(&chat, &limited(200), events, 20_000).await;
        message.deliver("Готово").await.unwrap();
        let texts = chat.texts();
        assert_eq!(texts.last().unwrap(), "Готово");
        let shown: Vec<&str> = texts[..texts.len() - 1]
            .iter()
            .flat_map(|text| text.lines())
            .filter(|line| !line.is_empty() && *line != "💭 Reasoning:")
            .collect();
        let mut expected: Vec<&str> = rows.iter().map(String::as_str).collect();
        expected.extend(lines.iter().map(String::as_str));
        assert_eq!(shown, expected);
        for text in &texts {
            assert!(utf16_len(text) <= 200, "{}: {text}", utf16_len(text));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_a_reasoning_that_comes_after_the_draft_began() {
        let chat = FakeChat::default();
        let events = vec![
            TurnEvent::Text("Пишу".into()),
            thinking("думаю"),
            tool("c1", "💻 $ ls"),
        ];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        message.deliver("Готово").await.unwrap();
        assert_eq!(
            chat.texts(),
            vec!["Пишу\n\n💭 Reasoning:\nдумаю\n\n💻 $ ls", "Готово"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_reasoning_when_a_streamed_answer_is_delivered() {
        let chat = FakeChat::default();
        let events = vec![thinking("думаю"), TurnEvent::Text("Отв".into())];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        message.deliver("Ответ").await.unwrap();
        // The reasoning keeps its message, the answer is a new one: it gives a notification.
        assert_eq!(chat.texts(), vec!["💭 Reasoning:\nдумаю", "Ответ"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_sends_nothing_for_an_interrupt_before_its_reasoning_was_shown() {
        let chat = FakeChat::default();
        // The turn ends before the first interval is over: the chat saw nothing.
        let mut message = run_for(&chat, &interval(800), vec![thinking("думаю")], 100).await;
        let history = message.interrupt("⚡ Interrupted").await;
        assert!(chat.log().is_empty(), "{:?}", chat.log());
        assert_eq!(history, "[This response was interrupted by the user.]");
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_without_edit_support_shows_no_part_of_a_long_reasoning() {
        let chat = FakeChat {
            plain: true,
            ..Default::default()
        };
        let lines = reasoning_lines(60);
        let events = vec![thinking(&lines.join("\n"))];
        let mut message = run_for(&chat, &limited(200), events, 400_000).await;
        assert!(chat.log().is_empty(), "nothing shows on the way");
        message.deliver("Готово").await.unwrap();
        assert_eq!(chat.log(), vec!["send:Готово"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_reasoning_when_interrupted() {
        let chat = FakeChat::default();
        let mut message = run_for(&chat, &interval(800), vec![thinking("думаю")], 1000).await;
        assert_eq!(chat.texts(), vec!["💭 Reasoning:\nдумаю"]);
        let history = message.interrupt("⚡ Interrupted").await;
        // The reasoning stays in the chat, the notice follows it.
        assert_eq!(chat.texts(), vec!["💭 Reasoning:\nдумаю\n\n⚡ Interrupted"]);
        // The history of the session never holds the reasoning.
        assert_eq!(history, "[This response was interrupted by the user.]");
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_keeps_the_reasoning_when_the_turn_fails() {
        let chat = FakeChat::default();
        let mut message = run_for(&chat, &interval(800), vec![thinking("думаю")], 1000).await;
        message.fail("boom").await;
        assert_eq!(chat.texts(), vec!["💭 Reasoning:\nдумаю\n\n⚠️ Error: boom"]);
    }

    #[tokio::test(start_paused = true)]
    async fn history_of_an_interrupted_turn_has_raw_rows_and_no_reasoning_or_notes() {
        let chat = markdown_chat();
        let events = vec![
            thinking("мысли"),
            note("Context compacted: 80 → 20 messages"),
            tool("c1", "💻 $ rg 'a_*b*'"),
            TurnEvent::Text("начато *так*".into()),
        ];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        let history = message.interrupt("⚡ Interrupted").await;
        // The chat shows the row escaped, the history keeps it as the tool printed it.
        assert!(
            chat.texts()[0].contains("💻 \\$ rg \\'a\\_\\*b\\*\\'"),
            "{:?}",
            chat.texts()
        );
        assert_eq!(
            history,
            "💻 $ rg 'a_*b*'\n\nначато *так*\n\n[This response was interrupted by the user.]"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn history_of_an_interrupted_turn_is_kept_on_a_platform_without_edits() {
        let chat = FakeChat {
            plain: true,
            ..Default::default()
        };
        let events = vec![
            thinking("думаю"),
            tool("c1", "💻 $ ls"),
            TurnEvent::Text("черновик".into()),
        ];
        let mut message = run_for(&chat, &interval(800), events, 400_000).await;
        assert!(chat.log().is_empty(), "nothing shows on the way");
        let history = message.interrupt("⚡ Interrupted").await;
        assert_eq!(chat.log(), vec!["send:черновик\n\n⚡ Interrupted"]);
        assert_eq!(
            history,
            "💻 $ ls\n\nчерновик\n\n[This response was interrupted by the user.]"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_interrupted_turn_without_text_says_nothing_on_a_platform_without_edits() {
        let chat = FakeChat {
            plain: true,
            ..Default::default()
        };
        let mut message = run_for(&chat, &interval(800), vec![tool("c1", "💻 $ ls")], 1000).await;
        let history = message.interrupt("⚡ Interrupted").await;
        assert!(chat.log().is_empty(), "{:?}", chat.log());
        assert_eq!(
            history,
            "💻 $ ls\n\n[This response was interrupted by the user.]"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_goes_on_in_a_new_message_when_its_message_is_gone() {
        let chat = FakeChat::default();
        chat.fail_edits(vec![GatewayError::SendFailed(
            "Telegram API returned HTTP 400: Bad Request: message to edit not found".into(),
        )]);
        let events = vec![TurnEvent::Text("a".into()), TurnEvent::Text("b".into())];
        let mut message = run_events(&chat, &interval(800), events, 1500).await;
        message.deliver("ab").await.unwrap();
        // The loss is not the end of the turn: the next flush sends what is written now.
        assert_eq!(chat.log(), vec!["send+id:a", "edit:ab", "send+id:ab"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_does_not_overwrite_the_answer_with_a_late_error() {
        let chat = FakeChat::default();
        let events = vec![TurnEvent::Text("Привет".into())];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        message.deliver("Привет!").await.unwrap();
        message.fail("late").await;
        assert_eq!(chat.texts(), vec!["Привет!", "⚠️ Error: late"]);
    }

    #[tokio::test(start_paused = true)]
    async fn turn_message_without_edit_support_ignores_the_course_of_the_turn() {
        let chat = FakeChat {
            plain: true,
            ..Default::default()
        };
        let events = vec![
            thinking("думаю"),
            note("Context compacted"),
            tool("c1", "💻 $ ls"),
            TurnEvent::Text("черновик".into()),
        ];
        let mut message = run_for(&chat, &interval(800), events, 400_000).await;
        message.deliver("Готово").await.unwrap();
        assert_eq!(chat.log(), vec!["send:Готово"]);
    }

    // -- with_typing ---------------------------------------------------------------

    #[tokio::test(start_paused = true)]
    async fn typing_starts_at_once_repeats_every_two_seconds_and_ends_with_the_work() {
        let chat = FakeChat::default();
        let out = with_typing(&chat, "chat", async {
            tokio::time::sleep(Duration::from_millis(6500)).await;
            chat.record("work done".into());
            42
        })
        .await;
        assert_eq!(out, 42);
        // At 0, 2, 4 and 6 s; the turn ended at 6.5 s.
        assert_eq!(chat.typing_count(), 4);
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(chat.typing_count(), 4, "typing went on after the turn");
        assert_eq!(chat.log()[0], "typing");
    }

    #[tokio::test(start_paused = true)]
    async fn typing_that_fails_neither_stops_nor_delays_the_work() {
        let chat = FakeChat {
            typing_fails: true,
            ..Default::default()
        };
        let out = with_typing(&chat, "chat", async {
            tokio::time::sleep(Duration::from_millis(6500)).await;
            "answer"
        })
        .await;
        assert_eq!(out, "answer");
        assert_eq!(
            chat.typing_count(),
            4,
            "a failure is tried again on schedule"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn typing_that_hangs_is_dropped_after_one_and_a_half_seconds() {
        let chat = FakeChat {
            typing_hangs: true,
            ..Default::default()
        };
        let out = with_typing(&chat, "chat", async {
            tokio::time::sleep(Duration::from_millis(6500)).await;
            "answer"
        })
        .await;
        assert_eq!(out, "answer");
        // A request lasts 1.5 s, then 2 s of rest: requests at 0, 3.5 and 7 s... of which
        // two came before the end of the turn.
        assert_eq!(chat.typing_count(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn typing_ends_when_the_turn_is_dropped() {
        let chat = FakeChat::default();
        let dropped = tokio::time::timeout(
            Duration::from_millis(3000),
            with_typing(&chat, "chat", std::future::pending::<()>()),
        )
        .await;
        assert!(dropped.is_err());
        assert_eq!(chat.typing_count(), 2);
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(chat.typing_count(), 2, "typing went on after the drop");
    }

    #[tokio::test(start_paused = true)]
    async fn typing_does_not_block_the_edits_of_the_turn() {
        let chat = FakeChat {
            typing_hangs: true,
            ..Default::default()
        };
        let start = Instant::now();
        let events = vec![TurnEvent::Text("Привет".into())];
        let mut message = TurnMessage::new(&chat, "chat", &interval(800));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let work = async {
            tx.send(events.into_iter().next().unwrap()).unwrap();
            let feed = async {
                tokio::time::sleep(Duration::from_millis(1000)).await;
                tx.send(TurnEvent::Done).unwrap();
            };
            tokio::join!(message.run(rx), feed);
        };
        with_typing(&chat, "chat", work).await;
        let calls = chat.calls.lock().unwrap();
        let sent = calls.iter().find(|(_, call)| call == "send+id:Привет");
        // The send went out at its time while the typing request hung.
        assert_eq!(sent.unwrap().0 - start, Duration::from_millis(800));
    }

    // -- an answer reaches the chat whole --------------------------------------

    /// `text` without white space: the parts of a cut text are compared by what they show.
    fn squeezed(text: &str) -> String {
        text.chars().filter(|c| !c.is_whitespace()).collect()
    }

    fn ends_with_ellipsis(text: &str) -> bool {
        let text = text.trim_end();
        text.ends_with('…') || text.ends_with("...")
    }

    /// 12 000 characters of numbered words, a break between words.
    fn long_answer() -> String {
        let answer: String = (0..1200).map(|i| format!("{i:04}:слово ")).collect();
        assert!(utf16_len(&answer) > 10_000);
        answer.trim_end().to_string()
    }

    /// No part of an answer is lost or cut: the parts joined are the answer, each fits the
    /// limit of a message, and none ends with an ellipsis the model did not write.
    #[tokio::test(start_paused = true)]
    async fn long_answer_is_split_without_loss() {
        let answer = long_answer();
        for chat in [FakeChat::default(), markdown_chat()] {
            let config = interval(800);
            let mut message = TurnMessage::new(&chat, "chat", &config);
            message.deliver(&answer).await.unwrap();
            let texts = chat.texts();
            assert!(texts.len() >= 3, "{} messages", texts.len());
            if chat.markdown {
                assert_eq!(squeezed(&texts.concat()), squeezed(&answer));
            } else {
                assert_eq!(texts.concat(), answer);
            }
            for text in &texts {
                assert!(utf16_len(text) <= 4096, "{} units", utf16_len(text));
                assert!(!ends_with_ellipsis(text), "{text:?}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn long_markdown_answer_is_split_without_loss() {
        let code: Vec<String> = (0..80).map(|i| format!("let value_{i} = {i};")).collect();
        let answer = format!(
            "Вот код:\n\n```rust\n{}\n```\n\nИ вторая часть ответа.",
            code.join("\n")
        );
        assert!(utf16_len(&answer) > 600);
        let chat = markdown_chat();
        let config = limited(600);
        let mut message = TurnMessage::new(&chat, "chat", &config);
        message.deliver(&answer).await.unwrap();

        let texts = chat.texts();
        assert!(texts.len() >= 3, "{texts:?}");
        let words = |text: &str| -> Vec<String> {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with("```"))
                .map(str::to_string)
                .collect()
        };
        assert_eq!(words(&texts.join("\n")), words(&answer), "{texts:?}");
        for text in &texts {
            assert!(utf16_len(text) <= 600, "{} units", utf16_len(text));
            assert!(!ends_with_ellipsis(text), "{text:?}");
            // A code block of the answer is a closed code block in every part.
            assert_eq!(text.matches("```").count() % 2, 0, "{text:?}");
        }
    }

    /// The rows fill the message almost to its reserve: the answer is longer than the room
    /// that is left, and it comes whole as new messages.
    #[tokio::test(start_paused = true)]
    async fn answer_after_tool_rows_is_not_cut() {
        let answer: String = long_answer().chars().take(1500).collect();
        for chat in [FakeChat::default(), markdown_chat()] {
            let (_, events) = command_rows(15);
            let mut message = run_for(&chat, &limited(400), events, 1000).await;
            message.deliver(&answer).await.unwrap();

            let texts = chat.texts();
            assert!(texts[0].contains("command 14"), "{texts:?}");
            let shown = texts[1..].concat();
            assert_eq!(squeezed(&shown), squeezed(&answer), "{texts:?}");
            for text in &texts {
                assert!(utf16_len(text) <= 400, "{} units", utf16_len(text));
            }
            assert!(!ends_with_ellipsis(texts.last().unwrap()));
        }
    }

    /// The draft of a long answer is on the chat as its end after an ellipsis. The edit that
    /// puts the answer in its place fails: the answer then comes as new messages, whole, and
    /// the old tail is not the last text of the turn.
    #[tokio::test(start_paused = true)]
    async fn answer_replaces_the_live_tail_when_the_last_edit_fails() {
        let answer = long_answer();
        let chat = FakeChat::default();
        let events = vec![TurnEvent::Text(answer.clone())];
        let mut message = run_for(&chat, &interval(800), events, 1000).await;
        let tail = chat.texts()[0].clone();
        assert!(tail.starts_with('…'), "the live tail: {tail:.40}");

        chat.fail_edits(vec![GatewayError::SendFailed("HTTP 500".into())]);
        message.deliver(&answer).await.unwrap();

        let texts = chat.texts();
        assert_eq!(texts[0], tail, "the failed edit left the tail as it was");
        assert_eq!(texts[1..].concat(), answer);
        assert!(!texts.last().unwrap().starts_with('…'));
        assert!(!ends_with_ellipsis(texts.last().unwrap()));
    }

    /// The course of the turn has rows and a draft, the edit that would take the draft away
    /// fails: the answer comes whole all the same.
    #[tokio::test(start_paused = true)]
    async fn answer_after_tool_rows_survives_a_failed_settle() {
        let answer: String = long_answer().chars().take(1500).collect();
        let chat = FakeChat::default();
        let mut events = vec![tool("c1", "💻 $ ls")];
        events.push(TurnEvent::Text("черновик ответа".into()));
        let mut message = run_for(&chat, &limited(400), events, 1000).await;
        assert_eq!(chat.texts(), vec!["💻 $ ls\n\nчерновик ответа"]);

        chat.fail_edits(vec![GatewayError::SendFailed("HTTP 500".into())]);
        message.deliver(&answer).await.unwrap();

        let texts = chat.texts();
        assert_eq!(
            squeezed(&texts[1..].concat()),
            squeezed(&answer),
            "{texts:?}"
        );
        assert!(!texts.last().unwrap().contains("черновик"));
    }
}
