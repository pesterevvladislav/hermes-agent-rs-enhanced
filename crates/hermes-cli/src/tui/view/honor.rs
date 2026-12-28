//! The honor mark on the rule above the input: `H +4  │  Honor −10 ★★`. The right part is the
//! score of this session, the left part the long-term score of the profile.

use ratatui::style::Style;
use ratatui::text::Span;

use super::View;
use crate::tui::HonorMark;

/// The cells that the frame of the mark takes on the rule: a space before and ` ─` after.
pub(super) const HONOR_FRAME: usize = 3;

/// The most stars of the mark: the session score runs from −25 to +25.
const MAX_STARS: i32 = 5;
const STAR: char = '★';
const HALF_STAR: char = '⯪';
const MINUS: char = '−';
const SEPARATOR: &str = "  │  ";

/// The score with its sign; a minus is U+2212.
fn signed(score: i32) -> String {
    match score {
        0 => "0".to_owned(),
        n if n > 0 => format!("+{n}"),
        n => format!("{MINUS}{}", -n),
    }
}

/// One star per 5 points, a half star for the rest, none at 0.
pub(super) fn stars(score: i32) -> String {
    let size = score.abs().min(MAX_STARS * 5);
    let mut text = STAR.to_string().repeat((size / 5) as usize);
    if size % 5 != 0 {
        text.push(HALF_STAR);
    }
    text
}

impl View {
    /// The forms of the mark from the richest to the poorest: with the long-term score, with
    /// the word, with the stars, the number alone. The stars go before the number.
    pub(super) fn honor_variants(&self, mark: &HonorMark) -> Vec<Vec<Span<'static>>> {
        let p = &self.palette;
        let tone = match mark.session {
            0 => Style::default(),
            n if n > 0 => Style::default().fg(p.colors.success),
            _ => Style::default().fg(p.colors.error),
        };
        let number = signed(mark.session);
        let stars = stars(mark.session);
        let long_term = match mark.long_term {
            Some(value) => format!("H {}", signed(value)),
            None => "H —".to_owned(),
        };
        let with_stars = |text: String| {
            if stars.is_empty() {
                text
            } else {
                format!("{text} {stars}")
            }
        };
        let session = |text: String| vec![Span::styled(text, tone)];
        let mut full = vec![Span::styled(long_term, Style::default().fg(p.status))];
        full.push(Span::styled(SEPARATOR, Style::default().fg(p.border)));
        full.extend(session(with_stars(format!("Honor {number}"))));
        let mut forms = vec![full, session(with_stars(format!("Honor {number}")))];
        if !stars.is_empty() {
            forms.push(session(with_stars(number.clone())));
        }
        forms.push(session(number));
        forms
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use crate::tui::TuiState;
    use unicode_width::UnicodeWidthStr;

    fn rule(score: i32, long_term: Option<i32>, width: usize) -> String {
        let view = View::new(&Theme::default_theme());
        let mut state = TuiState::default();
        state.honor = Some(HonorMark {
            session: score,
            long_term,
        });
        view.title_rule(&state, width)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn the_honor_row_for_each_score() {
        let cases = [
            (0, "H +4  │  Honor 0"),
            (-4, "H +4  │  Honor −4 ⯪"),
            (5, "H +4  │  Honor +5 ★"),
            (-6, "H +4  │  Honor −6 ★⯪"),
            (10, "H +4  │  Honor +10 ★★"),
            (-25, "H +4  │  Honor −25 ★★★★★"),
        ];
        for (score, shown) in cases {
            let row = rule(score, Some(4), 60);
            assert!(row.ends_with(&format!(" {shown} ─")), "{row}");
            assert_eq!(row.width(), 60, "{row}");
        }
        assert!(rule(3, None, 60).contains("H —  │  Honor +3 ⯪"));
    }

    #[test]
    fn a_narrow_row_drops_the_long_term_score_then_the_word_then_the_stars() {
        let at = |width| rule(-10, Some(4), width);
        assert!(at(40).ends_with(" H +4  │  Honor −10 ★★ ─"), "{}", at(40));
        assert_eq!(at(40).width(), 40);
        let narrow = at(15);
        assert!(narrow.ends_with(" Honor −10 ★★ ─"), "{narrow}");
        assert!(!narrow.contains("H +4"), "{narrow}");
        assert!(at(11).ends_with(" −10 ★★ ─"), "{}", at(11));
        let tight = at(8);
        assert!(tight.ends_with(" −10 ─"), "{tight}");
        assert!(!tight.contains('★'), "{tight}");
        assert!(tight.contains('−') && tight.contains("10"));
    }

    #[test]
    fn the_title_gives_way_to_the_mark() {
        let view = View::new(&Theme::default_theme());
        let mut state = TuiState::default();
        state.title = Some("A long chat title here".into());
        state.honor = Some(HonorMark {
            session: -10,
            long_term: Some(4),
        });
        let row: String = view
            .title_rule(&state, 40)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(row.contains("Honor −10 ★★"), "{row}");
        assert_eq!(row.width(), 40, "{row}");
    }

    #[test]
    fn without_the_mark_the_row_is_the_plain_rule() {
        let view = View::new(&Theme::default_theme());
        let state = TuiState::default();
        let row: String = view
            .title_rule(&state, 30)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(row, "─".repeat(30));
    }

    #[test]
    fn colors_follow_the_sign() {
        let view = View::new(&Theme::default_theme());
        let color = |score| {
            let forms = view.honor_variants(&HonorMark {
                session: score,
                long_term: None,
            });
            forms[1][0].style.fg
        };
        assert_eq!(color(0), None);
        assert_eq!(color(5), Some(view.palette.colors.success));
        assert_eq!(color(-5), Some(view.palette.colors.error));
    }
}
