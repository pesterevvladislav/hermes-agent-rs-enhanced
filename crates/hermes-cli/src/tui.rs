//! Terminal UI using ratatui + crossterm (Requirement 9.1-9.6).
//!
//! Implements the interactive terminal interface with:
//! - Message history rendering (9.1, 9.4)
//! - Input area with slash command auto-completion (9.2)
//! - Ctrl+C interrupt for tool execution (9.3)
//! - Streaming output display (9.5)
//! - Status bar with model/session info (9.6)
//! - Theme/skin engine support (9.8)

use std::collections::VecDeque;

use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, KeyEvent,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Position;
use ratatui::Frame;
use tokio::sync::{broadcast, mpsc};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use hermes_core::StreamChunk;
use hermes_tools::tools::todo::{TodoSnapshot, TodoSnapshotItem};

use crate::app::App;
use crate::theme::Theme;

/// A paste over this many lines, or this many characters, collapses to a chip.
const PASTE_COLLAPSE_LINES: usize = 5;
const PASTE_COLLAPSE_CHARS: usize = 2000;
/// Characters kept from the head and the tail of a collapsed paste.
const PASTE_HEAD: usize = 16;
const PASTE_TAIL: usize = 28;
/// Rows of the message queue shown at once (reference `QUEUE_WINDOW`).
pub const QUEUE_WINDOW: usize = 3;

/// A slash command. It never interrupts a turn by itself.
pub(crate) fn is_command(text: &str) -> bool {
    text.trim_start().starts_with('/')
}

/// A queued text that never merges into another one: a slash command, or a `!`
/// shell line (`!ls\nb` would run the shell line `ls\nb`). It runs as its own turn.
pub(crate) fn runs_alone(text: &str) -> bool {
    is_command(text) || text.trim_start().starts_with('!')
}
/// Maximum characters in a TUI tool argument preview.
pub(crate) const TOOL_PREVIEW_MAX: usize = 60;

// ---------------------------------------------------------------------------
// Event
// ---------------------------------------------------------------------------

/// Events that the TUI can process.
#[derive(Debug, Clone)]
pub enum Event {
    /// A keyboard key was pressed.
    Key(KeyEvent),
    /// The terminal was resized.
    Resize(u16, u16),
    /// Text from bracketed paste.
    Paste(String),
    /// A mouse click, drag or release.
    Mouse(crossterm::event::MouseEvent),
    /// Scroll the transcript by terminal rows.
    Scroll(isize),
    /// An asynchronous message (e.g. from agent streaming).
    Message(String),
    /// A note that the model is silent ("Still waiting for the model…"). It is
    /// shown like `Message`, but the first live content of the turn removes it.
    Activity(String),
    /// Agent produced a streaming delta.
    StreamDelta(String),
    /// Agent produced a full stream chunk (including control metadata).
    StreamChunk(StreamChunk),
    /// A tool began or completed.
    Tool {
        call_id: String,
        name: String,
        arguments: serde_json::Value,
        active: bool,
        preview: Option<String>,
    },
    /// A tool completed and produced its output.
    ToolResult {
        call_id: String,
        name: String,
        output: String,
        is_error: bool,
        elapsed: std::time::Duration,
    },
    /// Token usage reported for a completed turn.
    Usage(hermes_core::UsageStats),
    /// The provider answered the context window of `model` (a local server
    /// knows it only after `/api/show`); the status bar takes it if `model`
    /// is still the shown one.
    ContextWindow { model: String, window: u64 },
    /// An interactive tool is waiting for a user answer.
    Prompt(std::sync::Arc<Prompt>),
    /// Agent finished processing.
    AgentDone,
    /// Interrupt signal (Ctrl+C).
    Interrupt,
    /// The `@` file search has new results (walk or match progress).
    FileSearch,
    /// A background sub-agent ended. Its result waits in the child registry; the event only
    /// wakes the main loop.
    ChildFinished,
    /// A person wrote in the Telegram topic of the chat `chat`. `again`: a process of the chat
    /// took the messages before and ended without a save.
    Topic {
        chat: String,
        messages: Vec<hermes_tools::topic_store::TopicMessage>,
        again: bool,
    },
}

// ---------------------------------------------------------------------------
// Escape
// ---------------------------------------------------------------------------

/// What an Esc with nothing to close asks for.
pub(crate) enum Escape {
    Done,
    Interrupt,
    Rewind,
}

// ---------------------------------------------------------------------------
// Tui
// ---------------------------------------------------------------------------

/// How the TUI uses the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiMode {
    /// Main buffer, no mouse capture, window as high as the screen. Lines that
    /// leave the window go to the terminal scrollback; the terminal selects text.
    Inline,
    /// Alternate screen with mouse capture and the built-in selection.
    Fullscreen,
    /// Main buffer with a 6-row window; history goes to the scrollback.
    Native,
}

/// The terminal UI wrapper.
///
/// Owns the ratatui Terminal and provides methods for rendering,
/// event handling, and theme management.
pub struct Tui {
    /// The ratatui terminal backend.
    pub terminal: TuiTerminal,
    /// Channel receiver for async events.
    pub events: mpsc::UnboundedReceiver<Event>,
    /// Channel sender for async events.
    event_sender: mpsc::UnboundedSender<Event>,
    /// The active color theme.
    theme: Theme,
    mode: TuiMode,
    restored: bool,
    /// The kitty keyboard flags were pushed at start and must be popped.
    keyboard_flags: bool,
    /// The terminal reports Ctrl+Enter: the environment names it AND it answered the
    /// keyboard query (WezTerm takes the flags only with `enable_kitty_keyboard`).
    extended_keys: bool,
}

/// True for terminals known to speak the kitty keyboard protocol. Only these
/// get the flag: crossterm's `supports_keyboard_enhancement()` waits up to 2 s
/// for an answer from a terminal that has none. Ghostty stays out: its
/// disambiguate mode breaks Alt+Backspace.
fn supports_keyboard_enhancement(
    kitty_window_id: Option<&str>,
    term: Option<&str>,
    term_program: Option<&str>,
) -> bool {
    let term = term.unwrap_or_default().trim().to_lowercase();
    kitty_window_id.is_some_and(|id| !id.trim().is_empty())
        || term.contains("kitty")
        || term.starts_with("foot")
        || term.starts_with("alacritty")
        || matches!(term_program.map(str::trim), Some("WezTerm" | "iTerm.app"))
}

fn terminal_supports_keyboard_enhancement() -> bool {
    let var = |name: &str| std::env::var(name).ok();
    supports_keyboard_enhancement(
        var("KITTY_WINDOW_ID").as_deref(),
        var("TERM").as_deref(),
        var("TERM_PROGRAM").as_deref(),
    )
}

/// The terminal reports extended keys (Ctrl+Enter) when the environment names it
/// AND the terminal answers the keyboard query. The query runs only when the
/// environment already said yes: a terminal with no answer makes it wait up to 2 s.
/// A failed query counts as no.
fn reports_extended_keys(
    environment: bool,
    ask_terminal: impl FnOnce() -> std::io::Result<bool>,
) -> bool {
    environment && ask_terminal().unwrap_or(false)
}

impl Tui {
    /// Create a new Tui instance, initializing the terminal.
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Self::with_scrollback(TuiMode::Fullscreen)
    }

    /// True when the window lives in the main buffer (Inline and Native).
    pub fn in_main_buffer(&self) -> bool {
        self.mode != TuiMode::Fullscreen
    }

    /// Inline mode: the window is as high as the screen. Ratatui keeps the
    /// height of `Viewport::Inline(h)`, so a resize makes a new terminal.
    pub fn resize_inline(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if self.mode != TuiMode::Inline {
            return Ok(());
        }
        let height = crossterm::terminal::size()?.1;
        self.new_inline_window(height)
    }

    /// Clear the window and make a new one of `height` rows from the top of the screen.
    /// The key reader runs, so the new terminal gets the cursor position from here.
    fn new_inline_window(&mut self, height: u16) -> Result<(), Box<dyn std::error::Error>> {
        self.terminal.clear()?;
        self.terminal.set_cursor_position(Position::ORIGIN)?;
        self.terminal = ratatui::Terminal::with_options(
            CursorTrackingBackend::new(
                CrosstermBackend::new(std::io::stdout()),
                Some(Position::ORIGIN),
            ),
            ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Inline(height),
            },
        )?;
        Ok(())
    }

    /// Inline exit: print the lines still in the window to the scrollback and
    /// leave the cursor under them.
    pub fn collapse_inline(
        &mut self,
        rows: &[ratatui::text::Line<'static>],
    ) -> Result<(), Box<dyn std::error::Error>> {
        if self.mode != TuiMode::Inline {
            return Ok(());
        }
        self.new_inline_window(1)?;
        view::insert_rows(&mut self.terminal, rows)?;
        Ok(())
    }

    fn with_scrollback(mode: TuiMode) -> Result<Self, Box<dyn std::error::Error>> {
        let native = mode != TuiMode::Fullscreen;
        use ratatui::{TerminalOptions, Viewport};
        use std::io::IsTerminal;

        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            return Err(std::io::Error::other("The interactive UI needs a terminal").into());
        }
        enable_raw_mode()?;
        let mut stdout = std::io::stdout();
        // Pushed after EnterAlternateScreen: kitty keeps one flag stack per screen.
        let mut keyboard_flags = false;
        let mut extended_keys = false;
        let setup = (|| {
            if !native {
                stdout.execute(EnterAlternateScreen)?;
                stdout.execute(EnableMouseCapture)?;
            }
            // Raw mode is on and the key reader has not started: the query reads the answer
            // itself. The flags go out as before, on the word of the environment.
            let environment = terminal_supports_keyboard_enhancement();
            extended_keys = reports_extended_keys(
                environment,
                crossterm::terminal::supports_keyboard_enhancement,
            );
            if environment {
                stdout.execute(PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES,
                ))?;
                keyboard_flags = true;
            }
            stdout.execute(EnableBracketedPaste)?;
            let viewport = match mode {
                // The input and the three rows around it (title rule, plain rule, status row)
                // leave four rows for the docks and the menu; a goal row takes one of them.
                TuiMode::Native => Viewport::Inline(8),
                TuiMode::Inline => Viewport::Inline(crossterm::terminal::size()?.1),
                TuiMode::Fullscreen => Viewport::Fullscreen,
            };
            // A window in the main buffer starts at the cursor, so it asks for it once, here.
            let cursor = (!native).then_some(Position::ORIGIN);
            ratatui::Terminal::with_options(
                CursorTrackingBackend::new(CrosstermBackend::new(stdout), cursor),
                TerminalOptions { viewport },
            )
        })();
        let terminal = match setup {
            Ok(terminal) => terminal,
            Err(error) => {
                let mut stdout = std::io::stdout();
                let _ = stdout.execute(DisableBracketedPaste);
                if keyboard_flags {
                    let _ = stdout.execute(PopKeyboardEnhancementFlags);
                }
                if !native {
                    let _ = stdout.execute(DisableMouseCapture);
                    let _ = stdout.execute(LeaveAlternateScreen);
                }
                let _ = disable_raw_mode();
                return Err(error.into());
            }
        };
        let (event_sender, event_receiver) = mpsc::unbounded_channel();
        Ok(Self {
            terminal,
            events: event_receiver,
            event_sender,
            theme: crate::skin_engine::terminal_theme(),
            mode,
            restored: false,
            keyboard_flags,
            extended_keys,
        })
    }

    /// Restore the terminal to its original state.
    pub fn restore(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if self.restored {
            return Ok(());
        }
        self.restored = true;
        // A frame may have stopped between the begin and the end of its synchronized update.
        let _ = self
            .terminal
            .backend_mut()
            .execute(crossterm::terminal::EndSynchronizedUpdate);
        let raw = disable_raw_mode();
        let paste = self
            .terminal
            .backend_mut()
            .execute(DisableBracketedPaste)
            .map(|_| ());
        // Before LeaveAlternateScreen: the flag stack belongs to the screen.
        let keys = if self.keyboard_flags {
            self.terminal
                .backend_mut()
                .execute(PopKeyboardEnhancementFlags)
                .map(|_| ())
        } else {
            Ok(())
        };
        let screen = if self.mode != TuiMode::Fullscreen {
            self.terminal.clear()
        } else {
            let mouse = self
                .terminal
                .backend_mut()
                .execute(DisableMouseCapture)
                .map(|_| ());
            let screen = self
                .terminal
                .backend_mut()
                .execute(LeaveAlternateScreen)
                .map(|_| ());
            mouse.and(screen)
        };
        let cursor = self.terminal.show_cursor();
        raw.and(paste).and(keys).and(screen).and(cursor)?;
        Ok(())
    }

    /// Give the terminal to another program, such as the external editor.
    pub(crate) fn suspend(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let restored = self.restore();
        // `resume` takes the terminal back, so the exit must restore it again.
        self.restored = false;
        restored
    }

    /// Take the terminal back after `suspend`; the next draw paints all of it.
    pub(crate) fn resume(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        enable_raw_mode()?;
        let backend = self.terminal.backend_mut();
        if self.mode == TuiMode::Fullscreen {
            backend.execute(EnterAlternateScreen)?;
            backend.execute(EnableMouseCapture)?;
        }
        if self.keyboard_flags {
            backend.execute(PushKeyboardEnhancementFlags(
                KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES,
            ))?;
        }
        backend.execute(EnableBracketedPaste)?;
        self.terminal.clear()?;
        Ok(())
    }

    /// Get a sender for injecting events (used by async tasks).
    pub fn event_sender(&self) -> mpsc::UnboundedSender<Event> {
        self.event_sender.clone()
    }

    /// Set the active theme.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// Get a reference to the current theme.
    pub fn theme(&self) -> &Theme {
        &self.theme
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

// ---------------------------------------------------------------------------
// TuiState — holds the mutable state of the TUI between frames
// ---------------------------------------------------------------------------

/// Capped lineage snapshots kept for `[`/`]` paging in the agents overlay.
const AGENTS_HISTORY_MAX: usize = 32;

/// What an open Ctrl+X wait keeps: the status text it shows, the status text it
/// replaced, and the text of a queue item that this Ctrl+X deleted.
#[derive(Default)]
struct ChordMemory {
    shown: String,
    before: String,
    deleted: Option<String>,
}

/// What the key after Ctrl+X asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Chord {
    /// No chord was open, or the key is not Ctrl+S: the caller handles the key as usual.
    None,
    /// Ctrl+S: send now. `Some` is the text of the queue item that Ctrl+X deleted: it
    /// goes back to the front of the queue.
    SendNow(Option<String>),
}

/// The two scores of the honor mark: this session and the long-term one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HonorMark {
    pub(crate) session: i32,
    pub(crate) long_term: Option<i32>,
}

/// Mutable state for the TUI rendering loop.
pub struct TuiState {
    /// Reasoning effort of the current model, shown in the status line.
    pub effort: Option<String>,
    /// Sent inputs, the arrow up and Ctrl+F read them.
    pub(crate) history: history::InputHistory,
    history_index: usize,
    /// Time of the last Esc that had nothing to close.
    escape_at: Option<std::time::Instant>,
    /// Current input buffer (supports multi-line).
    pub input: String,
    /// Cursor position within the input buffer (byte offset).
    pub cursor_position: usize,
    /// Auto-completion suggestions (populated in Command mode).
    pub completions: Vec<String>,
    /// Currently selected completion index (if any).
    pub completion_index: Option<usize>,
    completion_start: usize,
    /// True while the open menu is an `@` search menu that `file_search_ready` may refresh.
    file_search_live: bool,
    /// `@` file search index; created at TUI start or on the first `@` query.
    pub file_search: Option<FileSearch>,
    history_draft: Option<String>,
    /// Whether the agent is currently processing.
    pub processing: bool,
    /// The running turn in time order: reasoning, answer text and tools.
    pub(crate) live: Vec<LiveSegment>,
    /// Time and error flag of every finished tool call of this chat, by call id.
    /// The transcript is drawn from `Message` values, which have neither.
    /// Cleared when the chat changes.
    pub(crate) tool_outcomes: std::collections::HashMap<String, (std::time::Duration, bool)>,
    /// Whether post-response deltas are currently muted.
    pub stream_muted: bool,
    /// Whether the next visible token should be prefixed by a paragraph break.
    pub stream_needs_break: bool,
    pub(crate) pending_input: Option<String>,
    pub(crate) queued_inputs: VecDeque<String>,
    /// For each queued text: the key handler put it there. Only that handler sets a mark; a
    /// missing mark is false. Never saved or restored.
    pub(crate) queued_typed: VecDeque<bool>,
    /// The mark of the queue entry that `take_queue_edit` took out; an edit keeps it.
    pub(crate) edit_typed: bool,
    /// Queue item loaded into the composer for editing, if any.
    pub queue_edit_index: Option<usize>,
    /// Ctrl+X was pressed and waits for the second key of the chord (Ctrl+S sends now).
    pub(crate) ctrl_x_pending: bool,
    /// What the chord wait keeps while it is open.
    chord: ChordMemory,
    /// The terminal reports Ctrl+Enter (see `Tui::extended_keys`).
    pub(crate) extended_keys: bool,
    /// Collapsed pastes, restored to full text when the draft is taken.
    paste_tokens: Vec<PasteToken>,
    /// The draft goes to a model that cannot see: its pictures turn into notes.
    blind_draft: bool,
    /// Pictures that are being checked and copied on a blocking thread: the chip appears when
    /// the copy is done, and a submit waits for all of them.
    attaching: Vec<tokio::task::JoinHandle<Result<hermes_core::ImageAttachment, String>>>,
    pub(crate) usage: Option<hermes_core::UsageStats>,
    /// Model context limit in tokens, when the caller knows it.
    pub context_max: Option<usize>,
    pub(crate) limits: Option<hermes_agent::account_usage::Limits>,
    /// When the running turn started, for the busy indicator.
    pub turn_started_at: Option<std::time::Instant>,
    /// Whether the live screen draws the reasoning text, not only its header row.
    pub(crate) show_reasoning: bool,
    /// `/verbose`: the tool rows are not drawn.
    pub(crate) hide_tools: bool,
    /// Status message shown in the status bar.
    pub status_message: String,
    /// Text of the "model is silent" note that `status_message` still holds.
    /// The first live content of the turn removes the note, but only while the
    /// status row still shows this text (a retry or a UI note replaced it).
    pub(crate) activity_note: Option<String>,
    /// Multi-line command output waiting to be appended to the transcript.
    pub(crate) pending_transcript: Vec<String>,
    /// Selection anchor for text selection (byte offset, None if no selection).
    pub selection_anchor: Option<usize>,
    /// Screen rectangle of the input field, filled by the render pass.
    pub input_area: Option<ratatui::layout::Rect>,
    /// First composer row on the screen: a long draft is scrolled, filled by the render pass.
    pub input_top: usize,
    /// Whether a left-button drag started inside the input field is active.
    mouse_dragging: bool,
    /// Message history index for browsing previous messages.
    pub message_browse_index: Option<usize>,
    /// Whether we are in history search mode (Ctrl+F).
    pub history_search_active: bool,
    /// Current history search query.
    pub history_search_query: String,
    /// Spinner frame counter for tool execution indicator.
    pub spinner_frame: usize,
    /// Latest todo snapshot from the todo tool event bus.
    pub todo_snapshot: TodoSnapshot,
    /// Broadcast receiver for todo snapshots, drained by the event loop.
    todo_events: Option<broadcast::Receiver<TodoSnapshot>>,
    /// Child sub-agents read from `$HERMES_HOME/subagents`.
    pub subagents: Vec<subagents::SubagentRow>,
    /// Ctrl+R dock toggle (default on).
    pub subagents_visible: bool,
    /// Ctrl+T overlay state.
    pub agents_overlay: bool,
    /// Cursor of the agents overlay list.
    pub agents_selected: usize,
    /// Enter in the overlay opens the window of the selected agent.
    pub agents_detail: bool,
    /// Work of the agent whose window is open.
    pub agents_steps: subagents::Steps,
    /// Position in that window. The drawing measures it, the keys move it.
    pub agents_scroll: subagents::Scroll,
    /// Kill requested by the overlay (`id`, subtree); drained by the runtime.
    pub agents_kill: Option<(String, bool)>,
    /// Child id while `e` types mid-run guidance in the overlay.
    pub agents_steering: Option<String>,
    /// Guidance text typed after `e`.
    pub agents_steer_text: String,
    /// Guidance queued for the runtime (`id`, text).
    pub agents_steer_send: Option<(String, String)>,
    /// Overlay ordering (`s` cycles).
    pub agents_sort: subagents::SortMode,
    /// Overlay filter (`f` cycles).
    pub agents_filter: subagents::FilterMode,
    /// Past lineage snapshots for `[`/`]` paging, oldest first.
    pub agents_history: Vec<Vec<subagents::SubagentRow>>,
    /// History cursor: None shows the live rows.
    pub agents_history_index: Option<usize>,
    /// `g` draws the rows as Gantt bars on one timeline.
    pub agents_gantt: bool,
    /// Editor undo snapshots `(input, cursor)`, oldest first, capped at 200.
    undo_stack: Vec<(String, usize)>,
    /// Redo snapshots, cleared by the next edit.
    redo_stack: Vec<(String, usize)>,
    /// When hermes-rs opened this chat; a different session starts it again.
    pub(crate) chat_opened_at: std::time::Instant,
    /// Length of the last finished turn.
    pub(crate) last_turn: Option<std::time::Duration>,
    /// When the last answer arrived.
    pub(crate) answered_at: Option<std::time::Instant>,
    /// How long the model requests of this chat took (from the agent loop).
    pub(crate) request_timing: Option<hermes_agent::RequestTiming>,
    /// Title of the chat: its first user line.
    pub(crate) title: Option<String>,
    /// Git branch of the working folder, read at the start and after each turn.
    pub(crate) git_branch: Option<String>,
    /// The honor mark above the input; `None` while the feature is off. Refreshed after a
    /// turn, an owner command and a change of the chat, never read per frame.
    pub(crate) honor: Option<HonorMark>,
    /// The mode `urgent_finalization` of this chat is on: the title rule names it.
    pub(crate) urgent: bool,
    /// When this TUI opened: the agents dock shows only children that started later.
    pub(crate) agents_since: chrono::DateTime<chrono::Utc>,
    /// The chat whose agents the dock shows; another chat clears the dock at the next poll.
    pub(crate) agents_chat: Option<String>,
}

/// A collapsed paste: the chip shown in the composer and the text it stands for.
struct PasteToken {
    label: String,
    text: String,
    /// Ctrl+P accordion state.
    expanded: bool,
}

/// One block of the running turn. Blocks are drawn in the order they started, so
/// a delta joins the last block only when it has the same kind.
#[derive(Debug)]
pub(crate) enum LiveSegment {
    /// Reasoning text, cut to the last characters when it grows too long.
    Reasoning(String),
    /// Answer text.
    Text(String),
    /// Boxed: a call carries its arguments and output, much more than a text block.
    Tool(Box<LiveTool>),
}

/// A tool call of the running turn; it keeps the place where it started.
#[derive(Debug)]
pub(crate) struct LiveTool {
    /// The id the model gave the call: the result finds its row by it.
    pub(crate) call_id: String,
    name: String,
    /// What the model asked for: the row of the call shows its main argument.
    pub(crate) arguments: serde_json::Value,
    preview: Option<String>,
    /// The result, once it came; until then the call shows the running mark.
    section: Option<ToolOutputSection>,
    pub(crate) is_error: bool,
    /// From the start of the call to its result; `None` while it runs.
    pub(crate) elapsed: Option<std::time::Duration>,
    /// When the call started: a running call shows its age from the first second on.
    pub(crate) started: std::time::Instant,
}

/// A section of tool output that can be folded/expanded.
#[derive(Debug, Clone)]
pub struct ToolOutputSection {
    /// Name of the tool that produced this output.
    pub tool_name: String,
    /// Preview of the call's main argument, if it can be matched to this result.
    pub preview: Option<String>,
    /// Full output text.
    pub output: String,
    /// Whether the section is expanded (showing full output).
    pub is_expanded: bool,
    /// Number of preview lines to show when collapsed.
    pub preview_lines: usize,
}

impl ToolOutputSection {
    pub fn new(tool_name: String, output: String) -> Self {
        Self {
            tool_name,
            preview: None,
            output,
            is_expanded: false,
            preview_lines: 3,
        }
    }

    /// Get the display text (collapsed or expanded).
    pub fn display_text(&self) -> String {
        if self.output.trim().is_empty() {
            return "(empty tool result)".to_owned();
        }
        if self.is_expanded {
            let mut text = self.output.clone();
            if self.output.lines().count() > self.preview_lines {
                text.push_str("\n  ... (press Enter to collapse)");
            }
            text
        } else {
            let lines: Vec<&str> = self.output.lines().take(self.preview_lines).collect();
            let total_lines = self.output.lines().count();
            let mut text = lines.join("\n");
            if total_lines > self.preview_lines {
                text.push_str(&format!(
                    "\n  ... ({} more lines, press Enter to expand)",
                    total_lines - self.preview_lines
                ));
            }
            text
        }
    }
}

impl Default for TuiState {
    fn default() -> Self {
        Self {
            history: history::InputHistory::default(),
            history_index: 0,
            escape_at: None,
            input: String::new(),
            cursor_position: 0,
            completions: Vec::new(),
            completion_index: None,
            completion_start: 0,
            file_search_live: false,
            file_search: None,
            history_draft: None,
            processing: false,
            live: Vec::new(),
            tool_outcomes: std::collections::HashMap::new(),
            stream_muted: false,
            stream_needs_break: false,
            pending_input: None,
            queued_inputs: VecDeque::new(),
            queued_typed: VecDeque::new(),
            edit_typed: false,
            queue_edit_index: None,
            ctrl_x_pending: false,
            chord: ChordMemory::default(),
            extended_keys: false,
            paste_tokens: Vec::new(),
            blind_draft: false,
            attaching: Vec::new(),
            usage: None,
            context_max: None,
            limits: None,
            turn_started_at: None,
            show_reasoning: false,
            hide_tools: false,
            effort: None,
            status_message: String::new(),
            activity_note: None,
            pending_transcript: Vec::new(),
            selection_anchor: None,
            input_area: None,
            input_top: 0,
            mouse_dragging: false,
            message_browse_index: None,
            history_search_active: false,
            history_search_query: String::new(),
            spinner_frame: 0,
            todo_snapshot: TodoSnapshot::default(),
            todo_events: None,
            subagents: Vec::new(),
            subagents_visible: true,
            agents_overlay: false,
            agents_selected: 0,
            agents_detail: false,
            agents_steps: subagents::Steps::default(),
            agents_scroll: subagents::Scroll::default(),
            agents_kill: None,
            agents_steering: None,
            agents_steer_text: String::new(),
            agents_steer_send: None,
            agents_sort: subagents::SortMode::default(),
            agents_filter: subagents::FilterMode::default(),
            agents_history: Vec::new(),
            agents_history_index: None,
            agents_gantt: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            chat_opened_at: std::time::Instant::now(),
            last_turn: None,
            answered_at: None,
            request_timing: None,
            title: None,
            git_branch: None,
            honor: None,
            urgent: false,
            agents_since: chrono::Utc::now(),
            agents_chat: None,
        }
    }
}

impl TuiState {
    /// Handle a key event and return whether the app should quit.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        let entries = std::mem::take(&mut self.history.entries);
        let mut index = self.history_index;
        let quit = self.handle_key_with_history(key, &entries, &mut index);
        self.history.entries = entries;
        self.history_index = index;
        quit
    }

    /// No menu, search, overlay, queue edit, selection or chord wait waits for an Esc.
    pub(crate) fn nothing_to_close(&self) -> bool {
        self.completions.is_empty()
            && !self.history_search_active
            && !self.agents_overlay
            && self.queue_edit_index.is_none()
            && self.selection_anchor.is_none()
            && !self.ctrl_x_pending
    }

    /// Esc with nothing to close: the reference acts on the second press
    /// within 500 ms.
    pub(crate) fn escape(&mut self, busy: bool) -> Escape {
        let now = std::time::Instant::now();
        let second = self
            .escape_at
            .replace(now)
            .is_some_and(|last| now.duration_since(last).as_millis() < 500);
        if !self.input.is_empty() {
            if second {
                let draft = self.take_expanded_input();
                self.clear_draft();
                self.history.push(&draft);
                self.escape_at = None;
            }
            Escape::Done
        } else if second {
            self.escape_at = None;
            if busy {
                Escape::Interrupt
            } else {
                Escape::Rewind
            }
        } else {
            if !busy {
                self.status_message = "Esc again to rewind".to_owned();
            }
            Escape::Done
        }
    }

    pub(crate) fn handle_key_with_history(
        &mut self,
        key: KeyEvent,
        history: &[String],
        history_index: &mut usize,
    ) -> bool {
        use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers as Mod};

        if key.kind == KeyEventKind::Release {
            return false;
        }
        let control = key.modifiers.contains(Mod::CONTROL);
        let alt = key.modifiers.contains(Mod::ALT);
        let select = key.modifiers.contains(Mod::SHIFT);
        let by_word = control || alt;

        if self.agents_overlay {
            self.agents_overlay_key(key);
            return false;
        }
        // Ctrl+R toggles the agents dock and Ctrl+T opens its overlay,
        // exactly like the reference (reverse search lives on Ctrl+F).
        if control && key.code == KeyCode::Char('r') {
            self.subagents_visible = !self.subagents_visible;
            return false;
        }
        if control && key.code == KeyCode::Char('t') {
            self.agents_overlay = true;
            self.agents_detail = false;
            return false;
        }

        if self.history_search_active {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    if key.code == KeyCode::Esc {
                        if let Some(draft) = self.history_draft.take() {
                            self.input = draft;
                            self.cursor_position = self.input.len();
                        }
                    }
                    self.history_search_active = false;
                    self.history_search_query.clear();
                }
                KeyCode::Backspace => {
                    self.history_search_query.pop();
                    self.search_history(history, history.len(), history_index);
                }
                // Ctrl+F again goes on to an older match.
                KeyCode::Char('f') if control => {
                    self.search_history(history, *history_index, history_index);
                }
                KeyCode::Char(ch) if !control && !alt => {
                    self.history_search_query.push(ch);
                    self.search_history(history, history.len(), history_index);
                }
                _ => {}
            }
            return false;
        }

        match key.code {
            KeyCode::Enter if select || alt => self.insert_text("\n"),
            // Shift+Enter needs the kitty keyboard protocol; Ctrl+J works everywhere.
            KeyCode::Char('j') if control => self.insert_text("\n"),
            KeyCode::Enter if self.has_newline_escape() => {
                let start = self.cursor_position - 1;
                self.replace_text(start..self.cursor_position, "\n");
            }
            KeyCode::Char('d') if control && self.input.is_empty() => return true,
            KeyCode::Char('f') if control => {
                // Ctrl+R belongs to the agents dock, so history search sits on Ctrl+F.
                self.history_search_active = true;
                self.history_draft = Some(self.input.clone());
                *history_index = history.len();
                self.clear_completions();
            }
            KeyCode::Char('p') if control => {
                // The paste accordion (reference uiStore Ctrl+P).
                self.toggle_paste_expansion();
            }
            KeyCode::Char('a') if control => {
                // Select all wins over the old move-to-line-start binding.
                self.selection_anchor = Some(0);
                self.cursor_position = self.input.len();
                self.clear_completions();
            }
            KeyCode::Char('e') if control => self.move_cursor(self.line_end(), select),
            KeyCode::Char('u') if control => self.delete(self.line_start()..self.cursor_position),
            KeyCode::Char('k') if control => self.delete(self.cursor_position..self.line_end()),
            KeyCode::Char('w') if control => self.delete(self.word_left()..self.cursor_position),
            KeyCode::Char('b') if alt => self.move_cursor(self.word_left(), select),
            KeyCode::Char('f') if alt => self.move_cursor(self.word_right(), select),
            KeyCode::Char('d') if alt => self.delete(self.cursor_position..self.word_right()),
            KeyCode::Char('z') if control && !select => self.undo(),
            KeyCode::Char('z') | KeyCode::Char('Z') | KeyCode::Char('y') if control => self.redo(),
            KeyCode::Char(ch) if !ch.is_control() && !control && !alt => {
                let mut utf8 = [0; 4];
                self.insert_text(ch.encode_utf8(&mut utf8));
            }
            KeyCode::Backspace => {
                let start = if by_word {
                    self.word_left()
                } else {
                    self.left_edge()
                };
                self.delete(start..self.cursor_position);
            }
            KeyCode::Char('d') if control => self.delete(self.cursor_position..self.right_edge()),
            KeyCode::Delete => {
                let end = if by_word {
                    self.word_right()
                } else {
                    self.right_edge()
                };
                self.delete(self.cursor_position..end);
            }
            KeyCode::Left => {
                let position = if by_word {
                    self.word_left()
                } else {
                    self.left_edge()
                };
                self.move_cursor(position, select);
            }
            KeyCode::Right => {
                let position = if by_word {
                    self.word_right()
                } else {
                    self.right_edge()
                };
                self.move_cursor(position, select);
            }
            KeyCode::Home => self.move_cursor(self.line_start(), select),
            KeyCode::End => self.move_cursor(self.line_end(), select),
            KeyCode::Up | KeyCode::Down => {
                let up = key.code == KeyCode::Up;
                if !self.completions.is_empty() && !select {
                    let len = self.completions.len();
                    let current = self.completion_index.unwrap_or(0);
                    self.completion_index = Some(if up {
                        (current + len - 1) % len
                    } else {
                        (current + 1) % len
                    });
                } else if let Some(position) = if up {
                    self.cursor_up()
                } else {
                    self.cursor_down()
                } {
                    // Inside a text of several lines the arrow moves the
                    // cursor; from the first and last line it goes on.
                    self.move_cursor(position, select);
                } else if !select {
                    let direction = if up { 1 } else { -1 };
                    let last_queued = up
                        && !history.is_empty()
                        && self.queue_edit_index.map(|index| index + 1)
                            == Some(self.queued_inputs.len());
                    if last_queued {
                        self.clear_draft();
                    }
                    // Queue edit first, like the reference: ↑/↓ cycle the
                    // queued messages while one of them is being edited.
                    if !last_queued
                        && (self.input.is_empty() || self.queue_edit_index.is_some())
                        && self.cycle_queue(direction)
                    {
                        *history_index = history.len();
                        self.history_draft = None;
                    } else {
                        self.browse_history(up, history, history_index);
                    }
                }
            }
            KeyCode::Tab => self.accept_completion(),
            // The open chord wait closes first: Esc only ends the wait.
            KeyCode::Esc if self.ctrl_x_pending => {
                self.end_chord();
            }
            KeyCode::Esc if !self.completions.is_empty() => self.clear_completions(),
            KeyCode::Esc if self.queue_edit_index.is_some() => self.clear_draft(),
            KeyCode::Esc if self.selection_anchor.is_some() => self.selection_anchor = None,
            _ => {}
        }
        false
    }

    pub(crate) fn is_submit_key(&self, key: KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers as Mod};

        !self.history_search_active
            && key.code == KeyCode::Enter
            && key.kind == KeyEventKind::Press
            && !key.modifiers.intersects(Mod::SHIFT | Mod::ALT)
            && !self.has_newline_escape()
    }

    fn has_newline_escape(&self) -> bool {
        self.selection_anchor.is_none()
            && self.input[..self.cursor_position].ends_with('\\')
            && self.cursor_position == self.line_end()
    }

    pub(crate) fn clear_draft(&mut self) {
        self.input.clear();
        self.cursor_position = 0;
        self.selection_anchor = None;
        self.history_draft = None;
        self.history_search_active = false;
        self.history_search_query.clear();
        self.paste_tokens.clear();
        self.queue_edit_index = None;
        self.clear_completions();
    }

    pub(crate) fn paste(&mut self, text: &str) {
        let text = text
            .replace("\r\n", "\n")
            .chars()
            .filter_map(|ch| match ch {
                '\r' => Some('\n'),
                '\n' | '\t' => Some(ch),
                ch if !ch.is_control() => Some(ch),
                _ => None,
            })
            .collect::<String>();
        // A dropped file arrives as its path; a path typed into a command stays text.
        let dropped = !self.input.starts_with('/')
            && (text.starts_with(['/', '.', '~', '\'', '"']) || text.starts_with("file://"));
        if let Some(path) = dropped.then(|| images::image_path(&text)).flatten() {
            self.attach_image(&path);
        } else if !text.is_empty() {
            match self.collapse_paste(&text) {
                Some(label) => self.insert_text(&label),
                None => self.insert_text(&text),
            }
        }
    }

    /// Put a picture into the draft as a chip. The file is checked and copied into the picture
    /// folder of the home; on submit the chip becomes the picture itself (or, for a model that
    /// cannot see, the note for `vision_analyze`).
    pub(crate) fn attach_image(&mut self, path: &std::path::Path) {
        self.attach_image_from(path, false);
    }

    /// Like `attach_image`; with `temporary` the source file is removed after the copy is
    /// done, on success and on error, unless the stored copy is the source itself.
    fn attach_image_from(&mut self, path: &std::path::Path, temporary: bool) {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        let home = hermes_config::hermes_home();
        let work = move || {
            let result = hermes_agent::images::attach_file(&home, &path);
            if temporary {
                let same = result.as_ref().is_ok_and(|image| {
                    let stored = std::path::Path::new(&image.path);
                    stored == path
                        || matches!(
                            (stored.canonicalize(), path.canonicalize()),
                            (Ok(a), Ok(b)) if a == b
                        )
                });
                if !same {
                    let _ = std::fs::remove_file(&path);
                }
            }
            result
        };
        match tokio::runtime::Handle::try_current() {
            // The checks and the copy may take long for a big file: not on the event loop.
            Ok(runtime) => self.attaching.push(runtime.spawn_blocking(work)),
            Err(_) => {
                let result = work();
                self.finish_attachment(result);
            }
        }
    }

    /// True while a picture is still being copied.
    pub(crate) fn is_attaching(&self) -> bool {
        !self.attaching.is_empty()
    }

    /// Put the chips of the pictures that are done into the draft; the others stay pending.
    pub(crate) fn poll_attachments(&mut self) {
        use futures::FutureExt;
        let (done, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.attaching)
            .into_iter()
            .partition(|task| task.is_finished());
        self.attaching = waiting;
        for task in done {
            if let Some(result) = task.now_or_never() {
                self.finish_attachment(result.unwrap_or_else(|e| Err(e.to_string())));
            }
        }
    }

    /// Wait for every picture that is being copied: a submit sends the chips of the draft.
    pub(crate) async fn finish_attachments(&mut self) {
        for task in std::mem::take(&mut self.attaching) {
            let result = task.await.unwrap_or_else(|e| Err(e.to_string()));
            self.finish_attachment(result);
        }
    }

    fn finish_attachment(&mut self, result: Result<hermes_core::ImageAttachment, String>) {
        let image = match result {
            Ok(image) => image,
            Err(error) => {
                self.status_message = crate::i18n::active_text("images.attachFailed", &[&error]);
                return;
            }
        };
        let number = self
            .paste_tokens
            .iter()
            .filter(|token| token.label.starts_with("[Image #"))
            .count()
            + 1;
        let label = format!("[Image #{number}]");
        self.paste_tokens.push(PasteToken {
            label: label.clone(),
            text: images::register_attachment(&image),
            expanded: false,
        });
        self.insert_text(&label);
    }

    /// Put a draft that `/undo` gave back into the composer; each picture marker of it becomes
    /// a chip again.
    pub(crate) fn restore_draft(&mut self, draft: String) {
        let mut chips = Vec::new();
        let text = images::chips_of(&draft, &mut chips);
        for (label, marker) in chips {
            self.paste_tokens.push(PasteToken {
                label,
                text: marker,
                expanded: false,
            });
        }
        self.cursor_position = text.len();
        self.input = text;
    }

    /// True when the draft holds a chip of an attached picture.
    pub(crate) fn draft_has_pictures(&self) -> bool {
        self.paste_tokens
            .iter()
            .any(|token| token.label.starts_with("[Image #") && self.input.contains(&token.label))
    }

    /// `/paste` and `/image PATH`: attach a picture from the clipboard or from a file.
    async fn attach_command(&mut self, command: &str) {
        if command == "/image" {
            // No path yet: leave the command in the draft so that the path can be typed.
            self.insert_text("/image ");
            return;
        }
        let from_clipboard = command.strip_prefix("/image ").is_none();
        let path = match command.strip_prefix("/image ") {
            Some(path) => images::image_path(path),
            None => clipboard::save_image(&hermes_config::hermes_home()).await,
        };
        match path {
            Some(path) => {
                // The copy by hash replaces the temporary clipboard file, which the
                // background work removes after the copy.
                self.attach_image_from(&path, from_clipboard);
            }
            None if !from_clipboard => {
                self.status_message = crate::i18n::active_text("images.notImage", &[]);
            }
            None => self.status_message = crate::i18n::active_text("images.noClipboard", &[]),
        }
    }

    /// Record a paste as a chip when it crosses the collapse thresholds.
    fn collapse_paste(&mut self, text: &str) -> Option<String> {
        let lines = text.split('\n').count();
        if lines < PASTE_COLLAPSE_LINES && text.chars().count() < PASTE_COLLAPSE_CHARS {
            return None;
        }
        let label = paste_label(text, lines);
        self.paste_tokens.push(PasteToken {
            label: label.clone(),
            text: text.to_owned(),
            expanded: false,
        });
        Some(label)
    }

    /// Ctrl+P: expand every collapsed paste chip to its full text, or fold it back.
    /// shortcut: acts on all chips, not only the one under the cursor.
    pub(crate) fn toggle_paste_expansion(&mut self) -> bool {
        if self.paste_tokens.is_empty() {
            return false;
        }
        if self.paste_tokens.iter().any(|token| token.expanded) {
            for token in self.paste_tokens.iter_mut().rev() {
                if token.expanded {
                    self.input = self.input.replacen(&token.text, &token.label, 1);
                    token.expanded = false;
                }
            }
        } else {
            for token in self.paste_tokens.iter_mut() {
                if token.label.starts_with("[Image #") {
                    continue;
                }
                if self.input.contains(&token.label) {
                    self.input = self.input.replacen(&token.label, &token.text, 1);
                    token.expanded = true;
                }
            }
        }
        self.cursor_position = self.input.len();
        self.selection_anchor = None;
        true
    }

    pub(crate) fn selected_range(&self) -> Option<std::ops::Range<usize>> {
        let anchor = self.selection_anchor?;
        (anchor != self.cursor_position)
            .then_some(anchor.min(self.cursor_position)..anchor.max(self.cursor_position))
    }

    /// Byte ranges of the collapsed chips that are in the input now, in text order. A token
    /// takes the first occurrence of its label that no earlier token took, so two equal
    /// labels (the same long paste twice) are two chips. A label typed by hand, without a
    /// token, is plain text, and so is the label of an expanded token.
    fn chip_ranges(&self) -> Vec<std::ops::Range<usize>> {
        let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
        for token in self
            .paste_tokens
            .iter()
            .filter(|token| !token.expanded && !token.label.is_empty())
        {
            let taken = self
                .input
                .match_indices(&token.label)
                .map(|(start, label)| start..start + label.len())
                .find(|range| {
                    !ranges
                        .iter()
                        .any(|other| other.start < range.end && range.start < other.end)
                });
            ranges.extend(taken);
        }
        ranges.sort_by_key(|range| range.start);
        ranges
    }

    /// The chip that holds `position` strictly inside, if any: an edge is not inside.
    fn chip_around(&self, position: usize) -> Option<std::ops::Range<usize>> {
        self.chip_ranges()
            .into_iter()
            .find(|range| range.start < position && position < range.end)
    }

    /// `position`, or the left edge of the chip that holds it: the stop of a move to the left.
    fn chip_edge_left(&self, position: usize) -> usize {
        self.chip_around(position)
            .map_or(position, |chip| chip.start)
    }

    /// `position`, or the right edge of the chip that holds it: the stop of a move to the right.
    fn chip_edge_right(&self, position: usize) -> usize {
        self.chip_around(position).map_or(position, |chip| chip.end)
    }

    /// `position`, or the nearest edge of the chip that holds it, measured in screen cells.
    /// With the same distance to both edges the left one wins.
    fn chip_edge_nearest(&self, position: usize) -> usize {
        let Some(chip) = self.chip_around(position) else {
            return position;
        };
        let cells =
            |range: std::ops::Range<usize>| self.input.get(range).map_or(0, |text| text.width());
        if cells(position..chip.end) < cells(chip.start..position) {
            chip.end
        } else {
            chip.start
        }
    }

    fn move_cursor(&mut self, position: usize, select: bool) {
        if select {
            self.selection_anchor.get_or_insert(self.cursor_position);
        } else {
            self.selection_anchor = None;
        }
        self.cursor_position = position;
        self.clear_completions();
    }

    fn insert_text(&mut self, text: &str) {
        let range = self
            .selected_range()
            .unwrap_or(self.cursor_position..self.cursor_position);
        self.replace_text(range, text);
    }

    fn delete(&mut self, fallback: std::ops::Range<usize>) {
        self.replace_text(self.selected_range().unwrap_or(fallback), "");
    }

    /// Copy the selection through `write`; the selection clears only after a successful write.
    pub(crate) fn copy_selection(
        &mut self,
        write: impl FnOnce(&str) -> std::io::Result<()>,
    ) -> std::io::Result<bool> {
        let Some(range) = self.selected_range() else {
            return Ok(false);
        };
        write(&self.input[range])?;
        self.selection_anchor = None;
        Ok(true)
    }

    /// Cut the selection: the text is removed only after `write` succeeds.
    pub(crate) fn cut_selection(
        &mut self,
        write: impl FnOnce(&str) -> std::io::Result<()>,
    ) -> std::io::Result<bool> {
        let Some(range) = self.selected_range() else {
            return Ok(false);
        };
        let text = self.input[range.clone()].to_owned();
        write(&text)?;
        self.replace_text(range, "");
        Ok(true)
    }

    /// Undo snapshot cap, matching the reference editor.
    const UNDO_LIMIT: usize = 200;

    /// Remember the state before an edit; the next edit drops the redo branch.
    fn push_undo(&mut self) {
        self.redo_stack.clear();
        self.undo_stack
            .push((self.input.clone(), self.cursor_position));
        if self.undo_stack.len() > Self::UNDO_LIMIT {
            self.undo_stack.remove(0);
        }
    }

    fn undo(&mut self) {
        let Some((input, cursor)) = self.undo_stack.pop() else {
            return;
        };
        let current = std::mem::replace(&mut self.input, input);
        self.redo_stack.push((current, self.cursor_position));
        self.cursor_position = self.chip_edge_nearest(cursor.min(self.input.len()));
        self.selection_anchor = None;
        self.clear_completions();
    }

    fn redo(&mut self) {
        let Some((input, cursor)) = self.redo_stack.pop() else {
            return;
        };
        let current = std::mem::replace(&mut self.input, input);
        self.undo_stack.push((current, self.cursor_position));
        self.cursor_position = self.chip_edge_nearest(cursor.min(self.input.len()));
        self.selection_anchor = None;
        self.clear_completions();
    }

    fn replace_text(&mut self, range: std::ops::Range<usize>, replacement: &str) {
        if !(range.is_empty() && replacement.is_empty()) {
            self.push_undo();
        }
        let position = range.start + replacement.len();
        self.input.replace_range(range, replacement);
        let start = self.input[..position].rfind('\n').map_or(0, |i| i + 1);
        let end = self.input[position..]
            .find('\n')
            .map_or(self.input.len(), |i| position + i);
        self.cursor_position = position;
        if start < position && position < end {
            self.cursor_position = self.input[start..end]
                .grapheme_indices(true)
                .map(|(offset, grapheme)| start + offset + grapheme.len())
                .find(|&offset| offset >= position)
                .unwrap_or(end);
        }
        self.selection_anchor = None;
        self.update_completions();
    }

    /// Show the newest entry before `end` that holds the query, ignoring case.
    fn search_history(&mut self, history: &[String], end: usize, index: &mut usize) {
        let query = self.history_search_query.to_lowercase();
        if let Some(found) = history[..end.min(history.len())]
            .iter()
            .rposition(|line| line.to_lowercase().contains(&query))
        {
            *index = found;
            self.input.clone_from(&history[found]);
            self.cursor_position = self.input.len();
            self.selection_anchor = None;
        }
    }

    fn browse_history(&mut self, up: bool, history: &[String], index: &mut usize) {
        if history.is_empty() {
            return;
        }
        // Outside of a walk through the history the arrow starts at the newest entry.
        if self.history_draft.is_none() {
            *index = history.len();
        }
        *index = (*index).min(history.len());
        if up {
            if *index == history.len() {
                self.history_draft = Some(self.input.clone());
            }
            *index = index.saturating_sub(1);
        } else if *index < history.len() {
            *index += 1;
        } else {
            return;
        }

        if let Some(input) = history.get(*index) {
            self.input.clone_from(input);
        } else if let Some(draft) = self.history_draft.take() {
            self.input = draft;
        }
        self.cursor_position = self.input.len();
        self.selection_anchor = None;
    }

    /// Move the queue edit selection by `direction` and load that item into
    /// the composer. Returns false when the queue is empty.
    pub(crate) fn cycle_queue(&mut self, direction: isize) -> bool {
        let len = self.queued_inputs.len();
        if len == 0 {
            return false;
        }
        let index = match self.queue_edit_index {
            None if direction > 0 => 0,
            None => len - 1,
            Some(index) => (index as isize + direction).rem_euclid(len as isize) as usize,
        };
        self.queue_edit_index = Some(index);
        self.input = self.queued_inputs[index].clone();
        self.cursor_position = self.input.len();
        self.selection_anchor = None;
        self.clear_completions();
        true
    }

    /// Keep the edit index aligned when `removed` items leave the front of the
    /// queue and start running. An edit of one of them ends: its item is gone.
    pub(crate) fn shift_queue_edit(&mut self, removed: usize) {
        self.queue_edit_index = self
            .queue_edit_index
            .and_then(|index| index.checked_sub(removed));
    }

    /// The text of the next turn from the queue: the plain messages from the
    /// front up to the first command, joined with `\n` into one message. A
    /// command (or a `!` shell line) at the front runs alone. The item under
    /// edit never goes out with its old text: at index `i > 0` at most `i`
    /// items are taken, and the edit follows its item. At index 0 the first
    /// item is taken alone and its edit ends (as before the merge existed).
    #[cfg(test)]
    pub(crate) fn take_next_queued(&mut self) -> Option<String> {
        self.take_next_queued_marked().map(|(text, _)| text)
    }

    /// Marks of the queue, one per text: a missing mark is false.
    fn align_queue_marks(&mut self) {
        let len = self.queued_inputs.len();
        self.queued_typed.truncate(len);
        while self.queued_typed.len() < len {
            self.queued_typed.push_back(false);
        }
    }

    /// Put a text at the back of the queue; `typed` is set only by the key handler.
    pub(crate) fn queue_push_back(&mut self, text: String, typed: bool) {
        self.align_queue_marks();
        self.queued_inputs.push_back(text);
        self.queued_typed.push_back(typed);
    }

    /// Put a text at the front of the queue; `typed` is set only by the key handler.
    pub(crate) fn queue_push_front(&mut self, text: String, typed: bool) {
        self.align_queue_marks();
        self.queued_inputs.push_front(text);
        self.queued_typed.push_front(typed);
    }

    /// Like [`Self::take_next_queued`], and whether the owner typed every taken text.
    pub(crate) fn take_next_queued_marked(&mut self) -> Option<(String, bool)> {
        self.align_queue_marks();
        let merged = if self
            .queued_inputs
            .front()
            .is_some_and(|text| runs_alone(text))
        {
            1
        } else {
            self.queued_inputs
                .iter()
                .take_while(|text| !runs_alone(text))
                .count()
        };
        let limit = match self.queue_edit_index {
            None => usize::MAX,
            Some(0) => 1,
            Some(index) => index,
        };
        let count = merged.min(limit);
        if count == 0 {
            return None;
        }
        let taken: Vec<String> = self.queued_inputs.drain(..count).collect();
        let typed = self.queued_typed.drain(..count).all(|mark| mark);
        self.shift_queue_edit(count);
        Some((taken.join("\n"), typed))
    }

    /// Ctrl+X in the composer. A selection is cut; with none, the queue item
    /// under edit is deleted (reference) and its text kept for Ctrl+S; otherwise
    /// Ctrl+X waits for a second key (Ctrl+S sends now). `wait` is the status
    /// text of the wait. Returns false when the key stays a plain key: history
    /// search and the agents overlay read it themselves.
    pub(crate) fn ctrl_x(
        &mut self,
        write: impl FnOnce(&str) -> std::io::Result<()>,
        wait: &str,
    ) -> bool {
        if self.selected_range().is_some() {
            if let Err(error) = self.cut_selection(write) {
                self.status_message = format!("Cut failed: {error}");
            }
            true
        } else if self.queue_edit_index.is_some() {
            let deleted = self
                .take_queue_edit()
                .filter(|text| !text.trim().is_empty());
            self.open_chord(wait, deleted);
            true
        } else if self.history_search_active || self.agents_overlay {
            false
        } else {
            self.open_chord(wait, None);
            true
        }
    }

    /// Ctrl+X waits for its second key. The status row shows `wait` until the wait ends.
    /// A Ctrl+X is no Esc: a double Esc starts over after it.
    fn open_chord(&mut self, wait: &str, deleted: Option<String>) {
        self.escape_at = None;
        self.ctrl_x_pending = true;
        self.chord = ChordMemory {
            shown: wait.to_owned(),
            before: std::mem::replace(&mut self.status_message, wait.to_owned()),
            deleted,
        };
    }

    /// End the Ctrl+X wait. The status row gets its earlier text back, unless
    /// something else wrote to it meanwhile. Returns the text of the queue item
    /// that Ctrl+X deleted, which no one asked to send.
    pub(crate) fn end_chord(&mut self) -> Option<String> {
        if !std::mem::take(&mut self.ctrl_x_pending) {
            return None;
        }
        let memory = std::mem::take(&mut self.chord);
        if self.status_message == memory.shown {
            self.status_message = memory.before;
        }
        memory.deleted
    }

    /// Any key ends the Ctrl+X wait, except Esc: that one closes the wait itself
    /// (`handle_key`). Ctrl+S asks to send now. Another key is handled as usual by
    /// the caller.
    pub(crate) fn finish_chord(&mut self, key: KeyEvent) -> Chord {
        if key.code == crossterm::event::KeyCode::Esc {
            return Chord::None;
        }
        let ctrl_s = key.code == crossterm::event::KeyCode::Char('s')
            && key
                .modifiers
                .contains(crossterm::event::KeyModifiers::CONTROL);
        let was_open = self.ctrl_x_pending;
        let deleted = self.end_chord();
        if was_open && ctrl_s {
            Chord::SendNow(deleted)
        } else {
            Chord::None
        }
    }

    /// Take the item under edit out of the queue and return the edited text.
    /// The caller sends it now or puts it at the front of the queue.
    pub(crate) fn take_queue_edit(&mut self) -> Option<String> {
        let index = self.queue_edit_index?;
        let text = self.take_expanded_input();
        self.clear_draft();
        self.align_queue_marks();
        self.edit_typed = false;
        if index < self.queued_inputs.len() {
            self.queued_inputs.remove(index);
            self.edit_typed = self.queued_typed.remove(index).unwrap_or(false);
        }
        Some(text)
    }

    /// Take the composer text, restoring collapsed pastes to their full text.
    pub(crate) fn take_expanded_input(&mut self) -> String {
        let mut input = std::mem::take(&mut self.input);
        for token in self.paste_tokens.drain(..) {
            if let Some(position) = input.find(&token.label) {
                input.replace_range(position..position + token.label.len(), &token.text);
            }
        }
        input
    }

    /// Visible slice of the message queue (reference `getQueueWindow`).
    pub fn queue_window(&self) -> QueueWindow {
        let len = self.queued_inputs.len();
        let start = self.queue_edit_index.map_or(0, |index| {
            index
                .saturating_sub(1)
                .min(len.saturating_sub(QUEUE_WINDOW))
        });
        let end = (start + QUEUE_WINDOW).min(len);
        QueueWindow {
            start,
            end,
            show_lead: start > 0,
            show_tail: end < len,
        }
    }

    /// Header row of the queue dock: `queued (N)` plus the edit hint, or the
    /// key that sends the queue now when no item is under edit.
    pub fn queue_header(&self, t: &crate::i18n::Translator) -> String {
        let mut header = t.text(
            "chatBits.queued.header",
            &[&self.queued_inputs.len().to_string()],
        );
        if let Some(index) = self.queue_edit_index {
            header.push_str(&t.text("chatBits.queued.editing", &[&(index + 1).to_string()]));
        } else {
            // Ctrl+Enter only reaches a terminal that reports extended keys.
            let key = if self.extended_keys {
                "ctrl+enter"
            } else {
                "ctrl+x ctrl+s"
            };
            header.push_str(&t.text("chatBits.queued.sendNow", &[key]));
        }
        header
    }

    /// Rows of the queue dock: header, window, lead and tail markers.
    pub fn queue_lines(&self, cols: usize, t: &crate::i18n::Translator) -> Vec<String> {
        if self.queued_inputs.is_empty() {
            return Vec::new();
        }
        let window = self.queue_window();
        let mut lines = vec![self.queue_header(t)];
        if window.show_lead {
            lines.push(" …".to_owned());
        }
        let max = cols.saturating_sub(10).max(16);
        for index in window.start..window.end {
            let marker = if self.queue_edit_index == Some(index) {
                '▸'
            } else {
                ' '
            };
            lines.push(format!(
                "{marker} {}. {}",
                index + 1,
                compact_preview(&self.queued_inputs[index], max)
            ));
        }
        if window.show_tail {
            lines.push(t.text(
                "chatBits.queued.more",
                &[&(self.queued_inputs.len() - window.end).to_string()],
            ));
        }
        lines
    }

    /// Replace the todo panel snapshot from the todo tool item list.
    pub fn set_todos(&mut self, items: Vec<TodoSnapshotItem>) {
        self.todo_snapshot = TodoSnapshot::from_items(items);
    }

    /// Reload the agents dock from the lineage directory, and the steps of the agent whose
    /// window is open. The dock shows the agents of the chat `chat_id` only. Returns true when
    /// something changed.
    pub fn poll_subagents(&mut self, dir: &std::path::Path, chat_id: &str) -> bool {
        let left_chat = self.follow_agents_chat(chat_id);
        let new_rows = self.poll_lineage(dir, chat_id);
        let shown = self.agents_detail_row();
        let new_steps = shown.is_some_and(|row| self.agents_steps.follow(dir, &row.id));
        left_chat || new_rows || new_steps
    }

    /// Drop what the dock holds of the previous chat when another chat opens: rows, cursor,
    /// snapshots and the window. The files stay, so the chat shows its agents again when it is
    /// open again. Returns true when something of the old chat was on the screen.
    fn follow_agents_chat(&mut self, chat_id: &str) -> bool {
        if self.agents_chat.as_deref() == Some(chat_id) {
            return false;
        }
        // The first poll opens the chat: the dock holds nothing of another chat yet.
        if self.agents_chat.replace(chat_id.to_owned()).is_none() {
            return false;
        }
        let shown = !self.subagents.is_empty()
            || !self.agents_history.is_empty()
            || self.agents_detail
            || self.agents_history_index.is_some();
        self.subagents.clear();
        self.agents_history.clear();
        self.agents_history_index = None;
        self.agents_selected = 0;
        self.agents_detail = false;
        self.agents_steps = subagents::Steps::default();
        self.agents_scroll = subagents::Scroll::default();
        self.agents_steering = None;
        self.agents_steer_text.clear();
        shown
    }

    fn poll_lineage(&mut self, dir: &std::path::Path, chat_id: &str) -> bool {
        // Records of earlier runs stay on disk; a child that an earlier, killed
        // process left as «started» would otherwise look like a live agent.
        let mut rows = subagents::read_chat_lineage(dir, chat_id);
        rows.retain(|row| row.started_at >= self.agents_since);
        if rows == self.subagents {
            return false;
        }
        self.agents_history.push(self.subagents.clone());
        if self.agents_history.len() > AGENTS_HISTORY_MAX {
            self.agents_history.remove(0);
            if let Some(index) = self.agents_history_index {
                self.agents_history_index = Some(index.saturating_sub(1));
            }
        }
        // A new agent or another status can move the rows: the cursor stays on its agent.
        let selected = self.agents_rows().into_iter().nth(self.agents_selected);
        self.subagents = rows;
        if let Some(selected) = selected {
            let find = |state: &Self| {
                let rows = state.agents_rows();
                rows.iter().position(|row| row.id == selected.id)
            };
            let mut index = find(self);
            if index.is_none() && self.agents_detail {
                // The filter hides an agent that has just ended; its window stays open.
                self.agents_filter = subagents::FilterMode::All;
                index = find(self);
            }
            self.agents_selected = index.unwrap_or(self.agents_selected);
        }
        self.clamp_agents_selected();
        true
    }

    /// The agent whose window is open.
    pub fn agents_detail_row(&self) -> Option<subagents::SubagentRow> {
        if !(self.agents_overlay && self.agents_detail) {
            return None;
        }
        self.agents_rows().into_iter().nth(self.agents_selected)
    }

    /// Rows of the agents overlay after the `s`/`f` ordering and filter,
    /// from the history snapshot when `[`/`]` is browsing one.
    pub fn agents_rows(&self) -> Vec<subagents::SubagentRow> {
        let source = self
            .agents_history_index
            .and_then(|index| self.agents_history.get(index))
            .unwrap_or(&self.subagents);
        subagents::prepare_rows(source, self.agents_sort, self.agents_filter)
    }

    /// Move through the lineage snapshots: -1 is older, +1 is newer; past the
    /// newest returns to the live rows.
    fn agents_history_step(&mut self, delta: isize) {
        let len = self.agents_history.len() as isize;
        let current = self
            .agents_history_index
            .map_or(len, |index| index as isize);
        let next = (current + delta).clamp(0, len);
        self.agents_history_index = if next >= len {
            None
        } else {
            Some(next as usize)
        };
        self.agents_selected = 0;
    }

    /// Keep the overlay cursor on a row of the filtered list.
    fn clamp_agents_selected(&mut self) {
        let len = self.agents_rows().len();
        self.agents_selected = self.agents_selected.min(len.saturating_sub(1));
    }

    /// Selects the next (+1) or the previous (-1) agent, round the ends of the list.
    fn step_agent(&mut self, delta: isize) {
        let len = self.agents_rows().len().max(1) as isize;
        self.agents_selected = (self.agents_selected as isize + delta).rem_euclid(len) as usize;
    }

    /// Keys of the Ctrl+T agents overlay. The window of another agent opens at its newest step.
    fn agents_overlay_key(&mut self, key: crossterm::event::KeyEvent) {
        let shown = self.agents_detail_row().map(|row| row.id);
        self.agents_key(key);
        if self.agents_detail_row().map(|row| row.id) != shown {
            self.agents_scroll = subagents::Scroll::default();
        }
    }

    /// Move, detail, sort, filter, steer, kill, close (reference `agentsOverlay.tsx`).
    fn agents_key(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::{KeyCode as Key, KeyModifiers};

        if let Some(id) = self.agents_steering.clone() {
            match key.code {
                Key::Esc => {
                    self.agents_steering = None;
                    self.agents_steer_text.clear();
                }
                Key::Enter => {
                    let text = self.agents_steer_text.trim();
                    if !text.is_empty() {
                        self.agents_steer_send = Some((id, text.to_owned()));
                    }
                    self.agents_steering = None;
                    self.agents_steer_text.clear();
                }
                Key::Backspace => {
                    self.agents_steer_text.pop();
                }
                Key::Char(character)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.agents_steer_text.push(character);
                }
                _ => {}
            }
            return;
        }

        if self.agents_detail {
            let page = self.agents_scroll.page();
            match key.code {
                Key::Up | Key::Char('k') => return self.agents_scroll.by(-1),
                Key::Down | Key::Char('j') => return self.agents_scroll.by(1),
                Key::PageUp => return self.agents_scroll.by(-page),
                Key::PageDown => return self.agents_scroll.by(page),
                Key::Home | Key::Char('g') => return self.agents_scroll.by(isize::MIN),
                Key::End | Key::Char('G') => return self.agents_scroll.by(isize::MAX),
                Key::Tab => return self.step_agent(1),
                Key::BackTab => return self.step_agent(-1),
                Key::Esc | Key::Left => {
                    self.agents_detail = false;
                    return;
                }
                _ => {}
            }
        }

        match key.code {
            Key::Esc | Key::Char('q') => self.agents_overlay = false,
            Key::Up | Key::Char('k') => {
                self.agents_selected = self.agents_selected.saturating_sub(1)
            }
            Key::Down | Key::Char('j') => {
                let len = self.agents_rows().len();
                self.agents_selected = (self.agents_selected + 1).min(len.saturating_sub(1))
            }
            Key::Enter => self.agents_detail = !self.agents_detail,
            Key::Char('t') | Key::Char('d') => self.agents_detail = true,
            Key::Char('h') if self.agents_detail => self.agents_detail = false,
            Key::Char('s') => {
                self.agents_sort = self.agents_sort.next();
                self.clamp_agents_selected();
            }
            Key::Char('f') => {
                self.agents_filter = self.agents_filter.next();
                self.clamp_agents_selected();
            }
            Key::Char('e') => {
                if let Some(row) = self.agents_rows().get(self.agents_selected) {
                    self.agents_steering = Some(row.id.clone());
                    self.agents_steer_text.clear();
                }
            }
            Key::Char('[') => self.agents_history_step(-1),
            Key::Char(']') => self.agents_history_step(1),
            Key::Char('g') => self.agents_gantt = !self.agents_gantt,
            Key::Char('x') | Key::Char('X') => {
                if let Some(row) = self.agents_rows().get(self.agents_selected).cloned() {
                    self.agents_kill = Some((row.id, key.code == Key::Char('X')));
                }
            }
            _ => {}
        }
    }

    /// Listen to the todo tool broadcast bus; `poll_todos` drains it.
    pub fn listen_todos(&mut self, events: &broadcast::Sender<TodoSnapshot>) {
        self.todo_events = Some(events.subscribe());
    }

    /// Drain pending todo snapshots without blocking. Returns true when the
    /// panel snapshot changed.
    pub fn poll_todos(&mut self) -> bool {
        let Some(mut receiver) = self.todo_events.take() else {
            return false;
        };
        let mut changed = false;
        loop {
            match receiver.try_recv() {
                Ok(snapshot) => {
                    self.todo_snapshot = snapshot;
                    changed = true;
                }
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(broadcast::error::TryRecvError::Empty) => {
                    self.todo_events = Some(receiver);
                    break;
                }
                Err(broadcast::error::TryRecvError::Closed) => break,
            }
        }
        changed
    }

    /// Set the model context limit shown in the status bar.
    pub fn set_context_max(&mut self, max: Option<usize>) {
        self.context_max = max;
    }

    fn clear_completions(&mut self) {
        self.completions.clear();
        self.completion_index = None;
        self.file_search_live = false;
    }

    fn accept_completion(&mut self) {
        let Some(text) = self
            .completions
            .get(self.completion_index.unwrap_or(0))
            .cloned()
        else {
            return;
        };
        let start = self.completion_start;
        let word_end = self.input[self.cursor_position..]
            .find(char::is_whitespace)
            .map_or(self.input.len(), |end| self.cursor_position + end);
        // A chip is no part of the word: the word ends in front of the next chip.
        let end = self
            .chip_ranges()
            .iter()
            .map(|chip| chip.start)
            .find(|&chip_start| chip_start >= self.cursor_position)
            .map_or(word_end, |chip_start| word_end.min(chip_start));
        self.replace_text(start..end, &text);
        self.clear_completions();
    }

    /// Update suggestions for the word immediately before the cursor.
    fn update_completions(&mut self) {
        self.clear_completions();
        let before = &self.input[..self.cursor_position];
        let start = before.rfind(char::is_whitespace).map_or(0, |index| {
            index + before[index..].chars().next().map_or(0, char::len_utf8)
        });
        // The whitespace inside a chip does not start a word: the word starts after the chip.
        let start = self.chip_edge_right(start).min(self.cursor_position);
        let word = &before[start..];
        self.completion_start = start;

        let full_command = start == 0 && word.starts_with('/') && !word[1..].contains('/');
        if full_command {
            self.completions = crate::commands::autocomplete(word)
                .into_iter()
                .map(str::to_owned)
                .collect();
        }
        // `/name` in the middle of the text names a skill for the model.
        if start > 0 && word.starts_with('/') && !word[1..].contains('/') {
            self.completions = complete_skill(&hermes_config::hermes_home().join("skills"), word);
        }
        if before[..start].trim_end() == "/image" && !before[..start].ends_with("/image") {
            let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            self.completions = complete_image_path(&cwd, word);
        } else if matches!(before[..start].trim_end(), "/load" | "/resume") {
            self.completions =
                complete_session(&hermes_config::hermes_home().join("sessions"), word);
        } else if self.completions.is_empty()
            && !word.contains("://")
            && (word.starts_with(['.', '~', '@']) || word.contains('/'))
        {
            let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            self.file_search_live = at_query(word).is_some();
            // No runtime here (unit tests): a no-op notify is enough.
            let search = self
                .file_search
                .get_or_insert_with(|| FileSearch::new(std::sync::Arc::new(|| {})));
            self.completions = complete_at(
                search,
                &cwd,
                word,
                RESPECT_GITIGNORE.load(std::sync::atomic::Ordering::Relaxed),
            );
        }
        self.completion_index = (!self.completions.is_empty()).then_some(0);
    }

    /// New file-search results arrived: redo the menu if the word at the cursor is still an
    /// `@` search query, and keep the selected row when it is still listed.
    pub fn file_search_ready(&mut self) {
        if !self.file_search_live {
            return;
        }
        let selected = self
            .completion_index
            .and_then(|index| self.completions.get(index))
            .cloned();
        self.update_completions();
        if let Some(index) =
            selected.and_then(|text| self.completions.iter().position(|row| *row == text))
        {
            self.completion_index = Some(index);
        }
    }

    fn line_start(&self) -> usize {
        self.input[..self.cursor_position]
            .rfind('\n')
            .map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        self.input[self.cursor_position..]
            .find('\n')
            .map_or(self.input.len(), |i| self.cursor_position + i)
    }

    fn current_column(&self) -> usize {
        self.input[self.line_start()..self.cursor_position].width()
    }

    fn position_at_column(&self, start: usize, end: usize) -> usize {
        let column = self.current_column();
        let mut position = start;
        let mut width = 0;
        for grapheme in self.input[start..end].graphemes(true) {
            width += grapheme.width();
            if width > column {
                break;
            }
            position += grapheme.len();
        }
        // A chip is one unit: the cursor never stops inside it.
        self.chip_edge_nearest(position)
    }

    fn cursor_up(&self) -> Option<usize> {
        let end = self.line_start().checked_sub(1)?;
        let start = self.input[..end].rfind('\n').map_or(0, |i| i + 1);
        Some(self.position_at_column(start, end))
    }

    fn cursor_down(&self) -> Option<usize> {
        let end = self.line_end();
        if end == self.input.len() {
            return None;
        }
        let start = end + 1;
        let end = self.input[start..]
            .find('\n')
            .map_or(self.input.len(), |i| start + i);
        Some(self.position_at_column(start, end))
    }

    fn left_edge(&self) -> usize {
        let start = self.line_start();
        if self.cursor_position == start {
            return start.saturating_sub(1);
        }
        let target = self.input[start..self.cursor_position]
            .graphemes(true)
            .next_back()
            .map(str::len)
            .map_or(start, |len| self.cursor_position - len);
        // A chip is crossed in one step.
        self.chip_edge_left(target)
    }

    fn right_edge(&self) -> usize {
        let end = self.line_end();
        if self.cursor_position == end {
            return (end + 1).min(self.input.len());
        }
        let target = self.input[self.cursor_position..end]
            .graphemes(true)
            .next()
            .map(str::len)
            .map_or(end, |len| self.cursor_position + len);
        self.chip_edge_right(target)
    }

    fn word_left(&self) -> usize {
        let target = self.input[..self.cursor_position]
            .grapheme_indices(true)
            .rev()
            .skip_while(|(_, grapheme)| whitespace_grapheme(grapheme))
            .take_while(|(_, grapheme)| !whitespace_grapheme(grapheme))
            .last()
            .map_or(0, |(position, _)| position);
        // The space inside a chip is no word break.
        self.chip_edge_left(target)
    }

    fn word_right(&self) -> usize {
        let target = self.input[self.cursor_position..]
            .grapheme_indices(true)
            .skip_while(|(_, grapheme)| whitespace_grapheme(grapheme))
            .find(|(_, grapheme)| whitespace_grapheme(grapheme))
            .map_or(self.input.len(), |(position, _)| {
                self.cursor_position + position
            });
        self.chip_edge_right(target)
    }

    /// Get the spinner character for the current frame.
    pub fn spinner_char(&self) -> char {
        const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
        SPINNER[self.spinner_frame % SPINNER.len()]
    }

    /// Advance the spinner frame.
    pub fn tick_spinner(&mut self) {
        self.spinner_frame = self.spinner_frame.wrapping_add(1);
    }

    /// Toggle the fold state of the most recent tool output section.
    pub fn toggle_last_tool_output(&mut self) {
        let last = self
            .live
            .iter_mut()
            .rev()
            .find_map(|segment| match segment {
                LiveSegment::Tool(tool) => tool.section.as_mut(),
                _ => None,
            });
        if let Some(section) = last {
            section.is_expanded = !section.is_expanded;
        }
    }

    /// Stream cursor blink state: spinner ticks every 100 ms, the cursor blinks every 420 ms.
    pub fn cursor_visible(&self) -> bool {
        (self.spinner_frame as u64 * 100 / 420).is_multiple_of(2)
    }
}

/// Readers of the live segments for the tests of the old flat fields.
#[cfg(test)]
impl TuiState {
    /// Answer text of the running turn.
    pub(crate) fn live_text(&self) -> String {
        self.live
            .iter()
            .filter_map(|segment| match segment {
                LiveSegment::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Tool results, in the order the calls started.
    pub(crate) fn tool_sections(&self) -> Vec<&ToolOutputSection> {
        self.live
            .iter()
            .filter_map(|segment| match segment {
                LiveSegment::Tool(tool) => tool.section.as_ref(),
                _ => None,
            })
            .collect()
    }

    /// Calls that still show the running mark.
    pub(crate) fn running_tools(&self) -> Vec<&LiveTool> {
        self.live
            .iter()
            .filter_map(|segment| match segment {
                LiveSegment::Tool(tool) if tool.section.is_none() => Some(tool.as_ref()),
                _ => None,
            })
            .collect()
    }
}

/// Visible slice of the message queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueWindow {
    /// First shown queue index.
    pub start: usize,
    /// One past the last shown queue index.
    pub end: usize,
    /// Some earlier items are hidden.
    pub show_lead: bool,
    /// Some later items are hidden.
    pub show_tail: bool,
}

/// One line, whitespace collapsed, cut to `max` characters with an ellipsis.
fn compact_preview(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max {
        return line;
    }
    let mut preview: String = line.chars().take(max.saturating_sub(1)).collect();
    preview.push('…');
    preview
}

/// Head and tail of a long text, whitespace collapsed, for a paste chip.
fn edge_preview(text: &str) -> String {
    let one = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("]]", "] ]");
    if one.chars().count() <= PASTE_HEAD + PASTE_TAIL + 4 {
        return one;
    }
    let head: String = one.chars().take(PASTE_HEAD).collect();
    let tail: String = one
        .chars()
        .rev()
        .take(PASTE_TAIL)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{}.. {}", head.trim_end(), tail.trim_start())
}

/// Composer chip for a collapsed paste: `[[ head.. [N lines] .. tail ]]`.
fn paste_label(text: &str, lines: usize) -> String {
    let preview = edge_preview(text);
    let chip = format!("[{lines} lines]");
    if preview.is_empty() {
        return format!("[[ {chip} ]]");
    }
    match preview.split_once(".. ") {
        Some((head, tail)) => format!(
            "[[ {}.. {chip} .. {} ]]",
            head.trim_end(),
            tail.trim_start()
        ),
        None => format!("[[ {preview} {chip} ]]"),
    }
}

fn whitespace_grapheme(grapheme: &str) -> bool {
    grapheme.chars().next().is_some_and(char::is_whitespace)
}

// Process-wide flag, so the input handler needs no config plumbing.
static RESPECT_GITIGNORE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// `display.respect_gitignore`: hide `.gitignore`d paths from `@` file search.
pub fn set_respect_gitignore(on: bool) {
    RESPECT_GITIGNORE.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn respect_gitignore() -> bool {
    RESPECT_GITIGNORE.load(std::sync::atomic::Ordering::Relaxed)
}

/// `@name` searches the whole tree under `cwd` (fuzzy, best score first);
/// `@dir/` and plain paths keep the one-directory listing.
fn complete_at(
    search: &mut FileSearch,
    cwd: &std::path::Path,
    word: &str,
    respect_gitignore: bool,
) -> Vec<String> {
    match at_query(word) {
        Some((kind, query)) => search.search(cwd, query, kind, respect_gitignore),
        None => complete_path(cwd, word),
    }
}

/// `(kind, query)` when `word` is an `@` search query: `@file:` -> `Some(false)`,
/// `@folder:` -> `Some(true)`, plain `@` -> `None`. Empty queries and `/` go to path listing.
fn at_query(word: &str) -> Option<(Option<bool>, &str)> {
    let (kind, query) = if let Some(q) = word.strip_prefix("@file:") {
        (Some(false), q)
    } else if let Some(q) = word.strip_prefix("@folder:") {
        (Some(true), q)
    } else {
        (None, word.strip_prefix('@')?)
    };
    (!query.is_empty() && !query.contains('/')).then_some((kind, query))
}

fn complete_path(cwd: &std::path::Path, word: &str) -> Vec<String> {
    complete_path_filtered(cwd, word, false)
}

/// Folders and picture files (`png`, `jpg`, `jpeg`, `gif`, `webp`) for `/image`.
fn complete_image_path(cwd: &std::path::Path, word: &str) -> Vec<String> {
    complete_path_filtered(cwd, word, true)
}

fn is_picture_name(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["png", "jpg", "jpeg", "gif", "webp"]
                .iter()
                .any(|picture| extension.eq_ignore_ascii_case(picture))
        })
}

fn complete_path_filtered(cwd: &std::path::Path, word: &str, pictures_only: bool) -> Vec<String> {
    use std::path::{Path, PathBuf};

    let (kind, path) = if let Some(path) = word.strip_prefix("@file:") {
        (Some(false), path)
    } else if let Some(path) = word.strip_prefix("@folder:") {
        (Some(true), path)
    } else {
        (None, word.strip_prefix('@').unwrap_or(word))
    };
    let (prefix, partial) = path
        .rfind('/')
        .map_or(("", path), |index| path.split_at(index + 1));
    let directory = if let Some(relative) = prefix.strip_prefix("~/") {
        let Some(home) = dirs::home_dir() else {
            return Vec::new();
        };
        home.join(relative)
    } else if Path::new(prefix).is_absolute() {
        PathBuf::from(prefix)
    } else {
        cwd.join(prefix)
    };

    let Ok(entries) = directory.read_dir() else {
        return Vec::new();
    };
    let partial = partial.to_lowercase();
    let mut matches = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !name.to_lowercase().starts_with(&partial)
                || (name.starts_with('.') && !partial.starts_with('.'))
                || name.chars().any(char::is_control)
            {
                return None;
            }

            let directory = entry
                .file_type()
                .ok()
                .is_some_and(|kind| kind.is_dir() || kind.is_symlink() && entry.path().is_dir());
            if kind.is_some_and(|expected| expected != directory) {
                return None;
            }
            if pictures_only && !directory && !is_picture_name(&name) {
                return None;
            }
            let marker = if word.starts_with('@') {
                if directory {
                    "@folder:"
                } else {
                    "@file:"
                }
            } else {
                ""
            };
            let suffix = if directory { "/" } else { "" };
            Some(format!("{marker}{prefix}{name}{suffix}"))
        })
        .collect::<Vec<_>>();
    matches.sort_unstable();
    matches.truncate(30);
    matches
}

fn complete_session(directory: &std::path::Path, prefix: &str) -> Vec<String> {
    let Ok(entries) = directory.read_dir() else {
        return Vec::new();
    };
    let mut sessions = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let session = name.strip_suffix(".json")?;
            (session.starts_with(prefix) && !session.chars().any(char::is_whitespace))
                .then(|| session.to_owned())
        })
        .collect::<Vec<_>>();
    sessions.sort_unstable();
    sessions.truncate(30);
    sessions
}

/// Installed skills as `/name` that start with `word`: `<skills>/name` and `<skills>/category/name`.
fn complete_skill(skills: &std::path::Path, word: &str) -> Vec<String> {
    let folders = |directory: &std::path::Path| {
        directory
            .read_dir()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect::<Vec<_>>()
    };
    let mut names = folders(skills)
        .into_iter()
        .flat_map(|folder| {
            if folder.join("SKILL.md").is_file() {
                vec![folder]
            } else {
                folders(&folder)
            }
        })
        .filter(|folder| folder.join("SKILL.md").is_file())
        .filter_map(|folder| Some(format!("/{}", folder.file_name()?.to_str()?)))
        .filter(|name| name.starts_with(word))
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.truncate(30);
    names
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

pub mod clipboard;
pub(crate) mod closed_chat;
mod cursor_backend;
mod history;
pub mod images;
mod overlays;
/// Render the full TUI frame.
pub(crate) mod runtime;
pub mod subagents;
mod topic_inbox;
mod view;

use cursor_backend::{CursorTrackingBackend, TuiTerminal};
pub use hermes_file_search::FileSearch;
pub use overlays::Prompt;
pub(crate) use overlays::{install_approval, install_clarify};
pub(crate) use overlays::{DELETE_SESSION, NEW_SESSION};
pub use runtime::{run, run_mode, run_native};

pub fn render(frame: &mut Frame, app: &App, state: &mut TuiState) {
    let goal = app.goal_row();
    view::View::new(&crate::skin_engine::terminal_theme()).render(
        frame,
        state,
        Some(&app.messages),
        &app.current_model,
        &app.session_id,
        goal.as_ref(),
    );
}

/// A handle for sending streaming deltas to the TUI.
///
/// Clone this and pass it to the agent loop's streaming callback.
/// The TUI will accumulate deltas and display them in real time.
#[derive(Clone)]
pub struct StreamHandle {
    sender: mpsc::UnboundedSender<Event>,
}

impl StreamHandle {
    pub(crate) fn send_status(&self, message: String) {
        let _ = self.sender.send(Event::Message(message));
    }

    pub(crate) fn send_child_finished(&self) {
        let _ = self.sender.send(Event::ChildFinished);
    }

    pub(crate) fn send_activity(&self, message: String) {
        let _ = self.sender.send(Event::Activity(message));
    }

    /// Send a streaming text delta to the TUI.
    pub fn send_delta(&self, text: &str) {
        let _ = self.sender.send(Event::StreamDelta(text.to_string()));
    }

    /// Send a full streaming chunk to the TUI event loop.
    pub fn send_chunk(&self, chunk: StreamChunk) {
        let _ = self.sender.send(Event::StreamChunk(chunk));
    }

    /// Signal that the agent has finished.
    pub fn send_done(&self) {
        let _ = self.sender.send(Event::AgentDone);
    }

    pub(crate) fn send_tool(
        &self,
        call_id: &str,
        name: &str,
        arguments: &serde_json::Value,
        active: bool,
        preview: Option<String>,
    ) {
        let _ = self.sender.send(Event::Tool {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            arguments: arguments.clone(),
            active,
            preview,
        });
    }

    pub(crate) fn send_tool_result(&self, done: &hermes_agent::ToolDone<'_>) {
        let _ = self.sender.send(Event::ToolResult {
            call_id: done.call_id.to_owned(),
            name: done.name.to_owned(),
            output: done.output.to_owned(),
            is_error: done.is_error,
            elapsed: done.elapsed,
        });
    }

    pub(crate) fn send_usage(&self, usage: hermes_core::UsageStats) {
        let _ = self.sender.send(Event::Usage(usage));
    }

    /// Ask with display rows separate from the returned values; `new_session`
    /// enables Ctrl+N, which answers with [`NEW_SESSION`].
    pub(crate) async fn ask_values(
        &self,
        question: &str,
        choices: &[String],
        values: &[String],
        new_session: bool,
    ) -> Option<String> {
        let (prompt, response) = Prompt::with_values(question, choices, values, new_session);
        self.sender
            .send(Event::Prompt(std::sync::Arc::new(prompt)))
            .ok()?;
        response.await.ok()
    }

    /// Show read-only text in a scrollable overlay; returns once the user closes it.
    pub(crate) async fn show_pager(&self, title: &str, lines: Vec<String>) {
        let (prompt, response) = Prompt::with_pager(title, lines);
        if self
            .sender
            .send(Event::Prompt(std::sync::Arc::new(prompt)))
            .is_ok()
        {
            // The overlay never answers: a closed channel means it was closed.
            let _ = response.await;
        }
    }

    /// Ask the user to approve a dangerous command; the answer is one of
    /// `once`, `session`, `always` or `deny`. `remembers` is what the "always"
    /// row names: the start of the command and the folder.
    pub(crate) async fn ask_approval(
        &self,
        description: &str,
        command: &str,
        allow_permanent: bool,
        smart_denied: bool,
        remembers: Option<String>,
    ) -> Option<String> {
        let (prompt, response) = Prompt::with_approval(
            description,
            command,
            allow_permanent,
            smart_denied,
            remembers,
        );
        self.sender
            .send(Event::Prompt(std::sync::Arc::new(prompt)))
            .ok()?;
        response.await.ok()
    }

    /// Ask for a secret. The value shows as `*` unless `reveal`; cancel
    /// (Esc/Ctrl+C) answers with an empty string.
    pub async fn ask_masked(&self, label: &str, sub: Option<&str>, reveal: bool) -> String {
        let (prompt, response) = Prompt::with_masked(label, sub, reveal);
        if self
            .sender
            .send(Event::Prompt(std::sync::Arc::new(prompt)))
            .is_err()
        {
            return String::new();
        }
        response.await.unwrap_or_default()
    }
}

impl From<mpsc::UnboundedSender<Event>> for StreamHandle {
    fn from(sender: mpsc::UnboundedSender<Event>) -> Self {
        Self { sender }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Production `complete_at` on a fresh index: wait for the walk and the matcher, then ask again.
    fn complete_at(cwd: &std::path::Path, word: &str, respect_gitignore: bool) -> Vec<String> {
        let mut search = FileSearch::new(std::sync::Arc::new(|| {}));
        super::complete_at(&mut search, cwd, word, respect_gitignore);
        search.wait_idle();
        super::complete_at(&mut search, cwd, word, respect_gitignore)
    }

    #[test]
    fn test_tui_state_default() {
        let state = TuiState::default();
        assert!(state.input.is_empty());
        assert_eq!(state.cursor_position, 0);
        assert!(state.completions.is_empty());
        assert!(!state.processing);
        assert!(state.selection_anchor.is_none());
        assert!(!state.history_search_active);
    }

    #[test]
    fn test_multiline_cursor_helpers() {
        let mut state = TuiState::default();
        state.input = "line1\nline2\nline3".to_string();
        // Cursor at start of line2 (byte 6)
        state.cursor_position = 6;
        assert_eq!(state.line_start(), 6);
        assert_eq!(state.line_end(), 11);
        assert_eq!(state.current_column(), 0);

        // Move up should go to line1
        let up = state.cursor_up();
        assert_eq!(up, Some(0));

        // Cursor at middle of line2
        state.cursor_position = 8; // "li" of line2
        assert_eq!(state.current_column(), 2);
        let down = state.cursor_down();
        assert_eq!(down, Some(14)); // "li" of line3
    }

    #[test]
    fn test_spinner_char() {
        let mut state = TuiState::default();
        let c1 = state.spinner_char();
        state.tick_spinner();
        let c2 = state.spinner_char();
        assert_ne!(c1, c2);
    }

    #[test]
    fn multiline_cursor_lands_on_a_unicode_boundary() {
        let state = TuiState {
            input: "abc\nф🙂abc".into(),
            cursor_position: 3,
            ..TuiState::default()
        };

        let next = state.cursor_down().expect("second line");
        assert!(state.input.is_char_boundary(next));
        assert_eq!(&state.input[4..next], "ф🙂");
    }

    #[test]
    fn test_tool_output_section() {
        let section = ToolOutputSection::new(
            "test_tool".to_string(),
            "line1\nline2\nline3\nline4\nline5".to_string(),
        );
        assert!(!section.is_expanded);
        let display = section.display_text();
        assert!(display.contains("line1"));
        assert!(display.contains("more lines"));
    }

    #[test]
    fn empty_tool_output_shows_a_placeholder() {
        let section = ToolOutputSection::new("noop".to_string(), "  \n".to_string());
        assert_eq!(section.display_text(), "(empty tool result)");
    }

    #[test]
    fn expanding_a_tool_section_shows_every_line() {
        let mut state = TuiState::default();
        state.tool_result(
            "c1",
            "tool",
            "1\n2\n3\n4\n5",
            false,
            std::time::Duration::ZERO,
        );
        let collapsed = state.tool_sections()[0].display_text().lines().count();
        state.toggle_last_tool_output();
        assert!(state.tool_sections()[0].is_expanded);
        assert!(state.tool_sections()[0].display_text().lines().count() > collapsed);
    }

    #[test]
    fn stream_cursor_blinks_every_420_ms() {
        let mut state = TuiState::default();
        assert!(state.cursor_visible());
        state.spinner_frame = 4; // 400 ms
        assert!(state.cursor_visible());
        state.spinner_frame = 5; // 500 ms
        assert!(!state.cursor_visible());
        state.spinner_frame = 9; // 900 ms
        assert!(state.cursor_visible());
    }

    #[test]
    fn test_tui_state_completions_update() {
        let mut state = TuiState::default();
        state.input = "/mod".to_string();
        state.cursor_position = state.input.len();
        state.update_completions();
        assert!(state.completions.contains(&"/model".to_string()));

        state.input = "/st".to_string();
        state.cursor_position = state.input.len();
        state.update_completions();
        assert!(state.completions.contains(&"/steer".to_string()));
    }

    #[test]
    fn ctrl_p_expands_and_folds_a_collapsed_paste() {
        let mut state = TuiState::default();
        let long = "a\nb\nc\nd\ne";
        state.paste(long);
        let chip = state.input.clone();
        assert!(chip.starts_with("[["));
        assert!(state.toggle_paste_expansion());
        assert_eq!(state.input, long);
        assert!(state.toggle_paste_expansion());
        assert_eq!(state.input, chip);
    }

    /// A real 1x1 PNG.
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8,
        0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    /// Run `body` with a temporary home; the picture folder lands there.
    fn with_temp_home(body: impl FnOnce(&std::path::Path)) {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let old = std::env::var_os("HERMES_HOME");
        std::env::set_var("HERMES_HOME", home.path());
        body(home.path());
        match old {
            Some(value) => std::env::set_var("HERMES_HOME", value),
            None => std::env::remove_var("HERMES_HOME"),
        }
    }

    // The chip does not carry the `vision_analyze` note; it carries a
    // marker that `split_pictures` turns into an attached picture (the note is only for a
    // model that cannot see, see `blind_text`).
    #[test]
    fn a_pasted_image_path_attaches_the_picture() {
        with_temp_home(|home| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("my cat.png");
            std::fs::write(&path, TINY_PNG).unwrap();
            let mut state = TuiState::default();

            // A dropped file arrives quoted or with escaped spaces.
            state.paste(&format!("'{}'", path.display()));
            state.paste(&path.display().to_string().replace(' ', "\\ "));
            assert_eq!(state.input, "[Image #1][Image #2]");
            assert!(state.draft_has_pictures());

            let sent = state.take_expanded_input();
            let (text, pictures) = images::split_pictures(&sent);
            assert_eq!(text, "[Image #1][Image #2]");
            assert_eq!(pictures.len(), 2);
            assert_eq!(std::fs::read(&pictures[0].path).unwrap(), TINY_PNG);
            assert!(pictures[0]
                .path
                .starts_with(&home.join("images").display().to_string()));
            let blind = images::blind_text(&sent);
            assert!(blind.contains("vision_analyze"), "{blind}");

            // A path to anything else stays text.
            state.clear_draft();
            state.paste("/nowhere/cat.png");
            assert_eq!(state.input, "/nowhere/cat.png");
        });
    }

    #[test]
    fn a_picture_chip_appears_when_the_copy_is_done_and_a_submit_waits_for_it() {
        with_temp_home(|_| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a.png");
            std::fs::write(&path, TINY_PNG).unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut state = TuiState::default();
                state.attach_image(&path);
                assert!(state.is_attaching(), "the copy runs apart");
                assert!(state.input.is_empty(), "no chip before the copy is done");
                state.finish_attachments().await;
                assert!(!state.is_attaching());
                assert_eq!(state.input, "[Image #1]");
                assert!(state.draft_has_pictures());
            });
        });
    }

    #[test]
    fn an_undone_draft_gets_its_chips_back() {
        with_temp_home(|_| {
            let image = hermes_core::ImageAttachment {
                path: "/images/dddd.png".into(),
                media_type: "image/png".into(),
            };
            let marker = images::register_attachment(&image);
            let mut state = TuiState::default();
            state.restore_draft(format!("see {marker}"));
            assert_eq!(state.input, "see [Image #1]");
            assert!(state.draft_has_pictures());
            let sent = state.take_expanded_input();
            assert_eq!(images::split_pictures(&sent).1, vec![image]);
        });
    }

    #[test]
    fn a_deleted_chip_sends_nothing() {
        with_temp_home(|_| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a.png");
            std::fs::write(&path, TINY_PNG).unwrap();
            let mut state = TuiState::default();
            state.attach_image(&path);
            state.input = "hello".into();
            assert!(!state.draft_has_pictures());
            let sent = state.take_expanded_input();
            assert_eq!(sent, "hello");
            assert!(images::split_pictures(&sent).1.is_empty());
        });
    }

    /// A composer that holds `input` and, for each label, a collapsed chip whose text is
    /// `<label>`. The cursor stands at the start.
    fn state_with_chips(input: &str, labels: &[&str]) -> TuiState {
        let mut state = TuiState::default();
        for label in labels {
            state.paste_tokens.push(PasteToken {
                label: (*label).to_owned(),
                text: format!("<{label}>"),
                expanded: false,
            });
        }
        state.input = input.to_owned();
        state.cursor_position = 0;
        state
    }

    /// Press one key in a composer that has no history to browse.
    fn tap(
        state: &mut TuiState,
        code: crossterm::event::KeyCode,
        modifiers: crossterm::event::KeyModifiers,
    ) {
        press(state, code, modifiers, &[], &mut 0);
    }

    /// True when `position` lies strictly inside one of the chips of the draft.
    fn inside_a_chip(state: &TuiState, position: usize) -> bool {
        state
            .chip_ranges()
            .iter()
            .any(|range| range.start < position && position < range.end)
    }

    #[test]
    fn arrows_step_over_a_picture_chip_as_one_unit() {
        use crossterm::event::{KeyCode, KeyModifiers as Mod};

        // Cyrillic text, then two chips side by side, then more text.
        let mut state = state_with_chips(
            "Дом [Image #1][Image #2] конец",
            &["[Image #1]", "[Image #2]"],
        );
        let first = state.input.find("[Image #1]").unwrap();
        let second = first + "[Image #1]".len();
        let after = second + "[Image #2]".len();
        assert_eq!(state.chip_ranges(), vec![first..second, second..after]);

        // Left crosses a chip in one step; the text around it moves by one character.
        state.cursor_position = after + 1;
        let mut stops = Vec::new();
        for _ in 0..6 {
            tap(&mut state, KeyCode::Left, Mod::NONE);
            stops.push(state.cursor_position);
        }
        assert_eq!(
            stops,
            [after, second, first, first - 1, first - 3, first - 5]
        );

        // Right does the same from the other side.
        let mut stops = Vec::new();
        for _ in 0..5 {
            tap(&mut state, KeyCode::Right, Mod::NONE);
            stops.push(state.cursor_position);
        }
        assert_eq!(stops, [first - 3, first - 1, first, second, after]);

        // Shift takes the chip as a whole, and a second chip after it.
        state.cursor_position = second;
        tap(&mut state, KeyCode::Left, Mod::SHIFT);
        assert_eq!(state.selected_range(), Some(first..second));
        state.selection_anchor = None;
        state.cursor_position = first;
        tap(&mut state, KeyCode::Right, Mod::SHIFT);
        assert_eq!(state.selected_range(), Some(first..second));
        tap(&mut state, KeyCode::Right, Mod::SHIFT);
        assert_eq!(state.selected_range(), Some(first..after));

        // The same long paste twice: each token takes its own occurrence of the label.
        let label = "[[ слово.. [5 lines] .. хвост ]]";
        let mut state = state_with_chips(&format!("а {label} б {label} в"), &[label, label]);
        let one = state.input.find(label).unwrap();
        let two = state.input.rfind(label).unwrap();
        assert_ne!(one, two);
        assert_eq!(
            state.chip_ranges(),
            vec![one..one + label.len(), two..two + label.len()]
        );
        state.cursor_position = two + label.len();
        tap(&mut state, KeyCode::Left, Mod::NONE);
        assert_eq!(state.cursor_position, two);
        for _ in 0..3 {
            tap(&mut state, KeyCode::Left, Mod::NONE);
        }
        assert_eq!(state.cursor_position, one + label.len());
        tap(&mut state, KeyCode::Left, Mod::NONE);
        assert_eq!(state.cursor_position, one);

        // A label typed by hand has no token: it is plain text. So is the label of an expanded
        // token.
        let mut state = state_with_chips("[Image #7] [Image #1]", &["[Image #1]"]);
        assert_eq!(state.chip_ranges(), vec![11..21]);
        state.cursor_position = 10;
        tap(&mut state, KeyCode::Left, Mod::NONE);
        assert_eq!(state.cursor_position, 9);
        state.paste_tokens[0].expanded = true;
        assert!(state.chip_ranges().is_empty());
        state.cursor_position = 21;
        tap(&mut state, KeyCode::Left, Mod::NONE);
        assert_eq!(state.cursor_position, 20);
    }

    #[test]
    fn word_keys_and_deletes_take_a_picture_chip_as_one_unit() {
        use crossterm::event::{KeyCode, KeyModifiers as Mod};

        let text = "Дом [Image #1][Image #2] конец";
        let fresh = || state_with_chips(text, &["[Image #1]", "[Image #2]"]);
        let first = text.find("[Image #1]").unwrap();
        let second = first + "[Image #1]".len();
        let after = second + "[Image #2]".len();

        // Word moves to the left stop at the edge of a chip, then in front of the word.
        for (code, modifiers) in [
            (KeyCode::Left, Mod::CONTROL),
            (KeyCode::Left, Mod::ALT),
            (KeyCode::Char('b'), Mod::ALT),
        ] {
            let mut state = fresh();
            state.cursor_position = after;
            let mut stops = Vec::new();
            for _ in 0..4 {
                tap(&mut state, code, modifiers);
                stops.push(state.cursor_position);
            }
            assert_eq!(stops, [second, first, 0, 0], "{code:?} {modifiers:?}");
        }

        // Word moves to the right: the whitespace inside a chip is no stop.
        for (code, modifiers) in [
            (KeyCode::Right, Mod::CONTROL),
            (KeyCode::Right, Mod::ALT),
            (KeyCode::Char('f'), Mod::ALT),
        ] {
            let mut state = fresh();
            let mut stops = Vec::new();
            for _ in 0..4 {
                tap(&mut state, code, modifiers);
                stops.push(state.cursor_position);
            }
            assert_eq!(
                stops,
                [first - 1, second, after, text.len()],
                "{code:?} {modifiers:?}"
            );
        }

        // One key at the right edge removes the whole chip, whichever delete key it is.
        let without_first = "Дом [Image #2] конец";
        for (code, modifiers) in [
            (KeyCode::Backspace, Mod::NONE),
            (KeyCode::Backspace, Mod::CONTROL),
            (KeyCode::Backspace, Mod::ALT),
            (KeyCode::Char('w'), Mod::CONTROL),
        ] {
            let mut state = fresh();
            state.cursor_position = second;
            tap(&mut state, code, modifiers);
            assert_eq!(state.input, without_first, "{code:?} {modifiers:?}");
            assert_eq!(state.cursor_position, first, "{code:?} {modifiers:?}");
        }

        // The same at the left edge.
        for (code, modifiers) in [
            (KeyCode::Delete, Mod::NONE),
            (KeyCode::Delete, Mod::CONTROL),
            (KeyCode::Char('d'), Mod::CONTROL),
            (KeyCode::Char('d'), Mod::ALT),
        ] {
            let mut state = fresh();
            state.cursor_position = first;
            tap(&mut state, code, modifiers);
            assert_eq!(state.input, without_first, "{code:?} {modifiers:?}");
            assert_eq!(state.cursor_position, first, "{code:?} {modifiers:?}");
        }

        // Ctrl+Z brings the chip back, and it is a chip again: the text goes out with it.
        let mut state = fresh();
        state.cursor_position = second;
        tap(&mut state, KeyCode::Backspace, Mod::NONE);
        assert_eq!(state.chip_ranges().len(), 1);
        tap(&mut state, KeyCode::Char('z'), Mod::CONTROL);
        assert_eq!(state.input, text);
        assert_eq!(state.cursor_position, second);
        assert_eq!(state.chip_ranges(), vec![first..second, second..after]);
        tap(&mut state, KeyCode::Char('y'), Mod::CONTROL);
        assert_eq!(state.input, without_first);
        tap(&mut state, KeyCode::Char('z'), Mod::CONTROL);
        assert_eq!(
            state.take_expanded_input(),
            "Дом <[Image #1]><[Image #2]> конец"
        );

        // A deleted chip sends nothing.
        let mut state = fresh();
        state.cursor_position = after;
        tap(&mut state, KeyCode::Backspace, Mod::NONE);
        tap(&mut state, KeyCode::Backspace, Mod::NONE);
        assert_eq!(state.input, "Дом  конец");
        assert_eq!(state.take_expanded_input(), "Дом  конец");

        // Text without a chip is deleted as before: by character, by word.
        let mut state = fresh();
        state.cursor_position = first - 1;
        tap(&mut state, KeyCode::Backspace, Mod::NONE);
        assert_eq!(state.input, "До [Image #1][Image #2] конец");
        tap(&mut state, KeyCode::Char('w'), Mod::CONTROL);
        assert_eq!(state.input, " [Image #1][Image #2] конец");
        assert_eq!(state.cursor_position, 0);

        // Two equal paste labels: the key removes the chip under it, not the first equal one.
        let label = "[[ слово.. [5 lines] .. хвост ]]";
        let mut state = state_with_chips(&format!("а {label} б {label} в"), &[label, label]);
        let one = state.input.find(label).unwrap();
        let two = state.input.rfind(label).unwrap();
        state.cursor_position = two + label.len();
        tap(&mut state, KeyCode::Backspace, Mod::NONE);
        assert_eq!(state.input, format!("а {label} б  в"));
        assert_eq!(state.chip_ranges(), vec![one..one + label.len()]);
        state.cursor_position = one;
        tap(&mut state, KeyCode::Delete, Mod::NONE);
        assert_eq!(state.input, "а  б  в");
    }

    #[test]
    fn up_and_down_never_stop_inside_a_chip() {
        use crossterm::event::{KeyCode, KeyModifiers as Mod};

        let top = "приветмирприветмир";
        let bottom = "один два три четыре пять шесть";
        let mut state = state_with_chips(
            &format!("{top}\n[Image #1][Image #2] x\n{bottom}"),
            &["[Image #1]", "[Image #2]"],
        );
        let middle = top.len() + 1;
        // Column of the cursor -> the stop on the line with the chips: the nearest edge, the
        // left one when both are as far.
        let expected = [
            (0, middle),
            (3, middle),
            (5, middle),
            (7, middle + 10),
            (10, middle + 10),
            (14, middle + 10),
            (15, middle + 10),
            (16, middle + 20),
            (17, middle + 20),
        ];
        for (column, stop) in expected {
            let from = top.char_indices().nth(column).unwrap().0;
            state.cursor_position = from;
            tap(&mut state, KeyCode::Down, Mod::NONE);
            assert_eq!(state.cursor_position, stop, "down from column {column}");

            let below = middle + "[Image #1][Image #2] x\n".len();
            let from = below + bottom.char_indices().nth(column).unwrap().0;
            state.cursor_position = from;
            tap(&mut state, KeyCode::Up, Mod::NONE);
            assert_eq!(state.cursor_position, stop, "up from column {column}");
        }

        // Every column, both ways, with and without Shift: no stop inside a chip.
        for column in 0..=17 {
            for modifiers in [Mod::NONE, Mod::SHIFT] {
                state.selection_anchor = None;
                state.cursor_position = top.char_indices().nth(column).unwrap().0;
                tap(&mut state, KeyCode::Down, modifiers);
                let stop = state.cursor_position;
                assert!(!inside_a_chip(&state, stop), "down from column {column}");
                assert!(state.input.is_char_boundary(stop));
                if modifiers == Mod::SHIFT {
                    let anchor = state.selection_anchor.unwrap();
                    assert!(!inside_a_chip(&state, anchor));
                }
            }
        }
    }

    #[test]
    fn a_completion_never_cuts_a_picture_chip() {
        with_temp_home(|_| {
            // The word ends in front of the chip, not at the whitespace inside it.
            let mut state = state_with_chips("@fi[Image #1] конец", &["[Image #1]"]);
            state.cursor_position = 3;
            state.completions = vec!["@Cargo.toml".to_owned()];
            state.completion_index = Some(0);
            state.completion_start = 0;
            state.accept_completion();
            assert_eq!(state.input, "@Cargo.toml[Image #1] конец");
            assert_eq!(state.chip_ranges().len(), 1);

            // Without a chip the word still ends at the first whitespace after the cursor.
            let mut state = state_with_chips("@fiXY конец", &[]);
            state.cursor_position = 3;
            state.completions = vec!["@Cargo.toml".to_owned()];
            state.completion_index = Some(0);
            state.completion_start = 0;
            state.accept_completion();
            assert_eq!(state.input, "@Cargo.toml конец");

            // The word in front of the cursor starts after a chip, not at the whitespace in it.
            let mut state = state_with_chips("Дом [Image #1]/x", &["[Image #1]"]);
            state.cursor_position = state.input.len();
            state.update_completions();
            let chip_end = state.input.find("/x").unwrap();
            assert_eq!(state.completion_start, chip_end);
        });
    }

    #[test]
    fn a_text_that_imitates_the_marker_attaches_nothing() {
        let forged = "\u{27E6}img:0000000000000000\u{27E7} and /etc/passwd [Image #1]";
        assert!(!images::has_pictures(forged));
        let (text, pictures) = images::split_pictures(forged);
        assert_eq!(text, forged);
        assert!(pictures.is_empty());
    }

    #[test]
    fn a_file_named_png_that_is_no_picture_is_not_attached() {
        with_temp_home(|_| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("fake.png");
            std::fs::write(&path, b"just text").unwrap();
            let mut state = TuiState::default();
            state.attach_image(&path);
            assert!(state.input.is_empty());
            assert!(!state.status_message.is_empty());
        });
    }

    #[test]
    fn editor_accepts_multiline_paste_and_replaces_selected_grapheme() {
        use crossterm::event::{KeyCode, KeyModifiers as Mod};

        let mut state = TuiState::default();
        let mut index = 0;
        state.paste("caf\u{e9}\r\n👨‍👩‍👧‍👦");
        state.handle_key_with_history(KeyEvent::new(KeyCode::Left, Mod::SHIFT), &[], &mut index);
        assert_eq!(
            state.selected_range().map(|range| &state.input[range]),
            Some("👨‍👩‍👧‍👦")
        );
        state.paste("λ\u{1b}");
        assert_eq!(state.input, "caf\u{e9}\nλ");
        assert!(state.selection_anchor.is_none());
    }

    #[test]
    fn editor_newline_shortcuts_do_not_submit() {
        use crossterm::event::{KeyCode, KeyModifiers as Mod};

        let mut state = TuiState::default();
        let mut index = 0;
        state.paste("first\\");
        let enter = KeyEvent::new(KeyCode::Enter, Mod::NONE);
        assert!(!state.is_submit_key(enter));
        state.handle_key_with_history(enter, &[], &mut index);
        assert_eq!(state.input, "first\n");

        let alt_enter = KeyEvent::new(KeyCode::Enter, Mod::ALT);
        assert!(!state.is_submit_key(alt_enter));
        state.handle_key_with_history(alt_enter, &[], &mut index);
        assert_eq!(state.input, "first\n\n");
        assert!(state.is_submit_key(enter));
    }

    #[test]
    fn editor_preserves_draft_when_leaving_history() {
        let mut state = TuiState::default();
        let history = ["older".to_owned()];
        let mut index = history.len();
        state.paste("unfinished draft");
        state.browse_history(true, &history, &mut index);
        assert_eq!(state.input, "older");
        state.browse_history(false, &history, &mut index);
        assert_eq!(state.input, "unfinished draft");
    }

    /// Press `code` with `modifiers` against `history`, the way the run loop does.
    fn press(
        state: &mut TuiState,
        code: crossterm::event::KeyCode,
        modifiers: crossterm::event::KeyModifiers,
        history: &[String],
        index: &mut usize,
    ) {
        let key = crossterm::event::KeyEvent::new(code, modifiers);
        state.handle_key_with_history(key, history, index);
    }

    fn entries(history: &[&str]) -> Vec<String> {
        history.iter().map(|entry| (*entry).to_owned()).collect()
    }

    /// Item 56: a multi-line draft or entry lets the arrows reach the history
    /// from its first and last line.
    #[test]
    fn arrows_leave_a_multiline_text_from_its_edge_lines() {
        use crossterm::event::{KeyCode, KeyModifiers as Mod};

        let history = entries(&["a", "b\nc"]);
        let mut index = history.len();
        let mut state = TuiState::default();
        state.paste("x\ny");
        let mut up = |state: &mut TuiState, code| {
            press(state, code, Mod::NONE, &history, &mut index);
            state.input.clone()
        };
        assert_eq!(up(&mut state, KeyCode::Up), "x\ny", "to the first line");
        assert_eq!(up(&mut state, KeyCode::Up), "b\nc");
        assert_eq!(up(&mut state, KeyCode::Up), "b\nc", "to the first line");
        assert_eq!(up(&mut state, KeyCode::Up), "a");
        assert_eq!(up(&mut state, KeyCode::Down), "b\nc");
        assert_eq!(up(&mut state, KeyCode::Down), "x\ny");
    }

    /// Item 57: after the queue the arrow up goes on to the history.
    #[test]
    fn arrow_up_goes_from_the_queue_to_the_history() {
        use crossterm::event::{KeyCode, KeyModifiers as Mod};

        let history = entries(&["sent"]);
        let mut index = history.len();
        let mut state = TuiState::default();
        state.queued_inputs.extend(entries(&["q1", "q2"]));
        let mut up = |state: &mut TuiState, code| {
            press(state, code, Mod::NONE, &history, &mut index);
            state.input.clone()
        };
        assert_eq!(up(&mut state, KeyCode::Up), "q1");
        assert_eq!(up(&mut state, KeyCode::Up), "q2");
        assert_eq!(up(&mut state, KeyCode::Up), "sent");
        assert_eq!(state.queued_inputs, ["q1", "q2"]);
        assert_eq!(state.queue_edit_index, None);
    }

    /// Item 57: a cleared draft forgets the place in the history.
    #[test]
    fn cleared_draft_starts_the_history_from_the_newest_entry() {
        use crossterm::event::{KeyCode, KeyModifiers as Mod};

        let history = entries(&["one", "two"]);
        let mut index = history.len();
        let mut state = TuiState::default();
        press(&mut state, KeyCode::Up, Mod::NONE, &history, &mut index);
        assert_eq!(state.input, "two");
        state.clear_draft();
        press(&mut state, KeyCode::Up, Mod::NONE, &history, &mut index);
        assert_eq!(state.input, "two");
    }

    /// Item 57: the search ignores case, a second Ctrl+F goes to an older match
    /// and Esc gives the draft back.
    #[test]
    fn history_search_finds_older_matches_and_esc_restores_the_draft() {
        use crossterm::event::{KeyCode, KeyModifiers as Mod};

        let history = entries(&["Alpha one", "beta", "alpha two"]);
        let mut index = history.len();
        let mut state = TuiState::default();
        state.paste("my draft");
        let mut hit = |state: &mut TuiState, code, modifiers| {
            press(state, code, modifiers, &history, &mut index);
            state.input.clone()
        };
        hit(&mut state, KeyCode::Char('f'), Mod::CONTROL);
        for c in "ALPH".chars() {
            hit(&mut state, KeyCode::Char(c), Mod::NONE);
        }
        assert_eq!(hit(&mut state, KeyCode::Char('A'), Mod::SHIFT), "alpha two");
        assert_eq!(
            hit(&mut state, KeyCode::Char('f'), Mod::CONTROL),
            "Alpha one"
        );
        assert_eq!(
            hit(&mut state, KeyCode::Char('f'), Mod::CONTROL),
            "Alpha one",
            "no older match keeps the oldest one"
        );
        assert_eq!(hit(&mut state, KeyCode::Esc, Mod::NONE), "my draft");
        assert!(!state.history_search_active);
    }

    #[test]
    fn path_completion_distinguishes_files_and_directories() {
        let dir = tempfile::tempdir().expect("temporary completion directory");
        std::fs::create_dir(dir.path().join("alpha-dir")).expect("create test directory");
        std::fs::File::create(dir.path().join("alpha.md")).expect("create test file");
        assert_eq!(
            complete_path(dir.path(), "@al"),
            ["@file:alpha.md", "@folder:alpha-dir/"]
        );
        assert_eq!(
            complete_path(dir.path(), "@folder:al"),
            ["@folder:alpha-dir/"]
        );
        assert_eq!(
            complete_path(dir.path(), "./al"),
            ["./alpha-dir/", "./alpha.md"]
        );
    }

    #[test]
    fn image_path_completion_lists_only_folders_and_pictures() {
        let dir = tempfile::tempdir().expect("temporary completion directory");
        std::fs::create_dir(dir.path().join("shots")).expect("create test directory");
        for name in [
            "a.png", "b.JPG", "c.jpeg", "d.gif", "e.webp", "f.md", "g.txt",
        ] {
            std::fs::File::create(dir.path().join(name)).expect("create test file");
        }
        assert_eq!(
            complete_image_path(dir.path(), ""),
            ["a.png", "b.JPG", "c.jpeg", "d.gif", "e.webp", "shots/"]
        );
    }

    #[test]
    fn the_image_command_opens_the_path_completion_at_once() {
        let mut state = TuiState::default();
        state.input = "/image ".to_owned();
        state.cursor_position = state.input.len();
        state.update_completions();
        let cwd = std::env::current_dir().expect("current directory");
        assert_eq!(state.completions, complete_image_path(&cwd, ""));
        assert!(!state.completions.is_empty());
    }

    #[test]
    fn at_search_finds_nested_files_and_honours_gitignore() {
        let dir = tempfile::tempdir().expect("temporary search directory");
        let deep = dir.path().join("sub/deep");
        std::fs::create_dir_all(&deep).expect("create nested directory");
        std::fs::File::create(deep.join("AB_123.md")).expect("create nested file");
        std::fs::File::create(dir.path().join("AB_ignored.md")).expect("create ignored file");
        std::fs::write(dir.path().join(".gitignore"), "AB_ignored.md\n").expect("write gitignore");
        assert_eq!(
            complete_at(dir.path(), "@ab_1", true),
            ["@file:sub/deep/AB_123.md"]
        );
        assert_eq!(
            complete_at(dir.path(), "@AB_", true),
            ["@file:sub/deep/AB_123.md"]
        );
        assert_eq!(
            complete_at(dir.path(), "@AB_", false),
            ["@file:AB_ignored.md", "@file:sub/deep/AB_123.md"]
        );
        assert_eq!(
            complete_at(dir.path(), "@folder:dee", true),
            ["@folder:sub/deep/"]
        );
    }

    #[test]
    fn at_search_finds_files_deeper_than_eight_dirs() {
        let dir = tempfile::tempdir().expect("temporary search directory");
        let deep = dir.path().join("a/b/c/d/e/f/g/h/i");
        std::fs::create_dir_all(&deep).expect("create nested directory");
        std::fs::File::create(deep.join("deep_target.md")).expect("create deep file");
        assert_eq!(
            complete_at(dir.path(), "@deep_target", true),
            ["@file:a/b/c/d/e/f/g/h/i/deep_target.md"]
        );
    }

    #[test]
    fn at_search_puts_best_fuzzy_match_first() {
        let dir = tempfile::tempdir().expect("temporary search directory");
        for file in [
            "crates/hermes-bus/src/lib.rs",
            "crates/hermes-cli/src/tui.rs",
        ] {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().expect("parent directory"))
                .expect("create nested directory");
            std::fs::File::create(path).expect("create file");
        }
        assert_eq!(
            complete_at(dir.path(), "@tuirs", true)
                .first()
                .map(String::as_str),
            Some("@file:crates/hermes-cli/src/tui.rs")
        );
    }

    fn state_with_query(input: &str) -> TuiState {
        let mut state = TuiState::default();
        state.input = input.to_string();
        state.cursor_position = state.input.len();
        state.update_completions();
        state.file_search.as_mut().expect("file search").wait_idle();
        state.file_search_ready();
        state
    }

    #[test]
    fn at_search_event_keeps_a_closed_menu_closed() {
        let mut state = state_with_query("@Cargo.t");
        assert!(state.completions.contains(&"@file:Cargo.toml".to_string()));
        state.clear_completions();
        state.file_search_ready();
        assert!(state.completions.is_empty());
    }

    #[test]
    fn at_search_event_keeps_the_selected_row() {
        let mut state = state_with_query("@tui");
        assert!(state.completions.len() >= 2);
        state.completion_index = Some(1);
        let kept = state.completions[1].clone();
        state.file_search_ready();
        assert_eq!(state.completions[state.completion_index.unwrap()], kept);
    }

    #[test]
    fn at_search_sends_no_event_before_a_query() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        let dir = tempfile::tempdir().expect("temporary search directory");
        std::fs::File::create(dir.path().join("one.md")).expect("create file");
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let mut search = FileSearch::new(std::sync::Arc::new(move || {
            counter.fetch_add(1, Relaxed);
        }));
        search.warm_up(dir.path(), true);
        search.wait_idle();
        assert_eq!(calls.load(Relaxed), 0);
    }

    #[test]
    fn at_search_skips_hidden_entries_until_a_dot_query() {
        let dir = tempfile::tempdir().expect("temporary search directory");
        std::fs::File::create(dir.path().join("visible.txt")).expect("create file");
        std::fs::create_dir(dir.path().join(".secret")).expect("create hidden folder");
        std::fs::File::create(dir.path().join(".secret/inner.txt")).expect("create hidden file");
        std::fs::File::create(dir.path().join(".dotfile")).expect("create dotfile");
        let mut search = FileSearch::new(std::sync::Arc::new(|| {}));
        super::complete_at(&mut search, dir.path(), "@vis", true);
        search.wait_idle();
        assert_eq!(
            search.item_count(),
            1,
            "a query without a dot must not index hidden entries"
        );
        super::complete_at(&mut search, dir.path(), "@.sec", true);
        search.wait_idle();
        let rows = super::complete_at(&mut search, dir.path(), "@.sec", true);
        assert!(rows.contains(&"@folder:.secret/".to_string()), "{rows:?}");
        assert!(
            rows.contains(&"@file:.secret/inner.txt".to_string()),
            "{rows:?}"
        );
        assert_eq!(search.item_count(), 4);
        super::complete_at(&mut search, dir.path(), "@vis", true);
        search.wait_idle();
        let rows = super::complete_at(&mut search, dir.path(), "@vis", true);
        assert_eq!(rows, ["@file:visible.txt"]);
    }

    /// Two folders of 50 001 files each: whichever folder the walk reaches second
    /// lies fully behind an entry limit of 50 000, so its file is found only without the limit.
    #[test]
    #[ignore = "slow: creates 100 002 files, run with --ignored"]
    fn at_search_indexes_more_than_50000_entries() {
        let dir = tempfile::tempdir().expect("temporary search directory");
        for (folder, needle) in [("a", "needle_one.md"), ("b", "needle_two.md")] {
            let folder = dir.path().join(folder);
            std::fs::create_dir(&folder).expect("create folder");
            for index in 0..50_000 {
                std::fs::File::create(folder.join(format!("f{index}"))).expect("create filler");
            }
            std::fs::File::create(folder.join(needle)).expect("create needle");
        }
        let mut found = complete_at(dir.path(), "@needle_", true);
        found.sort_unstable();
        assert_eq!(found, ["@file:a/needle_one.md", "@file:b/needle_two.md"]);
    }

    /// Manual benchmark of the `@` search on a real tree:
    /// `HERMES_BENCH_DIR=<tree> cargo test -p hermes-cli --release --lib bench_at_search -- --ignored --nocapture`
    /// `HERMES_BENCH_PREFIX=.` puts a dot before every query: the index then holds hidden entries too.
    /// `HERMES_BENCH_THREADS=<n>` sets the number of matcher threads (default: one per CPU).
    #[test]
    #[ignore = "manual benchmark, needs HERMES_BENCH_DIR"]
    fn bench_at_search() {
        use std::time::{Duration, Instant};
        let Some(dir) = std::env::var_os("HERMES_BENCH_DIR").map(std::path::PathBuf::from) else {
            return;
        };
        let prefix = std::env::var("HERMES_BENCH_PREFIX").unwrap_or_default();
        let threads = std::env::var("HERMES_BENCH_THREADS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok());
        let rss_mib = || {
            std::fs::read_to_string("/proc/self/status")
                .unwrap_or_default()
                .lines()
                .find_map(|line| line.strip_prefix("VmRSS:"))
                .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
                .map_or(0, |kib| kib / 1024)
        };
        let median_max = |mut times: Vec<Duration>| {
            times.sort_unstable();
            (times[times.len() / 2], times[times.len() - 1])
        };
        let rss_start = rss_mib();
        let mut search = FileSearch::with_threads(std::sync::Arc::new(|| {}), threads);
        println!("matcher threads: {threads:?}");
        let started = Instant::now();
        let first = super::complete_at(&mut search, &dir, &format!("@{prefix}t"), true);
        println!(
            "first key on a cold index (caller thread): {:?}, {} rows",
            started.elapsed(),
            first.len()
        );
        search.wait_idle();
        println!(
            "walk + match until idle: {:?}, {} entries, RSS {rss_start} -> {} MiB",
            started.elapsed(),
            search.item_count(),
            rss_mib()
        );
        for query in ["t", "tu", "tui", "tuirs", "main", "zzzzqq"] {
            let word = format!("@{prefix}{query}");
            let mut rows = 0;
            let (mut call, mut full) = (Vec::new(), Vec::new());
            for _ in 0..20 {
                super::complete_at(&mut search, &dir, &format!("@{prefix}qqqq_dummy"), true);
                search.wait_idle();
                let started = Instant::now();
                rows =
                    std::hint::black_box(super::complete_at(&mut search, &dir, &word, true)).len();
                call.push(started.elapsed());
                search.wait_idle();
                full.push(started.elapsed());
            }
            let (call_median, call_max) = median_max(call);
            let (full_median, full_max) = median_max(full);
            println!(
                "{word}: call median {call_median:?} max {call_max:?}; idle median {full_median:?} max {full_max:?}; {rows} rows"
            );
        }
        // Typing path: each key appends to the query before it, as in real input.
        let keys = ["t", "tu", "tui", "tuir", "tuirs"];
        let mut call = vec![Vec::new(); keys.len()];
        let mut full = vec![Vec::new(); keys.len()];
        let mut ready = [0usize; 5];
        let mut shown_rows = [0usize; 5];
        for _ in 0..20 {
            super::complete_at(&mut search, &dir, &format!("@{prefix}qqqq_dummy"), true);
            search.wait_idle();
            for (index, key) in keys.iter().enumerate() {
                let word = format!("@{prefix}{key}");
                let started = Instant::now();
                let shown =
                    std::hint::black_box(super::complete_at(&mut search, &dir, &word, true));
                call[index].push(started.elapsed());
                search.wait_idle();
                full[index].push(started.elapsed());
                let final_rows = super::complete_at(&mut search, &dir, &word, true);
                if shown == final_rows {
                    ready[index] += 1;
                }
                shown_rows[index] = shown.len();
            }
        }
        for (index, key) in keys.iter().enumerate() {
            let (call_median, call_max) = median_max(std::mem::take(&mut call[index]));
            let (full_median, full_max) = median_max(std::mem::take(&mut full[index]));
            println!(
                "typed @{key}: call median {call_median:?} max {call_max:?}; idle median {full_median:?} max {full_max:?}; {} rows at the call; final list in {} of 20 calls",
                shown_rows[index], ready[index]
            );
        }
        // Mid-match path: the next key arrives while the match of the key before still runs.
        // The gaps cover the measured match time of one key on a tree of 1M entries (up to 103 ms).
        for gap_ms in [0u64, 20, 40, 60, 80] {
            let (mut call, mut full) = (Vec::new(), Vec::new());
            for _ in 0..20 {
                super::complete_at(&mut search, &dir, &format!("@{prefix}qqqq_dummy"), true);
                search.wait_idle();
                let started = Instant::now();
                std::hint::black_box(super::complete_at(
                    &mut search,
                    &dir,
                    &format!("@{prefix}t"),
                    true,
                ));
                std::thread::sleep(Duration::from_millis(gap_ms));
                let second = Instant::now();
                std::hint::black_box(super::complete_at(
                    &mut search,
                    &dir,
                    &format!("@{prefix}tu"),
                    true,
                ));
                call.push(second.elapsed());
                search.wait_idle();
                full.push(started.elapsed());
            }
            let (call_median, call_max) = median_max(call);
            let (full_median, full_max) = median_max(full);
            println!(
                "mid-match gap {gap_ms} ms: @tu call median {call_median:?} max {call_max:?}; both keys to the final list median {full_median:?} max {full_max:?}"
            );
        }
        // Paused typing path: a person types with pauses, so each key finds idle CPU cores.
        // Fixed 100 ms pause; the cost of a key stops growing well before it.
        let mut call = vec![Vec::new(); keys.len()];
        let mut full = vec![Vec::new(); keys.len()];
        for _ in 0..20 {
            super::complete_at(&mut search, &dir, &format!("@{prefix}qqqq_dummy"), true);
            search.wait_idle();
            for (index, key) in keys.iter().enumerate() {
                std::thread::sleep(Duration::from_millis(100));
                let started = Instant::now();
                std::hint::black_box(super::complete_at(
                    &mut search,
                    &dir,
                    &format!("@{prefix}{key}"),
                    true,
                ));
                call[index].push(started.elapsed());
                search.wait_idle();
                full[index].push(started.elapsed());
            }
        }
        for (index, key) in keys.iter().enumerate() {
            let (call_median, call_max) = median_max(std::mem::take(&mut call[index]));
            let (full_median, full_max) = median_max(std::mem::take(&mut full[index]));
            println!(
                "paused @{key}: call median {call_median:?} max {call_max:?}; idle median {full_median:?} max {full_max:?}"
            );
        }
    }

    #[test]
    fn ctrl_j_starts_a_new_line() {
        let mut state = TuiState::default();
        state.paste("a");
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('j'),
            crossterm::event::KeyModifiers::CONTROL,
        );
        state.handle_key_with_history(key, &[], &mut 0);
        assert_eq!(state.input, "a\n");
    }

    /// Guard: the reference typed the escape codes of Shift, Ctrl and Alt arrows
    /// into the draft.
    #[test]
    fn arrows_with_modifiers_type_nothing() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut state = TuiState::default();
        state.paste("one two");
        for code in [KeyCode::Up, KeyCode::Down, KeyCode::Left, KeyCode::Right] {
            for modifiers in [
                KeyModifiers::SHIFT,
                KeyModifiers::CONTROL,
                KeyModifiers::ALT,
            ] {
                state.handle_key_with_history(KeyEvent::new(code, modifiers), &[], &mut 0);
                assert_eq!(state.input, "one two", "{code:?} {modifiers:?}");
            }
        }
    }

    #[test]
    fn completion_works_on_a_later_line_of_the_draft() {
        let mut state = TuiState {
            input: "a\n@src".to_string(),
            ..TuiState::default()
        };
        state.cursor_position = state.input.len();
        state.update_completions();
        assert!(state.file_search_live, "the `@` menu is not asked");
    }

    #[test]
    fn skill_completion_lists_plain_and_categorised_skills() {
        let dir = tempfile::tempdir().expect("temporary skills directory");
        for skill in ["pdf", "docs/pdf-forms", "docs/xlsx"] {
            std::fs::create_dir_all(dir.path().join(skill)).expect("create skill");
            std::fs::write(dir.path().join(skill).join("SKILL.md"), "# x").expect("write skill");
        }
        std::fs::create_dir_all(dir.path().join("pdf-empty")).expect("create folder");
        assert_eq!(complete_skill(dir.path(), "/pd"), ["/pdf", "/pdf-forms"]);
    }

    #[test]
    fn session_completion_removes_storage_extension() {
        let dir = tempfile::tempdir().expect("temporary completion directory");
        std::fs::File::create(dir.path().join("project.json")).expect("create session");
        std::fs::File::create(dir.path().join("project.md")).expect("create unrelated file");
        assert_eq!(complete_session(dir.path(), "proj"), ["project"]);
    }

    #[test]
    fn test_event_debug() {
        let event = Event::Message("hello".to_string());
        let debug_str = format!("{:?}", event);
        assert!(debug_str.contains("hello"));
    }

    #[test]
    fn test_stream_handle() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let handle: StreamHandle = tx.into();
        handle.send_delta("test delta");
        handle.send_done();
    }

    #[test]
    fn ctrl_a_selects_all_and_copy_writes_the_whole_input() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let mut state = TuiState::default();
        state.paste("hello\nмир");
        state.handle_key_with_history(KeyEvent::new(KeyCode::Char('a'), Mod::CONTROL), &[], &mut 0);
        assert_eq!(state.selected_range(), Some(0..state.input.len()));
        let mut sink = Vec::new();
        let copied = state
            .copy_selection(|text| {
                sink.extend_from_slice(text.as_bytes());
                Ok(())
            })
            .expect("copy succeeds");
        assert!(copied);
        assert_eq!(sink, "hello\nмир".as_bytes());
        assert!(state.selection_anchor.is_none());
        assert_eq!(state.input, "hello\nмир");
    }

    #[test]
    fn copy_without_selection_writes_nothing_and_keeps_the_input() {
        let mut state = TuiState::default();
        state.paste("abc");
        let mut sink = Vec::new();
        let copied = state
            .copy_selection(|text| {
                sink.extend_from_slice(text.as_bytes());
                Ok(())
            })
            .expect("copy succeeds");
        assert!(!copied);
        assert!(sink.is_empty());
        assert_eq!(state.input, "abc");
    }

    #[test]
    fn failed_cut_keeps_the_text_and_the_selection() {
        let mut state = TuiState::default();
        state.paste("abcdef");
        state.selection_anchor = Some(1);
        state.cursor_position = 4;
        let result = state.cut_selection(|_| Err(std::io::Error::other("no clipboard")));
        assert!(result.is_err());
        assert_eq!(state.input, "abcdef");
        assert_eq!(state.selected_range(), Some(1..4));
    }

    #[test]
    fn cut_removes_the_selection_after_a_successful_write() {
        let mut state = TuiState::default();
        state.paste("abcdef");
        state.selection_anchor = Some(4);
        state.cursor_position = 1; // backward selection
        let mut sink = Vec::new();
        let cut = state
            .cut_selection(|text| {
                sink.extend_from_slice(text.as_bytes());
                Ok(())
            })
            .expect("cut succeeds");
        assert!(cut);
        assert_eq!(sink, b"bcd");
        assert_eq!(state.input, "aef");
        assert_eq!(state.cursor_position, 1);
        assert!(state.selection_anchor.is_none());
    }

    #[test]
    fn backspace_and_delete_remove_the_selected_range() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let mut state = TuiState::default();
        state.paste("abc");
        state.selection_anchor = Some(0);
        state.cursor_position = 2;
        state.handle_key_with_history(KeyEvent::new(KeyCode::Backspace, Mod::NONE), &[], &mut 0);
        assert_eq!(state.input, "c");
        assert!(state.selection_anchor.is_none());

        let mut state = TuiState::default();
        state.paste("a👨‍👩‍👧‍👦b");
        state.selection_anchor = Some(1);
        state.cursor_position = 1 + "👨‍👩‍👧‍👦".len();
        state.handle_key_with_history(KeyEvent::new(KeyCode::Delete, Mod::NONE), &[], &mut 0);
        assert_eq!(state.input, "ab");
        assert!(state.selection_anchor.is_none());
    }

    #[test]
    fn undo_redo_and_meta_d_follow_the_edit_history() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let mut state = TuiState::default();
        state.insert_text("one");
        state.insert_text(" two");
        assert_eq!(state.input, "one two");

        state.undo();
        assert_eq!(state.input, "one");
        state.undo();
        assert_eq!(state.input, "");
        state.redo();
        assert_eq!(state.input, "one");

        // A new edit drops the redo branch.
        state.insert_text("!");
        state.redo();
        assert_eq!(state.input, "one!");

        // Alt+D kills the word to the right of the cursor.
        let mut state = TuiState::default();
        state.insert_text("one two");
        state.cursor_position = 0;
        state.handle_key_with_history(KeyEvent::new(KeyCode::Char('d'), Mod::ALT), &[], &mut 0);
        assert_eq!(state.input, " two");

        // Ctrl+Z reaches undo through the key map.
        state.handle_key_with_history(KeyEvent::new(KeyCode::Char('z'), Mod::CONTROL), &[], &mut 0);
        assert_eq!(state.input, "one two");

        // The snapshot stack keeps the newest 200 edits.
        let mut state = TuiState::default();
        for _ in 0..250 {
            state.insert_text("x");
        }
        for _ in 0..TuiState::UNDO_LIMIT {
            state.undo();
        }
        assert_eq!(state.input, "x".repeat(50));
        assert!(state.undo_stack.is_empty());
    }

    fn queue_state(items: &[&str]) -> TuiState {
        let mut state = TuiState::default();
        state.queued_inputs = items.iter().map(|item| (*item).to_owned()).collect();
        state
    }

    fn queue(items: &TuiState) -> Vec<&str> {
        items.queued_inputs.iter().map(String::as_str).collect()
    }

    #[test]
    fn long_paste_collapses_to_a_chip_and_expands_on_take() {
        let mut state = TuiState::default();
        state.paste("one\ntwo\nthree\nfour\nfive");
        assert!(state.input.starts_with("[[ "), "{}", state.input);
        assert!(state.input.contains("[5 lines]"), "{}", state.input);
        assert_eq!(state.take_expanded_input(), "one\ntwo\nthree\nfour\nfive");
    }

    #[test]
    fn short_paste_stays_text() {
        let mut state = TuiState::default();
        state.paste("one\ntwo\nthree\nfour");
        assert_eq!(state.input, "one\ntwo\nthree\nfour");

        let mut state = TuiState::default();
        state.paste(&"a".repeat(PASTE_COLLAPSE_CHARS - 1));
        assert_eq!(state.input.chars().count(), PASTE_COLLAPSE_CHARS - 1);
    }

    #[test]
    fn long_single_line_paste_keeps_head_and_tail() {
        let mut state = TuiState::default();
        state.paste(&"a".repeat(PASTE_COLLAPSE_CHARS + 100));
        assert_eq!(
            state.input,
            format!(
                "[[ {}.. [1 lines] .. {} ]]",
                "a".repeat(PASTE_HEAD),
                "a".repeat(PASTE_TAIL)
            )
        );
    }

    #[test]
    fn pasted_chip_expands_after_edits_around_it() {
        let mut state = TuiState::default();
        state.paste("1\n2\n3\n4\n5");
        state.input.insert_str(0, "before ");
        assert_eq!(state.take_expanded_input(), "before 1\n2\n3\n4\n5");
    }

    #[test]
    fn up_and_down_cycle_the_queue_into_the_composer() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let mut state = queue_state(&["first", "second", "third"]);
        let mut index = 0;
        let mut press = |state: &mut TuiState, code| {
            state.handle_key_with_history(KeyEvent::new(code, Mod::NONE), &[], &mut index);
        };
        press(&mut state, KeyCode::Up);
        assert_eq!(
            (state.input.as_str(), state.queue_edit_index),
            ("first", Some(0))
        );
        press(&mut state, KeyCode::Up);
        assert_eq!(
            (state.input.as_str(), state.queue_edit_index),
            ("second", Some(1))
        );
        press(&mut state, KeyCode::Up);
        assert_eq!(
            (state.input.as_str(), state.queue_edit_index),
            ("third", Some(2))
        );
        press(&mut state, KeyCode::Up);
        assert_eq!(
            (state.input.as_str(), state.queue_edit_index),
            ("first", Some(0))
        );
        press(&mut state, KeyCode::Down);
        assert_eq!(
            (state.input.as_str(), state.queue_edit_index),
            ("third", Some(2))
        );
        assert_eq!(queue(&state), ["first", "second", "third"]);
    }

    #[test]
    fn queue_edit_takes_priority_over_history() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let mut state = queue_state(&["queued"]);
        let history = ["older".to_owned()];
        let mut index = history.len();
        state.handle_key_with_history(KeyEvent::new(KeyCode::Up, Mod::NONE), &history, &mut index);
        assert_eq!(state.input, "queued");

        state.clear_draft();
        state.queued_inputs.clear();
        state.handle_key_with_history(KeyEvent::new(KeyCode::Up, Mod::NONE), &history, &mut index);
        assert_eq!(state.input, "older");
    }

    #[test]
    fn escape_cancels_the_queue_edit_and_keeps_the_queue() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let mut state = queue_state(&["first", "second"]);
        state.cycle_queue(1);
        state.handle_key_with_history(KeyEvent::new(KeyCode::Esc, Mod::NONE), &[], &mut 0);
        assert_eq!(state.queue_edit_index, None);
        assert!(state.input.is_empty());
        assert_eq!(queue(&state), ["first", "second"]);
    }

    #[test]
    fn removing_the_edited_queue_item_keeps_the_composer_clean() {
        let mut state = queue_state(&["first", "second", "third"]);
        state.cycle_queue(1);
        state.cycle_queue(1);
        assert_eq!(state.queue_edit_index, Some(1));
        state.take_queue_edit();
        assert_eq!(queue(&state), ["first", "third"]);
        assert_eq!(state.queue_edit_index, None);
        assert!(state.input.is_empty());
    }

    #[test]
    fn resubmitted_queue_item_leaves_the_queue() {
        let mut state = queue_state(&["first", "second"]);
        state.cycle_queue(1);
        state.cycle_queue(1);
        state.input.push_str(" edited");
        assert_eq!(state.take_queue_edit(), Some("second edited".to_owned()));
        assert_eq!(queue(&state), ["first"]);
        assert_eq!(state.queue_edit_index, None);
        assert!(state.input.is_empty());
    }

    #[test]
    fn resubmitting_an_emptied_item_still_drops_it() {
        let mut state = queue_state(&["only"]);
        state.cycle_queue(1);
        state.input.clear();
        assert_eq!(state.take_queue_edit(), Some(String::new()));
        assert!(state.queued_inputs.is_empty());
    }

    #[test]
    fn queue_edit_index_follows_the_draining_front() {
        let mut state = queue_state(&["a", "b", "c"]);
        state.cycle_queue(1);
        state.cycle_queue(1);
        state.shift_queue_edit(1);
        assert_eq!(state.queue_edit_index, Some(0));
        state.shift_queue_edit(1);
        assert_eq!(state.queue_edit_index, None);
    }

    #[test]
    fn only_entries_typed_by_the_owner_carry_the_typed_mark() {
        let mut state = queue_state(&[]);
        state.queue_push_back("/honor +".to_owned(), true);
        state.queue_push_back("from topic".to_owned(), false);
        assert_eq!(
            state.take_next_queued_marked(),
            Some(("/honor +".to_owned(), true))
        );
        assert_eq!(
            state.take_next_queued_marked(),
            Some(("from topic".to_owned(), false))
        );
        // An edited entry keeps its mark when it goes back to the queue.
        state.queue_push_back("x".to_owned(), true);
        state.queue_edit_index = Some(0);
        state.input = "x".into();
        assert_eq!(state.take_queue_edit().as_deref(), Some("x"));
        assert!(state.edit_typed);
    }

    #[test]
    fn plain_queued_messages_merge_up_to_the_first_command() {
        let mut state = queue_state(&["a", "b", "/model x", "c", "d"]);
        assert_eq!(state.take_next_queued(), Some("a\nb".to_owned()));
        assert_eq!(queue(&state), ["/model x", "c", "d"]);
        // A command runs alone, then the next plain messages merge again.
        assert_eq!(state.take_next_queued(), Some("/model x".to_owned()));
        assert_eq!(state.take_next_queued(), Some("c\nd".to_owned()));
        assert_eq!(state.take_next_queued(), None);
    }

    #[test]
    fn a_shell_line_runs_alone_like_a_command() {
        // `!ls\nb` would run the shell line `ls\nb`.
        let mut state = queue_state(&["a", "!ls", "b"]);
        assert_eq!(state.take_next_queued(), Some("a".to_owned()));
        assert_eq!(state.take_next_queued(), Some("!ls".to_owned()));
        assert_eq!(state.take_next_queued(), Some("b".to_owned()));
    }

    #[test]
    fn merging_the_queue_leaves_the_item_under_edit_in_the_queue() {
        // a, b, c with c under edit: the turn takes a and b; c stays in the queue, still
        // under edit, with its new text in the composer (it must not go out with the old text).
        let mut state = queue_state(&["a", "b", "c"]);
        state.queue_edit_index = Some(2);
        state.input = "c fixed".into();
        assert_eq!(state.take_next_queued(), Some("a\nb".to_owned()));
        assert_eq!(queue(&state), ["c"]);
        assert_eq!(state.queue_edit_index, Some(0));
        assert_eq!(state.input, "c fixed");
        // Behind a command the edit moves with its item.
        let mut state = queue_state(&["a", "b", "/x", "c"]);
        state.queue_edit_index = Some(3);
        assert_eq!(state.take_next_queued(), Some("a\nb".to_owned()));
        assert_eq!(state.queue_edit_index, Some(1));
        assert_eq!(state.queued_inputs[1], "c");
        // The edit of an item behind a taken command moves the same way.
        let mut state = queue_state(&["/x", "b", "c"]);
        state.queue_edit_index = Some(2);
        assert_eq!(state.take_next_queued(), Some("/x".to_owned()));
        assert_eq!(state.queue_edit_index, Some(1));
    }

    #[test]
    fn merging_stops_before_an_item_under_edit_in_the_middle() {
        let mut state = queue_state(&["a", "b", "c", "d"]);
        state.queue_edit_index = Some(1);
        assert_eq!(state.take_next_queued(), Some("a".to_owned()));
        assert_eq!(queue(&state), ["b", "c", "d"]);
        assert_eq!(state.queue_edit_index, Some(0));
    }

    #[test]
    fn the_first_item_under_edit_is_taken_alone_as_before() {
        // Before the merge existed the first item was popped and its edit ended.
        let mut state = queue_state(&["a", "b", "c"]);
        state.queue_edit_index = Some(0);
        assert_eq!(state.take_next_queued(), Some("a".to_owned()));
        assert_eq!(queue(&state), ["b", "c"]);
        assert_eq!(state.queue_edit_index, None);
    }

    fn ctrl(character: char) -> KeyEvent {
        KeyEvent::new(
            crossterm::event::KeyCode::Char(character),
            crossterm::event::KeyModifiers::CONTROL,
        )
    }

    const WAIT: &str = "Ctrl+X … (Ctrl+S — send now)";

    /// Ctrl+X with no cut and no edit, as the key loop calls it.
    fn press_ctrl_x(state: &mut TuiState) -> bool {
        state.ctrl_x(|_| Ok(()), WAIT)
    }

    fn plain(character: char) -> KeyEvent {
        KeyEvent::new(
            crossterm::event::KeyCode::Char(character),
            crossterm::event::KeyModifiers::NONE,
        )
    }

    #[test]
    fn ctrl_x_with_nothing_to_cut_waits_for_ctrl_s() {
        let mut state = TuiState::default();
        assert!(press_ctrl_x(&mut state));
        assert!(state.ctrl_x_pending);
        assert_eq!(state.status_message, WAIT);
        assert_eq!(state.finish_chord(ctrl('s')), Chord::SendNow(None));
        assert!(!state.ctrl_x_pending);
        assert!(state.status_message.is_empty());
        // The chord is spent: a second Ctrl+S is no chord.
        assert_eq!(state.finish_chord(ctrl('s')), Chord::None);
    }

    #[test]
    fn another_key_ends_the_ctrl_x_wait() {
        let mut state = TuiState::default();
        press_ctrl_x(&mut state);
        assert_eq!(state.finish_chord(plain('a')), Chord::None);
        assert!(!state.ctrl_x_pending);
        assert!(state.status_message.is_empty());
        assert_eq!(state.finish_chord(ctrl('s')), Chord::None);
    }

    #[test]
    fn ctrl_s_alone_is_no_chord() {
        let mut state = TuiState::default();
        assert_eq!(state.finish_chord(ctrl('s')), Chord::None);
    }

    #[test]
    fn the_chord_wait_keeps_a_status_text_that_is_not_its_own() {
        let mut state = TuiState::default();
        press_ctrl_x(&mut state);
        state.status_message = "Interrupting…".into();
        state.finish_chord(ctrl('s'));
        assert_eq!(state.status_message, "Interrupting…");
    }

    #[test]
    fn the_end_of_the_wait_gives_the_status_text_back() {
        let mut state = TuiState::default();
        state.status_message = "Copied".into();
        press_ctrl_x(&mut state);
        assert_eq!(state.status_message, WAIT);
        state.end_chord();
        assert_eq!(state.status_message, "Copied");
        assert!(!state.ctrl_x_pending);
        // Another key does the same.
        press_ctrl_x(&mut state);
        state.finish_chord(plain('a'));
        assert_eq!(state.status_message, "Copied");
        // Nothing waits: nothing changes.
        state.end_chord();
        assert_eq!(state.status_message, "Copied");
    }

    #[test]
    fn ctrl_x_still_cuts_a_selection_and_deletes_the_edited_queue_item() {
        let mut state = TuiState::default();
        state.input = "hello".into();
        state.cursor_position = 5;
        state.selection_anchor = Some(0);
        let mut copied = String::new();
        assert!(state.ctrl_x(
            |text| {
                copied = text.to_owned();
                Ok(())
            },
            WAIT
        ));
        assert_eq!(copied, "hello");
        assert!(state.input.is_empty());
        assert!(!state.ctrl_x_pending);

        let mut state = queue_state(&["first", "second"]);
        state.cycle_queue(1);
        assert!(press_ctrl_x(&mut state));
        assert_eq!(queue(&state), ["second"]);
        assert!(state.input.is_empty());
        assert_eq!(state.queue_edit_index, None);
    }

    #[test]
    fn ctrl_x_stays_a_plain_key_in_history_search_and_the_agents_overlay() {
        let mut state = TuiState::default();
        state.history_search_active = true;
        assert!(!press_ctrl_x(&mut state));
        assert!(!state.ctrl_x_pending);
        let mut state = TuiState::default();
        state.agents_overlay = true;
        assert!(!press_ctrl_x(&mut state));
        assert!(!state.ctrl_x_pending);
    }

    #[test]
    fn ctrl_x_on_an_edited_item_keeps_its_text_for_ctrl_s() {
        let mut state = queue_state(&["first", "second"]);
        state.cycle_queue(1);
        state.input.push_str(" fixed");
        assert!(press_ctrl_x(&mut state));
        // Deleted, as before: the item is gone and the field is clean.
        assert_eq!(queue(&state), ["second"]);
        assert!(state.input.is_empty());
        assert!(state.ctrl_x_pending);
        // Ctrl+S gives the edited text back for "send now".
        assert_eq!(
            state.finish_chord(ctrl('s')),
            Chord::SendNow(Some("first fixed".to_owned()))
        );
    }

    #[test]
    fn another_key_after_ctrl_x_on_an_edited_item_drops_the_text() {
        let mut state = queue_state(&["first", "second"]);
        state.cycle_queue(1);
        press_ctrl_x(&mut state);
        assert_eq!(state.finish_chord(plain('a')), Chord::None);
        assert_eq!(queue(&state), ["second"]);
        assert_eq!(state.finish_chord(ctrl('s')), Chord::None);
        // An emptied item has no text to give back.
        let mut state = queue_state(&["first"]);
        state.cycle_queue(1);
        state.input.clear();
        press_ctrl_x(&mut state);
        assert_eq!(state.finish_chord(ctrl('s')), Chord::SendNow(None));
    }

    #[test]
    fn esc_ctrl_x_esc_does_not_interrupt_the_turn() {
        // The first Esc counts; Ctrl+X is no Esc and starts the count over.
        let mut state = TuiState::default();
        assert!(state.nothing_to_close());
        assert!(matches!(state.escape(true), Escape::Done));
        press_ctrl_x(&mut state);
        // The open chord wait is an open mode: the next Esc only ends it.
        assert!(!state.nothing_to_close());
        state.handle_key(KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(!state.ctrl_x_pending);
        assert!(state.nothing_to_close());
        // That Esc was no first Esc of a double: the next one is.
        assert!(matches!(state.escape(true), Escape::Done));
        assert!(matches!(state.escape(true), Escape::Interrupt));
    }

    #[test]
    fn ctrl_x_resets_a_double_esc_even_when_the_wait_stays_open() {
        let mut state = TuiState::default();
        assert!(matches!(state.escape(true), Escape::Done));
        press_ctrl_x(&mut state);
        // An Esc that came before Ctrl+X does not pair with one that comes after the wait.
        state.end_chord();
        assert!(matches!(state.escape(true), Escape::Done));
    }

    #[test]
    fn esc_does_not_end_the_wait_before_the_loop_sees_it() {
        // The key loop asks `nothing_to_close()` after `finish_chord`: Esc must leave the wait open.
        let mut state = TuiState::default();
        press_ctrl_x(&mut state);
        let esc = KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        );
        assert_eq!(state.finish_chord(esc), Chord::None);
        assert!(state.ctrl_x_pending);
        assert!(!state.nothing_to_close());
    }

    #[test]
    fn the_terminal_answer_decides_extended_keys_when_the_environment_agrees() {
        let asked = std::cell::Cell::new(0);
        let ask = |answer: std::io::Result<bool>| {
            asked.set(asked.get() + 1);
            answer
        };
        // The terminal list says yes and the terminal agrees: Ctrl+Enter works.
        assert!(reports_extended_keys(true, || ask(Ok(true))));
        // WezTerm without `enable_kitty_keyboard`: the list says yes, the terminal says no.
        assert!(!reports_extended_keys(true, || ask(Ok(false))));
        // A failed query counts as no.
        assert!(!reports_extended_keys(true, || ask(Err(
            std::io::Error::other("no answer")
        ))));
        assert_eq!(asked.get(), 3);
        // The list says no: the terminal is not asked (it may wait 2 s), and a yes would not count.
        assert!(!reports_extended_keys(false, || ask(Ok(true))));
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn queue_header_names_the_key_that_sends_now() {
        let mut state = queue_state(&["first", "second"]);
        let en = crate::i18n::Translator::new("en");
        let ru = crate::i18n::Translator::new("ru");
        assert_eq!(
            state.queue_header(&en),
            "queued (2) · ctrl+x ctrl+s to send now"
        );
        assert_eq!(
            state.queue_header(&ru),
            "в очереди (2) · ctrl+x ctrl+s — отправить сейчас"
        );
        state.extended_keys = true;
        assert_eq!(
            state.queue_header(&en),
            "queued (2) · ctrl+enter to send now"
        );
        assert_eq!(
            state.queue_header(&ru),
            "в очереди (2) · ctrl+enter — отправить сейчас"
        );
    }

    #[test]
    fn queue_window_centers_on_the_edited_item() {
        let mut state = queue_state(&["a", "b", "c", "d", "e"]);
        assert_eq!(
            state.queue_window(),
            QueueWindow {
                start: 0,
                end: 3,
                show_lead: false,
                show_tail: true,
            }
        );
        state.queue_edit_index = Some(3);
        assert_eq!(
            state.queue_window(),
            QueueWindow {
                start: 2,
                end: 5,
                show_lead: true,
                show_tail: false,
            }
        );
        state.queue_edit_index = Some(0);
        assert_eq!(
            state.queue_window(),
            QueueWindow {
                start: 0,
                end: 3,
                show_lead: false,
                show_tail: true,
            }
        );
    }

    #[test]
    fn queue_header_and_lines_render_the_edit_hint() {
        let mut state = queue_state(&["first", "second"]);
        state.queue_edit_index = Some(1);
        let t = crate::i18n::Translator::new("en");
        assert_eq!(
            state.queue_header(&t),
            "queued (2) · editing 2 · Ctrl+X delete · Esc cancel"
        );
        let lines = state.queue_lines(80, &t);
        assert_eq!(lines[0], state.queue_header(&t));
        assert_eq!(lines[1], "  1. first");
        assert_eq!(lines[2], "▸ 2. second");
    }

    #[test]
    fn history_search_is_on_ctrl_f_so_ctrl_r_stays_free() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let mut state = TuiState::default();
        let mut index = 0;
        state.handle_key_with_history(
            KeyEvent::new(KeyCode::Char('r'), Mod::CONTROL),
            &[],
            &mut index,
        );
        assert!(!state.history_search_active);
        state.handle_key_with_history(
            KeyEvent::new(KeyCode::Char('f'), Mod::CONTROL),
            &[],
            &mut index,
        );
        assert!(state.history_search_active);
    }

    fn todo_item(id: &str, text: &str, status: &str) -> TodoSnapshotItem {
        TodoSnapshotItem {
            id: id.to_owned(),
            text: text.to_owned(),
            status: status.to_owned(),
            parent: None,
        }
    }

    #[test]
    fn todo_snapshots_fill_the_panel_state() {
        let mut state = TuiState::default();
        assert_eq!(state.todo_snapshot, TodoSnapshot::default());
        state.set_todos(vec![
            todo_item("1", "write", "completed"),
            todo_item("2", "test", "in_progress"),
        ]);
        assert_eq!(state.todo_snapshot.total, 2);
        assert_eq!(state.todo_snapshot.done, 1);
        assert_eq!(state.todo_snapshot.items[1].status, "in_progress");
    }

    #[test]
    fn subagent_lineage_creates_a_dock_row() {
        let dir = tempfile::tempdir().expect("lineage dir");
        let mut state = TuiState::default();
        // The records below carry a fixed date; they count as started after the TUI opened.
        state.agents_since = chrono::DateTime::<chrono::Utc>::MIN_UTC;
        assert!(!state.poll_subagents(dir.path(), "chat-a"));

        let record = |status: &str, ended: bool| {
            let mut value = serde_json::json!({
                "sub_agent_id": "subagent-a",
                "parent_session_id": "chat-a",
                "task": "fix the parser",
                "depth": 1,
                "status": status,
                "started_at": "2026-12-17T10:00:00Z",
            });
            if ended {
                value["ended_at"] = "2026-12-17T10:01:00Z".into();
            }
            value.to_string()
        };
        std::fs::write(dir.path().join("subagent-a.json"), record("started", false)).unwrap();

        assert!(state.poll_subagents(dir.path(), "chat-a"));
        assert_eq!(state.subagents.len(), 1);
        assert_eq!(state.subagents[0].status.glyph(), '●');

        std::fs::write(
            dir.path().join("subagent-a.json"),
            record("completed", true),
        )
        .unwrap();
        assert!(state.poll_subagents(dir.path(), "chat-a"));
        assert_eq!(
            state.subagents[0].status,
            subagents::SubagentStatus::Completed
        );
        assert_eq!(state.subagents[0].elapsed_secs, 60);
        assert!(!state.poll_subagents(dir.path(), "chat-a"));
    }

    #[test]
    fn agents_overlay_keys_cycle_sort_and_filter() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let press = |state: &mut TuiState, code: KeyCode| {
            state.agents_overlay_key(KeyEvent::new(code, Mod::NONE));
        };
        let row = |id: &str, status: subagents::SubagentStatus, elapsed_secs: u64| {
            subagents::SubagentRow {
                id: id.to_owned(),
                task: id.to_owned(),
                meta: String::new(),
                depth: 1,
                status,
                elapsed_secs,
                started_at: chrono::Utc::now(),
                ended_at: None,
                error: None,
                parent_session_id: None,
            }
        };
        let mut state = TuiState {
            agents_overlay: true,
            ..TuiState::default()
        };
        state.subagents = vec![
            row("subagent-a", subagents::SubagentStatus::Running, 30),
            row("subagent-b", subagents::SubagentStatus::Failed, 90),
        ];
        state.agents_selected = 1;

        press(&mut state, KeyCode::Char('s'));
        assert_eq!(state.agents_sort, subagents::SortMode::DurationDesc);
        press(&mut state, KeyCode::Char('s'));
        assert_eq!(state.agents_sort, subagents::SortMode::Status);

        press(&mut state, KeyCode::Char('f'));
        assert_eq!(state.agents_filter, subagents::FilterMode::Failed);
        assert_eq!(state.agents_rows().len(), 1);
        // The cursor clamps onto the filtered list.
        assert_eq!(state.agents_selected, 0);

        press(&mut state, KeyCode::Char('t'));
        assert!(state.agents_detail);
        press(&mut state, KeyCode::Char('h'));
        assert!(!state.agents_detail);
        press(&mut state, KeyCode::Char('g'));
        assert!(state.agents_gantt);
        press(&mut state, KeyCode::Char('g'));
        assert!(!state.agents_gantt);
        press(&mut state, KeyCode::Char('x'));
        assert_eq!(
            state.agents_kill,
            Some(("subagent-b".to_owned(), false)),
            "filtered list keeps the failed row first at the clamped cursor"
        );
    }

    #[test]
    fn e_types_a_steer_message_for_the_selected_agent() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let mut state = TuiState {
            agents_overlay: true,
            ..TuiState::default()
        };
        state.subagents = vec![subagents::SubagentRow {
            id: "subagent-a".to_owned(),
            task: "fix the parser".to_owned(),
            meta: String::new(),
            depth: 1,
            status: subagents::SubagentStatus::Running,
            elapsed_secs: 5,
            started_at: chrono::Utc::now(),
            ended_at: None,
            error: None,
            parent_session_id: None,
        }];

        for code in [
            KeyCode::Char('e'),
            KeyCode::Char('f'),
            KeyCode::Char('o'),
            KeyCode::Char('c'),
            KeyCode::Char('u'),
            KeyCode::Char('s'),
            KeyCode::Backspace,
            KeyCode::Enter,
        ] {
            state.agents_overlay_key(KeyEvent::new(code, Mod::NONE));
        }
        assert_eq!(
            state.agents_steer_send,
            Some(("subagent-a".to_owned(), "focu".to_owned()))
        );
        assert!(state.agents_steering.is_none());
        assert!(state.agents_steer_text.is_empty());

        // Esc drops the typed guidance.
        for code in [KeyCode::Char('e'), KeyCode::Char('x'), KeyCode::Esc] {
            state.agents_overlay_key(KeyEvent::new(code, Mod::NONE));
        }
        assert!(state.agents_steer_send.is_some());
        assert!(state.agents_steering.is_none());
    }

    #[test]
    fn dock_keeps_only_children_started_after_the_tui_opened() {
        let dir = tempfile::tempdir().expect("lineage dir");
        let mut state = TuiState::default();
        let record = |id: &str, started: chrono::DateTime<chrono::Utc>| {
            serde_json::json!({
                "sub_agent_id": id,
                "parent_session_id": "chat-a",
                "task": "fix the parser",
                "depth": 1,
                // An earlier, killed process left this one as «started».
                "status": "started",
                "started_at": started.to_rfc3339(),
            })
            .to_string()
        };
        let before = state.agents_since - chrono::Duration::hours(3);
        let after = state.agents_since + chrono::Duration::seconds(5);
        std::fs::write(dir.path().join("old.json"), record("old", before)).unwrap();
        std::fs::write(dir.path().join("new.json"), record("new", after)).unwrap();

        assert!(state.poll_subagents(dir.path(), "chat-a"));
        let ids: Vec<_> = state.subagents.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["new"]);
        // The Ctrl+T overlay follows the same list.
        let overlay: Vec<_> = state.agents_rows().into_iter().map(|row| row.id).collect();
        assert_eq!(overlay, ["new"]);
    }

    /// A lineage file of a child that was started by the session `parent`.
    fn write_lineage(
        dir: &std::path::Path,
        id: &str,
        parent: Option<&str>,
        started: chrono::DateTime<chrono::Utc>,
    ) {
        let mut value = serde_json::json!({
            "sub_agent_id": id,
            "task": "fix the parser",
            "depth": 1,
            "status": "started",
            "started_at": started.to_rfc3339(),
        });
        if let Some(parent) = parent {
            value["parent_session_id"] = parent.into();
        }
        std::fs::write(dir.join(format!("{id}.json")), value.to_string()).unwrap();
    }

    #[test]
    fn the_dock_shows_only_the_agents_of_the_open_chat() {
        let dir = tempfile::tempdir().expect("lineage dir");
        let mut state = TuiState::default();
        let after = state.agents_since + chrono::Duration::seconds(5);
        let before = state.agents_since - chrono::Duration::hours(3);
        write_lineage(dir.path(), "own", Some("chat-1"), after);
        write_lineage(dir.path(), "own-child", Some("chat-1::own"), after);
        write_lineage(dir.path(), "other", Some("chat-2"), after);
        write_lineage(dir.path(), "other-child", Some("chat-2::other"), after);
        // `chat-1` is a plain prefix of `chat-10`.
        write_lineage(dir.path(), "prefix", Some("chat-10"), after);
        write_lineage(dir.path(), "prefix-child", Some("chat-10::prefix"), after);
        write_lineage(dir.path(), "orphan", None, after);
        // The time filter still hides the record of a killed process.
        write_lineage(dir.path(), "own-old", Some("chat-1"), before);

        assert!(state.poll_subagents(dir.path(), "chat-1"));
        let ids: Vec<_> = state.subagents.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["own", "own-child"]);
        // The Ctrl+T overlay follows the same list.
        let overlay: Vec<_> = state.agents_rows().into_iter().map(|row| row.id).collect();
        assert_eq!(overlay, ["own", "own-child"]);

        // The longer id has its own children only.
        assert!(state.poll_subagents(dir.path(), "chat-10"));
        let ids: Vec<_> = state.subagents.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["prefix", "prefix-child"]);
    }

    #[test]
    fn another_chat_takes_its_own_agents_and_snapshots() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let dir = tempfile::tempdir().expect("lineage dir");
        let mut state = TuiState {
            agents_overlay: true,
            ..TuiState::default()
        };
        let after = state.agents_since + chrono::Duration::seconds(5);
        let ids = |state: &TuiState| -> Vec<String> {
            state.subagents.iter().map(|row| row.id.clone()).collect()
        };
        write_lineage(dir.path(), "a1", Some("chat-a"), after);
        for id in ["b1", "b2", "b3"] {
            write_lineage(dir.path(), id, Some("chat-b"), after);
        }
        assert!(state.poll_subagents(dir.path(), "chat-a"));
        write_lineage(dir.path(), "a2", Some("chat-a"), after);
        assert!(state.poll_subagents(dir.path(), "chat-a"));
        assert_eq!(ids(&state), ["a1", "a2"]);

        // The same chat keeps the cursor and the snapshot that the keys chose.
        state.agents_selected = 1;
        assert!(!state.poll_subagents(dir.path(), "chat-a"));
        assert_eq!(state.agents_selected, 1);
        state.agents_overlay_key(KeyEvent::new(KeyCode::Char('['), Mod::NONE));
        assert_eq!(state.agents_history_index, Some(1));
        assert!(!state.poll_subagents(dir.path(), "chat-a"));
        assert_eq!(state.agents_history_index, Some(1));
        state.agents_selected = 1;
        state.agents_detail = true;

        // Another chat: nothing of the first chat stays on the screen. The cursor of the
        // first chat would point at «b2» here.
        assert!(state.poll_subagents(dir.path(), "chat-b"));
        assert_eq!(ids(&state), ["b1", "b2", "b3"]);
        assert_eq!(state.agents_selected, 0);
        assert_eq!(state.agents_history_index, None);
        assert!(!state.agents_detail);
        assert!(state
            .agents_history
            .iter()
            .flatten()
            .all(|row| row.id.starts_with('b')));
        let overlay: Vec<_> = state.agents_rows().into_iter().map(|row| row.id).collect();
        assert_eq!(overlay, ["b1", "b2", "b3"]);

        // The files stay: the first chat sees its agents again.
        assert!(state.poll_subagents(dir.path(), "chat-a"));
        assert_eq!(ids(&state), ["a1", "a2"]);
        assert_eq!(state.agents_history_index, None);
        assert!(state
            .agents_history
            .iter()
            .flatten()
            .all(|row| row.id.starts_with('a')));
        // A chat without agents shows an empty dock.
        assert!(state.poll_subagents(dir.path(), "chat-c"));
        assert!(state.subagents.is_empty());
        assert!(state.agents_history.is_empty());
    }

    #[test]
    fn brackets_page_the_lineage_history() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let dir = tempfile::tempdir().expect("lineage dir");
        let record = |status: &str, ended: bool| {
            let mut value = serde_json::json!({
                "sub_agent_id": "subagent-a",
                "parent_session_id": "chat-a",
                "task": "fix the parser",
                "depth": 1,
                "status": status,
                "started_at": "2026-12-17T10:00:00Z",
            });
            if ended {
                value["ended_at"] = "2026-12-17T10:01:00Z".into();
            }
            value.to_string()
        };
        std::fs::write(dir.path().join("subagent-a.json"), record("started", false)).unwrap();

        let mut state = TuiState {
            agents_overlay: true,
            agents_since: chrono::DateTime::<chrono::Utc>::MIN_UTC,
            ..TuiState::default()
        };
        assert!(state.poll_subagents(dir.path(), "chat-a"));
        std::fs::write(
            dir.path().join("subagent-a.json"),
            record("completed", true),
        )
        .unwrap();
        assert!(state.poll_subagents(dir.path(), "chat-a"));
        assert_eq!(state.agents_history.len(), 2);

        let press = |state: &mut TuiState, code: KeyCode| {
            state.agents_overlay_key(KeyEvent::new(code, Mod::NONE));
        };
        press(&mut state, KeyCode::Char('['));
        assert_eq!(state.agents_history_index, Some(1));
        assert_eq!(
            state.agents_rows()[0].status,
            subagents::SubagentStatus::Running
        );
        press(&mut state, KeyCode::Char('['));
        assert_eq!(state.agents_history_index, Some(0));
        assert!(state.agents_rows().is_empty());

        press(&mut state, KeyCode::Char(']'));
        press(&mut state, KeyCode::Char(']'));
        assert_eq!(state.agents_history_index, None);
        assert_eq!(
            state.agents_rows()[0].status,
            subagents::SubagentStatus::Completed
        );
    }

    #[test]
    fn ctrl_t_opens_the_agents_overlay_and_keeps_the_draft() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as Mod};

        let mut state = TuiState::default();
        state.input = "draft message".into();
        let mut history_index = 0;
        state.handle_key_with_history(
            KeyEvent::new(KeyCode::Char('t'), Mod::CONTROL),
            &[],
            &mut history_index,
        );
        assert!(state.agents_overlay);
        assert_eq!(state.input, "draft message");

        state.handle_key_with_history(
            KeyEvent::new(KeyCode::Esc, Mod::NONE),
            &[],
            &mut history_index,
        );
        assert!(!state.agents_overlay);
        assert_eq!(state.input, "draft message");

        // Ctrl+R toggles the dock instead of searching history (reference parity).
        assert!(state.subagents_visible);
        state.handle_key_with_history(
            KeyEvent::new(KeyCode::Char('r'), Mod::CONTROL),
            &[],
            &mut history_index,
        );
        assert!(!state.subagents_visible);
        assert!(!state.history_search_active);

        // x asks the runtime to kill the selected child; X kills its subtree.
        state.subagents = vec![subagents::SubagentRow {
            id: "subagent-a".into(),
            task: "fix the parser".into(),
            meta: String::new(),
            depth: 1,
            status: subagents::SubagentStatus::Running,
            elapsed_secs: 5,
            started_at: chrono::Utc::now(),
            ended_at: None,
            error: None,
            parent_session_id: None,
        }];
        state.handle_key_with_history(
            KeyEvent::new(KeyCode::Char('t'), Mod::CONTROL),
            &[],
            &mut history_index,
        );
        state.handle_key_with_history(
            KeyEvent::new(KeyCode::Char('x'), Mod::NONE),
            &[],
            &mut history_index,
        );
        assert_eq!(state.agents_kill, Some(("subagent-a".into(), false)));
        state.agents_kill = None;
        state.handle_key_with_history(
            KeyEvent::new(KeyCode::Char('X'), Mod::SHIFT),
            &[],
            &mut history_index,
        );
        assert_eq!(state.agents_kill, Some(("subagent-a".into(), true)));
    }

    #[test]
    fn todo_broadcast_is_drained_without_blocking() {
        let (sender, _) = broadcast::channel(4);
        let mut state = TuiState::default();
        state.listen_todos(&sender);
        assert!(!state.poll_todos());

        sender
            .send(TodoSnapshot::from_items(vec![todo_item(
                "1", "one", "pending",
            )]))
            .unwrap();
        sender.send(TodoSnapshot::default()).unwrap();
        assert!(state.poll_todos());
        assert!(state.todo_snapshot.items.is_empty());
        assert_eq!(state.todo_snapshot.total, 0);
        assert!(!state.poll_todos());
    }

    #[test]
    fn turn_and_context_state_start_empty_and_accept_values() {
        let mut state = TuiState::default();
        assert!(state.turn_started_at.is_none());
        assert!(state.context_max.is_none());
        state.set_context_max(Some(200_000));
        assert_eq!(state.context_max, Some(200_000));
        state.turn_started_at = Some(std::time::Instant::now());
        assert!(state.turn_started_at.is_some());
    }

    #[test]
    fn keyboard_enhancement_is_pushed_only_for_known_terminals() {
        let table: &[(Option<&str>, Option<&str>, Option<&str>, bool)] = &[
            // (KITTY_WINDOW_ID, TERM, TERM_PROGRAM, supported)
            (Some("7"), None, None, true),
            (Some("7"), Some("xterm-256color"), None, true),
            (None, Some("xterm-kitty"), None, true),
            (None, Some("XTERM-KITTY"), None, true),
            (None, Some("foot"), None, true),
            (None, Some("foot-extra"), None, true),
            (None, Some("alacritty"), None, true),
            (None, Some("xterm-256color"), Some("WezTerm"), true),
            (None, Some("xterm-256color"), Some("iTerm.app"), true),
            // An empty id is not a kitty window.
            (Some(""), Some("xterm-256color"), None, false),
            (None, Some("xterm-256color"), None, false),
            (None, Some("screen"), Some("tmux"), false),
            (None, Some("linux"), None, false),
            // Ghostty stays out: its disambiguate mode breaks Alt+Backspace.
            (None, Some("xterm-ghostty"), Some("ghostty"), false),
            (None, Some("xterm-256color"), Some("vscode"), false),
            // `foot` and `alacritty` are prefixes of TERM, not substrings.
            (None, Some("xterm-foot"), None, false),
            (None, None, None, false),
        ];
        for (kitty_window_id, term, term_program, expected) in table {
            assert_eq!(
                supports_keyboard_enhancement(*kitty_window_id, *term, *term_program),
                *expected,
                "KITTY_WINDOW_ID={kitty_window_id:?} TERM={term:?} TERM_PROGRAM={term_program:?}"
            );
        }
    }
}
