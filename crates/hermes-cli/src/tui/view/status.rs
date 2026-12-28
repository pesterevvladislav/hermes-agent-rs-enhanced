//! The bottom of the screen: the goal row, the rule with the chat title, the plain rule
//! and the status row under the input. Every row is built to the exact width it is given.

use std::path::Path;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use hermes_agent::account_usage::{Limits, Window};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::honor::HONOR_FRAME;
use super::{
    busy_face, clean, compact_number, ellipsize, format_cost, format_elapsed, short_model,
    status_bar_segments, View, BUSY_NOTICE_SEPARATOR, NOTICE_MIN_WIDTH,
};
use crate::goal::{GoalRow, Status};
use crate::tui::TuiState;

/// Between two parts of the status row.
const PART_SEPARATOR: &str = " · ";

/// The provider keeps the cached prompt for 5 minutes after the last request that used it.
const CACHE_LIFETIME: Duration = Duration::from_secs(300);

/// Key hints at the right end of the status row.
const HINTS: &str = "/ commands · @ files";

/// The reference shows the key hints from this width on.
const HINTS_MIN_WIDTH: usize = 76;

/// The path needs this much room, else it stays out.
const PATH_MIN_WIDTH: usize = 12;

/// A title cut shorter than this says nothing.
const TITLE_MIN_WIDTH: usize = 4;

/// Lead dashes of the rule while a live status stands on it.
const RULE_LEAD: &str = "── ";

/// A pause reason shows at least this many cells before the goal row drops other detail.
const READABLE_REASON: usize = 20;

/// An objective shorter than this after the reason says nothing.
const OBJECTIVE_MIN_WIDTH: usize = 8;

/// A clock is redrawn this long after its text changed, so a timer that fires a hair
/// early never lands on the old text.
const CLOCK_SLACK: Duration = Duration::from_millis(5);

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);

/// Filled and empty cell of a limit bar.
const BAR_FILLED: &str = "▰";
const BAR_EMPTY: &str = "▱";

/// Between the two windows of the limits field.
const LIMIT_SEPARATOR: &str = " │ ";

/// Stands for the percent inside a translated sentence, so the percent can have its own color
/// while the words around it stay muted.
const PERCENT_MARK: &str = "\u{1}";

/// The first parts of the row, the model and the context, stay whole in every look of the limits.
const WHOLE_PARTS: usize = 2;

/// How much the limits field says. A narrow row takes the fullest one that leaves the model
/// and the context whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LimitTier {
    /// `5 hours ▰▰▰▰▰▰▰▱▱▱ 70% left, resets in 2h 35m`
    Full,
    /// `5 hours ▰▰▰▱▱ 70% left, reset 2h 35m`
    Short,
    /// `5h ▰▰▰▱▱ 70%, reset 2h 35m`
    Compact,
    /// `left: 5h 70%`
    Left,
    /// `5h 70%`: the last resort, for a row that cannot hold the word `left`.
    Bare,
}

impl LimitTier {
    /// The fullest first.
    const ALL: [LimitTier; 4] = [Self::Full, Self::Short, Self::Compact, Self::Left];

    /// Cells of the bar; no bar at all for 0.
    fn bar_cells(self) -> usize {
        match self {
            Self::Full => 10,
            Self::Short | Self::Compact => 5,
            Self::Left | Self::Bare => 0,
        }
    }

    fn shows_reset(self) -> bool {
        matches!(self, Self::Full | Self::Short | Self::Compact)
    }

    /// `5 hours` against `5h`.
    fn session_label(self) -> &'static str {
        match self {
            Self::Full | Self::Short => "status.sessionWindowLong",
            _ => "status.sessionWindow",
        }
    }
}

/// Cells of a bar that show `remaining` percent: floored, one at least above 0 %, all of
/// them only at 100 %.
fn bar_cells(remaining: f64, cells: usize) -> usize {
    if remaining <= 0.0 {
        0
    } else if remaining >= 100.0 {
        cells
    } else {
        ((remaining / 100.0 * cells as f64).floor() as usize)
            .clamp(1, cells.saturating_sub(1).max(1))
    }
}

/// `70%`, `<1%` between 0 and 1, a `~` in front when the numbers are old.
fn percent_text(remaining: f64, stale: bool) -> String {
    let mark = if stale { "~" } else { "" };
    if remaining > 0.0 && remaining < 1.0 {
        format!("{mark}<1%")
    } else {
        format!("{mark}{}%", remaining.floor() as u8)
    }
}

/// Time from `wall` to `reset`, while the reset is still ahead.
fn reset_left(reset: DateTime<Utc>, wall: DateTime<Utc>) -> Option<Duration> {
    (reset - wall).to_std().ok().filter(|left| !left.is_zero())
}

/// Time until the shown text of a reset countdown changes: the next hour above a day, the next
/// minute below it, and the reset itself under a minute (then the text is `<1m`).
fn countdown_wait(left: Duration) -> Duration {
    let unit = if left > DAY {
        HOUR
    } else if left >= MINUTE {
        MINUTE
    } else {
        return left + CLOCK_SLACK;
    };
    Duration::from_nanos((left.as_nanos() % unit.as_nanos()) as u64) + CLOCK_SLACK
}

/// Time until the countdown of one of the windows changes its text.
fn limits_wait(limits: &Limits, wall: DateTime<Utc>) -> Option<Duration> {
    [&limits.session, &limits.week]
        .into_iter()
        .flatten()
        .filter_map(|window| reset_left(window.reset?, wall))
        .map(countdown_wait)
        .min()
}

/// Seconds below one minute, else whole minutes (`16s`, `4m`, `8h 46m`).
fn clock(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        format!("{minutes}m")
    } else {
        format!("{}h {}m", minutes / 60, minutes % 60)
    }
}

/// The step in which `clock` changes for a value that long.
fn clock_unit(value: Duration) -> Duration {
    Duration::from_secs(if value.as_secs() < 60 { 1 } else { 60 })
}

/// Time until the text of `clock(elapsed)` changes for a value that grows.
fn wait_while_growing(elapsed: Duration) -> Duration {
    let unit = clock_unit(elapsed);
    unit - Duration::from_nanos((elapsed.as_nanos() % unit.as_nanos()) as u64) + CLOCK_SLACK
}

/// Time until the text of `clock(left)` changes for a value that shrinks.
fn wait_while_shrinking(left: Duration) -> Duration {
    let unit = clock_unit(left);
    Duration::from_nanos((left.as_nanos() % unit.as_nanos()) as u64) + CLOCK_SLACK
}

/// Where the provider's prompt cache stands after the last request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheMark {
    /// Still held, for this much longer.
    Live(Duration),
    Cold,
}

/// `since_request` is the time since the last request ended.
fn cache_mark(since_request: Duration) -> CacheMark {
    match CACHE_LIFETIME.checked_sub(since_request) {
        Some(left) if left >= Duration::from_secs(1) => CacheMark::Live(left),
        _ => CacheMark::Cold,
    }
}

/// The marker of the last request, when that request used the cache at all.
fn cache_mark_of(state: &TuiState, now: Instant) -> Option<CacheMark> {
    let usage = state.usage.as_ref()?;
    if usage.cache_read_tokens + usage.cache_write_tokens == 0 {
        return None;
    }
    let ended = state.request_timing?.last_ended;
    Some(cache_mark(now.saturating_duration_since(ended)))
}

/// How long the screen can stay as it is: the time until a shown clock changes.
pub(in crate::tui) fn clock_wait(state: &TuiState, now: Instant) -> Duration {
    clock_wait_at(state, now, Utc::now())
}

/// `clock_wait` with the wall clock as an argument. The reset of a limit window is a wall
/// time, so its countdown comes from the time left. The screen also wakes on a row too narrow
/// to show the countdown: the text is the same then, and the redraw costs one frame a minute.
fn clock_wait_at(state: &TuiState, now: Instant, wall: DateTime<Utc>) -> Duration {
    let mut wait = wait_while_growing(now.saturating_duration_since(state.chat_opened_at));
    if let Some(answered) = state.answered_at {
        wait = wait.min(wait_while_growing(now.saturating_duration_since(answered)));
    }
    if let Some(CacheMark::Live(left)) = cache_mark_of(state, now) {
        wait = wait.min(wait_while_shrinking(left));
    }
    if let Some(countdown) = state
        .limits
        .as_ref()
        .and_then(|limits| limits_wait(limits, wall))
    {
        wait = wait.min(countdown);
    }
    wait
}

/// Branch of the repository that holds `dir`: walks up to the first parent with `.git`
/// (a folder, or a file with `gitdir:` for a worktree). A detached HEAD gives the first 7
/// characters of the hash.
fn git_branch(dir: &Path) -> Option<String> {
    let mut git = dir
        .ancestors()
        .map(|parent| parent.join(".git"))
        .find(|candidate| candidate.exists())?;
    if git.is_file() {
        let text = std::fs::read_to_string(&git).ok()?;
        let target = text.lines().find_map(|line| line.strip_prefix("gitdir:"))?;
        let target = Path::new(target.trim());
        git = if target.is_absolute() {
            target.to_path_buf()
        } else {
            git.parent()?.join(target)
        };
    }
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    match head.strip_prefix("ref:") {
        Some(reference) => {
            let reference = reference.trim();
            Some(
                reference
                    .strip_prefix("refs/heads/")
                    .unwrap_or(reference)
                    .to_owned(),
            )
        }
        None => Some(head.chars().take(7).collect()).filter(|hash: &String| !hash.is_empty()),
    }
}

/// `~/code/hermes-agent-rs (main)`: the home folder becomes `~`.
fn path_label(cwd: &str, home: Option<&Path>, branch: Option<&str>) -> String {
    let cwd = clean(cwd);
    let short = home
        .and_then(|home| Path::new(&cwd).strip_prefix(home).ok())
        .map_or_else(
            || cwd.clone(),
            |rest| {
                if rest.as_os_str().is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{}", rest.display())
                }
            },
        );
    match branch {
        Some(branch) => format!("{short} ({})", clean(branch)),
        None => short,
    }
}

/// Keep the end of `text` within `max` cells, with `…` in front.
fn cut_start(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut kept = Vec::new();
    let mut used = 1;
    for grapheme in text.graphemes(true).rev() {
        let size = grapheme.width();
        if used + size > max {
            break;
        }
        kept.push(grapheme);
        used += size;
    }
    kept.reverse();
    format!("…{}", kept.concat())
}

/// One piece of the status row. A lower `rank` stays longer on a narrow row.
struct Part {
    text: String,
    style: Style,
    rank: u8,
}

/// Which parts stay on a row of `inner` cells: the most important first, and a part that
/// does not fit is left out, never cut.
fn kept_parts(parts: &[Part], inner: usize) -> Vec<bool> {
    let mut order: Vec<usize> = (0..parts.len()).collect();
    order.sort_by_key(|index| parts[*index].rank);
    let mut kept = vec![false; parts.len()];
    let mut used = 0;
    for index in order {
        let size = parts[index].text.width() + PART_SEPARATOR.width() * usize::from(used > 0);
        if used + size <= inner {
            kept[index] = true;
            used += size;
        }
    }
    kept
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| span.content.width()).sum()
}

/// Cut the spans to `width` cells (the last one gets a `…`), then pad with `pad` so the
/// row is exactly `width` wide. A row that was built to fit is left as it is.
fn fit(spans: Vec<Span<'static>>, width: usize, pad: Style) -> Line<'static> {
    let mut out = Vec::with_capacity(spans.len() + 1);
    let mut used = 0;
    for span in spans {
        let size = span.content.width();
        if used + size <= width {
            used += size;
            out.push(span);
            continue;
        }
        let cut = ellipsize(&span.content, width - used);
        used += cut.width();
        out.push(Span::styled(cut, span.style));
        break;
    }
    if used < width {
        out.push(Span::styled(" ".repeat(width - used), pad));
    }
    Line::from(out)
}

/// Mean time of a model request: tenths below a minute.
fn request_time(time: Duration) -> String {
    if time < Duration::from_secs(60) {
        format!("{:.1}s", time.as_secs_f64())
    } else {
        format_elapsed(time)
    }
}

impl View {
    /// Read the branch of the working folder. Called at the start and after each turn,
    /// not per frame.
    pub(in crate::tui) fn refresh_branch(&self, state: &mut TuiState) {
        state.git_branch = git_branch(Path::new(&self.cwd));
    }

    /// The goal row: dark bar over the full width, yellow bold while the goal waits for
    /// the developer, accent while it runs. A long pause reason is cut at the edge of the
    /// row and the objective comes after it, so the reason stays readable.
    pub(super) fn goal_row(&self, goal: &GoalRow, width: usize) -> Line<'static> {
        let p = &self.palette;
        let (glyph, state, stopped) = match goal.status {
            Status::Active => ("⊙", None, false),
            Status::Parked => ("⏳", Some("parked"), true),
            Status::Waiting => ("⏸", Some("waiting on you"), true),
            Status::Paused => ("⏸", Some("paused"), true),
            Status::Done => ("⊙", Some("done"), false),
        };
        let style = if stopped {
            Style::default()
                .fg(p.colors.warning)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(p.colors.accent)
        }
        .bg(p.surface);
        let one_line = |text: &str| clean(&text.split_whitespace().collect::<Vec<_>>().join(" "));
        let turns = format!("{}/{} turns", goal.turns, goal.limit);
        let reason = goal
            .notice
            .as_deref()
            .map(one_line)
            .filter(|reason| !reason.is_empty());
        let objective = one_line(&goal.objective);

        // What stands in the brackets before the reason, most informative first. Only a
        // paused goal needs the hint: the others go on by themselves or wait for an answer.
        let heads = match (state, goal.status) {
            (None, _) => vec![turns],
            (Some(state), Status::Paused) => vec![
                format!("{state} — /goal resume to continue, {turns}"),
                format!("{state}, {turns}"),
                state.to_owned(),
            ],
            (Some(state), _) => vec![format!("{state}, {turns}"), state.to_owned()],
        };
        let separator = if reason.is_some() { " — " } else { "" };
        let fixed = |head: &str| format!("{glyph} Goal ({head}{separator}").width() + 1;
        let wanted = reason
            .as_ref()
            .map_or(0, |reason| reason.width().min(READABLE_REASON));
        let head = heads
            .iter()
            .find(|head| width.saturating_sub(fixed(head)) >= wanted)
            .unwrap_or(&heads[heads.len() - 1]);

        let mut spans = vec![Span::styled(
            format!("{glyph} Goal ({head}{separator}"),
            style,
        )];
        let mut used = spans_width(&spans) + 1;
        if let Some(reason) = reason {
            // A reason that does not fit runs to the edge of the row, like the reference:
            // no closing bracket and no objective after it.
            if reason.width() > width.saturating_sub(used) {
                let cut = ellipsize(&reason, width.saturating_sub(used - 1));
                spans.push(Span::styled(cut, style));
                return fit(spans, width, style);
            }
            used += reason.width();
            spans.push(Span::styled(reason, style));
        }
        spans.push(Span::styled(")", style));
        let room = width.saturating_sub(used + 2);
        if room >= OBJECTIVE_MIN_WIDTH {
            spans.push(Span::styled(
                format!(": {}", ellipsize(&objective, room)),
                style,
            ));
        }
        fit(spans, width, style)
    }

    /// `── ⠹ pondering…  · 14s · note ─────────── Chat title ─` over the full row: the live
    /// status stands at the left, the title of the chat at the right and takes at most half
    /// of the row. No status and no title is a plain rule.
    pub(super) fn title_rule(&self, state: &TuiState, width: usize) -> Line<'static> {
        let p = &self.palette;
        let rule = Style::default().fg(p.border);
        let face = state.processing.then(|| busy_face(state));
        let notice = (!state.status_message.is_empty())
            .then(|| clean(&state.status_message))
            .or_else(|| state.urgent.then(|| "urgent_finalization".to_owned()));
        let has_left = face.is_some() || notice.is_some();
        let face_width = face
            .as_ref()
            .map_or(0, |face| RULE_LEAD.width() + face.width() + 1);

        // The title yields to the busy face and never takes more than half of the row.
        let title = state
            .title
            .as_deref()
            .map(clean)
            .filter(|title| !title.is_empty());
        let block = title.as_ref().map_or(0, |title| {
            (title.width() + 3)
                .min(width / 2)
                .min(width.saturating_sub(face_width))
        });
        let title = title.filter(|_| block >= 3 + TITLE_MIN_WIDTH);
        let block = if title.is_some() { block } else { 0 };
        // The honor mark takes the richest form that fits next to the busy face; the title
        // gives way to it before the number does.
        let variants = state
            .honor
            .as_ref()
            .map(|mark| self.honor_variants(mark))
            .unwrap_or_default();
        let pick = |block: usize| {
            variants
                .iter()
                .find(|v| spans_width(v) + HONOR_FRAME + face_width + block <= width)
                .cloned()
        };
        let mut honor = pick(block);
        let (title, block) = if honor.is_none() && !variants.is_empty() && title.is_some() {
            honor = pick(0);
            (None, 0)
        } else {
            (title, block)
        };
        let honor_block = honor
            .as_ref()
            .map_or(0, |spans| spans_width(spans) + HONOR_FRAME);
        let left_room = width - block - honor_block;

        let mut spans = Vec::new();
        if has_left {
            spans.push(Span::styled(RULE_LEAD, rule));
            let mut used = RULE_LEAD.width();
            if let Some(face) = face {
                used += face.width();
                spans.push(Span::styled(face, Style::default().fg(p.colors.accent)));
                // The note gets what is left and stays out when that is too little to read.
                let room = left_room
                    .saturating_sub(used + 1)
                    .saturating_sub(BUSY_NOTICE_SEPARATOR.width());
                if let Some(notice) = notice.filter(|_| room >= NOTICE_MIN_WIDTH) {
                    spans.push(Span::styled(
                        format!("{BUSY_NOTICE_SEPARATOR}{}", ellipsize(&notice, room)),
                        Style::default().fg(p.status),
                    ));
                }
            } else if let Some(notice) = notice {
                let notice = ellipsize(&notice, left_room.saturating_sub(used + 1));
                spans.push(Span::styled(notice, Style::default().fg(p.status)));
            }
            spans.push(Span::styled(" ", rule));
        }
        let mut right = Vec::new();
        if let Some(title) = title {
            right.push(Span::styled(" ", rule));
            right.push(Span::styled(
                ellipsize(&title, block - 3),
                Style::default().fg(p.colors.secondary),
            ));
            right.push(Span::styled(" ─", rule));
        }
        if let Some(honor) = honor {
            right.push(Span::styled(" ", rule));
            right.extend(honor);
            right.push(Span::styled(" ─", rule));
        }
        let gap = width.saturating_sub(spans_width(&spans) + spans_width(&right));
        spans.push(Span::styled("─".repeat(gap), rule));
        spans.extend(right);
        fit(spans, width, rule)
    }

    /// The plain rule under the input.
    pub(super) fn bottom_rule(&self, width: usize) -> Line<'static> {
        Line::from(Span::styled(
            "─".repeat(width),
            Style::default().fg(self.palette.border),
        ))
    }

    /// The level of what is left in a window: plain above 50 %, then warning, orange and a
    /// bold error below 5 %.
    fn level_style(&self, remaining: f64) -> Style {
        let style = Style::default().fg(self.palette.status);
        if remaining < 5.0 {
            style
                .fg(self.palette.colors.error)
                .add_modifier(Modifier::BOLD)
        } else if remaining < 25.0 {
            style.fg(Color::Rgb(255, 140, 0))
        } else if remaining < 50.0 {
            style.fg(self.palette.colors.warning)
        } else {
            style
        }
    }

    /// The words, the empty cells and the separators of the limits field.
    fn muted(&self) -> Style {
        Style::default().fg(self.palette.colors.secondary)
    }

    /// The time left until a reset in at most two units (`3d 4h`, `2h 35m`, `35m`, `<1m`).
    fn countdown(&self, left: Duration) -> String {
        let seconds = left.as_secs();
        let unit = |key: &str| self.translator.text(key, &[]);
        if left > DAY {
            format!(
                "{}{} {}{}",
                seconds / 86_400,
                unit("status.unitDay"),
                seconds % 86_400 / 3600,
                unit("status.unitHour")
            )
        } else if seconds >= 3600 {
            format!(
                "{}{} {}{}",
                seconds / 3600,
                unit("status.unitHour"),
                seconds % 3600 / 60,
                unit("status.unitMinute")
            )
        } else if seconds >= 60 {
            format!("{}{}", seconds / 60, unit("status.unitMinute"))
        } else {
            unit("status.lessThanMinute")
        }
    }

    /// One window of the limits field: `5 hours ▰▰▰▰▰▰▰▱▱▱ 70% left, resets in 2h 35m`. The
    /// percent is what is left, not what is used. A window without data is the label and `—`.
    fn window_spans(
        &self,
        label: &str,
        window: Option<&Window>,
        stale: bool,
        tier: LimitTier,
        wall: DateTime<Utc>,
    ) -> Vec<Span<'static>> {
        let muted = self.muted();
        let mut spans = vec![Span::styled(self.translator.text(label, &[]), muted)];
        let Some(window) = window else {
            spans.push(Span::styled(" —", muted));
            return spans;
        };
        let level = self.level_style(window.remaining);
        let cells = tier.bar_cells();
        if cells > 0 {
            let filled = bar_cells(window.remaining, cells);
            spans.push(Span::styled(" ", muted));
            if filled > 0 {
                spans.push(Span::styled(BAR_FILLED.repeat(filled), level));
            }
            if filled < cells {
                spans.push(Span::styled(BAR_EMPTY.repeat(cells - filled), muted));
            }
        }
        let left = window
            .reset
            .filter(|_| tier.shows_reset())
            .and_then(|reset| reset_left(reset, wall))
            .map(|left| self.countdown(left));
        let say = |key: &str, args: &[&str]| self.translator.text(key, args);
        let sentence = match (tier, left.as_deref()) {
            (LimitTier::Full, Some(left)) => say("status.limitLeftResets", &[PERCENT_MARK, left]),
            (LimitTier::Short, Some(left)) => say("status.limitLeftReset", &[PERCENT_MARK, left]),
            (LimitTier::Compact, Some(left)) => say("status.limitReset", &[PERCENT_MARK, left]),
            (LimitTier::Full | LimitTier::Short, None) => say("status.limitLeft", &[PERCENT_MARK]),
            _ => PERCENT_MARK.to_owned(),
        };
        // The percent has its own color. A catalog without the placeholder still shows it.
        let (before, after) = sentence.split_once(PERCENT_MARK).map_or(
            (String::new(), format!(" {sentence}")),
            |(before, after)| (before.to_owned(), after.to_owned()),
        );
        spans.push(Span::styled(format!(" {before}"), muted));
        spans.push(Span::styled(percent_text(window.remaining, stale), level));
        if !after.is_empty() {
            spans.push(Span::styled(after, muted));
        }
        spans
    }

    /// The limits field at the right end of the status row: the 5 hour window, then the
    /// week. Empty for a provider without limits.
    fn limit_spans(
        &self,
        state: &TuiState,
        tier: LimitTier,
        wall: DateTime<Utc>,
    ) -> Vec<Span<'static>> {
        let Some(limits) = &state.limits else {
            return Vec::new();
        };
        let muted = self.muted();
        let mut spans = vec![Span::styled(" ", muted)];
        if tier == LimitTier::Left {
            let word = self.translator.text("status.limitsLeft", &[]);
            spans.push(Span::styled(format!("{word} "), muted));
        }
        spans.extend(self.window_spans(
            tier.session_label(),
            limits.session.as_ref(),
            limits.stale,
            tier,
            wall,
        ));
        spans.push(Span::styled(LIMIT_SEPARATOR, muted));
        spans.extend(self.window_spans(
            "status.week",
            limits.week.as_ref(),
            limits.stale,
            tier,
            wall,
        ));
        spans
    }

    /// The limits field and the parts at its left, for the fullest look of the field that
    /// leaves the model and the context whole. When none does, the field keeps the word
    /// `left`, or drops it on a row that cannot hold even that; the parts give way as usual.
    fn fit_limits(
        &self,
        state: &TuiState,
        model: &str,
        width: usize,
        now: Instant,
        wall: DateTime<Utc>,
    ) -> (Vec<Span<'static>>, Vec<Part>) {
        let try_tier = |tier: LimitTier| {
            let limits = self.limit_spans(state, tier, wall);
            let inner = width.saturating_sub(2 + spans_width(&limits));
            let parts = self.status_parts(state, model, inner + 2, now);
            let kept = kept_parts(&parts, inner);
            let whole = kept.iter().take(WHOLE_PARTS).all(|kept| *kept);
            (limits, parts, whole)
        };
        for tier in LimitTier::ALL {
            let (limits, parts, whole) = try_tier(tier);
            if whole || limits.is_empty() {
                return (limits, parts);
            }
        }
        let (limits, parts, _) = try_tier(LimitTier::Left);
        if spans_width(&limits) + 2 <= width {
            return (limits, parts);
        }
        let (limits, parts, _) = try_tier(LimitTier::Bare);
        (limits, parts)
    }

    pub(super) fn status_row(
        &self,
        state: &TuiState,
        model: &str,
        width: usize,
        now: Instant,
    ) -> Line<'static> {
        self.status_row_at(state, model, width, now, Utc::now())
    }

    /// The row under the input: `☤ model · context · … · path (branch)` at the left, dim, parts
    /// that have no data left out, and the limits field at the right end. A narrow row drops
    /// the least important parts first. `wall` is the time of the reset countdowns.
    fn status_row_at(
        &self,
        state: &TuiState,
        model: &str,
        width: usize,
        now: Instant,
        wall: DateTime<Utc>,
    ) -> Line<'static> {
        let p = &self.palette;
        let dim = Style::default().fg(p.status);
        let (limits, parts) = self.fit_limits(state, model, width, now, wall);
        let inner = width.saturating_sub(2 + spans_width(&limits));
        let kept = kept_parts(&parts, inner);

        let mut spans = vec![Span::raw(" ")];
        let mut first = true;
        for (part, keep) in parts.into_iter().zip(kept) {
            if !keep {
                continue;
            }
            if !first {
                spans.push(Span::styled(PART_SEPARATOR, dim));
            }
            first = false;
            spans.push(Span::styled(part.text, part.style));
        }
        if first {
            // The model stays even when the row is too narrow for all of it.
            spans.push(Span::styled(
                ellipsize(&self.model_part(state, model), inner),
                Style::default()
                    .fg(p.colors.accent)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        let used = spans_width(&spans) - 1;

        let hints_width = HINTS.width();
        let show_hints = width >= HINTS_MIN_WIDTH && used + 2 + hints_width <= inner;
        let reserved = if show_hints { hints_width + 2 } else { 0 };
        let room = inner.saturating_sub(used + reserved + PART_SEPARATOR.width());
        if room >= PATH_MIN_WIDTH {
            let path = path_label(
                &self.cwd,
                dirs::home_dir().as_deref(),
                state.git_branch.as_deref(),
            );
            if !path.is_empty() {
                spans.push(Span::styled(PART_SEPARATOR, dim));
                spans.push(Span::styled(cut_start(&path, room), dim));
            }
        }
        if show_hints {
            let tail = hints_width + 1 + spans_width(&limits);
            let gap = width.saturating_sub(spans_width(&spans) + tail);
            spans.push(Span::raw(" ".repeat(gap)));
            spans.push(Span::styled(HINTS, dim));
        }
        if !limits.is_empty() {
            let gap = width.saturating_sub(spans_width(&spans) + spans_width(&limits) + 1);
            spans.push(Span::raw(" ".repeat(gap)));
            spans.extend(limits);
        }
        fit(spans, width, Style::default())
    }

    /// `☤ claude-opus-5-5 xhigh`
    fn model_part(&self, state: &TuiState, model: &str) -> String {
        let effort = state
            .effort
            .as_deref()
            .map_or_else(String::new, |effort| format!(" {}", clean(effort)));
        format!("☤ {}{effort}", short_model(model))
    }

    /// The parts that have data, in the order of the row.
    fn status_parts(&self, state: &TuiState, model: &str, width: usize, now: Instant) -> Vec<Part> {
        let p = &self.palette;
        let segs = status_bar_segments(width);
        let dim = Style::default().fg(p.status);
        let mut parts = vec![Part {
            text: self.model_part(state, model),
            style: Style::default()
                .fg(p.colors.accent)
                .add_modifier(Modifier::BOLD),
            rank: 0,
        }];
        let mut part =
            |text: String, style: Style, rank: u8| parts.push(Part { text, style, rank });

        let usage = state.usage.as_ref().filter(|usage| usage.total_tokens > 0);
        let window = state.context_max.filter(|max| *max > 0);
        if let Some(usage) = usage {
            let used = usage.total_tokens;
            let text = match window {
                Some(_) if segs.compact_ctx => format!("~{} tok", compact_number(used)),
                Some(max) => format!("~{}/{}", compact_number(used), compact_number(max as u64)),
                None => format!("{} tok", compact_number(used)),
            };
            part(text, dim, 1);
        }
        let free = usage.zip(window).map_or_else(
            || "—".to_string(),
            |(usage, max)| {
                format!(
                    "~{}",
                    compact_number((max as u64).saturating_sub(usage.total_tokens))
                )
            },
        );
        part(
            format!("{free} {}", self.translator.text("status.free", &[])),
            dim,
            1,
        );
        if let Some((usage, max)) = usage.zip(window).filter(|_| segs.bar && !segs.compact_ctx) {
            let percent = (usage.total_tokens as f64 / max as f64 * 100.0)
                .round()
                .clamp(0.0, 100.0) as usize;
            let filled = ((percent * 10 + 50) / 100).min(10);
            // Thresholds of the reference `ctxBarColor`: green below 50, yellow to 80, red above.
            let (color, weight) = match percent {
                0..=49 => (p.colors.success, Modifier::empty()),
                50..=80 => (p.colors.warning, Modifier::empty()),
                81..=94 => (p.colors.error, Modifier::empty()),
                _ => (p.colors.error, Modifier::BOLD),
            };
            part(
                format!(
                    "[{}{}] ~{percent}%",
                    "█".repeat(filled),
                    "░".repeat(10 - filled)
                ),
                Style::default().fg(color).add_modifier(weight),
                3,
            );
        }
        if segs.cache_hit {
            if let Some(percent) = state
                .usage
                .as_ref()
                .and_then(hermes_core::UsageStats::cache_read_percent)
            {
                part(format!("◎ {percent}%"), dim, 7);
            }
            match cache_mark_of(state, now) {
                Some(CacheMark::Live(left)) => part(
                    format!("● live {}", clock(left)),
                    Style::default().fg(p.colors.success),
                    8,
                ),
                Some(CacheMark::Cold) => {
                    part("○ cold".into(), Style::default().fg(p.colors.warning), 8);
                }
                None => {}
            }
        }
        if let Some(timing) = state.request_timing {
            if segs.latency {
                part(format!("◷ {}", request_time(timing.mean())), dim, 9);
            }
            let output = state
                .usage
                .as_ref()
                .map_or(0, |usage| usage.completion_tokens);
            if segs.tps && output > 0 && !timing.last.is_zero() {
                let speed = (output as f64 / timing.last.as_secs_f64()).round() as u64;
                part(format!("↑ {speed} t/s"), dim, 10);
            }
        }
        if segs.duration {
            part(
                clock(now.saturating_duration_since(state.chat_opened_at)),
                dim,
                6,
            );
            if let Some(turn) = state.last_turn {
                part(format!("⏲ {}", clock(turn)), dim, 5);
            }
            if let Some(answered) = state.answered_at {
                part(
                    format!("✓ {}", clock(now.saturating_duration_since(answered))),
                    dim,
                    4,
                );
            }
        }
        if let Some(cost) = state
            .usage
            .as_ref()
            .and_then(|usage| usage.estimated_cost)
            .filter(|cost| *cost > 0.0)
        {
            part(format_cost(cost), dim, 2);
        }
        parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    fn text(line: &Line<'static>) -> String {
        super::super::line_text(line)
    }

    #[test]
    fn clock_shows_seconds_below_a_minute_then_minutes() {
        assert_eq!(clock(Duration::from_secs(0)), "0s");
        assert_eq!(clock(Duration::from_secs(59)), "59s");
        assert_eq!(clock(Duration::from_secs(60)), "1m");
        assert_eq!(clock(Duration::from_secs(119)), "1m");
        assert_eq!(clock(Duration::from_secs(8 * 3600 + 46 * 60 + 5)), "8h 46m");
    }

    #[test]
    fn cache_is_live_for_five_minutes_after_the_last_request_then_cold() {
        let live = |secs| CacheMark::Live(Duration::from_secs(secs));
        assert_eq!(cache_mark(Duration::from_secs(0)), live(300));
        assert_eq!(cache_mark(Duration::from_secs(240)), live(60));
        assert_eq!(cache_mark(Duration::from_secs(299)), live(1));
        assert_eq!(cache_mark(Duration::from_secs(300)), CacheMark::Cold);
        assert_eq!(cache_mark(Duration::from_secs(4000)), CacheMark::Cold);
    }

    fn state_with_cache(now: Instant, since_request: Duration) -> TuiState {
        let mut state = TuiState::default();
        state.usage = Some(hermes_core::UsageStats {
            prompt_tokens: 1000,
            completion_tokens: 90,
            total_tokens: 1090,
            cache_read_tokens: 930,
            ..Default::default()
        });
        state.request_timing = Some(hermes_agent::RequestTiming {
            count: 1,
            total: Duration::from_secs(1),
            last: Duration::from_secs(1),
            last_ended: now - since_request,
        });
        state
    }

    #[test]
    fn status_row_shows_live_then_cold_by_the_time_passed() {
        // The time is an argument: no sleep, no clock of the test machine.
        let view = View::new(&Theme::default_theme());
        let now = Instant::now();
        let at = |since: Duration| {
            text(&view.status_row(&state_with_cache(now, since), "test-model", 160, now))
        };
        let live = at(Duration::from_secs(60));
        assert!(live.contains("● live 4m"), "{live}");
        let cold = at(Duration::from_secs(301));
        assert!(cold.contains("○ cold") && !cold.contains("live"), "{cold}");
        // No cache tokens in the last request: no marker at all.
        let mut state = state_with_cache(now, Duration::from_secs(10));
        state.usage.as_mut().unwrap().cache_read_tokens = 0;
        let plain = text(&view.status_row(&state, "test-model", 160, now));
        assert!(
            !plain.contains("live") && !plain.contains("cold"),
            "{plain}"
        );
    }

    #[test]
    fn clock_wait_lands_on_the_next_change_of_a_shown_text() {
        let now = Instant::now();
        let mut state = TuiState::default();
        // Under a minute the text moves every second.
        state.chat_opened_at = now - Duration::from_millis(1_250);
        let wait = clock_wait(&state, now);
        assert!(
            wait > Duration::from_millis(740) && wait < Duration::from_millis(760),
            "{wait:?}"
        );
        // Above a minute only the minutes move.
        state.chat_opened_at = now - Duration::from_secs(90);
        let wait = clock_wait(&state, now);
        assert!(
            wait > Duration::from_secs(29) && wait <= Duration::from_secs(31),
            "{wait:?}"
        );
        // A countdown asks for a redraw when its text changes.
        let state = state_with_cache(now, Duration::from_millis(240_500));
        assert!(clock_wait(&state, now) < Duration::from_secs(1));
        // It never asks for a redraw at once, so the loop cannot spin.
        assert!(clock_wait(&state, now) >= CLOCK_SLACK);
    }

    #[test]
    fn branch_comes_from_head_of_a_folder_a_worktree_and_a_detached_head() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let nested = repo.join("src/deep");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feature/x\n").unwrap();
        assert_eq!(git_branch(&nested).as_deref(), Some("feature/x"));

        // `.git` as a file points at the real folder; a detached HEAD is a hash.
        let tree = root.path().join("tree");
        let admin = root.path().join("admin");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        std::fs::write(
            admin.join("HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        assert_eq!(git_branch(&tree).as_deref(), Some("0123456"));
    }

    #[test]
    fn path_label_turns_home_into_a_tilde_and_cuts_from_the_left() {
        let home = Path::new("/home/user");
        assert_eq!(
            path_label("/home/user/code/x", Some(home), Some("main")),
            "~/code/x (main)"
        );
        assert_eq!(path_label("/home/user", Some(home), None), "~");
        assert_eq!(
            path_label("/home/username", Some(home), None),
            "/home/username"
        );
        assert_eq!(
            cut_start("~/code/hermes-agent-rs (main)", 12),
            "…t-rs (main)"
        );
        assert_eq!(cut_start("~/work/project (main)", 12), "…ject (main)");
        assert_eq!(cut_start("short", 12), "short");
        assert_eq!(cut_start("абвгдежз", 4), "…ежз");
    }

    /// Seconds until the reset of the test windows: 2h 35m and 8h 35m plus half a minute, so
    /// the few milliseconds between building a state and drawing it change no shown unit.
    const SESSION_LEFT: i64 = 2 * 3600 + 35 * 60 + 30;
    const WEEK_LEFT: i64 = 8 * 3600 + 35 * 60 + 30;

    /// A state with limits. A window is (what is left in percent, seconds until its reset;
    /// a negative number is a reset in the past).
    fn limits_state(
        session: Option<(f64, Option<i64>)>,
        week: Option<(f64, Option<i64>)>,
    ) -> TuiState {
        use hermes_agent::account_usage::{Limits, Window};
        let wall = chrono::Utc::now();
        let window = |(remaining, reset): (f64, Option<i64>)| Window {
            remaining,
            reset: reset.map(|seconds| wall + chrono::Duration::seconds(seconds)),
        };
        let mut state = TuiState::default();
        state.limits = Some(Limits {
            week: week.map(window),
            session: session.map(window),
            stale: false,
        });
        state
    }

    fn span_with<'a>(line: &'a Line<'static>, content: &str) -> &'a Span<'static> {
        line.spans
            .iter()
            .find(|span| span.content == content)
            .unwrap_or_else(|| panic!("no span {content:?} in {}", text(line)))
    }

    /// Which look of the limits a row shows, 1 is the fullest.
    fn limits_tier(row: &str, ru: bool) -> u8 {
        let has = |part: &str| row.contains(part);
        match ru {
            false if has("resets in") => 1,
            false if has("left, reset ") => 2,
            false if has(", reset ") => 3,
            false if has("left: ") => 4,
            true if has("сброс через") => 1,
            true if has("осталось 70%, сброс") => 2,
            true if has(", сброс ") => 3,
            true if has("осталось: ") => 4,
            _ => 5,
        }
    }

    #[test]
    fn limits_say_what_is_left_and_when_they_reset() {
        use ratatui::style::Color;
        let en = View::new(&Theme::default_theme());
        let mut ru = View::new(&Theme::default_theme());
        ru.set_language("ru");
        let line =
            |view: &View, state: &TuiState| view.status_row(state, "model", 250, Instant::now());
        let row = |view: &View, state: &TuiState| text(&line(view, state)).trim_end().to_owned();
        let both = limits_state(
            Some((70.0, Some(SESSION_LEFT))),
            Some((25.0, Some(WEEK_LEFT))),
        );

        // The 5 hour window stands first. The percent is what is left, the bar shows it.
        let shown = row(&en, &both);
        assert!(
            shown.ends_with(
                "5 hours ▰▰▰▰▰▰▰▱▱▱ 70% left, resets in 2h 35m │ \
                 week ▰▰▱▱▱▱▱▱▱▱ 25% left, resets in 8h 35m"
            ),
            "{shown}"
        );
        let shown = row(&ru, &both);
        assert!(
            shown.ends_with(
                "5 часов ▰▰▰▰▰▰▰▱▱▱ осталось 70%, сброс через 2ч 35м │ \
                 неделя ▰▰▱▱▱▱▱▱▱▱ осталось 25%, сброс через 8ч 35м"
            ),
            "{shown}"
        );

        // The level colors the filled cells and the percent. The empty cells, the words and
        // the separator stay muted.
        let muted = en.palette.colors.secondary;
        let orange = Color::Rgb(255, 140, 0);
        for (left, level, bold) in [
            (100.0, en.palette.status, false),
            (50.0, en.palette.status, false),
            (49.9, en.palette.colors.warning, false),
            (25.0, en.palette.colors.warning, false),
            (24.9, orange, false),
            (5.0, orange, false),
            (4.9, en.palette.colors.error, true),
            (0.0, en.palette.colors.error, true),
        ] {
            let state = limits_state(
                Some((left, Some(SESSION_LEFT))),
                Some((100.0, Some(WEEK_LEFT))),
            );
            let shown = line(&en, &state);
            let first = |mark: char| {
                shown
                    .spans
                    .iter()
                    .find(|span| span.content.starts_with(mark))
            };
            let mut colored = vec![span_with(&shown, &format!("{}%", left.floor()))];
            if left > 0.0 {
                colored.push(first('▰').unwrap());
            }
            for span in colored {
                assert_eq!(span.style.fg, Some(level), "{left}: {}", text(&shown));
                assert_eq!(span.style.add_modifier.contains(Modifier::BOLD), bold);
            }
            let mut quiet = vec![
                span_with(&shown, "5 hours"),
                span_with(&shown, " │ "),
                span_with(&shown, " left, resets in 2h 35m"),
            ];
            if left < 100.0 {
                quiet.push(first('▱').unwrap());
            }
            for span in quiet {
                assert_eq!(span.style.fg, Some(muted), "{left}: {}", text(&shown));
                assert!(!span.style.add_modifier.contains(Modifier::BOLD));
            }
        }

        // Cells are floored, an open window has one at least and only 100 % has them all.
        for (left, bar, percent) in [
            (0.0, "▱▱▱▱▱▱▱▱▱▱", "0%"),
            (0.4, "▰▱▱▱▱▱▱▱▱▱", "<1%"),
            (5.0, "▰▱▱▱▱▱▱▱▱▱", "5%"),
            (99.9, "▰▰▰▰▰▰▰▰▰▱", "99%"),
            (100.0, "▰▰▰▰▰▰▰▰▰▰", "100%"),
        ] {
            let state = limits_state(
                Some((left, Some(SESSION_LEFT))),
                Some((25.0, Some(WEEK_LEFT))),
            );
            let shown = row(&en, &state);
            let want = format!("5 hours {bar} {percent} left, resets in 2h 35m │ week");
            assert!(shown.contains(&want), "{want} not in {shown}");
            let shown = row(&ru, &state);
            let want = format!("5 часов {bar} осталось {percent}, сброс через 2ч 35м │ неделя");
            assert!(shown.contains(&want), "{want} not in {shown}");
        }

        // Stale numbers carry a tilde.
        let mut state = limits_state(
            Some((0.4, Some(SESSION_LEFT))),
            Some((25.0, Some(WEEK_LEFT))),
        );
        state.limits.as_mut().unwrap().stale = true;
        let shown = row(&en, &state);
        assert!(
            shown.contains("▰▱▱▱▱▱▱▱▱▱ ~<1% left") && shown.contains("▰▰▱▱▱▱▱▱▱▱ ~25% left"),
            "{shown}"
        );

        // A window without data has no bar and no reset.
        let state = limits_state(None, Some((25.0, Some(WEEK_LEFT))));
        let shown = row(&en, &state);
        assert!(
            shown.contains("5 hours — │ week ▰▰▱▱▱▱▱▱▱▱ 25% left"),
            "{shown}"
        );
        let state = limits_state(Some((70.0, Some(SESSION_LEFT))), None);
        assert!(row(&en, &state).ends_with("resets in 2h 35m │ week —"));
        assert!(row(&ru, &state).ends_with("сброс через 2ч 35м │ неделя —"));
        let state = limits_state(None, None);
        assert!(row(&en, &state).ends_with("5 hours — │ week —"));
        assert!(row(&ru, &state).ends_with("5 часов — │ неделя —"));

        // No reset time, or one that has passed: the reset part is left out.
        for reset in [None, Some(-60)] {
            let state = limits_state(Some((70.0, reset)), Some((25.0, reset)));
            let shown = row(&en, &state);
            assert!(
                shown.ends_with("5 hours ▰▰▰▰▰▰▰▱▱▱ 70% left │ week ▰▰▱▱▱▱▱▱▱▱ 25% left"),
                "{shown}"
            );
            let shown = row(&ru, &state);
            assert!(
                shown.ends_with("5 часов ▰▰▰▰▰▰▰▱▱▱ осталось 70% │ неделя ▰▰▱▱▱▱▱▱▱▱ осталось 25%"),
                "{shown}"
            );
        }

        // Two units at most: days and hours above a day, hours and minutes, minutes, `<1m`.
        for (seconds, en_left, ru_left) in [
            (3 * 86_400 + 4 * 3600 + 30, "3d 4h", "3д 4ч"),
            (86_400 + 30, "1d 0h", "1д 0ч"),
            (23 * 3600 + 59 * 60 + 30, "23h 59m", "23ч 59м"),
            (2 * 3600 + 30, "2h 0m", "2ч 0м"),
            (35 * 60 + 30, "35m", "35м"),
            (90, "1m", "1м"),
            (30, "<1m", "<1м"),
        ] {
            let state = limits_state(Some((70.0, Some(seconds))), None);
            let shown = row(&en, &state);
            assert!(
                shown.contains(&format!("70% left, resets in {en_left} │ week —")),
                "{shown}"
            );
            let shown = row(&ru, &state);
            assert!(
                shown.contains(&format!("осталось 70%, сброс через {ru_left} │ неделя —")),
                "{shown}"
            );
        }
    }

    #[test]
    fn limits_get_shorter_before_the_model_and_the_context_do() {
        let now = Instant::now();
        let mut state = state_with_cache(now, Duration::from_secs(10));
        state.context_max = Some(1_000_000);
        state.effort = Some("xhigh".into());
        state.limits = limits_state(
            Some((70.0, Some(SESSION_LEFT))),
            Some((25.0, Some(WEEK_LEFT))),
        )
        .limits;
        let en = View::new(&Theme::default_theme());
        let mut ru = View::new(&Theme::default_theme());
        ru.set_language("ru");
        // (width, the look that shows). The model and the context need 35 cells, so a look
        // shows from that width plus its own width and the two margins of the row.
        let pins = |ru: bool| -> Vec<(usize, u8)> {
            if ru {
                vec![
                    (250, 1),
                    (142, 1),
                    (141, 2),
                    (120, 2),
                    (119, 3),
                    (97, 3),
                    (96, 4),
                    (67, 4),
                    (66, 4),
                    (32, 4),
                    (31, 5),
                ]
            } else {
                vec![
                    (250, 1),
                    (128, 1),
                    (127, 2),
                    (110, 2),
                    (109, 3),
                    (95, 3),
                    (94, 4),
                    (61, 4),
                    (60, 4),
                    (26, 4),
                    (25, 5),
                ]
            }
        };
        for (view, is_ru) in [(&en, false), (&ru, true)] {
            for (width, tier) in pins(is_ru) {
                let line = view.status_row(&state, "claude-opus-5-5", width, now);
                let row = text(&line);
                assert_eq!(limits_tier(&row, is_ru), tier, "{width}: {row:?}");
                assert_eq!(row.width(), width, "{width}: {row:?}");
                // The percents are never cut.
                assert!(
                    row.contains("70%") && row.contains("25%"),
                    "{width}: {row:?}"
                );
                // The model and the context stay whole as long as a look can leave room.
                let context_room = if is_ru { 67 } else { 61 };
                if width >= context_room {
                    assert!(
                        row.contains("☤ claude-opus-5-5 xhigh")
                            && (row.contains("~1.1k tok") || row.contains("~1.1k/1M")),
                        "{width}: {row:?}"
                    );
                } else if width >= 60 {
                    // Not even the shortest word fits: the context gives way, as it did.
                    assert!(!row.contains("~1.1k"), "{width}: {row:?}");
                }
            }
            // The look only gets shorter while the row narrows; both percents stay.
            let mut last = 1;
            for width in (40..=250).rev() {
                let row = text(&view.status_row(&state, "claude-opus-5-5", width, now));
                let tier = limits_tier(&row, is_ru);
                assert!(tier >= last, "{width}: {row:?}");
                assert_eq!(row.width(), width, "{width}: {row:?}");
                assert!(
                    row.contains("70%") && row.contains("25%"),
                    "{width}: {row:?}"
                );
                last = tier;
            }
        }
        // The key hints stay when there is room for them.
        let wide = text(&en.status_row(&state, "claude-opus-5-5", 250, now));
        assert!(wide.contains("/ commands · @ files"), "{wide:?}");
    }

    #[test]
    fn clock_wait_follows_the_reset_countdown() {
        let now = Instant::now();
        let mut state = TuiState::default();
        // The chat is an hour old to the second: its own clock changes in a minute.
        state.chat_opened_at = now - Duration::from_secs(3600);
        let near = |wait: Duration, seconds: f64| {
            assert!(
                (wait.as_secs_f64() - seconds).abs() < 1.0,
                "{wait:?} is not about {seconds} s"
            );
            assert!(wait >= CLOCK_SLACK);
        };
        near(clock_wait(&state, now), 60.0);

        // Hours and minutes change on the minute, so the wait ends there.
        state.limits = limits_state(Some((70.0, Some(5 * 3600 + 10 * 60 + 20))), None).limits;
        near(clock_wait(&state, now), 20.0);
        // The nearer of the two windows decides.
        state.limits = limits_state(
            Some((70.0, Some(5 * 3600 + 10 * 60 + 40))),
            Some((25.0, Some(8 * 3600 + 35 * 60 + 25))),
        )
        .limits;
        near(clock_wait(&state, now), 25.0);
        // Under a minute the text `<1m` holds until the reset passes: no wake each second.
        state.limits = limits_state(Some((70.0, Some(25))), None).limits;
        near(clock_wait(&state, now), 25.0);
        // A far reset never asks for more wakes than the chat clock does.
        state.limits = limits_state(
            None,
            Some((25.0, Some(3 * 86_400 + 4 * 3600 + 40 * 60 + 10))),
        )
        .limits;
        near(clock_wait(&state, now), 60.0);
        // A reset in the past, a window without a reset and a window without data wake nothing.
        for window in [Some((70.0, Some(-60))), Some((70.0, None)), None] {
            state.limits = limits_state(window, None).limits;
            near(clock_wait(&state, now), 60.0);
        }

        // With a fixed wall clock the wait is exact: it ends at the change of the text.
        use hermes_agent::account_usage::{Limits, Window};
        let wall: DateTime<Utc> = "2030-01-01T09:00:00Z".parse().unwrap();
        let ahead = |seconds: i64| Window {
            remaining: 70.0,
            reset: Some(wall + chrono::Duration::seconds(seconds)),
        };
        state.limits = Some(Limits {
            session: Some(ahead(5 * 3600 + 10 * 60 + 20)),
            week: Some(ahead(3 * 86_400 + 4 * 3600 + 40 * 60 + 10)),
            stale: false,
        });
        assert_eq!(
            clock_wait_at(&state, now, wall),
            Duration::from_secs(20) + CLOCK_SLACK
        );
        // Above a day only the hours move, so the wait runs to the next full hour. At 24 hours
        // and below the minutes move.
        let wait = |seconds: u64| countdown_wait(Duration::from_secs(seconds));
        assert_eq!(
            wait(3 * 86_400 + 4 * 3600 + 40 * 60 + 10),
            Duration::from_secs(2410) + CLOCK_SLACK
        );
        assert_eq!(wait(86_400 + 30), Duration::from_secs(30) + CLOCK_SLACK);
        assert_eq!(wait(86_400), CLOCK_SLACK);
        assert_eq!(
            wait(2 * 3600 + 35 * 60 + 20),
            Duration::from_secs(20) + CLOCK_SLACK
        );
        assert_eq!(wait(3600), CLOCK_SLACK);
        assert_eq!(wait(59), Duration::from_secs(59) + CLOCK_SLACK);

        // Walk the countdowns to their end: each wake lands on a new text, and the text does
        // not change before it.
        let view = View::new(&Theme::default_theme());
        for (start, wakes) in [(90, Some(2)), (3600 + 20, None), (25 * 3600 + 30, None)] {
            let reset = wall + chrono::Duration::seconds(start);
            let (mut at, mut count) = (wall, 0);
            while let Some(left) = reset_left(reset, at) {
                let shown = view.countdown(left);
                let wait = countdown_wait(left);
                let early = at
                    + chrono::Duration::from_std(wait - CLOCK_SLACK - Duration::from_millis(1))
                        .unwrap();
                assert_eq!(
                    reset_left(reset, early).map(|l| view.countdown(l)),
                    Some(shown.clone()),
                    "{shown} woke late"
                );
                at += chrono::Duration::from_std(wait).unwrap();
                assert_ne!(
                    reset_left(reset, at).map(|l| view.countdown(l)),
                    Some(shown.clone()),
                    "{shown} woke early"
                );
                count += 1;
            }
            assert!(
                wakes.is_none_or(|wakes| wakes == count),
                "{start}: {count} wakes"
            );
        }
    }

    #[test]
    fn subscription_windows_are_independent() {
        use hermes_agent::account_usage::Limits;
        let view = View::new(&Theme::default_theme());
        let mut state = TuiState::default();
        let orange = ratatui::style::Color::Rgb(255, 140, 0);
        for (left, percent, color, bold) in [
            (50.0, "50%", view.palette.status, false),
            (49.9, "49%", view.palette.colors.warning, false),
            (25.0, "25%", view.palette.colors.warning, false),
            (24.9, "24%", orange, false),
            (5.0, "5%", orange, false),
            (4.9, "4%", view.palette.colors.error, true),
        ] {
            let reset = (chrono::Utc::now() + chrono::Duration::seconds(SESSION_LEFT)).to_rfc3339();
            state.limits = Some(Limits::from_payload(
                "anthropic",
                &serde_json::json!({
                    "five_hour":{"utilization":100.0-left,"resets_at":reset},
                    "seven_day":{"utilization":0}
                }),
            ));
            let line = view.status_row(&state, "model", 250, Instant::now());
            // The level of the 5 hour window colors its filled cells and its percent only.
            let bars: Vec<_> = line
                .spans
                .iter()
                .filter(|span| span.content.starts_with('▰'))
                .collect();
            assert_eq!(bars.len(), 2, "{}", text(&line));
            let session = [bars[0], span_with(&line, percent)];
            for span in session {
                assert_eq!(span.style.fg, Some(color), "{left}: {}", text(&line));
                assert_eq!(span.style.add_modifier.contains(Modifier::BOLD), bold);
            }
            // The week is full: it keeps the plain status color whatever the 5 hours say.
            let week = [bars[1], span_with(&line, "100%")];
            for span in week {
                assert_eq!(span.style.fg, Some(view.palette.status), "{left}");
                assert!(!span.style.add_modifier.contains(Modifier::BOLD));
            }
        }
        state.limits.as_mut().unwrap().stale = true;
        let row = text(&view.status_row(&state, "model", 250, Instant::now()));
        assert!(
            row.contains("week ▰▰▰▰▰▰▰▰▰▰ ~100%") && row.contains("~4% left"),
            "{row}"
        );
        // A narrow row keeps both percents.
        let row = text(&view.status_row(&state, "model", 40, Instant::now()));
        assert!(row.contains("~100%") && row.contains("~4%"), "{row}");
        let limits = Limits::from_payload(
            "openai-codex",
            &serde_json::json!({"rate_limit":{
                "primary_window":{"limit_window_seconds":604800,"used_percent":100,"reset_at":1800000000},
                "secondary_window":{"limit_window_seconds":18000,"used_percent":25}
            }}),
        );
        assert_eq!(limits.session.unwrap().remaining, 75.0);
        let week = limits.week.unwrap();
        assert_eq!(week.remaining, 0.0);
        assert_eq!(week.reset.unwrap().timestamp(), 1800000000);
    }

    #[test]
    fn a_narrow_row_shortens_the_limits_and_keeps_both_percents() {
        use hermes_agent::account_usage::Limits;
        let view = View::new(&Theme::default_theme());
        let state = limits_state(
            Some((80.0, Some(SESSION_LEFT))),
            Some((49.6, Some(86_400 + 4 * 3600 + 30))),
        );
        let row = |state: &TuiState, width| -> String {
            let line = view.status_row(state, "model", width, Instant::now());
            text(&line).trim_end().to_owned()
        };

        // 49.6 % is under 50 %: the number does not round up to 50.
        let wide = view.status_row(&state, "model", 250, Instant::now());
        assert!(
            text(&wide).trim_end().ends_with(
                "5 hours ▰▰▰▰▰▰▰▰▱▱ 80% left, resets in 2h 35m │ \
                 week ▰▰▰▰▱▱▱▱▱▱ 49% left, resets in 1d 4h"
            ),
            "{}",
            text(&wide)
        );
        assert_eq!(
            span_with(&wide, "49%").style.fg,
            Some(view.palette.colors.warning)
        );
        // Narrower: the bars get shorter, then the words, then the reset times go.
        assert!(
            row(&state, 100).ends_with(
                "5 hours ▰▰▰▰▱ 80% left, reset 2h 35m │ week ▰▰▱▱▱ 49% left, reset 1d 4h"
            ),
            "{}",
            row(&state, 100)
        );
        assert!(
            row(&state, 80).ends_with("5h ▰▰▰▰▱ 80%, reset 2h 35m │ week ▰▰▱▱▱ 49%, reset 1d 4h"),
            "{}",
            row(&state, 80)
        );
        assert!(
            row(&state, 50).ends_with("left: 5h 80% │ week 49%"),
            "{}",
            row(&state, 50)
        );
        // Narrowest: the percents stay, the word goes.
        assert!(
            row(&state, 20).ends_with(" 5h 80% │ week 49%"),
            "{}",
            row(&state, 20)
        );

        // An answer without a use and without a reset shows no number.
        let mut state = TuiState::default();
        state.limits = Some(Limits::from_payload(
            "anthropic",
            &serde_json::json!({"seven_day": {"utilization": "12"}, "five_hour": {"utilization": 140}}),
        ));
        assert!(
            row(&state, 250).ends_with("5 hours ▱▱▱▱▱▱▱▱▱▱ 0% left │ week —"),
            "{}",
            row(&state, 250)
        );
    }

    #[test]
    fn the_free_context_follows_the_use_and_never_goes_under_zero() {
        let view = View::new(&Theme::default_theme());
        let now = Instant::now();
        let mut state = state_with_cache(now, Duration::from_secs(10));
        state.context_max = Some(2_000);
        let row = |state: &TuiState| text(&view.status_row(state, "model", 200, now));
        assert!(row(&state).contains("~910 free"), "{}", row(&state));

        // After a compression the history is shorter.
        state.usage.as_mut().unwrap().total_tokens = 300;
        assert!(row(&state).contains("~1.7k free"), "{}", row(&state));
        // The history is longer than the window.
        state.usage.as_mut().unwrap().total_tokens = 5_000;
        assert!(row(&state).contains("~0 free"), "{}", row(&state));
        // A new chat has no use yet.
        state.usage = None;
        assert!(row(&state).contains("— free"), "{}", row(&state));
    }

    fn full_state(now: Instant) -> TuiState {
        let mut state = state_with_cache(now, Duration::from_secs(10));
        state.context_max = Some(1_000_000);
        state.effort = Some("xhigh".into());
        state.answered_at = Some(now - Duration::from_secs(30));
        state.last_turn = Some(Duration::from_secs(16));
        state.git_branch = Some("main".into());
        state.usage.as_mut().unwrap().estimated_cost = Some(0.42);
        state
    }

    #[test]
    fn narrow_rows_drop_parts_from_the_least_important_and_keep_model_and_context() {
        let view = View::new(&Theme::default_theme());
        let now = Instant::now();
        let state = full_state(now);
        let row = |width| text(&view.status_row(&state, "claude-opus-5-5", width, now));
        let wide = row(250);
        for part in [
            "☤ claude-opus-5-5 xhigh",
            "~1.1k/1M",
            "free",
            "◎ 93%",
            "● live",
            "◷ 1.0s",
            "↑ 90 t/s",
            "⏲ 16s",
            "✓ 30s",
            "$0.42",
            "/ commands · @ files",
        ] {
            assert!(wide.contains(part), "{part:?} missing in {wide:?}");
        }
        let narrow = row(40);
        assert!(
            narrow.contains("☤ claude-opus-5-5 xhigh") && narrow.contains("~1.1k tok"),
            "{narrow:?}"
        );
        for gone in ["t/s", "live", "[", "commands"] {
            assert!(!narrow.contains(gone), "{gone:?} in {narrow:?}");
        }
    }

    fn paused_goal(reason: &str) -> GoalRow {
        GoalRow {
            status: Status::Paused,
            turns: 20,
            limit: 20,
            objective: "Implement docs/tasks/3.md with Telegram updates".into(),
            notice: Some(reason.into()),
        }
    }

    const LONG_REASON: &str =
        "still blocked after 3 checks: The code, tests and review rounds are done and \
        the run is green (2276 tests passed), but 1 of 134 plan items is still open";

    #[test]
    fn goal_row_shows_the_reason_before_the_objective() {
        let view = View::new(&Theme::default_theme());
        let row = |goal: &GoalRow, width| text(&view.goal_row(goal, width));

        let wide = row(&paused_goal("Agent turn ended before completion"), 160);
        assert_eq!(
            wide.trim_end(),
            "⏸ Goal (paused — /goal resume to continue, 20/20 turns — Agent turn ended before \
             completion): Implement docs/tasks/3.md with Telegram updates"
        );
        // At 80 cells a long reason is cut at the edge; its start is readable.
        let at_80 = row(&paused_goal(LONG_REASON), 80);
        assert!(
            at_80.starts_with(
                "⏸ Goal (paused — /goal resume to continue, 20/20 turns — still blocked"
            ),
            "{at_80}"
        );
        assert!(at_80.trim_end().ends_with('…'), "{at_80}");
        assert_eq!(at_80.width(), 80, "{at_80}");
        assert!(!at_80.contains("Implement"), "{at_80}");

        // Parked and waiting say what the goal waits for.
        let with = |status| GoalRow {
            status,
            turns: 2,
            limit: 20,
            objective: "ship it".into(),
            notice: Some("until 10:00".into()),
        };
        assert_eq!(
            row(&with(Status::Parked), 80).trim_end(),
            "⏳ Goal (parked, 2/20 turns — until 10:00): ship it"
        );
        assert!(row(&with(Status::Waiting), 80)
            .starts_with("⏸ Goal (waiting on you, 2/20 turns — until 10:00"));

        let active = GoalRow {
            status: Status::Active,
            turns: 3,
            limit: 20,
            objective: "ship it".into(),
            notice: None,
        };
        assert_eq!(row(&active, 60).trim_end(), "⊙ Goal (3/20 turns): ship it");
        let done = GoalRow {
            status: Status::Done,
            ..active
        };
        assert!(row(&done, 60).starts_with("⊙ Goal (done, 3/20 turns): ship it"));
    }

    #[test]
    fn title_rule_has_the_live_status_at_the_left_and_the_title_at_the_right() {
        let view = View::new(&Theme::default_theme());
        let mut state = TuiState::default();
        let plain = text(&view.title_rule(&state, 60));
        assert_eq!(plain, "─".repeat(60));

        state.title = Some("Implement docs/tasks/3.md with Telegram updates".into());
        let titled = text(&view.title_rule(&state, 100));
        assert!(
            titled.ends_with(" Implement docs/tasks/3.md with Telegram updates ─"),
            "{titled}"
        );
        assert!(titled.starts_with("───"), "{titled}");

        // The title never takes more than half of the row and is cut with an ellipsis.
        let narrow = text(&view.title_rule(&state, 40));
        assert!(narrow.ends_with("… ─"), "{narrow}");
        assert!(
            narrow.width() == 40 && narrow.trim_start_matches('─').width() <= 20,
            "{narrow}"
        );

        state.processing = true;
        state.status_message = "LLM API retry in 3000ms (attempt 1/3): timeout".into();
        let busy = text(&view.title_rule(&state, 120));
        assert!(busy.starts_with("── "), "{busy}");
        assert!(
            busy.contains("pondering…") && busy.contains(" · LLM API retry"),
            "{busy}"
        );
        assert!(busy.ends_with("Telegram updates ─"), "{busy}");
    }

    #[test]
    fn the_row_names_the_urgent_mode() {
        let view = View::new(&Theme::default_theme());
        let mut state = TuiState::default();
        assert!(!text(&view.title_rule(&state, 80)).contains("urgent_finalization"));
        state.urgent = true;
        let row = text(&view.title_rule(&state, 80));
        assert!(row.contains("urgent_finalization"), "{row}");
        assert_eq!(row.width(), 80, "{row}");
    }

    /// The screen of a frame, row by row.
    fn screen_rows(buffer: &ratatui::buffer::Buffer) -> Vec<String> {
        buffer
            .content
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    fn draw(
        view: &mut View,
        state: &mut TuiState,
        goal: Option<&GoalRow>,
        width: u16,
        height: u16,
    ) -> Vec<String> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        let frame = terminal
            .draw(|frame| view.render(frame, state, None, "claude-opus-5-5", "session-a", goal))
            .unwrap();
        screen_rows(frame.buffer)
    }

    #[test]
    fn the_bottom_of_the_screen_stands_in_the_order_of_the_reference_at_every_width() {
        let mut view = View::new(&Theme::default_theme());
        let mut state = full_state(Instant::now());
        state.title = Some("Привет, нужен план для строки состояния".into());
        let goal = paused_goal(LONG_REASON);
        for width in 40..=250u16 {
            let rows = draw(&mut view, &mut state, Some(&goal), width, 14);
            let w = usize::from(width);
            let last = rows.len() - 1;
            // From the bottom: status row, plain rule, input, title rule, goal row.
            assert!(
                rows[last].contains("☤ claude-opus-5-5"),
                "{width}: {:?}",
                rows[last]
            );
            assert_eq!(rows[last - 1], "─".repeat(w), "plain rule at {width}");
            assert!(
                rows[last - 2].contains('❯'),
                "{width}: {:?}",
                rows[last - 2]
            );
            assert!(
                rows[last - 3].contains('─') && rows[last - 3].contains("Привет"),
                "{width}: {:?}",
                rows[last - 3]
            );
            assert!(
                rows[last - 4].starts_with("⏸ Goal (paused"),
                "{width}: {:?}",
                rows[last - 4]
            );
            // The rows run over the whole window, not the padded text column.
            for row in [last, last - 1, last - 3, last - 4] {
                assert_eq!(rows[row].width(), w, "row {row} at {width}");
            }
            assert!(
                !rows[last].starts_with("──"),
                "status row is not a rule at {width}"
            );
            // The key hints come with the reference width, and only when the parts leave room.
            let hints = rows[last].contains("/ commands · @ files");
            assert!(!hints || width >= 76, "{width}: {:?}", rows[last]);
            assert!(hints || width < 170, "{width}: {:?}", rows[last]);
        }
    }

    #[test]
    fn a_short_window_drops_the_goal_row_first_and_keeps_the_input() {
        let mut view = View::new(&Theme::default_theme());
        let mut state = full_state(Instant::now());
        let goal = paused_goal("blocked");
        // (height, rows that must be there): title rule, status row, plain rule, goal row.
        for (height, title, status, rule, goal_row) in [
            (1, false, false, false, false),
            (2, true, false, false, false),
            (3, true, true, false, false),
            (4, true, true, true, false),
            (5, true, true, true, true),
        ] {
            let rows = draw(&mut view, &mut state, Some(&goal), 60, height);
            let screen = rows.join("\n");
            assert!(screen.contains('❯'), "input at height {height}:\n{screen}");
            assert_eq!(
                screen.contains("☤"),
                status,
                "status at height {height}:\n{screen}"
            );
            assert_eq!(
                screen.contains("Goal ("),
                goal_row,
                "goal at height {height}:\n{screen}"
            );
            let rules = rows.iter().filter(|row| row.starts_with("──")).count();
            assert_eq!(
                rules,
                usize::from(title) + usize::from(rule),
                "rules at height {height}:\n{screen}"
            );
        }
    }

    #[test]
    fn the_title_rule_shows_the_busy_status_and_the_title_over_the_input() {
        let mut view = View::new(&Theme::default_theme());
        let mut state = TuiState::default();
        state.processing = true;
        state.title = Some("Implement the status row".into());
        let rows = draw(&mut view, &mut state, None, 100, 10);
        let title_row = &rows[rows.len() - 4];
        assert!(
            title_row.starts_with("── ") && title_row.contains("pondering"),
            "{title_row}"
        );
        assert!(
            title_row.ends_with("Implement the status row ─"),
            "{title_row}"
        );
    }

    #[test]
    fn every_bottom_row_is_as_wide_as_the_window_from_40_to_250_cells() {
        let mut view = View::new(&Theme::default_theme());
        view.cwd =
            "/home/user/code/очень/глубокий/путь/к/рабочей/папке/проекта/hermes-agent-rs".into();
        let now = Instant::now();
        let mut state = full_state(now);
        state.title = Some("Привет, нужен план для строки состояния и цели в терминале".into());
        state.status_message =
            "Повтор запроса через 3 секунды (попытка 1 из 3): тайм-аут сети".into();
        state.git_branch = Some("feature/очень-длинное-название-ветки".into());
        let goal = paused_goal(LONG_REASON);
        for width in 40..=250 {
            // Busy and idle: the live status changes the left part of the title rule.
            for processing in [true, false] {
                state.processing = processing;
                let rows = [
                    ("goal", view.goal_row(&goal, width)),
                    ("title", view.title_rule(&state, width)),
                    ("rule", view.bottom_rule(width)),
                    (
                        "status",
                        view.status_row(&state, "claude-opus-5-5", width, now),
                    ),
                ];
                for (name, row) in rows {
                    assert_eq!(
                        row.width(),
                        width,
                        "{name} row at {width} (busy {processing}): {:?}",
                        text(&row)
                    );
                }
            }
        }
    }
}
