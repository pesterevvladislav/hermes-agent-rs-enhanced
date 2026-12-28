//! Telegram Bot API adapter.
//!
//! Implements the `PlatformAdapter` trait for Telegram using the Bot API.
//! Supports sending/editing messages, file operations, long polling for
//! receiving updates, voice/photo/video/sticker message handling with media
//! caching, inline keyboards, callback queries, rate limiting, exponential
//! backoff reconnection, and group chat support.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tracing::{debug, error, info, warn};

use hermes_core::errors::GatewayError;
use hermes_core::tool_cancel::CancellationToken;
use hermes_core::traits::{
    ChoiceAnswer, ChoiceQuestion, ParseMode, PlatformAdapter, SendOptions, ToolHandler,
};

use super::telegram_format::{markdown_to_html, visible_len};
use crate::adapter::{AdapterProxyConfig, BasePlatformAdapter};
use crate::commands::{
    all_commands, extension_commands, split_command, CommandInfo, ExtensionCommandInfo,
};
use crate::markdown_split::split_markdown;
use crate::stream::{split_message, truncate_utf16, utf16_len};

/// Maximum message length for Telegram (4096 UTF-16 units).
const MAX_MESSAGE_LENGTH: usize = 4096;

/// Default long-polling timeout in seconds.
const DEFAULT_POLL_TIMEOUT: u64 = 30;

/// Initial backoff delay for reconnection (in milliseconds).
const INITIAL_BACKOFF_MS: u64 = 1000;

/// Maximum backoff delay for reconnection (in milliseconds).
const MAX_BACKOFF_MS: u64 = 60_000;

/// Whether `getUpdates` was refused because someone else gets the updates of this bot: another
/// process that polls, or a webhook (HTTP 409).
fn is_poll_conflict(error: &GatewayError) -> bool {
    matches!(error, GatewayError::SendFailed(text) if text.contains("HTTP 409"))
}

/// The wait after the `count`-th conflict in a row, as in the Python gateway. Telegram holds the
/// long poll of a killed process for about 30 s, so 15, 25 ... 55 s are enough for that case. A
/// rival that is still there is another live process: then 2, 5 and 10 minutes.
fn conflict_delay_ms(count: u64) -> u64 {
    let seconds = match count {
        0..=5 => 5 + count * 10,
        6 => 120,
        7 => 300,
        _ => 600,
    };
    seconds * 1000
}

/// Maximum number of retries for rate-limited requests.
const RATE_LIMIT_MAX_RETRIES: u32 = 3;

/// The longest `retry_after` that is waited out: `_MAX_WINDOW_SECONDS` of the reference
/// (`telegram_flood_cooldown.py`). A longer penalty would hold the turn for too long.
const MAX_FLOOD_WAIT_SECS: u64 = 300;

/// The longest `retry_after` that a send or an edit of a running turn waits out, as in the Python
/// adapter. A longer one is an error at once: the turn goes on and shows its state later.
const LIVE_FLOOD_WAIT_SECS: u64 = 5;

/// The waits before the next tries of a request that never left this PC, as in the Python adapter.
const CONNECT_RETRY_SECS: [u64; 2] = [1, 2];

/// What a send carries beside its text and its chat.
#[derive(Default)]
struct SendExtras {
    reply_to_message_id: Option<i64>,
    keyboard: Option<InlineKeyboardMarkup>,
    message_thread_id: Option<i64>,
    /// See `SendOptions::muted`.
    muted: bool,
    /// See `SendOptions::live`.
    live: bool,
}

/// The field of a refused request that names a message or a topic that is gone.
fn stale_target(body: &serde_json::Value, reason: &str) -> Option<&'static str> {
    let reason = reason.to_lowercase();
    let gone = |field: &'static str, texts: &[&str]| {
        (body.get(field).is_some() && texts.iter().any(|text| reason.contains(text)))
            .then_some(field)
    };
    gone(
        "reply_to_message_id",
        &[
            "message to be replied not found",
            "replied message not found",
        ],
    )
    .or_else(|| {
        gone(
            "message_thread_id",
            &["thread not found", "topic_deleted", "topic not found"],
        )
    })
}

/// The error for a private chat whose topic is gone: a text or a file never goes to the root of
/// a private chat.
fn topic_is_gone(topic: i64, reason: &str) -> GatewayError {
    GatewayError::SendFailed(format!(
        "topic {topic} of this private chat does not exist any more, nothing was sent: {reason}"
    ))
}

/// A rate-limited request that is about to sleep: what the caller may tell its user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FloodWait<'a> {
    /// Bot API method that got the 429 (`sendMessage`).
    pub method: &'a str,
    /// Seconds the Bot API asks to wait (`parameters.retry_after`).
    pub retry_after_secs: u64,
    /// Number of this wait: 1 for the first 429 of the request.
    pub attempt: u32,
    /// Number of waits after which the request fails.
    pub max_attempts: u32,
}

/// Called before each flood wait of a request. `hermes-rs send` writes it to stderr: a command
/// that sleeps for `retry_after` seconds looks dead otherwise.
pub type FloodWaitNotice = Arc<dyn for<'a> Fn(&FloodWait<'a>) + Send + Sync>;

/// Pause of the typing action of a chat after a transient failure when the Bot API names
/// no time, in seconds; as in the Python adapter. A given time is held to 1..=300 s.
const TYPING_COOLDOWN_SECS: u64 = 30;

// ---------------------------------------------------------------------------
// TelegramConfig
// ---------------------------------------------------------------------------

/// Configuration for the Telegram adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramConfig {
    /// Bot token from @BotFather.
    pub token: String,

    /// Optional webhook URL for receiving updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,

    /// Whether to use polling (true) or webhooks (false) for updates.
    #[serde(default = "default_true")]
    pub polling: bool,

    /// Proxy configuration for outbound requests.
    #[serde(default)]
    pub proxy: AdapterProxyConfig,

    /// Whether to parse Markdown in messages.
    #[serde(default)]
    pub parse_markdown: bool,

    /// Whether to parse HTML in messages.
    #[serde(default)]
    pub parse_html: bool,

    /// Long-polling timeout in seconds.
    #[serde(default = "default_poll_timeout")]
    pub poll_timeout: u64,

    /// Bot username (without @), used for mention filtering in groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_username: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_poll_timeout() -> u64 {
    DEFAULT_POLL_TIMEOUT
}

// ---------------------------------------------------------------------------
// Telegram API types
// ---------------------------------------------------------------------------

/// Telegram API response wrapper.
#[derive(Debug, Deserialize)]
pub struct TelegramResponse<T> {
    pub ok: bool,
    pub result: Option<T>,
    pub description: Option<String>,
    #[serde(default)]
    pub parameters: Option<ResponseParameters>,
}

/// Optional parameters returned on API errors (e.g. rate limiting).
#[derive(Debug, Clone, Deserialize)]
pub struct ResponseParameters {
    #[serde(default)]
    pub retry_after: Option<u64>,
    #[serde(default)]
    pub migrate_to_chat_id: Option<i64>,
}

/// Telegram Update object.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Update {
    pub update_id: i64,
    #[serde(default)]
    pub message: Option<TelegramMessage>,
    /// The new version of a message that the user corrected.
    #[serde(default)]
    pub edited_message: Option<TelegramMessage>,
    #[serde(default)]
    pub callback_query: Option<CallbackQuery>,
}

/// Telegram CallbackQuery from inline keyboard interactions.
#[derive(Debug, Clone, Deserialize)]
pub struct CallbackQuery {
    pub id: String,
    pub from: User,
    #[serde(default)]
    pub message: Option<TelegramMessage>,
    #[serde(default)]
    pub data: Option<String>,
    #[serde(default)]
    pub chat_instance: Option<String>,
}

/// Telegram Message object.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TelegramMessage {
    pub message_id: i64,
    pub chat: Chat,
    #[serde(default)]
    pub from: Option<User>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub voice: Option<Voice>,
    #[serde(default)]
    pub photo: Option<Vec<PhotoSize>>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub sticker: Option<Sticker>,
    #[serde(default)]
    pub reply_to_message: Option<Box<TelegramMessage>>,
    #[serde(default)]
    pub message_thread_id: Option<i64>,
    /// Set by Telegram when `message_thread_id` names a topic. A reply thread of a plain group
    /// also carries a `message_thread_id`, but is no topic.
    #[serde(default)]
    pub is_topic_message: bool,
    #[serde(default)]
    pub entities: Vec<MessageEntity>,
    #[serde(default)]
    pub caption_entities: Vec<MessageEntity>,
    #[serde(default)]
    pub document: Option<MediaFile>,
    #[serde(default)]
    pub audio: Option<MediaFile>,
    #[serde(default)]
    pub video: Option<MediaFile>,
    /// A GIF. Telegram fills `document` with the same file.
    #[serde(default)]
    pub animation: Option<MediaFile>,
    #[serde(default)]
    pub video_note: Option<MediaFile>,
    #[serde(default)]
    pub location: Option<Location>,
    #[serde(default)]
    pub venue: Option<Venue>,
    /// The part of the replied message that the user marked.
    #[serde(default)]
    pub quote: Option<TextQuote>,
    /// The same for all messages of one album.
    #[serde(default)]
    pub media_group_id: Option<String>,
}

/// A marked part of a text. The offset and the length are UTF-16 units.
#[derive(Debug, Clone, Deserialize)]
pub struct MessageEntity {
    #[serde(rename = "type")]
    pub kind: String,
    pub offset: i64,
    pub length: i64,
    #[serde(default)]
    pub url: Option<String>,
}

/// The common part of Document, Audio, Video, Animation and VideoNote.
#[derive(Debug, Clone, Deserialize)]
pub struct MediaFile {
    pub file_id: String,
    /// The name on the device of the sender: any text, never a path to trust.
    #[serde(default)]
    pub file_name: Option<String>,
}

/// Telegram Location object.
#[derive(Debug, Clone, Deserialize)]
pub struct Location {
    pub latitude: f64,
    pub longitude: f64,
}

/// Telegram Venue object.
#[derive(Debug, Clone, Deserialize)]
pub struct Venue {
    pub title: String,
    pub address: String,
}

/// Telegram TextQuote object.
#[derive(Debug, Clone, Deserialize)]
pub struct TextQuote {
    pub text: String,
}

/// Telegram Chat object.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Chat {
    pub id: i64,
    #[serde(rename = "type")]
    pub chat_type: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    /// True for a supergroup with topics (a forum).
    #[serde(default)]
    pub is_forum: bool,
}

/// Telegram User object.
#[derive(Debug, Clone, Deserialize)]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub first_name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub is_bot: Option<bool>,
    /// Only `getMe` sends it: the bot has Threaded Mode, topics in private chats.
    #[serde(default)]
    pub has_topics_enabled: bool,
}

/// Telegram Voice object.
#[derive(Debug, Clone, Deserialize)]
pub struct Voice {
    pub file_id: String,
    pub file_unique_id: String,
    pub duration: u32,
}

/// Telegram PhotoSize object.
#[derive(Debug, Clone, Deserialize)]
pub struct PhotoSize {
    pub file_id: String,
    pub file_unique_id: String,
    pub width: u32,
    pub height: u32,
}

/// Telegram Sticker object.
#[derive(Debug, Clone, Deserialize)]
pub struct Sticker {
    pub file_id: String,
    pub file_unique_id: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub is_animated: Option<bool>,
    #[serde(default)]
    pub is_video: Option<bool>,
    #[serde(default)]
    pub emoji: Option<String>,
    #[serde(default)]
    pub set_name: Option<String>,
}

/// Telegram File object (from getFile).
#[derive(Debug, Clone, Deserialize)]
pub struct TelegramFile {
    pub file_id: String,
    #[serde(default)]
    pub file_path: Option<String>,
}

/// Telegram sent message result.
#[derive(Debug, Clone, Deserialize)]
pub struct SentMessage {
    pub message_id: i64,
}

/// Telegram ChatMember result.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatMember {
    pub status: String,
    pub user: User,
}

// ---------------------------------------------------------------------------
// Inline keyboard types
// ---------------------------------------------------------------------------

/// Split a gateway chat id `"chat"` or `"chat:topic"` into the Bot API chat id and topic.
fn split_chat_id(chat_id: &str) -> (&str, Option<i64>) {
    match chat_id.split_once(':') {
        Some((chat, topic)) => (chat, topic.parse().ok()),
        None => (chat_id, None),
    }
}

/// The id of the General topic of a forum. `sendMessage` and the file calls refuse it as a
/// `message_thread_id`; `sendChatAction` needs it to show the typing action in General (as the
/// Python adapter does, `_message_thread_id_for_send` and `_message_thread_id_for_typing`).
const GENERAL_TOPIC_ID: i64 = 1;

/// The Bot API chat id and the `message_thread_id` for a call that sends a message or a file:
/// the topic of the chat id, except General.
fn send_target(chat_id: &str) -> (&str, Option<i64>) {
    let (chat, topic) = split_chat_id(chat_id);
    (chat, topic.filter(|topic| *topic != GENERAL_TOPIC_ID))
}

/// The `chat_id` of a request body for the request log; empty when the call has no chat.
fn log_chat(body: &serde_json::Value) -> String {
    match body.get("chat_id") {
        Some(serde_json::Value::String(chat)) => chat.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// A `debug` line for a text that reached a chat: the Bot API method, the message, the length of
/// the text that went in UTF-16 units and whether it ends with an ellipsis. The text is the
/// message of the user and is no part of the line. The line tells a cut answer from a model that
/// wrote the ellipsis itself.
fn log_text(method: &str, chat: &str, message_id: i64, source: &str) {
    let end = source.trim_end();
    debug!(
        method,
        chat,
        message_id,
        units = utf16_len(source),
        ends_with_ellipsis = end.ends_with('…') || end.ends_with("..."),
        "Telegram message text"
    );
}

/// The topic that a message belongs to, by the rule of the Python adapter
/// (`_effective_message_thread_id`): in a forum the thread of the message is its topic; in a
/// private chat or a group without forum it is one only when Telegram marks the message with
/// `is_topic_message`. Otherwise `message_thread_id` is the reply thread of the message, which
/// is no place to send to.
fn topic_of(msg: &TelegramMessage) -> Option<i64> {
    let thread_id = msg.message_thread_id?;
    let in_topic = match ChatKind::from_str(&msg.chat.chat_type) {
        ChatKind::Private => msg.is_topic_message,
        ChatKind::Group | ChatKind::Supergroup => msg.chat.is_forum || msg.is_topic_message,
        ChatKind::Channel | ChatKind::Unknown(_) => false,
    };
    in_topic.then_some(thread_id)
}

// ---------------------------------------------------------------------------
// Text for the agent
// ---------------------------------------------------------------------------

/// Telegram cuts a long text into messages of 4096 units. A text of at least this length can have
/// a next part (`_SPLIT_THRESHOLD` of the Python adapter).
const SPLIT_TEXT_UNITS: usize = 4000;

/// How long a long text waits for its next part.
const SPLIT_TEXT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// How long an album waits for its next file (`MEDIA_GROUP_WAIT_SECONDS` of the Python adapter).
const ALBUM_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// Time limit of one file download. The Bot API gives files up to 20 MB: 160 s at 1 Mbit/s.
const FILE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// How long a downloaded file is kept (`MEDIA_CACHE_MAX_AGE_HOURS` of the Python gateway: 24 h).
const FILE_MAX_AGE_SECS: u64 = 24 * 3600;

/// The number of last messages whose text is kept to tell a real correction from an
/// `edited_message` that changed nothing the bot reads.
const RECENT_MESSAGES: usize = 100;
/// The topic of a root message is named after its first line, cut to this many characters.
const TOPIC_NAME_CHARS: usize = 48;

/// A file of a message.
struct Attachment<'a> {
    kind: &'static str,
    file_id: &'a str,
    name: Option<&'a str>,
}

/// The file of `msg` that the bot downloads. An animated sticker has none: no tool can read it.
fn attachment_of(msg: &TelegramMessage) -> Option<Attachment<'_>> {
    let unnamed = |kind, file_id| Attachment {
        kind,
        file_id,
        name: None,
    };
    if let Some(photo) = msg.photo.as_ref().and_then(|sizes| sizes.last()) {
        return Some(unnamed("a photo", &photo.file_id));
    }
    if let Some(voice) = &msg.voice {
        return Some(unnamed("a voice message", &voice.file_id));
    }
    if let Some(sticker) = &msg.sticker {
        return (!is_moving(sticker)).then(|| unnamed("a sticker", &sticker.file_id));
    }
    // The animation goes before the document: Telegram fills both.
    [
        ("an animation", &msg.animation),
        ("a video", &msg.video),
        ("a video message", &msg.video_note),
        ("an audio file", &msg.audio),
        ("a document", &msg.document),
    ]
    .into_iter()
    .find_map(|(kind, file)| {
        file.as_ref().map(|file| Attachment {
            kind,
            file_id: &file.file_id,
            name: file.file_name.as_deref(),
        })
    })
}

fn is_moving(sticker: &Sticker) -> bool {
    sticker.is_animated == Some(true) || sticker.is_video == Some(true)
}

/// A file name of a sender as one safe part of a path: no separators, no control characters, and
/// the last 50 characters only, so that the extension stays.
fn safe_file_name(name: &str) -> String {
    let safe: Vec<char> = name
        .chars()
        .map(|c| match c {
            '.' | '-' | '_' => c,
            c if c.is_alphanumeric() => c,
            _ => '_',
        })
        .collect();
    safe[safe.len().saturating_sub(50)..].iter().collect()
}

/// What the agent reads about a message part that is no text and no file.
fn plain_note(msg: &TelegramMessage) -> Option<String> {
    if let Some(sticker) = msg.sticker.as_ref().filter(|sticker| is_moving(sticker)) {
        return Some(match &sticker.emoji {
            Some(emoji) => format!(
                "[The user sent an animated sticker {emoji}. You cannot see it, the emoji tells \
                 its meaning.]"
            ),
            None => "[The user sent an animated sticker. You cannot see it.]".to_string(),
        });
    }
    let Location {
        latitude,
        longitude,
    } = msg.location.as_ref()?;
    let place = msg
        .venue
        .as_ref()
        .map(|venue| format!(" of {}, {}", venue.title, venue.address))
        .unwrap_or_default();
    Some(format!(
        "[The user sent a location{place}: latitude {latitude}, longitude {longitude}. \
         Map: https://www.google.com/maps/search/?api=1&query={latitude},{longitude}]"
    ))
}

/// The text or the caption of `msg`, with the address of each hidden link after its word.
fn visible_text(msg: &TelegramMessage) -> String {
    match &msg.text {
        Some(text) => expand_links(text, &msg.entities),
        None => expand_links(
            msg.caption.as_deref().unwrap_or_default(),
            &msg.caption_entities,
        ),
    }
}

fn expand_links(text: &str, entities: &[MessageEntity]) -> String {
    let byte_at = |units: i64| {
        let mut seen = 0;
        for (index, c) in text.char_indices() {
            if seen == units {
                return Some(index);
            }
            seen += c.len_utf16() as i64;
        }
        (seen == units).then_some(text.len())
    };
    let mut links: Vec<(usize, &str)> = entities
        .iter()
        .filter(|entity| entity.kind == "text_link")
        .filter_map(|entity| {
            let url = entity.url.as_deref()?.trim();
            let start = byte_at(entity.offset)?;
            let end = byte_at(entity.offset.saturating_add(entity.length))?;
            (start < end && !url.is_empty() && text[start..end].trim() != url).then_some((end, url))
        })
        .collect();
    // From the last link to the first: an insert does not move the places before it.
    links.sort_by_key(|(end, _)| std::cmp::Reverse(*end));
    let mut expanded = text.to_string();
    for (end, url) in links {
        expanded.insert_str(end, &format!(" ({url})"));
    }
    expanded
}

/// The bot that a command names: `other_bot` of `/stop@other_bot now`.
fn command_target(text: &str) -> Option<&str> {
    split_command(text)?;
    let token = text.split_whitespace().next()?;
    token.split_once('@').map(|(_, bot)| bot)
}

/// `@name` in any letter case as a word of its own: no part of a longer name or of an address
/// such as `me@name.org`. Group 1 is the character before it.
fn mention_pattern(name: &str) -> regex::Regex {
    regex::Regex::new(&format!(r"(?i)(^|\W)@{}\b", regex::escape(name)))
        .expect("an escaped name is a valid pattern")
}

/// Up to this size a text document comes whole in the message (`MAX_TEXT_INJECT_BYTES` of the
/// Python gateway).
const MAX_INLINE_TEXT_BYTES: u64 = 100 * 1024;

/// The text of a small text document. A PDF can be valid UTF-8 and is no text.
// The content decides, not a list of extensions.
async fn inline_text(path: &std::path::Path) -> Option<String> {
    if tokio::fs::metadata(path).await.ok()?.len() > MAX_INLINE_TEXT_BYTES {
        return None;
    }
    let text = String::from_utf8(tokio::fs::read(path).await.ok()?).ok()?;
    (!text.contains('\0') && !text.starts_with("%PDF")).then_some(text)
}

/// Where the files of the chats are saved.
fn file_cache_dir() -> std::path::PathBuf {
    hermes_config::hermes_home().join("cache").join("telegram")
}

/// How long `msg` waits for a message that belongs to it; `None`: it is complete.
fn join_wait(msg: &TelegramMessage) -> Option<std::time::Duration> {
    if msg.media_group_id.is_some() {
        return Some(ALBUM_WAIT);
    }
    let text = msg.text.as_deref()?;
    (utf16_len(text) >= SPLIT_TEXT_UNITS).then_some(SPLIT_TEXT_WAIT)
}

/// Whether `next` belongs to `msg`: the same album, or the rest of a long text.
fn continues(msg: &TelegramMessage, next: &TelegramMessage) -> bool {
    if msg.media_group_id.is_some() || next.media_group_id.is_some() {
        return msg.media_group_id == next.media_group_id;
    }
    next.text
        .as_deref()
        .is_some_and(|text| split_command(text).is_none())
}

/// The message for the gateway.
fn gateway_message(msg: &IncomingMessage, text: String) -> crate::gateway::IncomingMessage {
    crate::gateway::IncomingMessage {
        platform: "telegram".into(),
        // A topic is part of the chat id ("chat:topic"): replies and sessions then stay inside
        // that topic. A reply thread of a plain group is no topic (see `topic_of`).
        chat_id: match msg.topic_id {
            Some(topic) => format!("{}:{topic}", msg.chat_id),
            None => msg.chat_id.to_string(),
        },
        user_id: msg.user_id.unwrap_or(msg.chat_id).to_string(),
        text,
        message_id: Some(msg.message_id.to_string()),
        is_dm: !msg.is_group,
        reply_to_message_id: msg.reply_to_message_id.map(|id| id.to_string()),
    }
}

/// A single inline keyboard button.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InlineKeyboardButton {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// An inline keyboard markup containing rows of buttons.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InlineKeyboardMarkup {
    pub inline_keyboard: Vec<Vec<InlineKeyboardButton>>,
}

// ---------------------------------------------------------------------------
// Command menu
// ---------------------------------------------------------------------------

/// One entry of the command menu that Telegram shows after a `/` (`BotCommand`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BotCommand {
    pub command: String,
    pub description: String,
}

/// The most commands that one `setMyCommands` takes.
const MENU_MAX_COMMANDS: usize = 100;

/// The longest name of a menu command, in characters.
const MENU_NAME_MAX_CHARS: usize = 32;

/// The longest description of a menu command, in UTF-16 units (the unit of the other limits of
/// this file: an emoji is two).
const MENU_DESCRIPTION_MAX_UNITS: usize = 256;

/// The scopes of the menu. Telegram picks the narrowest one that fits the chat, so the same menu
/// goes into all three (as the Python adapter does).
const MENU_SCOPES: [&str; 3] = ["default", "all_private_chats", "all_group_chats"];

/// The menu name of a command from its first word (`/Reload-MCP`, or a usage line
/// `/foo <arg>`): without the `/`, lower case, a hyphen as `_`. `None` when the result is not
/// 1-32 characters of `a-z0-9_`: such a name cannot be sent as a command, and a cut or mended
/// name would not reach the command that it stands for.
fn menu_command_name(usage: &str) -> Option<String> {
    let word = usage.split_whitespace().next()?;
    let name = word
        .strip_prefix('/')
        .unwrap_or(word)
        .to_lowercase()
        .replace('-', "_");
    let valid = !name.is_empty()
        && name.chars().count() <= MENU_NAME_MAX_CHARS
        && name
            .chars()
            .all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'));
    valid.then_some(name)
}

/// The menu description: Unicode dashes as `-` (BotFather refuses them, as the Python adapter
/// notes), at most 256 UTF-16 units and never inside a character, never empty (an empty one
/// falls back to the name).
fn menu_description(description: &str, name: &str) -> String {
    let text: String = description
        .trim()
        .chars()
        .map(|c| match c {
            '\u{2012}'..='\u{2015}' | '\u{2212}' => '-',
            other => other,
        })
        .collect();
    let text = truncate_utf16(&text, MENU_DESCRIPTION_MAX_UNITS);
    if text.is_empty() {
        name.to_string()
    } else {
        text.to_string()
    }
}

/// The menu for `setMyCommands`: the commands of the gateway first, then those of the slash
/// command extensions. A name is listed once (the first wins) and the list ends at 100.
pub fn telegram_menu_commands(
    commands: &[CommandInfo],
    extensions: &[ExtensionCommandInfo],
) -> Vec<BotCommand> {
    let core = commands.iter().map(|c| (c.name, c.description));
    let added = extensions
        .iter()
        .map(|e| (e.usage.as_str(), e.description.as_str()));
    let mut menu: Vec<BotCommand> = Vec::new();
    for (usage, description) in core.chain(added) {
        if menu.len() == MENU_MAX_COMMANDS {
            break;
        }
        let Some(name) = menu_command_name(usage) else {
            debug!(command = usage, "command left out of the Telegram menu");
            continue;
        };
        if menu.iter().any(|c| c.command == name) {
            continue;
        }
        let description = menu_description(description, &name);
        menu.push(BotCommand {
            command: name,
            description,
        });
    }
    menu
}

// ---------------------------------------------------------------------------
// IncomingMessage
// ---------------------------------------------------------------------------

/// Incoming message parsed from a Telegram update.
#[derive(Debug, Clone)]
pub struct IncomingMessage {
    pub chat_id: i64,
    pub user_id: Option<i64>,
    pub username: Option<String>,
    pub text: Option<String>,
    pub message_id: i64,
    pub is_voice: bool,
    pub is_photo: bool,
    pub is_sticker: bool,
    pub voice_file_id: Option<String>,
    pub photo_file_id: Option<String>,
    pub sticker_file_id: Option<String>,
    pub reply_to_message_id: Option<i64>,
    /// The `message_thread_id` of the message as Telegram sent it.
    pub message_thread_id: Option<i64>,
    /// The topic that the message belongs to (see `topic_of`): the part that goes into the
    /// gateway chat id. `message_thread_id` alone is not enough, a reply thread has one too.
    pub topic_id: Option<i64>,
    pub chat_type: ChatKind,
    pub is_group: bool,
    /// If this is a callback query, its ID (needed for `answerCallbackQuery`).
    pub callback_query_id: Option<String>,
    /// Data payload from a callback query button press.
    pub callback_data: Option<String>,
}

/// The kind of chat a message originated from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatKind {
    Private,
    Group,
    Supergroup,
    Channel,
    Unknown(String),
}

impl ChatKind {
    pub fn from_str(s: &str) -> Self {
        match s {
            "private" => ChatKind::Private,
            "group" => ChatKind::Group,
            "supergroup" => ChatKind::Supergroup,
            "channel" => ChatKind::Channel,
            other => ChatKind::Unknown(other.to_string()),
        }
    }

    pub fn is_group_like(&self) -> bool {
        matches!(self, ChatKind::Group | ChatKind::Supergroup)
    }
}

// ---------------------------------------------------------------------------
// PollResult – returned from poll_with_backoff
// ---------------------------------------------------------------------------

/// Outcome of a single `poll_with_backoff` call.
#[derive(Debug)]
pub enum PollResult {
    Updates(Vec<Update>),
    Backoff { error: GatewayError, delay_ms: u64 },
}

// ---------------------------------------------------------------------------
// TelegramAdapter
// ---------------------------------------------------------------------------

/// How the text of a send reaches Telegram (see `TelegramAdapter::text_mode`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum TextMode {
    /// Markdown source, rendered as Telegram HTML.
    Markdown,
    /// Text that is Telegram HTML already.
    Html,
    Plain,
}

impl TextMode {
    /// Put `source` in the `text` field of `body` and the parse mode that goes with it.
    fn set_text(self, body: &mut serde_json::Value, source: &str) {
        body["text"] = match self {
            TextMode::Markdown => serde_json::Value::String(markdown_to_html(source)),
            TextMode::Html | TextMode::Plain => serde_json::Value::String(source.to_string()),
        };
        if self != TextMode::Plain {
            body["parse_mode"] = serde_json::Value::String("HTML".into());
        }
    }
}

/// A button card that waits for an answer. While it lives, a press finds its question in
/// `pending_choices` and the chat shows no typing action. The drop ends both, so it also
/// happens when the future that asks is dropped.
struct OpenCard<'a> {
    adapter: &'a TelegramAdapter,
    id: String,
    chat: String,
}

impl<'a> OpenCard<'a> {
    fn open(
        adapter: &'a TelegramAdapter,
        id: String,
        chat: &str,
        sender: tokio::sync::oneshot::Sender<String>,
    ) -> Self {
        adapter
            .pending_choices
            .lock()
            .unwrap()
            .insert(id.clone(), sender);
        *adapter
            .open_cards
            .lock()
            .unwrap()
            .entry(chat.to_string())
            .or_default() += 1;
        Self {
            adapter,
            id,
            chat: chat.to_string(),
        }
    }
}

impl Drop for OpenCard<'_> {
    fn drop(&mut self) {
        self.adapter
            .pending_choices
            .lock()
            .unwrap()
            .remove(&self.id);
        let mut open = self.adapter.open_cards.lock().unwrap();
        if let Some(count) = open.get_mut(&self.chat) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.chat);
            }
        }
    }
}

/// Telegram Bot API platform adapter.
/// Set for the bot that a restart starts: it answers the messages that came during the
/// restart. A bot without it drops what waited before its start.
pub const KEEP_WAITING_ENV: &str = "HERMES_RS_KEEP_WAITING";

pub struct TelegramAdapter {
    base: BasePlatformAdapter,
    config: TelegramConfig,
    client: Client,
    /// Base URL for Telegram Bot API calls.
    api_base: String,
    /// Current offset for long polling (tracks last processed update).
    poll_offset: AtomicI64,
    /// The first poll drops the messages that came while no bot ran.
    skip_waiting: AtomicBool,
    /// Notify handle to signal the polling loop to stop.
    stop_signal: Arc<Notify>,
    /// Current backoff delay in milliseconds for reconnection logic.
    backoff_ms: AtomicU64,
    /// Consecutive poll error count.
    consecutive_errors: AtomicU64,
    /// Polls in a row that were refused because someone else reads this bot.
    poll_conflicts: AtomicU64,
    /// Button questions waiting for a press, keyed by question id.
    pending_choices:
        std::sync::Mutex<std::collections::HashMap<String, tokio::sync::oneshot::Sender<String>>>,
    /// Users whose button press counts. `None`: every press counts.
    choice_users: Option<std::collections::HashSet<String>>,
    /// Chats whose typing action is paused after a transient failure, until the time.
    typing_cooldown: std::sync::Mutex<std::collections::HashMap<String, tokio::time::Instant>>,
    /// Chats with a button card that waits for an answer, and how many: the bot waits for
    /// the user there, so it shows no typing action.
    open_cards: std::sync::Mutex<std::collections::HashMap<String, usize>>,
    /// Set when the command menu is on its way: `start()` and the polling both ask for it, and it
    /// goes once per adapter.
    menu_started: AtomicBool,
    /// Told before each flood wait of a request; `None`: the wait goes to the log only.
    flood_wait_notice: Option<FloodWaitNotice>,
    /// Knows who may talk to the bot: no file of a stranger is downloaded. `None`: every sender
    /// is known.
    gateway: Option<Weak<crate::gateway::Gateway>>,
    /// In a group, answer only a message that names the bot or replies to it.
    require_mention: bool,
    /// The bot itself (`getMe`): its name and id decide which group messages are for it.
    identity: OnceLock<User>,
    /// One text at a time per chat (`"chat"` or `"chat:topic"`), with all of its parts.
    send_turns: std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// The address of the Bot API methods from `platforms.telegram.base_url`, for a Bot API server
/// of the operator. `None`: the public server.
pub fn telegram_api_base(
    platform_cfg: &hermes_config::PlatformConfig,
    token: &str,
) -> Result<Option<String>, String> {
    let Some(base) = hermes_config::extra_string(platform_cfg, "base_url") else {
        return Ok(None);
    };
    // Only HTTP: the token is a part of the address.
    let url = reqwest::Url::parse(&base)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
        .ok_or("platforms.telegram.base_url must be an http or https address")?;
    // A bare server address gets the `/bot` path of the Bot API; a path is used as written.
    let base = match url.path() {
        "" | "/" => format!("{}/bot", base.trim_end_matches('/')),
        _ => base,
    };
    Ok(Some(format!("{base}{token}")))
}

impl TelegramAdapter {
    /// A Telegram adapter that talks to the Bot API server of the `telegram` platform block.
    pub fn for_platform(
        config: TelegramConfig,
        platform_cfg: &hermes_config::PlatformConfig,
    ) -> Result<Self, GatewayError> {
        let base =
            telegram_api_base(platform_cfg, &config.token).map_err(GatewayError::Platform)?;
        let adapter = Self::new(config)?;
        Ok(match base {
            Some(base) => adapter.with_api_base(base),
            None => adapter,
        })
    }

    /// Create a new Telegram adapter with the given configuration.
    pub fn new(config: TelegramConfig) -> Result<Self, GatewayError> {
        let base = BasePlatformAdapter::new(&config.token).with_proxy(config.proxy.clone());

        base.validate_token()?;

        let client = base.build_client()?;
        let api_base = format!("https://api.telegram.org/bot{}", config.token);

        Ok(Self {
            base,
            config,
            client,
            api_base,
            poll_offset: AtomicI64::new(0),
            skip_waiting: AtomicBool::new(false),
            stop_signal: Arc::new(Notify::new()),
            pending_choices: Default::default(),
            choice_users: None,
            typing_cooldown: Default::default(),
            open_cards: Default::default(),
            menu_started: AtomicBool::new(false),
            flood_wait_notice: None,
            gateway: None,
            require_mention: false,
            identity: OnceLock::new(),
            backoff_ms: AtomicU64::new(0),
            consecutive_errors: AtomicU64::new(0),
            poll_conflicts: AtomicU64::new(0),
            send_turns: Default::default(),
        })
    }

    /// Get a reference to the configuration.
    pub fn config(&self) -> &TelegramConfig {
        &self.config
    }

    /// The address of the Bot API methods. It holds the token: never log it.
    #[cfg(test)]
    pub(crate) fn api_base(&self) -> &str {
        &self.api_base
    }

    /// Point the adapter at another Bot API root (tests use a local fake server).
    pub fn with_api_base(mut self, base: impl Into<String>) -> Self {
        self.api_base = base.into();
        self
    }

    /// A bot that starts drops the messages that came while no bot ran: nobody waits for an
    /// answer to them. A restart keeps them, see [`KEEP_WAITING_ENV`].
    pub fn skip_waiting(self, on: bool) -> Self {
        self.skip_waiting.store(on, Ordering::SeqCst);
        self
    }

    /// Tell `notice` before each flood wait of a request (`hermes-rs send` writes it to stderr).
    pub fn with_flood_wait_notice(mut self, notice: FloodWaitNotice) -> Self {
        self.flood_wait_notice = Some(notice);
        self
    }

    /// Only these users may press the buttons of `ask_choice` (in a group everyone sees them):
    /// the press of anyone else is answered and ignored.
    pub fn with_choice_users(mut self, users: impl IntoIterator<Item = String>) -> Self {
        self.choice_users = Some(users.into_iter().collect());
        self
    }

    /// Ask `gateway` who may talk to the bot before a file is downloaded.
    pub fn with_gateway(mut self, gateway: Weak<crate::gateway::Gateway>) -> Self {
        self.gateway = Some(gateway);
        self
    }

    /// In a group, answer only a message that names the bot or replies to it.
    pub fn with_require_mention(mut self, require_mention: bool) -> Self {
        self.require_mention = require_mention;
        self
    }

    /// Deliver a button press (`ch:<id>:<value>`) to the waiting `ask_choice`.
    /// Returns true when the update was a choice press, so it never reaches the agent.
    async fn resolve_choice(&self, update: &Update) -> bool {
        let Some(cq) = update.callback_query.as_ref() else {
            return false;
        };
        let Some(rest) = cq.data.as_deref().and_then(|d| d.strip_prefix("ch:")) else {
            return false;
        };
        if let Some(users) = &self.choice_users {
            // A user approved with /approve is not in this list: he may talk to the bot but not press a button (the safe side).
            if !users.contains(&cq.from.id.to_string()) {
                // The question stays pending for a listed user.
                info!(
                    platform = "telegram",
                    user_id = cq.from.id,
                    "button press ignored: user is not in allowed_users"
                );
                let _ = self
                    .answer_callback_query(&cq.id, Some("Not allowed"), false)
                    .await;
                return true;
            }
        }
        if let Some((id, value)) = rest.split_once(':') {
            // The value is sent before the lock of the table is released: `ask_choice` closes
            // its card under the same lock, and then finds the value.
            let found = {
                let mut pending = self.pending_choices.lock().unwrap();
                pending
                    .remove(id)
                    .map(|sender| sender.send(value.to_string()))
            };
            if found.is_none() {
                // A card nobody waits for: answered, timed out or from before a restart.
                let _ = self
                    .answer_callback_query(&cq.id, Some("This question is closed."), false)
                    .await;
                return true;
            }
        }
        let _ = self.answer_callback_query(&cq.id, None, false).await;
        true
    }

    /// Ask Telegram for the name and the id of the bot, once. After a failure the next updates
    /// ask again.
    async fn learn_identity(&self) {
        if self.identity.get().is_some() {
            return;
        }
        let url = format!("{}/getMe", self.api_base);
        match self.post_json::<User>(&url, &serde_json::json!({})).await {
            Ok(TelegramResponse {
                result: Some(bot), ..
            }) => {
                info!(username = bot.username.as_deref(), "Telegram bot identity");
                let _ = self.identity.set(bot);
            }
            Ok(resp) => warn!(
                "Telegram getMe gave no bot: {}",
                resp.description.unwrap_or_default()
            ),
            Err(e) => warn!("Telegram getMe failed: {e}"),
        }
    }

    fn bot_username(&self) -> Option<&str> {
        self.identity
            .get()
            .and_then(|bot| bot.username.as_deref())
            .or(self.config.bot_username.as_deref())
    }

    /// Whether the bot itself wrote `msg`.
    fn is_own(&self, msg: &TelegramMessage) -> bool {
        match (self.identity.get(), &msg.from) {
            (Some(bot), Some(from)) => bot.id == from.id,
            _ => false,
        }
    }

    /// Whether a message is meant for this bot. In a group a command for another bot never is;
    /// with `require_mention` only a mention or a reply to the bot is.
    fn is_for_bot(&self, msg: &TelegramMessage) -> bool {
        if self.is_own(msg) {
            return false;
        }
        if !ChatKind::from_str(&msg.chat.chat_type).is_group_like() {
            return true;
        }
        let text = msg
            .text
            .as_deref()
            .or(msg.caption.as_deref())
            .unwrap_or_default();
        if let (Some(target), Some(name)) = (command_target(text), self.bot_username()) {
            return target.eq_ignore_ascii_case(name);
        }
        if !self.require_mention {
            return true;
        }
        // Each message of a topic "replies" to the message that made the topic.
        let replies_to_bot = msg.reply_to_message.as_ref().is_some_and(|replied| {
            topic_of(msg) != Some(replied.message_id) && self.is_own(replied)
        });
        replies_to_bot || self.is_mentioned_in(text)
    }

    /// Forward the messages of one sender in their order. The parts of a long text and the files
    /// of an album become one message: a second message would interrupt the turn of the first.
    async fn forward_in_order(
        self: Arc<Self>,
        mut inbox: tokio::sync::mpsc::UnboundedReceiver<TelegramMessage>,
        tx: tokio::sync::mpsc::Sender<crate::gateway::IncomingMessage>,
    ) {
        let mut waiting = None;
        let mut opened = std::collections::VecDeque::new();
        loop {
            let mut msg = match waiting.take() {
                Some(msg) => msg,
                None => match inbox.recv().await {
                    Some(msg) => msg,
                    None => return,
                },
            };
            let Some(mut incoming) = self.compose(&msg).await else {
                continue;
            };
            // The id and the typed text of the first part: the next parts replace `msg`.
            let first_id = msg.message_id;
            let typed = msg.text.clone().or_else(|| msg.caption.clone());
            while let Some(wait) = join_wait(&msg) {
                match tokio::time::timeout(wait, inbox.recv()).await {
                    Ok(Some(mut next)) if continues(&msg, &next) => {
                        // Each part of an album carries the reply: the first quoted it.
                        if next.media_group_id.is_some() {
                            next.reply_to_message = None;
                        }
                        if let Some(part) = self.compose(&next).await {
                            incoming.text.push('\n');
                            incoming.text.push_str(&part.text);
                        }
                        msg = next;
                    }
                    Ok(Some(next)) => {
                        waiting = Some(next);
                        break;
                    }
                    // The time is over, or the polling has stopped.
                    _ => break,
                }
            }
            self.move_to_topic(first_id, typed, &mut incoming, &mut opened)
                .await;
            if tx.send(incoming).await.is_err() {
                return;
            }
        }
    }

    /// A message in the root of a private chat opens a topic of its own when the bot has
    /// Threaded Mode. A command stays in the root. `opened` keeps the topic of each message, so
    /// an edit goes where the first version went. A refused topic leaves the message in the root.
    async fn move_to_topic(
        &self,
        message_id: i64,
        typed: Option<String>,
        incoming: &mut crate::gateway::IncomingMessage,
        opened: &mut std::collections::VecDeque<(i64, String)>,
    ) {
        let has_topics = self.identity.get().is_some_and(|me| me.has_topics_enabled);
        let in_root = incoming.is_dm && !incoming.chat_id.contains(':');
        if !has_topics || !in_root || split_command(&incoming.text).is_some() {
            return;
        }
        if let Some((_, place)) = opened.iter().find(|(id, _)| *id == message_id) {
            crate::media::share_photos(&incoming.platform, &incoming.chat_id, place);
            incoming.chat_id = place.clone();
            return;
        }
        let Some(gateway) = self.gateway.as_ref().and_then(Weak::upgrade) else {
            return;
        };
        if !gateway.may_open_topic(incoming).await {
            return;
        }
        let typed = typed.unwrap_or_default();
        let name: String = typed
            .trim()
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(TOPIC_NAME_CHARS)
            .collect();
        let name = match name.trim() {
            "" => "Hermes Chat",
            name => name,
        };
        match self.create_topic(&incoming.chat_id, name).await {
            Ok(Some(place)) => {
                opened.push_back((message_id, place.clone()));
                if opened.len() > RECENT_MESSAGES {
                    opened.pop_front();
                }
                crate::media::share_photos(&incoming.platform, &incoming.chat_id, &place);
                incoming.chat_id = place;
            }
            Ok(None) => {}
            Err(e) => warn!("no new topic, the message stays in the root: {e}"),
        }
    }

    /// The gateway message of `msg`: the quote of a reply, a note for each file and the text. A
    /// command stays at the start of the text and gets no quote. `None`: nothing to read.
    async fn compose(&self, msg: &TelegramMessage) -> Option<crate::gateway::IncomingMessage> {
        let parsed = Self::parse_telegram_message(msg, None)?;
        let mut incoming = gateway_message(&parsed, String::new());

        let mut text = visible_text(msg);
        // `/status@my_bot now` is `/status now`: `is_for_bot` has read the name already.
        if let Some(bot) = command_target(&text).map(|bot| format!("@{bot}")) {
            text = text.replacen(&bot, "", 1);
        }
        if parsed.is_group {
            // A message that is nothing but the mention keeps it: an empty text says nothing.
            text = Some(self.strip_mention(&text))
                .filter(|stripped| !stripped.is_empty())
                .unwrap_or(text);
        }
        let is_command = split_command(&text).is_some();

        let mut notes = Vec::new();
        if let Some(replied) = msg.reply_to_message.as_deref().filter(|_| !is_command) {
            let quote = match &msg.quote {
                Some(quote) => quote.text.clone(),
                None => visible_text(replied),
            };
            if !quote.trim().is_empty() {
                let whose = if self.is_own(replied) {
                    " your previous message"
                } else {
                    ""
                };
                notes.push(format!("[Replying to{whose}: \"{quote}\"]"));
            }
            notes.extend(
                self.file_note(replied, "The user replies to a message with", &incoming)
                    .await,
            );
        }
        notes.extend(self.file_note(msg, "The user sent", &incoming).await);
        notes.extend(plain_note(msg));

        if !text.trim().is_empty() {
            notes.insert(if is_command { 0 } else { notes.len() }, text);
        }
        if notes.is_empty() {
            return None;
        }
        incoming.text = notes.join("\n");
        Some(incoming)
    }

    /// Download the file of `msg` and say where it is. A failure goes to the agent and to the
    /// user: a lost file would look like an ignored message.
    async fn file_note(
        &self,
        msg: &TelegramMessage,
        lead: &str,
        incoming: &crate::gateway::IncomingMessage,
    ) -> Option<String> {
        let file = attachment_of(msg)?;
        let label = match file.name {
            Some(name) => format!("{} '{}'", file.kind, safe_file_name(name)),
            None => file.kind.to_string(),
        };
        // The gateway refuses a stranger after this point; until then nothing is downloaded.
        if let Some(gateway) = &self.gateway {
            let known = match gateway.upgrade() {
                Some(gateway) => gateway.may_talk(incoming).await,
                None => false,
            };
            if !known {
                return Some(format!(
                    "[{lead} {label}. It was not downloaded: the user is not on the list of this \
                     bot.]"
                ));
            }
        }
        let path = match self.download(&file).await {
            Ok(path) => path,
            Err(e) => {
                warn!(kind = file.kind, error = %e, "Telegram file not downloaded");
                let reason = if e.to_string().contains("file is too big") {
                    "it is larger than 20 MB, the limit of Telegram for bots"
                } else {
                    "the download failed"
                };
                let told = self
                    .send_text(
                        &incoming.chat_id,
                        &format!("Could not download {label}: {reason}."),
                        None,
                        Some(msg.message_id),
                    )
                    .await;
                if let Err(e) = told {
                    warn!("cannot tell the user about the lost file: {e}");
                }
                return Some(format!(
                    "[{lead} {label}, but it could not be downloaded: {reason}.]"
                ));
            }
        };
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_lowercase();
        let command = msg.caption.as_deref().and_then(split_command).is_some();
        let text = match msg.document.is_some() && !command {
            true => inline_text(&path).await,
            false => None,
        };
        let path = path.display();
        if msg.voice.is_some() {
            let answer = hermes_tools::TranscriptionHandler
                .execute(serde_json::json!({ "audio_path": path.to_string() }))
                .await;
            return Some(match answer {
                Ok(answer) => {
                    let answer: serde_json::Value =
                        serde_json::from_str(&answer).unwrap_or_default();
                    match answer["text"].as_str().map(str::trim).unwrap_or_default() {
                        "" => format!(
                            "[{lead} {label}, but no speech was heard in it. Ask the user to send \
                             it again. It is saved at: {path}]"
                        ),
                        heard => format!(
                            "\"{heard}\"\n[{lead} {label}, the line above is what it says. It is \
                             saved at: {path}]"
                        ),
                    }
                }
                Err(e) => format!(
                    "[{lead} {label}. It is saved at: {path}. It could not be transcribed: {e}]"
                ),
            });
        }
        Some(match extension.as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "webp" => {
                // The turn runtime attaches only pictures that were saved here.
                crate::media::register_photo(
                    &incoming.platform,
                    &incoming.chat_id,
                    std::path::Path::new(&path.to_string()),
                );
                format!(
                    "[{lead} {label}. It is saved at: {path}. Examine it with the vision_analyze tool \
                     using image_url: {path}]"
                )
            }
            _ => match text {
                Some(text) => format!(
                    "[{lead} {label}. It is saved at: {path}]\n[Content of {}]:\n{text}",
                    safe_file_name(file.name.unwrap_or("document"))
                ),
                None => format!("[{lead} {label}. It is saved at: {path}]"),
            },
        })
    }

    /// Save a file of a message under a new name in the cache folder of the Hermes home.
    async fn download(&self, file: &Attachment<'_>) -> Result<std::path::PathBuf, GatewayError> {
        let url = self.get_file_url(file.file_id).await?;
        let resp = Self::post_waiting_out_floods("download", "", None, false, || {
            self.client.get(&url).timeout(FILE_TIMEOUT)
        })
        .await?;
        if !resp.status().is_success() {
            return Err(GatewayError::ConnectionFailed(format!(
                "file download returned HTTP {}",
                resp.status()
            )));
        }
        // The URL holds the bot token: drop it from the text.
        let bytes = resp.bytes().await.map_err(|e| {
            GatewayError::ConnectionFailed(format!("file download broke off: {}", e.without_url()))
        })?;

        let name = file
            .name
            .or_else(|| url.rsplit('/').next())
            .unwrap_or_default();
        let dir = file_cache_dir();
        // The random part keeps two files with one name apart.
        let path = dir.join(format!(
            "{}_{}",
            uuid::Uuid::new_v4().simple(),
            safe_file_name(name)
        ));
        let saved = async {
            tokio::fs::create_dir_all(&dir).await?;
            tokio::fs::write(&path, &bytes).await
        };
        saved
            .await
            .map_err(|e| GatewayError::Platform(format!("cannot save {}: {e}", path.display())))?;
        Ok(path)
    }

    /// Long-poll Telegram and push every message to `tx` until `stop()` is called.
    pub async fn run_polling(
        self: Arc<Self>,
        tx: tokio::sync::mpsc::Sender<crate::gateway::IncomingMessage>,
    ) {
        let stop = self.stop_signal.clone();
        self.spawn_command_menu();
        // One task for each sender in each chat and topic: a slow download holds up only the
        // messages of that sender, and the button presses go on.
        // A task lives until the polling stops, end idle ones if senders get many.
        let mut senders = std::collections::HashMap::new();
        let mut recent = std::collections::VecDeque::new();
        let mut album: Option<String> = None;
        loop {
            let result = tokio::select! {
                _ = stop.notified() => return,
                r = self.poll_with_backoff() => r,
            };
            match result {
                PollResult::Updates(updates) => {
                    if !updates.is_empty() {
                        self.learn_identity().await;
                    }
                    for update in updates {
                        if self.resolve_choice(&update).await {
                            continue;
                        }
                        let Some(parsed) = Self::parse_update(&update) else {
                            continue;
                        };
                        let edited = update.message.is_none();
                        let Some(msg) = update.message.or(update.edited_message) else {
                            // The press of a button that is no question card.
                            let text = parsed.text.clone().unwrap_or_default();
                            if !text.trim().is_empty()
                                && tx.send(gateway_message(&parsed, text)).await.is_err()
                            {
                                return;
                            }
                            continue;
                        };
                        // A live location comes as a new edit every few seconds.
                        if edited && msg.location.is_some() {
                            continue;
                        }
                        let content = (msg.chat.id, msg.message_id, parsed.text.clone());
                        if edited && recent.contains(&content) {
                            continue;
                        }
                        recent.push_back(content);
                        if recent.len() > RECENT_MESSAGES {
                            recent.pop_front();
                        }
                        // Only the first file of an album has the caption with the mention.
                        let of_album = msg.media_group_id.is_some() && msg.media_group_id == album;
                        if !of_album && !self.is_for_bot(&msg) {
                            continue;
                        }
                        if msg.media_group_id.is_some() {
                            album = msg.media_group_id.clone();
                        }

                        let sender = senders
                            .entry((parsed.chat_id, parsed.topic_id, parsed.user_id))
                            .or_insert_with(|| {
                                let (sender, inbox) = tokio::sync::mpsc::unbounded_channel();
                                tokio::spawn(self.clone().forward_in_order(inbox, tx.clone()));
                                sender
                            });
                        if sender.send(msg).is_err() {
                            // The task ends before the polling only when the gateway is gone.
                            return;
                        }
                    }
                }
                PollResult::Backoff { .. } => {
                    tokio::select! {
                        _ = stop.notified() => return,
                        _ = self.sleep_backoff() => {}
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Sending messages
    // -----------------------------------------------------------------------

    /// Send a text message, splitting into multiple messages if it exceeds
    /// the 4096 character limit. `parse_mode`: see [`TextMode`].
    pub async fn send_text(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
        reply_to_message_id: Option<i64>,
    ) -> Result<Vec<i64>, GatewayError> {
        let extras = SendExtras {
            reply_to_message_id,
            ..Default::default()
        };
        self.send_text_inner(chat_id, text, parse_mode, extras)
            .await
    }

    /// Send a text message with an inline keyboard attached.
    pub async fn send_text_with_keyboard(
        &self,
        chat_id: &str,
        text: &str,
        keyboard: InlineKeyboardMarkup,
        parse_mode: Option<ParseMode>,
        reply_to_message_id: Option<i64>,
        message_thread_id: Option<i64>,
    ) -> Result<Vec<i64>, GatewayError> {
        let extras = SendExtras {
            reply_to_message_id,
            keyboard: Some(keyboard),
            message_thread_id,
            ..Default::default()
        };
        self.send_text_inner(chat_id, text, parse_mode, extras)
            .await
    }

    /// A reply target that is gone is dropped. A topic that is gone falls back to the root of a
    /// group; in a private chat it is an error.
    async fn send_text_inner(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
        extras: SendExtras,
    ) -> Result<Vec<i64>, GatewayError> {
        // The parts of two long texts do not mix in one chat.
        let turn = self
            .send_turns
            .lock()
            .unwrap()
            .entry(chat_id.to_string())
            .or_default()
            .clone();
        let _turn = turn.lock().await;

        let (chat_id, topic) = send_target(chat_id);
        let mut message_thread_id = extras
            .message_thread_id
            .filter(|thread| *thread != GENERAL_TOPIC_ID)
            .or(topic);
        let mode = self.text_mode(parse_mode);
        let chunks = match mode {
            // Cut the source, not the HTML: each part is rendered as a whole document.
            TextMode::Markdown => split_markdown(text, MAX_MESSAGE_LENGTH),
            TextMode::Html | TextMode::Plain => split_message(text, MAX_MESSAGE_LENGTH),
        };
        let mut message_ids = Vec::new();

        for (i, chunk) in chunks.iter().enumerate() {
            let mut body = serde_json::json!({ "chat_id": chat_id });
            mode.set_text(&mut body, chunk);

            if let Some(thread_id) = message_thread_id {
                body["message_thread_id"] = serde_json::Value::Number(thread_id.into());
            }

            // Only reply to the original message for the first chunk.
            if i == 0 {
                if let Some(reply_id) = extras.reply_to_message_id {
                    body["reply_to_message_id"] = serde_json::Value::Number(reply_id.into());
                }
            }
            if extras.muted {
                body["disable_notification"] = serde_json::Value::Bool(true);
            }

            // Attach keyboard only to the last chunk.
            if i == chunks.len() - 1 {
                if let Some(ref kb) = extras.keyboard {
                    body["reply_markup"] =
                        serde_json::to_value(kb).unwrap_or(serde_json::Value::Null);
                }
            }

            let url = format!("{}/sendMessage", self.api_base);
            // `chunk` is the text of the send whether the parse mode was refused or not. Each
            // round after the first has one field less in the body.
            let resp: TelegramResponse<SentMessage> = loop {
                let error = match self.post_text(&url, &mut body, chunk, extras.live).await {
                    Ok((resp, _)) => break resp,
                    Err(e) => e,
                };
                let GatewayError::SendFailed(reason) = &error else {
                    return Err(error);
                };
                let Some(field) = stale_target(&body, reason) else {
                    return Err(error);
                };
                if let Some(topic) = message_thread_id.filter(|_| field == "message_thread_id") {
                    if !chat_id.starts_with('-') {
                        return Err(topic_is_gone(topic, reason));
                    }
                    message_thread_id = None;
                }
                warn!(chat_id, field, error = %error, "the target is gone, sending without it");
                if let Some(fields) = body.as_object_mut() {
                    fields.remove(field);
                }
            };

            if let Some(msg) = resp.result {
                log_text("sendMessage", chat_id, msg.message_id, chunk);
                message_ids.push(msg.message_id);
            }
        }

        Ok(message_ids)
    }

    /// Edit an existing message's text. A text of more than one message is cut to one message.
    /// The Bot API counts the limit on the text that the chat shows, so a Markdown source that
    /// shows less than the limit goes whole (`**ab** ` is seven characters and shows three);
    /// otherwise the source is cut before the rendering.
    pub async fn edit_text(
        &self,
        chat_id: &str,
        message_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.edit_text_inner(chat_id, message_id, text, parse_mode, false)
            .await
    }

    /// `edit_text`; `live`: see `SendOptions::live`.
    async fn edit_text_inner(
        &self,
        chat_id: &str,
        message_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
        live: bool,
    ) -> Result<(), GatewayError> {
        let (chat_id, _) = split_chat_id(chat_id);
        let mode = self.text_mode(parse_mode);
        let cut = truncate_utf16(text, MAX_MESSAGE_LENGTH);
        let source = if mode == TextMode::Markdown
            && cut.len() < text.len()
            && visible_len(&markdown_to_html(text)) <= MAX_MESSAGE_LENGTH
        {
            text
        } else {
            cut
        };
        if source.len() < text.len() {
            warn!(
                units = utf16_len(text),
                limit = MAX_MESSAGE_LENGTH,
                "Telegram edit text is longer than one message and was cut"
            );
        }
        let message_id = message_id.parse::<i64>().unwrap_or(0);
        let mut body = serde_json::json!({
            "chat_id": chat_id,
            "message_id": message_id,
        });
        mode.set_text(&mut body, source);

        let url = format!("{}/editMessageText", self.api_base);
        let (_resp, went_plain): (TelegramResponse<serde_json::Value>, bool) =
            self.post_text(&url, &mut body, cut, live).await?;
        // The plain text is the cut one: the line tells what reached the chat, not the source.
        let sent = if went_plain { cut } else { source };
        log_text("editMessageText", chat_id, message_id, sent);
        Ok(())
    }

    /// Answer a callback query (acknowledges the button press to the user).
    pub async fn answer_callback_query(
        &self,
        callback_query_id: &str,
        text: Option<&str>,
        show_alert: bool,
    ) -> Result<(), GatewayError> {
        let mut body = serde_json::json!({
            "callback_query_id": callback_query_id,
            "show_alert": show_alert,
        });

        if let Some(t) = text {
            body["text"] = serde_json::Value::String(t.to_string());
        }

        let url = format!("{}/answerCallbackQuery", self.api_base);
        let _resp: TelegramResponse<bool> = self.post_json(&url, &body).await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // File operations
    // -----------------------------------------------------------------------

    /// Send a document file.
    pub async fn send_document(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<i64, GatewayError> {
        self.send_multipart(chat_id, file_path, caption, "sendDocument", "document")
            .await
    }

    /// Send a photo file.
    pub async fn send_photo(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<i64, GatewayError> {
        self.send_multipart(chat_id, file_path, caption, "sendPhoto", "photo")
            .await
    }

    /// Send an audio file.
    pub async fn send_audio(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<i64, GatewayError> {
        self.send_multipart(chat_id, file_path, caption, "sendAudio", "audio")
            .await
    }

    /// Send a video file.
    pub async fn send_video(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<i64, GatewayError> {
        self.send_multipart(chat_id, file_path, caption, "sendVideo", "video")
            .await
    }

    /// Send a voice message (OGG Opus).
    pub async fn send_voice(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<i64, GatewayError> {
        self.send_multipart(chat_id, file_path, caption, "sendVoice", "voice")
            .await
    }

    /// Send an animation (GIF / MPEG4).
    pub async fn send_animation(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<i64, GatewayError> {
        self.send_multipart(chat_id, file_path, caption, "sendAnimation", "animation")
            .await
    }

    /// Send a sticker by file path.
    pub async fn send_sticker(&self, chat_id: &str, file_path: &str) -> Result<i64, GatewayError> {
        self.send_multipart(chat_id, file_path, None, "sendSticker", "sticker")
            .await
    }

    /// Send a sticker by its `file_id` (already on Telegram servers).
    pub async fn send_sticker_by_id(
        &self,
        chat_id: &str,
        sticker_file_id: &str,
    ) -> Result<i64, GatewayError> {
        let (chat_id, thread_id) = send_target(chat_id);
        let mut body = serde_json::json!({
            "chat_id": chat_id,
            "sticker": sticker_file_id,
        });
        if let Some(thread_id) = thread_id {
            body["message_thread_id"] = serde_json::Value::Number(thread_id.into());
        }

        let url = format!("{}/sendSticker", self.api_base);
        let resp: TelegramResponse<SentMessage> = self.post_json(&url, &body).await?;

        resp.result.map(|m| m.message_id).ok_or_else(|| {
            GatewayError::SendFailed(
                resp.description
                    .unwrap_or_else(|| "sendSticker failed".into()),
            )
        })
    }

    /// Shared multipart upload for all media-sending endpoints.
    async fn send_multipart(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
        method: &str,
        field_name: &str,
    ) -> Result<i64, GatewayError> {
        let url = format!("{}/{}", self.api_base, method);
        let (chat_id, thread_id) = send_target(chat_id);

        let file_bytes = tokio::fs::read(file_path).await.map_err(|e| {
            GatewayError::SendFailed(format!("Failed to read file {}: {}", file_path, e))
        })?;

        let file_name = std::path::Path::new(file_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();

        // A form is consumed by its request: each attempt gets a new one.
        let notice = self.flood_wait_notice.as_ref();
        let resp = Self::post_waiting_out_floods(method, chat_id, notice, false, || {
            let part =
                reqwest::multipart::Part::bytes(file_bytes.clone()).file_name(file_name.clone());
            let mut form = reqwest::multipart::Form::new()
                .text("chat_id", chat_id.to_string())
                .part(field_name.to_string(), part);
            if let Some(thread_id) = thread_id {
                form = form.text("message_thread_id", thread_id.to_string());
            }
            if let Some(cap) = caption {
                form = form.text("caption", cap.to_string());
            }
            self.client.post(&url).multipart(form)
        })
        .await?;

        let result: TelegramResponse<SentMessage> = resp.json().await.map_err(|e| {
            GatewayError::SendFailed(format!(
                "Failed to parse {} response: {}",
                method,
                e.without_url()
            ))
        })?;

        result.result.map(|m| m.message_id).ok_or_else(|| {
            GatewayError::SendFailed(
                result
                    .description
                    .unwrap_or_else(|| format!("{} failed", method)),
            )
        })
    }

    /// Two to ten pictures as one album (`sendMediaGroup`): the ids of its messages.
    /// `Ok(None)` when Telegram did not take it, so that the caller sends them one by one. An
    /// error means the request may have arrived: it is never sent again (Python
    /// `telegram_album.py`).
    async fn send_album(
        &self,
        chat_id: &str,
        file_paths: &[&String],
        caption: Option<&str>,
    ) -> Result<Option<Vec<i64>>, GatewayError> {
        let url = format!("{}/sendMediaGroup", self.api_base);
        let (chat_id, thread_id) = send_target(chat_id);
        let mut media = Vec::new();
        let mut files = Vec::new();
        for (number, path) in file_paths.iter().enumerate() {
            let bytes = tokio::fs::read(path).await.map_err(|e| {
                GatewayError::SendFailed(format!("Failed to read file {path}: {e}"))
            })?;
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".to_string());
            let mut item =
                serde_json::json!({"type": "photo", "media": format!("attach://f{number}")});
            if let Some(caption) = caption.filter(|_| number == 0) {
                item["caption"] = caption.into();
            }
            media.push(item);
            files.push((format!("f{number}"), name, bytes));
        }
        let media = serde_json::Value::Array(media).to_string();

        let notice = self.flood_wait_notice.as_ref();
        let sent = Self::post_waiting_out_floods("sendMediaGroup", chat_id, notice, false, || {
            let mut form = reqwest::multipart::Form::new()
                .text("chat_id", chat_id.to_string())
                .text("media", media.clone());
            if let Some(thread_id) = thread_id {
                form = form.text("message_thread_id", thread_id.to_string());
            }
            for (field, name, bytes) in &files {
                let part = reqwest::multipart::Part::bytes(bytes.clone()).file_name(name.clone());
                form = form.part(field.clone(), part);
            }
            self.client.post(&url).multipart(form)
        })
        .await;
        let resp = match sent {
            Ok(resp) => resp,
            // The connection failed or the flood limit held: the album is not in the chat.
            Err(GatewayError::ConnectionFailed(e)) => {
                warn!("Telegram album not sent, sending photo by photo: {e}");
                return Ok(None);
            }
            Err(e) if e.to_string().contains("retry_after=") => {
                warn!("Telegram album not sent, sending photo by photo: {e}");
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let result: TelegramResponse<serde_json::Value> = resp.json().await.map_err(|e| {
            GatewayError::SendFailed(format!(
                "Failed to parse sendMediaGroup response: {}",
                e.without_url()
            ))
        })?;
        let Some(messages) = result.result else {
            let why = result.description.unwrap_or_default();
            warn!("Telegram refused the album, sending photo by photo: {why}");
            return Ok(None);
        };
        let ids = messages.as_array().into_iter().flatten();
        Ok(Some(
            ids.filter_map(|message| message["message_id"].as_i64())
                .collect(),
        ))
    }

    // -----------------------------------------------------------------------
    // Receiving messages (long polling)
    // -----------------------------------------------------------------------

    /// Fetch updates from Telegram using long polling.
    pub async fn get_updates(&self) -> Result<Vec<Update>, GatewayError> {
        let offset = self.poll_offset.load(Ordering::SeqCst);
        let url = format!("{}/getUpdates", self.api_base);
        // Offset -1 gives only the newest waiting update; the next request confirms it and
        // all before it.
        let skip = self.skip_waiting.load(Ordering::SeqCst);

        let body = serde_json::json!({
            "offset": if skip { -1 } else { offset },
            "timeout": if skip { 0 } else { self.config.poll_timeout },
            "allowed_updates": ["message", "edited_message", "callback_query"],
        });

        let resp: TelegramResponse<Vec<Update>> = self.post_json(&url, &body).await?;

        if let Some(updates) = resp.result {
            if let Some(last) = updates.last() {
                self.poll_offset.store(last.update_id + 1, Ordering::SeqCst);
            }
            if skip {
                self.skip_waiting.store(false, Ordering::SeqCst);
                info!(
                    dropped = !updates.is_empty(),
                    "the bot started: Telegram messages that came before the start get no answer"
                );
                return Ok(Vec::new());
            }
            Ok(updates)
        } else {
            Ok(Vec::new())
        }
    }

    /// Fetch updates with exponential backoff on failures.
    ///
    /// On success the backoff resets to zero. On failure the delay doubles
    /// each time (1 s → 2 s → 4 s … capped at 60 s). The caller can inspect
    /// `PollResult::Backoff` and decide whether to sleep or abort.
    pub async fn poll_with_backoff(&self) -> PollResult {
        match self.get_updates().await {
            Ok(updates) => {
                self.backoff_ms.store(0, Ordering::SeqCst);
                self.consecutive_errors.store(0, Ordering::SeqCst);
                self.poll_conflicts.store(0, Ordering::SeqCst);
                PollResult::Updates(updates)
            }
            Err(e) if is_poll_conflict(&e) => {
                let count = self.poll_conflicts.fetch_add(1, Ordering::SeqCst) + 1;
                let next = conflict_delay_ms(count);
                self.backoff_ms.store(next, Ordering::SeqCst);
                self.consecutive_errors.fetch_add(1, Ordering::SeqCst);
                error!(
                    conflicts = count,
                    backoff_ms = next,
                    "another process or a webhook reads this Telegram bot, messages can get lost \
                     or answered twice: {}",
                    e
                );
                // A webhook of an earlier setup never goes away by itself. The queue stays.
                if e.to_string().contains("webhook") {
                    let url = format!("{}/deleteWebhook", self.api_base);
                    let body = serde_json::json!({ "drop_pending_updates": false });
                    match self.post_json::<serde_json::Value>(&url, &body).await {
                        Ok(_) => info!("removed the webhook of the Telegram bot"),
                        Err(e) => warn!("cannot remove the webhook of the Telegram bot: {}", e),
                    }
                }

                PollResult::Backoff {
                    error: e,
                    delay_ms: next,
                }
            }
            Err(e) => {
                let prev = self.backoff_ms.load(Ordering::SeqCst);
                let next = if prev == 0 {
                    INITIAL_BACKOFF_MS
                } else {
                    (prev * 2).min(MAX_BACKOFF_MS)
                };
                self.backoff_ms.store(next, Ordering::SeqCst);

                let err_count = self.consecutive_errors.fetch_add(1, Ordering::SeqCst) + 1;
                warn!(
                    consecutive_errors = err_count,
                    backoff_ms = next,
                    "Telegram poll failed: {}",
                    e
                );

                PollResult::Backoff {
                    error: e,
                    delay_ms: next,
                }
            }
        }
    }

    /// Convenience: sleep for the backoff delay. Should be called after
    /// receiving `PollResult::Backoff`.
    pub async fn sleep_backoff(&self) {
        let ms = self.backoff_ms.load(Ordering::SeqCst);
        if ms > 0 {
            tokio::time::sleep(tokio::time::Duration::from_millis(ms)).await;
        }
    }

    /// Return the current consecutive error count.
    pub fn consecutive_error_count(&self) -> u64 {
        self.consecutive_errors.load(Ordering::SeqCst)
    }

    // -----------------------------------------------------------------------
    // Update parsing
    // -----------------------------------------------------------------------

    /// Parse a Telegram Update into an IncomingMessage.
    ///
    /// Handles both regular messages and callback queries.
    pub fn parse_update(update: &Update) -> Option<IncomingMessage> {
        if let Some(ref cq) = update.callback_query {
            return Self::parse_callback_query(cq);
        }

        let msg = update.message.as_ref().or(update.edited_message.as_ref())?;
        Self::parse_telegram_message(msg, None)
    }

    /// Parse a regular `TelegramMessage` into `IncomingMessage`.
    fn parse_telegram_message(
        msg: &TelegramMessage,
        callback: Option<(&str, &str)>,
    ) -> Option<IncomingMessage> {
        let text = msg.text.clone().or_else(|| msg.caption.clone());
        let user_id = msg.from.as_ref().map(|u| u.id);
        let username = msg.from.as_ref().and_then(|u| u.username.clone());

        let is_voice = msg.voice.is_some();
        let voice_file_id = msg.voice.as_ref().map(|v| v.file_id.clone());

        let is_photo = msg.photo.is_some();
        let photo_file_id = msg
            .photo
            .as_ref()
            .and_then(|photos| photos.last().map(|p| p.file_id.clone()));

        let is_sticker = msg.sticker.is_some();
        let sticker_file_id = msg.sticker.as_ref().map(|s| s.file_id.clone());

        let reply_to_message_id = msg.reply_to_message.as_ref().map(|r| r.message_id);

        let chat_type = ChatKind::from_str(&msg.chat.chat_type);
        let is_group = chat_type.is_group_like();

        let (cb_id, cb_data) = match callback {
            Some((id, data)) => (Some(id.to_string()), Some(data.to_string())),
            None => (None, None),
        };

        Some(IncomingMessage {
            chat_id: msg.chat.id,
            user_id,
            username,
            text,
            message_id: msg.message_id,
            is_voice,
            is_photo,
            is_sticker,
            voice_file_id,
            photo_file_id,
            sticker_file_id,
            reply_to_message_id,
            message_thread_id: msg.message_thread_id,
            topic_id: topic_of(msg),
            chat_type,
            is_group,
            callback_query_id: cb_id,
            callback_data: cb_data,
        })
    }

    /// Parse a `CallbackQuery` into an `IncomingMessage`.
    fn parse_callback_query(cq: &CallbackQuery) -> Option<IncomingMessage> {
        let msg = cq.message.as_ref();
        let chat_id = msg.map(|m| m.chat.id).unwrap_or(0);
        let message_id = msg.map(|m| m.message_id).unwrap_or(0);

        let chat_type = msg
            .map(|m| ChatKind::from_str(&m.chat.chat_type))
            .unwrap_or(ChatKind::Private);
        let is_group = chat_type.is_group_like();

        Some(IncomingMessage {
            chat_id,
            user_id: Some(cq.from.id),
            username: cq.from.username.clone(),
            text: cq.data.clone(),
            message_id,
            is_voice: false,
            is_photo: false,
            is_sticker: false,
            voice_file_id: None,
            photo_file_id: None,
            sticker_file_id: None,
            reply_to_message_id: None,
            message_thread_id: msg.and_then(|m| m.message_thread_id),
            topic_id: msg.and_then(topic_of),
            chat_type,
            is_group,
            callback_query_id: Some(cq.id.clone()),
            callback_data: cq.data.clone(),
        })
    }

    // -----------------------------------------------------------------------
    // File downloads
    // -----------------------------------------------------------------------

    /// Download a file from Telegram by file_id.
    /// Returns the URL from which the file can be downloaded.
    pub async fn get_file_url(&self, file_id: &str) -> Result<String, GatewayError> {
        let url = format!("{}/getFile", self.api_base);
        let body = serde_json::json!({ "file_id": file_id });

        let resp: TelegramResponse<TelegramFile> = self.post_json(&url, &body).await?;

        let file = resp.result.ok_or_else(|| {
            GatewayError::ConnectionFailed(
                resp.description.unwrap_or_else(|| "getFile failed".into()),
            )
        })?;

        let file_path = file
            .file_path
            .ok_or_else(|| GatewayError::ConnectionFailed("File path not available".into()))?;

        // `<root>/bot<token>` is the base of the methods, `<root>/file/bot<token>` of the files.
        let (root, token) = self.api_base.rsplit_once("/bot").ok_or_else(|| {
            GatewayError::Platform("the Bot API address has no /bot<token> part".into())
        })?;
        Ok(format!("{root}/file/bot{token}/{file_path}"))
    }

    // -----------------------------------------------------------------------
    // Group chat helpers
    // -----------------------------------------------------------------------

    /// Get information about a chat member (useful for admin checks).
    pub async fn get_chat_member(
        &self,
        chat_id: &str,
        user_id: i64,
    ) -> Result<ChatMember, GatewayError> {
        let url = format!("{}/getChatMember", self.api_base);
        let body = serde_json::json!({
            "chat_id": chat_id,
            "user_id": user_id,
        });

        let resp: TelegramResponse<ChatMember> = self.post_json(&url, &body).await?;

        resp.result.ok_or_else(|| {
            GatewayError::Platform(
                resp.description
                    .unwrap_or_else(|| "getChatMember failed".into()),
            )
        })
    }

    /// Check if a user is an admin or creator in a chat.
    pub async fn is_admin(&self, chat_id: &str, user_id: i64) -> Result<bool, GatewayError> {
        let member = self.get_chat_member(chat_id, user_id).await?;
        Ok(matches!(
            member.status.as_str(),
            "administrator" | "creator"
        ))
    }

    /// Check whether a text message mentions this bot (for group filtering).
    ///
    /// Returns `true` if the message contains `@bot_username` or if the name of the bot is not
    /// known (pass-through).
    pub fn is_mentioned_in(&self, text: &str) -> bool {
        self.bot_username()
            .is_none_or(|name| mention_pattern(name).is_match(text))
    }

    /// Strip the bot mention from text, returning the cleaned message.
    pub fn strip_mention(&self, text: &str) -> String {
        match self.bot_username() {
            Some(name) => mention_pattern(name)
                .replace_all(text, "$1")
                .trim()
                .to_string(),
            None => text.to_string(),
        }
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    /// POST JSON to a Telegram API endpoint and deserialize the response.
    ///
    /// Sends what `request` builds. An HTTP 429 is waited out for its `retry_after`
    /// seconds, `RATE_LIMIT_MAX_RETRIES` times at most and never longer than
    /// `MAX_FLOOD_WAIT_SECS` at once; `notice` is told before each wait.
    ///
    /// Every request is a `debug` line with the Bot API `method` and the `chat` (empty when the
    /// call has none): it shows which calls bring the 429. The URL holds the bot token and the
    /// text holds the message, so neither goes to the log.
    ///
    /// `SendFailed` says that Telegram did not act on the request; `ConnectionFailed`
    /// (here and for a 5xx) says that nobody knows.
    async fn post_waiting_out_floods(
        method: &str,
        chat: &str,
        notice: Option<&FloodWaitNotice>,
        live: bool,
        request: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, GatewayError> {
        let max_wait = if live {
            LIVE_FLOOD_WAIT_SECS
        } else {
            MAX_FLOOD_WAIT_SECS
        };
        let mut retries = 0u32;
        // A live request has no tries of its own: the next edit of the turn is its next try.
        let mut reconnects = CONNECT_RETRY_SECS.iter().filter(|_| !live);

        loop {
            debug!(method, chat, attempt = retries + 1, "Telegram API request");
            let resp = match request().send().await {
                Ok(resp) => resp,
                Err(e) => {
                    let never_left = e.is_connect();
                    // The URL of a Bot API call holds the bot token: drop it from the text.
                    let text = format!("Telegram API request failed: {}", e.without_url());
                    if !never_left {
                        return Err(GatewayError::ConnectionFailed(text));
                    }
                    let Some(wait) = reconnects.next() else {
                        return Err(GatewayError::SendFailed(text));
                    };
                    warn!(method, chat, retry_in_secs = wait, error = %text, "Telegram is not reachable");
                    tokio::time::sleep(tokio::time::Duration::from_secs(*wait)).await;
                    continue;
                }
            };

            if resp.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
                return Ok(resp);
            }
            let text = resp.text().await.unwrap_or_default();

            let retry_after = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("parameters")?.get("retry_after")?.as_u64())
                .unwrap_or(5);

            retries += 1;
            if retries > RATE_LIMIT_MAX_RETRIES || retry_after > max_wait {
                return Err(GatewayError::SendFailed(format!(
                    "Rate limited, attempt {retries} (retry_after={retry_after}s): {text}"
                )));
            }

            warn!(
                method,
                chat,
                retry_after_secs = retry_after,
                attempt = retries,
                "Telegram API rate limited, backing off"
            );
            if let Some(notice) = notice {
                notice(&FloodWait {
                    method,
                    retry_after_secs: retry_after,
                    attempt: retries,
                    max_attempts: RATE_LIMIT_MAX_RETRIES,
                });
            }
            tokio::time::sleep(tokio::time::Duration::from_secs(retry_after)).await;
        }
    }

    async fn post_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        body: &serde_json::Value,
    ) -> Result<TelegramResponse<T>, GatewayError> {
        self.post_json_live(url, body, false).await
    }

    /// `post_json`; `live`: see `post_waiting_out_floods`.
    async fn post_json_live<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        body: &serde_json::Value,
        live: bool,
    ) -> Result<TelegramResponse<T>, GatewayError> {
        let method = url.rsplit_once('/').map_or("", |(_, method)| method);
        let chat = log_chat(body);
        let notice = self.flood_wait_notice.as_ref();
        let resp = Self::post_waiting_out_floods(method, &chat, notice, live, || {
            self.client.post(url).json(body)
        })
        .await?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let text = format!("Telegram API returned HTTP {status}: {text}");
            return Err(if status.is_server_error() {
                GatewayError::ConnectionFailed(text)
            } else {
                GatewayError::SendFailed(text)
            });
        }

        resp.json::<TelegramResponse<T>>().await.map_err(|e| {
            GatewayError::ConnectionFailed(format!(
                "Failed to parse Telegram API response: {}",
                e.without_url()
            ))
        })
    }

    /// `post_json` for a body with text. A text that Telegram refuses with a parse mode (a stray
    /// `*` or a cut code block: "can't parse entities"; a rendered text over the limit or empty)
    /// goes again as `plain`, the source text, without the parse mode instead of being lost. The
    /// flag of the result is `true` when the text went as `plain`: the caller then knows which
    /// text reached the chat.
    async fn post_text<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        body: &mut serde_json::Value,
        plain: &str,
        live: bool,
    ) -> Result<(TelegramResponse<T>, bool), GatewayError> {
        const REFUSALS: [&str; 3] = [
            "can't parse entities",
            "message is too long",
            "message text is empty",
        ];
        match self.post_json_live(url, body, live).await {
            Err(GatewayError::SendFailed(reason))
                if body.get("parse_mode").is_some()
                    && REFUSALS.iter().any(|refusal| reason.contains(refusal)) =>
            {
                warn!("Telegram refused the parse mode, sending the text as plain text");
                if let Some(fields) = body.as_object_mut() {
                    fields.remove("parse_mode");
                }
                body["text"] = serde_json::Value::String(plain.to_string());
                Ok((self.post_json_live(url, body, live).await?, true))
            }
            other => Ok((other?, false)),
        }
    }

    /// Put the command menu in the three scopes on its own task, so that a slow or refused call
    /// holds nothing back. It goes once per adapter, whichever of `start()` and the polling asks
    /// first: `gateway start` runs the polling and never calls `start()`.
    fn spawn_command_menu(&self) {
        if self.menu_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let menu = telegram_menu_commands(&all_commands(), &extension_commands());
        let client = self.client.clone();
        let api_base = self.api_base.clone();
        tokio::spawn(async move {
            Self::register_command_menu(&client, &api_base, &menu).await;
        });
    }

    /// `setMyCommands` for every scope of the menu. A refused scope is a `warn` and the next scope
    /// still goes; the menu is no reason to stop the adapter.
    async fn register_command_menu(client: &Client, api_base: &str, menu: &[BotCommand]) {
        let url = format!("{api_base}/setMyCommands");
        for scope in MENU_SCOPES {
            let body = serde_json::json!({ "commands": menu, "scope": { "type": scope } });
            match Self::post_waiting_out_floods("setMyCommands", "", None, false, || {
                client.post(&url).json(&body)
            })
            .await
            {
                Ok(resp) if resp.status().is_success() => {
                    info!(scope, commands = menu.len(), "Telegram command menu set");
                }
                Ok(resp) => {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    warn!(
                        scope,
                        "Telegram command menu not set: HTTP {status}: {text}"
                    );
                }
                Err(e) => warn!(scope, error = %e, "Telegram command menu not set"),
            }
        }
    }

    /// True while the typing action of `chat` is paused after a transient failure.
    fn typing_paused(&self, chat: &str) -> bool {
        let mut paused = self.typing_cooldown.lock().unwrap();
        match paused.get(chat) {
            Some(until) if *until > tokio::time::Instant::now() => true,
            Some(_) => {
                paused.remove(chat);
                false
            }
            None => false,
        }
    }

    /// Pause the typing action of `chat` as the Python adapter does: for the time that
    /// the Bot API names, else 30 s, held to 1..=300 s.
    fn pause_typing(&self, chat: &str, retry_after: Option<u64>) {
        let secs = retry_after.unwrap_or(TYPING_COOLDOWN_SECS).clamp(1, 300);
        self.typing_cooldown.lock().unwrap().insert(
            chat.to_string(),
            tokio::time::Instant::now() + std::time::Duration::from_secs(secs),
        );
    }

    /// How a send shows its text: `Some(Markdown)` is the formatter (Markdown source rendered
    /// as Telegram HTML), `Some(Html)` is text that is HTML already, `Some(Plain)` is plain
    /// text; `None` follows the config (`parse_markdown`, else `parse_html`, else plain).
    fn text_mode(&self, parse_mode: Option<ParseMode>) -> TextMode {
        match parse_mode {
            Some(ParseMode::Markdown) => TextMode::Markdown,
            Some(ParseMode::Html) => TextMode::Html,
            Some(ParseMode::Plain) => TextMode::Plain,
            None if self.config.parse_markdown => TextMode::Markdown,
            None if self.config.parse_html => TextMode::Html,
            None => TextMode::Plain,
        }
    }

    /// Determine the appropriate send method for a file based on extension.
    fn media_method_for_extension(ext: &str) -> (&'static str, &'static str) {
        match ext {
            "jpg" | "jpeg" | "png" | "webp" => ("sendPhoto", "photo"),
            "gif" => ("sendAnimation", "animation"),
            "mp4" | "mov" | "avi" | "mkv" | "webm" => ("sendVideo", "video"),
            "mp3" | "flac" | "aac" | "m4a" | "wav" => ("sendAudio", "audio"),
            "ogg" | "oga" => ("sendVoice", "voice"),
            "webm_sticker" | "tgs" => ("sendSticker", "sticker"),
            _ => ("sendDocument", "document"),
        }
    }
}

#[async_trait]
impl PlatformAdapter for TelegramAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        info!(
            "Telegram adapter starting (token: {}...)",
            &self.config.token[..8.min(self.config.token.len())]
        );
        self.base.mark_running();
        self.spawn_command_menu();
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        info!("Telegram adapter stopping");
        self.base.mark_stopped();
        self.stop_signal.notify_one();
        Ok(())
    }

    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.send_text(chat_id, text, parse_mode, None).await?;
        Ok(())
    }

    async fn ask_choice(
        &self,
        chat_id: &str,
        question: &ChoiceQuestion,
        cancel: &CancellationToken,
    ) -> ChoiceAnswer {
        /// How the wait for the answer ended.
        enum Ended {
            Chosen(String),
            TimedOut,
            Cancelled,
        }

        let id = uuid::Uuid::new_v4().simple().to_string();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let _card = OpenCard::open(self, id.clone(), split_chat_id(chat_id).0, tx);
        let keyboard = InlineKeyboardMarkup {
            inline_keyboard: vec![question
                .options
                .iter()
                .map(|option| InlineKeyboardButton {
                    text: option.label.clone(),
                    callback_data: Some(format!("ch:{id}:{}", option.value)),
                    url: None,
                })
                .collect()],
        };
        // The texts of a card are Markdown source whatever the config says about the
        // answers of the model. A long card is split: the buttons are on the last part.
        let card = ParseMode::Markdown;
        let sent = self
            .send_text_with_keyboard(
                chat_id,
                &question.text,
                keyboard,
                Some(card.clone()),
                None,
                None,
            )
            .await;
        let message_id = match sent {
            Ok(ids) => match ids.last() {
                Some(message_id) => message_id.to_string(),
                None => return ChoiceAnswer::Unavailable,
            },
            Err(e) => {
                warn!(error = %e, "could not send the question with buttons");
                return ChoiceAnswer::Unavailable;
            }
        };

        let ended = tokio::select! {
            biased;
            _ = cancel.cancelled() => Ended::Cancelled,
            // `&mut rx`: the receiver outlives the time limit, so that a press that took the
            // question out of the table just before it can still be read below.
            waited = tokio::time::timeout(question.timeout, &mut rx) => match waited {
                Ok(Ok(value)) => Ended::Chosen(value),
                Ok(Err(_)) => Ended::Cancelled,
                Err(_) => Ended::TimedOut,
            },
        };
        // A press from now on finds a closed card.
        self.pending_choices.lock().unwrap().remove(&id);
        // A press that came in the last moment before the time limit has sent its value by now
        // (it sends under the lock of the table): that value wins over the time.
        let ended = match ended {
            Ended::TimedOut => rx.try_recv().map_or(Ended::TimedOut, Ended::Chosen),
            other => other,
        };

        let (answer, end_text) = match ended {
            Ended::Chosen(value) => {
                let done = question
                    .options
                    .iter()
                    .find(|option| option.value == value)
                    .map_or(question.text.as_str(), |option| option.done.as_str());
                (ChoiceAnswer::Chosen(value), done)
            }
            Ended::TimedOut => (ChoiceAnswer::TimedOut, question.timed_out.as_str()),
            Ended::Cancelled => {
                let closed = question.closed_as.get().unwrap_or(&question.cancelled);
                (ChoiceAnswer::Cancelled, closed.as_str())
            }
        };
        // An edit without `reply_markup` takes the buttons away.
        if let Err(e) = self
            .edit_text(chat_id, &message_id, end_text, Some(card.clone()))
            .await
        {
            warn!(error = %e, "could not close the question with buttons");
            // Nobody pressed anything: the user has to learn that the time is over.
            if answer == ChoiceAnswer::TimedOut {
                if let Err(e) = self.send_text(chat_id, end_text, Some(card), None).await {
                    warn!(error = %e, "could not tell that the question timed out");
                }
            }
        }
        answer
    }

    async fn send_message_with_id(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<Option<String>, GatewayError> {
        let ids = self.send_text(chat_id, text, parse_mode, None).await?;
        Ok(ids.first().map(|id| id.to_string()))
    }

    async fn send_message_parts(
        &self,
        chat_id: &str,
        text: &str,
    ) -> Result<Vec<String>, GatewayError> {
        let ids = self.send_text(chat_id, text, None, None).await?;
        Ok(ids.iter().map(i64::to_string).collect())
    }

    async fn send_with_options(
        &self,
        chat_id: &str,
        text: &str,
        options: SendOptions<'_>,
    ) -> Result<Option<String>, GatewayError> {
        let extras = SendExtras {
            reply_to_message_id: options.reply_to.and_then(|id| id.parse().ok()),
            muted: options.muted,
            live: options.live,
            ..Default::default()
        };
        let ids = self.send_text_inner(chat_id, text, None, extras).await?;
        Ok(ids.first().map(|id| id.to_string()))
    }

    fn can_edit_sent(&self) -> bool {
        true
    }

    fn renders_markdown(&self) -> bool {
        self.config.parse_markdown
    }

    /// One `sendChatAction` request, never the retry path of `post_json`: the caller
    /// repeats it every 2 s, so a 429 must not sleep here. A transient failure (network,
    /// 429, 5xx) pauses the typing of the chat, as in the Python adapter.
    async fn send_typing(&self, chat_id: &str) -> Result<(), GatewayError> {
        let (chat, topic) = split_chat_id(chat_id);
        if self.typing_paused(chat) || self.open_cards.lock().unwrap().contains_key(chat) {
            return Ok(());
        }
        let mut body = serde_json::json!({"chat_id": chat, "action": "typing"});
        if let Some(thread_id) = topic {
            body["message_thread_id"] = serde_json::Value::Number(thread_id.into());
        }
        let url = format!("{}/sendChatAction", self.api_base);
        debug!(method = "sendChatAction", chat, "Telegram API request");
        let resp = match self.client.post(&url).json(&body).send().await {
            Ok(resp) => resp,
            Err(e) => {
                self.pause_typing(chat, None);
                // The URL of a Bot API call holds the bot token: drop it from the text.
                return Err(GatewayError::ConnectionFailed(format!(
                    "Telegram API request failed: {}",
                    e.without_url()
                )));
            }
        };
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            let retry_after = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("parameters")?.get("retry_after")?.as_u64());
            self.pause_typing(chat, retry_after);
        }
        Err(GatewayError::SendFailed(format!(
            "Telegram API returned HTTP {status}: {text}"
        )))
    }

    async fn create_topic(
        &self,
        chat_id: &str,
        name: &str,
    ) -> Result<Option<String>, GatewayError> {
        let (chat, _) = split_chat_id(chat_id);
        // A group has a negative id; its topics are the business of its admins.
        if chat.starts_with('-') {
            return Ok(None);
        }
        // The Bot API takes a name of 128 characters at most.
        let name: String = name.chars().take(128).collect();
        let url = format!("{}/createForumTopic", self.api_base);
        let body = serde_json::json!({"chat_id": chat, "name": name});
        let resp: TelegramResponse<serde_json::Value> = self.post_json(&url, &body).await?;
        let topic = resp.result.and_then(|t| t["message_thread_id"].as_i64());
        let topic = topic.ok_or_else(|| {
            GatewayError::SendFailed("createForumTopic gave no message_thread_id".into())
        })?;
        Ok(Some(format!("{chat}:{topic}")))
    }

    async fn edit_message(
        &self,
        chat_id: &str,
        message_id: &str,
        text: &str,
    ) -> Result<(), GatewayError> {
        self.edit_text_inner(chat_id, message_id, text, None, true)
            .await
    }

    async fn send_file(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        let ext = std::path::Path::new(file_path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        let (method, field) = Self::media_method_for_extension(&ext);
        self.send_multipart(chat_id, file_path, caption, method, field)
            .await?;
        Ok(())
    }

    /// Pictures go out as albums of up to ten, the other files (a GIF cannot join an
    /// album) one by one.
    async fn send_files(
        &self,
        chat_id: &str,
        file_paths: &[String],
        caption: Option<&str>,
    ) -> Result<Vec<String>, GatewayError> {
        let method_of = |path: &str| {
            let ext = std::path::Path::new(path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            Self::media_method_for_extension(&ext)
        };
        let (photos, others): (Vec<&String>, Vec<&String>) = file_paths
            .iter()
            .partition(|path| method_of(path).0 == "sendPhoto");
        let mut ids = Vec::new();
        let mut caption = caption;
        for group in photos.chunks(10) {
            let caption = caption.take();
            if group.len() > 1 {
                if let Some(album) = self.send_album(chat_id, group, caption).await? {
                    ids.extend(album);
                    continue;
                }
            }
            let mut caption = caption;
            for path in group {
                let (method, field) = method_of(path);
                let sent = self.send_multipart(chat_id, path, caption.take(), method, field);
                ids.push(sent.await?);
            }
        }
        for path in others {
            let (method, field) = method_of(path);
            let sent = self.send_multipart(chat_id, path, caption.take(), method, field);
            ids.push(sent.await?);
        }
        Ok(ids.iter().map(i64::to_string).collect())
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    fn platform_name(&self) -> &str {
        "telegram"
    }

    /// Delete the files of the chats that are older than `FILE_MAX_AGE_SECS`.
    async fn maintenance_prune(&self) {
        let dir = file_cache_dir();
        if !dir.is_dir() {
            return;
        }
        let cache = crate::media::MediaCache::new(&crate::media::MediaCacheConfig {
            cache_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        });
        let pruned = match cache {
            Ok(cache) => cache.cleanup_expired(FILE_MAX_AGE_SECS).await,
            Err(e) => Err(e),
        };
        match pruned {
            Ok(0) => {}
            Ok(count) => info!(count, "deleted old files of Telegram chats"),
            Err(e) => warn!("cannot delete old files of Telegram chats: {e}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Utility functions
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // split_message tests (original)
    // -----------------------------------------------------------------------

    #[test]
    fn split_message_short() {
        let chunks = split_message("hello", 4096);
        assert_eq!(chunks, vec!["hello"]);
    }

    #[test]
    fn split_message_exact_boundary() {
        let text = "a".repeat(4096);
        let chunks = split_message(&text, 4096);
        assert_eq!(chunks.len(), 1);
    }

    #[test]
    fn split_message_long() {
        let text = "a".repeat(5000);
        let chunks = split_message(&text, 4096);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), 4096);
        assert_eq!(chunks[1].len(), 904);
    }

    #[test]
    fn split_message_prefers_newline() {
        let mut text = "a".repeat(4000);
        text.push('\n');
        text.push_str(&"b".repeat(200));
        let chunks = split_message(&text, 4096);
        assert_eq!(chunks.len(), 2);
        assert!(chunks[0].ends_with('\n'));
    }

    // -----------------------------------------------------------------------
    // parse_update tests (original, updated for new fields)
    // -----------------------------------------------------------------------

    fn make_chat(id: i64, chat_type: &str) -> Chat {
        Chat {
            id,
            chat_type: chat_type.into(),
            title: None,
            username: None,
            is_forum: false,
        }
    }

    fn make_user(id: i64, username: Option<&str>) -> User {
        User {
            id,
            first_name: Some("Test".into()),
            username: username.map(|s| s.to_string()),
            is_bot: Some(false),
            has_topics_enabled: false,
        }
    }

    fn make_text_message(msg_id: i64, chat: Chat, user: User, text: &str) -> TelegramMessage {
        TelegramMessage {
            message_id: msg_id,
            chat,
            from: Some(user),
            text: Some(text.into()),
            voice: None,
            photo: None,
            caption: None,
            sticker: None,
            reply_to_message: None,
            message_thread_id: None,
            is_topic_message: false,
            ..Default::default()
        }
    }

    #[test]
    fn parse_update_text_message() {
        let update = Update {
            update_id: 1,
            message: Some(make_text_message(
                42,
                make_chat(100, "private"),
                make_user(200, Some("testuser")),
                "hello bot",
            )),
            callback_query: None,
            ..Default::default()
        };

        let incoming = TelegramAdapter::parse_update(&update).unwrap();
        assert_eq!(incoming.chat_id, 100);
        assert_eq!(incoming.user_id, Some(200));
        assert_eq!(incoming.text, Some("hello bot".into()));
        assert!(!incoming.is_voice);
        assert!(!incoming.is_photo);
        assert!(!incoming.is_sticker);
        assert!(!incoming.is_group);
        assert_eq!(incoming.chat_type, ChatKind::Private);
        assert!(incoming.callback_query_id.is_none());
    }

    #[test]
    fn parse_update_voice_message() {
        let update = Update {
            update_id: 2,
            message: Some(TelegramMessage {
                message_id: 43,
                chat: make_chat(100, "private"),
                from: Some(make_user(200, None)),
                text: None,
                voice: Some(Voice {
                    file_id: "voice123".into(),
                    file_unique_id: "unique123".into(),
                    duration: 5,
                }),
                photo: None,
                caption: None,
                sticker: None,
                reply_to_message: None,
                message_thread_id: None,
                is_topic_message: false,
                ..Default::default()
            }),
            callback_query: None,
            ..Default::default()
        };

        let incoming = TelegramAdapter::parse_update(&update).unwrap();
        assert!(incoming.is_voice);
        assert_eq!(incoming.voice_file_id, Some("voice123".into()));
    }

    #[test]
    fn parse_update_photo_message() {
        let update = Update {
            update_id: 3,
            message: Some(TelegramMessage {
                message_id: 44,
                chat: make_chat(100, "group"),
                from: Some(make_user(200, None)),
                text: None,
                voice: None,
                photo: Some(vec![
                    PhotoSize {
                        file_id: "small".into(),
                        file_unique_id: "s1".into(),
                        width: 90,
                        height: 90,
                    },
                    PhotoSize {
                        file_id: "large".into(),
                        file_unique_id: "s2".into(),
                        width: 800,
                        height: 600,
                    },
                ]),
                caption: Some("my photo".into()),
                sticker: None,
                reply_to_message: None,
                message_thread_id: None,
                is_topic_message: false,
                ..Default::default()
            }),
            callback_query: None,
            ..Default::default()
        };

        let incoming = TelegramAdapter::parse_update(&update).unwrap();
        assert!(incoming.is_photo);
        assert_eq!(incoming.photo_file_id, Some("large".into()));
        assert_eq!(incoming.text, Some("my photo".into()));
        assert!(incoming.is_group);
        assert_eq!(incoming.chat_type, ChatKind::Group);
    }

    #[test]
    fn parse_update_no_message() {
        let update = Update {
            update_id: 4,
            message: None,
            callback_query: None,
            ..Default::default()
        };
        assert!(TelegramAdapter::parse_update(&update).is_none());
    }

    // -----------------------------------------------------------------------
    // Sticker tests
    // -----------------------------------------------------------------------

    #[test]
    fn parse_update_sticker_message() {
        let update = Update {
            update_id: 10,
            message: Some(TelegramMessage {
                message_id: 100,
                chat: make_chat(300, "private"),
                from: Some(make_user(400, Some("stickeruser"))),
                text: None,
                voice: None,
                photo: None,
                caption: None,
                sticker: Some(Sticker {
                    file_id: "sticker_abc".into(),
                    file_unique_id: "su_abc".into(),
                    width: Some(512),
                    height: Some(512),
                    is_animated: Some(false),
                    is_video: Some(false),
                    emoji: Some("😀".into()),
                    set_name: Some("TestPack".into()),
                }),
                reply_to_message: None,
                message_thread_id: None,
                is_topic_message: false,
                ..Default::default()
            }),
            callback_query: None,
            ..Default::default()
        };

        let incoming = TelegramAdapter::parse_update(&update).unwrap();
        assert!(incoming.is_sticker);
        assert_eq!(incoming.sticker_file_id, Some("sticker_abc".into()));
        assert!(!incoming.is_voice);
        assert!(!incoming.is_photo);
    }

    // -----------------------------------------------------------------------
    // Callback query tests
    // -----------------------------------------------------------------------

    #[test]
    fn parse_update_callback_query() {
        let update = Update {
            update_id: 20,
            message: None,
            edited_message: None,
            callback_query: Some(CallbackQuery {
                id: "cq_123".into(),
                from: make_user(500, Some("cbuser")),
                message: Some(TelegramMessage {
                    message_id: 200,
                    chat: make_chat(600, "private"),
                    from: None,
                    text: Some("Original message".into()),
                    voice: None,
                    photo: None,
                    caption: None,
                    sticker: None,
                    reply_to_message: None,
                    message_thread_id: None,
                    is_topic_message: false,
                    ..Default::default()
                }),
                data: Some("btn_action_1".into()),
                chat_instance: Some("inst".into()),
            }),
        };

        let incoming = TelegramAdapter::parse_update(&update).unwrap();
        assert_eq!(incoming.callback_query_id, Some("cq_123".into()));
        assert_eq!(incoming.callback_data, Some("btn_action_1".into()));
        assert_eq!(incoming.user_id, Some(500));
        assert_eq!(incoming.chat_id, 600);
        assert_eq!(incoming.message_id, 200);
        assert_eq!(incoming.text, Some("btn_action_1".into()));
    }

    #[test]
    fn parse_update_callback_query_no_message() {
        let update = Update {
            update_id: 21,
            message: None,
            edited_message: None,
            callback_query: Some(CallbackQuery {
                id: "cq_456".into(),
                from: make_user(500, None),
                message: None,
                data: Some("data".into()),
                chat_instance: None,
            }),
        };

        let incoming = TelegramAdapter::parse_update(&update).unwrap();
        assert_eq!(incoming.callback_query_id, Some("cq_456".into()));
        assert_eq!(incoming.chat_id, 0);
        assert_eq!(incoming.message_id, 0);
    }

    // -----------------------------------------------------------------------
    // Reply-to and thread_id tests
    // -----------------------------------------------------------------------

    #[test]
    fn parse_update_with_reply_and_thread() {
        let reply_msg = TelegramMessage {
            message_id: 10,
            chat: make_chat(100, "supergroup"),
            from: Some(make_user(50, None)),
            text: Some("original".into()),
            voice: None,
            photo: None,
            caption: None,
            sticker: None,
            reply_to_message: None,
            message_thread_id: None,
            is_topic_message: false,
            ..Default::default()
        };

        let update = Update {
            update_id: 30,
            message: Some(TelegramMessage {
                message_id: 55,
                chat: make_chat(100, "supergroup"),
                from: Some(make_user(200, None)),
                text: Some("replying".into()),
                voice: None,
                photo: None,
                caption: None,
                sticker: None,
                reply_to_message: Some(Box::new(reply_msg)),
                message_thread_id: Some(999),
                is_topic_message: false,
                ..Default::default()
            }),
            callback_query: None,
            ..Default::default()
        };

        let incoming = TelegramAdapter::parse_update(&update).unwrap();
        assert_eq!(incoming.reply_to_message_id, Some(10));
        // The gateway gets the id of the answered message, and none for a plain message.
        let routed = gateway_message(&incoming, "replying".into());
        assert_eq!(routed.reply_to_message_id.as_deref(), Some("10"));
        let plain = IncomingMessage {
            reply_to_message_id: None,
            ..incoming.clone()
        };
        assert_eq!(
            gateway_message(&plain, String::new()).reply_to_message_id,
            None
        );
        assert_eq!(incoming.message_thread_id, Some(999));
        // The thread of a reply in a group without topics is no topic.
        assert_eq!(incoming.topic_id, None);
        assert!(incoming.is_group);
        assert_eq!(incoming.chat_type, ChatKind::Supergroup);
    }

    // -----------------------------------------------------------------------
    // Group chat / ChatKind tests
    // -----------------------------------------------------------------------

    #[test]
    fn chat_kind_from_str_variants() {
        assert_eq!(ChatKind::from_str("private"), ChatKind::Private);
        assert_eq!(ChatKind::from_str("group"), ChatKind::Group);
        assert_eq!(ChatKind::from_str("supergroup"), ChatKind::Supergroup);
        assert_eq!(ChatKind::from_str("channel"), ChatKind::Channel);
        assert_eq!(
            ChatKind::from_str("something"),
            ChatKind::Unknown("something".into())
        );
    }

    #[test]
    fn chat_kind_is_group_like() {
        assert!(!ChatKind::Private.is_group_like());
        assert!(ChatKind::Group.is_group_like());
        assert!(ChatKind::Supergroup.is_group_like());
        assert!(!ChatKind::Channel.is_group_like());
        assert!(!ChatKind::Unknown("x".into()).is_group_like());
    }

    #[test]
    fn parse_group_message_is_group_flag() {
        let update = Update {
            update_id: 40,
            message: Some(make_text_message(
                60,
                make_chat(700, "supergroup"),
                make_user(800, Some("groupuser")),
                "hello group",
            )),
            callback_query: None,
            ..Default::default()
        };

        let incoming = TelegramAdapter::parse_update(&update).unwrap();
        assert!(incoming.is_group);
        assert_eq!(incoming.chat_type, ChatKind::Supergroup);
    }

    // -----------------------------------------------------------------------
    // Inline keyboard serialization tests
    // -----------------------------------------------------------------------

    #[test]
    fn inline_keyboard_serialization() {
        let kb = InlineKeyboardMarkup {
            inline_keyboard: vec![
                vec![
                    InlineKeyboardButton {
                        text: "Option A".into(),
                        callback_data: Some("a".into()),
                        url: None,
                    },
                    InlineKeyboardButton {
                        text: "Option B".into(),
                        callback_data: Some("b".into()),
                        url: None,
                    },
                ],
                vec![InlineKeyboardButton {
                    text: "Visit".into(),
                    callback_data: None,
                    url: Some("https://example.com".into()),
                }],
            ],
        };

        let json = serde_json::to_value(&kb).unwrap();
        let rows = json["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].as_array().unwrap().len(), 2);
        assert_eq!(rows[0][0]["text"], "Option A");
        assert_eq!(rows[0][0]["callback_data"], "a");
        assert!(rows[0][0].get("url").is_none());
        assert_eq!(rows[1][0]["url"], "https://example.com");
        assert!(rows[1][0].get("callback_data").is_none());
    }

    #[test]
    fn inline_keyboard_deserialization() {
        let json = r#"{
            "inline_keyboard": [
                [{"text": "Go", "callback_data": "go"}],
                [{"text": "Link", "url": "https://x.com"}]
            ]
        }"#;
        let kb: InlineKeyboardMarkup = serde_json::from_str(json).unwrap();
        assert_eq!(kb.inline_keyboard.len(), 2);
        assert_eq!(kb.inline_keyboard[0][0].text, "Go");
        assert_eq!(kb.inline_keyboard[0][0].callback_data, Some("go".into()));
        assert_eq!(kb.inline_keyboard[1][0].url, Some("https://x.com".into()));
    }

    // -----------------------------------------------------------------------
    // Media method routing tests
    // -----------------------------------------------------------------------

    #[test]
    fn media_method_for_known_extensions() {
        assert_eq!(
            TelegramAdapter::media_method_for_extension("jpg"),
            ("sendPhoto", "photo")
        );
        assert_eq!(
            TelegramAdapter::media_method_for_extension("png"),
            ("sendPhoto", "photo")
        );
        assert_eq!(
            TelegramAdapter::media_method_for_extension("gif"),
            ("sendAnimation", "animation")
        );
        assert_eq!(
            TelegramAdapter::media_method_for_extension("mp4"),
            ("sendVideo", "video")
        );
        assert_eq!(
            TelegramAdapter::media_method_for_extension("mp3"),
            ("sendAudio", "audio")
        );
        assert_eq!(
            TelegramAdapter::media_method_for_extension("ogg"),
            ("sendVoice", "voice")
        );
        assert_eq!(
            TelegramAdapter::media_method_for_extension("pdf"),
            ("sendDocument", "document")
        );
        assert_eq!(
            TelegramAdapter::media_method_for_extension("zip"),
            ("sendDocument", "document")
        );
    }

    // -----------------------------------------------------------------------
    // Sticker type serde tests
    // -----------------------------------------------------------------------

    #[test]
    fn sticker_deserialization() {
        let json = r#"{
            "file_id": "stk_1",
            "file_unique_id": "stk_u1",
            "width": 512,
            "height": 512,
            "is_animated": true,
            "emoji": "🔥",
            "set_name": "HotPack"
        }"#;
        let sticker: Sticker = serde_json::from_str(json).unwrap();
        assert_eq!(sticker.file_id, "stk_1");
        assert_eq!(sticker.emoji, Some("🔥".into()));
        assert_eq!(sticker.is_animated, Some(true));
        assert_eq!(sticker.is_video, None);
    }

    #[test]
    fn sticker_deserialization_minimal() {
        let json = r#"{"file_id": "s1", "file_unique_id": "su1"}"#;
        let sticker: Sticker = serde_json::from_str(json).unwrap();
        assert_eq!(sticker.file_id, "s1");
        assert!(sticker.width.is_none());
        assert!(sticker.emoji.is_none());
    }

    // -----------------------------------------------------------------------
    // CallbackQuery serde tests
    // -----------------------------------------------------------------------

    #[test]
    fn callback_query_deserialization() {
        let json = r#"{
            "id": "cq_999",
            "from": {"id": 123, "first_name": "Alice", "is_bot": false},
            "data": "pressed_ok",
            "chat_instance": "ci"
        }"#;
        let cq: CallbackQuery = serde_json::from_str(json).unwrap();
        assert_eq!(cq.id, "cq_999");
        assert_eq!(cq.from.id, 123);
        assert_eq!(cq.data, Some("pressed_ok".into()));
        assert!(cq.message.is_none());
    }

    // -----------------------------------------------------------------------
    // Update deserialization with callback_query
    // -----------------------------------------------------------------------

    #[test]
    fn update_with_callback_query_deser() {
        let json = r#"{
            "update_id": 50,
            "callback_query": {
                "id": "cq_1",
                "from": {"id": 1, "first_name": "Bob"},
                "message": {
                    "message_id": 77,
                    "chat": {"id": 88, "type": "private"},
                    "text": "Pick one"
                },
                "data": "choice_a"
            }
        }"#;
        let update: Update = serde_json::from_str(json).unwrap();
        assert!(update.message.is_none());
        let cq = update.callback_query.as_ref().unwrap();
        assert_eq!(cq.id, "cq_1");
        assert_eq!(cq.data, Some("choice_a".into()));
        assert_eq!(cq.message.as_ref().unwrap().message_id, 77);
    }

    // -----------------------------------------------------------------------
    // TelegramResponse with parameters (rate limiting)
    // -----------------------------------------------------------------------

    #[test]
    fn telegram_response_rate_limit_params() {
        let json = r#"{
            "ok": false,
            "description": "Too Many Requests: retry after 5",
            "parameters": {"retry_after": 5}
        }"#;
        let resp: TelegramResponse<serde_json::Value> = serde_json::from_str(json).unwrap();
        assert!(!resp.ok);
        assert_eq!(resp.parameters.as_ref().unwrap().retry_after, Some(5));
    }

    #[test]
    fn telegram_response_no_params() {
        let json = r#"{"ok": true, "result": 42}"#;
        let resp: TelegramResponse<i32> = serde_json::from_str(json).unwrap();
        assert!(resp.ok);
        assert_eq!(resp.result, Some(42));
        assert!(resp.parameters.is_none());
    }

    // -----------------------------------------------------------------------
    // Chat deserialization with optional fields
    // -----------------------------------------------------------------------

    #[test]
    fn chat_with_title() {
        let json = r#"{"id": 1, "type": "supergroup", "title": "My Group", "username": "mygrp"}"#;
        let chat: Chat = serde_json::from_str(json).unwrap();
        assert_eq!(chat.id, 1);
        assert_eq!(chat.chat_type, "supergroup");
        assert_eq!(chat.title, Some("My Group".into()));
        assert_eq!(chat.username, Some("mygrp".into()));
    }

    // -----------------------------------------------------------------------
    // TelegramMessage with reply_to and sticker
    // -----------------------------------------------------------------------

    #[test]
    fn telegram_message_full_deser() {
        let json = r#"{
            "message_id": 10,
            "chat": {"id": 1, "type": "private"},
            "from": {"id": 2, "first_name": "X", "is_bot": false},
            "text": "hi",
            "message_thread_id": 42,
            "reply_to_message": {
                "message_id": 5,
                "chat": {"id": 1, "type": "private"},
                "text": "earlier"
            }
        }"#;
        let msg: TelegramMessage = serde_json::from_str(json).unwrap();
        assert_eq!(msg.message_id, 10);
        assert_eq!(msg.message_thread_id, Some(42));
        let reply = msg.reply_to_message.as_ref().unwrap();
        assert_eq!(reply.message_id, 5);
        assert_eq!(reply.text, Some("earlier".into()));
    }

    // -----------------------------------------------------------------------
    // Backoff state tests
    // -----------------------------------------------------------------------

    #[test]
    fn backoff_doubling_capped() {
        let vals: Vec<u64> = {
            let mut v = Vec::new();
            let mut current = 0u64;
            for _ in 0..10 {
                current = if current == 0 {
                    INITIAL_BACKOFF_MS
                } else {
                    (current * 2).min(MAX_BACKOFF_MS)
                };
                v.push(current);
            }
            v
        };

        assert_eq!(vals[0], 1_000);
        assert_eq!(vals[1], 2_000);
        assert_eq!(vals[2], 4_000);
        assert_eq!(vals[3], 8_000);
        assert_eq!(vals[4], 16_000);
        assert_eq!(vals[5], 32_000);
        assert_eq!(vals[6], 60_000);
        assert_eq!(vals[7], 60_000);
    }

    // -----------------------------------------------------------------------
    // Bot mention tests
    // -----------------------------------------------------------------------

    fn make_adapter_with_bot_username(username: Option<&str>) -> TelegramAdapter {
        let config = TelegramConfig {
            token: "fake_token_12345".into(),
            webhook_url: None,
            polling: true,
            proxy: AdapterProxyConfig::default(),
            parse_markdown: false,
            parse_html: false,
            poll_timeout: 30,
            bot_username: username.map(|s| s.to_string()),
        };
        TelegramAdapter::new(config).unwrap()
    }

    #[test]
    fn is_mentioned_with_username() {
        let adapter = make_adapter_with_bot_username(Some("mybot"));
        assert!(adapter.is_mentioned_in("Hello @mybot how are you?"));
        assert!(!adapter.is_mentioned_in("Hello @otherbot"));
        assert!(!adapter.is_mentioned_in("Hello world"));
    }

    #[test]
    fn is_mentioned_without_username_passthrough() {
        let adapter = make_adapter_with_bot_username(None);
        assert!(adapter.is_mentioned_in("anything"));
        assert!(adapter.is_mentioned_in(""));
    }

    #[test]
    fn strip_mention_removes_at_mention() {
        let adapter = make_adapter_with_bot_username(Some("mybot"));
        assert_eq!(adapter.strip_mention("@mybot do something"), "do something");
        assert_eq!(
            adapter.strip_mention("hey @mybot please help"),
            "hey  please help"
        );
    }

    #[test]
    fn strip_mention_no_username_passthrough() {
        let adapter = make_adapter_with_bot_username(None);
        assert_eq!(adapter.strip_mention("hello world"), "hello world");
    }

    // -----------------------------------------------------------------------
    // User with is_bot field
    // -----------------------------------------------------------------------

    #[test]
    fn user_is_bot_field() {
        let json = r#"{"id": 1, "first_name": "BotX", "is_bot": true}"#;
        let user: User = serde_json::from_str(json).unwrap();
        assert_eq!(user.is_bot, Some(true));
    }

    // -----------------------------------------------------------------------
    // ChatMember deserialization
    // -----------------------------------------------------------------------

    #[test]
    fn chat_member_deser() {
        let json = r#"{
            "status": "administrator",
            "user": {"id": 1, "first_name": "Admin"}
        }"#;
        let member: ChatMember = serde_json::from_str(json).unwrap();
        assert_eq!(member.status, "administrator");
        assert_eq!(member.user.id, 1);
    }

    // -----------------------------------------------------------------------
    // Config serde
    // -----------------------------------------------------------------------

    #[test]
    fn config_defaults() {
        let json = r#"{"token": "abc"}"#;
        let cfg: TelegramConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.token, "abc");
        assert!(cfg.polling);
        assert!(!cfg.parse_markdown);
        assert!(!cfg.parse_html);
        assert_eq!(cfg.poll_timeout, DEFAULT_POLL_TIMEOUT);
        assert!(cfg.bot_username.is_none());
    }

    #[test]
    fn config_with_bot_username() {
        let json = r#"{"token": "abc", "bot_username": "mybot"}"#;
        let cfg: TelegramConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.bot_username, Some("mybot".into()));
    }

    // -----------------------------------------------------------------------
    // Message splitting on UTF-8 boundaries
    // -----------------------------------------------------------------------

    fn assert_split_is_lossless(text: &str, max_len: usize) {
        let chunks = split_message(text, max_len);
        assert_eq!(chunks.concat(), text);
        assert!(chunks.iter().all(|c| !c.is_empty()));
        assert!(
            chunks
                .iter()
                .all(|c| crate::stream::utf16_len(c) <= max_len),
            "a chunk is longer than {max_len} UTF-16 units"
        );
    }

    #[test]
    fn split_message_does_not_cut_inside_an_emoji() {
        let text = format!("{}🙂{}", "a".repeat(4095), "b".repeat(50));
        assert_split_is_lossless(&text, MAX_MESSAGE_LENGTH);
    }

    #[test]
    fn split_message_does_not_cut_inside_cyrillic_text_without_line_breaks() {
        // Two bytes per letter and an odd limit: every cut lands inside a letter.
        let text = "ж".repeat(6000);
        assert_split_is_lossless(&text, 4095);
    }

    #[test]
    fn split_message_terminates_when_one_letter_is_wider_than_the_limit() {
        let chunks = split_message("🙂🙂", 3);
        assert_eq!(chunks.concat(), "🙂🙂");
    }

    // -----------------------------------------------------------------------
    // The bot token never reaches an error text
    // -----------------------------------------------------------------------

    const FAKE_TOKEN: &str = "123456:FAKE-token-for-tests";

    /// An adapter whose Bot API root has the token in its path and refuses connections.
    fn adapter_on_closed_port() -> TelegramAdapter {
        closed_port_adapter(false)
    }

    /// `adapter_on_closed_port`, with Markdown rendering on or off.
    fn closed_port_adapter(parse_markdown: bool) -> TelegramAdapter {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        TelegramAdapter::new(TelegramConfig {
            token: FAKE_TOKEN.into(),
            webhook_url: None,
            polling: false,
            proxy: Default::default(),
            parse_markdown,
            parse_html: false,
            poll_timeout: 1,
            bot_username: None,
        })
        .unwrap()
        .with_api_base(format!("http://127.0.0.1:{port}/bot{FAKE_TOKEN}"))
    }

    #[tokio::test]
    async fn json_request_error_does_not_hold_the_token() {
        let err = adapter_on_closed_port()
            .send_message("42", "hi", None)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("Telegram API request failed"), "{err}");
        assert!(!err.contains(FAKE_TOKEN), "{err}");
    }

    #[tokio::test]
    async fn multipart_request_error_does_not_hold_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "payload").unwrap();
        let err = adapter_on_closed_port()
            .send_file("42", file.to_str().unwrap(), None)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("failed"), "{err}");
        assert!(!err.contains(FAKE_TOKEN), "{err}");
    }

    // -----------------------------------------------------------------------
    // Flood control, and which failures say that nothing was delivered
    // -----------------------------------------------------------------------

    fn too_many_requests(retry_after: u64) -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(429).set_body_json(serde_json::json!({
            "ok": false,
            "error_code": 429,
            "description": "Too Many Requests",
            "parameters": { "retry_after": retry_after },
        }))
    }

    fn adapter_for(server: &wiremock::MockServer) -> TelegramAdapter {
        adapter_on_closed_port().with_api_base(format!("{}/bot{FAKE_TOKEN}", server.uri()))
    }

    #[tokio::test]
    async fn a_file_refused_for_flooding_is_sent_after_the_wait() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(too_many_requests(1))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "result": { "message_id": 7, "date": 1, "chat": { "id": 42, "type": "private" } },
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "payload").unwrap();

        adapter_for(&server)
            .send_file("42", file.to_str().unwrap(), Some("here"))
            .await
            .expect("the file is delivered");

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert!(String::from_utf8_lossy(&requests[1].body).contains("payload"));
    }

    #[tokio::test]
    async fn a_wait_over_the_ceiling_fails_at_once() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(too_many_requests(100_000))
            .mount(&server)
            .await;

        let adapter = adapter_for(&server);
        let sent = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            adapter.send_message("42", "hi", None),
        )
        .await;

        assert!(
            matches!(sent, Ok(Err(GatewayError::SendFailed(_)))),
            "{sent:?}"
        );
    }

    /// Events of the `hermes_gateway` target as `message field=value ...` lines, from every
    /// thread of the test binary: the tests run in parallel, so a subscriber of one thread
    /// loses events (a callsite that another thread hit first stays cached as "off"). A test
    /// picks its lines by a chat id that no other test uses. `tracing-subscriber` is no
    /// dependency of this crate.
    static EVENT_LINES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    struct EventLines;

    struct EventFields(String);

    impl tracing::field::Visit for EventFields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0 = format!("{value:?} {}", self.0);
            } else {
                self.0.push_str(&format!("{}={value:?} ", field.name()));
            }
        }
    }

    impl tracing::Subscriber for EventLines {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            metadata.target().starts_with("hermes_gateway")
                && *metadata.level() <= tracing::Level::DEBUG
        }

        fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
            Some(tracing::level_filters::LevelFilter::DEBUG)
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = EventFields(String::new());
            event.record(&mut fields);
            EVENT_LINES.lock().unwrap().push(fields.0);
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// The lines of the events that name `chat`, once the capture is on.
    fn event_lines_of_chat(chat: &str) -> Vec<String> {
        let needle = format!("chat=\"{chat}\"");
        EVENT_LINES
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains(&needle))
            .cloned()
            .collect()
    }

    /// Turns the capture on (once per binary).
    fn capture_events() {
        static ON: std::sync::Once = std::sync::Once::new();
        ON.call_once(|| {
            tracing::subscriber::set_global_default(EventLines)
                .expect("no other test sets a global subscriber");
        });
    }

    #[tokio::test]
    async fn every_bot_api_request_writes_a_debug_line() {
        const CHAT: &str = "424242";
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(too_many_requests(1))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "result": { "message_id": 7, "date": 1, "chat": { "id": 42, "type": "private" } },
            })))
            .mount(&server)
            .await;
        capture_events();
        let adapter = adapter_for(&server);

        adapter
            .send_message(CHAT, "the text of the message", None)
            .await
            .expect("sent after the wait");
        adapter.send_typing(CHAT).await.expect("typing");

        let lines = event_lines_of_chat(CHAT);
        let requests: Vec<&String> = lines
            .iter()
            .filter(|line| line.starts_with("Telegram API request"))
            .collect();
        // The refused request, its retry, and the typing action: the lines show which call
        // brings the 429.
        assert_eq!(requests.len(), 3, "{lines:#?}");
        assert!(
            requests[0].contains("method=\"sendMessage\"") && requests[0].contains("attempt=1"),
            "{lines:#?}"
        );
        assert!(
            requests[1].contains("method=\"sendMessage\"") && requests[1].contains("attempt=2"),
            "{lines:#?}"
        );
        assert!(
            requests[2].contains("method=\"sendChatAction\""),
            "{lines:#?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("backing off") && line.contains("sendMessage")),
            "the wait names the method and the chat: {lines:#?}"
        );
        // The URL holds the token and the text is the message: neither goes to the log.
        assert!(
            lines
                .iter()
                .all(|line| !line.contains(FAKE_TOKEN) && !line.contains("the text of")),
            "{lines:#?}"
        );
    }

    /// An adapter that renders Markdown, on a fake Bot API.
    fn markdown_adapter_for(server: &wiremock::MockServer) -> TelegramAdapter {
        closed_port_adapter(true).with_api_base(format!("{}/bot{FAKE_TOKEN}", server.uri()))
    }

    /// The text that a chat shows for Telegram `html`: tags dropped, entities decoded.
    fn shown_text(html: &str) -> String {
        let mut text = String::new();
        let mut in_tag = false;
        for c in html.chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                c if !in_tag => text.push(c),
                _ => {}
            }
        }
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
    }

    /// `text` without any white space: parts of a cut text are compared by what they show.
    fn without_white_space(text: &str) -> String {
        text.chars().filter(|c| !c.is_whitespace()).collect()
    }

    /// A send and an edit each write a `debug` line: the Bot API method, the `message_id`, the
    /// length of the text in UTF-16 units, and whether the text ends with an ellipsis. The
    /// text is no part of the line. The lines tell a cut answer from a model that wrote `…`.
    #[tokio::test]
    async fn every_send_and_edit_writes_a_debug_line() {
        const CHAT: &str = "434343";
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(bot_api_ok(serde_json::json!({
                "message_id": 7,
                "date": 1,
                "chat": { "id": 434343, "type": "private" },
            })))
            .mount(&server)
            .await;
        capture_events();
        let adapter = adapter_for(&server);

        adapter
            .send_message(CHAT, "hidden words 😀", None)
            .await
            .unwrap();
        adapter
            .edit_text(CHAT, "9", "cut off…", None)
            .await
            .unwrap();
        adapter
            .edit_text(CHAT, "9", "cut off...", None)
            .await
            .unwrap();

        let lines = event_lines_of_chat(CHAT);
        let texts: Vec<&String> = lines
            .iter()
            .filter(|line| line.starts_with("Telegram message text"))
            .collect();
        assert_eq!(texts.len(), 3, "{lines:#?}");
        for (line, method, message_id, units, ellipsis) in [
            (texts[0], "sendMessage", "7", "15", "false"),
            (texts[1], "editMessageText", "9", "8", "true"),
            (texts[2], "editMessageText", "9", "10", "true"),
        ] {
            for field in [
                format!("method=\"{method}\""),
                format!("message_id={message_id} "),
                format!("units={units} "),
                format!("ends_with_ellipsis={ellipsis} "),
            ] {
                assert!(line.contains(&field), "{field} is not in {line:?}");
            }
        }
        assert!(
            lines
                .iter()
                .all(|line| !line.contains("hidden") && !line.contains("cut off")),
            "the text is no part of the log: {lines:#?}"
        );
    }

    /// Telegram refuses the HTML of an edit and the plain text goes in its place, cut to the
    /// limit: the `debug` line describes the text that went, not the longer source.
    #[tokio::test]
    async fn the_debug_line_of_a_plain_text_fallback_describes_the_text_that_went() {
        const CHAT: &str = "454545";
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path_regex(r"/editMessageText$"))
            .and(wiremock::matchers::body_partial_json(
                serde_json::json!({ "parse_mode": "HTML" }),
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(400).set_body_json(serde_json::json!({
                    "ok": false,
                    "error_code": 400,
                    "description": "Bad Request: can't parse entities: Unsupported start tag",
                })),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(sent_message_ok())
            .mount(&server)
            .await;
        capture_events();
        let adapter = markdown_adapter_for(&server);
        // The markup hides most of the source: the chat shows less than 4096, so the whole
        // source goes with the HTML. It is longer than 4096 units and ends with an ellipsis.
        let source = format!("{}…", "**ab** ".repeat(642));
        assert!(crate::stream::utf16_len(&source) > MAX_MESSAGE_LENGTH);

        adapter.edit_text(CHAT, "9", &source, None).await.unwrap();

        let edits = json_bodies(&server, "editMessageText").await;
        assert_eq!(edits.len(), 2, "{edits:?}");
        assert!(edits[0].get("parse_mode").is_some(), "{:?}", edits[0]);
        assert!(edits[1].get("parse_mode").is_none(), "{:?}", edits[1]);
        let sent = edits[1]["text"].as_str().unwrap();
        assert_eq!(crate::stream::utf16_len(sent), MAX_MESSAGE_LENGTH);
        let lines = event_lines_of_chat(CHAT);
        let texts: Vec<&String> = lines
            .iter()
            .filter(|line| line.starts_with("Telegram message text"))
            .collect();
        assert_eq!(texts.len(), 1, "{lines:#?}");
        for field in [
            "method=\"editMessageText\"".to_string(),
            "message_id=9 ".to_string(),
            format!("units={MAX_MESSAGE_LENGTH} "),
            "ends_with_ellipsis=false ".to_string(),
        ] {
            assert!(
                texts[0].contains(&field),
                "{field} is not in {:?}",
                texts[0]
            );
        }
        assert!(
            lines.iter().all(|line| !line.contains("**ab**")),
            "the text is no part of the log: {lines:#?}"
        );
    }

    /// `&`, `<` and `>` are one character each in the chat and five or four in the HTML that
    /// carries them: the whole text must arrive, in as many parts as it needs.
    #[tokio::test]
    async fn answer_with_html_special_chars_is_not_cut() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(sent_message_ok())
            .mount(&server)
            .await;
        let adapter = markdown_adapter_for(&server);

        for length in [4000, 9000] {
            let source: String = "x & y < z > w "
                .repeat(length / 14 + 1)
                .chars()
                .take(length - 1)
                .chain(['!'])
                .collect();
            let before = json_bodies(&server, "sendMessage").await.len();

            adapter.send_message("42", &source, None).await.unwrap();

            let bodies = json_bodies(&server, "sendMessage").await;
            let parts: Vec<String> = bodies[before..]
                .iter()
                .map(|body| shown_text(body["text"].as_str().unwrap()))
                .collect();
            assert_eq!(
                without_white_space(&parts.concat()),
                without_white_space(&source),
                "{length} characters"
            );
            for part in &parts {
                assert!(crate::stream::utf16_len(part) <= MAX_MESSAGE_LENGTH);
            }
        }
    }

    /// The limit of a message counts the text the chat shows, not the Markdown source: a
    /// source of 4500 characters whose markup leaves fewer than 4096 shown is one whole edit.
    #[tokio::test]
    async fn edit_keeps_the_visible_text_of_a_markdown_source_longer_than_the_limit() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(sent_message_ok())
            .mount(&server)
            .await;
        let adapter = markdown_adapter_for(&server);
        let source: String = "**ab** ".repeat(4500 / 7 + 1).chars().take(4500).collect();
        assert!(crate::stream::utf16_len(&source) > MAX_MESSAGE_LENGTH);
        let visible_words = source.matches("**ab**").count();

        adapter.edit_text("42", "7", &source, None).await.unwrap();

        let edits = json_bodies(&server, "editMessageText").await;
        assert_eq!(edits.len(), 1, "{edits:?}");
        let shown = shown_text(edits[0]["text"].as_str().unwrap());
        assert_eq!(shown.matches("ab").count(), visible_words, "{shown:.80}");
    }

    #[tokio::test]
    async fn a_connection_that_was_never_made_is_a_refusal() {
        let err = adapter_on_closed_port()
            .send_message("42", "hi", None)
            .await
            .unwrap_err();
        assert!(matches!(err, GatewayError::SendFailed(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_server_error_does_not_say_whether_the_message_arrived() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(502))
            .mount(&server)
            .await;

        let err = adapter_for(&server)
            .send_message("42", "hi", None)
            .await
            .unwrap_err();
        assert!(matches!(err, GatewayError::ConnectionFailed(_)), "{err:?}");
    }

    // -----------------------------------------------------------------------
    // A button press at the end of the time limit
    // -----------------------------------------------------------------------

    /// A Bot API on 127.0.0.1 that answers `sendMessage` with a message and every other call
    /// with `true`. Returns the API root.
    async fn spawn_bot_api() -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}/bot{FAKE_TOKEN}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut buf = vec![0u8; 16384];
                    // The head and the whole body: the reply must not come before the request ends.
                    loop {
                        let n = socket.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        data.extend_from_slice(&buf[..n]);
                        let Some(head_end) = data.windows(4).position(|w| w == b"\r\n\r\n") else {
                            continue;
                        };
                        let head = String::from_utf8_lossy(&data[..head_end]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if data.len() >= head_end + 4 + length {
                            break;
                        }
                    }
                    let request = String::from_utf8_lossy(&data);
                    let body = if request.contains("/sendMessage") {
                        r#"{"ok":true,"result":{"message_id":100,"date":1,"chat":{"id":42,"type":"private"}}}"#
                    } else {
                        r#"{"ok":true,"result":true}"#
                    };
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        root
    }

    /// A started bot confirms the newest waiting update without a turn for it, then reads on
    /// from the next one. A request that failed is made again.
    #[tokio::test]
    async fn a_bot_that_skips_the_waiting_messages_gives_none_of_them() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}/bot{FAKE_TOKEN}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let waiting = r#"{"ok":true,"result":[{"update_id":41,"message":{"message_id":5,"date":0,"chat":{"id":7,"type":"private"},"text":"old"}}]}"#;
            let replies = [
                ("500 Internal Server Error", r#"{"ok":false}"#),
                ("200 OK", waiting),
                ("200 OK", r#"{"ok":true,"result":[]}"#),
            ];
            let mut requests = Vec::new();
            for (status, body) in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut data = Vec::new();
                let mut buf = vec![0u8; 16384];
                while !data.ends_with(b"}") {
                    let n = socket.read(&mut buf).await.unwrap();
                    assert!(n > 0, "the request ended without a body");
                    data.extend_from_slice(&buf[..n]);
                }
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
                requests.push(String::from_utf8(data).unwrap());
            }
            requests
        });
        let adapter = TelegramAdapter::new(TelegramConfig {
            token: FAKE_TOKEN.into(),
            webhook_url: None,
            polling: true,
            proxy: Default::default(),
            parse_markdown: false,
            parse_html: false,
            poll_timeout: 1,
            bot_username: None,
        })
        .unwrap()
        .with_api_base(root)
        .skip_waiting(true);

        assert!(adapter.get_updates().await.is_err());
        assert!(adapter.get_updates().await.unwrap().is_empty());
        assert!(adapter.get_updates().await.unwrap().is_empty());

        let requests = server.await.unwrap();
        assert!(requests[0].contains("\"offset\":-1"), "{}", requests[0]);
        assert!(requests[1].contains("\"offset\":-1"), "{}", requests[1]);
        assert!(requests[1].contains("\"timeout\":0"), "{}", requests[1]);
        assert!(requests[2].contains("\"offset\":42"), "{}", requests[2]);
    }

    /// Guard: the reference lost the messages sent while the bot was off. A new
    /// adapter asks from offset 0 and drops nothing that waits.
    #[tokio::test]
    async fn the_first_poll_takes_the_waiting_messages() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}/bot{FAKE_TOKEN}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            let mut buf = vec![0u8; 16384];
            while !data.ends_with(b"}") {
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0, "the request ended without a body");
                data.extend_from_slice(&buf[..n]);
            }
            let body = r#"{"ok":true,"result":[]}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8(data).unwrap()
        });
        let adapter = TelegramAdapter::new(TelegramConfig {
            token: FAKE_TOKEN.into(),
            webhook_url: None,
            polling: true,
            proxy: Default::default(),
            parse_markdown: false,
            parse_html: false,
            poll_timeout: 1,
            bot_username: None,
        })
        .unwrap()
        .with_api_base(root);

        assert!(adapter.get_updates().await.unwrap().is_empty());

        let request = server.await.unwrap();
        assert!(request.contains("\"offset\":0"), "{request}");
        assert!(!request.contains("drop_pending_updates"), "{request}");
    }

    /// A press takes the question out of the table and sends its value while `ask_choice`
    /// has seen the time limit pass but has not closed the card yet. The press wins.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_press_that_comes_when_the_time_is_over_but_the_card_is_open_is_not_lost() {
        let adapter = Arc::new(
            TelegramAdapter::new(TelegramConfig {
                token: FAKE_TOKEN.into(),
                webhook_url: None,
                polling: false,
                proxy: Default::default(),
                parse_markdown: false,
                parse_html: false,
                poll_timeout: 1,
                bot_username: None,
            })
            .unwrap()
            .with_api_base(spawn_bot_api().await),
        );
        let question = ChoiceQuestion {
            text: "Run it?".into(),
            options: vec![hermes_core::traits::ChoiceOption {
                label: "Allow".into(),
                value: "once".into(),
                done: "Run it? — allowed".into(),
            }],
            timeout: std::time::Duration::from_millis(200),
            timed_out: "Run it? — timed out".into(),
            cancelled: "Run it? — interrupted".into(),
            closed_as: Default::default(),
        };
        let asking = {
            let adapter = adapter.clone();
            tokio::spawn(async move {
                adapter
                    .ask_choice("42", &question, &CancellationToken::new())
                    .await
            })
        };
        let id = loop {
            if let Some(id) = adapter
                .pending_choices
                .lock()
                .unwrap()
                .keys()
                .next()
                .cloned()
            {
                break id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };

        // The table is held: the time limit passes while `ask_choice` waits to close the card.
        // What the press of a button does follows (as `resolve_choice` does it).
        {
            let mut pending = adapter.pending_choices.lock().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(600));
            let sender = pending.remove(&id).expect("the card is open");
            let _ = sender.send("once".to_string());
        }
        let answer = tokio::time::timeout(std::time::Duration::from_secs(30), asking)
            .await
            .expect("the question did not end")
            .unwrap();
        assert_eq!(answer, ChoiceAnswer::Chosen("once".into()));
    }

    // -----------------------------------------------------------------------
    // The command menu
    // -----------------------------------------------------------------------

    fn extension(usage: &str, description: &str) -> ExtensionCommandInfo {
        ExtensionCommandInfo {
            usage: usage.into(),
            description: description.into(),
        }
    }

    #[test]
    fn menu_commands_follow_the_bot_api_rules() {
        let too_long = format!("/{}", "n".repeat(33));
        let extensions = [
            extension("/Deploy-Now <env>", "Deploy \u{2014} now"),
            extension("/new", "Has the name of a core command"),
            extension("/bad.name", "A dot is not allowed in a name"),
            extension(&too_long, "A name over 32 characters"),
            extension("/no_description", ""),
            extension("/long_description", &"d".repeat(300)),
        ];
        let core = all_commands();
        let menu = telegram_menu_commands(&core, &extensions);

        let names: Vec<&str> = menu.iter().map(|c| c.command.as_str()).collect();
        for command in &menu {
            let name_len = command.command.chars().count();
            assert!((1..=32).contains(&name_len), "{command:?}");
            assert!(
                command
                    .command
                    .chars()
                    .all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_')),
                "{command:?}"
            );
            let description_len = command.description.chars().count();
            assert!((1..=256).contains(&description_len), "{command:?}");
        }
        let unique: std::collections::HashSet<&str> = names.iter().copied().collect();
        assert_eq!(unique.len(), names.len(), "a name is repeated: {names:?}");

        assert!(names.contains(&"reload_mcp"), "{names:?}");
        for info in &core {
            assert!(
                names.contains(&info.name.trim_start_matches('/')),
                "{} is not in the menu",
                info.name
            );
        }
        let description_of = |name: &str| {
            menu.iter()
                .find(|c| c.command == name)
                .map(|c| c.description.clone())
                .unwrap_or_else(|| panic!("{name} is not in the menu: {names:?}"))
        };
        // A name is lower case, a hyphen is an underscore; the description has no Unicode dash.
        assert_eq!(description_of("deploy_now"), "Deploy - now");
        // The core command keeps its name and its description.
        assert_eq!(
            description_of("new"),
            "Start a new conversation; in a private Telegram chat in a new topic"
        );
        // A name that cannot be written in `a-z0-9_` or is too long is left out, not cut.
        assert!(!names.iter().any(|n| n.starts_with("bad")), "{names:?}");
        assert!(!names.iter().any(|n| n.starts_with("nnn")), "{names:?}");
        assert_eq!(description_of("long_description"), "d".repeat(256));
        assert!(!description_of("no_description").is_empty());
    }

    #[test]
    fn menu_commands_are_cut_to_one_hundred() {
        let extensions: Vec<ExtensionCommandInfo> = (0..120)
            .map(|i| extension(&format!("/ext{i:03}"), "An extension command"))
            .collect();
        let core = all_commands();
        let menu = telegram_menu_commands(&core, &extensions);

        assert_eq!(menu.len(), 100);
        // The core commands come first, in their order.
        for (info, command) in core.iter().zip(&menu) {
            assert_eq!(format!("/{}", command.command), info.name);
        }
        assert_eq!(menu[core.len()].command, "ext000");
        assert_eq!(
            menu.last().map(|c| c.command.clone()),
            Some(format!("ext{:03}", 99 - core.len()))
        );
    }

    /// The limit of a menu description counts UTF-16 units, as the other limits of this file do:
    /// an emoji is two. The cut never goes inside a character.
    #[test]
    fn menu_description_is_cut_in_utf16_units() {
        let emoji = "😀";
        let extensions = [
            extension("/emoji_only", &emoji.repeat(200)),
            extension("/emoji_after_one_unit", &format!("a{}", emoji.repeat(200))),
        ];
        let menu = telegram_menu_commands(&[], &extensions);
        let description_of = |name: &str| {
            menu.iter()
                .find(|c| c.command == name)
                .map(|c| c.description.clone())
                .unwrap_or_else(|| panic!("{name} is not in the menu"))
        };

        // 128 emoji are 256 units: the whole limit, no unit over.
        let only = description_of("emoji_only");
        assert!(crate::stream::utf16_len(&only) <= 256, "{only}");
        assert_eq!(only, emoji.repeat(128));
        // One unit of `a` leaves room for 127 emoji (255 units): the 128th would be 257, so it
        // goes whole, not as half a pair.
        let after_one_unit = description_of("emoji_after_one_unit");
        assert!(
            crate::stream::utf16_len(&after_one_unit) <= 256,
            "{after_one_unit}"
        );
        assert_eq!(after_one_unit, format!("a{}", emoji.repeat(127)));
    }

    /// `(scope type, command names)` of every `setMyCommands` call that the server got.
    async fn menu_calls(server: &wiremock::MockServer) -> Vec<(String, Vec<String>)> {
        let mut calls = Vec::new();
        for request in server.received_requests().await.unwrap() {
            if !request.url.path().ends_with("/setMyCommands") {
                continue;
            }
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let scope = body["scope"]["type"].as_str().unwrap().to_string();
            let names = body["commands"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["command"].as_str().unwrap().to_string())
                .collect();
            calls.push((scope, names));
        }
        calls
    }

    /// The menu goes on its own task: wait (5 s at most) until the server got `count` calls.
    async fn wait_for_menu_calls(
        server: &wiremock::MockServer,
        count: usize,
    ) -> Vec<(String, Vec<String>)> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let calls = menu_calls(server).await;
            if calls.len() >= count || tokio::time::Instant::now() >= deadline {
                return calls;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    fn bot_api_ok(result: serde_json::Value) -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({ "ok": true, "result": result }))
    }

    #[tokio::test]
    async fn start_registers_the_command_menu_in_three_scopes() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(bot_api_ok(serde_json::json!(true)))
            .mount(&server)
            .await;

        adapter_for(&server).start().await.unwrap();

        let calls = wait_for_menu_calls(&server, 3).await;
        let mut scopes: Vec<&str> = calls.iter().map(|(scope, _)| scope.as_str()).collect();
        scopes.sort_unstable();
        assert_eq!(scopes, ["all_group_chats", "all_private_chats", "default"]);
        for (scope, names) in &calls {
            assert!(
                names.iter().any(|n| n == "reload_mcp"),
                "{scope}: {names:?}"
            );
        }
        // Nothing sends the menu a fourth time.
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(menu_calls(&server).await.len(), 3);
    }

    /// `gateway start` never calls `start()` of the adapter: it registers it and runs the polling.
    #[tokio::test]
    async fn polling_registers_the_command_menu_when_start_is_never_called() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path_regex(r"/getUpdates$"))
            .respond_with(
                bot_api_ok(serde_json::json!([])).set_delay(std::time::Duration::from_millis(50)),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(bot_api_ok(serde_json::json!(true)))
            .mount(&server)
            .await;
        let adapter = Arc::new(adapter_for(&server));
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let polling = tokio::spawn(adapter.clone().run_polling(tx));

        let calls = wait_for_menu_calls(&server, 3).await;
        let mut scopes: Vec<&str> = calls.iter().map(|(scope, _)| scope.as_str()).collect();
        scopes.sort_unstable();
        assert_eq!(scopes, ["all_group_chats", "all_private_chats", "default"]);

        adapter.stop().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), polling)
            .await
            .expect("polling did not stop")
            .unwrap();
    }

    #[tokio::test]
    async fn failed_command_menu_does_not_stop_the_adapter() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path_regex(r"/setMyCommands$"))
            .respond_with(
                wiremock::ResponseTemplate::new(400).set_body_json(serde_json::json!({
                    "ok": false,
                    "error_code": 400,
                    "description": "Bad Request: BOT_COMMAND_DESCRIPTION_INVALID",
                })),
            )
            .mount(&server)
            .await;
        let update = serde_json::json!([{
            "update_id": 1,
            "message": {
                "message_id": 7,
                "date": 1,
                "chat": { "id": 42, "type": "private" },
                "from": { "id": 5, "is_bot": false, "first_name": "A" },
                "text": "hello bot",
            },
        }]);
        wiremock::Mock::given(wiremock::matchers::path_regex(r"/getUpdates$"))
            .respond_with(bot_api_ok(update))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path_regex(r"/getUpdates$"))
            .respond_with(
                bot_api_ok(serde_json::json!([])).set_delay(std::time::Duration::from_millis(50)),
            )
            .mount(&server)
            .await;

        let adapter = Arc::new(adapter_for(&server));
        adapter
            .start()
            .await
            .expect("a refused menu does not fail the start");
        assert!(adapter.is_running());
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let polling = tokio::spawn(adapter.clone().run_polling(tx));

        let message = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("the polling went on after the refused menu")
            .unwrap();
        assert_eq!(message.text, "hello bot");
        // The refusal of one scope did not skip the next one, and the polling did not send the
        // menu again after `start()` did.
        let calls = wait_for_menu_calls(&server, 3).await;
        assert_eq!(calls.len(), 3, "{calls:?}");

        adapter.stop().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), polling)
            .await
            .expect("polling did not stop")
            .unwrap();
    }

    // -----------------------------------------------------------------------
    // Topics
    // -----------------------------------------------------------------------

    /// The chat id that the polling hands to the gateway for one message of `chat` (a Bot API
    /// `Chat`), with the topic fields that the Bot API may set on the message.
    async fn polled_chat_id(
        chat: serde_json::Value,
        message_thread_id: Option<i64>,
        is_topic_message: Option<bool>,
    ) -> String {
        let server = wiremock::MockServer::start().await;
        let mut message = serde_json::json!({
            "message_id": 7,
            "date": 1,
            "chat": chat,
            "from": { "id": 5, "is_bot": false, "first_name": "A" },
            "text": "hello bot",
        });
        if let Some(thread_id) = message_thread_id {
            message["message_thread_id"] = thread_id.into();
        }
        if let Some(flag) = is_topic_message {
            message["is_topic_message"] = flag.into();
        }
        wiremock::Mock::given(wiremock::matchers::path_regex(r"/getUpdates$"))
            .respond_with(bot_api_ok(
                serde_json::json!([{ "update_id": 1, "message": message }]),
            ))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path_regex(r"/getUpdates$"))
            .respond_with(
                bot_api_ok(serde_json::json!([])).set_delay(std::time::Duration::from_millis(50)),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(bot_api_ok(serde_json::json!(true)))
            .mount(&server)
            .await;

        let adapter = Arc::new(adapter_for(&server));
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let polling = tokio::spawn(adapter.clone().run_polling(tx));
        let forwarded = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("the polling forwarded no message")
            .unwrap();
        // The command menu goes on its own task. Let it end: a call that came after this test
        // would land on a wiremock server that another test has taken from the pool.
        wait_for_menu_calls(&server, 3).await;
        adapter.stop().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), polling)
            .await
            .expect("polling did not stop")
            .unwrap();
        forwarded.chat_id
    }

    #[tokio::test]
    async fn dm_topic_message_keeps_its_thread_in_the_chat_id() {
        let chat = serde_json::json!({ "id": 42, "type": "private" });
        assert_eq!(polled_chat_id(chat, Some(55), Some(true)).await, "42:55");
    }

    #[tokio::test]
    async fn dm_message_without_topic_flag_has_a_plain_chat_id() {
        let chat = serde_json::json!({ "id": 42, "type": "private" });
        assert_eq!(polled_chat_id(chat, Some(55), None).await, "42");
    }

    #[tokio::test]
    async fn group_reply_thread_without_forum_is_not_a_topic() {
        let chat = serde_json::json!({ "id": -100, "type": "group" });
        assert_eq!(polled_chat_id(chat, Some(7), None).await, "-100");
        let chat = serde_json::json!({ "id": -100, "type": "supergroup", "is_forum": false });
        assert_eq!(polled_chat_id(chat, Some(7), None).await, "-100");
    }

    #[tokio::test]
    async fn forum_message_keeps_its_topic() {
        let forum = serde_json::json!({ "id": -100, "type": "supergroup", "is_forum": true });
        assert_eq!(
            polled_chat_id(forum.clone(), Some(9), Some(true)).await,
            "-100:9"
        );
        // The topic flag is not always set: the forum chat is enough.
        assert_eq!(polled_chat_id(forum.clone(), Some(9), None).await, "-100:9");
        // General has no thread id: the message belongs to the chat itself.
        assert_eq!(polled_chat_id(forum, None, None).await, "-100");
    }

    #[tokio::test]
    async fn group_message_flagged_as_a_topic_keeps_its_topic() {
        let chat = serde_json::json!({ "id": -100, "type": "supergroup" });
        assert_eq!(polled_chat_id(chat, Some(9), Some(true)).await, "-100:9");
    }

    /// The JSON bodies of the calls of `method` that the server got, in order.
    async fn json_bodies(server: &wiremock::MockServer, method: &str) -> Vec<serde_json::Value> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path().ends_with(&format!("/{method}")))
            .map(|request| serde_json::from_slice(&request.body).unwrap())
            .collect()
    }

    fn sent_message_ok() -> wiremock::ResponseTemplate {
        bot_api_ok(serde_json::json!({
            "message_id": 7,
            "date": 1,
            "chat": { "id": -100, "type": "supergroup" },
        }))
    }

    #[tokio::test]
    async fn send_to_the_general_topic_omits_message_thread_id() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(sent_message_ok())
            .mount(&server)
            .await;
        let adapter = adapter_for(&server);

        adapter
            .send_message("-100:1", "to General", None)
            .await
            .unwrap();
        adapter
            .send_message("-100:777", "to a topic", None)
            .await
            .unwrap();
        // The thread of a card (an explicit argument) is held to the same rule.
        let keyboard = InlineKeyboardMarkup {
            inline_keyboard: Vec::new(),
        };
        adapter
            .send_text_with_keyboard("-100", "a card", keyboard, None, None, Some(1))
            .await
            .unwrap();

        let bodies = json_bodies(&server, "sendMessage").await;
        assert_eq!(bodies.len(), 3, "{bodies:?}");
        assert_eq!(bodies[0]["chat_id"], "-100", "{}", bodies[0]);
        assert!(
            bodies[0].get("message_thread_id").is_none(),
            "{}",
            bodies[0]
        );
        assert_eq!(bodies[1]["message_thread_id"], 777, "{}", bodies[1]);
        assert!(
            bodies[2].get("message_thread_id").is_none(),
            "{}",
            bodies[2]
        );
    }

    #[tokio::test]
    async fn typing_in_the_general_topic_keeps_thread_one() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(bot_api_ok(serde_json::json!(true)))
            .mount(&server)
            .await;

        adapter_for(&server).send_typing("-100:1").await.unwrap();

        let bodies = json_bodies(&server, "sendChatAction").await;
        assert_eq!(bodies.len(), 1, "{bodies:?}");
        assert_eq!(bodies[0]["chat_id"], "-100", "{}", bodies[0]);
        assert_eq!(bodies[0]["message_thread_id"], 1, "{}", bodies[0]);
        assert_eq!(bodies[0]["action"], "typing", "{}", bodies[0]);
    }

    /// The multipart body of the one `sendDocument` call that the server got.
    async fn sent_document_form(server: &wiremock::MockServer, chat_id: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "payload").unwrap();
        adapter_for(server)
            .send_file(chat_id, file.to_str().unwrap(), None)
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(requests[0].url.path().ends_with("/sendDocument"));
        String::from_utf8_lossy(&requests[0].body).into_owned()
    }

    #[tokio::test]
    async fn file_sent_to_the_general_topic_omits_message_thread_id() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(sent_message_ok())
            .mount(&server)
            .await;

        let form = sent_document_form(&server, "-100:1").await;

        assert!(
            form.contains("name=\"chat_id\"\r\n\r\n-100\r\n"),
            "the chat id is not the plain chat: {form}"
        );
        assert!(!form.contains("message_thread_id"), "{form}");
    }

    #[tokio::test]
    async fn file_sent_to_a_topic_carries_its_thread() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(sent_message_ok())
            .mount(&server)
            .await;

        let form = sent_document_form(&server, "-100:777").await;

        assert!(
            form.contains("name=\"chat_id\"\r\n\r\n-100\r\n"),
            "the chat id is not the plain chat: {form}"
        );
        assert!(
            form.contains("name=\"message_thread_id\"\r\n\r\n777\r\n"),
            "{form}"
        );
    }
}
