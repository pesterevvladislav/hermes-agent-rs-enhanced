use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hermes_core::ToolError;
use hermes_tools::approval::{ApprovalBackend, ApprovalChoice, ApprovalRequest};
use hermes_tools::tools::clarify::{clarify_reply, register_clarify, ClarifyBackend, Question};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};
use ratatui::Frame;
use tokio::sync::oneshot;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::StreamHandle;
use crate::theme::Theme;

#[async_trait::async_trait]
impl ClarifyBackend for StreamHandle {
    async fn ask(&self, question: &str, choices: Option<&[String]>) -> Result<String, ToolError> {
        self.ask_all(&[Question {
            question: question.to_owned(),
            choices: choices.unwrap_or_default().to_vec(),
            multi_select: false,
        }])
        .await
    }

    async fn ask_all(&self, questions: &[Question]) -> Result<String, ToolError> {
        let (prompt, response) = Prompt::with_clarify(questions);
        let sent = self.sender.send(super::Event::Prompt(Arc::new(prompt)));
        let answers = match sent {
            Ok(()) => response.await.ok(),
            Err(_) => None,
        };
        // The form's JSON: a list or `null` per question.
        let answers: Vec<Option<Vec<String>>> = answers
            .and_then(|answers| serde_json::from_str(&answers).ok())
            .unwrap_or_default();
        Ok(clarify_reply(questions, &answers))
    }
}

pub(crate) fn install_clarify(registry: &hermes_tools::ToolRegistry, stream: StreamHandle) {
    register_clarify(registry, Arc::new(stream));
}

/// Routes terminal-tool approval questions into the TUI overlay.
struct TuiApproval {
    stream: StreamHandle,
    require_approval: Arc<AtomicBool>,
    allow_permanent: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl ApprovalBackend for TuiApproval {
    async fn confirm(&self, request: &ApprovalRequest) -> ApprovalChoice {
        let (command, description) = (request.command.as_str(), request.description.as_str());
        if !self.require_approval.load(Ordering::Relaxed) {
            tracing::warn!(
                command,
                "command requires confirmation — auto-approved (require_approval=false)"
            );
            return ApprovalChoice::Once;
        }
        // A command the policy classifies as denied keeps only once/deny.
        let smart_denied = matches!(
            hermes_tools::approval::check_approval(command),
            hermes_tools::approval::ApprovalDecision::Denied
        );
        // "Always allow" remembers the start of each command in the folder; with
        // no start there is nothing to remember, so the row stays out.
        let allow_always =
            self.allow_permanent.load(Ordering::Relaxed) && !request.prefixes.is_empty();
        let remembers = allow_always.then(|| always_text(request));
        match self
            .stream
            .ask_approval(description, command, allow_always, smart_denied, remembers)
            .await
            .as_deref()
        {
            Some("once") => ApprovalChoice::Once,
            Some("session") => ApprovalChoice::Session,
            Some("always") => ApprovalChoice::Always,
            _ => ApprovalChoice::Deny,
        }
    }
}

/// What "Always allow" remembers: the start of each command, and the folder.
fn always_text(request: &ApprovalRequest) -> String {
    format!(
        "{} in {}",
        request.prefixes.join(", "),
        request.folder.display()
    )
}

/// Route dangerous-command confirmations to the TUI approval overlay.
///
/// `require_approval` mirrors `approval.require_approval` (`/yolo` flips it);
/// `allow_permanent` mirrors `approval.allow_permanent` (hide "Always allow").
/// Both are re-read from the app config at every turn start.
pub(crate) fn install_approval(
    stream: StreamHandle,
    require_approval: Arc<AtomicBool>,
    allow_permanent: Arc<AtomicBool>,
) {
    hermes_tools::approval::set_approval_backend(Some(Arc::new(TuiApproval {
        stream,
        require_approval,
        allow_permanent,
    })));
}

/// What a [`Prompt`] entry shows.
#[derive(Debug)]
enum PromptMode {
    Menu {
        question: String,
        choices: Vec<String>,
        values: Vec<String>,
        new_session: bool,
    },
    Approval {
        description: String,
        command: String,
        allow_permanent: bool,
        smart_denied: bool,
        remembers: Option<String>,
    },
    Masked {
        label: String,
        sub: Option<String>,
        reveal: bool,
    },
    /// Read-only text the user scrolls and closes; it answers nothing.
    Pager {
        title: String,
        lines: Vec<String>,
    },
    Clarify(Vec<Question>),
}

/// A pending interactive prompt; the answer travels back over a oneshot.
#[derive(Debug)]
pub struct Prompt {
    mode: PromptMode,
    answer: Mutex<Option<oneshot::Sender<String>>>,
}

impl Prompt {
    pub(super) fn with_values(
        question: &str,
        choices: &[String],
        values: &[String],
        new_session: bool,
    ) -> (Self, oneshot::Receiver<String>) {
        Self::channel(PromptMode::Menu {
            question: question.to_owned(),
            choices: choices.to_vec(),
            values: values.to_vec(),
            new_session,
        })
    }

    pub(super) fn with_approval(
        description: &str,
        command: &str,
        allow_permanent: bool,
        smart_denied: bool,
        remembers: Option<String>,
    ) -> (Self, oneshot::Receiver<String>) {
        Self::channel(PromptMode::Approval {
            description: description.to_owned(),
            command: command.to_owned(),
            allow_permanent,
            smart_denied,
            remembers,
        })
    }

    pub(super) fn with_masked(
        label: &str,
        sub: Option<&str>,
        reveal: bool,
    ) -> (Self, oneshot::Receiver<String>) {
        Self::channel(PromptMode::Masked {
            label: label.to_owned(),
            sub: sub.map(str::to_owned),
            reveal,
        })
    }

    pub(super) fn with_pager(title: &str, lines: Vec<String>) -> (Self, oneshot::Receiver<String>) {
        Self::channel(PromptMode::Pager {
            title: title.to_owned(),
            lines,
        })
    }

    /// The clarify form. The answer is a JSON list: per question a list of strings,
    /// or `null` when the form was closed before that question had an answer.
    pub(super) fn with_clarify(questions: &[Question]) -> (Self, oneshot::Receiver<String>) {
        Self::channel(PromptMode::Clarify(questions.to_vec()))
    }

    fn channel(mode: PromptMode) -> (Self, oneshot::Receiver<String>) {
        let (answer, response) = oneshot::channel();
        (
            Self {
                mode,
                answer: Mutex::new(Some(answer)),
            },
            response,
        )
    }

    pub(super) fn canceled(&self) -> bool {
        self.answer
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(oneshot::Sender::is_closed)
    }

    pub(super) fn finish(&self, answer: Option<String>) {
        let sender = self.answer.lock().unwrap().take();
        if let (Some(sender), Some(answer)) = (sender, answer) {
            let _ = sender.send(answer);
        }
    }

    /// The answer that a text of the Telegram topic gives to this question, and whether the
    /// agent gets the text as the cause of the answer. `None`: the question takes no text.
    pub(super) fn topic_answer(&self, text: &str) -> Option<(String, bool)> {
        match &self.mode {
            // A text from a chat never approves a command: the person did not see it here.
            PromptMode::Approval { .. } => Some(("deny".to_owned(), true)),
            PromptMode::Clarify(questions) => {
                let text = text.trim();
                let answers: Vec<_> = questions
                    .iter()
                    .map(|question| {
                        let choice = question
                            .choices
                            .iter()
                            .find(|choice| choice.to_lowercase() == text.to_lowercase());
                        Some(vec![choice.map_or(text, String::as_str).to_owned()])
                    })
                    .collect();
                Some((serde_json::to_string(&answers).ok()?, false))
            }
            PromptMode::Menu { .. } | PromptMode::Masked { .. } | PromptMode::Pager { .. } => None,
        }
    }

    pub(super) fn overlay(&self) -> Overlay {
        match &self.mode {
            PromptMode::Menu {
                question,
                choices,
                values,
                new_session,
            } => Overlay::Menu(
                Menu::with_values(question, choices.clone(), values.clone())
                    .with_new_session(*new_session)
                    .with_width_range(
                        if *new_session { 64 } else { MIN_WIDTH },
                        if *new_session { 128 } else { MAX_WIDTH },
                    ),
            ),
            PromptMode::Approval {
                description,
                command,
                allow_permanent,
                smart_denied,
                remembers,
            } => Overlay::Approval(
                Approval::new(description, command, *allow_permanent, *smart_denied)
                    .remembering(remembers.clone()),
            ),
            PromptMode::Masked { label, sub, reveal } => {
                Overlay::Masked(Masked::new(label, sub.clone(), !reveal))
            }
            PromptMode::Pager { title, lines } => Overlay::Pager(Pager::new(title, lines.clone())),
            PromptMode::Clarify(questions) => Overlay::Clarify(Clarify::new(questions.clone())),
        }
    }
}

/// The active overlay state of a prompt.
pub(super) enum Overlay {
    Menu(Menu),
    Approval(Approval),
    Masked(Masked),
    Pager(Pager),
    Clarify(Clarify),
}

/// What one key did to an overlay.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum OverlayResult {
    Continue,
    Cancel,
    Pick(String),
    /// Deny the command and steer the agent with the typed instruction.
    Tell(String),
}

impl Overlay {
    pub(super) fn key(&mut self, key: KeyEvent) -> OverlayResult {
        match self {
            Self::Menu(menu) => match menu.key(key) {
                MenuResult::Continue => OverlayResult::Continue,
                MenuResult::Cancel => OverlayResult::Cancel,
                MenuResult::Pick(value) => OverlayResult::Pick(value),
            },
            Self::Approval(approval) => approval.key(key),
            Self::Masked(masked) => masked.key(key),
            Self::Pager(pager) => pager.key(key),
            Self::Clarify(form) => form.key(key),
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        match self {
            Self::Menu(menu) => menu.paste(text),
            Self::Approval(approval) => approval.paste(text),
            Self::Masked(masked) => masked.paste(text),
            Self::Pager(_) => {}
            Self::Clarify(form) => form.paste(text),
        }
    }

    pub(super) fn render(&self, frame: &mut Frame, theme: &Theme) {
        match self {
            Self::Menu(menu) => menu.render(frame, theme),
            Self::Approval(approval) => approval.render(frame, theme),
            Self::Masked(masked) => masked.render(frame, theme),
            Self::Pager(pager) => pager.render(frame, theme),
            Self::Clarify(form) => form.render(frame, theme),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum MenuResult {
    Continue,
    Cancel,
    Pick(String),
}

/// Sentinel answer for Ctrl+N in the session switcher.
pub(crate) const NEW_SESSION: &str = "\u{0}new-session";
/// Answer prefix for Ctrl+D in the session switcher; the session id follows.
pub(crate) const DELETE_SESSION: &str = "\u{0}delete-session:";

const VISIBLE: usize = 12;
const MIN_WIDTH: u16 = 40;
const MAX_WIDTH: u16 = 90;

/// Center an overlay of `width` × `height` inside `area`.
fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let [rect] = Layout::vertical([Constraint::Length(height)])
        .flex(ratatui::layout::Flex::Center)
        .areas(area);
    let [rect] = Layout::horizontal([Constraint::Length(width)])
        .flex(ratatui::layout::Flex::Center)
        .areas(rect);
    rect
}

pub(super) struct Menu {
    title: String,
    /// Display rows, one per pickable item.
    choices: Vec<String>,
    /// Value returned for each row; parallel to `choices`.
    values: Vec<String>,
    filter: String,
    selected: usize,
    answer: String,
    new_session: bool,
    /// Clamp range for the overlay width.
    min_width: u16,
    max_width: u16,
}

impl Menu {
    pub(super) fn with_values(title: &str, choices: Vec<String>, values: Vec<String>) -> Self {
        Self {
            title: title.to_owned(),
            choices,
            values,
            filter: String::new(),
            selected: 0,
            answer: String::new(),
            new_session: false,
            min_width: MIN_WIDTH,
            max_width: MAX_WIDTH,
        }
    }

    fn with_new_session(mut self, enabled: bool) -> Self {
        self.new_session = enabled;
        self
    }

    /// The session switcher shows long "title · date" rows: it may grow to 128.
    fn with_width_range(mut self, min: u16, max: u16) -> Self {
        self.min_width = min;
        self.max_width = max;
        self
    }

    fn overlay_width(&self, area_width: u16) -> u16 {
        area_width
            .saturating_sub(6)
            .clamp(self.min_width, self.max_width)
            .min(area_width)
    }

    /// Indices of the rows that match the filter (case-insensitive substring).
    fn matches(&self) -> Vec<usize> {
        if self.filter.trim().is_empty() {
            return (0..self.choices.len()).collect();
        }
        let needle = self.filter.to_lowercase();
        self.choices
            .iter()
            .enumerate()
            .filter(|(_, text)| text.to_lowercase().contains(&needle))
            .map(|(index, _)| index)
            .collect()
    }

    fn selected_value(&self) -> Option<String> {
        let matches = self.matches();
        matches
            .get(self.selected)
            .and_then(|index| self.values.get(*index))
            .cloned()
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> MenuResult {
        match key.code {
            KeyCode::Esc => {
                // Esc clears a non-empty filter before it closes the menu.
                if self.filter.is_empty() {
                    return MenuResult::Cancel;
                }
                self.filter.clear();
                self.selected = 0;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return MenuResult::Cancel;
            }
            KeyCode::Char('n')
                if self.new_session && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                return MenuResult::Pick(NEW_SESSION.to_owned());
            }
            KeyCode::Char('d')
                if self.new_session && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                if let Some(value) = self.selected_value() {
                    return MenuResult::Pick(format!("{DELETE_SESSION}{value}"));
                }
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.choices.is_empty() {
                    self.answer.clear();
                } else {
                    self.filter.clear();
                    self.selected = 0;
                }
            }
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(self.matches().len().saturating_sub(1));
            }
            KeyCode::Enter => {
                if self.choices.is_empty() {
                    if !self.answer.trim().is_empty() {
                        return MenuResult::Pick(self.answer.clone());
                    }
                } else if let Some(value) = self.selected_value() {
                    return MenuResult::Pick(value);
                }
            }
            KeyCode::Backspace => {
                if self.choices.is_empty() {
                    if let Some((index, _)) = self.answer.grapheme_indices(true).next_back() {
                        self.answer.truncate(index);
                    }
                } else if let Some((index, _)) = self.filter.grapheme_indices(true).next_back() {
                    self.filter.truncate(index);
                    self.selected = 0;
                }
            }
            KeyCode::Char(c)
                if !c.is_control() && !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                if self.choices.is_empty() {
                    self.answer.push(c);
                } else {
                    self.filter.push(c);
                    self.selected = 0;
                }
            }
            _ => {}
        }
        MenuResult::Continue
    }

    pub(super) fn paste(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if self.choices.is_empty() {
            self.answer.push_str(&text);
        } else {
            self.filter.push_str(&text);
            self.selected = 0;
        }
    }

    pub(super) fn render(&self, frame: &mut Frame, theme: &Theme) {
        let area = frame.area();
        let width = self.overlay_width(area.width);
        let matches = self.matches();
        let rows = matches.len().min(VISIBLE);
        let offset = self.selected.saturating_add(1).saturating_sub(VISIBLE);
        let overflow = usize::from(offset > 0) + usize::from(offset + VISIBLE < matches.len());
        let content = rows + overflow + 3; // rows + overflow + title + filter + hint
        let height = (content as u16 + 2).clamp(5, area.height.max(5));
        let rect = centered(area, width, height);
        let colors = theme.colors.to_ratatui_colors();
        let selected = Style::default().fg(colors.primary);
        let normal = Style::default().fg(colors.foreground).bg(colors.background);
        let muted = Style::default().fg(colors.secondary);
        let mut lines = vec![Line::styled(self.title.as_str(), selected)];
        if self.choices.is_empty() {
            lines.push(Line::styled(format!("❯ {}", self.answer), normal));
        } else {
            lines.push(if self.filter.is_empty() {
                Line::styled("type to filter", muted)
            } else {
                Line::styled(format!("❯ {}▎", self.filter), selected)
            });
            if offset > 0 {
                lines.push(Line::styled(format!(" ↑ {} more", offset), muted));
            }
            for (position, index) in matches.iter().enumerate().skip(offset).take(VISIBLE) {
                let cursor = if position == self.selected {
                    "▸"
                } else {
                    " "
                };
                let text = format!("{} {}. {}", cursor, position + 1, self.choices[*index]);
                lines.push(Line::styled(
                    text,
                    if position == self.selected {
                        selected
                    } else {
                        normal
                    },
                ));
            }
            if matches.is_empty() {
                lines.push(Line::styled("no matches", muted));
            }
            let below = matches.len().saturating_sub(offset + VISIBLE);
            if below > 0 {
                lines.push(Line::styled(
                    crate::i18n::active_text("pickers.common.moreBelow", &[&below.to_string()]),
                    muted,
                ));
            }
        }
        lines.push(Line::styled(
            if self.new_session {
                "Enter · Ctrl+N new · Esc"
            } else {
                "Enter · Esc"
            },
            muted,
        ));
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines)
                .style(normal)
                .block(Block::bordered().border_style(Style::default().fg(colors.secondary)))
                .wrap(Wrap { trim: false }),
            rect,
        );
    }
}

// ---------------------------------------------------------------------------
// Clarify overlay
// ---------------------------------------------------------------------------

/// The clarify form: each question shows the model's choices plus one row for
/// an own answer. Tab walks the questions.
pub(super) struct Clarify {
    questions: Vec<Question>,
    answers: Vec<Option<Vec<String>>>,
    active: usize,
    /// Cursor row of the active question; `choices.len()` is the own-answer row.
    selected: usize,
    /// Toggled choices of a multi-select question.
    picked: Vec<bool>,
    custom: String,
    typing: bool,
}

impl Clarify {
    fn new(questions: Vec<Question>) -> Self {
        let mut form = Self {
            answers: vec![None; questions.len()],
            questions,
            active: 0,
            selected: 0,
            picked: Vec::new(),
            custom: String::new(),
            typing: false,
        };
        form.open(0);
        form
    }

    /// Make question `index` active and restore what was answered there.
    fn open(&mut self, index: usize) {
        let question = &self.questions[index];
        self.active = index;
        self.selected = 0;
        self.picked = vec![false; question.choices.len()];
        self.custom.clear();
        self.typing = question.choices.is_empty();
        for value in self.answers[index].iter().flatten() {
            match question.choices.iter().position(|choice| choice == value) {
                Some(row) => {
                    self.picked[row] = true;
                    self.selected = row;
                }
                None => {
                    self.custom = value.clone();
                    self.selected = question.choices.len();
                }
            }
        }
    }

    /// Every answer so far; the unanswered questions are `null`.
    fn done(&self) -> OverlayResult {
        OverlayResult::Pick(serde_json::json!(self.answers).to_string())
    }

    /// Store the answer and open the next unanswered question, or finish.
    fn lock(&mut self, answer: Vec<String>) -> OverlayResult {
        self.answers[self.active] = Some(answer);
        match self.answers.iter().position(Option::is_none) {
            Some(next) => {
                self.open(next);
                OverlayResult::Continue
            }
            None => self.done(),
        }
    }

    fn submit(&mut self) -> OverlayResult {
        let question = &self.questions[self.active];
        let own_row = question.choices.len();
        let mut values: Vec<String> = if question.multi_select {
            question
                .choices
                .iter()
                .zip(&self.picked)
                .filter(|(_, picked)| **picked)
                .map(|(choice, _)| choice.clone())
                .collect()
        } else {
            Vec::new()
        };
        if self.typing {
            let text = self.custom.trim();
            if !text.is_empty() {
                values.push(text.to_owned());
            }
            if values.is_empty() {
                // Nothing typed: back to the choices.
                self.typing = own_row == 0;
                return OverlayResult::Continue;
            }
        } else if self.selected == own_row {
            self.typing = true;
            return OverlayResult::Continue;
        } else if values.is_empty() {
            values.push(question.choices[self.selected].clone());
        }
        self.lock(values)
    }

    fn key(&mut self, key: KeyEvent) -> OverlayResult {
        let question = &self.questions[self.active];
        let own_row = question.choices.len();
        let multi = question.multi_select;
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if control => return self.done(),
            KeyCode::Esc if self.typing && own_row > 0 => self.typing = false,
            KeyCode::Esc => return self.done(),
            KeyCode::Tab | KeyCode::BackTab => {
                let total = self.questions.len();
                let back =
                    key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT);
                self.open((self.active + if back { total - 1 } else { 1 }) % total);
            }
            KeyCode::Enter => return self.submit(),
            KeyCode::Up if !self.typing => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down if !self.typing => self.selected = (self.selected + 1).min(own_row),
            KeyCode::Char('u') if control => self.custom.clear(),
            KeyCode::Backspace if self.typing => {
                if let Some((index, _)) = self.custom.grapheme_indices(true).next_back() {
                    self.custom.truncate(index);
                }
            }
            KeyCode::Char(c) if !c.is_control() && !control => {
                if self.typing {
                    self.custom.push(c);
                    return OverlayResult::Continue;
                }
                // A digit is the labelled row, like in the approval overlay.
                let row = c
                    .to_digit(10)
                    .and_then(|digit| (digit as usize).checked_sub(1))
                    .filter(|row| *row <= own_row);
                match row {
                    Some(row) if row == own_row => {
                        self.selected = row;
                        self.typing = true;
                    }
                    Some(row) if multi => {
                        self.selected = row;
                        self.picked[row] = !self.picked[row];
                    }
                    Some(row) => {
                        let choice = question.choices[row].clone();
                        return self.lock(vec![choice]);
                    }
                    None if c == ' ' => {
                        if multi && self.selected < own_row {
                            self.picked[self.selected] = !self.picked[self.selected];
                        }
                    }
                    // Any other character starts the own answer.
                    None => {
                        self.selected = own_row;
                        self.typing = true;
                        self.custom.push(c);
                    }
                }
            }
            _ => {}
        }
        OverlayResult::Continue
    }

    fn paste(&mut self, text: &str) {
        self.selected = self.questions[self.active].choices.len();
        self.typing = true;
        self.custom.extend(text.chars().filter(|c| !c.is_control()));
    }

    fn render(&self, frame: &mut Frame, theme: &Theme) {
        use crate::i18n::active_text;
        let area = frame.area();
        let width = area
            .width
            .saturating_sub(6)
            .clamp(MIN_WIDTH, MAX_WIDTH)
            .min(area.width);
        let inner = usize::from(width.saturating_sub(2)).max(1);
        let colors = theme.colors.to_ratatui_colors();
        let normal = Style::default().fg(colors.foreground).bg(colors.background);
        let muted = Style::default().fg(colors.secondary);
        let accent = Style::default().fg(colors.primary);
        // Wrap here, so the popup height matches what is drawn.
        fn push(
            lines: &mut Vec<Line<'static>>,
            prefix: &str,
            text: &str,
            inner: usize,
            style: Style,
        ) {
            let indent = UnicodeWidthStr::width(prefix);
            let room = inner.saturating_sub(indent).max(1);
            let rows = text.split('\n').flat_map(|line| wrap_words(line, room));
            for (number, row) in rows.enumerate() {
                let lead = if number == 0 {
                    prefix.to_owned()
                } else {
                    " ".repeat(indent)
                };
                lines.push(Line::styled(format!("{lead}{row}"), style));
            }
        }

        let total = self.questions.len();
        let count_key = if total == 1 {
            "session.main.clarifyQuestionsOne"
        } else {
            "session.main.clarifyQuestionsOther"
        };
        let mut lines = vec![Line::styled(
            format!("ask · {}", active_text(count_key, &[&total.to_string()])),
            accent.add_modifier(Modifier::BOLD),
        )];
        // The row that must stay on the screen when the form is taller than it.
        let mut cursor = 0;
        for (index, question) in self.questions.iter().enumerate() {
            let active = index == self.active;
            let answer = self.answers[index].as_ref();
            let marker = match (answer.is_some(), active) {
                (true, _) => "✓ ",
                (false, true) => "▸ ",
                (false, false) => "· ",
            };
            let style = if active { normal } else { muted };
            push(&mut lines, marker, &question.question, inner, style);
            if !active {
                if let Some(answer) = answer {
                    push(&mut lines, "  ", &answer.join(", "), inner, accent);
                }
                continue;
            }
            let own_row = question.choices.len();
            let other = active_text("prompt.clarify.other", &[]);
            for (row, label) in question
                .choices
                .iter()
                .chain(std::iter::once(&other))
                .enumerate()
            {
                let at = if row == self.selected { "▸" } else { " " };
                let mark = match self.picked.get(row) {
                    Some(true) if question.multi_select => "[x] ",
                    Some(false) if question.multi_select => "[ ] ",
                    _ => "",
                };
                if row == self.selected {
                    cursor = lines.len();
                }
                let prefix = format!("{at} {mark}{}. ", row + 1);
                let style = if row == self.selected { accent } else { normal };
                push(&mut lines, &prefix, label, inner, style);
            }
            if self.typing {
                let prefix = if own_row == 0 { "❯ " } else { "  ❯ " };
                push(
                    &mut lines,
                    prefix,
                    &format!("{}▎", self.custom),
                    inner,
                    accent,
                );
                cursor = lines.len() - 1;
            }
        }
        let answered = self.answers.iter().flatten().count();
        let enter = active_text(
            if total - answered == 1 {
                "prompt.clarify.confirmAndContinue"
            } else {
                "prompt.clarify.lockAnswer"
            },
            &[],
        );
        let hint = if self.typing {
            active_text("prompt.clarify.typingHint", &[&enter])
        } else if self.questions[self.active].multi_select {
            format!(
                "{} · {}",
                active_text("prompt.clarify.toggle", &[]),
                active_text("prompt.clarify.hint", &[&enter])
            )
        } else {
            active_text("prompt.clarify.hint", &[&enter])
        };
        push(
            &mut lines,
            "",
            &format!("{answered}/{total} · {hint}"),
            inner,
            muted,
        );

        let height = u16::try_from(lines.len() + 2)
            .unwrap_or(u16::MAX)
            .min(area.height);
        let visible = usize::from(height.saturating_sub(2));
        let offset = (cursor + 1).saturating_sub(visible);
        let rect = centered(area, width, height);
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines)
                .style(normal)
                .block(Block::bordered().border_style(Style::default().fg(colors.secondary)))
                .scroll((u16::try_from(offset).unwrap_or(u16::MAX), 0)),
            rect,
        );
    }
}

// ---------------------------------------------------------------------------
// Approval overlay
// ---------------------------------------------------------------------------

/// Command lines shown per page in the approval preview.
const CMD_PREVIEW_LINES: usize = 10;

/// Split `line` into display rows of at most `width` terminal cells.
fn wrap_cells(line: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![line.to_owned()];
    }
    let mut rows = vec![String::new()];
    let mut used = 0;
    for c in line.chars() {
        let w = c.width().unwrap_or(0);
        if used > 0 && used + w > width {
            rows.push(String::new());
            used = 0;
        }
        rows.last_mut().unwrap().push(c);
        used += w;
    }
    rows
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApprovalRow {
    Once,
    Session,
    Always,
    Deny,
    Tell,
}

impl ApprovalRow {
    fn label(self) -> String {
        use crate::i18n::active_text;
        match self {
            Self::Once => active_text("prompt.approval.once", &[]),
            Self::Session => active_text("prompt.approval.session", &[]),
            Self::Always => active_text("prompt.approval.always", &[]),
            Self::Deny => active_text("prompt.approval.deny", &[]),
            Self::Tell => active_text("prompt.approval.tell", &[]),
        }
    }

    /// The answer sent back for this row; `tell` opens the instruction input.
    fn answer(self) -> Option<&'static str> {
        match self {
            Self::Once => Some("once"),
            Self::Session => Some("session"),
            Self::Always => Some("always"),
            Self::Deny => Some("deny"),
            Self::Tell => None,
        }
    }
}

pub(super) struct Approval {
    description: String,
    command: String,
    allow_permanent: bool,
    smart_denied: bool,
    /// What the "always" row remembers, e.g. `rm in /home/user/code/x`.
    remembers: Option<String>,
    selected: usize,
    page: usize,
    telling: bool,
    instruction: String,
}

impl Approval {
    pub(super) fn new(
        description: &str,
        command: &str,
        allow_permanent: bool,
        smart_denied: bool,
    ) -> Self {
        Self {
            description: description.to_owned(),
            command: command.to_owned(),
            allow_permanent,
            smart_denied,
            remembers: None,
            selected: 0,
            page: 0,
            telling: false,
            instruction: String::new(),
        }
    }

    /// Name what the "always" row remembers in its label.
    pub(super) fn remembering(mut self, remembers: Option<String>) -> Self {
        self.remembers = remembers;
        self
    }

    /// The text of a row; "always" tells what it remembers.
    fn row_label(&self, row: ApprovalRow) -> String {
        match (&self.remembers, row) {
            (Some(remembers), ApprovalRow::Always) => format!("{}: {remembers}", row.label()),
            _ => row.label(),
        }
    }

    /// The visible rows: the backend's choices plus "tell" wherever Deny is.
    fn rows(&self) -> Vec<ApprovalRow> {
        let mut rows = if self.smart_denied {
            vec![ApprovalRow::Once, ApprovalRow::Deny]
        } else if self.allow_permanent {
            vec![
                ApprovalRow::Once,
                ApprovalRow::Session,
                ApprovalRow::Always,
                ApprovalRow::Deny,
            ]
        } else {
            vec![ApprovalRow::Once, ApprovalRow::Session, ApprovalRow::Deny]
        };
        if rows.contains(&ApprovalRow::Deny) {
            rows.push(ApprovalRow::Tell);
        }
        rows
    }

    /// `(start, end, pages)` of the command preview for the current page.
    fn command_page(&self) -> (usize, usize, usize) {
        let total = self.command.lines().count().max(1);
        let pages = total.div_ceil(CMD_PREVIEW_LINES);
        let start = (self.page % pages) * CMD_PREVIEW_LINES;
        (start, (start + CMD_PREVIEW_LINES).min(total), pages)
    }

    fn choose(&mut self, row: ApprovalRow) -> OverlayResult {
        match row.answer() {
            Some(answer) => OverlayResult::Pick(answer.to_owned()),
            None => {
                if let Some(index) = self.rows().iter().position(|row| *row == ApprovalRow::Tell) {
                    self.selected = index;
                }
                self.telling = true;
                OverlayResult::Continue
            }
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> OverlayResult {
        if self.telling {
            return match key.code {
                KeyCode::Esc => {
                    self.telling = false;
                    OverlayResult::Continue
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    OverlayResult::Pick("deny".to_owned())
                }
                KeyCode::Enter => {
                    let instruction = self.instruction.trim().to_owned();
                    if instruction.is_empty() {
                        self.telling = false;
                        OverlayResult::Continue
                    } else {
                        OverlayResult::Tell(instruction)
                    }
                }
                KeyCode::Backspace => {
                    if let Some((index, _)) = self.instruction.grapheme_indices(true).next_back() {
                        self.instruction.truncate(index);
                    }
                    OverlayResult::Continue
                }
                KeyCode::Char(c)
                    if !c.is_control() && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    self.instruction.push(c);
                    OverlayResult::Continue
                }
                _ => OverlayResult::Continue,
            };
        }
        let rows = self.rows();
        match key.code {
            KeyCode::Esc => OverlayResult::Pick("deny".to_owned()),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                OverlayResult::Pick("deny".to_owned())
            }
            KeyCode::Char(digit @ '1'..='9') => {
                let index = digit as usize - '1' as usize;
                match rows.get(index).copied() {
                    Some(row) => self.choose(row),
                    None => OverlayResult::Continue,
                }
            }
            KeyCode::Enter => match rows.get(self.selected).copied() {
                Some(row) => self.choose(row),
                None => OverlayResult::Continue,
            },
            KeyCode::Char('v' | 'V') => {
                self.page += 1;
                OverlayResult::Continue
            }
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                OverlayResult::Continue
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(rows.len().saturating_sub(1));
                OverlayResult::Continue
            }
            _ => OverlayResult::Continue,
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        if self.telling {
            self.instruction
                .extend(text.chars().filter(|c| !c.is_control()));
        }
    }

    pub(super) fn render(&self, frame: &mut Frame, theme: &Theme) {
        let area = frame.area();
        let width = area
            .width
            .saturating_sub(6)
            .clamp(MIN_WIDTH, MAX_WIDTH)
            .min(area.width);
        let colors = theme.colors.to_ratatui_colors();
        let warn = Style::default().fg(colors.warning);
        let title = warn.add_modifier(Modifier::BOLD);
        let normal = Style::default().fg(colors.foreground).bg(colors.background);
        let muted = Style::default().fg(colors.secondary);
        let label = Style::default().fg(colors.primary);

        let rows = self.rows();
        let command_lines: Vec<&str> = self.command.lines().collect();
        let (start, end, pages) = self.command_page();
        let mut lines = vec![Line::styled(
            format!(
                "{} · {}",
                crate::i18n::active_text("prompt.approval.title", &[]),
                self.description
            ),
            title,
        )];
        for line in command_lines.iter().skip(start).take(end - start) {
            // Wrap long lines so the popup height matches what is drawn.
            let wrap = width.saturating_sub(3) as usize;
            for row in wrap_cells(line, wrap) {
                lines.push(Line::styled(format!(" {}", row), normal));
            }
        }
        if pages > 1 {
            let start_arg = (start + 1).to_string();
            let end_arg = end.to_string();
            let total_arg = command_lines.len().to_string();
            let args = [start_arg.as_str(), end_arg.as_str(), total_arg.as_str()];
            let key = if end < command_lines.len() {
                "prompt.approval.pageMore"
            } else {
                "prompt.approval.pageEnd"
            };
            lines.push(Line::styled(crate::i18n::active_text(key, &args), warn));
        }
        lines.push(Line::from(""));
        for (index, row) in rows.iter().enumerate() {
            let selected = index == self.selected;
            let marker = if selected { "▸ " } else { "  " };
            lines.push(Line::styled(
                format!("{}{}. {}", marker, index + 1, self.row_label(*row)),
                if selected { title } else { normal },
            ));
        }
        if self.telling {
            lines.push(Line::from(vec![
                Span::styled("  > ", label),
                Span::styled(self.instruction.clone(), normal),
                Span::styled("▎", label),
            ]));
        }
        lines.push(Line::styled(
            if self.telling {
                crate::i18n::active_text("prompt.approval.tellHint", &[])
            } else {
                format!(
                    "↑/↓ select · Enter confirm · 1-{} quick pick · Esc/Ctrl+C deny",
                    rows.len()
                )
            },
            muted,
        ));

        let height = (lines.len() as u16 + 2).clamp(5, area.height.max(5));
        let rect = centered(area, width, height);
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines)
                .style(normal)
                .block(
                    Block::bordered()
                        .border_type(BorderType::Double)
                        .border_style(warn),
                )
                .wrap(Wrap { trim: false }),
            rect,
        );
    }
}

// ---------------------------------------------------------------------------
// Masked input overlay
// ---------------------------------------------------------------------------

/// One `*` per non-newline character, like the reference `mask='*'` input.
fn mask_text(value: &str) -> String {
    value
        .chars()
        .map(|c| if c == '\n' { c } else { '*' })
        .collect()
}

pub(super) struct Masked {
    label: String,
    sub: Option<String>,
    value: String,
    /// Hide the value (a secret); `false` shows it as typed (a username).
    mask: bool,
}

impl Masked {
    pub(super) fn new(label: &str, sub: Option<String>, mask: bool) -> Self {
        Self {
            label: label.to_owned(),
            sub,
            value: String::new(),
            mask,
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> OverlayResult {
        match key.code {
            KeyCode::Esc => OverlayResult::Cancel,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                OverlayResult::Cancel
            }
            KeyCode::Enter => OverlayResult::Pick(self.value.clone()),
            KeyCode::Backspace => {
                if let Some((index, _)) = self.value.grapheme_indices(true).next_back() {
                    self.value.truncate(index);
                }
                OverlayResult::Continue
            }
            KeyCode::Char(c)
                if !c.is_control() && !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.value.push(c);
                OverlayResult::Continue
            }
            _ => OverlayResult::Continue,
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        self.value
            .extend(text.chars().filter(|c| !c.is_control() || *c == '\n'));
    }

    pub(super) fn render(&self, frame: &mut Frame, theme: &Theme) {
        let area = frame.area();
        let width = area
            .width
            .saturating_sub(6)
            .clamp(MIN_WIDTH, MAX_WIDTH)
            .min(area.width);
        let colors = theme.colors.to_ratatui_colors();
        let warn = Style::default().fg(colors.warning);
        let normal = Style::default().fg(colors.foreground).bg(colors.background);
        let muted = Style::default().fg(colors.secondary);
        let label = Style::default().fg(colors.primary);

        let mut lines = vec![Line::styled(
            format!("🔐 {}", self.label),
            warn.add_modifier(Modifier::BOLD),
        )];
        if let Some(sub) = &self.sub {
            lines.push(Line::styled(format!(" {}", sub), muted));
        }
        let shown = if self.mask {
            mask_text(&self.value)
        } else {
            self.value.clone()
        };
        lines.push(Line::from(vec![
            Span::styled("> ", label),
            Span::styled(shown, normal),
            Span::styled("▎", label),
        ]));

        let height = (lines.len() as u16 + 2).clamp(4, area.height.max(4));
        let rect = centered(area, width, height);
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines)
                .style(normal)
                .block(Block::bordered().border_style(Style::default().fg(colors.secondary)))
                .wrap(Wrap { trim: false }),
            rect,
        );
    }
}

// ---------------------------------------------------------------------------
// Pager overlay
// ---------------------------------------------------------------------------

/// Wrap `line` to rows of at most `width` cells. Rows break at spaces; a word wider than a row
/// is cut by cells (never inside a character). Every row keeps the indent of its line, so a
/// wrapped list item stays aligned. A tab is 4 spaces: ratatui drops control characters, so a tab
/// would vanish from the screen and glue its two words together.
fn wrap_words(line: &str, width: usize) -> Vec<String> {
    let line = line.replace('\t', "    ");
    let indent = line.len() - line.trim_start_matches(' ').len();
    let pad = " ".repeat(indent.min(width.saturating_sub(1)));
    let room = width.saturating_sub(pad.len()).max(1);
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    for word in line.split(' ').filter(|word| !word.is_empty()) {
        for piece in wrap_cells(word, room) {
            let cells = UnicodeWidthStr::width(piece.as_str());
            if used > 0 && used + 1 + cells > room {
                rows.push(format!("{pad}{row}"));
                row.clear();
                used = 0;
            }
            if used > 0 {
                row.push(' ');
                used += 1;
            }
            row.push_str(&piece);
            used += cells;
        }
    }
    rows.push(format!("{pad}{row}"));
    rows
}

/// Scrollable read-only text (`/progress`). Esc or q closes it.
pub(super) struct Pager {
    title: String,
    lines: Vec<String>,
    /// First visible row; render clamps it when the terminal shrinks.
    scroll: Cell<usize>,
    /// Wrapped row count and body height of the last render: the scroll keys clamp against them.
    layout: Cell<(usize, usize)>,
}

impl Pager {
    pub(super) fn new(title: &str, lines: Vec<String>) -> Self {
        let total = lines.len();
        Self {
            title: title.to_owned(),
            lines,
            scroll: Cell::new(0),
            layout: Cell::new((total, VISIBLE)),
        }
    }

    fn max_scroll(&self) -> usize {
        let (total, view) = self.layout.get();
        total.saturating_sub(view)
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> OverlayResult {
        let page = self.layout.get().1.max(1);
        let max = self.max_scroll();
        let scroll = self.scroll.get().min(max);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let target = match key.code {
            KeyCode::Esc => return OverlayResult::Cancel,
            KeyCode::Char('c') if ctrl => return OverlayResult::Cancel,
            KeyCode::Char('q') if !ctrl => return OverlayResult::Cancel,
            KeyCode::Up => scroll.saturating_sub(1),
            KeyCode::Char('k') if !ctrl => scroll.saturating_sub(1),
            KeyCode::Down => scroll + 1,
            KeyCode::Char('j') if !ctrl => scroll + 1,
            KeyCode::PageUp => scroll.saturating_sub(page),
            KeyCode::PageDown => scroll + page,
            _ => return OverlayResult::Continue,
        };
        self.scroll.set(target.min(max));
        OverlayResult::Continue
    }

    pub(super) fn render(&self, frame: &mut Frame, theme: &Theme) {
        self.render_in(frame, frame.area(), theme);
    }

    /// Draw inside `area` only: the popup never grows past it.
    fn render_in(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let width = area
            .width
            .saturating_sub(6)
            .clamp(MIN_WIDTH, MAX_WIDTH)
            .min(area.width);
        let inner = usize::from(width.saturating_sub(2));
        let rows: Vec<String> = self
            .lines
            .iter()
            .flat_map(|line| wrap_words(line, inner))
            .collect();
        let keys = wrap_words(&crate::i18n::active_text("plan.progress.keys", &[]), inner);
        // Borders (2), the title row and the key hint stay; the rest holds the text.
        let chrome = 3 + keys.len();
        let room = usize::from(area.height).saturating_sub(chrome);
        let scrollable = rows.len() > room;
        // A scrolled view spends one row on the position.
        let body = if scrollable {
            room.saturating_sub(1)
        } else {
            rows.len()
        };
        let max = rows.len().saturating_sub(body);
        let scroll = self.scroll.get().min(max);
        self.scroll.set(scroll);
        self.layout.set((rows.len(), body));

        let colors = theme.colors.to_ratatui_colors();
        let title = Style::default().fg(colors.primary);
        let normal = Style::default().fg(colors.foreground).bg(colors.background);
        let muted = Style::default().fg(colors.secondary);
        let mut lines = vec![Line::styled(self.title.as_str(), title)];
        lines.extend(
            rows.iter()
                .skip(scroll)
                .take(body)
                .map(|row| Line::styled(row.as_str(), normal)),
        );
        if scrollable && room > 0 {
            let last = (scroll + body).min(rows.len());
            lines.push(Line::styled(
                format!("{}-{}/{}", scroll + 1, last, rows.len()),
                muted,
            ));
        }
        lines.extend(keys.iter().map(|row| Line::styled(row.as_str(), muted)));
        let height = (lines.len() as u16 + 2).min(area.height);
        let rect = centered(area, width, height);
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines)
                .style(normal)
                .block(Block::bordered().border_style(Style::default().fg(colors.secondary))),
            rect,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::Event;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn menu(new_session: bool) -> Menu {
        Menu::with_values(
            "Select model",
            vec![
                "* alpha:one".to_owned(),
                "● beta:two".to_owned(),
                "● gamma:three".to_owned(),
            ],
            vec![
                "alpha:one".to_owned(),
                "beta:two".to_owned(),
                "gamma:three".to_owned(),
            ],
        )
        .with_new_session(new_session)
    }

    fn type_text(menu: &mut Menu, text: &str) {
        for c in text.chars() {
            menu.key(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn enter_picks_the_selected_value_not_the_display_row() {
        let mut menu = menu(false);
        assert_eq!(menu.key(key(KeyCode::Down)), MenuResult::Continue);
        assert_eq!(
            menu.key(key(KeyCode::Enter)),
            MenuResult::Pick("beta:two".to_owned())
        );
    }

    #[test]
    fn esc_cancels_without_a_pick() {
        let mut menu = menu(false);
        assert_eq!(menu.key(key(KeyCode::Esc)), MenuResult::Cancel);
    }

    #[test]
    fn filter_narrows_rows_and_esc_clears_it_before_closing() {
        let mut menu = menu(false);
        type_text(&mut menu, "gam");
        assert_eq!(menu.matches(), vec![2]);
        assert_eq!(menu.key(key(KeyCode::Esc)), MenuResult::Continue);
        assert_eq!(menu.matches().len(), 3);
        assert_eq!(menu.key(key(KeyCode::Esc)), MenuResult::Cancel);
    }

    #[test]
    fn backspace_and_ctrl_u_edit_the_filter() {
        let mut menu = menu(false);
        type_text(&mut menu, "beta");
        assert_eq!(menu.matches(), vec![1]);
        menu.key(key(KeyCode::Backspace));
        assert_eq!(menu.filter, "bet");
        menu.key(ctrl('u'));
        assert!(menu.filter.is_empty());
    }

    #[test]
    fn enter_picks_inside_the_filtered_rows() {
        let mut menu = menu(false);
        type_text(&mut menu, "gamma");
        assert_eq!(
            menu.key(key(KeyCode::Enter)),
            MenuResult::Pick("gamma:three".to_owned())
        );
    }

    #[test]
    fn ctrl_n_returns_the_new_session_sentinel_only_when_enabled() {
        let mut enabled = menu(true);
        assert_eq!(
            enabled.key(ctrl('n')),
            MenuResult::Pick(NEW_SESSION.to_owned())
        );
        let mut disabled = menu(false);
        assert_eq!(disabled.key(ctrl('n')), MenuResult::Continue);
    }

    #[test]
    fn session_switcher_clamps_wider_than_a_command_menu() {
        assert_eq!(menu(false).overlay_width(200), 90);
        let sessions = menu(true).with_width_range(64, 128);
        assert_eq!(sessions.overlay_width(200), 128);
        assert_eq!(sessions.overlay_width(70), 64);
        assert_eq!(sessions.overlay_width(50), 50);
    }

    fn question(text: &str, multi_select: bool) -> Question {
        Question {
            question: text.to_owned(),
            choices: vec!["red".into(), "green".into(), "blue".into()],
            multi_select,
        }
    }

    /// The clarify form of `questions`, driven by `codes`; the last key's result.
    fn clarify_keys(questions: &[Question], codes: &[KeyCode]) -> OverlayResult {
        let mut overlay = Prompt::with_clarify(questions).0.overlay();
        let mut result = OverlayResult::Continue;
        for code in codes {
            assert_eq!(result, OverlayResult::Continue, "answered too early");
            result = overlay.key(key(*code));
        }
        result
    }

    fn picked(json: &str) -> OverlayResult {
        OverlayResult::Pick(json.to_owned())
    }

    #[test]
    fn clarify_fourth_row_takes_an_own_answer() {
        use KeyCode::{Char, Down, Enter};
        let one = [question("Colour?", false)];
        assert_eq!(
            clarify_keys(&one, &[Down, Down, Down, Enter, Char('x'), Enter]),
            picked(r#"[["x"]]"#)
        );
        // Typing without a move to the row starts the own answer too.
        assert_eq!(
            clarify_keys(&one, &[Char('p'), Char('2'), Enter]),
            picked(r#"[["p2"]]"#)
        );
    }

    #[test]
    fn clarify_digits_pick_the_labelled_choice() {
        use KeyCode::{Char, Enter};
        let one = [question("Colour?", false)];
        assert_eq!(clarify_keys(&one, &[Char('2')]), picked(r#"[["green"]]"#));
        assert_eq!(
            clarify_keys(&one, &[Char('4'), Char('o'), Char('k'), Enter]),
            picked(r#"[["ok"]]"#)
        );
    }

    #[test]
    fn clarify_tab_answers_two_questions_in_order() {
        use KeyCode::{BackTab, Char, Tab};
        let two = [question("First?", false), question("Second?", false)];
        assert_eq!(
            clarify_keys(&two, &[Tab, Char('1'), Char('3')]),
            picked(r#"[["blue"],["red"]]"#)
        );
        assert_eq!(
            clarify_keys(&two, &[BackTab, Char('2'), Char('1')]),
            picked(r#"[["red"],["green"]]"#)
        );
    }

    #[test]
    fn clarify_multi_select_returns_every_toggled_choice() {
        use KeyCode::{Char, Down, Enter};
        let one = [question("Colours?", true)];
        assert_eq!(
            clarify_keys(&one, &[Char(' '), Down, Down, Char(' '), Enter]),
            picked(r#"[["red","blue"]]"#)
        );
        assert_eq!(
            clarify_keys(&one, &[Char('2'), Char('4'), Char('x'), Enter]),
            picked(r#"[["green","x"]]"#)
        );
        assert_eq!(clarify_keys(&one, &[Enter]), picked(r#"[["red"]]"#));
    }

    #[test]
    fn clarify_shows_every_line_of_a_long_question_on_40_columns() {
        let words: Vec<String> = (0..25).map(|n| format!("word{n:02}q")).collect();
        let text = words.join(" ");
        assert!(text.len() >= 190);
        let overlay = Prompt::with_clarify(&[question(&text, false)]).0.overlay();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 30)).unwrap();
        let frame = terminal
            .draw(|frame| overlay.render(frame, &Theme::default_theme()))
            .unwrap();
        let screen: String = frame
            .buffer
            .content
            .chunks(40)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
            .collect();
        for word in &words {
            assert!(
                screen.contains(word),
                "{word} is not on the screen:\n{screen}"
            );
        }
        for row in ["red", "green", "blue", "Other"] {
            assert!(
                screen.contains(row),
                "{row} is not on the screen:\n{screen}"
            );
        }
    }

    #[tokio::test]
    async fn a_closed_clarify_form_tells_the_model_it_was_cancelled() {
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let stream = StreamHandle::from(sender);
        let questions = [question("Colour?", false)];
        let (reply, ()) = tokio::join!(ClarifyBackend::ask_all(&stream, &questions), async {
            let Some(Event::Prompt(prompt)) = events.recv().await else {
                panic!("no prompt was sent");
            };
            prompt.finish(None);
        });
        let reply: serde_json::Value =
            serde_json::from_str(&reply.expect("not a tool error")).expect("the reply is JSON");
        assert_eq!(reply["outcome"], "cancelled");
        assert_eq!(reply["responses"][0]["question"], "Colour?");
        assert!(reply["responses"][0]["user_response"].is_null());
    }

    #[test]
    fn free_text_menu_still_accepts_typed_answers() {
        let mut menu = Menu::with_values("Question", Vec::new(), Vec::new());
        type_text(&mut menu, "yes");
        menu.key(key(KeyCode::Backspace));
        assert_eq!(
            menu.key(key(KeyCode::Enter)),
            MenuResult::Pick("ye".to_owned())
        );
    }

    fn approval(command: &str) -> Approval {
        Approval::new("run shell command", command, true, false)
    }

    #[test]
    fn approval_labels_follow_the_active_language() {
        crate::i18n::set_active_language("ru");
        assert_eq!(ApprovalRow::Once.label(), "Разрешить один раз");
        assert_eq!(ApprovalRow::Deny.label(), "Отклонить");
        crate::i18n::set_active_language("en");
        assert_eq!(ApprovalRow::Once.label(), "Allow once");
    }

    #[test]
    fn approval_rows_follow_backend_permissions() {
        assert_eq!(
            approval("ls").rows(),
            vec![
                ApprovalRow::Once,
                ApprovalRow::Session,
                ApprovalRow::Always,
                ApprovalRow::Deny,
                ApprovalRow::Tell
            ]
        );
        assert_eq!(
            Approval::new("d", "ls", false, false).rows(),
            vec![
                ApprovalRow::Once,
                ApprovalRow::Session,
                ApprovalRow::Deny,
                ApprovalRow::Tell
            ]
        );
        assert_eq!(
            Approval::new("d", "ls", true, true).rows(),
            vec![ApprovalRow::Once, ApprovalRow::Deny, ApprovalRow::Tell]
        );
    }

    #[test]
    fn approval_digits_pick_the_labelled_choice() {
        let mut prompt = approval("sudo rm -r x");
        assert_eq!(
            prompt.key(key(KeyCode::Char('2'))),
            OverlayResult::Pick("session".to_owned())
        );
        // A digit past the last row does nothing.
        let mut prompt = approval("sudo rm -r x");
        assert_eq!(prompt.key(key(KeyCode::Char('9'))), OverlayResult::Continue);
    }

    #[test]
    fn approval_esc_and_ctrl_c_deny() {
        let mut approval = approval("sudo rm -r x");
        assert_eq!(
            approval.key(key(KeyCode::Esc)),
            OverlayResult::Pick("deny".to_owned())
        );
        assert_eq!(
            approval.key(ctrl('c')),
            OverlayResult::Pick("deny".to_owned())
        );
    }

    #[test]
    fn approval_enter_confirms_the_selection() {
        let mut approval = approval("sudo rm -r x");
        assert_eq!(approval.key(key(KeyCode::Down)), OverlayResult::Continue);
        assert_eq!(
            approval.key(key(KeyCode::Enter)),
            OverlayResult::Pick("session".to_owned())
        );
    }

    #[test]
    fn approval_wraps_long_lines_by_display_width() {
        assert_eq!(wrap_cells("abcdef", 4), vec!["abcd", "ef"]);
        // Wide cells count as two columns and are never split.
        assert_eq!(wrap_cells("中a", 2), vec!["中", "a"]);
        assert_eq!(wrap_cells("", 4), vec![String::new()]);
        assert_eq!(wrap_cells("abcdef", 0), vec!["abcdef"]);
    }

    #[test]
    fn approval_v_pages_a_long_command_and_wraps() {
        let command = (1..=25)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut approval = Approval::new("d", &command, true, false);
        assert_eq!(approval.command_page(), (0, 10, 3));
        approval.key(key(KeyCode::Char('v')));
        assert_eq!(approval.command_page(), (10, 20, 3));
        approval.key(key(KeyCode::Char('V')));
        assert_eq!(approval.command_page(), (20, 25, 3));
        approval.key(key(KeyCode::Char('v')));
        assert_eq!(approval.command_page(), (0, 10, 3));
    }

    #[test]
    fn approval_tell_mode_returns_the_instruction() {
        let mut approval = approval("sudo rm -r x");
        assert_eq!(
            approval.key(key(KeyCode::Char('5'))),
            OverlayResult::Continue
        );
        assert!(approval.telling);
        for c in "use ls".chars() {
            approval.key(key(KeyCode::Char(c)));
        }
        assert_eq!(
            approval.key(key(KeyCode::Enter)),
            OverlayResult::Tell("use ls".to_owned())
        );
    }

    #[test]
    fn approval_tell_esc_goes_back_and_empty_enter_closes() {
        let mut approval = approval("sudo rm -r x");
        approval.key(key(KeyCode::Char('5')));
        assert_eq!(approval.key(key(KeyCode::Esc)), OverlayResult::Continue);
        assert!(!approval.telling);
        approval.key(key(KeyCode::Char('5')));
        assert_eq!(approval.key(key(KeyCode::Enter)), OverlayResult::Continue);
        assert!(!approval.telling);
    }

    #[test]
    fn masked_text_hides_everything_but_newlines() {
        assert_eq!(mask_text("abc\ndef"), "***\n***");
        assert_eq!(mask_text(""), "");
    }

    #[test]
    fn masked_enter_returns_the_typed_value() {
        let mut masked = Masked::new("sudo password required", None, true);
        for c in "hunter2".chars() {
            masked.key(key(KeyCode::Char(c)));
        }
        masked.key(key(KeyCode::Backspace));
        assert_eq!(
            masked.key(key(KeyCode::Enter)),
            OverlayResult::Pick("hunter".to_owned())
        );
    }

    #[test]
    fn masked_esc_and_ctrl_c_cancel() {
        let mut masked = Masked::new("sudo password required", None, true);
        assert_eq!(masked.key(key(KeyCode::Esc)), OverlayResult::Cancel);
        assert_eq!(masked.key(ctrl('c')), OverlayResult::Cancel);
    }

    /// The question of a command that runs in `/work/a`.
    fn request(command: &str) -> ApprovalRequest {
        ApprovalRequest {
            command: command.to_owned(),
            description: "run shell command".to_owned(),
            folder: std::path::PathBuf::from("/work/a"),
            prefixes: hermes_tools::approval::always_prefixes(command),
        }
    }

    #[tokio::test]
    async fn require_approval_false_asks_no_question() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let backend = TuiApproval {
            stream: StreamHandle::from(tx),
            require_approval: Arc::new(AtomicBool::new(false)),
            allow_permanent: Arc::new(AtomicBool::new(true)),
        };
        assert_eq!(
            backend.confirm(&request("sudo x")).await,
            ApprovalChoice::Once
        );
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn approval_answer_round_trips_through_the_prompt() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let backend = TuiApproval {
            stream: StreamHandle::from(tx),
            require_approval: Arc::new(AtomicBool::new(true)),
            allow_permanent: Arc::new(AtomicBool::new(true)),
        };
        let task = tokio::spawn(async move { backend.confirm(&request("sudo x")).await });
        let Event::Prompt(prompt) = rx.recv().await.expect("approval prompt") else {
            panic!("expected an approval prompt");
        };
        prompt.finish(Some("always".to_owned()));
        assert_eq!(task.await.expect("approval task"), ApprovalChoice::Always);
    }

    #[tokio::test]
    async fn approval_prompt_follows_config_and_policy() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let backend = TuiApproval {
            stream: StreamHandle::from(tx),
            require_approval: Arc::new(AtomicBool::new(true)),
            allow_permanent: Arc::new(AtomicBool::new(false)),
        };
        // A denied-policy command keeps once/deny, and no "always" is offered.
        let task = tokio::spawn(async move { backend.confirm(&request("rm -rf /")).await });
        let Event::Prompt(prompt) = rx.recv().await.expect("approval prompt") else {
            panic!("expected an approval prompt");
        };
        let Overlay::Approval(approval) = prompt.overlay() else {
            panic!("expected an approval overlay");
        };
        assert_eq!(
            approval.rows(),
            vec![ApprovalRow::Once, ApprovalRow::Deny, ApprovalRow::Tell]
        );
        prompt.finish(Some("deny".to_owned()));
        assert_eq!(task.await.expect("approval task"), ApprovalChoice::Deny);
    }

    #[tokio::test]
    async fn tui_always_label_names_the_prefix_and_folder() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let backend = TuiApproval {
            stream: StreamHandle::from(tx),
            require_approval: Arc::new(AtomicBool::new(true)),
            allow_permanent: Arc::new(AtomicBool::new(true)),
        };
        let task =
            tokio::spawn(async move { backend.confirm(&request("cd /x && rm -rf /tmp/x")).await });
        let Event::Prompt(prompt) = rx.recv().await.expect("approval prompt") else {
            panic!("expected an approval prompt");
        };
        let Overlay::Approval(approval) = prompt.overlay() else {
            panic!("expected an approval overlay");
        };
        assert!(approval.rows().contains(&ApprovalRow::Always));
        let label = approval.row_label(ApprovalRow::Always);
        assert!(label.ends_with(": cd, rm in /work/a"), "{label}");
        // The other rows keep their plain label.
        assert!(!approval.row_label(ApprovalRow::Once).contains("/work/a"));
        // The overlay draws the row with it.
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 24)).unwrap();
        let frame = terminal
            .draw(|frame| approval.render(frame, &Theme::default_theme()))
            .unwrap();
        let screen: Vec<String> = frame
            .buffer
            .content
            .chunks(120)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect();
        assert!(screen_has(&screen, ": cd, rm in /work/a"), "{screen:#?}");
        prompt.finish(Some("always".to_owned()));
        assert_eq!(task.await.expect("approval task"), ApprovalChoice::Always);
    }

    #[tokio::test]
    async fn tui_offers_no_always_when_nothing_can_be_remembered() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let backend = TuiApproval {
            stream: StreamHandle::from(tx),
            require_approval: Arc::new(AtomicBool::new(true)),
            allow_permanent: Arc::new(AtomicBool::new(true)),
        };
        let mut nothing = request("sudo x");
        nothing.prefixes.clear();
        let task = tokio::spawn(async move { backend.confirm(&nothing).await });
        let Event::Prompt(prompt) = rx.recv().await.expect("approval prompt") else {
            panic!("expected an approval prompt");
        };
        let Overlay::Approval(approval) = prompt.overlay() else {
            panic!("expected an approval overlay");
        };
        assert!(!approval.rows().contains(&ApprovalRow::Always));
        prompt.finish(Some("deny".to_owned()));
        assert_eq!(task.await.expect("approval task"), ApprovalChoice::Deny);
    }

    #[tokio::test]
    async fn tui_offers_no_always_for_a_line_with_a_redirection_or_substitution() {
        // No rule ever allows such a line: the button would save a rule that changes nothing.
        for command in [
            "sudo make test 2>&1 | tail",
            "rm -rf build > log",
            "sudo echo $(id)",
            "sudo echo `id`",
            "sudo diff <(a) b",
        ] {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let backend = TuiApproval {
                stream: StreamHandle::from(tx),
                require_approval: Arc::new(AtomicBool::new(true)),
                allow_permanent: Arc::new(AtomicBool::new(true)),
            };
            let task = tokio::spawn(async move { backend.confirm(&request(command)).await });
            let Event::Prompt(prompt) = rx.recv().await.expect("approval prompt") else {
                panic!("expected an approval prompt");
            };
            let Overlay::Approval(approval) = prompt.overlay() else {
                panic!("expected an approval overlay");
            };
            assert!(!approval.rows().contains(&ApprovalRow::Always), "{command}");
            prompt.finish(Some("deny".to_owned()));
            assert_eq!(task.await.expect("approval task"), ApprovalChoice::Deny);
        }
    }

    fn rows_text(count: usize) -> Vec<String> {
        (1..=count).map(|n| format!("row {n:02}")).collect()
    }

    /// Draws `pager` inside `area` of a `width`×`height` screen whose free cells hold `·`;
    /// returns the screen rows.
    fn draw_pager(pager: &Pager, width: u16, height: u16, area: Rect) -> Vec<String> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        let frame = terminal
            .draw(|frame| {
                let fill = vec![Line::raw("·".repeat(usize::from(width))); usize::from(height)];
                frame.render_widget(Paragraph::new(fill), frame.area());
                pager.render_in(frame, area, &Theme::default_theme());
            })
            .unwrap();
        frame
            .buffer
            .content
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect()
    }

    fn screen_has(screen: &[String], text: &str) -> bool {
        screen.iter().any(|row| row.contains(text))
    }

    /// Every cell outside `area` still holds the fill.
    fn assert_untouched_outside(screen: &[String], area: Rect) {
        for (y, row) in screen.iter().enumerate() {
            for (x, symbol) in row.chars().enumerate() {
                let inside = (area.x as usize..(area.x + area.width) as usize).contains(&x)
                    && (area.y as usize..(area.y + area.height) as usize).contains(&y);
                assert!(inside || symbol == '·', "cell {x},{y} is drawn outside");
            }
        }
    }

    #[test]
    fn pager_scroll_stops_at_both_ends() {
        let mut pager = Pager::new("Plan", rows_text(30));
        let area = Rect::new(0, 0, 100, 12);
        let screen = draw_pager(&pager, 100, 12, area);
        assert!(screen_has(&screen, "row 01"));
        assert!(!screen_has(&screen, "row 30"));

        // Up at the top stays at the top.
        pager.key(key(KeyCode::Up));
        pager.key(key(KeyCode::Char('k')));
        pager.key(key(KeyCode::PageUp));
        assert_eq!(pager.scroll.get(), 0);

        // One step down and one back; a page moves by the body height.
        pager.key(key(KeyCode::Char('j')));
        assert_eq!(pager.scroll.get(), 1);
        pager.key(key(KeyCode::Down));
        pager.key(key(KeyCode::Up));
        assert_eq!(pager.scroll.get(), 1);
        pager.key(key(KeyCode::PageUp));
        let page = pager.layout.get().1;
        pager.key(key(KeyCode::PageDown));
        assert_eq!(pager.scroll.get(), page);

        // Far past the end stops on the last row, which is then on the screen.
        for _ in 0..100 {
            pager.key(key(KeyCode::PageDown));
            pager.key(key(KeyCode::Down));
        }
        let max = pager.max_scroll();
        assert!(max > 0);
        assert_eq!(pager.scroll.get(), max);
        let screen = draw_pager(&pager, 100, 12, area);
        assert!(screen_has(&screen, "row 30"));
        assert!(!screen_has(&screen, "row 01"));

        // And far past the start stops on the first row.
        for _ in 0..100 {
            pager.key(key(KeyCode::PageUp));
            pager.key(key(KeyCode::Char('k')));
        }
        assert_eq!(pager.scroll.get(), 0);
        let screen = draw_pager(&pager, 100, 12, area);
        assert!(screen_has(&screen, "row 01"));
    }

    #[test]
    fn pager_short_text_does_not_scroll() {
        let mut pager = Pager::new("Plan", rows_text(3));
        let screen = draw_pager(&pager, 100, 20, Rect::new(0, 0, 100, 20));
        assert!(screen_has(&screen, "row 03"));
        pager.key(key(KeyCode::Down));
        pager.key(key(KeyCode::PageDown));
        assert_eq!(pager.scroll.get(), 0);
    }

    #[test]
    fn pager_esc_q_and_ctrl_c_close_and_other_keys_stay() {
        let mut pager = Pager::new("Plan", rows_text(3));
        assert_eq!(pager.key(key(KeyCode::Esc)), OverlayResult::Cancel);
        assert_eq!(pager.key(key(KeyCode::Char('q'))), OverlayResult::Cancel);
        assert_eq!(pager.key(ctrl('c')), OverlayResult::Cancel);
        assert_eq!(pager.key(key(KeyCode::Enter)), OverlayResult::Continue);
        assert_eq!(pager.key(key(KeyCode::Char('x'))), OverlayResult::Continue);
        assert_eq!(pager.key(ctrl('q')), OverlayResult::Continue);
    }

    #[test]
    fn wrap_words_breaks_at_spaces_and_keeps_the_indent() {
        assert_eq!(
            wrap_words("  1. aaa bbb ccc", 10),
            vec!["  1. aaa", "  bbb ccc"]
        );
        assert_eq!(wrap_words("", 10), vec![String::new()]);
        // A word wider than a row is cut by cells, and no row is wider than the width.
        let rows = wrap_words("переопределённый", 5);
        assert!(rows.len() > 1);
        assert!(rows
            .iter()
            .all(|row| UnicodeWidthStr::width(row.as_str()) <= 5));
        assert_eq!(rows.concat(), "переопределённый");
        // A wide character is never split.
        let rows = wrap_words("日本語日本語", 5);
        assert!(rows
            .iter()
            .all(|row| UnicodeWidthStr::width(row.as_str()) <= 5));
        assert_eq!(rows.concat(), "日本語日本語");
    }

    #[test]
    fn wrap_words_turns_a_tab_into_spaces_instead_of_dropping_it() {
        // Ratatui drops a control character, so "a\tb" would show as "ab".
        assert_eq!(wrap_words("a\tb", 10), vec!["a b"]);
        // A tab-indented sub-item keeps its indent (4 cells per tab).
        assert_eq!(wrap_words("\tsub item", 20), vec!["    sub item"]);
        assert_eq!(wrap_words("\t\tx", 20), vec!["        x"]);
    }

    #[test]
    fn pager_wraps_russian_text_whole_words_inside_the_area() {
        let lines = vec![
            "Последнее ревью: нужны правки, раунд 2".to_owned(),
            "  3. Подключить команду к оверлею прогресса".to_owned(),
            "Процент считает отмеченные пункты.".to_owned(),
        ];
        let pager = Pager::new("Прогресс плана", lines.clone());
        let area = Rect::new(3, 2, 34, 18);
        let screen = draw_pager(&pager, 40, 22, area);
        assert_untouched_outside(&screen, area);
        // Every word of the source stands whole on one screen row.
        for word in lines.iter().flat_map(|line| line.split_whitespace()) {
            assert!(screen_has(&screen, word), "{word} is split or missing");
        }
        // The list item keeps its indent on the wrapped row.
        assert!(screen_has(&screen, "│  3. Подключить"));
    }

    #[test]
    fn pager_never_draws_outside_a_tiny_area() {
        let pager = Pager::new("Plan", rows_text(30));
        for width in 0..=45u16 {
            for height in 0..=7u16 {
                let area = Rect::new(2, 1, width, height);
                let screen = draw_pager(&pager, 50, 10, area);
                assert_untouched_outside(&screen, area);
            }
        }
    }

    #[tokio::test]
    async fn show_pager_returns_when_the_overlay_closes() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let stream = StreamHandle::from(tx);
        let task = tokio::spawn(async move { stream.show_pager("Plan", rows_text(2)).await });
        let Event::Prompt(prompt) = rx.recv().await.expect("pager prompt") else {
            panic!("expected a prompt");
        };
        let Overlay::Pager(pager) = prompt.overlay() else {
            panic!("expected a pager overlay");
        };
        assert_eq!(pager.title, "Plan");
        assert_eq!(pager.lines, rows_text(2));
        assert!(!task.is_finished());
        prompt.finish(None);
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("show_pager returns after the close")
            .expect("show_pager task");
    }

    #[test]
    fn a_text_of_the_topic_answers_a_question_and_approves_no_command() {
        // A command is never approved by a text, also not by the word of an approval.
        for word in ["yes", "да", "once", "always", "session", "1"] {
            let (prompt, _) = Prompt::with_approval("delete", "rm -rf x", true, false, None);
            assert_eq!(prompt.topic_answer(word), Some(("deny".to_owned(), true)));
        }

        let answer = |questions: &[Question], text: &str| {
            let (prompt, _) = Prompt::with_clarify(questions);
            let (answer, tell) = prompt.topic_answer(text).unwrap();
            assert!(!tell);
            serde_json::from_str::<Vec<Option<Vec<String>>>>(&answer).unwrap()
        };
        let one = [question("Which colour?", false)];
        // The text of a choice in another case is that choice.
        assert_eq!(answer(&one, " GREEN "), [Some(vec!["green".to_owned()])]);
        // A text that is no choice stays the text: no choice is picked for the person.
        assert_eq!(
            answer(&one, "purple, please"),
            [Some(vec!["purple, please".to_owned()])]
        );
        assert_eq!(answer(&one, "2"), [Some(vec!["2".to_owned()])]);
        // One message answers the whole form.
        let two = [question("Colour?", false), question("Colours?", true)];
        assert_eq!(answer(&two, "red"), vec![Some(vec!["red".to_owned()]); 2]);

        // A menu, a secret and a page of text take no answer from the topic.
        let choices = ["a".to_owned()];
        let (menu, _) = Prompt::with_values("Pick", &choices, &choices, false);
        assert_eq!(menu.topic_answer("a"), None);
        let (pager, _) = Prompt::with_pager("Plan", vec!["row".into()]);
        assert_eq!(pager.topic_answer("q"), None);
    }
}
