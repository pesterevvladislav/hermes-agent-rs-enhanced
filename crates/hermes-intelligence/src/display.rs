//! CLI presentation — tool preview formatting, diff display, spinner helpers.
//!
//! Pure display functions with no agent dependency.

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::LazyLock;

use regex::Regex;

use crate::redact::Redactor;

// ---------------------------------------------------------------------------
// ANSI color constants
// ---------------------------------------------------------------------------

const ANSI_RESET: &str = "\x1b[0m";
const RED: &str = "\x1b[31m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";

const DIFF_DIM: &str = "\x1b[38;2;150;150;150m";
const DIFF_FILE: &str = "\x1b[38;2;180;160;255m";
const DIFF_HUNK: &str = "\x1b[38;2;120;120;140m";
const DIFF_MINUS: &str = "\x1b[38;2;255;255;255;48;2;120;20;20m";
const DIFF_PLUS: &str = "\x1b[38;2;255;255;255;48;2;20;90;20m";

// Context pressure bar
const BAR_FILLED: char = '▰';
const BAR_EMPTY: char = '▱';
const BAR_WIDTH: usize = 20;

// ---------------------------------------------------------------------------
// Tool preview
// ---------------------------------------------------------------------------

/// Build a short preview of a tool call's primary argument for display.
pub fn build_tool_preview(
    tool_name: &str,
    args: &serde_json::Value,
    max_len: usize,
) -> Option<String> {
    let obj = args.as_object()?;
    if obj.is_empty() {
        return None;
    }

    let primary_args: HashMap<&str, &str> = [
        ("terminal", "command"),
        ("web_search", "query"),
        ("web_extract", "urls"),
        ("read_file", "path"),
        ("write_file", "path"),
        ("patch", "path"),
        ("search_files", "pattern"),
        ("browser_navigate", "url"),
        ("browser_click", "ref"),
        ("browser_type", "text"),
        ("image_generate", "prompt"),
        ("text_to_speech", "text"),
        ("vision_analyze", "question"),
        ("mixture_of_agents", "user_prompt"),
        ("skill_view", "name"),
        ("skills_list", "category"),
        ("execute_code", "code"),
        ("delegate_task", "goal"),
        ("clarify", "question"),
        ("skill_manage", "name"),
    ]
    .into();

    if matches!(tool_name, "delegate_task" | "subagents") {
        let text = if tool_name == "delegate_task" {
            delegate_detail(args)
        } else {
            format!("{} {}", arg_str(args, &["action"]), arg_str(args, &["id"]))
        };
        let preview = oneline(text.trim());
        return (!preview.is_empty()).then(|| truncate(preview, max_len));
    }

    // Special handling for specific tools
    if tool_name == "process" {
        let action = obj.get("action").and_then(|v| v.as_str()).unwrap_or("");
        let sid = obj.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
        let sid_end = sid
            .char_indices()
            .nth(16)
            .map_or(sid.len(), |(index, _)| index);
        let parts: Vec<&str> = [action, &sid[..sid_end]]
            .iter()
            .filter(|s| !s.is_empty())
            .copied()
            .collect();
        return if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        };
    }

    // `clarify` takes `questions[]`; the row shows the first one.
    if tool_name == "clarify" {
        if let Some(first) = obj
            .get("questions")
            .and_then(|v| v.as_array())
            .and_then(|list| list.first())
        {
            return build_tool_preview(tool_name, first, max_len);
        }
    }

    if tool_name == "todo" {
        let todos = obj.get("todos");
        let merge = obj.get("merge").and_then(|v| v.as_bool()).unwrap_or(false);
        return match todos {
            None => Some("reading task list".to_string()),
            Some(t) => {
                let count = t.as_array().map(|a| a.len()).unwrap_or(0);
                if merge {
                    Some(format!("updating {} task(s)", count))
                } else {
                    Some(format!("planning {} task(s)", count))
                }
            }
        };
    }

    if tool_name == "memory" {
        let action = obj.get("action").and_then(|v| v.as_str()).unwrap_or("");
        let target = obj.get("target").and_then(|v| v.as_str()).unwrap_or("");
        return match action {
            "add" => {
                let content = obj.get("content").and_then(|v| v.as_str()).unwrap_or("");
                Some(format!("+{}: \"{}\"", target, truncate(content, 25)))
            }
            "replace" => {
                let old = obj.get("old_text").and_then(|v| v.as_str()).unwrap_or("");
                Some(format!("~{}: \"{}\"", target, truncate(old, 20)))
            }
            "remove" => {
                let old = obj.get("old_text").and_then(|v| v.as_str()).unwrap_or("");
                Some(format!("-{}: \"{}\"", target, truncate(old, 20)))
            }
            _ => Some(action.to_string()),
        };
    }

    // Look up the primary argument for this tool
    let key = primary_args.get(tool_name).copied().or_else(|| {
        for fallback in &[
            "query", "text", "command", "path", "name", "prompt", "code", "goal",
        ] {
            if obj.contains_key(*fallback) {
                return Some(*fallback);
            }
        }
        None
    })?;

    let value = obj.get(key)?;
    let text = if let Some(s) = value.as_str() {
        s.to_string()
    } else {
        let arr = value.as_array()?;
        arr.first()
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };

    let preview = oneline(&text);
    if preview.is_empty() {
        return None;
    }
    Some(truncate(preview, max_len))
}

/// Format a tool call for display.
pub fn format_tool_call(name: &str, args: &serde_json::Value) -> String {
    let preview = build_tool_preview(name, args, 60);
    match preview {
        Some(p) => format!("{}({})", name, p),
        None => name.to_string(),
    }
}

/// Format a tool result for display, truncated to max_len.
pub fn format_tool_result(result: &str, max_len: usize) -> String {
    if max_len == 0 || result.len() <= max_len {
        result.to_string()
    } else {
        format!(
            "{}... ({} chars)",
            &result[..result.floor_char_boundary(max_len)],
            result.len()
        )
    }
}

/// Parts of one row about a tool call: `💻 $ ls -la  0.4s [exit 1]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRow {
    pub emoji: &'static str,
    /// "$" for terminal, else a verb with a capital first letter: "Read", "Patch", "Delegate".
    pub verb: String,
    /// Main argument on one line, NOT cut to a length (the caller cuts or wraps). May be empty.
    pub detail: String,
    /// None = the call succeeded or still runs. Some("exit 1"), Some("short error text");
    /// Some("") when it failed without a text.
    pub failure: Option<String>,
}

const MCP_EMOJI: &str = "🔌";
const HOME_EMOJI: &str = "🏠";
const UNKNOWN_EMOJI: &str = "⚡";
/// Longest failure text of a row, in characters.
const FAILURE_MAX_CHARS: usize = 80;
/// Longest goal of a batch `delegate_task` row, in characters.
const DELEGATE_GOAL_MAX_CHARS: usize = 30;

/// `(tool, emoji, verb)` of the built-in tools. `write_file` and `process` use a text symbol
/// plus a variation selector (U+270D U+FE0F, U+2699 U+FE0F): `unicode-width` counts the whole
/// string as 2 cells, and so does kitty. Written as escapes so the selector cannot be lost.
const TOOL_STYLES: &[(&str, &str, &str)] = &[
    ("terminal", "💻", "$"),
    ("process", "\u{2699}\u{FE0F}", "Process"),
    ("process_registry", "\u{2699}\u{FE0F}", "Process"),
    ("read_file", "📖", "Read"),
    ("write_file", "\u{270D}\u{FE0F}", "Write"),
    ("patch", "🔧", "Patch"),
    ("search_files", "🔎", "Grep"),
    ("web_search", "🔍", "Search"),
    ("web_extract", "📄", "Fetch"),
    ("browser_navigate", "🌐", "Navigate"),
    ("browser_snapshot", "📸", "Snapshot"),
    ("browser_click", "👆", "Click"),
    ("browser_type", "🔤", "Type"),
    ("browser_scroll", "📜", "Scroll"),
    ("browser_back", "🔙", "Back"),
    ("browser_press", "🔡", "Press"),
    ("browser_get_images", "📷", "Images"),
    ("browser_vision", "👀", "Vision"),
    ("browser_console", "💬", "Console"),
    ("vision_analyze", "👀", "Vision"),
    ("todo", "📋", "Plan"),
    ("session_search", "🔍", "Recall"),
    ("memory", "🧠", "Memory"),
    ("skills_list", "📚", "Skills"),
    ("skill_view", "📚", "Skill"),
    ("skill_manage", "📚", "Skill"),
    ("image_generate", "🎨", "Create"),
    ("gpt_image_generate", "🎨", "Create"),
    ("text_to_speech", "🔊", "Speak"),
    ("tts_premium", "🔊", "Speak"),
    ("audio_generate", "🎵", "Audio"),
    ("video_generate", "🎬", "Video"),
    ("video_status", "🎬", "Video"),
    ("media_workflow", "🎬", "Media"),
    ("transcription", "🎤", "Transcribe"),
    ("voice_mode", "🎤", "Voice"),
    ("send_message", "📨", "Send"),
    ("cronjob", "⏰", "Cron"),
    ("execute_code", "🐍", "Exec"),
    ("delegate_task", "🔀", "Delegate"),
    ("subagents", "👥", "Subagents"),
    ("mixture_of_agents", "🧩", "Mixture"),
    ("clarify", "❓", "Ask"),
    ("osv_check", "🔒", "Audit"),
    ("url_safety", "🔒", "URL check"),
    ("env_passthrough", "🔑", "Env"),
    ("credential_files", "🔑", "Credentials"),
    ("tool_result_storage", "💾", "Stored"),
];

/// Turn a tool call into the parts of one row. `result` is the tool output (None while the
/// call runs); `is_error` is the flag the agent loop got with it. The row shows the call as
/// it is: for a screen of the user only.
pub fn tool_row(
    name: &str,
    args: &serde_json::Value,
    result: Option<&str>,
    is_error: bool,
) -> ToolRow {
    build_row(name, args, result, is_error, clean_line)
}

/// [`tool_row`] without keys, tokens and passwords: for a row that leaves this computer.
pub fn masked_tool_row(
    name: &str,
    args: &serde_json::Value,
    result: Option<&str>,
    is_error: bool,
) -> ToolRow {
    build_row(name, args, result, is_error, masked_line)
}

/// `line` makes one line of the row from a raw text. It runs before a text is cut: half of a
/// token does not look like a token.
fn build_row(
    name: &str,
    args: &serde_json::Value,
    result: Option<&str>,
    is_error: bool,
    line: fn(&str) -> String,
) -> ToolRow {
    let (emoji, verb): (&'static str, &str) =
        match TOOL_STYLES.iter().find(|(tool, _, _)| *tool == name) {
            Some(&(_, emoji, verb)) => (emoji, verb),
            None if name.starts_with("ha_") => (HOME_EMOJI, "Home"),
            None if name.starts_with("mcp__") => (MCP_EMOJI, name),
            None => (UNKNOWN_EMOJI, name),
        };
    let verb = if name == "search_files" && arg_str(args, &["target"]) == "files" {
        "Find"
    } else {
        verb
    };
    ToolRow {
        emoji,
        verb: clean_line(verb),
        detail: line(&tool_detail(name, args)),
        failure: tool_failure(name, result, is_error, line),
    }
}

/// "0.4s"; None below 0.1 s. From 60 s on "2m 5s".
pub fn tool_seconds(elapsed: std::time::Duration) -> Option<String> {
    if elapsed < std::time::Duration::from_millis(100) {
        return None;
    }
    let tenths = (elapsed.as_secs_f64() * 10.0).round() as u64;
    if tenths < 600 {
        return Some(format!("{}.{}s", tenths / 10, tenths % 10));
    }
    let secs = elapsed.as_secs_f64().round() as u64;
    Some(format!("{}m {}s", secs / 60, secs % 60))
}

impl ToolRow {
    /// Plain text for a chat: `💻 $ ls  0.4s`, failed: `✗ $ ls  0.4s [exit 1]`.
    pub fn plain(&self, elapsed: Option<std::time::Duration>) -> String {
        let mark = if self.failure.is_some() {
            "✗"
        } else {
            self.emoji
        };
        let mut line = format!("{mark} {}", self.verb);
        if !self.detail.is_empty() {
            line.push(' ');
            line.push_str(&self.detail);
        }
        if let Some(seconds) = elapsed.and_then(tool_seconds) {
            let _ = write!(line, "  {seconds}");
        }
        if let Some(why) = self.failure.as_deref().filter(|why| !why.is_empty()) {
            let _ = write!(line, " [{why}]");
        }
        line
    }
}

/// The main argument of a call, before cleaning.
fn tool_detail(name: &str, args: &serde_json::Value) -> String {
    let text = |keys: &[&str]| arg_str(args, keys);
    match name {
        "send_message"
            if args.get("new_topic").is_some()
                || args.get("thread_id").is_some()
                || text(&["channel", "recipient"]).matches(':').count() >= 2
                || (text(&["platform"]) == "telegram" && args.get("recipient").is_none()) =>
        {
            let address = text(&["channel", "recipient"]);
            let platform = args["platform"]
                .as_str()
                .or_else(|| address.split_once(':').map(|p| p.0))
                .unwrap_or("");
            let topic = args["new_topic"]
                .as_str()
                .map(|s| format!("«{s}»"))
                .or_else(|| args["thread_id"].as_i64().map(|id| format!("#{id}")))
                .or_else(|| {
                    address
                        .rsplit_once(':')
                        .filter(|(p, _)| p.contains(':') || p.parse::<i64>().is_ok())
                        .map(|(_, id)| format!("#{id}"))
                })
                .unwrap_or_default();
            join_nonempty(&[platform, &topic], " · ")
        }
        // Escape sequences go first: an OSC title holds a `;` that would split the command.
        "terminal" => shell_summary(&ANSI_ESCAPE.replace_all(text(&["command"]), "")),
        "process" | "process_registry" => join_nonempty(
            &[text(&["action"]), text(&["pid", "session_id", "name"])],
            " ",
        ),
        "read_file" => join_nonempty(&[text(&["path"]), &read_lines(args)], " "),
        "write_file" | "patch" => text(&["path"]).to_string(),
        "search_files" => text(&["pattern"]).to_string(),
        "web_extract" => fetch_detail(args),
        "browser_navigate" => domain(text(&["url"])).to_string(),
        "browser_click" => text(&["selector", "ref"]).to_string(),
        // The typed text may be a password: show the field and the length only.
        "browser_type" => {
            let chars = text(&["text"]).chars().count();
            join_nonempty(&[text(&["selector"]), &format!("({chars} chars)")], " ")
        }
        "browser_scroll" => text(&["direction"]).to_string(),
        "browser_press" => text(&["key"]).to_string(),
        "browser_vision" => text(&["instruction"]).to_string(),
        "todo" => join_nonempty(&[text(&["action"]), text(&["title", "id"])], " "),
        "cronjob" => join_nonempty(&[text(&["action"]), text(&["name", "id"])], " "),
        "subagents" => join_nonempty(&[text(&["action"]), text(&["id"])], " "),
        "skill_manage" => join_nonempty(&[text(&["action"]), text(&["name"])], " "),
        "send_message" => {
            let target =
                join_nonempty(&[text(&["platform"]), text(&["recipient", "channel"])], ":");
            let target = if target.is_empty() { "?" } else { &target };
            format!("{target}: \"{}\"", text(&["message"]))
        }
        "execute_code" => text(&["code"])
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_string(),
        "delegate_task" => delegate_detail(args),
        _ if name.starts_with("ha_") => {
            let service = join_nonempty(&[text(&["domain"]), text(&["service"])], ".");
            join_nonempty(&[&service, text(&["entity_id"])], " ")
        }
        // Memory, web_search, skill_view, MCP and unknown tools: the preview picks the argument.
        _ => build_tool_preview(name, args, 0).unwrap_or_default(),
    }
}

/// The first non-blank string among `keys`.
fn arg_str<'a>(args: &'a serde_json::Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|key| {
            args.get(*key)
                .and_then(|value| value.as_str())
                .filter(|text| !text.trim().is_empty())
        })
        .unwrap_or_default()
}

fn join_nonempty(parts: &[&str], separator: &str) -> String {
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(separator)
}

/// ` L356-365` style label of the lines a `read_file` call asks for.
fn read_lines(args: &serde_json::Value) -> String {
    let offset = args
        .get("offset")
        .and_then(|v| v.as_u64())
        .filter(|o| *o > 0);
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .filter(|l| *l > 1);
    match (offset, limit) {
        (Some(o), Some(l)) => format!("L{o}-{}", o.saturating_add(l - 1)),
        (Some(o), None) => format!("L{o}"),
        (None, Some(l)) => format!("L1-{l}"),
        (None, None) => String::new(),
    }
}

fn domain(url: &str) -> &str {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    rest.split('/').next().unwrap_or_default()
}

fn fetch_detail(args: &serde_json::Value) -> String {
    let urls = args.get("urls").and_then(|v| v.as_array());
    let first = urls
        .and_then(|urls| urls.first())
        .and_then(|url| url.as_str())
        .unwrap_or_else(|| arg_str(args, &["url"]));
    let more = urls.map_or(0, |urls| urls.len().saturating_sub(1));
    match more {
        0 => domain(first).to_string(),
        more => format!("{} +{more}", domain(first)),
    }
}

/// `2x: first goal… | second goal…` for a batch, the goal for a single task.
fn delegate_detail(args: &serde_json::Value) -> String {
    let Some(tasks) = args
        .get("tasks")
        .and_then(|v| v.as_array())
        .filter(|tasks| !tasks.is_empty())
    else {
        return arg_str(args, &["goal", "task"]).to_string();
    };
    let goals: Vec<String> = tasks
        .iter()
        .map(|task| {
            let goal = oneline(
                task.as_str()
                    .unwrap_or_else(|| arg_str(task, &["goal", "task"])),
            );
            let goal = if goal.is_empty() { "?" } else { &goal };
            cut_chars(goal, DELEGATE_GOAL_MAX_CHARS)
        })
        .collect();
    format!("{}x: {}", goals.len(), goals.join(" | "))
}

/// At most `max` characters; a longer text ends with `…`.
pub fn cut_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

// ---------------------------------------------------------------------------
// Row text cleaning and shell commands
// ---------------------------------------------------------------------------

static ANSI_ESCAPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)?|\x1b.").unwrap()
});

/// Only the key, token and password patterns of the redactor: the phone, card, IP and
/// e-mail patterns would mangle ports, line numbers and hosts in ordinary commands.
static ROW_REDACTOR: LazyLock<Redactor> = LazyLock::new(|| {
    let mut redactor = Redactor::new();
    redactor.patterns.retain(|pattern| {
        matches!(
            pattern.name.as_str(),
            "api_key" | "auth_token" | "password" | "url_password" | "telegram_bot_token"
        )
    });
    redactor
});

/// One line without escape sequences and control characters; the row is drawn in a terminal.
fn clean_line(text: &str) -> String {
    let plain = ANSI_ESCAPE.replace_all(text, "");
    let visible: String = plain
        .chars()
        .filter(|c| c.is_whitespace() || !c.is_control())
        .collect();
    oneline(&visible)
}

fn masked_line(text: &str) -> String {
    ROW_REDACTOR.redact(&clean_line(text))
}

const SHELL_SILENT_HEADS: &[&str] = &[
    "cd", "pushd", "popd", "export", "set", "unset", "source", ".", "true", "false", ":",
];
const SHELL_PIPE_TAIL_HEADS: &[&str] = &["head", "tail", "wc", "sort", "uniq"];

static REDIRECT_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d*(?:>>?|<)$").unwrap());
static FD_DUP_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d*(?:>&|<&)\d+$").unwrap());
static ASSIGNMENT_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_]\w*=").unwrap());
static BOUNDARY_ECHO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-{2,}|_exit=|(?:^|\s|=)\$[?{]|PIPESTATUS").unwrap());

/// The first real command of a shell line and `+ N commands` for the rest: no `cd`, no
/// redirections, no `| tail`. Same rules as the Python Hermes preview.
fn shell_summary(command: &str) -> String {
    let original = oneline(command);
    let segments = shell_segments(&original);
    if segments.len() <= 1 {
        let cleaned = drop_redirections(segments.first().unwrap_or(&original));
        return if cleaned.is_empty() {
            original
        } else {
            cleaned
        };
    }
    let core: Vec<String> = segments
        .iter()
        .map(|segment| drop_redirections(segment))
        .filter(|segment| {
            !segment.is_empty()
                && !SHELL_SILENT_HEADS.contains(&shell_head(segment).as_str())
                && !is_boundary_echo(segment)
        })
        .collect();
    match core.as_slice() {
        [] => original,
        [only] => only.clone(),
        [first, rest @ ..] => format!(
            "{first} + {} command{}",
            rest.len(),
            if rest.len() == 1 { "" } else { "s" }
        ),
    }
}

/// `(byte index, char, inside quotes)`; a quote closes unless a backslash comes before it.
fn scan_quoted(text: &str) -> Vec<(usize, char, bool)> {
    let mut quote: Option<char> = None;
    let mut previous = None;
    let mut scanned = Vec::new();
    for (index, ch) in text.char_indices() {
        let inside = match quote {
            Some(open) => {
                if ch == open && previous != Some('\\') {
                    quote = None;
                }
                true
            }
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                true
            }
            None => false,
        };
        scanned.push((index, ch, inside));
        previous = Some(ch);
    }
    scanned
}

fn shell_words(segment: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    for (_, ch, quoted) in scan_quoted(segment) {
        match words.last_mut() {
            Some(_) if !quoted && ch.is_whitespace() => words.push(String::new()),
            Some(word) => word.push(ch),
            None => {}
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

fn shell_basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or_default()
}

/// Split on unquoted `&&`, `||`, `;` and newline; a trailing `| head/tail/wc/sort/uniq` goes away.
fn shell_segments(command: &str) -> Vec<String> {
    let mut raw = vec![String::new()];
    let mut skip = false;
    for (index, ch, quoted) in scan_quoted(command) {
        let rest = &command[index..];
        if skip {
            skip = false;
        } else if !quoted && (rest.starts_with("&&") || rest.starts_with("||")) {
            raw.push(String::new());
            skip = true;
        } else if !quoted && (ch == ';' || ch == '\n') {
            raw.push(String::new());
        } else if let Some(buffer) = raw.last_mut() {
            buffer.push(ch);
        }
    }
    raw.iter()
        .map(|buffer| strip_pipe_tail(buffer.trim()))
        .filter(|segment| !segment.is_empty())
        .collect()
}

fn strip_pipe_tail(segment: &str) -> String {
    let mut words = shell_words(segment);
    let cut = (0..words.len()).find(|&i| {
        words[i] == "|"
            && words
                .get(i + 1)
                .is_some_and(|next| SHELL_PIPE_TAIL_HEADS.contains(&shell_basename(next)))
    });
    if let Some(cut) = cut {
        words.truncate(cut);
    }
    words.join(" ")
}

/// Drop `> file`, `2>> file`, `< file` and `2>&1` from a segment.
fn drop_redirections(segment: &str) -> String {
    let words = shell_words(segment);
    let mut kept: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < words.len() {
        let word = words[index].as_str();
        if REDIRECT_WORD.is_match(word) {
            index += 2; // the operator and its target
        } else {
            if !FD_DUP_WORD.is_match(word) {
                kept.push(word);
            }
            index += 1;
        }
    }
    kept.join(" ")
}

/// Command name of a segment, after leading `VAR=value` words.
fn shell_head(segment: &str) -> String {
    shell_words(segment)
        .iter()
        .find(|word| !ASSIGNMENT_WORD.is_match(word))
        .map(|word| shell_basename(word).to_string())
        .unwrap_or_default()
}

fn is_boundary_echo(segment: &str) -> bool {
    let words = shell_words(segment);
    words
        .first()
        .is_some_and(|head| shell_basename(head) == "echo")
        && BOUNDARY_ECHO.is_match(&words[1..].join(" "))
}

// ---------------------------------------------------------------------------
// Tool failure detection
// ---------------------------------------------------------------------------

/// Tools whose output is the user's data (command output, file text, code output, fetched
/// pages), not a report of the tool: a JSON `error` inside it is no failure of the call.
const DATA_TOOLS: &[&str] = &[
    "terminal",
    "read_file",
    "execute_code",
    "process",
    "web_extract",
];

/// Start of the result text for a tool call that was abandoned by an interrupt.
pub const TOOL_CANCELLED_PREFIX: &str = "[Tool execution cancelled";

/// Why a call failed: None for a success or a call that still runs. hermes-rs wraps tool
/// output as `{"result":"..."}`; the checks look at the inner text.
fn tool_failure(
    name: &str,
    result: Option<&str>,
    is_error: bool,
    line: fn(&str) -> String,
) -> Option<String> {
    let text = result.map(inner_result).unwrap_or_default();

    if text.starts_with(TOOL_CANCELLED_PREFIX) {
        return Some("cancelled".to_string());
    }
    if let Some(code) = failed_exit_code(name, &text) {
        return Some(format!("exit {code}"));
    }
    if is_error || !DATA_TOOLS.contains(&name) {
        let data = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .filter(|value| value.is_object());
        if let Some(message) = data.as_ref().and_then(json_error) {
            return Some(failure_text(&message, line));
        }
    }
    is_error.then(|| failure_text(&text, line))
}

/// The exit code of a command that failed, from the result of the tool that ran it. The call
/// itself worked, so the result is no error.
pub fn failed_exit_code(name: &str, result: &str) -> Option<i64> {
    let text = inner_result(result);
    let code = match name {
        "terminal" => exit_code_line(&text),
        "execute_code" | "process_registry" => json_exit_code(&text),
        _ => None,
    };
    code.filter(|code| *code != 0)
}

/// The error that a tool reports in its result: the tool registry returns each failed call as
/// `{"error":"..."}`. The output of a data tool can hold an `error` of its own, so there only
/// an object with nothing but the error counts.
pub fn reported_error(name: &str, result: &str) -> Option<String> {
    let is_data = DATA_TOOLS.contains(&name);
    let text = if is_data {
        result.to_string()
    } else {
        inner_result(result)
    };
    let data = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    if is_data && data.as_object()?.len() != 1 {
        return None;
    }
    json_error(&data)
}

/// The inner text of `{"result":"..."}`, else the text as it is.
fn inner_result(result: &str) -> String {
    serde_json::from_str::<serde_json::Value>(result)
        .ok()
        .and_then(|value| value.get("result")?.as_str().map(str::to_string))
        .unwrap_or_else(|| result.to_string())
}

/// N of a last line `[exit code: N]` (written by the terminal tool for a non-zero exit).
fn exit_code_line(text: &str) -> Option<i64> {
    text.trim_end()
        .lines()
        .next_back()?
        .strip_prefix("[exit code: ")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

/// N of the `exit_code` field in the JSON answer of `execute_code`.
fn json_exit_code(text: &str) -> Option<i64> {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()?
        .get("exit_code")?
        .as_i64()
}

/// The message of a JSON object with a top-level `error` or `success: false`.
fn json_error(data: &serde_json::Value) -> Option<String> {
    let message = match data.get("error") {
        Some(serde_json::Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
        Some(serde_json::Value::Object(error)) => Some(error_object_reason(error)),
        _ => None,
    };
    let failed = data.get("success") == Some(&serde_json::Value::Bool(false));
    match message {
        Some(message) => Some(message),
        None if failed => Some(arg_str(data, &["message"]).to_string()),
        None => None,
    }
}

/// Reason of an `error` object: its `message`, else its `code` (text or number), else the
/// compact JSON of the object.
fn error_object_reason(error: &serde_json::Map<String, serde_json::Value>) -> String {
    let message = error
        .get("message")
        .and_then(|message| message.as_str())
        .filter(|message| !message.trim().is_empty())
        .map(str::to_string);
    let code = match error.get("code") {
        Some(serde_json::Value::String(code)) if !code.trim().is_empty() => Some(code.clone()),
        Some(serde_json::Value::Number(code)) => Some(code.to_string()),
        _ => None,
    };
    message
        .or(code)
        .unwrap_or_else(|| serde_json::to_string(error).unwrap_or_default())
}

/// First line of an error text, made by `line` and cut to `FAILURE_MAX_CHARS`.
fn failure_text(text: &str, line: fn(&str) -> String) -> String {
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    cut_chars(&line(first), FAILURE_MAX_CHARS)
}

// ---------------------------------------------------------------------------
// Usage / stats formatting
// ---------------------------------------------------------------------------

/// Format usage statistics for display.
pub fn format_usage_stats(
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cost_usd: Option<f64>,
    duration_secs: Option<f64>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Model: {}", model);
    let _ = writeln!(out, "  Input tokens:  {}", format_token_count(input_tokens));
    let _ = writeln!(
        out,
        "  Output tokens: {}",
        format_token_count(output_tokens)
    );
    let _ = writeln!(
        out,
        "  Total tokens:  {}",
        format_token_count(input_tokens + output_tokens)
    );
    if let Some(cost) = cost_usd {
        let _ = writeln!(out, "  Cost: {}", format_cost(cost));
    }
    if let Some(dur) = duration_secs {
        let _ = writeln!(out, "  Duration: {}", format_duration_compact(dur));
    }
    out
}

/// Format a token count compactly (e.g. 1.5K, 2.3M).
pub fn format_token_count(value: u64) -> String {
    if value < 1_000 {
        return value.to_string();
    }
    if value >= 1_000_000_000 {
        let scaled = value as f64 / 1_000_000_000.0;
        return format!("{:.1}B", scaled);
    }
    if value >= 1_000_000 {
        let scaled = value as f64 / 1_000_000.0;
        return format!("{:.1}M", scaled);
    }
    let scaled = value as f64 / 1_000.0;
    if scaled < 10.0 {
        format!("{:.2}K", scaled)
    } else if scaled < 100.0 {
        format!("{:.1}K", scaled)
    } else {
        format!("{:.0}K", scaled)
    }
}

/// Format a cost in USD for human display.
pub fn format_cost(usd: f64) -> String {
    if usd == 0.0 {
        "included".to_string()
    } else if usd < 0.01 {
        format!("~${:.4}", usd)
    } else if usd < 1.0 {
        format!("~${:.2}", usd)
    } else {
        format!("~${:.2}", usd)
    }
}

/// Format a duration compactly.
pub fn format_duration_compact(seconds: f64) -> String {
    if seconds < 60.0 {
        format!("{:.0}s", seconds)
    } else if seconds < 3600.0 {
        format!("{:.0}m", seconds / 60.0)
    } else if seconds < 86400.0 {
        let hours = seconds / 3600.0;
        let remaining_min = ((seconds % 3600.0) / 60.0) as u32;
        if remaining_min > 0 {
            format!("{}h {}m", hours as u32, remaining_min)
        } else {
            format!("{}h", hours as u32)
        }
    } else {
        format!("{:.1}d", seconds / 86400.0)
    }
}

// ---------------------------------------------------------------------------
// Context pressure display
// ---------------------------------------------------------------------------

/// Build a formatted context pressure line for CLI display.
pub fn format_context_pressure(
    compaction_progress: f64,
    threshold_tokens: u64,
    threshold_percent: f64,
    compression_enabled: bool,
) -> String {
    let pct_int = (compaction_progress * 100.0).min(100.0) as u32;
    let filled = ((compaction_progress * BAR_WIDTH as f64) as usize).min(BAR_WIDTH);
    let bar: String = std::iter::repeat_n(BAR_FILLED, filled)
        .chain(std::iter::repeat_n(BAR_EMPTY, BAR_WIDTH - filled))
        .collect();

    let threshold_k = if threshold_tokens >= 1000 {
        format!("{}k", threshold_tokens / 1000)
    } else {
        threshold_tokens.to_string()
    };
    let threshold_pct_int = (threshold_percent * 100.0) as u32;

    let hint = if compression_enabled {
        "compaction approaching"
    } else {
        "no auto-compaction"
    };

    format!(
        "  {BOLD}{YELLOW}⚠ context {} {}% to compaction{ANSI_RESET}  {DIM}{} threshold ({}%) · {}{ANSI_RESET}",
        bar, pct_int, threshold_k, threshold_pct_int, hint,
    )
}

/// Build a plain-text context pressure notification for messaging platforms.
pub fn format_context_pressure_gateway(
    compaction_progress: f64,
    threshold_percent: f64,
    compression_enabled: bool,
) -> String {
    let pct_int = (compaction_progress * 100.0).min(100.0) as u32;
    let filled = ((compaction_progress * BAR_WIDTH as f64) as usize).min(BAR_WIDTH);
    let bar: String = std::iter::repeat_n(BAR_FILLED, filled)
        .chain(std::iter::repeat_n(BAR_EMPTY, BAR_WIDTH - filled))
        .collect();

    let threshold_pct_int = (threshold_percent * 100.0) as u32;
    let hint = if compression_enabled {
        format!(
            "Context compaction approaching (threshold: {}% of window).",
            threshold_pct_int
        )
    } else {
        "Auto-compaction is disabled — context may be truncated.".to_string()
    };

    format!("⚠️ Context: {} {}% to compaction\n{}", bar, pct_int, hint)
}

// ---------------------------------------------------------------------------
// Progress bar
// ---------------------------------------------------------------------------

/// Format a simple progress bar.
pub fn format_progress_bar(current: u64, total: u64, width: usize) -> String {
    if total == 0 {
        return format!("[{}]", " ".repeat(width));
    }
    let ratio = (current as f64 / total as f64).min(1.0);
    let filled = (ratio * width as f64) as usize;
    let empty = width - filled;
    format!(
        "[{}{}] {:.0}%",
        "█".repeat(filled),
        "░".repeat(empty),
        ratio * 100.0
    )
}

// ---------------------------------------------------------------------------
// Inline diff rendering
// ---------------------------------------------------------------------------

/// Render unified diff lines in Hermes' inline transcript style.
pub fn render_inline_unified_diff(diff: &str) -> Vec<String> {
    let mut rendered: Vec<String> = Vec::new();
    let mut from_file: Option<String> = None;

    for raw_line in diff.lines() {
        if let Some(rest) = raw_line.strip_prefix("--- ") {
            from_file = Some(rest.trim().to_string());
            continue;
        }
        if let Some(rest) = raw_line.strip_prefix("+++ ") {
            let to_file = rest.trim();
            if from_file.is_some() || !to_file.is_empty() {
                rendered.push(format!(
                    "{}{} → {}{}",
                    DIFF_FILE,
                    from_file.as_deref().unwrap_or("a/?"),
                    to_file,
                    ANSI_RESET,
                ));
            }
            from_file = None;
            continue;
        }
        if raw_line.starts_with("@@") {
            rendered.push(format!("{}{}{}", DIFF_HUNK, raw_line, ANSI_RESET));
        } else if raw_line.starts_with('-') {
            rendered.push(format!("{}{}{}", DIFF_MINUS, raw_line, ANSI_RESET));
        } else if raw_line.starts_with('+') {
            rendered.push(format!("{}{}{}", DIFF_PLUS, raw_line, ANSI_RESET));
        } else if raw_line.starts_with(' ') {
            rendered.push(format!("{}{}{}", DIFF_DIM, raw_line, ANSI_RESET));
        } else if !raw_line.is_empty() {
            rendered.push(raw_line.to_string());
        }
    }

    rendered
}

// ---------------------------------------------------------------------------
// Model response formatting
// ---------------------------------------------------------------------------

/// Format a model response for terminal display.
pub fn format_model_response(content: &str, reasoning: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(reasoning) = reasoning {
        if !reasoning.is_empty() {
            let _ = writeln!(out, "{}💭 Reasoning:{}", DIM, ANSI_RESET);
            for line in reasoning.lines() {
                let _ = writeln!(out, "{}  {}{}", DIM, line, ANSI_RESET);
            }
            let _ = writeln!(out);
        }
    }
    out.push_str(content);
    out
}

// ---------------------------------------------------------------------------
// Kawaii spinner frames
// ---------------------------------------------------------------------------

/// Spinner frame sets.
pub mod spinners {
    pub const DOTS: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    pub const BOUNCE: &[&str] = &["⠁", "⠂", "⠄", "⡀", "⢀", "⠠", "⠐", "⠈"];
    pub const GROW: &[&str] = &[
        "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█", "▇", "▆", "▅", "▄", "▃", "▂",
    ];
    pub const STAR: &[&str] = &["✶", "✷", "✸", "✹", "✺", "✹", "✸", "✷"];
    pub const PULSE: &[&str] = &["◜", "◠", "◝", "◞", "◡", "◟"];

    pub const KAWAII_WAITING: &[&str] = &["(｡◕‿◕｡)", "(◕‿◕✿)", "٩(◕‿◕｡)۶", "(✿◠‿◠)", "( ˘▽˘)っ"];

    pub const KAWAII_THINKING: &[&str] = &["(｡•́︿•̀｡)", "(◔_◔)", "(¬‿¬)", "( •_•)>⌐■-■", "(⌐■_■)"];

    pub const THINKING_VERBS: &[&str] = &[
        "pondering",
        "contemplating",
        "musing",
        "cogitating",
        "ruminating",
        "deliberating",
        "mulling",
        "reflecting",
        "processing",
        "reasoning",
    ];
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn oneline(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate(text: impl Into<String>, max: usize) -> String {
    let mut text = text.into();
    if max > 0 && text.char_indices().nth(max).is_some() {
        if let Some((end, _)) = text.char_indices().nth(max.saturating_sub(3)) {
            text.truncate(end);
        }
        text.push_str(&"..."[..max.min(3)]);
    }
    text
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn test_format_token_count() {
        assert_eq!(format_token_count(500), "500");
        assert_eq!(format_token_count(1500), "1.50K");
        assert_eq!(format_token_count(15000), "15.0K");
        assert_eq!(format_token_count(150000), "150K");
        assert_eq!(format_token_count(1500000), "1.5M");
    }

    #[test]
    fn test_format_cost() {
        assert_eq!(format_cost(0.0), "included");
        assert_eq!(format_cost(0.001), "~$0.0010");
        assert_eq!(format_cost(0.50), "~$0.50");
        assert_eq!(format_cost(3.15), "~$3.15");
    }

    #[test]
    fn test_format_duration_compact() {
        assert_eq!(format_duration_compact(30.0), "30s");
        assert_eq!(format_duration_compact(120.0), "2m");
        assert_eq!(format_duration_compact(7200.0), "2h");
    }

    #[test]
    fn test_format_progress_bar() {
        let bar = format_progress_bar(50, 100, 10);
        assert!(bar.contains("50%"));
    }

    #[test]
    fn test_build_tool_preview() {
        for args in [
            serde_json::json!({"task":"work"}),
            serde_json::json!({"tasks":[{"task":"work"}]}),
        ] {
            assert!(build_tool_preview("delegate_task", &args, 0)
                .unwrap()
                .contains("work"));
        }
        let query = serde_json::json!({"action":"result","id":"child"});
        assert_eq!(
            build_tool_preview("subagents", &query, 0).as_deref(),
            Some("result child")
        );
        let args = serde_json::json!({"command": "ls -la"});
        let preview = build_tool_preview("terminal", &args, 0);
        assert_eq!(preview, Some("ls -la".to_string()));
    }

    #[test]
    fn test_build_tool_preview_truncates_by_chars() {
        let args = serde_json::json!({"command": "ёжик 🦀 работает"});
        assert_eq!(
            build_tool_preview("terminal", &args, 6).as_deref(),
            Some("ёжи...")
        );
        assert_eq!(
            build_tool_preview("terminal", &args, 2).as_deref(),
            Some("..")
        );
        let args = serde_json::json!({"path": "🦀.rs"});
        assert_eq!(
            build_tool_preview("read_file", &args, 4).as_deref(),
            Some("🦀.rs")
        );
    }

    #[test]
    fn test_build_tool_preview_special_cases_cut_on_character_boundaries() {
        let session_id = format!("a{}", "🦀".repeat(20));
        let args = serde_json::json!({"action": "poll", "session_id": session_id});
        assert_eq!(
            build_tool_preview("process", &args, 60).unwrap(),
            format!("poll a{}", "🦀".repeat(15))
        );
        let args =
            serde_json::json!({"action": "add", "target": "user", "content": "🦀".repeat(30)});
        assert_eq!(
            build_tool_preview("memory", &args, 60).unwrap(),
            format!("+user: \"{}...\"", "🦀".repeat(22))
        );
    }

    #[test]
    fn format_tool_result_cuts_on_character_boundary() {
        let text = "Привет, мир";
        // Byte 5 is inside the third letter.
        let cut = format_tool_result(text, 5);
        assert_eq!(cut, format!("Пр... ({} chars)", text.len()));
        assert_eq!(format_tool_result(text, 0), text);
        assert_eq!(format_tool_result(text, 100), text);
    }

    #[test]
    fn test_build_tool_preview_todo() {
        let args = serde_json::json!({"todos": [{"id": "1"}, {"id": "2"}], "merge": true});
        let preview = build_tool_preview("todo", &args, 0);
        assert_eq!(preview, Some("updating 2 task(s)".to_string()));
    }

    #[test]
    fn topic_row_omits_report_body() {
        let args = json!({"channel":"telegram:42:7","message":"private"});
        assert_eq!(tool_detail("send_message", &args), "telegram · #7");
    }

    #[test]
    fn tool_row_table() {
        let long_ru = "echo \"Привет, мир! Это очень длинная команда на русском языке, которая заведомо длиннее восьмидесяти символов и не должна обрезаться\"";
        let ok = Some(r#"{"result":"ok"}"#);
        let cases = vec![
            (
                "terminal",
                json!({"command": "ls -la"}),
                Some(r#"{"result":"total 0"}"#),
                false,
                "💻",
                "$",
                "ls -la".to_string(),
                None,
            ),
            (
                "terminal",
                json!({"command": long_ru}),
                Some("{\"result\":\"нет такого файла\\n[exit code: 2]\"}"),
                false,
                "💻",
                "$",
                long_ru.to_string(),
                Some("exit 2"),
            ),
            (
                "terminal",
                json!({"command": "cd /tmp && cargo test 2>&1 | tail -5 && ls"}),
                None,
                false,
                "💻",
                "$",
                "cargo test + 1 command".to_string(),
                None,
            ),
            (
                "read_file",
                json!({"path": "/src/lib.rs", "offset": 356, "limit": 10}),
                ok,
                false,
                "📖",
                "Read",
                "/src/lib.rs L356-365".to_string(),
                None,
            ),
            (
                "read_file",
                json!({"path": "/src/lib.rs"}),
                ok,
                false,
                "📖",
                "Read",
                "/src/lib.rs".to_string(),
                None,
            ),
            (
                "write_file",
                json!({"path": "a/b.txt", "content": "x"}),
                ok,
                false,
                "\u{270D}\u{FE0F}",
                "Write",
                "a/b.txt".to_string(),
                None,
            ),
            (
                "patch",
                json!({"path": "a/b.txt"}),
                ok,
                false,
                "🔧",
                "Patch",
                "a/b.txt".to_string(),
                None,
            ),
            (
                "search_files",
                json!({"pattern": "fn main", "target": "content"}),
                ok,
                false,
                "🔎",
                "Grep",
                "fn main".to_string(),
                None,
            ),
            (
                "search_files",
                json!({"pattern": "*.rs", "target": "files"}),
                ok,
                false,
                "🔎",
                "Find",
                "*.rs".to_string(),
                None,
            ),
            (
                "web_search",
                json!({"query": "rust unicode width"}),
                ok,
                false,
                "🔍",
                "Search",
                "rust unicode width".to_string(),
                None,
            ),
            (
                "web_extract",
                json!({"urls": ["https://example.com/a/b", "https://rust-lang.org"]}),
                ok,
                false,
                "📄",
                "Fetch",
                "example.com +1".to_string(),
                None,
            ),
            (
                "delegate_task",
                json!({"goal": "Fix the bug"}),
                ok,
                false,
                "🔀",
                "Delegate",
                "Fix the bug".to_string(),
                None,
            ),
            (
                "delegate_task",
                json!({"tasks": [{"goal": "Первая цель очень длинная для сокращения до тридцати символов"}, {"task": "second"}]}),
                ok,
                false,
                "🔀",
                "Delegate",
                "2x: Первая цель очень длинная для… | second".to_string(),
                None,
            ),
            (
                "todo",
                json!({"action": "add", "title": "Купить молоко"}),
                ok,
                false,
                "📋",
                "Plan",
                "add Купить молоко".to_string(),
                None,
            ),
            (
                "process",
                json!({"action": "poll", "pid": "42"}),
                ok,
                false,
                "\u{2699}\u{FE0F}",
                "Process",
                "poll 42".to_string(),
                None,
            ),
            (
                "send_message",
                json!({"platform": "telegram", "recipient": "123", "message": "hi"}),
                ok,
                false,
                "📨",
                "Send",
                "telegram:123: \"hi\"".to_string(),
                None,
            ),
            (
                "cronjob",
                json!({"action": "create", "name": "nightly"}),
                ok,
                false,
                "⏰",
                "Cron",
                "create nightly".to_string(),
                None,
            ),
            (
                "subagents",
                json!({"action": "result", "id": "a1"}),
                ok,
                false,
                "👥",
                "Subagents",
                "result a1".to_string(),
                None,
            ),
            (
                "memory",
                json!({"action": "add", "target": "user", "content": "likes tea"}),
                ok,
                false,
                "🧠",
                "Memory",
                "+user: \"likes tea\"".to_string(),
                None,
            ),
            (
                "mcp__docs__lookup",
                json!({"query": "rust"}),
                ok,
                false,
                "🔌",
                "mcp__docs__lookup",
                "rust".to_string(),
                None,
            ),
            (
                "custom_tool",
                json!({"query": "test"}),
                ok,
                false,
                "⚡",
                "custom_tool",
                "test".to_string(),
                None,
            ),
            (
                "ha_call_service",
                json!({"domain": "light", "service": "turn_on", "entity_id": "light.kitchen"}),
                ok,
                false,
                "🏠",
                "Home",
                "light.turn_on light.kitchen".to_string(),
                None,
            ),
            (
                "clarify",
                json!({"question": "Which one?"}),
                ok,
                false,
                "❓",
                "Ask",
                "Which one?".to_string(),
                None,
            ),
            (
                "execute_code",
                json!({"code": "\n print(1)\nprint(2)"}),
                ok,
                false,
                "🐍",
                "Exec",
                "print(1)".to_string(),
                None,
            ),
            (
                "browser_type",
                json!({"selector": "#pass", "text": "hunter2"}),
                ok,
                false,
                "🔤",
                "Type",
                "#pass (7 chars)".to_string(),
                None,
            ),
            (
                "browser_navigate",
                json!({"url": "https://example.com/login?next=/"}),
                ok,
                false,
                "🌐",
                "Navigate",
                "example.com".to_string(),
                None,
            ),
        ];
        for (name, args, result, is_error, emoji, verb, detail, failure) in cases {
            let row = tool_row(name, &args, result, is_error);
            let expected = ToolRow {
                emoji,
                verb: verb.to_string(),
                detail,
                failure: failure.map(str::to_string),
            };
            assert_eq!(row, expected, "{name} {args}");
        }
    }

    #[test]
    fn tool_row_failures() {
        let fail = |name: &str, result: Option<&str>, is_error: bool| {
            tool_row(name, &json!({}), result, is_error).failure
        };
        let some = |text: &str| Some(text.to_string());
        // Wrapped terminal output with a last exit line and a negative code.
        assert_eq!(
            fail(
                "terminal",
                Some("{\"result\":\"x\\n[exit code: 127]\"}"),
                false
            ),
            some("exit 127")
        );
        assert_eq!(
            fail("terminal", Some("x\n[exit code: -1]\n"), true),
            some("exit -1")
        );
        // A background command that failed; one that runs has no code.
        assert_eq!(
            fail("process_registry", Some(r#"{"exit_code":3}"#), false),
            some("exit 3")
        );
        assert_eq!(
            fail("process_registry", Some(r#"{"exit_code":null}"#), false),
            None
        );
        // The code comes only from the last line: a JSON `exit_code` is the user's data.
        assert_eq!(
            fail("terminal", Some(r#"{"exit_code":3,"stdout":""}"#), false),
            None
        );
        assert_eq!(
            fail("terminal", Some(r#"{"result":"{\"exit_code\":1}"}"#), false),
            None
        );
        assert_eq!(
            fail(
                "terminal",
                Some("{\"result\":\"ok\\n[exit code: 0]\"}"),
                false
            ),
            None
        );
        // Output of the user's data tools is not a report: a JSON error inside it is no failure.
        let wrapped_error = r#"{"result":"{\"error\":\"not found\"}"}"#;
        for name in [
            "terminal",
            "read_file",
            "execute_code",
            "process",
            "web_extract",
        ] {
            assert_eq!(fail(name, Some(wrapped_error), false), None, "{name}");
            assert_eq!(
                fail(name, Some(r#"{"result":"{\"success\":false}"}"#), false),
                None,
                "{name}"
            );
            // The flag of the agent loop makes the outer JSON a report again.
            assert_eq!(
                fail(name, Some(r#"{"error":"boom"}"#), true),
                some("boom"),
                "{name}"
            );
        }
        assert_eq!(
            fail("terminal", Some(r#"{"result":"{\"error\":\"x\"}"}"#), true),
            some("x")
        );
        // A JSON error: string, object with a message, success false.
        assert_eq!(
            fail(
                "web_search",
                Some(r#"{"error":"File not found: x"}"#),
                false
            ),
            some("File not found: x")
        );
        assert_eq!(
            fail(
                "web_search",
                Some(
                    r#"{"result":"{\"success\":false,\"error\":{\"message\":\"rate limited\\nretry\"}}"}"#
                ),
                false
            ),
            some("rate limited")
        );
        assert_eq!(
            fail(
                "patch",
                Some(r#"{"success":false,"message":"no match"}"#),
                false
            ),
            some("no match")
        );
        assert_eq!(fail("patch", Some(r#"{"success":false}"#), false), some(""));
        // The flag without anything else: the first line of the text, or an empty reason.
        assert_eq!(
            fail("patch", Some("Error: old_string not found\nline 2"), true),
            some("Error: old_string not found")
        );
        assert_eq!(fail("patch", Some(""), true), some(""));
        assert_eq!(fail("patch", None, true), some(""));
        // A word "error" in a successful text is not a failure.
        assert_eq!(
            fail("terminal", Some(r#"{"result":"0 errors found"}"#), false),
            None
        );
        assert_eq!(
            fail("web_search", Some("Error handling in Rust"), false),
            None
        );
        assert_eq!(
            fail("web_search", Some(r#"{"error":null,"data":1}"#), false),
            None
        );
        assert_eq!(fail("web_search", None, false), None);
        // Cut to 80 characters on a character boundary, redacted, without escape codes.
        let long = fail(
            "patch",
            Some(&format!("{{\"error\":\"{}\"}}", "x".repeat(100))),
            false,
        )
        .unwrap();
        assert_eq!(long, format!("{}…", "x".repeat(79)));
        let russian = fail(
            "patch",
            Some(&format!("{{\"error\":\"{}\"}}", "ошибка ".repeat(20))),
            false,
        )
        .unwrap();
        assert_eq!(russian.chars().count(), 80);
        assert!(russian.ends_with('…'));
        assert_eq!(
            fail("patch", Some("failed with password=hunter2222"), true),
            some("failed with password=hunter2222")
        );
        assert_eq!(
            fail("patch", Some("\u{1b}[31mbad\u{1b}[0m"), true),
            some("bad")
        );
    }

    #[test]
    fn tool_row_execute_code_exit_code() {
        let fail = |result: &str| tool_row("execute_code", &json!({}), Some(result), false).failure;
        let some = |text: &str| Some(text.to_string());
        // The answer of the tool is JSON; the number comes from `exit_code`, raw or wrapped.
        assert_eq!(
            fail(r#"{"exit_code":1,"stdout":"","stderr":"boom","language":"python"}"#),
            some("exit 1")
        );
        assert_eq!(
            fail(r#"{"result":"{\"exit_code\":-1,\"stdout\":\"\"}"}"#),
            some("exit -1")
        );
        assert_eq!(fail(r#"{"exit_code":0,"stdout":"ok"}"#), None);
        // A JSON `error` in `stdout` is the user's data, not a failure of the call.
        assert_eq!(
            fail(r#"{"exit_code":0,"stdout":"{\"error\":\"x\"}"}"#),
            None
        );
        assert_eq!(fail(r#"{"stdout":"no code"}"#), None);
        assert_eq!(fail(r#"{"exit_code":"1"}"#), None);
        // Other tools do not read `exit_code` from JSON.
        let other = tool_row("web_search", &json!({}), Some(r#"{"exit_code":1}"#), false);
        assert_eq!(other.failure, None);
    }

    #[test]
    fn tool_row_cancelled_call() {
        let text =
            format!("{TOOL_CANCELLED_PREFIX} — terminal was abandoned: interrupt requested]");
        for name in ["terminal", "execute_code", "read_file", "web_search"] {
            for is_error in [true, false] {
                let row = tool_row(name, &json!({}), Some(&text), is_error);
                assert_eq!(
                    row.failure.as_deref(),
                    Some("cancelled"),
                    "{name} {is_error}"
                );
            }
        }
        let wrapped = serde_json::json!({ "result": text }).to_string();
        let row = tool_row("terminal", &json!({}), Some(&wrapped), false);
        assert_eq!(row.failure.as_deref(), Some("cancelled"));
        let row = tool_row(
            "terminal",
            &json!({"command": "sleep 99"}),
            Some(&text),
            false,
        );
        assert_eq!(
            row.plain(Some(Duration::from_millis(1900))),
            "✗ $ sleep 99  1.9s [cancelled]"
        );
        // Text that only mentions the prefix later is an ordinary result.
        let later = format!("note: {TOOL_CANCELLED_PREFIX} earlier");
        assert_eq!(
            tool_row("web_search", &json!({}), Some(&later), false).failure,
            None
        );
    }

    #[test]
    fn tool_row_error_object_without_message() {
        let fail = |result: &str| tool_row("web_search", &json!({}), Some(result), false).failure;
        let some = |text: &str| Some(text.to_string());
        assert_eq!(fail(r#"{"error":{"code":404}}"#), some("404"));
        assert_eq!(fail(r#"{"error":{"code":"E_RATE"}}"#), some("E_RATE"));
        assert_eq!(
            fail(r#"{"error":{"message":"no luck","code":7}}"#),
            some("no luck")
        );
        // A message that is no string does not hide the code.
        assert_eq!(fail(r#"{"error":{"message":{"a":1},"code":7}}"#), some("7"));
        assert_eq!(fail(r#"{"error":{"message":"","code":8}}"#), some("8"));
        // Neither a message nor a code: the compact JSON of the object.
        assert_eq!(
            fail(r#"{"error":{"status": 500}}"#),
            some(r#"{"status":500}"#)
        );
        assert_eq!(
            fail(r#"{"error":{"message":{"a":1}}}"#),
            some(r#"{"message":{"a":1}}"#)
        );
        assert_eq!(fail(r#"{"error":{}}"#), some("{}"));
    }

    #[test]
    fn only_the_masked_row_hides_a_telegram_bot_token() {
        // A made-up token of the Bot API shape: id, colon, 35 characters.
        let token = "123456789:AAH-abcdefghijklmnopqrstuvwxyz012345";
        let command = format!("curl https://api.telegram.org/bot{token}/getMe");
        let args = json!({ "command": command });
        assert_eq!(tool_row("terminal", &args, None, false).detail, command);
        assert_eq!(
            masked_tool_row("terminal", &args, None, false).detail,
            "curl https://api.telegram.org/[REDACTED_BOT_TOKEN]/getMe"
        );
        // The failure text of a row is made the same way.
        let error = format!("GET /bot{token}/getMe failed");
        let raw = tool_row("web_search", &json!({}), Some(&error), true);
        assert_eq!(raw.failure, Some(error.clone()));
        let masked = masked_tool_row("web_search", &json!({}), Some(&error), true);
        assert_eq!(
            masked.failure.as_deref(),
            Some("GET /[REDACTED_BOT_TOKEN]/getMe failed")
        );
        // Ordinary commands stay as they are.
        for command in [
            "ssh -p 22 host:8080",
            "curl http://localhost:11434/api",
            "git log abc1234..def5678",
            "git diff 1234567..7654321",
            "git show 1234567:src/main.rs",
            "docker pull img@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "date -d 12:30",
            "rg foo file.rs:123456",
            "echo 1234567:short",
            "aws sns publish --topic-arn arn:aws:sns:us-east-1:123456789012:order-events-production-eu",
        ] {
            let row = masked_tool_row("terminal", &json!({ "command": command }), None, false);
            assert_eq!(row.detail, command);
        }
    }

    #[test]
    fn a_row_is_cleaned_and_the_masked_row_hides_a_key() {
        let args =
            json!({"command": "echo \u{1b}[31mred\u{1b}[0m\tx\u{7}\nok \u{1b}]0;title\u{7}end"});
        assert_eq!(
            tool_row("terminal", &args, None, false).detail,
            "echo red x ok end"
        );
        let args = json!({"command": "curl -H 'Authorization: Bearer abcdefghijklmnopqrstuvwxyz012345' http://10.0.0.1:8080/x"});
        let raw = tool_row("terminal", &args, None, false).detail;
        assert!(
            raw.contains("Bearer abcdefghijklmnopqrstuvwxyz012345"),
            "{raw}"
        );
        let detail = masked_tool_row("terminal", &args, None, false).detail;
        assert!(detail.contains("[REDACTED_TOKEN]"), "{detail}");
        assert!(!detail.contains("abcdefghijklmnopqrstuvwxyz"), "{detail}");
        // Only key patterns apply: an IP address and a port stay.
        assert!(detail.contains("10.0.0.1:8080"), "{detail}");
        assert_eq!(
            tool_row("bad\u{1b}[31m", &json!({}), None, false).verb,
            "bad"
        );
    }

    #[test]
    fn shell_summary_drops_plumbing() {
        assert_eq!(shell_summary(""), "");
        assert_eq!(shell_summary("cd /tmp"), "cd /tmp");
        assert_eq!(
            shell_summary("cd /tmp && cargo test 2>&1 | tail -5"),
            "cargo test"
        );
        assert_eq!(shell_summary("cat a.txt > out.txt"), "cat a.txt");
        assert_eq!(shell_summary("ls | grep x | tail -3"), "ls | grep x");
        assert_eq!(shell_summary("a && b || c"), "a + 2 commands");
        assert_eq!(
            shell_summary("echo '&& kept' && ls"),
            "echo '&& kept' + 1 command"
        );
        assert_eq!(shell_summary("make\n\ncargo test"), "make cargo test");
    }

    #[test]
    fn tool_row_emoji_are_two_cells_wide() {
        let emoji = TOOL_STYLES.iter().map(|(_, emoji, _)| *emoji).chain([
            MCP_EMOJI,
            HOME_EMOJI,
            UNKNOWN_EMOJI,
        ]);
        for emoji in emoji {
            assert_eq!(UnicodeWidthStr::width(emoji), 2, "{emoji}");
        }
        for (name, _, verb) in TOOL_STYLES {
            assert!(
                *verb == "$" || verb.chars().next().is_some_and(char::is_uppercase),
                "{name}: {verb}"
            );
            assert_eq!(
                TOOL_STYLES
                    .iter()
                    .filter(|(other, _, _)| other == name)
                    .count(),
                1
            );
        }
    }

    #[test]
    fn tool_seconds_formats_short_and_long_calls() {
        let secs = |ms: u64| tool_seconds(Duration::from_millis(ms));
        assert_eq!(secs(99), None);
        assert_eq!(secs(100).as_deref(), Some("0.1s"));
        assert_eq!(secs(400).as_deref(), Some("0.4s"));
        assert_eq!(secs(12_340).as_deref(), Some("12.3s"));
        assert_eq!(secs(59_960).as_deref(), Some("1m 0s"));
        assert_eq!(secs(125_000).as_deref(), Some("2m 5s"));
    }

    #[test]
    fn tool_row_plain_with_and_without_time() {
        let args = json!({"command": "ls"});
        let ok = tool_row("terminal", &args, Some(r#"{"result":"a"}"#), false);
        assert_eq!(ok.plain(Some(Duration::from_millis(400))), "💻 $ ls  0.4s");
        assert_eq!(ok.plain(Some(Duration::from_millis(50))), "💻 $ ls");
        assert_eq!(ok.plain(None), "💻 $ ls");
        let failed = tool_row(
            "terminal",
            &args,
            Some("{\"result\":\"a\\n[exit code: 1]\"}"),
            false,
        );
        assert_eq!(
            failed.plain(Some(Duration::from_millis(400))),
            "✗ $ ls  0.4s [exit 1]"
        );
        assert_eq!(failed.plain(None), "✗ $ ls [exit 1]");
        let no_text = tool_row("browser_back", &json!({}), None, true);
        assert_eq!(no_text.plain(Some(Duration::from_secs(3))), "✗ Back  3.0s");
    }
}
