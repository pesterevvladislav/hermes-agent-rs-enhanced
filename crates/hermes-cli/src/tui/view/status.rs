//! The bottom of the screen: the goal row, the rule with the chat title, the plain rule
//! and the status row under the input. Every row is built to the exact width it is given.

use std::path::Path;
use std::time::{Duration, Instant};

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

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
    let mut wait = wait_while_growing(now.saturating_duration_since(state.chat_opened_at));
    if let Some(answered) = state.answered_at {
        wait = wait.min(wait_while_growing(now.saturating_duration_since(answered)));
    }
    if let Some(CacheMark::Live(left)) = cache_mark_of(state, now) {
        wait = wait.min(wait_while_shrinking(left));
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

/// `~/work/project (main)`: the home folder becomes `~`.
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
        let notice = (!state.status_message.is_empty()).then(|| clean(&state.status_message));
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
        let left_room = width - block;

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

    /// The row under the input: `☤ model · context · … · path (branch)`, dim, parts that
    /// have no data left out. A narrow row drops the least important parts first.
    pub(super) fn status_row(
        &self,
        state: &TuiState,
        model: &str,
        width: usize,
        now: Instant,
    ) -> Line<'static> {
        let p = &self.palette;
        let dim = Style::default().fg(p.status);
        let inner = width.saturating_sub(2);
        let parts = self.status_parts(state, model, width, now);

        // The most important first; a part that does not fit is left out, never cut.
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
        used = spans_width(&spans) - 1;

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
            let tail = hints_width + 1;
            let gap = width.saturating_sub(spans_width(&spans) + tail);
            spans.push(Span::raw(" ".repeat(gap)));
            spans.push(Span::styled(HINTS, dim));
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
            path_label("/home/user/work/x", Some(home), Some("main")),
            "~/work/x (main)"
        );
        assert_eq!(path_label("/home/user", Some(home), None), "~");
        assert_eq!(
            path_label("/home/username", Some(home), None),
            "/home/username"
        );
        assert_eq!(cut_start("~/work/project (main)", 12), "…ject (main)");
        assert_eq!(cut_start("short", 12), "short");
        assert_eq!(cut_start("абвгдежз", 4), "…ежз");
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
        view.cwd = "/home/user/work/очень/глубокий/путь/к/рабочей/папке/проекта/project".into();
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
