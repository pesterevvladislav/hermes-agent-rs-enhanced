//! What the agent did, as rows: one row per tool call, the answer block with its bars, the
//! reasoning that stays after a turn. The running turn and the settled history build a tool row
//! with the same function, so a turn does not change its look when it settles.

use std::collections::HashMap;
use std::time::Duration;

use hermes_core::{Message, MessageRole, ToolCall};
use hermes_intelligence::display::{tool_row, tool_seconds, ToolRow};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;

use super::super::images::Previewer;
use super::super::{LiveTool, ToolOutputSection, TuiState};
use super::{clean, markdown, plain_lines, push_lines, truncate_chars, wrap, Links, Palette};

/// Cells of a bar line. A bar is drawn clipped to the window, so it is as wide as the window at
/// any size and needs no new layout after a resize (which a scrollback row could not get).
const BAR_CELLS: usize = 1024;
/// Longest reasoning that stays on the screen after a turn, in lines.
const REASONING_PREVIEW_LINES: usize = 10;
/// A running call shows the time instead of the spinner from this age on.
const TIME_AFTER: Duration = Duration::from_secs(1);

/// A line of `─` across the whole window, in the accent colour.
pub(super) fn bar(p: &Palette) -> Line<'static> {
    Line::from(Span::styled(
        "─".repeat(BAR_CELLS),
        Style::default().fg(p.colors.accent),
    ))
}

/// Whether the line is a bar. Constant time: the walk over a bar's cells would run per row.
pub(super) fn is_bar(line: &Line<'_>) -> bool {
    matches!(
        line.spans.as_slice(),
        [span] if span.content.len() == BAR_CELLS * '─'.len_utf8() && span.content.starts_with('─')
    )
}

pub(super) fn dim(p: &Palette) -> Style {
    Style::default()
        .fg(p.colors.secondary)
        .add_modifier(Modifier::DIM)
}

/// What the rows of a message batch need to know about the screen.
pub(super) struct Env<'a> {
    pub(super) p: &'a Palette,
    /// Cells of text per row.
    pub(super) width: usize,
    pub(super) previews: &'a Previewer,
    pub(super) links: &'a Links,
    pub(super) tool_icons: bool,
    pub(super) show_reasoning: bool,
    pub(super) hide_tools: bool,
    /// The messages still grow: a call of the last reply without a result is at work.
    pub(super) running: bool,
    /// Call id → (time, is_error): the messages carry neither. Empty after `/resume`.
    pub(super) outcomes: &'a HashMap<String, (Duration, bool)>,
}

/// A run of messages that settles together, with what the rows of one message need from the
/// others: the result of each call and which answer closes its turn.
pub(super) struct Batch<'a> {
    messages: &'a [Message],
    results: HashMap<&'a str, &'a Message>,
    closing: Vec<bool>,
}

impl<'a> Batch<'a> {
    pub(super) fn new(messages: &'a [Message]) -> Self {
        let results = messages
            .iter()
            .filter(|message| message.role == MessageRole::Tool)
            .filter_map(|message| Some((message.tool_call_id.as_deref()?, message)))
            .collect();
        // The last answer of a turn (up to the next user message) gets the bars; the text
        // before a tool call is only text.
        let mut closing = vec![false; messages.len()];
        let mut last_answer = None;
        for (index, message) in messages.iter().enumerate() {
            match message.role {
                MessageRole::User => {
                    if let Some(answer) = last_answer.take() {
                        closing[answer] = true;
                    }
                }
                MessageRole::Assistant if is_answer(message) => last_answer = Some(index),
                _ => {}
            }
        }
        if let Some(answer) = last_answer {
            closing[answer] = true;
        }
        Self {
            messages,
            results,
            closing,
        }
    }

    /// The rows of every message, joined as the screen shows them.
    pub(super) fn all_lines(&self, env: &Env<'_>) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        for index in 0..self.messages.len() {
            push_lines(&mut lines, self.lines(index, env));
        }
        lines
    }

    /// The rows of one message. A tool message draws nothing: its call row shows the result.
    pub(super) fn lines(&self, index: usize, env: &Env<'_>) -> Vec<Line<'static>> {
        let message = &self.messages[index];
        match message.role {
            MessageRole::Assistant => self.assistant_lines(index, env),
            MessageRole::Tool => Vec::new(),
            MessageRole::User | MessageRole::System => plain_lines(message, env.p),
        }
    }

    fn assistant_lines(&self, index: usize, env: &Env<'_>) -> Vec<Line<'static>> {
        let message = &self.messages[index];
        let content = message.content.as_deref().unwrap_or_default();
        let closing = self.closing[index];
        let mut lines = Vec::new();
        if closing {
            lines.push(Line::default());
            lines.push(bar(env.p));
            lines.push(answer_header(env.p));
        }
        if env.show_reasoning {
            if let Some(reasoning) = message.reasoning_content.as_deref() {
                lines.extend(
                    reasoning_lines(reasoning, env.p)
                        .into_iter()
                        .flat_map(|line| wrap(line, env.width, 0)),
                );
            }
        }
        if !content.trim().is_empty() {
            // From the first column; a long line comes back to it, not to a hanging indent.
            lines.extend(
                markdown(content, env.p, env.width, env.previews, env.links)
                    .into_iter()
                    .flat_map(|line| wrap(line, env.width, 0)),
            );
        }
        let at_work = env.running
            && self.messages[index + 1..]
                .iter()
                .all(|message| message.role == MessageRole::Tool);
        for call in message
            .tool_calls
            .iter()
            .flatten()
            .filter(|_| !env.hide_tools)
        {
            let result = self.results.get(call.id.as_str()).copied();
            lines.extend(call_lines(call, result, at_work, env));
        }
        if closing {
            lines.push(bar(env.p));
        }
        lines
    }
}

/// Text without a tool call: the model said something to the user.
fn is_answer(message: &Message) -> bool {
    message.tool_calls.as_ref().is_none_or(Vec::is_empty)
        && message
            .content
            .as_deref()
            .is_some_and(|content| !content.trim().is_empty())
}

pub(super) fn answer_header(p: &Palette) -> Line<'static> {
    Line::from(Span::styled(
        "☤ Hermes",
        Style::default()
            .fg(p.colors.accent)
            .add_modifier(Modifier::BOLD),
    ))
}

/// `💭 Reasoning:`, the first lines of the text, and how many more there are.
pub(super) fn reasoning_lines(text: &str, p: &Palette) -> Vec<Line<'static>> {
    let all: Vec<&str> = text.trim().lines().collect();
    if all.is_empty() {
        return Vec::new();
    }
    let dim = dim(p);
    let mut lines = vec![Line::from(vec![
        Span::raw("💭 "),
        Span::styled("Reasoning:", dim.add_modifier(Modifier::BOLD)),
    ])];
    lines.extend(
        all.iter()
            .take(REASONING_PREVIEW_LINES)
            .map(|line| Line::styled(clean(line), dim)),
    );
    if all.len() > REASONING_PREVIEW_LINES {
        lines.push(Line::styled(
            format!("… +{} lines", all.len() - REASONING_PREVIEW_LINES),
            dim,
        ));
    }
    lines
}

/// `{mark} {bold verb} {detail}  {dim time}  {red [why]}`. A failed call has a red `✗` as its
/// mark. The mark is `●` when the emoji are off.
fn tool_line(
    row: &ToolRow,
    failed: bool,
    tail: Option<String>,
    tool_icons: bool,
    p: &Palette,
) -> Line<'static> {
    let red = Style::default().fg(p.colors.error);
    let mut spans = Vec::new();
    if failed {
        spans.push(Span::styled("✗", red.add_modifier(Modifier::BOLD)));
    } else if tool_icons {
        spans.push(Span::raw(row.emoji));
    } else {
        spans.push(Span::styled("●", p.styles.tool_call));
    }
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        if row.verb == "Send" {
            crate::i18n::active_text("tool.send", &[])
        } else {
            clean(&row.verb)
        },
        Style::default().add_modifier(Modifier::BOLD),
    ));
    if !row.detail.is_empty() {
        spans.push(Span::raw(format!(" {}", clean(&row.detail))));
    }
    if let Some(tail) = tail {
        spans.push(Span::styled(format!("  {tail}"), dim(p)));
    }
    if let Some(why) = row.failure.as_deref().filter(|why| !why.is_empty()) {
        spans.push(Span::styled(format!("  [{}]", clean(why)), red));
    }
    Line::from(spans)
}

/// The rows of a call of a settled message. The failure comes from the result message, the time
/// from `outcomes`. A call without a result is `at_work`, or the turn was interrupted.
fn call_lines(
    call: &ToolCall,
    result: Option<&Message>,
    at_work: bool,
    env: &Env<'_>,
) -> Vec<Line<'static>> {
    let arguments = serde_json::from_str::<Value>(&call.function.arguments).unwrap_or(Value::Null);
    let outcome = env.outcomes.get(&call.id);
    let is_error = outcome.is_some_and(|(_, is_error)| *is_error);
    // A steered result carries the guidance block at its end; the failure is read without it.
    let content = result
        .and_then(|message| message.content.as_deref())
        .map(hermes_agent::steer::without_user_guidance);
    let row = tool_row(&call.function.name, &arguments, content, is_error);
    let at_work = at_work && result.is_none();
    let failed = (result.is_none() && !at_work) || row.failure.is_some();
    let tail = if at_work {
        Some("…".to_owned())
    } else {
        outcome.and_then(|(elapsed, _)| tool_seconds(*elapsed))
    };
    wrap(
        tool_line(&row, failed, tail, env.tool_icons, env.p),
        env.width,
        0,
    )
}

/// The rows of a call of the running turn, with its output under it while it is open (Enter).
pub(super) fn live_tool_lines(
    tool: &LiveTool,
    state: &TuiState,
    p: &Palette,
    width: usize,
    tool_icons: bool,
) -> Vec<Line<'static>> {
    let output = tool.section.as_ref().map(|section| section.output.as_str());
    let mut row = tool_row(&tool.name, &tool.arguments, output, tool.is_error);
    if tool.arguments.is_null() {
        // A result whose start was not seen has no arguments; the start may have left a preview.
        if let Some(preview) = &tool.preview {
            row.detail = preview.clone();
        }
    }
    let tail = match tool.elapsed {
        Some(elapsed) => tool_seconds(elapsed),
        None if tool.started.elapsed() >= TIME_AFTER => tool_seconds(tool.started.elapsed()),
        None => Some(state.spinner_char().to_string()),
    };
    let failed = row.failure.is_some();
    let mut lines = wrap(tool_line(&row, failed, tail, tool_icons, p), width, 0);
    if let Some(section) = tool.section.as_ref().filter(|section| section.is_expanded) {
        lines.extend(output_lines(section, width, p));
    }
    lines
}

/// The text a tool printed: the inside of `{"result":"..."}`, else the output as it is.
pub(super) fn inner_result(output: &str) -> String {
    serde_json::from_str::<Value>(output)
        .ok()
        .and_then(|value| value.get("result")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| output.to_owned())
}

/// An open output: real lines behind a dim `│ `, each cut as the old box cut them.
fn output_lines(section: &ToolOutputSection, width: usize, p: &Palette) -> Vec<Line<'static>> {
    let mut shown = section.clone();
    shown.output = inner_result(&section.output);
    let max = width.saturating_sub(14).max(24);
    shown
        .display_text()
        .lines()
        .map(|row| {
            Line::from(vec![
                Span::styled("│ ", dim(p)),
                Span::styled(truncate_chars(&clean(row), max), p.styles.tool_result),
            ])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use hermes_core::{FunctionCall, Message, ToolCall};
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Color;
    use ratatui::widgets::Widget;
    use ratatui::Terminal;
    use unicode_width::UnicodeWidthStr;

    use super::super::super::images::Graphics;
    use super::super::{line_text, paint_rows, View};
    use super::*;
    use crate::theme::Theme;
    use crate::tui::LiveSegment;
    const WIDTHS: [u16; 4] = [40, 60, 120, 250];
    const RUSSIAN: &str =
        "echo привет, это очень длинная команда для проверки переноса по краю окна \
                           и ничего не должно потеряться ни на одном из узких или широких экранов";

    struct Fixture {
        palette: Palette,
        previews: Previewer,
        links: Links,
        outcomes: HashMap<String, (Duration, bool)>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                palette: Palette::new(&Theme::default_theme()),
                previews: Previewer::new(Graphics::HalfBlock),
                links: Links::default(),
                outcomes: HashMap::new(),
            }
        }

        fn lines(
            &self,
            messages: &[Message],
            width: usize,
            tool_icons: bool,
            show_reasoning: bool,
        ) -> Vec<Line<'static>> {
            let env = Env {
                p: &self.palette,
                width,
                previews: &self.previews,
                links: &self.links,
                tool_icons,
                show_reasoning,
                hide_tools: false,
                running: false,
                outcomes: &self.outcomes,
            };
            Batch::new(messages).all_lines(&env)
        }

        fn rows(&self, messages: &[Message]) -> Vec<String> {
            self.lines(messages, 80, true, false)
                .iter()
                .map(line_text)
                .collect()
        }
    }

    fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            function: FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
        }
    }

    fn shell(id: &str, command: &str) -> ToolCall {
        call(
            id,
            "terminal",
            &serde_json::json!({ "command": command }).to_string(),
        )
    }

    fn done(id: &str, text: &str) -> Message {
        Message::tool_result(id, serde_json::json!({ "result": text }).to_string())
    }

    /// One turn: a good call, a failed one, the answer.
    fn turn() -> Vec<Message> {
        vec![
            Message::user("запусти"),
            Message::assistant_with_tool_calls(
                Some("Сначала посмотрю.".into()),
                vec![shell("c1", RUSSIAN), shell("c2", "rg missing src/")],
            ),
            done("c1", "привет"),
            done("c2", "ничего\n[exit code: 1]"),
            Message::assistant("Готово: **одна** команда прошла, вторая нет."),
        ]
    }

    fn screen(width: u16, height: u16) -> (View, Terminal<TestBackend>, TuiState) {
        let view = View::new(&Theme::default_theme());
        let terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut state = TuiState::default();
        state
            .tool_outcomes
            .insert("c1".into(), (Duration::from_millis(1500), false));
        state
            .tool_outcomes
            .insert("c2".into(), (Duration::from_millis(300), true));
        (view, terminal, state)
    }

    fn draw(
        view: &mut View,
        terminal: &mut Terminal<TestBackend>,
        state: &mut TuiState,
        messages: Option<&[Message]>,
    ) -> Buffer {
        terminal
            .draw(|f| view.render(f, state, messages, "test-model", "session-a", None))
            .unwrap()
            .buffer
            .clone()
    }

    fn buffer_rows(buffer: &Buffer) -> Vec<String> {
        let width = usize::from(buffer.area.width);
        buffer
            .content
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    /// Rows that are one accent-coloured bar from the first to the last cell.
    fn bar_rows(buffer: &Buffer, accent: Color) -> usize {
        let width = usize::from(buffer.area.width);
        buffer
            .content
            .chunks(width)
            .filter(|row| {
                row.iter()
                    .all(|cell| cell.symbol() == "─" && cell.fg == accent)
            })
            .count()
    }

    #[test]
    fn bars_span_the_window_and_rows_fit_at_every_width() {
        let accent = Palette::new(&Theme::default_theme()).colors.accent;
        for width in WIDTHS {
            let (mut view, mut terminal, mut state) = screen(width, 60);
            let messages = turn();
            let buffer = draw(&mut view, &mut terminal, &mut state, Some(&messages));
            assert_eq!(
                bar_rows(&buffer, accent),
                2,
                "width {width}:\n{}",
                buffer_rows(&buffer).join("\n")
            );

            // Rows as the history builds them never run past the text width (the screen wraps
            // the answer text as it did before; call rows arrive wrapped).
            let fixture = Fixture::new();
            let text_width = usize::from(width) - 3;
            for line in fixture.lines(&messages, text_width, true, true) {
                for line in super::super::wrap(line, text_width, 2) {
                    if !is_bar(&line) {
                        assert!(
                            line.width() <= text_width,
                            "width {width}: `{}` is {} cells",
                            line_text(&line),
                            line.width()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_long_russian_command_wraps_at_the_window_edge_without_losing_a_letter() {
        let fixture = Fixture::new();
        let messages = [
            Message::assistant_with_tool_calls(None, vec![shell("c1", RUSSIAN)]),
            done("c1", "ok"),
        ];
        let wanted: String = RUSSIAN
            .strip_prefix("echo ")
            .map(|rest| rest.split_whitespace().collect())
            .unwrap();
        for width in WIDTHS {
            let rows = fixture.lines(&messages, usize::from(width) - 3, true, false);
            let text: Vec<String> = rows.iter().map(line_text).collect();
            assert!(rows.iter().all(|row| row.width() <= usize::from(width) - 3));
            // The first row has the mark and the verb; the next ones start at column 0.
            assert!(text[0].starts_with("💻 $ echo "), "{text:?}");
            if usize::from(width) < RUSSIAN.len() / 2 {
                assert!(text.len() > 1, "width {width} should wrap: {text:?}");
                assert!(!text[1].starts_with(' '), "{text:?}");
            }
            let joined: String = text.concat().split_whitespace().collect();
            assert!(joined.contains(&wanted), "width {width}: {joined}");
        }
    }

    #[test]
    fn a_call_row_shows_success_failure_error_text_and_interruption() {
        let mut fixture = Fixture::new();
        fixture
            .outcomes
            .insert("ok".into(), (Duration::from_millis(1500), false));
        fixture
            .outcomes
            .insert("bad".into(), (Duration::from_millis(300), false));
        fixture
            .outcomes
            .insert("err".into(), (Duration::from_millis(40), true));
        let messages = [
            Message::assistant_with_tool_calls(
                None,
                vec![
                    shell("ok", "ls"),
                    shell("bad", "rg foo"),
                    call("err", "read_file", r#"{"path":"/нет/файла"}"#),
                    shell("lost", "sleep 99"),
                ],
            ),
            done("ok", "a\nb"),
            done("bad", "[exit code: 1]"),
            done("err", "Файл не найден"),
        ];
        let lines = fixture.lines(&messages, 80, true, false);
        let rows: Vec<String> = lines.iter().map(line_text).collect();
        assert_eq!(rows[0], "💻 $ ls  1.5s", "{rows:?}");
        assert_eq!(rows[1], "✗ $ rg foo  0.3s  [exit 1]", "{rows:?}");
        assert!(rows[2].starts_with("✗ Read /нет/файла"), "{rows:?}");
        assert!(rows[2].contains("[Файл не найден]"), "{rows:?}");
        // Interrupted: the call has no result message, no time.
        assert_eq!(rows[3], "✗ $ sleep 99", "{rows:?}");

        let error = fixture.palette.colors.error;
        let spans = |row: usize| &lines[row].spans;
        assert_ne!(spans(0)[0].style.fg, Some(error));
        assert_eq!(spans(1)[0].style.fg, Some(error));
        assert_eq!(spans(1).last().unwrap().style.fg, Some(error));
        assert_eq!(spans(3)[0].style.fg, Some(error));
        // The time is dim, the verb is bold.
        assert!(spans(0)
            .iter()
            .any(|span| span.content.contains("1.5s")
                && span.style.add_modifier.contains(Modifier::DIM)));
        assert!(spans(0)[2].style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn a_call_cancelled_by_an_interrupt_stays_red_with_its_time_and_reason() {
        let mut fixture = Fixture::new();
        // The agent answers every unfinished call with this text; the live row gave the time.
        fixture
            .outcomes
            .insert("lost".into(), (Duration::from_millis(1_900), true));
        let messages = [
            Message::assistant_with_tool_calls(None, vec![shell("lost", "sleep 99")]),
            Message::tool_result(
                "lost",
                "[Tool execution cancelled — terminal was abandoned: interrupt requested]",
            ),
        ];
        let lines = fixture.lines(&messages, 120, true, false);
        let rows: Vec<String> = lines.iter().map(line_text).collect();
        assert_eq!(rows[0], "✗ $ sleep 99  1.9s  [cancelled]", "{rows:?}");
        assert_eq!(
            lines[0].spans[0].style.fg,
            Some(fixture.palette.colors.error)
        );
    }

    /// A result as `/steer` leaves it: the guidance block is written by the real code.
    fn steered(result: Message, guidance: &[&str]) -> Message {
        let mut messages = [result];
        for text in guidance {
            assert!(
                hermes_agent::steer::apply_pending_steer_to_last_tool_message(&mut messages, text)
            );
        }
        let [result] = messages;
        result
    }

    #[test]
    fn a_steered_failed_call_stays_red_after_the_turn_settles() {
        let mut fixture = Fixture::new();
        for id in ["plain", "wrapped", "twice", "error", "fine"] {
            fixture
                .outcomes
                .insert(id.into(), (Duration::from_millis(400), id == "error"));
        }
        let messages = [
            Message::assistant_with_tool_calls(
                None,
                vec![
                    shell("plain", "rg a"),
                    shell("wrapped", "rg b"),
                    shell("twice", "rg c"),
                    call("error", "read_file", r#"{"path":"/нет/файла"}"#),
                    shell("fine", "ls"),
                ],
            ),
            steered(
                Message::tool_result("plain", "ничего\n[exit code: 1]"),
                &["смотри в src"],
            ),
            steered(done("wrapped", "ничего\n[exit code: 1]"), &["смотри в src"]),
            steered(
                done("twice", "ничего\n[exit code: 1]"),
                &["смотри в src", "и в tests\nтоже"],
            ),
            steered(
                Message::tool_result("error", r#"{"error":"Файл не найден"}"#),
                &["смотри в src"],
            ),
            // The guidance itself must not be read as a result.
            steered(done("fine", "a\nb"), &["[exit code: 2]"]),
        ];
        let rows = fixture.rows(&messages);
        assert_eq!(rows[0], "✗ $ rg a  0.4s  [exit 1]", "{rows:?}");
        assert_eq!(rows[1], "✗ $ rg b  0.4s  [exit 1]", "{rows:?}");
        assert_eq!(rows[2], "✗ $ rg c  0.4s  [exit 1]", "{rows:?}");
        assert!(rows[3].starts_with("✗ Read /нет/файла"), "{rows:?}");
        assert!(rows[3].ends_with("[Файл не найден]"), "{rows:?}");
        assert_eq!(rows[4], "💻 $ ls  0.4s", "{rows:?}");
    }

    #[test]
    fn a_long_answer_line_comes_back_to_the_first_column() {
        let fixture = Fixture::new();
        let answer = "слово ".repeat(40);
        let rows = fixture.lines(&[Message::assistant(answer.trim_end())], 40, true, false);
        let text: Vec<String> = rows.iter().map(line_text).collect();
        let body: Vec<&String> = text.iter().filter(|row| row.contains("слово")).collect();
        assert!(body.len() > 5, "{text:?}");
        assert!(body.iter().all(|row| !row.starts_with(' ')), "{text:?}");
        assert!(rows.iter().all(|row| is_bar(row) || row.width() <= 40));
        let words: usize = text.iter().map(|row| row.matches("слово").count()).sum();
        assert_eq!(words, 40, "no word lost: {text:?}");
    }

    #[test]
    fn results_in_reverse_order_land_on_their_own_rows() {
        let mut fixture = Fixture::new();
        fixture
            .outcomes
            .insert("first".into(), (Duration::from_secs(2), false));
        fixture
            .outcomes
            .insert("second".into(), (Duration::from_millis(400), false));
        let messages = [
            Message::assistant_with_tool_calls(
                None,
                vec![shell("first", "make slow"), shell("second", "make fast")],
            ),
            // The quick call came back first, the failing one last.
            done("second", "fine"),
            done("first", "боль\n[exit code: 2]"),
        ];
        assert_eq!(
            fixture.rows(&messages),
            ["✗ $ make slow  2.0s  [exit 2]", "💻 $ make fast  0.4s"]
        );
    }

    #[test]
    fn without_icons_a_call_row_starts_with_a_dot_and_a_failure_keeps_its_cross() {
        let fixture = Fixture::new();
        let messages = [
            Message::assistant_with_tool_calls(None, vec![shell("a", "ls"), shell("b", "rg x")]),
            done("a", "ok"),
            done("b", "[exit code: 1]"),
        ];
        let rows: Vec<String> = fixture
            .lines(&messages, 80, false, false)
            .iter()
            .map(line_text)
            .collect();
        assert_eq!(rows, ["● $ ls", "✗ $ rg x  [exit 1]"]);
    }

    #[test]
    fn emoji_of_two_cells_do_not_shift_the_text_after_them() {
        // `✍️` and `⚙️` are a text sign plus a variation selector: two cells.
        for (name, arguments, mark) in [
            ("write_file", r#"{"path":"/a/b.rs"}"#, "✍️"),
            ("process", r#"{"action":"list"}"#, "⚙️"),
        ] {
            let fixture = Fixture::new();
            let messages = [
                Message::assistant_with_tool_calls(None, vec![call("c", name, arguments)]),
                done("c", "ok"),
            ];
            let lines = fixture.lines(&messages, 40, true, false);
            let text = line_text(&lines[0]);
            assert!(text.starts_with(mark), "{text}");
            assert_eq!(mark.width(), 2, "{name}");
            let verb_at = mark.width() + 1;
            let mut buffer = Buffer::empty(Rect::new(0, 0, 40, 1));
            lines[0].clone().render(buffer.area, &mut buffer);
            let verb = text[mark.len() + 1..].split(' ').next().unwrap();
            let first = verb.chars().next().unwrap().to_string();
            assert_eq!(
                buffer[(verb_at as u16, 0)].symbol(),
                first,
                "{name}: the verb starts right after the two cells and a space"
            );
            assert_eq!(lines[0].width(), text.as_str().width());
        }
    }

    #[test]
    fn a_running_call_shows_the_spinner_then_the_time() {
        let mut state = TuiState::default();
        state.start_tool(
            "c1".into(),
            "terminal".into(),
            serde_json::json!({ "command": "sleep 5" }),
            None,
        );
        let view = View::new(&Theme::default_theme());
        let row = line_text(&view.live_lines(&state, 80, 24)[0]);
        assert_eq!(row, format!("💻 $ sleep 5  {}", state.spinner_char()));

        let Some(LiveSegment::Tool(tool)) = state.live.last_mut() else {
            panic!("no live tool");
        };
        tool.started = std::time::Instant::now() - Duration::from_secs(3);
        let row = line_text(&view.live_lines(&state, 80, 24)[0]);
        assert!(row.starts_with("💻 $ sleep 5  3."), "{row}");
        assert!(row.ends_with('s'), "{row}");
    }

    #[test]
    fn enter_opens_the_output_under_its_row_with_real_line_breaks() {
        let mut state = TuiState::default();
        state.start_tool(
            "c1".into(),
            "terminal".into(),
            serde_json::json!({ "command": "ls" }),
            None,
        );
        state.tool_result(
            "c1",
            "terminal",
            r#"{"result":"first\nsecond\n\nfourth"}"#,
            false,
            Duration::from_millis(400),
        );
        let view = View::new(&Theme::default_theme());
        let shut: Vec<String> = view
            .live_lines(&state, 80, 24)
            .iter()
            .map(line_text)
            .collect();
        assert_eq!(shut, ["💻 $ ls  0.4s"]);

        state.toggle_last_tool_output();
        let open: Vec<String> = view
            .live_lines(&state, 80, 24)
            .iter()
            .map(line_text)
            .collect();
        assert_eq!(open[0], "💻 $ ls  0.4s");
        assert_eq!(&open[1..5], ["│ first", "│ second", "│ ", "│ fourth"]);
        assert!(!open.iter().any(|row| row.contains("\\n")), "{open:?}");

        state.toggle_last_tool_output();
        assert_eq!(view.live_lines(&state, 80, 24).len(), 1);
    }

    #[test]
    fn live_rows_equal_the_rows_the_settled_turn_draws() {
        let mut state = TuiState::default();
        let started = [
            (
                "c1",
                serde_json::json!({ "command": "ls /tmp" }),
                "ok",
                false,
            ),
            (
                "c2",
                serde_json::json!({ "command": "rg пусто" }),
                "[exit code: 1]",
                false,
            ),
        ];
        for (id, args, text, is_error) in &started {
            state.start_tool((*id).into(), "terminal".into(), args.clone(), None);
            state.tool_result(
                id,
                "terminal",
                &serde_json::json!({ "result": text }).to_string(),
                *is_error,
                Duration::from_millis(400),
            );
        }
        let view = View::new(&Theme::default_theme());
        let live: Vec<String> = view
            .live_lines(&state, 80, 24)
            .iter()
            .map(line_text)
            .collect();

        let messages = [
            Message::assistant_with_tool_calls(
                None,
                started
                    .iter()
                    .map(|(id, args, _, _)| call(id, "terminal", &args.to_string()))
                    .collect(),
            ),
            done("c1", "ok"),
            done("c2", "[exit code: 1]"),
        ];
        let mut fixture = Fixture::new();
        fixture.outcomes = state.tool_outcomes.clone();
        assert_eq!(live, fixture.rows(&messages));
        assert_eq!(live, ["💻 $ ls /tmp  0.4s", "✗ $ rg пусто  0.4s  [exit 1]"]);
    }

    #[test]
    fn a_settled_turn_draws_each_row_once_and_the_live_part_is_gone() {
        let (mut view, mut terminal, mut state) = screen(100, 40);
        state.start_tool(
            "c2".into(),
            "terminal".into(),
            serde_json::json!({ "command": "rg missing src/" }),
            None,
        );
        let live = buffer_rows(&draw(&mut view, &mut terminal, &mut state, None));
        assert_eq!(live.iter().filter(|r| r.contains("rg missing")).count(), 1);

        state.live.clear();
        let messages = turn();
        let rows = buffer_rows(&draw(&mut view, &mut terminal, &mut state, Some(&messages)));
        for needle in [
            "rg missing src/",
            "Сначала посмотрю.",
            "☤ Hermes",
            "Готово:",
        ] {
            assert_eq!(
                rows.iter().filter(|row| row.contains(needle)).count(),
                1,
                "`{needle}`:\n{}",
                rows.join("\n")
            );
        }
    }

    #[test]
    fn only_the_last_answer_of_a_turn_gets_the_bars_and_the_header() {
        let fixture = Fixture::new();
        let mut messages = turn();
        messages.push(Message::user("ещё"));
        messages.push(Message::assistant("Второй ответ."));
        let lines = fixture.lines(&messages, 80, true, false);
        let rows: Vec<String> = lines.iter().map(line_text).collect();
        assert_eq!(lines.iter().filter(|line| is_bar(line)).count(), 4);
        assert_eq!(rows.iter().filter(|row| *row == "☤ Hermes").count(), 2);
        // The text before a call is plain text from the first column.
        let before = rows
            .iter()
            .position(|row| row == "Сначала посмотрю.")
            .unwrap();
        assert!(!is_bar(&lines[before - 1]) && !is_bar(&lines[before + 1]));
        assert!(rows.iter().all(|row| !row.starts_with('┊')), "{rows:?}");
        // Bar, header, answer from column 0, bar.
        let header = rows.iter().position(|row| row == "☤ Hermes").unwrap();
        assert!(is_bar(&lines[header - 1]) && rows[header - 2].is_empty());
        assert!(rows[header + 1].starts_with("Готово:"), "{rows:?}");
        assert!(is_bar(&lines[header + 2]));
    }

    #[test]
    fn reasoning_stays_after_the_turn_in_ten_lines_and_only_when_shown() {
        let fixture = Fixture::new();
        let thought: String = (0..14).map(|i| format!("think-{i:02}\n")).collect();
        let mut answer = Message::assistant("Ответ.");
        answer.reasoning_content = Some(thought.clone());
        let mut with_call = Message::assistant_with_tool_calls(None, vec![shell("c1", "ls")]);
        with_call.reasoning_content = Some("short thought".into());
        let messages = [Message::user("вопрос"), with_call, done("c1", "ok"), answer];

        let shown: Vec<String> = fixture
            .lines(&messages, 80, true, true)
            .iter()
            .map(line_text)
            .collect();
        let at = shown.iter().position(|row| row == "💭 Reasoning:").unwrap();
        // The short thought leads to the tool row; the long one is in the answer block.
        assert_eq!(shown[at + 1], "short thought");
        assert!(shown[at + 2].starts_with("💻 $ ls"), "{shown:?}");
        let long = shown
            .iter()
            .rposition(|row| row == "💭 Reasoning:")
            .unwrap();
        assert_eq!(shown[long - 1], "☤ Hermes");
        assert_eq!(shown[long + 1], "think-00");
        assert_eq!(shown[long + 10], "think-09");
        assert_eq!(shown[long + 11], "… +4 lines");
        assert_eq!(shown[long + 12], "Ответ.");
        assert!(!shown.iter().any(|row| row == "think-10"));

        let hidden: Vec<String> = fixture
            .lines(&messages, 80, true, false)
            .iter()
            .map(line_text)
            .collect();
        assert!(
            !hidden.iter().any(|row| row.contains("Reasoning")),
            "{hidden:?}"
        );
    }

    #[test]
    fn a_resize_keeps_the_bars_as_wide_as_the_window() {
        let accent = Palette::new(&Theme::default_theme()).colors.accent;
        let (mut view, mut terminal, mut state) = screen(120, 60);
        let messages = turn();
        let buffer = draw(&mut view, &mut terminal, &mut state, Some(&messages));
        assert_eq!(bar_rows(&buffer, accent), 2);
        for width in [40, 250, 60] {
            terminal.backend_mut().resize(width, 60);
            let buffer = draw(&mut view, &mut terminal, &mut state, Some(&messages));
            assert_eq!(buffer.area.width, width);
            assert_eq!(bar_rows(&buffer, accent), 2, "after the resize to {width}");
        }
    }

    #[test]
    fn scrollback_rows_get_a_margin_and_bars_run_edge_to_edge() {
        let palette = Palette::new(&Theme::default_theme());
        let rows = [bar(&palette), Line::from("hi")];
        let mut buffer = Buffer::empty(Rect::new(0, 0, 30, 2));
        paint_rows(&rows, &mut buffer);
        assert!((0..30).all(|x| buffer[(x, 0)].symbol() == "─"));
        assert_eq!(buffer[(0, 1)].symbol(), " ");
        assert_eq!(buffer[(1, 1)].symbol(), "h");
        assert!(is_bar(&rows[0]) && !is_bar(&rows[1]));
        assert_eq!(super::super::wrap(bar(&palette), 10, 2).len(), 1);
    }
}
