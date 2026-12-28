use std::io;

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use hermes_core::{Message, MessageRole};
use hermes_tools::tools::todo::{TodoSnapshot, TodoSnapshotItem};
use ratatui::backend::Backend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    BorderType, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Widget,
};
use ratatui::Frame;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::banner::{
    banner_plan, startup_banner, BannerMode, CADUCEUS, CADUCEUS_GRADIENT, LOGO, LOGO_GRADIENT,
};
use crate::commands::help_for;
use crate::i18n::Translator;
use crate::markdown::{self, Block, Inline, InlineKind};
use crate::skin_engine::{indexed_color, uses_indexed_light_colors};
use crate::syntax::{self, TokenKind};
use crate::theme::{ColorLevel, RatatuiColors, ResolvedStyles, Theme, ThemeColors};

use super::cursor_backend::TuiTerminal;
use super::subagents::{self, SubagentStatus};
use super::{LiveSegment, TuiState};

mod honor;
mod status;
mod transcript;
use crate::goal::GoalRow;
pub(super) use status::clock_wait;

struct Palette {
    colors: RatatuiColors,
    styles: ResolvedStyles,
    border: Color,
    surface: Color,
    selected: Color,
    selection: Color,
    status: Color,
    prompt: Color,
    diff_added: Color,
    diff_removed: Color,
    diff_added_word: Color,
    diff_removed_word: Color,
    shell: Color,
}

impl Palette {
    fn new(theme: &Theme) -> Self {
        let level = if uses_indexed_light_colors(theme) {
            ColorLevel::Ansi256
        } else {
            ColorLevel::TrueColor
        };
        Self::for_color_level(theme, level)
    }

    fn for_color_level(theme: &Theme, level: ColorLevel) -> Self {
        let colors = theme.colors.for_color_level(level);
        let mut styles = theme.resolved_styles();
        if level == ColorLevel::Ansi256 {
            for style in [
                &mut styles.user_input,
                &mut styles.assistant_response,
                &mut styles.tool_call,
                &mut styles.error,
            ] {
                style.fg = style.fg.map(indexed_color);
                style.bg = style.bg.map(indexed_color);
            }
            styles.system_message = styles
                .system_message
                .fg(ThemeColors::parse_color(&colors.muted));
            styles.tool_result = styles
                .tool_result
                .fg(ThemeColors::parse_color(&colors.muted));
        }
        Self {
            border: ThemeColors::parse_color(&colors.border),
            surface: ThemeColors::parse_color(&colors.completion_bg),
            selected: ThemeColors::parse_color(&colors.completion_current_bg),
            selection: ThemeColors::parse_color(&colors.selection_bg),
            status: ThemeColors::parse_color(&colors.status_fg),
            prompt: ThemeColors::parse_color(&colors.prompt),
            diff_added: ThemeColors::parse_color(&colors.diff_added),
            diff_removed: ThemeColors::parse_color(&colors.diff_removed),
            diff_added_word: ThemeColors::parse_color(&colors.diff_added_word),
            diff_removed_word: ThemeColors::parse_color(&colors.diff_removed_word),
            shell: ThemeColors::parse_color(&colors.shell_dollar),
            colors: colors.to_ratatui_colors(),
            styles,
        }
    }
}

/// A display row of the settled history; the index is its settled line.
enum Row {
    Whole(usize),
    Wrapped(usize, Line<'static>),
}

impl Row {
    fn settled(&self) -> usize {
        match self {
            Row::Whole(i) | Row::Wrapped(i, _) => *i,
        }
    }
}

/// Print `rows` above the window into the terminal scrollback.
pub(super) fn insert_rows(terminal: &mut TuiTerminal, rows: &[Line<'static>]) -> io::Result<()> {
    let size = terminal.size()?;
    let height = usize::from(size.height.max(1));
    // A window as high as the screen has no room above it. `insert_before` then clears the
    // whole window (flicker), and its scroll-region variant needs a one-row region that
    // terminals reject. So write the rows over the top of the window and scroll them out.
    let window = terminal.get_frame().area();
    let full_screen = window.height >= size.height;
    for page in rows.chunks(height) {
        let page_rows = page.len() as u16;
        if !full_screen {
            terminal.insert_before(page_rows, |buffer| paint_rows(page, buffer))?;
            continue;
        }
        let area = Rect::new(0, 0, size.width, page_rows);
        let mut next = Buffer::empty(area);
        paint_rows(page, &mut next);
        let backend = terminal.backend_mut();
        backend.draw(unknown_screen(area).diff(&next).into_iter())?;
        backend.set_cursor_position((0, size.height - 1))?;
        backend.append_lines(page_rows)?;
    }
    if full_screen && !rows.is_empty() {
        // The screen moved under ratatui, so the next frame has to draw every cell.
        *terminal.current_buffer_mut() = unknown_screen(window);
        terminal.swap_buffers();
    }
    Ok(())
}

/// The rows of the running turn.
#[derive(Default)]
struct Live {
    rows: Vec<Line<'static>>,
    /// Leading rows that later events do not change, so they can go to the scrollback.
    stable: usize,
    /// Where the rows of the answer block start, once its text is being typed.
    answer: Option<usize>,
}

impl Live {
    fn push(&mut self, lines: &mut Vec<Line<'static>>, width: usize) {
        self.rows
            .extend(lines.drain(..).flat_map(|line| wrap(line, width, 2)));
    }
}

impl std::ops::Deref for Live {
    type Target = [Line<'static>];

    fn deref(&self) -> &Self::Target {
        &self.rows
    }
}

/// The part of a streaming text whose rows later chunks do not change: whole lines, less
/// the last one (a `===` line can still make it a heading) and less a table that still grows.
fn finished_prefix(text: &str) -> &str {
    let cut = |text: &str| text.rfind('\n').unwrap_or(0);
    let mut done = &text[..cut(text)];
    done = &done[..cut(done)];
    while done
        .rsplit('\n')
        .next()
        .is_some_and(|line| line.contains('|'))
    {
        done = &done[..cut(done)];
    }
    done
}

fn squeeze(line: &Line<'static>) -> String {
    line_text(line).split_whitespace().collect()
}

/// How many leading rows of the running turn are in the scrollback already. Text is compared
/// without spaces, so a new window width or a restarted answer does not hide unprinted text.
fn printed_rows(live: &[Line<'static>], printed: &[(Line<'static>, bool)]) -> usize {
    let own = printed.iter().filter(|(_, own)| *own);
    let count = own.clone().count();
    let text: String = own.map(|(line, _)| squeeze(line)).collect();
    let mut rest = text.as_str();
    live.iter()
        .enumerate()
        .take_while(|(index, row)| {
            let row = squeeze(row);
            if row.is_empty() {
                return !rest.is_empty() || *index < count;
            }
            match rest.strip_prefix(&row) {
                Some(tail) => {
                    rest = tail;
                    true
                }
                None => false,
            }
        })
        .count()
}

/// The settled turn repeats the rows that left while it ran: take those out of `turn`.
// Rows re-wrapped by a new window width no longer match and print twice; none is lost.
fn drop_printed(turn: Vec<Line<'static>>, printed: &[(Line<'static>, bool)]) -> Vec<Line<'static>> {
    let mut seen = vec![false; turn.len()];
    let mut next = 0;
    for text in printed.iter().map(|(line, _)| squeeze(line)) {
        if text.is_empty() {
            continue;
        }
        let window = next..turn.len().min(next + 16);
        if let Some(found) = window.into_iter().find(|&i| squeeze(&turn[i]) == text) {
            seen[found] = true;
            next = found + 1;
        }
    }
    turn.into_iter()
        .enumerate()
        // Blank rows between printed rows were printed or only separated them.
        .filter(|(i, line)| !seen[*i] && (*i >= next || !squeeze(line).is_empty()))
        .map(|(_, line)| line)
        .collect()
}

/// A buffer that no drawn cell equals: a diff against it yields every cell.
fn unknown_screen(area: Rect) -> Buffer {
    Buffer::filled(area, ratatui::buffer::Cell::new("\u{E000}"))
}

/// Draw `rows` over the whole buffer.
fn paint_rows(rows: &[Line<'static>], buffer: &mut Buffer) {
    paint_rows_in(rows, buffer.area, buffer);
}

/// Draw `rows` one per row of `area`: text keeps a one-cell margin on both sides, a bar runs
/// from the first to the last cell.
fn paint_rows_in(rows: &[Line<'static>], area: Rect, buffer: &mut Buffer) {
    for (offset, line) in rows.iter().enumerate().take(usize::from(area.height)) {
        let y = area.y + offset as u16;
        if transcript::is_bar(line) {
            line.render(
                Rect {
                    y,
                    height: 1,
                    ..area
                },
                buffer,
            );
        } else {
            Paragraph::new(line.clone()).render(
                Rect {
                    x: area.x + 1,
                    y,
                    width: area.width.saturating_sub(2),
                    height: 1,
                },
                buffer,
            );
        }
    }
}

/// Hyperlinks drawn this frame as `(label, target)`.
pub(super) type Links = std::cell::RefCell<Vec<(String, String)>>;

pub(super) struct View {
    palette: Palette,
    settled: Vec<Line<'static>>,
    /// UI notes (turn errors) waiting to settle after the messages. They never reach the model.
    pending_notes: Vec<String>,
    /// Hyperlinks drawn so far as `(label, target)`; the runtime wraps the
    /// drawn text with OSC-8 after the frame.
    links: Links,
    rows: Vec<Row>,
    width: usize,
    message_count: usize,
    /// User messages already settled; the second one and later get a rule above.
    user_turns: usize,
    /// `display.timestamps`: dim `[HH:MM]` above user and assistant rows.
    timestamps: bool,
    tool_icons: bool,
    top: Option<usize>,
    last_top: usize,
    tail_top: usize,
    native: bool,
    /// Inline mode: settled lines that leave the window go to the terminal scrollback.
    inline: bool,
    /// Rows of the running turn that are in the scrollback; `false` marks the frame rows
    /// around them (rule, bar, header).
    live_printed: Vec<(Line<'static>, bool)>,
    /// Leading rows of the running turn that the window no longer draws.
    live_skip: usize,
    /// The introduction already went to the scrollback.
    intro_flushed: bool,
    /// Settled lines already in the scrollback.
    flushed_lines: usize,
    /// Lines that left the window this frame; the runtime prints them.
    flush: Vec<Line<'static>>,
    cwd: String,
    intro: Vec<Line<'static>>,
    intro_model: String,
    intro_session: String,
    /// Screen cell of the transcript body, for mouse selection.
    transcript_area: Option<Rect>,
    /// Plain text of every document line rendered last frame, indexed by
    /// document row; selection coordinates refer to it.
    doc_text: Vec<String>,
    selection: Option<Selection>,
    selecting: bool,
    /// Header row of the todo dock; a click there collapses the tree.
    todo_header: Option<Rect>,
    todos_collapsed: bool,
    /// Collapsible introduction sections (reference introduction panel).
    sections: Vec<Section>,
    /// Intro line index of each section header in the last built intro.
    section_lines: Vec<usize>,
    /// Screen rows of section headers in the last frame; a click toggles one.
    section_hits: Vec<(usize, Rect)>,
    intro_width: usize,
    /// Active language for composer, queue and dock strings.
    translator: Translator,
    /// Image previews for markdown image lines.
    previews: super::images::Previewer,
    /// Rows of the open window of a sub-agent. All steps are too many to draw in each frame.
    agent_rows: Option<(AgentRows, Vec<Line<'static>>)>,
}

/// What the rows of the window of a sub-agent depend on.
#[derive(PartialEq)]
struct AgentRows {
    id: String,
    steps: usize,
    running: bool,
    width: usize,
    show_reasoning: bool,
    hide_tools: bool,
}

/// One collapsible section of the introduction panel.
struct Section {
    title: &'static str,
    rows: Vec<String>,
    open: bool,
}

/// A cell in the transcript document: line index and display column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Cell {
    line: usize,
    col: usize,
}

/// A mouse selection over the transcript, anchor and moving cursor.
#[derive(Debug, Clone, Copy)]
struct Selection {
    anchor: Cell,
    cursor: Cell,
}

impl Selection {
    fn ordered(self) -> (Cell, Cell) {
        if self.anchor <= self.cursor {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        }
    }

    fn is_empty(self) -> bool {
        self.anchor == self.cursor
    }
}

impl View {
    pub(super) fn new(theme: &Theme) -> Self {
        Self {
            palette: Palette::new(theme),
            settled: Vec::new(),
            pending_notes: Vec::new(),
            links: Links::default(),
            rows: Vec::new(),
            width: 0,
            message_count: 0,
            user_turns: 0,
            timestamps: false,
            tool_icons: true,
            top: None,
            last_top: 0,
            tail_top: 0,
            native: false,
            inline: false,
            intro_flushed: false,
            flushed_lines: 0,
            live_printed: Vec::new(),
            live_skip: 0,
            flush: Vec::new(),
            cwd: std::env::current_dir()
                .map_or_else(|_| String::new(), |path| path.display().to_string()),
            intro: Vec::new(),
            intro_model: String::new(),
            intro_session: String::new(),
            transcript_area: None,
            doc_text: Vec::new(),
            selection: None,
            selecting: false,
            todo_header: None,
            todos_collapsed: false,
            sections: Vec::new(),
            section_lines: Vec::new(),
            section_hits: Vec::new(),
            intro_width: 0,
            translator: Translator::new("en"),
            previews: super::images::Previewer::new(super::images::terminal_graphics()),
            agent_rows: None,
        }
    }

    /// Escapes the terminal needs after the frame (kitty image transmits).
    pub(super) fn take_graphics(&self) -> Vec<String> {
        self.previews.take_pending()
    }

    /// `display.language`: localizes the composer, the queue and the dock.
    pub(super) fn set_language(&mut self, language: &str) {
        self.translator = Translator::new(language);
    }

    /// `display.timestamps` from the config.
    pub(super) fn set_timestamps(&mut self, timestamps: bool) {
        self.timestamps = timestamps;
    }

    pub(super) fn set_tool_icons(&mut self, tool_icons: bool) {
        self.tool_icons = tool_icons;
    }

    /// Fill the introduction panel sections from startup data.
    pub(super) fn set_sections(
        &mut self,
        tools: Vec<String>,
        skills: Vec<String>,
        system: Vec<String>,
        mcp: Vec<String>,
    ) {
        // Reference order: Tools (open), Skills, System Prompt, MCP Servers.
        self.sections = vec![
            Section {
                title: "Available Tools",
                rows: tools,
                open: true,
            },
            Section {
                title: "Skills",
                rows: skills,
                open: false,
            },
            Section {
                title: "System Prompt",
                rows: system,
                open: false,
            },
            Section {
                title: "MCP Servers",
                rows: mcp,
                open: false,
            },
        ];
        self.sections.retain(|section| !section.rows.is_empty());
    }

    /// A click on a section header toggles it (reference accordion `onClick`).
    fn toggle_section(&mut self, intro_line: usize) {
        let Some(index) = self
            .section_lines
            .iter()
            .position(|line| *line == intro_line)
        else {
            return;
        };
        let Some(section) = self.sections.get_mut(index) else {
            return;
        };
        section.open = !section.open;
        self.rebuild_intro();
    }

    /// Rebuild the intro after a section toggled; the banner and details stay.
    fn rebuild_intro(&mut self) {
        if self.native || self.intro_flushed || self.intro_width == 0 {
            return;
        }
        let model = self.intro_model.clone();
        let session = self.intro_session.clone();
        let intro = self.introduction(&model, &session, self.intro_width);
        self.intro = intro;
    }

    pub(super) fn set_native(&mut self) {
        self.native = true;
    }

    pub(super) fn set_inline(&mut self) {
        self.inline = true;
    }

    /// Lines that left the window since the last call, oldest first.
    pub(super) fn take_flush(&mut self) -> Vec<Line<'static>> {
        std::mem::take(&mut self.flush)
    }

    /// Inline exit: every line still in the window, to print into the scrollback.
    pub(super) fn take_remaining(&mut self) -> Vec<Line<'static>> {
        let mut lines = std::mem::take(&mut self.flush);
        if !self.intro_flushed {
            lines.append(&mut self.intro);
        }
        lines.extend(self.rows.iter().map(|row| match row {
            Row::Whole(i) => self.settled[*i].clone(),
            Row::Wrapped(_, line) => line.clone(),
        }));
        self.rows.clear();
        self.intro_flushed = true;
        lines
    }

    /// Queue a UI-only note; it settles after the messages of the turn.
    pub(super) fn note(&mut self, text: &str) {
        self.pending_notes.push(text.to_owned());
    }

    pub(super) fn invalidate_history(&mut self) {
        if self.flushed_lines > 0 || self.intro_flushed {
            // Printed lines cannot be taken back from the scrollback.
            self.pending_notes
                .push(self.translator.text("chatBits.history.changed", &[]));
        }
        self.flushed_lines = 0;
        self.live_printed.clear();
        self.live_skip = 0;
        self.intro_flushed = false;
        self.settled.clear();
        self.rows.clear();
        self.message_count = 0;
        self.user_turns = 0;
        self.links.borrow_mut().clear();
        self.selection = None;
        self.follow_tail();
    }

    /// Drain the hyperlinks drawn since the last call.
    pub(super) fn take_links(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.links.borrow_mut())
    }

    pub(super) fn follow_tail(&mut self) {
        self.top = None;
    }

    /// PageUp and PageDown in a window of `height` rows. Inline and native modes
    /// leave the history to the terminal, so they return a hint.
    pub(super) fn page(&mut self, up: bool, height: u16) -> Option<&'static str> {
        if self.native || self.inline {
            return Some(
                "The history is in the terminal: scroll with Shift+PageUp or the mouse wheel.",
            );
        }
        let page = height.saturating_sub(6).max(1) as isize;
        self.scroll(if up { -page } else { page });
        None
    }

    pub(super) fn scroll(&mut self, lines: isize) {
        if self.native || self.inline {
            return;
        }
        let top = self
            .last_top
            .saturating_add_signed(lines)
            .min(self.tail_top);
        self.top = (top < self.tail_top).then_some(top);
        self.last_top = top;
    }

    /// Track a left drag over the transcript as a text selection, and copy the
    /// selection on a right click. Returns `Some` when the event was consumed
    /// (a copy reports its clipboard result); `None` lets the composer handle
    /// the event.
    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent) -> Option<io::Result<()>> {
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && self.todo_header.is_some_and(|header| {
                mouse.column >= header.x
                    && mouse.column < header.x + header.width
                    && mouse.row == header.y
            })
        {
            self.todos_collapsed = !self.todos_collapsed;
            return Some(Ok(()));
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            let hit = self.section_hits.iter().find_map(|(index, rect)| {
                (mouse.column >= rect.x
                    && mouse.column < rect.x + rect.width
                    && mouse.row == rect.y)
                    .then_some(*index)
            });
            if let Some(index) = hit {
                self.toggle_section(index);
                return Some(Ok(()));
            }
        }
        let area = self.transcript_area?;
        if area.width == 0 || area.height == 0 {
            return None;
        }
        let inside = mouse.column >= area.x
            && mouse.column < area.x + area.width
            && mouse.row >= area.y
            && mouse.row < area.y + area.height;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if inside {
                    let cell = self.cell_at(area, mouse.column, mouse.row);
                    self.selection = Some(Selection {
                        anchor: cell,
                        cursor: cell,
                    });
                    self.selecting = true;
                    Some(Ok(()))
                } else {
                    // A click outside the transcript drops the selection and
                    // lets the composer start its own.
                    self.selection = None;
                    self.selecting = false;
                    None
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.selecting => {
                let column = mouse.column.clamp(area.x, area.x + area.width - 1);
                let row = mouse.row.clamp(area.y, area.y + area.height - 1);
                let cell = self.cell_at(area, column, row);
                if let Some(selection) = self.selection.as_mut() {
                    selection.cursor = cell;
                }
                Some(Ok(()))
            }
            MouseEventKind::Up(MouseButton::Left) if self.selecting => {
                self.selecting = false;
                Some(Ok(()))
            }
            MouseEventKind::Down(MouseButton::Right) if inside => self.copy_selection(),
            _ => None,
        }
    }

    fn cell_at(&self, area: Rect, column: u16, row: u16) -> Cell {
        let line = self.last_top + usize::from(row.saturating_sub(area.y));
        Cell {
            line: line.min(self.doc_text.len().saturating_sub(1)),
            col: usize::from(column.saturating_sub(area.x)),
        }
    }

    /// Copy the transcript selection to the clipboard through OSC 52.
    /// `None` means there was nothing selected; the selection clears only
    /// after a successful write.
    pub(super) fn copy_selection(&mut self) -> Option<io::Result<()>> {
        let selection = self.selection.filter(|selection| !selection.is_empty())?;
        let text = self.selected_text(selection);
        if text.is_empty() {
            self.selection = None;
            return Some(Ok(()));
        }
        let result = super::clipboard::copy_to_clipboard(&text);
        if result.is_ok() {
            self.selection = None;
        }
        Some(result)
    }

    fn selected_text(&self, selection: Selection) -> String {
        let (start, end) = selection.ordered();
        let last = self.doc_text.len().saturating_sub(1);
        let mut out = Vec::new();
        for line in start.line..=end.line.min(last) {
            let text = self.doc_text.get(line).map_or("", String::as_str);
            let from = if line == start.line { start.col } else { 0 };
            let to = (line == end.line).then_some(end.col + 1);
            out.push(slice_cells(text, from, to).trim_end().to_string());
        }
        out.join("\n")
    }

    pub(super) fn insert_native_history(
        &mut self,
        terminal: &mut TuiTerminal,
        messages: &[Message],
        state: &TuiState,
    ) -> io::Result<()> {
        if messages.len() < self.message_count {
            self.message_count = 0;
        }
        let size = terminal.size()?;
        let width = usize::from(size.width.saturating_sub(2).max(1));
        let batch = transcript::Batch::new(&messages[self.message_count..]);
        let env = transcript::Env {
            p: &self.palette,
            width,
            previews: &self.previews,
            links: &self.links,
            tool_icons: self.tool_icons,
            show_reasoning: state.show_reasoning,
            hide_tools: state.hide_tools,
            running: false,
            outcomes: &state.tool_outcomes,
        };
        let rows: Vec<_> = batch
            .all_lines(&env)
            .into_iter()
            .flat_map(|line| wrap(line, width, 2))
            .collect();
        insert_rows(terminal, &rows)?;
        self.message_count = messages.len();
        Ok(())
    }

    pub(super) fn render(
        &mut self,
        frame: &mut Frame,
        state: &mut TuiState,
        messages: Option<&[Message]>,
        model: &str,
        session: &str,
        goal: Option<&GoalRow>,
    ) {
        let area = frame.area();
        if area.width < 3 || area.height == 0 {
            return;
        }
        let x = area.x + 1;
        let cols = area.width - 2;
        let width = usize::from(cols);
        let available = usize::from(area.height);

        let input_width = width.saturating_sub(2).max(1);
        let (input, cursor_row, cursor_col) =
            composer(state, input_width, &self.palette, &self.translator);
        // Rows around the input: the title rule above it, the plain rule and the status row
        // below it, the goal row above the title rule. A short window drops the goal row
        // first, then the plain rule, then the status row; the input always stays.
        let chrome = (3 + usize::from(goal.is_some())).min(available - 1);
        let (show_title, show_status, show_rule, show_goal) =
            (chrome >= 1, chrome >= 2, chrome >= 3, chrome >= 4);
        let input_height = input
            .len()
            .max(1)
            .min((available / 3).max(1))
            .min(available - chrome);
        let input_top = (cursor_row + 1).saturating_sub(input_height);
        let mut dock = Vec::new();
        let mut free = available - input_height - chrome;
        let mut agent_rows = 0;
        if !state.subagents.is_empty() && state.subagents_visible && free > 0 {
            for line in subagent_lines(state, &self.palette, area.height)
                .into_iter()
                .take(free)
            {
                dock.push(line);
                agent_rows += 1;
            }
        }
        free -= agent_rows;
        let mut todo_rows = 0;
        if !state.todo_snapshot.items.is_empty() && free > 0 {
            for line in todo_lines(
                &state.todo_snapshot,
                &self.palette,
                self.todos_collapsed,
                &self.translator,
            )
            .into_iter()
            .take(free)
            {
                dock.push(line);
                todo_rows += 1;
            }
        }
        free -= todo_rows;
        let mut queue_rows = 0;
        if !state.queued_inputs.is_empty() && free > 0 {
            // Full queue block (header, a window of items, the edit hint)
            // rendered by the input pipeline; the dock shows what fits.
            for line in state
                .queue_lines(usize::from(cols), &self.translator)
                .into_iter()
                .take(free)
            {
                dock.push(Line::styled(
                    line,
                    Style::default().fg(self.palette.colors.secondary),
                ));
                queue_rows += 1;
            }
        }
        free -= queue_rows;
        let menu_height = state.completions.len().min(free / 2);
        let transcript_height = free - menu_height;
        if transcript_height > 0 {
            let transcript = Rect::new(x, area.y, cols, transcript_height as u16);
            self.render_transcript(frame, transcript, messages, state, model, session);
        }
        let mut y = area.y + transcript_height as u16;
        self.todo_header = (todo_rows > 0).then(|| Rect::new(x, y, cols, 1));
        for line in dock {
            frame.render_widget(line, Rect::new(x, y, cols, 1));
            y += 1;
        }
        // The rules and the rows around them run over the whole window, not the padded
        // text column.
        let full = usize::from(area.width);
        let wide = |y: u16| Rect::new(area.x, y, area.width, 1);
        if show_goal {
            if let Some(goal) = goal {
                frame.render_widget(self.goal_row(goal, full), wide(y));
                y += 1;
            }
        }
        if show_title {
            frame.render_widget(self.title_rule(state, full), wide(y));
            y += 1;
        }
        let input_area = Rect::new(x, y, cols, input_height as u16);
        // Mouse selection in the composer is limited to this rectangle.
        state.input_area = Some(input_area);
        state.input_top = input_top;
        frame.render_widget(
            Paragraph::new(input[input_top..(input_top + input_height).min(input.len())].to_vec()),
            input_area,
        );
        if input_height > 0 && cols > 2 {
            let cursor_col = cursor_col.min(input_width.saturating_sub(1));
            frame.set_cursor_position((
                x + 2 + cursor_col as u16,
                y + (cursor_row - input_top) as u16,
            ));
        }
        y += input_height as u16;
        if menu_height > 0 {
            self.render_menu(frame, Rect::new(x, y, cols, menu_height as u16), state);
            y += menu_height as u16;
        }
        if show_rule {
            frame.render_widget(self.bottom_rule(full), wide(y));
            y += 1;
        }
        if show_status {
            let now = std::time::Instant::now();
            frame.render_widget(self.status_row(state, model, full, now), wide(y));
        }
        if let Some(row) = state.agents_detail_row() {
            self.render_agent(frame, area, state, &row);
        } else {
            self.agent_rows = None;
            if state.agents_overlay {
                self.render_agents_overlay(frame, area, state);
            }
        }
    }

    /// The window of one sub-agent: its task, what it did so far and why it failed. It takes
    /// the whole screen but a small margin, and wraps every line.
    fn render_agent(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        state: &mut TuiState,
        row: &subagents::SubagentRow,
    ) {
        let popup = if area.width >= 60 && area.height >= 16 {
            area.inner(ratatui::layout::Margin::new(2, 1))
        } else {
            area
        };
        frame.render_widget(Clear, popup);
        let block = ratatui::widgets::Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(self.palette.border));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);

        // `paint_rows_in` keeps one cell free on both sides.
        let width = usize::from(inner.width.saturating_sub(2).max(1));
        let secondary = Style::default().fg(self.palette.colors.secondary);
        let foreground = Style::default().fg(self.palette.colors.foreground);
        let wrapped = |text: &str, style: Style| -> Vec<Line<'static>> {
            wrap(Line::from(Span::styled(clean(text), style)), width, 0)
        };
        let mut head = wrapped(&row.id, foreground);
        head.extend(wrapped(
            &format!(
                "{} · depth {} · {}",
                row.status.label(),
                row.depth,
                format_elapsed(std::time::Duration::from_secs(row.elapsed_secs))
            ),
            Style::default().fg(subagent_tone(row.status, &self.palette)),
        ));
        if !row.meta.is_empty() {
            head.extend(wrapped(&row.meta, secondary));
        }
        head.push(Line::default());
        let mut foot = Vec::new();
        if let Some(id) = &state.agents_steering {
            foot.extend(wrapped(
                &format!("steer {id}: {}▏", state.agents_steer_text),
                foreground,
            ));
            foot.extend(wrapped("Enter send · Esc cancel", secondary));
        } else {
            foot.extend(wrapped(
                &self.translator.text("hubs.agents.hint.detail", &[]),
                secondary,
            ));
        }

        let steps = state.agents_steps.of(&row.id);
        let key = AgentRows {
            id: row.id.clone(),
            steps: steps.len(),
            running: row.status.live(),
            width,
            show_reasoning: state.show_reasoning,
            hide_tools: state.hide_tools,
        };
        if self.agent_rows.as_ref().is_none_or(|(old, _)| *old != key) {
            let mut rows: Vec<_> = row
                .task
                .lines()
                .flat_map(|line| wrapped(line, secondary))
                .collect();
            rows.push(Line::default());
            if steps.is_empty() {
                rows.extend(wrapped(
                    &self.translator.text("hubs.agents.noSteps", &[]),
                    secondary,
                ));
            }
            let env = transcript::Env {
                p: &self.palette,
                width,
                previews: &self.previews,
                links: &self.links,
                tool_icons: self.tool_icons,
                show_reasoning: key.show_reasoning,
                hide_tools: key.hide_tools,
                running: key.running,
                outcomes: &Default::default(),
            };
            rows.extend(
                transcript::Batch::new(steps)
                    .all_lines(&env)
                    .into_iter()
                    .flat_map(|line| wrap(line, width, 0)),
            );
            let red = Style::default().fg(self.palette.colors.error);
            for line in row.error.iter().flat_map(|error| error.lines()) {
                rows.extend(wrapped(line, red));
            }
            self.agent_rows = Some((key, rows));
        }
        let rows = self.agent_rows.as_ref().map_or(&[][..], |(_, rows)| rows);

        // The text gets the rows that the head and the keys leave; the keys come first.
        let height = usize::from(inner.height);
        let foot_height = foot.len().min(height);
        let head_height = head.len().min((height - foot_height) / 2);
        let page = height - foot_height - head_height;
        let top = state.agents_scroll.measure(rows.len(), page);
        let part = |y: usize, height: usize| {
            Rect::new(inner.x, inner.y + y as u16, inner.width, height as u16)
        };
        let buffer = frame.buffer_mut();
        paint_rows_in(&head, part(0, head_height), buffer);
        paint_rows_in(&rows[top..], part(head_height, page), buffer);
        paint_rows_in(&foot, part(height - foot_height, foot_height), buffer);
    }

    /// Ctrl+T overlay: the spawn tree as a centered popup.
    fn render_agents_overlay(&self, frame: &mut Frame, area: Rect, state: &TuiState) {
        let p = &self.palette;
        let width = area.width.saturating_sub(6).clamp(40, 100).min(area.width);
        let height = area.height.saturating_sub(4).clamp(8, 24).min(area.height);
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, popup);
        let block = ratatui::widgets::Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(p.border))
            .title(Span::styled(
                " Spawn tree ",
                Style::default().fg(p.colors.accent),
            ));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let text_width = usize::from(inner.width.saturating_sub(1));
        let rows = state.agents_rows();
        let mut lines: Vec<Line<'static>> = Vec::new();
        if rows.is_empty() {
            lines.push(Line::styled(
                if state.subagents.is_empty() {
                    " no sub-agents yet"
                } else {
                    " no sub-agents match"
                },
                Style::default().fg(p.colors.secondary),
            ));
        } else if state.agents_gantt {
            let window = subagents::gantt_window(&rows, chrono::Utc::now());
            let label_width = (text_width.saturating_sub(2) / 3).max(1);
            let bar_width = text_width.saturating_sub(label_width + 1).max(1);
            for row in &rows {
                let (offset, length) =
                    window.map_or((0, 0), |(start, end)| row.gantt_span(start, end, bar_width));
                let mut bar = " ".repeat(offset);
                bar.push_str(&"█".repeat(length));
                lines.push(Line::styled(
                    format!("{} {}", truncate_width(&row.task, label_width), bar),
                    Style::default().fg(subagent_tone(row.status, p)),
                ));
            }
        } else {
            for (index, row) in rows.iter().enumerate() {
                let active = index == state.agents_selected;
                lines.push(Line::styled(
                    format!(
                        "{} {} {}{} · {} · {}",
                        if active { '▸' } else { ' ' },
                        row.status.glyph(),
                        truncate_width(&row.task, text_width.saturating_sub(16)),
                        if row.meta.is_empty() {
                            String::new()
                        } else {
                            format!(" [{}]", row.meta)
                        },
                        row.status.label(),
                        format_elapsed(std::time::Duration::from_secs(row.elapsed_secs)),
                    ),
                    Style::default().fg(if active {
                        p.colors.foreground
                    } else {
                        subagent_tone(row.status, p)
                    }),
                ));
            }
        }
        if let Some(id) = &state.agents_steering {
            lines.push(Line::styled(
                format!(
                    " steer {id}: {}▏",
                    truncate_width(&state.agents_steer_text, text_width.saturating_sub(14))
                ),
                Style::default().fg(p.colors.foreground),
            ));
        }
        let footer = if state.agents_steering.is_some() {
            " Enter send · Esc cancel".to_owned()
        } else {
            let history = state
                .agents_history_index
                .map(|index| format!(" · history {}/{}", index + 1, state.agents_history.len()))
                .unwrap_or_default();
            format!(
                " ↑↓ · Enter/t tail · d detail · e steer · s sort: {} · f filter: {} · [/] history{history} · g gantt · x/X kill · q close",
                state.agents_sort.label(),
                state.agents_filter.label()
            )
        };
        let list_height = usize::from(inner.height).saturating_sub(1);
        frame.render_widget(
            Paragraph::new(lines.into_iter().take(list_height).collect::<Vec<_>>()),
            Rect::new(inner.x, inner.y, inner.width, list_height as u16),
        );
        frame.render_widget(
            Line::styled(footer, Style::default().fg(p.colors.secondary)),
            Rect::new(inner.x, inner.y + list_height as u16, inner.width, 1),
        );
    }

    fn render_transcript(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        messages: Option<&[Message]>,
        state: &TuiState,
        model: &str,
        session: &str,
    ) {
        let width = usize::from(area.width.saturating_sub(1).max(1));
        let height = usize::from(area.height);
        if !self.native && self.intro_session != session {
            self.invalidate_history();
        }
        let first_new = self.settled.len();
        if let Some(messages) = messages.filter(|_| !self.native) {
            if messages.len() < self.message_count {
                self.invalidate_history();
            }
            let start = self.settled.len();
            let new = &messages[self.message_count..];
            let batch = transcript::Batch::new(new);
            let env = transcript::Env {
                p: &self.palette,
                width,
                previews: &self.previews,
                links: &self.links,
                tool_icons: self.tool_icons,
                show_reasoning: state.show_reasoning,
                hide_tools: state.hide_tools,
                running: false,
                outcomes: &state.tool_outcomes,
            };
            for (index, message) in new.iter().enumerate() {
                if message.role == MessageRole::User {
                    // One rule opens every user turn after the first (appLayout.tsx:214-218).
                    if self.user_turns > 0 {
                        self.settled.push(Line::default());
                        self.settled.push(Line::styled(
                            "───",
                            Style::default().fg(self.palette.border),
                        ));
                    }
                    self.user_turns += 1;
                }
                if self.timestamps
                    && matches!(message.role, MessageRole::User | MessageRole::Assistant)
                {
                    self.settled.push(Line::styled(
                        format!(" {}", clock_stamp()),
                        Style::default()
                            .fg(self.palette.colors.secondary)
                            .add_modifier(Modifier::DIM),
                    ));
                }
                push_lines(&mut self.settled, batch.lines(index, &env));
            }
            self.message_count = messages.len();
            if !self.live_printed.is_empty() {
                let turn = self
                    .settled
                    .split_off(start)
                    .into_iter()
                    .flat_map(|line| wrap(line, width, 2))
                    .collect();
                self.settled.extend(drop_printed(turn, &self.live_printed));
                self.live_printed.clear();
            }
            self.live_skip = 0;
        }
        for note in self.pending_notes.drain(..) {
            for text in note.lines() {
                self.settled.push(Line::styled(
                    format!(" {text}"),
                    Style::default().fg(self.palette.colors.error),
                ));
            }
        }
        if !self.intro_flushed
            && (self.width != width || self.intro_session != session || self.intro_model != model)
        {
            let intro = if self.native {
                Vec::new()
            } else {
                // The reference sizes the banner from the terminal columns minus
                // the composer gutters (`branding.tsx` via `appLayout.tsx:223`),
                // i.e. the transcript area width, not the message wrap width.
                self.introduction(model, session, usize::from(area.width))
            };
            self.intro = intro;
            self.intro_model = model.to_owned();
            self.intro_session = session.to_owned();
        }
        let resized = self.width != width;
        let first_new = if resized || self.rows.is_empty() {
            self.rows.clear();
            self.width = width;
            self.flushed_lines
        } else {
            first_new
        };
        for (i, line) in self.settled.iter().enumerate().skip(first_new) {
            if line.width() <= width {
                self.rows.push(Row::Whole(i));
            } else {
                self.rows.extend(
                    wrap(line.clone(), width, 2)
                        .into_iter()
                        .map(|row| Row::Wrapped(i, row)),
                );
            }
        }
        // After a resize the old scrollback offset no longer counts the same rows.
        let visible_end = height + if resized { 0 } else { self.live_skip };
        let live = self.live_lines(state, width, visible_end);
        if resized {
            self.live_skip = printed_rows(&live, &self.live_printed);
        }
        if self.inline {
            // What does not fit leaves for the scrollback, oldest first: the introduction,
            // whole settled lines, then finished rows of the running turn.
            while (if self.intro_flushed {
                0
            } else {
                self.intro.len()
            }) + self.rows.len()
                + live.len().saturating_sub(self.live_skip)
                > height
            {
                if !self.intro_flushed && !self.intro.is_empty() {
                    self.flush.append(&mut self.intro);
                    self.intro_flushed = true;
                } else if let Some(first) = self.rows.first().map(Row::settled) {
                    let count = self
                        .rows
                        .iter()
                        .take_while(|row| row.settled() == first)
                        .count();
                    for row in self.rows.drain(..count) {
                        self.flush.push(match row {
                            Row::Whole(i) => self.settled[i].clone(),
                            Row::Wrapped(_, line) => line,
                        });
                    }
                    self.flushed_lines = first + 1;
                } else if self.live_skip < live.stable {
                    self.print_live(&live, self.live_skip, state);
                    self.live_skip += 1;
                } else {
                    break;
                }
            }
        }
        let live = &live[self.live_skip.min(live.len())..];
        let total = self.intro.len() + self.rows.len() + live.len();
        self.tail_top = total.saturating_sub(height);
        let opening = self.message_count == 0 && live.is_empty() && self.top.is_none();
        let top = if opening {
            0
        } else {
            self.top.unwrap_or(self.tail_top).min(self.tail_top)
        };
        self.last_top = top;
        let rows: Vec<&Line<'static>> = self
            .intro
            .iter()
            .chain(self.rows.iter().map(|row| match row {
                Row::Whole(i) => &self.settled[*i],
                Row::Wrapped(_, line) => line,
            }))
            .chain(live)
            .collect();
        let doc_text: Vec<String> = rows.iter().map(|line| line_text(line)).collect();
        let selection = self.selection;
        self.section_hits.clear();
        for (y, line) in rows.iter().skip(top).take(height).enumerate() {
            let index = top + y;
            if self.section_lines.contains(&index) {
                self.section_hits
                    .push((index, Rect::new(area.x, area.y + y as u16, width as u16, 1)));
            }
            let line = match selection {
                Some(selection) if !selection.is_empty() => {
                    paint_selection(line, index, selection, self.palette.selection)
                }
                _ => (*line).clone(),
            };
            // A bar goes from the first to the last cell of the window, margins included.
            let target = if transcript::is_bar(&line) {
                Rect::new(frame.area().x, area.y + y as u16, frame.area().width, 1)
            } else {
                Rect::new(area.x, area.y + y as u16, width as u16, 1)
            };
            frame.render_widget(line, target);
        }
        self.doc_text = doc_text;
        self.transcript_area = Some(area);
        if total > height && !self.native && !self.inline {
            let mut scrollbar = ScrollbarState::new(self.tail_top + 1)
                .position(top)
                .viewport_content_length(height);
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .begin_symbol(None)
                    .end_symbol(None)
                    .track_style(Style::default().fg(self.palette.colors.secondary))
                    .thumb_style(Style::default().fg(self.palette.border)),
                area,
                &mut scrollbar,
            );
        }
    }

    fn introduction(&mut self, model: &str, session: &str, width: usize) -> Vec<Line<'static>> {
        let p = &self.palette;
        self.intro_width = width;
        self.section_lines.clear();
        let plan = banner_plan(width);
        if plan.mode == BannerMode::Hidden {
            return Vec::new();
        }
        let tones = [
            p.colors.primary,
            p.colors.accent,
            p.border,
            p.colors.secondary,
        ];
        let mut lines = Vec::new();
        match plan.mode {
            BannerMode::Hidden => {}
            BannerMode::Full => {
                lines.extend(
                    LOGO.iter()
                        .zip(LOGO_GRADIENT)
                        .map(|(&art, slot)| Line::styled(art, Style::default().fg(tones[slot]))),
                );
                lines.push(Line::styled(
                    format!("☤ {}", plan.tagline),
                    Style::default().fg(p.colors.secondary),
                ));
            }
            BannerMode::Compact => {
                // Reference CompactBanner (branding.tsx:83-104): three rules, not bold.
                let w = width.saturating_sub(4).max(28);
                let name = plan.name.unwrap_or_default();
                lines.push(Line::styled(
                    rule_in(name, w),
                    Style::default().fg(p.colors.primary),
                ));
                lines.push(Line::styled(
                    center_in(plan.tagline, w),
                    Style::default().fg(p.colors.secondary),
                ));
                lines.push(Line::styled(
                    "─".repeat(w),
                    Style::default().fg(p.colors.primary),
                ));
            }
            BannerMode::Text => {
                if let Some(name) = plan.name {
                    lines.push(Line::styled(
                        format!("☤ {name}"),
                        Style::default()
                            .fg(p.colors.primary)
                            .add_modifier(Modifier::BOLD),
                    ));
                }
                lines.push(Line::styled(
                    format!("☤ {}", plan.tagline),
                    Style::default().fg(p.colors.secondary),
                ));
            }
        }
        lines.push(Line::default());
        let details = [
            format!("{} v{}", startup_banner(), env!("CARGO_PKG_VERSION")),
            short_model(model),
            clean(&self.cwd),
            format!(
                "Session: {}",
                clean(&session.chars().take(8).collect::<String>())
            ),
        ];
        if width >= 90 {
            for (i, (art, tone)) in CADUCEUS.iter().zip(CADUCEUS_GRADIENT).enumerate() {
                let mut spans = vec![
                    Span::styled(*art, Style::default().fg(tones[tone])),
                    Span::raw("   "),
                ];
                if let Some(detail) = i.checked_sub(4).and_then(|index| details.get(index)) {
                    spans.push(Span::styled(
                        detail.clone(),
                        Style::default().fg(p.colors.accent),
                    ));
                }
                lines.push(Line::from(spans));
            }
        } else {
            lines.extend(
                details
                    .into_iter()
                    .skip(1)
                    .map(|detail| Line::styled(detail, Style::default().fg(p.colors.accent))),
            );
        }
        if !self.sections.is_empty() && width >= 46 {
            let count = |title: &str| {
                self.sections
                    .iter()
                    .find(|section| section.title == title)
                    .map_or(0, |section| section.rows.len())
            };
            lines.push(Line::styled(
                format!(
                    "{} tools · {} skills · {} MCP · /help for commands",
                    count("Available Tools"),
                    count("Skills"),
                    count("MCP Servers")
                ),
                Style::default().fg(p.colors.secondary),
            ));
            for section in &self.sections {
                let header = lines.len();
                lines.push(Line::from(vec![
                    Span::styled(
                        if section.open { "▾ " } else { "▸ " },
                        Style::default().fg(p.colors.accent),
                    ),
                    Span::styled(
                        section.title,
                        Style::default()
                            .fg(p.colors.foreground)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" ({})", section.rows.len()),
                        Style::default().fg(p.colors.secondary),
                    ),
                ]));
                self.section_lines.push(header);
                if !section.open {
                    continue;
                }
                let shown = section.rows.len().min(8);
                for row in &section.rows[..shown] {
                    lines.push(Line::styled(
                        format!("  {}", truncate_width(row, width.saturating_sub(4))),
                        Style::default().fg(p.colors.secondary),
                    ));
                }
                if section.rows.len() > shown {
                    lines.push(Line::styled(
                        format!("  …and {} more", section.rows.len() - shown),
                        Style::default()
                            .fg(p.colors.secondary)
                            .add_modifier(Modifier::DIM),
                    ));
                }
            }
        }
        lines.push(Line::default());
        lines
    }

    fn live_lines(&self, state: &TuiState, width: usize, visible_end: usize) -> Live {
        let p = &self.palette;
        let mut live = Live::default();
        let mut open = false;
        let mut block = None;
        let mut lines = Vec::new();
        if let Some(user) = &state.pending_input {
            lines.extend(user_lines(user, p));
        }
        live.push(&mut lines, width);
        live.stable = live.rows.len();
        let last_index = state.live.len().saturating_sub(1);
        for (index, segment) in state.live.iter().enumerate() {
            // Rows of this segment that no later event changes.
            let mut stable = usize::MAX;
            // The answer block is what follows the last tool call.
            match segment {
                LiveSegment::Tool(_) => block = None,
                _ => block = block.or(Some(live.rows.len())),
            }
            match segment {
                LiveSegment::Reasoning(reasoning)
                    if state.show_reasoning && index != last_index =>
                {
                    lines.extend(
                        transcript::reasoning_lines(reasoning, p)
                            .into_iter()
                            .flat_map(|line| wrap(line, width, 0)),
                    );
                }
                LiveSegment::Reasoning(reasoning) => {
                    let tokens = reasoning.chars().count().div_ceil(4);
                    let chevron = if state.show_reasoning { "▾" } else { "▸" };
                    lines.push(Line::from(vec![
                        Span::styled(format!("{chevron} "), Style::default().fg(p.colors.accent)),
                        Span::styled(
                            "Thinking",
                            Style::default()
                                .fg(p.colors.foreground)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("  ~{tokens} tokens"), Style::default().fg(p.status)),
                    ]));
                    if state.show_reasoning {
                        let tail = bounded_live_tail(
                            reasoning,
                            LIVE_RENDER_MAX_CHARS,
                            LIVE_RENDER_MAX_LINES,
                        );
                        let style = transcript::dim(p);
                        lines.extend(gutter("├─ ", body_lines(&tail, style), style));
                    }
                    if index == last_index {
                        stable = 0;
                    }
                }
                LiveSegment::Tool(_) if state.hide_tools => {}
                LiveSegment::Tool(tool) => {
                    if tool.section.is_none() {
                        stable = 0;
                    }
                    lines.extend(transcript::live_tool_lines(
                        tool,
                        state,
                        p,
                        width,
                        self.tool_icons,
                    ));
                }
                LiveSegment::Text(text) => {
                    // The text of the running turn is plain: it may still turn out to be the
                    // text before a tool call. The answer block (bars, header) is drawn when the
                    // turn settles, so nothing is drawn twice.
                    let mut stream = markdown(text, p, width, &self.previews, &self.links);
                    // Only a text that is the last segment is still being typed; after a
                    // tool or reasoning block the cursor would blink above stale text.
                    if index == last_index && state.processing && state.cursor_visible() {
                        if let Some(last) = stream.last_mut() {
                            last.spans
                                .push(Span::styled("▍", Style::default().fg(p.colors.accent)));
                        }
                    }
                    // The text starts at the first column, so a long line comes back to it.
                    lines.extend(stream.into_iter().flat_map(|line| wrap(line, width, 0)));
                    if index == last_index {
                        live.answer = block;
                        // Only the inline window moves rows out while they stream.
                        stable = 0;
                    }
                }
            }
            let before = live.rows.len();
            live.push(&mut lines, width);
            if !open {
                if self.inline && index == last_index && live.len() > visible_end {
                    if let LiveSegment::Text(text) = segment {
                        stable = markdown(
                            finished_prefix(text),
                            p,
                            width,
                            &self.previews,
                            &Links::default(),
                        )
                        .into_iter()
                        .flat_map(|line| wrap(line, width, 0))
                        .flat_map(|line| wrap(line, width, 2))
                        .count();
                    }
                }
                live.stable = before + stable.min(live.rows.len() - before);
                open = stable < live.rows.len() - before;
            }
        }
        live
    }

    /// Send row `index` of the running turn to the scrollback.
    fn print_live(&mut self, live: &Live, index: usize, state: &TuiState) {
        let mut frame = Vec::new();
        if self.live_printed.is_empty() && state.pending_input.is_some() {
            // The rows that open a settled user turn.
            frame.push(Line::default());
            if self.user_turns > 0 {
                frame.push(Line::styled(
                    "───",
                    Style::default().fg(self.palette.border),
                ));
                frame.push(Line::default());
            }
        }
        let headed = self
            .live_printed
            .iter()
            .any(|(line, own)| !own && transcript::is_bar(line));
        if !headed && live.answer.is_some_and(|start| index >= start) {
            frame.push(Line::default());
            frame.push(transcript::bar(&self.palette));
            frame.push(transcript::answer_header(&self.palette));
        }
        for line in frame {
            self.flush.push(line.clone());
            self.live_printed.push((line, false));
        }
        let line = live.rows[index].clone();
        self.flush.push(line.clone());
        self.live_printed.push((line, true));
    }

    fn render_menu(&self, frame: &mut Frame, area: Rect, state: &TuiState) {
        let p = &self.palette;
        let visible = usize::from(area.height);
        let selected = state.completion_index.unwrap_or(0);
        let top = (selected + 1).saturating_sub(visible);
        let end = (top + visible).min(state.completions.len());
        let label_width = state.completions[top..end]
            .iter()
            .map(|s| s.width())
            .max()
            .unwrap_or(0);
        for (i, suggestion) in state.completions[top..end].iter().enumerate() {
            let active = top + i == selected;
            let fg = if active {
                p.colors.foreground
            } else {
                p.colors.accent
            };
            let bg = if active { p.selected } else { p.surface };
            let spaces = " ".repeat(label_width.saturating_sub(suggestion.width()));
            let line = Line::from(vec![
                Span::styled(format!(" {} ", clean(suggestion)), Style::default().fg(fg)),
                Span::styled(
                    format!("{spaces}{}", help_for(suggestion).unwrap_or_default()),
                    Style::default().fg(p.colors.secondary),
                ),
            ])
            .style(Style::default().bg(bg));
            frame.render_widget(
                Paragraph::new(line).style(Style::default().bg(bg)),
                Rect::new(area.x, area.y + i as u16, area.width, 1),
            );
        }
    }
}

fn short_model(model: &str) -> String {
    clean(model.rsplit('/').next().unwrap_or(model))
}

/// Busy verbs in rotation order (`content/verbs.ts:8-24`).
const VERBS: [&str; 15] = [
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
    "analyzing",
    "computing",
    "synthesizing",
    "formulating",
    "brainstorming",
];

/// Longest verb plus the ellipsis, so the segment never jitters (`appChrome.tsx:31-32`).
const VERB_PAD_LEN: usize = 14;

/// The spinner ticks every 100 ms (`tui/runtime.rs` `SPINNER_INTERVAL`), verbs rotate every 2500 ms.
const VERB_ROTATE_TICKS: usize = 25;

/// Between the busy face and the status note.
const BUSY_NOTICE_SEPARATOR: &str = " · ";

/// A note cut shorter than this is left out; a stub like `LLM…` says nothing.
const NOTICE_MIN_WIDTH: usize = 8;

fn pad_verb(verb: &str) -> String {
    format!("{:width$}", format!("{verb}…"), width = VERB_PAD_LEN)
}

/// Busy indicator: braille frame, the rotating verb and the elapsed clock.
fn busy_face(state: &TuiState) -> String {
    let verb = VERBS[(state.spinner_frame / VERB_ROTATE_TICKS) % VERBS.len()];
    let elapsed = state
        .turn_started_at
        .map(|started| format!(" · {}", format_elapsed(started.elapsed())))
        .unwrap_or_default();
    format!("{} {}{elapsed}", state.spinner_char(), pad_verb(verb))
}

/// The reference `fmtDuration` (domain/messages.ts:130-137): `Ns`, `Nm Ns`,
/// `Nh Nm`.
fn format_elapsed(elapsed: std::time::Duration) -> String {
    let seconds = elapsed.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

/// Width breakpoints of the status bar (`statusBarSegments`, appChrome.tsx:355-370).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StatusBarSegments {
    bar: bool,
    bg: bool,
    cache_hit: bool,
    compact_ctx: bool,
    compressions: bool,
    duration: bool,
    latency: bool,
    subagents: bool,
    tps: bool,
    voice: bool,
}

fn status_bar_segments(cols: usize) -> StatusBarSegments {
    let w = cols.max(1);
    StatusBarSegments {
        compact_ctx: w < 72,
        bar: w >= 72,
        duration: w >= 76,
        compressions: w >= 80,
        voice: w >= 84,
        bg: w >= 88,
        subagents: w >= 92,
        cache_hit: w >= 96,
        latency: w >= 104,
        tps: w >= 110,
    }
}

fn format_cost(cost: f64) -> String {
    if cost >= 0.01 {
        format!("${cost:.2}")
    } else {
        format!("${cost:.4}")
    }
}

/// The compact-number formatter of the reference (`apps/shared/src/format.ts:7-25`).
fn compact_number(value: u64) -> String {
    let num = value as f64;
    if num <= 0.0 {
        return "0".to_owned();
    }
    let scaled = |v: f64, suffix: &str| {
        let text = format!("{v:.1}");
        let text = text.strip_suffix(".0").unwrap_or(&text);
        format!("{text}{suffix}")
    };
    if num >= 999_950.0 {
        return scaled(num / 1_000_000.0, "M");
    }
    if num >= 999.5 {
        return scaled(num / 1_000.0, "k");
    }
    format!("{}", num.round() as u64)
}

/// Todo dock: header with counters plus the parent-first tree, glyphs and
/// tones from the reference `todoPanel.tsx` / `todo.ts`.
/// Glyph tone of the agents dock (reference `subagentGlyph.ts`).
fn subagent_tone(status: SubagentStatus, p: &Palette) -> Color {
    match status {
        SubagentStatus::Running | SubagentStatus::Finalizing => p.colors.accent,
        SubagentStatus::Queued | SubagentStatus::Dispatched | SubagentStatus::Unknown => {
            p.colors.secondary
        }
        SubagentStatus::Completed => p.colors.success,
        SubagentStatus::Interrupted
        | SubagentStatus::Cancelled
        | SubagentStatus::Rejected
        | SubagentStatus::Timeout => p.colors.warning,
        SubagentStatus::Failed | SubagentStatus::Error => p.colors.error,
    }
}

/// Agents dock: header plus up to `dock_row_limit(rows)` child rows.
fn subagent_lines(state: &TuiState, p: &Palette, rows: u16) -> Vec<Line<'static>> {
    let live = state
        .subagents
        .iter()
        .filter(|row| row.status.live())
        .count();
    let limit = subagents::dock_row_limit(rows);
    let mut header = vec![
        Span::styled("▾ ", Style::default().fg(p.colors.accent)),
        Span::styled(
            format!("{live} live agents"),
            Style::default()
                .fg(p.colors.foreground)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if state.subagents.len() > limit {
        header.push(Span::styled(
            format!(" · +{} more", state.subagents.len() - limit),
            Style::default().fg(p.colors.secondary),
        ));
    }
    header.push(Span::styled(
        " · Ctrl+T expand · Ctrl+R collapse",
        Style::default().fg(p.colors.secondary),
    ));
    let mut lines = vec![Line::from(header)];
    for row in state.subagents.iter().take(limit) {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", row.status.glyph()),
                Style::default().fg(subagent_tone(row.status, p)),
            ),
            Span::styled(
                truncate_width(&row.task, 60),
                Style::default().fg(p.colors.foreground),
            ),
            Span::styled(
                format!(
                    " {}",
                    format_elapsed(std::time::Duration::from_secs(row.elapsed_secs))
                ),
                Style::default().fg(p.colors.secondary),
            ),
        ]));
    }
    lines
}

fn todo_lines(
    snapshot: &TodoSnapshot,
    p: &Palette,
    collapsed: bool,
    t: &Translator,
) -> Vec<Line<'static>> {
    if snapshot.items.is_empty() {
        return Vec::new();
    }
    let pending = snapshot
        .items
        .iter()
        .filter(|item| item.status != "completed" && item.status != "cancelled")
        .count();
    let mut header = vec![
        Span::styled(
            if collapsed { "▸ " } else { "▾ " },
            Style::default().fg(p.colors.accent),
        ),
        Span::styled(
            t.text("chatBits.todo.title", &[]),
            Style::default()
                .fg(p.colors.foreground)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" ({}/{})", snapshot.done, snapshot.total),
            Style::default().fg(p.status).add_modifier(Modifier::DIM),
        ),
    ];
    if pending > 0 {
        let key = if pending == 1 {
            "chatBits.todo.incompleteOne"
        } else {
            "chatBits.todo.incompleteOther"
        };
        header.push(Span::styled(
            t.text(key, &[&pending.to_string()]),
            Style::default()
                .fg(p.colors.secondary)
                .add_modifier(Modifier::DIM),
        ));
    }
    let mut lines = vec![Line::from(header)];
    if collapsed {
        return lines;
    }
    for (item, depth) in todo_tree(&snapshot.items) {
        let (glyph, tone) = match item.status.as_str() {
            "completed" => ("[x]", "dim"),
            "cancelled" => ("[-]", "dim"),
            "in_progress" => ("[>]", "active"),
            _ => ("[ ]", "body"),
        };
        let color = match tone {
            "active" => p.colors.foreground,
            "body" => p.status,
            _ => p.colors.secondary,
        };
        let mut style = Style::default().fg(color);
        if tone == "dim" {
            style = style.add_modifier(Modifier::DIM);
        }
        lines.push(Line::styled(
            format!(
                "{}{glyph} {}",
                "  ".repeat(2 + depth.min(4) * 2),
                clean(&item.text)
            ),
            style,
        ));
    }
    lines
}

/// DFS order of a (possibly nested) todo list: parents before children.
/// Dangling or cyclic parents degrade to depth 0 (reference `todoTree`).
fn todo_tree(items: &[TodoSnapshotItem]) -> Vec<(&TodoSnapshotItem, usize)> {
    use std::collections::{HashMap, HashSet};
    let ids: HashSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
    let mut children: HashMap<&str, Vec<&TodoSnapshotItem>> = HashMap::new();
    let mut roots = Vec::new();
    for item in items {
        match item.parent.as_deref() {
            Some(parent) if parent != item.id && ids.contains(parent) => {
                children.entry(parent).or_default().push(item);
            }
            _ => roots.push(item),
        }
    }
    fn walk<'a>(
        item: &'a TodoSnapshotItem,
        depth: usize,
        children: &HashMap<&str, Vec<&'a TodoSnapshotItem>>,
        seen: &mut HashSet<&'a str>,
        out: &mut Vec<(&'a TodoSnapshotItem, usize)>,
    ) {
        if !seen.insert(item.id.as_str()) {
            return;
        }
        out.push((item, depth));
        for kid in children.get(item.id.as_str()).into_iter().flatten() {
            walk(kid, depth + 1, children, seen, out);
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        walk(root, 0, &children, &mut seen, &mut out);
    }
    // Cycle members never reach a root: append them flat so nothing is lost.
    for item in items {
        if seen.insert(item.id.as_str()) {
            out.push((item, 0));
        }
    }
    out
}

/// Clip to a display width, keeping grapheme and wide-cell boundaries.
fn truncate_width(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let size = grapheme.width();
        if used + size > max {
            break;
        }
        out.push_str(grapheme);
        used += size;
    }
    out
}

fn ellipsize(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut cut = truncate_width(text, max - 1);
    cut.push('…');
    cut
}

/// Reference `centerIn` (branding.tsx:67-73): clip, then center by display width.
fn center_in(text: &str, width: usize) -> String {
    let fitted = ellipsize(text, width);
    let slack = width.saturating_sub(fitted.width());
    let left = slack / 2;
    format!("{}{}{}", " ".repeat(left), fitted, " ".repeat(slack - left))
}

/// Reference `ruleIn` (branding.tsx:75-81): `─…─ label ─…─`.
fn rule_in(label: &str, width: usize) -> String {
    let fitted = ellipsize(label, width.saturating_sub(4).max(1));
    let slack = width.saturating_sub(fitted.width() + 2);
    let left = slack / 2;
    format!(
        "{} {} {}",
        "─".repeat(left),
        fitted,
        "─".repeat(slack - left)
    )
}

fn clean(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\t' => safe.push_str("    "),
            ch if !ch.is_control() => safe.push(ch),
            _ => {}
        }
    }
    safe
}

/// Plain text of a rendered line, styles dropped.
fn line_text(line: &Line<'static>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// The text of a line between two display columns (`to` exclusive).
fn slice_cells(text: &str, from: usize, to: Option<usize>) -> String {
    let mut out = String::new();
    let mut cell = 0;
    for grapheme in text.graphemes(true) {
        let width = grapheme.width();
        if cell >= from && to.is_none_or(|end| cell < end) {
            out.push_str(grapheme);
        }
        cell += width;
    }
    out
}

/// Repaint the cells of `line` that fall inside the selection.
fn paint_selection(
    line: &Line<'static>,
    index: usize,
    selection: Selection,
    background: Color,
) -> Line<'static> {
    let (start, end) = selection.ordered();
    if index < start.line || index > end.line {
        return line.clone();
    }
    let from = if index == start.line { start.col } else { 0 };
    let to = if index == end.line {
        end.col + 1
    } else {
        usize::MAX
    };
    let mut spans = Vec::with_capacity(line.spans.len());
    let mut cell = 0;
    for span in &line.spans {
        let mut current: Option<(Style, String)> = None;
        for grapheme in span.content.graphemes(true) {
            let width = grapheme.width();
            let style = if width > 0 && cell >= from && cell < to {
                span.style.patch(Style::default().bg(background))
            } else {
                span.style
            };
            match current.as_mut() {
                Some((current_style, text)) if *current_style == style => {
                    text.push_str(grapheme);
                }
                Some(_) => {
                    if let Some((style, text)) = current.take() {
                        spans.push(Span::styled(text, style));
                    }
                    current = Some((style, grapheme.to_string()));
                }
                None => current = Some((style, grapheme.to_string())),
            }
            cell += width;
        }
        if let Some((style, text)) = current.take() {
            spans.push(Span::styled(text, style));
        }
    }
    Line {
        spans,
        ..line.clone()
    }
}

fn body_lines(text: &str, style: Style) -> Vec<Line<'static>> {
    text.lines()
        .map(|line| Line::styled(clean(line), style))
        .collect()
}

/// Add the rows of a message. An answer opens with a blank row; right after another blank row
/// it takes none, so a user message and its answer are not three rows apart.
fn push_lines(out: &mut Vec<Line<'static>>, mut lines: Vec<Line<'static>>) {
    let blank = |line: &Line<'static>| line.width() == 0;
    if lines.first().is_some_and(blank) && out.last().is_some_and(blank) {
        lines.remove(0);
    }
    out.extend(lines);
}

fn gutter(symbol: &'static str, mut lines: Vec<Line<'static>>, style: Style) -> Vec<Line<'static>> {
    let indent = " ".repeat(symbol.width());
    for (i, line) in lines.iter_mut().enumerate() {
        let marker = if i == 0 {
            Span::styled(symbol, style)
        } else {
            Span::raw(indent.clone())
        };
        line.spans.insert(0, marker);
    }
    lines
}

/// Reference limits of the live reasoning tail (`LIVE_RENDER_MAX_CHARS`,
/// `LIVE_RENDER_MAX_LINES` in `config/limits.ts`).
const LIVE_RENDER_MAX_CHARS: usize = 16_000;
const LIVE_RENDER_MAX_LINES: usize = 240;

/// Collapse whitespace so a preview fits on one row.
/// Local `[HH:MM]` for the timestamp rows (reference `fmtMsgTimestamp`).
fn clock_stamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as libc::time_t);
    // SAFETY: localtime_r fills the given tm and does not allocate.
    let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
    let filled = unsafe { !libc::localtime_r(&now, &mut tm).is_null() };
    if filled {
        format!("[{:02}:{:02}]", tm.tm_hour, tm.tm_min)
    } else {
        String::new()
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max).collect();
    cut.push('…');
    cut
}

/// The end of a long live text: at most `max_lines` lines and `max_chars`
/// characters, cut at a line break when one is near, behind a row that says how
/// much was left out (`boundedLiveRenderText`, `lib/text.ts:107-154`).
fn bounded_live_tail(text: &str, max_chars: usize, max_lines: usize) -> String {
    let total_chars = text.chars().count();
    if total_chars <= max_chars && text.split('\n').take(max_lines + 1).count() <= max_lines {
        return text.to_owned();
    }
    // Start of the last `max_lines` lines.
    let mut start = 0;
    let mut end = text.len();
    for _ in 0..max_lines {
        if end == 0 {
            break;
        }
        match text[..end].rfind('\n') {
            Some(found) => {
                end = found;
                start = found + 1;
            }
            None => {
                start = 0;
                break;
            }
        }
    }
    let line_start = start;
    let char_start = text
        .char_indices()
        .nth(total_chars.saturating_sub(max_chars))
        .map_or(text.len(), |(byte, _)| byte);
    start = line_start.max(char_start);
    if start > line_start {
        if let Some(found) = text[start..].find('\n') {
            let next_break = start + found;
            if next_break + 1 < text.len() {
                start = next_break + 1;
            }
        }
    }
    let tail = text[start..].trim_start();
    let omitted_lines = text[..start].matches('\n').count();
    let omitted_chars = total_chars - tail.chars().count();
    let label = if omitted_lines > 0 {
        format!(
            "[showing live tail; omitted {} lines / {} chars]",
            compact_number(omitted_lines as u64),
            compact_number(omitted_chars as u64)
        )
    } else {
        format!(
            "[showing live tail; omitted {} chars]",
            compact_number(omitted_chars as u64)
        )
    };
    format!("{label}\n{tail}")
}

/// The text of a user message. A report about finished sub-agents is written for the model:
/// the chat shows one row for each of them.
fn user_lines(content: &str, p: &Palette) -> Vec<Line<'static>> {
    let finished = crate::gateway_runtime::finished_tasks(content);
    if finished.is_empty() {
        return gutter(
            "❯ ",
            body_lines(content, p.styles.user_input),
            p.styles.user_input,
        );
    }
    let label = crate::i18n::active_text("libText.messages.backgroundAgentWorkFinished", &[]);
    finished
        .into_iter()
        .map(|task| {
            Line::styled(
                format!("▸ {label}: {}", clean(task)),
                p.styles.system_message,
            )
        })
        .collect()
}

/// The rows of a user or system message. The rows of the answer and its tool calls come from
/// `transcript`, which knows the messages around them.
fn plain_lines(message: &Message, p: &Palette) -> Vec<Line<'static>> {
    let content = message.content.as_deref().unwrap_or_default();
    match message.role {
        MessageRole::User => {
            let mut lines = vec![Line::default()];
            lines.extend(user_lines(content, p));
            lines.push(Line::default());
            lines
        }
        MessageRole::Assistant | MessageRole::Tool => Vec::new(),
        MessageRole::System if content.chars().count() > 400 || content.lines().count() > 6 => {
            let preview = content
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(120)
                .collect::<String>();
            vec![Line::styled(
                format!("▸ {} — {} chars", clean(&preview), content.chars().count()),
                p.styles.system_message,
            )]
        }
        MessageRole::System => gutter(
            "· ",
            body_lines(content, p.styles.system_message),
            p.styles.system_message,
        ),
    }
}

fn markdown(
    text: &str,
    p: &Palette,
    cols: usize,
    previews: &super::images::Previewer,
    links: &Links,
) -> Vec<Line<'static>> {
    // `clean` drops control characters, newlines included: clean each line, then rejoin.
    let text = text.lines().map(clean).collect::<Vec<_>>().join("\n");
    let body = p.styles.assistant_response;
    let mut lines = Vec::new();
    for block in markdown::parse(&text) {
        match block {
            Block::Heading { level, content } => {
                let style = if level <= 2 {
                    Style::default().fg(p.colors.primary)
                } else {
                    Style::default().fg(p.colors.accent)
                }
                .add_modifier(Modifier::BOLD);
                lines.push(Line::from(inline_spans(&content, p, style, links)));
            }
            Block::Paragraph(content) => {
                let image = content
                    .first()
                    .filter(|inline| inline.kind == InlineKind::Image)
                    .and_then(|inline| inline.url.as_deref());
                match image.and_then(|url| previews.preview(std::path::Path::new(url), cols)) {
                    Some(preview) => lines.extend(preview),
                    None => lines.push(Line::from(inline_spans(&content, p, body, links))),
                }
            }
            Block::ListItem {
                marker,
                depth,
                content,
            } => {
                let mut spans = vec![Span::styled(
                    format!("{}{} ", "  ".repeat(depth), marker),
                    Style::default().fg(p.colors.accent),
                )];
                spans.extend(inline_spans(&content, p, body, links));
                lines.push(Line::from(spans));
            }
            Block::Quote { depth, content } => {
                let muted = Style::default().fg(p.colors.secondary);
                let mut spans = vec![Span::styled(format!("{}│ ", "  ".repeat(depth)), muted)];
                spans.extend(inline_spans(&content, p, muted, links));
                lines.push(Line::from(spans));
            }
            Block::Rule => lines.push(Line::styled(
                "─".repeat(36),
                Style::default().fg(p.colors.secondary),
            )),
            Block::Code { lang, lines: code } => {
                // Reference markdown.tsx:807: a diff fence has no `─ lang` label.
                if lang != "diff" {
                    lines.push(Line::styled(
                        if lang.is_empty() {
                            "─".to_owned()
                        } else {
                            format!("─ {lang}")
                        },
                        Style::default().fg(p.border),
                    ));
                }
                lines.extend(code_lines(&lang, &code, p));
            }
            Block::Math { lines: math } => {
                lines.extend(math.into_iter().map(|line| Line::styled(line, body)));
            }
            Block::Table { rows } => lines.extend(table_lines(&rows, p, body, cols, links)),
            Block::Blank => lines.push(Line::default()),
        }
    }
    lines
}

fn inline_spans(inlines: &[Inline], p: &Palette, base: Style, links: &Links) -> Vec<Span<'static>> {
    inlines
        .iter()
        .map(|inline| {
            let style = match inline.kind {
                InlineKind::Plain => base,
                InlineKind::Bold => base.add_modifier(Modifier::BOLD),
                InlineKind::Italic => base.add_modifier(Modifier::ITALIC),
                InlineKind::Code => base.fg(p.colors.accent),
                InlineKind::Strike => base.add_modifier(Modifier::CROSSED_OUT),
                InlineKind::Highlight => base.bg(p.diff_added).fg(p.diff_added_word),
                InlineKind::Link => {
                    if let Some(url) = inline.url.as_deref().filter(|url| !url.is_empty()) {
                        if !inline.text.is_empty() {
                            let mut recorded = links.borrow_mut();
                            if !recorded
                                .iter()
                                .any(|(text, target)| text == &inline.text && target == url)
                            {
                                recorded.push((inline.text.clone(), url.to_owned()));
                            }
                        }
                    }
                    base.fg(p.shell).add_modifier(Modifier::UNDERLINED)
                }
                InlineKind::Image => base.fg(p.shell),
                InlineKind::Math => base.fg(p.colors.accent),
            };
            Span::styled(inline.text.clone(), style)
        })
        .collect()
}

fn code_lines(lang: &str, code: &[String], p: &Palette) -> Vec<Line<'static>> {
    code.iter()
        .map(|line| {
            if lang == "diff" {
                // Reference markdown.tsx:826-835: whole-line wash, a stronger
                // word color, muted hunk headers and dimmed context lines.
                let style = match line.as_bytes().first() {
                    Some(b'+') => Style::default().fg(p.diff_added_word).bg(p.diff_added),
                    Some(b'-') => Style::default().fg(p.diff_removed_word).bg(p.diff_removed),
                    Some(b'@') => Style::default().fg(p.colors.secondary),
                    Some(b' ') => p.styles.assistant_response.add_modifier(Modifier::DIM),
                    _ => p.styles.assistant_response,
                };
                return Line::styled(line.clone(), style);
            }
            if !syntax::is_highlightable(lang) {
                return Line::styled(line.clone(), p.styles.assistant_response);
            }
            Line::from(
                syntax::highlight(lang, line)
                    .into_iter()
                    .map(|span| {
                        let style = match span.kind {
                            TokenKind::String => Style::default().fg(p.colors.accent),
                            TokenKind::Number => Style::default().fg(p.colors.foreground),
                            TokenKind::Keyword => Style::default().fg(p.border),
                            TokenKind::Comment => Style::default().fg(p.colors.secondary),
                            TokenKind::Plain => p.styles.assistant_response,
                        };
                        Span::styled(span.text, style)
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

fn table_lines(
    rows: &[Vec<String>],
    p: &Palette,
    base: Style,
    cols: usize,
    links: &Links,
) -> Vec<Line<'static>> {
    let cells: Vec<Vec<Vec<Inline>>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| markdown::parse_inline(cell))
                .collect()
        })
        .collect();
    let columns = cells.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            cells
                .iter()
                .map(|row| {
                    row.get(column)
                        .map_or(0, |cell| markdown::render_inline_text(cell).width())
                })
                .max()
                .unwrap_or(0)
        })
        .collect();
    let fits = columns > 0 && widths.iter().sum::<usize>() + 3 * (columns - 1) <= cols;
    cells
        .iter()
        .map(|row| {
            let mut spans = Vec::new();
            for (column, width) in widths.iter().enumerate() {
                let Some(cell) = row.get(column) else {
                    break;
                };
                if column > 0 {
                    spans.push(Span::styled(" │ ", Style::default().fg(p.border)));
                }
                let cell_width = markdown::render_inline_text(cell).width();
                spans.extend(inline_spans(cell, p, base, links));
                if fits && column + 1 < columns && *width > cell_width {
                    spans.push(Span::raw(" ".repeat(width - cell_width)));
                }
            }
            Line::from(spans)
        })
        .collect()
}

fn append(spans: &mut Vec<Span<'static>>, content: &str, style: Style) {
    if let Some(last) = spans.last_mut().filter(|span| span.style == style) {
        last.content.to_mut().push_str(content);
    } else {
        spans.push(Span::styled(content.to_owned(), style));
    }
}

fn wrap(line: Line<'static>, width: usize, indent: usize) -> Vec<Line<'static>> {
    // A bar is wider than any window on purpose; drawing clips it.
    if line.width() <= width || transcript::is_bar(&line) {
        return vec![line];
    }
    let indent = indent.min(width.saturating_sub(2));
    let mut rows = Vec::new();
    let mut spans = Vec::new();
    let mut cells = 0;
    let next_row = |rows: &mut Vec<_>, spans: &mut Vec<_>| {
        rows.push(Line::from(std::mem::take(spans)));
        if indent > 0 {
            spans.push(Span::raw(" ".repeat(indent)));
        }
    };
    for span in line.spans {
        for word in span.content.split_word_bounds() {
            let word_width = word.width();
            if cells + word_width > width
                && word_width <= width - indent
                && cells > indent
                && !word.trim().is_empty()
            {
                next_row(&mut rows, &mut spans);
                cells = indent;
            }
            for glyph in word.graphemes(true) {
                let size = glyph.width();
                if cells + size > width && cells > indent {
                    next_row(&mut rows, &mut spans);
                    cells = indent;
                }
                if size <= width - cells {
                    append(&mut spans, glyph, span.style);
                    cells += size;
                }
            }
        }
    }
    rows.push(Line::from(spans));
    // Every row keeps the style of the whole line: a long thought stays dim.
    for row in &mut rows {
        row.style = line.style;
    }
    rows
}

#[cfg(test)]
mod wrap_tests {
    use super::*;

    #[test]
    fn page_keys_in_inline_mode_point_to_the_terminal_history() {
        let mut view = View::new(&crate::theme::Theme::default_theme());
        assert_eq!(view.page(true, 24), None);
        view.set_inline();
        assert!(view
            .page(true, 24)
            .is_some_and(|hint| hint.contains("terminal")));
    }

    #[test]
    fn a_wrapped_line_keeps_its_style() {
        let style = Style::default().add_modifier(Modifier::DIM);
        let rows = wrap(Line::styled("a long thought of the model", style), 10, 0);
        assert!(rows.len() > 1);
        assert!(rows.iter().all(|row| row.style == style), "{rows:?}");
    }
}

fn composer(
    state: &TuiState,
    width: usize,
    p: &Palette,
    t: &Translator,
) -> (Vec<Line<'static>>, usize, usize) {
    let mut lines = Vec::new();
    let mut spans = vec![Span::styled(
        "❯ ",
        Style::default().fg(p.prompt).add_modifier(Modifier::BOLD),
    )];
    let mut col = 0;
    let mut cursor = None;
    let range = state.selected_range();
    let next_line = |lines: &mut Vec<_>, spans: &mut Vec<_>| {
        lines.push(Line::from(std::mem::replace(spans, vec![Span::raw("  ")])));
    };
    for (byte, glyph) in state.input.grapheme_indices(true) {
        let text = clean(glyph);
        let cells = text.width();
        let newline = matches!(glyph, "\n" | "\r\n");
        if !newline && col + cells > width {
            next_line(&mut lines, &mut spans);
            col = 0;
        }
        if byte == state.cursor_position {
            cursor = Some((lines.len(), col));
        }
        if newline {
            next_line(&mut lines, &mut spans);
            col = 0;
        } else if cells <= width {
            let mut style = p.styles.assistant_response;
            if range.as_ref().is_some_and(|range| range.contains(&byte)) {
                style = style.bg(p.selection);
            }
            append(&mut spans, &text, style);
            col += cells;
        }
    }
    if cursor.is_none() && col >= width {
        next_line(&mut lines, &mut spans);
        col = 0;
    }
    if state.input.is_empty() {
        let placeholder = if state.history_search_active {
            // Technical mode label, not in the reference catalogs.
            "(reverse-i-search)".to_owned()
        } else if state.processing && !state.queued_inputs.is_empty() {
            // Beats the interrupt hint: the arrow up edits what waits.
            t.text("composer.editQueuedHint", &[])
        } else if state.processing {
            t.text("composer.interruptHint", &[])
        } else {
            // The reference rotates a placeholder pool; one key of it is wired.
            t.text("composer.placeholders.ask", &[])
        };
        spans.push(Span::styled(
            placeholder,
            Style::default().fg(p.colors.secondary),
        ));
    }
    lines.push(Line::from(spans));
    let (row, col) = cursor.unwrap_or((lines.len() - 1, col));
    (lines, row, col)
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    fn previewer() -> crate::tui::images::Previewer {
        crate::tui::images::Previewer::new(crate::tui::images::Graphics::HalfBlock)
    }

    fn links() -> Links {
        Links::default()
    }

    #[test]
    fn drawn_links_are_recorded_for_the_runtime() {
        let mut view = View::new(&Theme::default_theme());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = TuiState::default();
        let messages = [Message::assistant("read [docs](https://example.com/x)")];
        terminal
            .draw(|frame| {
                view.render(
                    frame,
                    &mut state,
                    Some(&messages),
                    "test-model",
                    "session-a",
                    None,
                )
            })
            .unwrap();
        assert_eq!(
            view.take_links(),
            vec![("docs".to_string(), "https://example.com/x".to_string())]
        );
        assert!(view.take_links().is_empty());
    }

    #[test]
    fn renders_gold_branding_and_keeps_settled_history_during_streaming() {
        let mut view = View::new(&Theme::default_theme());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = TuiState::default();
        let messages = [Message::user("settled 日本語")];
        terminal
            .draw(|f| {
                view.render(
                    f,
                    &mut state,
                    Some(&messages),
                    "test-model",
                    "session-a",
                    None,
                )
            })
            .unwrap();
        state.push_text("partial answer");
        let frame = terminal
            .draw(|f| {
                view.render(
                    f,
                    &mut state,
                    None,
                    "test-model",
                    "session-a",
                    Some(&crate::goal::GoalRow {
                        status: crate::goal::Status::Active,
                        turns: 0,
                        limit: 2,
                        objective: "test".into(),
                        notice: None,
                    }),
                )
            })
            .unwrap();
        let screen = frame
            .buffer
            .content
            .chunks(80)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains(startup_banner()));
        assert!(screen.contains("settled"));
        assert!(screen.contains("partial answer"));
        assert!(screen.contains("⊙ Goal (0/2 turns): test"));
        assert_eq!(view.settled.len(), 3);
    }

    #[test]
    fn inline_flushes_old_lines_in_order_without_repeats() {
        let mut view = View::new(&Theme::default_theme());
        view.set_inline();
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let mut state = TuiState::default();
        let messages: Vec<Message> = (0..40)
            .map(|i| Message::assistant(format!("answer-{i:02}")))
            .collect();
        let mut flushed = Vec::new();
        let mut screen = String::new();
        for _ in 0..3 {
            let frame = terminal
                .draw(|f| {
                    view.render(
                        f,
                        &mut state,
                        Some(&messages),
                        "test-model",
                        "session-a",
                        None,
                    )
                })
                .unwrap();
            screen = frame
                .buffer
                .content
                .chunks(100)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            flushed.extend(view.take_flush().iter().map(line_text));
        }
        let text = flushed.join("\n");
        assert!(text.contains(startup_banner()), "intro goes first");
        let first = text.find("answer-00").expect("first message flushed");
        let later = text.find("answer-10").expect("later message flushed");
        assert!(first < later, "oldest line first");
        assert_eq!(text.matches("answer-00").count(), 1, "no repeats");
        assert!(!text.contains("answer-39"), "newest stays in the window");
        assert!(screen.contains("answer-39"));
        assert!(!screen.contains("answer-00"));
    }

    #[test]
    fn inline_skips_prefix_layout_until_scroll() {
        let mut view = View::new(&Theme::default_theme());
        view.set_inline();
        let mut state = TuiState::default();
        state.push_text("первая\nвторая\nтретья");
        let fits = view.live_lines(&state, 80, 3);
        let scrolls = view.live_lines(&state, 80, 2);
        assert_eq!(fits.rows, scrolls.rows);
        assert_eq!(fits.stable, 0);
        assert_eq!(scrolls.stable, 1);
    }

    #[test]
    #[ignore = "release timing replay"]
    fn replay_inline_markdown() {
        let mut view = View::new(&Theme::default_theme());
        view.set_inline();
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let mut state = TuiState {
            processing: true,
            ..TuiState::default()
        };
        let mut times = Vec::new();
        let text = "1. Use `Vec` to store items and iterate safely.\n".repeat(322);
        let count = text.chars().count();
        let mut chars = text.chars();
        let mut printed = 0;
        for i in 0..3970 {
            let size = (i + 1) * count / 3970 - i * count / 3970;
            let part: String = chars.by_ref().take(size).collect();
            let start = std::time::Instant::now();
            state.push_text(&part);
            terminal
                .draw(|f| view.render(f, &mut state, None, "test-model", "s", None))
                .unwrap();
            for line in view.take_flush() {
                printed += usize::from(line_text(&line).contains("iterate safely"));
            }
            times.push(start.elapsed().as_nanos());
        }
        assert_eq!(printed, view.live_skip);
        assert!(printed > 0);
        times.sort_unstable();
        eprintln!(
            "frames={} ns={} p50={} p95={}",
            times.len(),
            times.iter().sum::<u128>(),
            times[times.len() / 2],
            times[times.len() * 95 / 100]
        );
    }

    #[test]
    fn inline_running_turn_prints_each_row_once() {
        let mut view = View::new(&Theme::default_theme());
        view.set_inline();
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        let mut state = TuiState {
            pending_input: Some("ping".into()),
            processing: true,
            ..TuiState::default()
        };
        let answer: String = (0..40).map(|n| format!("LINE-{n:02}\n")).collect();
        state.push_text(&answer);
        let mut printed = String::new();
        let mut messages: Option<&[Message]> = None;
        let settled = [Message::user("ping"), Message::assistant(answer.clone())];
        for pass in 0..4 {
            if pass == 2 {
                state.pending_input = None;
                state.live.clear();
                state.processing = false;
                messages = Some(&settled);
            }
            terminal
                .draw(|f| view.render(f, &mut state, messages, "test-model", "s", None))
                .unwrap();
            for line in view.take_flush() {
                printed.push_str(&line_text(&line));
                printed.push('\n');
            }
        }
        for line in view.take_remaining() {
            printed.push_str(&line_text(&line));
            printed.push('\n');
        }
        for wanted in ["LINE-00", "LINE-20", "LINE-39", "❯ ping", "☤ Hermes"] {
            assert_eq!(printed.matches(wanted).count(), 1, "{wanted}:\n{printed}");
        }
    }

    #[test]
    fn inline_new_session_warns_and_does_not_reprint_flushed_lines() {
        let mut view = View::new(&Theme::default_theme());
        view.set_inline();
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let mut state = TuiState::default();
        let old: Vec<Message> = (0..40)
            .map(|i| Message::assistant(format!("answer-{i:02}")))
            .collect();
        let mut draw = |view: &mut View, messages: &[Message]| {
            terminal
                .draw(|f| {
                    view.render(
                        f,
                        &mut state,
                        Some(messages),
                        "test-model",
                        "session-a",
                        None,
                    )
                })
                .unwrap();
            view.take_flush()
                .iter()
                .map(line_text)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let first = draw(&mut view, &old);
        assert!(first.contains("answer-00"));
        view.invalidate_history();
        let fresh = [Message::assistant("fresh-reply")];
        let after = draw(&mut view, &fresh);
        let again = draw(&mut view, &fresh);
        let rest: String = view.take_remaining().iter().map(line_text).collect();
        let all = format!("{after}\n{again}\n{rest}");
        assert!(all.contains("history changed"), "no warning: {all}");
        assert!(!all.contains("answer-00"), "old lines printed twice: {all}");
    }

    #[test]
    fn note_settles_after_the_messages_in_the_history() {
        let mut view = View::new(&Theme::default_theme());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = TuiState::default();
        let messages = [Message::user("hello there")];
        view.note("LLM API error: HTTP 429");
        let frame = terminal
            .draw(|f| {
                view.render(
                    f,
                    &mut state,
                    Some(&messages),
                    "test-model",
                    "session-a",
                    None,
                )
            })
            .unwrap();
        let screen = frame
            .buffer
            .content
            .chunks(80)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        let user = screen.find("hello there").expect("user message drawn");
        let note = screen.find("HTTP 429").expect("note drawn");
        assert!(user < note, "note comes after the messages");
    }

    #[test]
    fn queued_messages_render_with_header_and_edit_hint() {
        let mut view = View::new(&Theme::default_theme());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = TuiState::default();
        state.queued_inputs.push_back("first".into());
        state.queued_inputs.push_back("second".into());
        state.queue_edit_index = Some(1);
        let frame = terminal
            .draw(|f| view.render(f, &mut state, None, "test-model", "session-a", None))
            .unwrap();
        let screen = frame
            .buffer
            .content
            .chunks(80)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("queued (2)"));
        assert!(screen.contains("editing 2"));
        assert!(screen.contains("▸ 2. second"));
    }

    fn draw_screen(state: &mut TuiState, language: &str) -> String {
        let mut view = View::new(&Theme::default_theme());
        view.set_language(language);
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let frame = terminal
            .draw(|f| view.render(f, state, None, "test-model", "session-a", None))
            .unwrap();
        frame
            .buffer
            .content
            .chunks(100)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn an_empty_draft_with_a_queue_asks_to_edit_it_during_a_turn() {
        let mut state = TuiState::default();
        state.processing = true;
        // No queue: the interrupt hint stays.
        let screen = draw_screen(&mut state, "en");
        assert!(screen.contains("Ctrl+C to interrupt"), "{screen}");
        assert!(!screen.contains("Press up to edit queued messages"));
        // A queue: the edit hint wins over the interrupt hint.
        state.queued_inputs.push_back("first".into());
        let screen = draw_screen(&mut state, "en");
        assert!(
            screen.contains("Press up to edit queued messages"),
            "{screen}"
        );
        assert!(!screen.contains("Ctrl+C to interrupt"));
        let screen = draw_screen(&mut state, "ru");
        assert!(
            screen.contains("↑ — изменить сообщения в очереди"),
            "{screen}"
        );
        // A typed draft hides the placeholder.
        state.input = "typed".into();
        state.cursor_position = 5;
        let screen = draw_screen(&mut state, "en");
        assert!(!screen.contains("Press up to edit queued messages"));
    }

    #[test]
    fn todo_dock_renders_tree_with_glyphs_and_counters() {
        let mut view = View::new(&Theme::default_theme());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = TuiState::default();
        state.set_todos(vec![
            TodoSnapshotItem {
                id: "1".into(),
                text: "parent".into(),
                status: "in_progress".into(),
                parent: None,
            },
            TodoSnapshotItem {
                id: "2".into(),
                text: "child".into(),
                status: "completed".into(),
                parent: Some("1".into()),
            },
        ]);
        let frame = terminal
            .draw(|f| view.render(f, &mut state, None, "test-model", "session-a", None))
            .unwrap();
        let screen = frame
            .buffer
            .content
            .chunks(80)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("Todo (1/2)"));
        assert!(screen.contains("still pending"));
        assert!(screen.contains("  [>] parent"));
        assert!(screen.contains("    [x] child"));
    }

    #[test]
    fn russian_locale_localizes_composer_queue_and_todo() {
        let mut view = View::new(&Theme::default_theme());
        view.set_language("ru");
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = TuiState::default();
        state.queued_inputs.push_back("first".into());
        state.set_todos(vec![TodoSnapshotItem {
            id: "1".into(),
            text: "parent".into(),
            status: "in_progress".into(),
            parent: None,
        }]);
        let frame = terminal
            .draw(|f| view.render(f, &mut state, None, "test-model", "session-a", None))
            .unwrap();
        let screen = frame
            .buffer
            .content
            .chunks(80)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("в очереди (1)"));
        assert!(screen.contains("Задачи"));
        assert!(screen.contains("Спросите о чём угодно…"));
    }

    #[test]
    fn agents_dock_and_overlay_render_subagent_rows() {
        let mut view = View::new(&Theme::default_theme());
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut state = TuiState::default();
        state.subagents = vec![subagents::SubagentRow {
            id: "subagent-a".into(),
            task: "fix the parser".into(),
            meta: "anthropic:claude-opus-5-5 · high".into(),
            depth: 1,
            status: subagents::SubagentStatus::Running,
            elapsed_secs: 5,
            started_at: chrono::Utc::now(),
            ended_at: None,
            error: None,
            parent_session_id: None,
        }];
        let screen =
            |terminal: &mut Terminal<TestBackend>, view: &mut View, state: &mut TuiState| {
                let frame = terminal
                    .draw(|f| view.render(f, state, None, "test-model", "session-a", None))
                    .unwrap();
                frame
                    .buffer
                    .content
                    .chunks(100)
                    .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
        let dock = screen(&mut terminal, &mut view, &mut state);
        assert!(dock.contains("1 live agents"));
        assert!(dock.contains("● fix the parser"));

        state.agents_overlay = true;
        let overlay = screen(&mut terminal, &mut view, &mut state);
        assert!(overlay.contains("Spawn tree"));
        assert!(overlay.contains("▸ ● fix the parser [anthropic:claude-opus-5-5 · high]"));
        assert!(overlay.contains("Enter/t tail"));
        assert!(overlay.contains("s sort: depth"));
        assert!(overlay.contains("f filter: all"));

        state.agents_detail = true;
        let detail = screen(&mut terminal, &mut view, &mut state);
        assert!(detail.contains("subagent-a"));
        assert!(detail.contains("depth 1"));
        assert!(detail.contains("anthropic:claude-opus-5-5 · high"));
        assert!(detail.contains("h back"));
    }

    /// The window of a child shows what the child does, and no text is cut at its edge.
    #[test]
    fn the_window_of_a_child_shows_its_steps_and_wraps_its_task() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let dir = tempfile::tempdir().unwrap();
        let record = |status: &str| {
            let task = format!("{} end-of-the-task", "a long task text ".repeat(20));
            let record = serde_json::json!({
                "sub_agent_id": "subagent-a",
                "parent_session_id": "session-a",
                "task": task,
                "depth": 1,
                "status": status,
                "started_at": chrono::Utc::now().to_rfc3339(),
                "error": (status == "failed").then_some("the limit of the provider"),
            });
            std::fs::write(dir.path().join("subagent-a.json"), record.to_string()).unwrap();
        };
        let mut steps = Vec::new();
        for n in 0..30 {
            let id = format!("c{n}");
            steps.push(Message::assistant_with_tool_calls(
                Some(format!("I look at part {n}")),
                vec![hermes_core::ToolCall {
                    id: id.clone(),
                    function: hermes_core::FunctionCall {
                        name: "terminal".into(),
                        arguments: serde_json::json!({ "command": format!("cat part-{n}") })
                            .to_string(),
                    },
                }],
            ));
            steps.push(Message::tool_result(id, "text"));
        }
        // The last command still runs, and its result is half written.
        let half = serde_json::to_string(&steps.pop().unwrap()).unwrap();
        let mut file: String = steps
            .iter()
            .map(|step| serde_json::to_string(step).unwrap() + "\n")
            .collect();
        file.push_str(&half[..half.len() / 2]);
        let path = dir.path().join("subagent-a.jsonl");
        std::fs::write(&path, &file).unwrap();
        record("started");

        let mut view = View::new(&Theme::default_theme());
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut state = TuiState {
            agents_since: chrono::DateTime::<chrono::Utc>::MIN_UTC,
            agents_overlay: true,
            agents_detail: true,
            ..TuiState::default()
        };
        let mut screen = |state: &mut TuiState| {
            state.poll_subagents(dir.path(), "session-a");
            let frame = terminal
                .draw(|f| view.render(f, state, None, "test-model", "session-a", None))
                .unwrap();
            frame
                .buffer
                .content
                .chunks(100)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let press = |state: &mut TuiState, code: KeyCode| {
            state.handle_key_with_history(KeyEvent::new(code, KeyModifiers::NONE), &[], &mut 0);
        };

        // The window opens at the newest step. A command at work is not a failed one.
        let newest = screen(&mut state);
        assert!(newest.contains("I look at part 29"), "{newest}");
        assert!(newest.contains("cat part-29"), "{newest}");
        assert!(!newest.contains('✗'), "{newest}");
        assert!(!newest.contains("I look at part 0"), "{newest}");

        press(&mut state, KeyCode::Char('g'));
        let oldest = screen(&mut state);
        assert!(oldest.contains("end-of-the-task"), "{oldest}");
        assert!(oldest.contains("I look at part 0"), "{oldest}");

        // A new step does not move the text that is being read.
        file.push_str(&half[half.len() / 2..]);
        file.push('\n');
        file.push_str(&serde_json::to_string(&Message::assistant("all parts are fine")).unwrap());
        file.push('\n');
        std::fs::write(&path, &file).unwrap();
        record("failed");
        let same = screen(&mut state);
        assert!(same.contains("I look at part 0"), "{same}");

        press(&mut state, KeyCode::Char('G'));
        let end = screen(&mut state);
        assert!(end.contains("all parts are fine"), "{end}");
        assert!(end.contains("the limit of the provider"), "{end}");
        press(&mut state, KeyCode::PageUp);
        press(&mut state, KeyCode::Up);
        let above = screen(&mut state);
        assert!(!above.contains("all parts are fine"), "{above}");
        assert!(above.contains("I look at part 2"), "{above}");
        press(&mut state, KeyCode::PageDown);
        press(&mut state, KeyCode::Down);
        assert_eq!(screen(&mut state), end);

        press(&mut state, KeyCode::Esc);
        assert!(state.agents_overlay && !state.agents_detail);
    }

    #[test]
    fn clicking_the_todo_header_collapses_the_tree() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

        let mut view = View::new(&Theme::default_theme());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = TuiState::default();
        state.set_todos(vec![TodoSnapshotItem {
            id: "1".into(),
            text: "parent".into(),
            status: "in_progress".into(),
            parent: None,
        }]);
        let screen =
            |terminal: &mut Terminal<TestBackend>, view: &mut View, state: &mut TuiState| {
                let frame = terminal
                    .draw(|f| view.render(f, state, None, "test-model", "session-a", None))
                    .unwrap();
                frame
                    .buffer
                    .content
                    .chunks(80)
                    .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
        assert!(screen(&mut terminal, &mut view, &mut state).contains("[>] parent"));
        let header = view.todo_header.unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: header.x,
            row: header.y,
            modifiers: KeyModifiers::NONE,
        };
        assert!(view.handle_mouse(click).is_some());
        let collapsed = screen(&mut terminal, &mut view, &mut state);
        assert!(collapsed.contains("▸ Todo"));
        assert!(!collapsed.contains("[>] parent"));
        // A second click expands the tree again; the header moved down one
        // row because the collapsed dock is shorter.
        let header = view.todo_header.unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: header.x,
            row: header.y,
            modifiers: KeyModifiers::NONE,
        };
        view.handle_mouse(click);
        assert!(screen(&mut terminal, &mut view, &mut state).contains("[>] parent"));
    }

    #[test]
    fn theme_changes_colors_not_rendered_text() {
        let screen = |theme: &Theme| {
            let mut view = View::new(theme);
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            let mut state = TuiState::default();
            let messages = [Message::user("same text")];
            let frame = terminal
                .draw(|f| {
                    view.render(
                        f,
                        &mut state,
                        Some(&messages),
                        "test-model",
                        "session-a",
                        None,
                    )
                })
                .unwrap();
            frame
                .buffer
                .content
                .chunks(80)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        // The golden palette and the light palette differ only in color.
        assert_eq!(
            screen(&Theme::default_theme()),
            screen(&crate::theme::light_theme())
        );
    }

    #[test]
    fn open_reasoning_shows_the_end_of_a_long_text() {
        let mut state = TuiState::default();
        state.processing = true;
        state.show_reasoning = true;
        // 400 characters, then a word that the old 160-character preview never reached.
        state.push_reasoning(&"word ".repeat(80));
        state.push_reasoning("tailmarker");
        let view = View::new(&Theme::default_theme());
        let shown = |rows: &[Line<'static>]| rows.iter().map(line_text).collect::<Vec<_>>();
        let rows = shown(&view.live_lines(&state, 80, 24));
        assert!(
            rows.iter().any(|row| row.contains("tailmarker")),
            "{rows:?}"
        );
        // Folded: only the header row.
        state.show_reasoning = false;
        let rows = shown(&view.live_lines(&state, 80, 24));
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].contains("Thinking"));
    }

    #[test]
    fn live_tail_keeps_the_last_lines_and_names_what_it_left_out() {
        assert_eq!(bounded_live_tail("short\ntext", 100, 10), "short\ntext");

        let lines: Vec<String> = (1..=300).map(|n| format!("line {n}")).collect();
        let tail = bounded_live_tail(&lines.join("\n"), 16_000, 240);
        let mut rows = tail.lines();
        assert_eq!(
            rows.next(),
            Some("[showing live tail; omitted 60 lines / 471 chars]")
        );
        assert_eq!(rows.next(), Some("line 61"));
        assert_eq!(rows.last(), Some("line 300"));

        // One long row of two-byte letters: cut by characters, never inside a letter.
        let tail = bounded_live_tail(&"ж".repeat(20_000), 16_000, 240);
        let (label, body) = tail.split_once('\n').unwrap();
        assert_eq!(label, "[showing live tail; omitted 4k chars]");
        assert_eq!(body.chars().count(), 16_000);
    }

    #[test]
    fn status_note_stays_next_to_the_busy_face_and_is_cut_on_a_narrow_row() {
        let view = View::new(&Theme::default_theme());
        let mut state = TuiState::default();
        state.processing = true;
        state.status_message = "LLM API retry in 3000ms (attempt 1/3): timeout".into();
        // The live status stands on the rule above the input.
        let row = |state: &TuiState, width| line_text(&view.title_rule(state, width));

        let wide = row(&state, 100);
        assert!(wide.contains("pondering"), "{wide}");
        assert!(
            wide.contains("LLM API retry in 3000ms (attempt 1/3): timeout"),
            "{wide}"
        );

        // Narrow: the note is cut with an ellipsis; the face stays.
        let narrow = row(&state, 56);
        assert_eq!(narrow.width(), 56, "{narrow}");
        assert!(narrow.contains("pondering"), "{narrow}");
        assert!(narrow.contains("LLM API"), "{narrow}");
        assert!(narrow.contains('…'), "{narrow}");
        assert!(!narrow.contains("timeout"), "{narrow}");

        // Too narrow for a readable note: it is left out, nothing else moves.
        let tiny = row(&state, 30);
        assert_eq!(tiny.width(), 30, "{tiny}");
        assert!(tiny.contains("pondering"), "{tiny}");
        assert!(!tiny.contains("LLM"), "{tiny}");

        // No note, no separator.
        state.status_message.clear();
        assert!(!row(&state, 100).contains(" · LLM"));
    }

    /// `/verbose` takes the tool rows away and keeps the text of the answer.
    #[test]
    fn hidden_tool_rows_leave_the_answer_alone() {
        use hermes_core::{FunctionCall, ToolCall};

        let call = ToolCall {
            id: "call-1".into(),
            function: FunctionCall {
                name: "shell".into(),
                arguments: "{}".into(),
            },
        };
        let messages = [Message::assistant_with_tool_calls(
            Some("done".into()),
            vec![call],
        )];
        let (palette, previews, links) = (palette(), previewer(), links());
        let outcomes = std::collections::HashMap::new();
        let env = transcript::Env {
            p: &palette,
            width: 80,
            previews: &previews,
            links: &links,
            tool_icons: true,
            show_reasoning: false,
            hide_tools: true,
            running: false,
            outcomes: &outcomes,
        };
        let rows: Vec<String> = transcript::Batch::new(&messages)
            .all_lines(&env)
            .iter()
            .map(line_text)
            .collect();
        assert_eq!(rows, ["done"]);
    }

    #[test]
    fn tool_message_draws_nothing_because_its_call_row_shows_the_result() {
        let wide = "x".repeat(500);
        assert!(settled_rows(&[Message::tool_result("call", &wide)], true).is_empty());
        assert!(settled_rows(&[Message::tool_result("call", "")], true).is_empty());
    }

    #[test]
    fn user_turns_get_a_rule_and_the_tool_trail_follows_the_text() {
        use hermes_core::{FunctionCall, ToolCall};

        let mut view = View::new(&Theme::default_theme());
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
        let mut state = TuiState::default();
        let messages = [Message::user("first"), Message::user("second")];
        terminal
            .draw(|f| {
                view.render(
                    f,
                    &mut state,
                    Some(&messages),
                    "test-model",
                    "session-a",
                    None,
                )
            })
            .unwrap();
        let rules = view
            .settled
            .iter()
            .filter(|line| line.spans.iter().any(|span| span.content.contains("───")))
            .count();
        assert_eq!(rules, 1);

        let call = ToolCall {
            id: "call-1".into(),
            function: FunctionCall {
                name: "shell".into(),
                arguments: "{}".into(),
            },
        };
        let texts = settled_rows(
            &[
                Message::assistant_with_tool_calls(Some("done".into()), vec![call.clone()]),
                Message::tool_result("call-1", "ok"),
            ],
            true,
        );
        // The text stays on top, the call row follows it, nothing stands after it.
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert_eq!(texts[0], "done", "{texts:?}");
        assert!(texts[1].to_lowercase().contains("shell"), "{texts:?}");
        assert!(
            !texts.iter().any(|row| row.contains("Response")),
            "{texts:?}"
        );

        // No call, no trail: the only answer of the turn is a block.
        let plain = settled_rows(&[Message::assistant("done")], true);
        assert!(!plain.iter().any(|row| row.contains("Response")));
    }

    #[test]
    fn tool_rows_show_emoji_verb_and_argument_and_dots_without_icons() {
        let calls: Vec<_> = [
            ("terminal", r#"{"command":"echo привет","workdir":"/tmp"}"#),
            ("mcp__docs__lookup", r#"{"query":"rust"}"#),
            ("custom_tool", r#"{"query":"test"}"#),
            ("read_file", "invalid json"),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (name, arguments))| hermes_core::ToolCall {
            id: i.to_string(),
            function: hermes_core::FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
        })
        .collect();
        let mut messages = vec![Message::assistant_with_tool_calls(None, calls)];
        messages.extend((0..4).map(|i| Message::tool_result(i.to_string(), r#"{"result":"ok"}"#)));
        let rows = settled_rows(&messages, true);
        assert_eq!(rows[0], "💻 $ echo привет");
        assert!(
            rows[1].starts_with("🔌 ") && rows[1].contains("rust"),
            "{rows:?}"
        );
        assert!(
            rows[2].starts_with("⚡ ") && rows[2].contains("test"),
            "{rows:?}"
        );
        assert_eq!(rows[3], "📖 Read");
        let rows = settled_rows(&messages, false);
        assert_eq!(rows[0], "● $ echo привет");
        assert!(rows.iter().all(|row| row.starts_with("● ")), "{rows:?}");
    }

    #[test]
    fn live_rows_show_argument_and_opt_out_uses_dots() {
        let mut state = TuiState::default();
        state.start_tool(
            "c1".into(),
            "terminal".into(),
            serde_json::json!({"command": "echo привет"}),
            Some("echo привет".into()),
        );
        state.start_tool(
            "c2".into(),
            "read_file".into(),
            serde_json::Value::Null,
            Some("notes.md".into()),
        );
        state.tool_result(
            "c2",
            "read_file",
            r#"{"result":"ok"}"#,
            false,
            std::time::Duration::from_millis(400),
        );
        let mut view = View::new(&Theme::default_theme());
        let rows: Vec<_> = view
            .live_lines(&state, 80, 24)
            .iter()
            .map(line_text)
            .collect();
        // The running call shows the spinner mark; the finished one its time. A result whose
        // start left only a preview still shows the preview as the argument.
        assert_eq!(
            rows[0],
            format!("💻 $ echo привет  {}", state.spinner_char())
        );
        assert_eq!(rows[1], "📖 Read notes.md  0.4s");
        assert_eq!(rows.len(), 2, "{rows:?}");
        view.set_tool_icons(false);
        let rows: Vec<_> = view
            .live_lines(&state, 80, 24)
            .iter()
            .map(line_text)
            .collect();
        assert!(rows[0].starts_with("● $ echo привет"), "{rows:?}");
        assert!(rows[1].starts_with("● Read notes.md"), "{rows:?}");
    }

    #[test]
    fn typing_cursor_stays_off_when_a_tool_or_reasoning_came_after_the_text() {
        let view = View::new(&Theme::default_theme());
        let rows_of = |state: &TuiState| {
            view.live_lines(state, 80, 24)
                .iter()
                .map(line_text)
                .collect::<Vec<_>>()
        };

        // Text, then a running tool: nothing is being typed.
        let mut state = TuiState::default();
        state.processing = true;
        assert!(state.cursor_visible());
        state.push_text("before");
        state.start_tool(
            "c1".into(),
            "terminal".into(),
            serde_json::Value::Null,
            Some("ls".into()),
        );
        let rows = rows_of(&state);
        assert!(!rows.iter().any(|row| row.contains('▍')), "{rows:?}");

        // Text, then reasoning: same.
        let mut state = TuiState::default();
        state.processing = true;
        state.push_text("before");
        state.push_reasoning("thinking");
        let rows = rows_of(&state);
        assert!(!rows.iter().any(|row| row.contains('▍')), "{rows:?}");

        // Tool, then text: the cursor ends the text row.
        let mut state = TuiState::default();
        state.processing = true;
        state.start_tool(
            "c1".into(),
            "terminal".into(),
            serde_json::Value::Null,
            Some("ls".into()),
        );
        state.push_text("after");
        let rows = rows_of(&state);
        assert!(
            rows.last().is_some_and(|row| row.ends_with('▍')),
            "{rows:?}"
        );
        assert_eq!(
            rows.iter().filter(|row| row.contains('▍')).count(),
            1,
            "{rows:?}"
        );

        // An idle turn draws no cursor, even on a last text.
        state.processing = false;
        let rows = rows_of(&state);
        assert!(!rows.iter().any(|row| row.contains('▍')), "{rows:?}");
    }

    #[test]
    fn timestamps_are_opt_in_on_user_and_assistant_rows() {
        let stamp_count = |view: &View| {
            view.settled
                .iter()
                .flat_map(|line| line.spans.iter())
                .filter(|span| {
                    let text = span.content.trim_start();
                    text.starts_with('[') && text.ends_with(']') && text.contains(':')
                })
                .count()
        };
        let mut view = View::new(&Theme::default_theme());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = TuiState::default();
        let messages = [Message::user("q"), Message::assistant("a")];
        terminal
            .draw(|f| view.render(f, &mut state, Some(&messages), "m", "s", None))
            .unwrap();
        assert_eq!(stamp_count(&view), 0);

        let mut view = View::new(&Theme::default_theme());
        view.set_timestamps(true);
        terminal
            .draw(|f| view.render(f, &mut state, Some(&messages), "m", "s", None))
            .unwrap();
        assert_eq!(stamp_count(&view), 2);
    }

    #[test]
    fn composer_wraps_wide_and_combining_graphemes_and_sets_cursor() {
        let state = TuiState {
            input: "界A\u{301}Z".into(),
            cursor_position: "界A\u{301}".len(),
            ..TuiState::default()
        };
        let (rows, cursor_row, cursor_column) = composer(
            &state,
            3,
            &Palette::new(&Theme::default_theme()),
            &Translator::new("en"),
        );
        assert_eq!((rows.len(), cursor_row, cursor_column), (2, 1, 0));
        assert_eq!(rows[0].width(), 5);
    }

    fn palette() -> Palette {
        Palette::new(&Theme::default_theme())
    }

    /// The rows of a run of messages as the history draws them, 80 columns, no reasoning.
    fn settled_rows(messages: &[Message], tool_icons: bool) -> Vec<String> {
        let (palette, previews, links) = (palette(), previewer(), links());
        let outcomes = std::collections::HashMap::new();
        let env = transcript::Env {
            p: &palette,
            width: 80,
            previews: &previews,
            links: &links,
            tool_icons,
            show_reasoning: false,
            hide_tools: false,
            running: false,
            outcomes: &outcomes,
        };
        transcript::Batch::new(messages)
            .all_lines(&env)
            .iter()
            .map(line_text)
            .collect()
    }

    fn text_of(line: &Line) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// The status row under the input, as text, at a fixed width.
    fn status_text(view: &View, state: &TuiState, model: &str, width: usize) -> String {
        text_of(&view.status_row(state, model, width, std::time::Instant::now()))
    }

    fn span_with<'a>(line: &'a Line<'static>, text: &str) -> &'a Span<'static> {
        line.spans
            .iter()
            .find(|span| span.content == text)
            .unwrap_or_else(|| panic!("no span {text:?} in {:?}", text_of(line)))
    }

    #[test]
    fn paragraph_inline_styles_follow_inline_kinds() {
        let p = palette();
        let lines = markdown(
            "plain **bold** *italic* `code` ~~gone~~ [docs](https://example.com)",
            &p,
            80,
            &previewer(),
            &links(),
        );
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        assert!(span_with(line, "bold")
            .style
            .add_modifier
            .contains(Modifier::BOLD));
        assert!(span_with(line, "italic")
            .style
            .add_modifier
            .contains(Modifier::ITALIC));
        assert_eq!(span_with(line, "code").style.fg, Some(p.colors.accent));
        assert!(span_with(line, "gone")
            .style
            .add_modifier
            .contains(Modifier::CROSSED_OUT));
        let link = span_with(line, "docs");
        assert_eq!(link.style.fg, Some(p.shell));
        assert!(link.style.add_modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn table_aligns_cyrillic_and_wide_cells() {
        let p = palette();
        let lines = markdown(
            "| имя | x |\n| --- | --- |\n| 表表 | y |",
            &p,
            80,
            &previewer(),
            &links(),
        );
        assert_eq!(lines.len(), 2);
        assert_eq!(text_of(&lines[0]), "имя  │ x");
        assert_eq!(text_of(&lines[1]), "表表 │ y");
        assert_eq!(lines[0].width(), lines[1].width());
    }

    #[test]
    fn table_falls_back_when_too_wide() {
        let p = palette();
        let lines = markdown(
            "| a | b |\n| --- | --- |\n| 1 | 2 |",
            &p,
            4,
            &previewer(),
            &links(),
        );
        assert_eq!(text_of(&lines[0]), "a │ b");
        assert_eq!(text_of(&lines[1]), "1 │ 2");
    }

    #[test]
    fn fenced_code_with_language_is_highlighted() {
        let p = palette();
        let lines = markdown("```rust\nlet x = 42;\n```", &p, 80, &previewer(), &links());
        assert_eq!(text_of(&lines[0]), "─ rust");
        let code = &lines[1];
        assert_eq!(span_with(code, "let").style.fg, Some(p.border));
        assert_eq!(span_with(code, "42").style.fg, Some(p.colors.foreground));
    }

    #[test]
    fn fenced_code_without_language_stays_plain() {
        let p = palette();
        let lines = markdown("```\nplain text\n```", &p, 80, &previewer(), &links());
        assert_eq!(text_of(&lines[0]), "─");
        assert_eq!(text_of(&lines[1]), "plain text");
        assert_eq!(lines[1].style, p.styles.assistant_response);
    }

    #[test]
    fn status_bar_breakpoints_match_the_reference() {
        let narrow = status_bar_segments(60);
        assert!(narrow.compact_ctx);
        assert!(!narrow.bar);
        assert!(!narrow.duration);
        let mid = status_bar_segments(80);
        assert!(!mid.compact_ctx);
        assert!(mid.bar);
        assert!(mid.duration);
        assert!(mid.compressions);
        assert!(!mid.voice);
        assert!(!mid.subagents);
        let wide = status_bar_segments(120);
        assert!(wide.voice && wide.bg && wide.subagents);
        assert!(wide.cache_hit && wide.latency && wide.tps);
    }

    #[test]
    fn compact_number_matches_the_reference() {
        assert_eq!(compact_number(0), "0");
        assert_eq!(compact_number(999), "999");
        assert_eq!(compact_number(1000), "1k");
        assert_eq!(compact_number(1230), "1.2k");
        assert_eq!(compact_number(10_000), "10k");
        assert_eq!(compact_number(1_500_000), "1.5M");
        assert_eq!(compact_number(999_950), "1M");
    }

    #[test]
    fn banner_tiers_follow_width_and_keep_the_brand() {
        let mut view = View::new(&Theme::default_theme());
        assert!(view.introduction("m", "s", 33).is_empty());
        let text = view.introduction("m", "s", 40);
        assert!(text.iter().any(|line| text_of(line).contains("Hermes")));
        let compact = view.introduction("m", "s", 80);
        let joined = compact.iter().map(text_of).collect::<Vec<_>>().join("\n");
        assert!(joined.contains("Hermes Agent (Rust)"));
        assert!(joined.contains("Messenger of the Digital Gods"));
        // Compact rules are not bold (branding.tsx:92-96).
        let rule = compact
            .iter()
            .find(|line| text_of(line).contains("Hermes Agent (Rust)"))
            .unwrap();
        assert!(!rule.style.add_modifier.contains(Modifier::BOLD));
        let full = view.introduction("m", "s", 110);
        assert!(full.iter().any(|line| text_of(line) == LOGO[0]));
    }

    #[test]
    fn intro_sections_show_counts_overflow_and_toggle() {
        let mut view = View::new(&Theme::default_theme());
        let tools: Vec<String> = (0..10).map(|index| format!("tool_{index}")).collect();
        view.set_sections(
            tools,
            vec!["commit".into()],
            Vec::new(),
            vec!["mcp · stdio".into()],
        );
        let intro = view.introduction("m", "s", 100);
        let joined = intro.iter().map(text_of).collect::<Vec<_>>().join("\n");
        assert!(joined.contains("10 tools · 1 skills · 1 MCP · /help for commands"));
        assert!(joined.contains("▾ Available Tools (10)"));
        assert!(joined.contains("tool_7"));
        assert!(!joined.contains("tool_8"));
        assert!(joined.contains("…and 2 more"));
        assert!(joined.contains("▸ Skills (1)"));
        assert!(!joined.contains("System Prompt"));
        let header = view.section_lines[0];
        view.toggle_section(header);
        let joined = view
            .intro
            .iter()
            .map(text_of)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("▸ Available Tools (10)"));
        assert!(!joined.contains("tool_0"));
    }

    #[test]
    fn busy_face_rotates_verbs_and_pads_to_a_stable_width() {
        let mut state = TuiState::default();
        let first = busy_face(&state);
        assert!(first.contains("pondering…"));
        state.spinner_frame = VERB_ROTATE_TICKS;
        assert!(busy_face(&state).contains("contemplating…"));
        state.spinner_frame = VERB_ROTATE_TICKS * VERBS.len();
        assert!(busy_face(&state).contains("pondering…"));
        assert_eq!(first.width(), busy_face(&state).width());
    }

    #[test]
    fn elapsed_clock_matches_the_reference_format() {
        use std::time::Duration;
        assert_eq!(format_elapsed(Duration::ZERO), "0s");
        assert_eq!(format_elapsed(Duration::from_secs(59)), "59s");
        assert_eq!(format_elapsed(Duration::from_secs(61)), "1m 1s");
        assert_eq!(format_elapsed(Duration::from_secs(3600)), "1h 0m");
        // The busy face grows by the elapsed tail once a turn is running.
        let mut state = TuiState {
            processing: true,
            turn_started_at: Some(std::time::Instant::now() - Duration::from_secs(65)),
            ..TuiState::default()
        };
        assert!(busy_face(&state).contains("1m 5s"));
        state.turn_started_at = None;
        assert!(!busy_face(&state).contains(" · "));
    }

    #[test]
    fn status_shows_model_tokens_and_cost_and_has_no_session_label() {
        let view = View::new(&Theme::default_theme());
        let state = TuiState {
            usage: Some(hermes_core::UsageStats {
                prompt_tokens: 1,
                completion_tokens: 2,
                total_tokens: 1230,
                estimated_cost: Some(0.0012),
                ..Default::default()
            }),
            ..TuiState::default()
        };
        let wide = status_text(&view, &state, "vendor/test-model", 120);
        assert!(wide.contains("☤ test-model"));
        assert!(wide.contains("1.2k tok"));
        assert!(wide.contains("$0.0012"));
        // The old row ended with the first 8 characters of the session id; the new one has none.
        assert!(!wide.contains("abcdef12"));
        let narrow = status_text(&view, &state, "vendor/test-model", 40);
        assert!(narrow.contains("test-model"), "{narrow}");
    }

    #[test]
    fn status_shows_effort_next_to_the_model() {
        let view = View::new(&Theme::default_theme());
        let state = TuiState {
            effort: Some("high".to_string()),
            ..TuiState::default()
        };
        let text = status_text(&view, &state, "vendor/test-model", 120);
        assert!(text.contains("test-model high"), "{text}");
        let state = TuiState {
            effort: Some("effort: unavailable".to_string()),
            ..TuiState::default()
        };
        let text = status_text(&view, &state, "vendor/test-model", 120);
        assert!(text.contains("test-model effort: unavailable"), "{text}");
    }

    #[test]
    fn context_bar_appears_only_above_the_bar_breakpoint() {
        let view = View::new(&Theme::default_theme());
        let state = TuiState {
            usage: Some(hermes_core::UsageStats {
                prompt_tokens: 60_000,
                completion_tokens: 40_000,
                total_tokens: 100_000,
                estimated_cost: None,
                ..Default::default()
            }),
            context_max: Some(200_000),
            ..TuiState::default()
        };
        let narrow = status_text(&view, &state, "vendor/test-model", 60);
        assert!(narrow.contains("~100k tok"));
        assert!(!narrow.contains("[█"));
        let wide = status_text(&view, &state, "vendor/test-model", 80);
        assert!(wide.contains("~100k/200k"));
        assert!(wide.contains("[█████░░░░░] ~50%"));
        // Without a context window the read-out stays a bare token count.
        let unknown = TuiState {
            context_max: None,
            ..state
        };
        let plain = status_text(&view, &unknown, "vendor/test-model", 80);
        assert!(plain.contains("100k tok"));
        assert!(!plain.contains("100k/"));
    }

    #[test]
    fn status_shows_the_cache_share_of_the_last_request() {
        let view = View::new(&Theme::default_theme());
        let cached = TuiState {
            usage: Some(hermes_core::UsageStats {
                prompt_tokens: 52_100,
                completion_tokens: 0,
                total_tokens: 52_100,
                cache_read_tokens: 50_000,
                cache_write_tokens: 2_000,
                estimated_cost: None,
            }),
            context_max: Some(200_000),
            ..TuiState::default()
        };
        let wide = status_text(&view, &cached, "vendor/test-model", 120);
        assert!(wide.contains("◎ 96%"), "{wide}");
        // Same breakpoint as the reference `cache_hit` segment.
        let narrow = status_text(&view, &cached, "vendor/test-model", 80);
        assert!(!narrow.contains('◎'), "{narrow}");
        // No cache data, no text: a bare 0% would look like a broken cache.
        let cold = TuiState {
            usage: Some(hermes_core::UsageStats {
                prompt_tokens: 52_100,
                total_tokens: 52_100,
                ..Default::default()
            }),
            ..cached
        };
        let text = status_text(&view, &cold, "vendor/test-model", 120);
        assert!(!text.contains('◎'), "{text}");
    }

    #[test]
    fn status_context_is_the_last_request_not_the_sum_of_the_turn() {
        // Two requests in one turn: 40000, then 45000. The turn result holds
        // the sum (85000); the status line gets the last request.
        let view = View::new(&Theme::default_theme());
        let sum = hermes_core::UsageStats {
            prompt_tokens: 85_000,
            total_tokens: 85_000,
            ..Default::default()
        };
        let last = hermes_core::UsageStats {
            prompt_tokens: 45_000,
            total_tokens: 45_000,
            ..Default::default()
        };
        let state = TuiState {
            usage: Some(crate::app::status_usage(sum, Some(last))),
            context_max: Some(200_000),
            ..TuiState::default()
        };
        let text = status_text(&view, &state, "vendor/test-model", 120);
        assert!(text.contains("~45k/200k"), "{text}");
        assert!(!text.contains("85k"), "{text}");
    }

    #[test]
    fn width_helpers_keep_wide_and_combining_graphemes() {
        assert_eq!(truncate_width("a界b", 3), "a界");
        assert_eq!(truncate_width("e\u{301}x", 1), "e\u{301}");
        assert_eq!(ellipsize("abcdef", 4), "abc…");
        assert_eq!(center_in("ab", 6), "  ab  ");
        assert_eq!(rule_in("ab", 8), "── ab ──");
    }

    #[test]
    fn image_preview_replaces_the_alt_text_when_the_file_exists() {
        let mut image = image::RgbaImage::new(1, 2);
        image.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        image.put_pixel(0, 1, image::Rgba([0, 0, 255, 255]));
        let path = std::env::temp_dir().join(format!("hermes-image-{}.png", std::process::id()));
        image.save(&path).unwrap();
        let p = palette();
        let lines = markdown(
            &format!("![dot]({})", path.display()),
            &p,
            80,
            &previewer(),
            &links(),
        );
        assert!(
            line_text(&lines[0]).contains('▀'),
            "{:?}",
            line_text(&lines[0])
        );

        // A path that is not an image keeps the alt text.
        let missing = markdown(
            "![dot](/nonexistent/nope.png)",
            &p,
            80,
            &previewer(),
            &links(),
        );
        assert!(line_text(&missing[0]).contains("dot"));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn diff_fences_use_word_colors_and_skip_the_language_label() {
        let p = palette();
        let lines = markdown(
            "```diff\n@@ -1 +1 @@\n-old line\n+new line\n context\n```",
            &p,
            80,
            &previewer(),
            &links(),
        );
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        assert!(!texts.iter().any(|line| line.starts_with("─ diff")));
        let added = lines
            .iter()
            .find(|line| line_text(line).starts_with("+new"))
            .unwrap();
        assert_eq!(added.style.bg, Some(p.diff_added));
        assert_eq!(added.style.fg, Some(p.diff_added_word));
        let removed = lines
            .iter()
            .find(|line| line_text(line).starts_with("-old"))
            .unwrap();
        assert_eq!(removed.style.bg, Some(p.diff_removed));
        assert_eq!(removed.style.fg, Some(p.diff_removed_word));
    }

    #[test]
    fn heading_levels_use_primary_then_accent() {
        let p = palette();
        let lines = markdown("# One\n\n#### Four", &p, 80, &previewer(), &links());
        let top = span_with(&lines[0], "One");
        assert_eq!(top.style.fg, Some(p.colors.primary));
        assert!(top.style.add_modifier.contains(Modifier::BOLD));
        let deep = span_with(&lines[2], "Four");
        assert_eq!(deep.style.fg, Some(p.colors.accent));
        assert!(deep.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn transcript_selection_slices_cells_across_lines() {
        let mut view = View::new(&Theme::default_theme());
        view.doc_text = vec!["first line".into(), "second".into(), "third line".into()];
        let selection = Selection {
            anchor: Cell { line: 0, col: 6 },
            cursor: Cell { line: 2, col: 4 },
        };
        assert_eq!(view.selected_text(selection), "line\nsecond\nthird");
        // A backwards drag normalizes to the same range.
        let backwards = Selection {
            anchor: selection.cursor,
            cursor: selection.anchor,
        };
        assert_eq!(view.selected_text(backwards), view.selected_text(selection));
        // A click without a drag selects nothing.
        let click = Selection {
            anchor: Cell { line: 1, col: 2 },
            cursor: Cell { line: 1, col: 2 },
        };
        assert!(click.is_empty());
    }

    #[test]
    fn transcript_selection_counts_wide_cells() {
        assert_eq!(slice_cells("a界b", 0, Some(3)), "a界");
        assert_eq!(slice_cells("a界b", 1, Some(3)), "界");
        assert_eq!(slice_cells("a界b", 2, None), "b");
        assert_eq!(slice_cells("a界b", 3, Some(9)), "b");
    }

    #[test]
    fn selection_paints_only_the_selected_cells() {
        let p = palette();
        let line = Line::from(vec![
            Span::styled("abc", Style::default().fg(p.colors.primary)),
            Span::styled("def", Style::default().fg(p.colors.accent)),
        ]);
        let selection = Selection {
            anchor: Cell { line: 0, col: 1 },
            cursor: Cell { line: 0, col: 4 },
        };
        let painted = paint_selection(&line, 0, selection, p.selection);
        let text: String = painted.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "abcdef");
        let selected: String = painted
            .spans
            .iter()
            .filter(|span| span.style.bg == Some(p.selection))
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(selected, "bcde");
        // Lines outside the selection keep their own spans.
        let untouched = paint_selection(&line, 3, selection, p.selection);
        assert!(untouched.spans.iter().all(|span| span.style.bg.is_none()));
    }

    #[test]
    fn mouse_drag_maps_transcript_cells_and_right_click_copies() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

        let mut view = View::new(&Theme::default_theme());
        view.transcript_area = Some(Rect::new(1, 2, 20, 5));
        view.doc_text = vec!["hello world".into(), "second".into()];
        view.last_top = 0;
        let mouse = |kind, column, row| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        assert!(view
            .handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 1, 2))
            .is_some());
        view.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 6, 2));
        let selection = view.selection.unwrap();
        assert_eq!(selection.anchor, Cell { line: 0, col: 0 });
        assert_eq!(selection.cursor, Cell { line: 0, col: 5 });
        assert_eq!(view.selected_text(selection), "hello");
        view.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 6, 2));
        assert!(!view.selecting);
        // A click outside drops the selection and is left to the composer.
        assert!(view
            .handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 1, 0))
            .is_none());
        assert!(view.selection.is_none());
    }
}
