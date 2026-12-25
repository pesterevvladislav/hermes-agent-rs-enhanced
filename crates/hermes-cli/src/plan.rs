//! Pure helpers of the plan commands (`/plan`, `/review`, `/sync`, `/progress`).
//!
//! No filesystem, git or clock access here: callers pass the text and `now`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// State of a checkbox: `[ ]`, `[~]`, `[x]` or `[X]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    Open,
    Doing,
    Done,
}

impl Mark {
    fn from_char(c: char) -> Option<Self> {
        match c {
            ' ' => Some(Self::Open),
            '~' => Some(Self::Doing),
            'x' | 'X' => Some(Self::Done),
            _ => None,
        }
    }

    fn symbol(self) -> char {
        match self {
            Self::Open => ' ',
            Self::Doing => '~',
            Self::Done => 'x',
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub mark: Mark,
    pub text: String,
}

/// An item plus the byte offset of its mark character, so `set_mark` edits only that byte.
struct Entry {
    pos: usize,
    item: Item,
}

/// Strips a list bullet (`-`, `*` or `1.`) and the spaces after it.
fn strip_bullet(line: &str) -> Option<&str> {
    let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    let after = if digits > 0 {
        line[digits..].strip_prefix('.')
    } else {
        line.strip_prefix(['-', '*'])
    }?;
    after.strip_prefix(char::is_whitespace).map(str::trim_start)
}

/// A code fence line: the fence character, its run length and the text after the run.
fn fence_line(trimmed: &str) -> Option<(char, usize, &str)> {
    let c = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = trimmed.chars().take_while(|x| *x == c).count();
    (run >= 3).then(|| (c, run, &trimmed[run..]))
}

/// Fence state after the line `trimmed`: `Some(new state)` when the line opens or closes a fence,
/// `None` when it does not change the state.
pub(crate) fn fence_step(
    fence: Option<(char, usize)>,
    trimmed: &str,
) -> Option<Option<(char, usize)>> {
    match (fence, fence_line(trimmed)) {
        // A backtick fence cannot carry a backtick in its info string (inline code).
        (None, Some((c, n, tail))) if c != '`' || !tail.contains('`') => Some(Some((c, n))),
        (Some((c, n)), Some((c2, n2, tail))) if c == c2 && n2 >= n && tail.trim().is_empty() => {
            Some(None)
        }
        _ => None,
    }
}

fn entries(markdown: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut offset = 0;
    for raw in markdown.split_inclusive('\n') {
        let line_start = offset;
        offset += raw.len();
        let line = raw.trim_end_matches(['\n', '\r']);
        let trimmed = line.trim_start();
        if let Some(next) = fence_step(fence, trimmed) {
            fence = next;
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let Some(rest) = strip_bullet(trimmed) else {
            continue;
        };
        let Some(inner) = rest.strip_prefix('[') else {
            continue;
        };
        let mut chars = inner.chars();
        let Some(mark) = chars.next().and_then(Mark::from_char) else {
            continue;
        };
        let Some(text) = chars.as_str().strip_prefix(']') else {
            continue;
        };
        if !text.is_empty() && !text.starts_with(char::is_whitespace) {
            continue;
        }
        // `rest` is a suffix of `line`, so its start is `line.len() - rest.len()`; `[` is one byte.
        out.push(Entry {
            pos: line_start + line.len() - rest.len() + 1,
            item: Item {
                mark,
                text: text.trim().to_string(),
            },
        });
    }
    out
}

/// Checkbox list items (`- [ ] text`, `* [~] text`, `1. [x] text`) outside fenced code blocks.
pub(crate) fn items(markdown: &str) -> Vec<Item> {
    entries(markdown).into_iter().map(|e| e.item).collect()
}

/// The inside of an answer that is one code fence from its first to its last line. The first line
/// opens the fence with an empty, `markdown` or `md` info string; the last line is a bare closing
/// fence of the same character, at least as long.
fn whole_fence(answer: &str) -> Option<&str> {
    let (first, rest) = answer.trim().split_once('\n')?;
    let (c, n, tail) = fence_line(first.trim_end())?;
    if !matches!(
        tail.trim().to_ascii_lowercase().as_str(),
        "" | "markdown" | "md"
    ) {
        return None;
    }
    let (inner, last) = rest.rsplit_once('\n').unwrap_or(("", rest));
    let (c2, n2, tail2) = fence_line(last.trim())?;
    (c == c2 && n2 >= n && tail2.trim().is_empty()).then_some(inner)
}

/// The inside of the first fenced block that holds a checkbox item. A fence that is never closed
/// runs to the end of the answer.
fn fenced_plan(answer: &str) -> Option<&str> {
    let mut fence: Option<(char, usize)> = None;
    let mut start = 0;
    let mut offset = 0;
    for raw in answer.split_inclusive('\n') {
        let line_start = offset;
        offset += raw.len();
        let Some(next) = fence_step(fence, raw.trim_start()) else {
            continue;
        };
        if next.is_some() {
            start = offset;
        } else if !items(&answer[start..line_start]).is_empty() {
            return Some(&answer[start..line_start]);
        }
        fence = next;
    }
    (fence.is_some() && !items(&answer[start..]).is_empty()).then(|| &answer[start..])
}

/// The plan text inside a model answer, or `None` when the answer holds no checklist. Models often
/// wrap the whole plan in a code fence, where `items` sees nothing on purpose. In this order:
/// the inside of a fence around the whole answer, when it holds more items than the answer as it
/// is (an inner block of the same fence length ends the outer fence early for `items`); the
/// answer itself; the inside of the first fenced block that holds items.
pub(crate) fn plan_markdown(answer: &str) -> Option<&str> {
    let outer = items(answer).len();
    if let Some(inner) = whole_fence(answer).filter(|inner| items(inner).len() > outer) {
        return Some(inner);
    }
    if outer > 0 {
        return Some(answer);
    }
    fenced_plan(answer)
}

/// Sets the mark of the 1-based item `number`; every other byte of `markdown` stays as is.
pub(crate) fn set_mark(markdown: &str, number: usize, mark: Mark) -> Option<String> {
    let entry = entries(markdown).into_iter().nth(number.checked_sub(1)?)?;
    let mut out = String::with_capacity(markdown.len());
    out.push_str(&markdown[..entry.pos]);
    out.push(mark.symbol());
    // Every mark character is ASCII, so the old one is exactly one byte.
    out.push_str(&markdown[entry.pos + 1..]);
    Some(out)
}

/// Share of done items, rounded down, so 100 means every item is done.
pub(crate) fn percent(items: &[Item]) -> u8 {
    if items.is_empty() {
        return 0;
    }
    let done = items.iter().filter(|i| i.mark == Mark::Done).count();
    (done * 100 / items.len()) as u8
}

const SLUG_MAX_CHARS: usize = 40;

/// `YYYY-MM-DD_HHMMSS-<slug>.md`. The slug keeps only letters and digits (any script) and `-`,
/// so it never holds a path separator or `..`.
pub(crate) fn file_name(task: &str, now: chrono::DateTime<chrono::Local>) -> String {
    let mut slug = String::new();
    for c in task.to_lowercase().chars() {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let mut slug: String = slug
        .trim_matches('-')
        .chars()
        .take(SLUG_MAX_CHARS)
        .collect();
    slug.truncate(slug.trim_end_matches('-').len());
    if slug.is_empty() {
        slug.push_str("plan");
    }
    format!("{}-{slug}.md", now.format("%Y-%m-%d_%H%M%S"))
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verdict {
    Approve,
    RequestChanges,
}

/// The approved plan of a session. It lives in the session JSON file, so every field except
/// `path` has a default: files written by older builds must still load.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ActivePlan {
    pub path: PathBuf,
    #[serde(default)]
    pub base_commit: Option<String>,
    #[serde(default)]
    pub review_rounds: u8,
    #[serde(default)]
    pub verdict: Option<Verdict>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Critical,
    Major,
    Minor,
    Recommendation,
}

impl Level {
    /// The word of the tag in the review answer, `[major]`.
    pub(crate) fn tag(self) -> &'static str {
        match self {
            Level::Critical => "critical",
            Level::Major => "major",
            Level::Minor => "minor",
            Level::Recommendation => "recommendation",
        }
    }

    /// Findings of these levels keep a goal open.
    pub(crate) fn blocks(self) -> bool {
        matches!(self, Level::Critical | Level::Major)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Finding {
    pub level: Level,
    pub text: String,
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.level.tag(), self.text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Review {
    pub verdict: Verdict,
    pub findings: Vec<Finding>,
}

/// `VERDICT: APPROVE` or `VERDICT: REQUEST_CHANGES`, with markdown around it tolerated.
fn parse_verdict(line: &str) -> Option<Verdict> {
    let plain: String = line.chars().filter(|c| !matches!(c, '*' | '`')).collect();
    let t = plain.trim().trim_start_matches(['#', '>']).trim_start();
    let t = strip_bullet(t).unwrap_or(t);
    let (key, value) = t.split_once(':')?;
    if !key.trim().trim_matches('_').eq_ignore_ascii_case("verdict") {
        return None;
    }
    let value = value.trim().trim_matches(['_', '.']).to_ascii_uppercase();
    match value.replace([' ', '-'], "_").as_str() {
        "APPROVE" => Some(Verdict::Approve),
        "REQUEST_CHANGES" => Some(Verdict::RequestChanges),
        _ => None,
    }
}

/// `- [critical] text`, also `- **[major]** text`, `**[minor] text**`, `1. [Recommendation]: text`.
fn parse_finding(line: &str) -> Option<Finding> {
    let t = line.trim().trim_start_matches(['#', '>']).trim_start();
    let t = strip_bullet(t).unwrap_or(t);
    let (marker, t) = t.split_at(t.len() - t.trim_start_matches(['*', '_']).len());
    let (tag, after) = t.strip_prefix('[')?.split_once(']')?;
    let level = match tag.trim().to_ascii_lowercase().as_str() {
        "critical" => Level::Critical,
        "major" => Level::Major,
        "minor" => Level::Minor,
        "recommendation" => Level::Recommendation,
        _ => return None,
    };
    let mut text = after.trim().trim_start_matches(':').trim();
    if !marker.is_empty() {
        // `**[major]** text` closes right after the tag; `**[major] text**` wraps the whole line.
        text = match text.strip_prefix(marker) {
            Some(rest) => rest.trim(),
            None => text.strip_suffix(marker).unwrap_or(text).trim(),
        };
    }
    Some(Finding {
        level,
        text: text.trim_start_matches(':').trim().to_string(),
    })
}

/// A finding that says there is nothing to report: `- [critical] none`, `(none)`, `No issues
/// found`. A model that fills the level lines of the format with such a text must not block an
/// approval with them.
fn is_empty_finding(text: &str) -> bool {
    let plain = text
        .trim_matches(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '.' | '-' | '–' | '—' | '*' | '_' | '`' | '~' | '(' | ')' | '[' | ']'
                )
        })
        .to_lowercase();
    plain.is_empty()
        || [
            "none",
            "n/a",
            "nothing",
            "no findings",
            "none found",
            "no issues",
            "no issues found",
            "нет",
            "нет замечаний",
            "не найдено",
        ]
        .contains(&plain.as_str())
}

/// Whether `s` holds a letter or a digit. A line or tail without one (a blank line, a rule,
/// `...`, `—`, a fence run) says nothing.
fn has_text(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
}

/// A markdown heading: one to six `#` followed by whitespace or the line end. `#42 regression`
/// and `#[allow(unsafe_code)]` start with `#` but are text.
fn is_heading(line: &str) -> bool {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    (1..=6).contains(&hashes)
        && line[hashes..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace)
}

/// The text of a finding whose marker stands alone on its line, or holds only a separator:
/// the first following line that holds a letter or a digit. A line without one (a blank line,
/// a rule, `...`, a fence line) cannot be the text, and a model may put the evidence into a code
/// block. Outside a fence a finding, a verdict line or a markdown heading ends the search and the
/// bullet of the text line is stripped; inside a fence they do not (a shell comment is no
/// heading) and the line is kept as it is. An opening fence line is no text, but its tail after
/// the fence run (for one-line `~~~ text ~~~`) is the fallback when no text line follows.
fn finding_text_on_next_line(rest: &[&str]) -> Option<String> {
    let mut fence: Option<(char, usize)> = None;
    let mut fallback: Option<String> = None;
    for line in rest.iter().map(|l| l.trim()) {
        if let Some(next) = fence_step(fence, line) {
            if fence.is_none() && fallback.is_none() {
                if let Some((c, _, tail)) = fence_line(line) {
                    let tail = tail.trim().trim_end_matches(c).trim();
                    if has_text(tail) {
                        fallback = Some(tail.to_string());
                    }
                }
            }
            fence = next;
            continue;
        }
        if fence.is_some() {
            if has_text(line) {
                return Some(line.to_string());
            }
            continue;
        }
        if parse_finding(line).is_some() || parse_verdict(line).is_some() || is_heading(line) {
            break;
        }
        let text = strip_bullet(line).unwrap_or(line);
        if has_text(text) {
            return Some(text.to_string());
        }
    }
    fallback
}

/// Parses the answer of the review sub-agent. No verdict line gives `None`: the caller treats it
/// as "not approved". Two different verdict lines, or APPROVE next to a critical or major finding,
/// give `RequestChanges`. Findings without a text or with only "none" are dropped. A marker
/// alone on its line (`**[critical]**`), or followed only by a separator (`**[critical]** —`),
/// takes the text from the first following line that holds a letter or a digit; blank, rule and
/// fence lines are passed over, and the lines of a code block are searched too. When the search
/// finds nothing, the finding is dropped.
pub(crate) fn parse_review(answer: &str) -> Option<Review> {
    let verdicts: Vec<Verdict> = answer.lines().filter_map(parse_verdict).collect();
    let first = *verdicts.first()?;
    let lines: Vec<&str> = answer.lines().collect();
    let findings: Vec<Finding> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            let mut finding = parse_finding(line)?;
            if !has_text(&finding.text) {
                if let Some(text) = finding_text_on_next_line(&lines[i + 1..]) {
                    finding.text = text;
                }
            }
            Some(finding)
        })
        .filter(|finding| !is_empty_finding(&finding.text))
        .collect();
    let blocking = findings.iter().any(|f| f.level.blocks());
    let verdict = if verdicts.iter().any(|v| *v != first) || blocking {
        Verdict::RequestChanges
    } else {
        first
    };
    Some(Review { verdict, findings })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyncRow {
    pub number: usize,
    /// `None` for `?`: the agent disputes the item, so it stays a proposal.
    pub mark: Option<Mark>,
    pub reason: String,
}

/// The mark cell: `[x]`, `[~]`, `[ ]` (or the bare character) is `Some(Some(mark))`, `?` is
/// `Some(None)`, anything else is `None`.
fn parse_mark_cell(cell: &str) -> Option<Option<Mark>> {
    let cell = cell.trim().trim_matches(['*', '`']);
    let inner = cell
        .strip_prefix('[')
        .and_then(|c| c.strip_suffix(']'))
        .unwrap_or(cell);
    if inner == "?" {
        return Some(None);
    }
    let mut chars = inner.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Mark::from_char(c).map(Some)
}

/// Parses the `/sync` answer table: `| 3 | [x] | reason |` or `3 | [x] | reason`. Header,
/// separator and prose lines are skipped.
pub(crate) fn parse_sync(answer: &str) -> Vec<SyncRow> {
    answer
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let line = line.strip_prefix('|').unwrap_or(line);
            let line = line.strip_suffix('|').unwrap_or(line);
            // At most three cells, so a `|` inside the reason stays in the reason.
            let mut cells = line.splitn(3, '|');
            let number = cells.next()?.trim().trim_matches(['*', '`']).parse().ok()?;
            let mark = parse_mark_cell(cells.next()?)?;
            Some(SyncRow {
                number,
                mark,
                reason: cells.next().unwrap_or("").trim().to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::{Local, TimeZone};

    use super::*;

    fn item(mark: Mark, text: &str) -> Item {
        Item {
            mark,
            text: text.into(),
        }
    }

    fn at(h: u32, m: u32, s: u32) -> chrono::DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, 22, h, m, s).unwrap()
    }

    #[test]
    fn items_reads_marks_bullets_and_indent() {
        let cases = [
            ("- [ ] open", Some(item(Mark::Open, "open"))),
            ("- [~] doing", Some(item(Mark::Doing, "doing"))),
            ("- [x] done", Some(item(Mark::Done, "done"))),
            ("- [X] done upper", Some(item(Mark::Done, "done upper"))),
            ("* [ ] star", Some(item(Mark::Open, "star"))),
            ("1. [x] numbered", Some(item(Mark::Done, "numbered"))),
            ("12. [~] two digits", Some(item(Mark::Doing, "two digits"))),
            (
                "      - [ ] deep indent",
                Some(item(Mark::Open, "deep indent")),
            ),
            ("\t- [ ] tab indent", Some(item(Mark::Open, "tab indent"))),
            ("-   [ ]   spaced   ", Some(item(Mark::Open, "spaced"))),
            ("- [ ]", Some(item(Mark::Open, ""))),
            // Not checkboxes.
            ("- [] empty brackets", None),
            ("- [y] unknown mark", None),
            ("- [xx] two marks", None),
            ("-[ ] no space after bullet", None),
            ("- [x]glued text", None),
            ("[ ] no bullet", None),
            ("- plain item", None),
            ("**bold** [ ] text", None),
            ("* * *", None),
            ("1) [ ] paren bullet", None),
        ];
        for (line, want) in cases {
            assert_eq!(
                items(line),
                want.into_iter().collect::<Vec<_>>(),
                "line: {line:?}"
            );
        }
    }

    #[test]
    fn items_skips_fenced_code_blocks() {
        let md = "\
- [ ] before
```markdown
- [x] inside backtick fence
```
- [~] between
~~~
- [x] inside tilde fence
~~~
````
```
- [x] still inside the longer fence
```
````
  ```rust
  - [x] indented fence
  ```
- [x] after
";
        assert_eq!(
            items(md),
            vec![
                item(Mark::Open, "before"),
                item(Mark::Doing, "between"),
                item(Mark::Done, "after"),
            ]
        );
    }

    #[test]
    fn items_unclosed_fence_hides_the_rest() {
        let md = "- [ ] one\n```\n- [x] hidden\n- [x] hidden too\n";
        assert_eq!(items(md), vec![item(Mark::Open, "one")]);
    }

    #[test]
    fn items_fence_with_backtick_in_info_is_inline_code() {
        let md = "``` `code` ```\n- [ ] still an item\n";
        assert_eq!(items(md), vec![item(Mark::Open, "still an item")]);
    }

    #[test]
    fn items_reads_a_russian_plan() {
        let md = "\
# План: починить кэш

1. [x] Прочитать `agent_loop.rs` и найти место записи кэша
2. [~] Написать тест, который падает на текущем коде
3. [ ] Исправить код; тест зелёный
4. [ ] Прогнать `cargo clippy`

```text
- [x] пример из описания, не пункт
```

Заметка: [ ] без маркера списка не считается.
";
        let got = items(md);
        assert_eq!(
            got,
            vec![
                item(
                    Mark::Done,
                    "Прочитать `agent_loop.rs` и найти место записи кэша"
                ),
                item(Mark::Doing, "Написать тест, который падает на текущем коде"),
                item(Mark::Open, "Исправить код; тест зелёный"),
                item(Mark::Open, "Прогнать `cargo clippy`"),
            ]
        );
        assert_eq!(percent(&got), 25);
        // The mark offset must count the multi-byte characters of the lines before it.
        let changed = set_mark(md, 3, Mark::Done).unwrap();
        assert!(changed.contains("3. [x] Исправить код"));
        assert_eq!(changed.replacen("3. [x]", "3. [ ]", 1), md);
    }

    #[test]
    fn plan_markdown_finds_the_plan_inside_a_code_fence() {
        let plain = "- [ ] a\n```\n- [ ] example\n```\n- [ ] b\n";
        let inner_block = "```\n- [ ] one\n```bash\ncargo test\n```\n- [ ] two\n```";
        let cases: [(&str, &str, Option<&str>); 13] = [
            (
                "markdown fence",
                "```markdown\n- [ ] a\n  - *done criterion*: x\n- [ ] b\n```",
                Some("- [ ] a\n  - *done criterion*: x\n- [ ] b"),
            ),
            (
                "bare fence and trailing newline",
                "\n```\n- [ ] a\n- [ ] b\n```\n\n",
                Some("- [ ] a\n- [ ] b"),
            ),
            ("tilde md fence", "~~~md\n- [ ] a\n~~~", Some("- [ ] a")),
            (
                "info string in any case",
                "```MarkDown\n- [ ] a\n```",
                Some("- [ ] a"),
            ),
            (
                "inner block of the same fence length",
                inner_block,
                Some("- [ ] one\n```bash\ncargo test\n```\n- [ ] two"),
            ),
            (
                "prose around a fenced plan",
                "Here is the plan:\n\n```markdown\n- [ ] a\n- [ ] b\n```\n\nTell me if it fits.",
                Some("- [ ] a\n- [ ] b\n"),
            ),
            (
                "first fenced block with items wins",
                "```bash\nls\n```\n```\n- [ ] a\n```\n```\n- [ ] later\n```",
                Some("- [ ] a\n"),
            ),
            (
                "unclosed fence runs to the end",
                "```markdown\n- [ ] a\n- [ ] b",
                Some("- [ ] a\n- [ ] b"),
            ),
            (
                "plain plan with a fenced example stays whole",
                plain,
                Some(plain),
            ),
            (
                "fence that is not the whole answer keeps outer items",
                "```\nexample\n```\n- [ ] a\n- [ ] b\n```\nother\n```",
                Some("```\nexample\n```\n- [ ] a\n- [ ] b\n```\nother\n```"),
            ),
            ("question", "Which database do you mean?", None),
            ("code only", "```rust\nfn main() {}\n```", None),
            ("empty", "", None),
        ];
        for (name, answer, want) in cases {
            assert_eq!(plan_markdown(answer), want, "{name}");
        }
        let got = plan_markdown(inner_block).unwrap();
        let texts: Vec<_> = items(got).into_iter().map(|i| i.text).collect();
        assert_eq!(texts, ["one", "two"]);
    }

    #[test]
    fn set_mark_changes_one_byte_and_keeps_crlf() {
        let md =
            "# Plan\r\n- [ ] first\r\n  * [~] second\r\n3. [x] third\r\nlast line without newline";
        let cases = [
            (1, Mark::Done, "# Plan\r\n- [x] first\r\n  * [~] second\r\n3. [x] third\r\nlast line without newline"),
            (2, Mark::Open, "# Plan\r\n- [ ] first\r\n  * [ ] second\r\n3. [x] third\r\nlast line without newline"),
            (3, Mark::Doing, "# Plan\r\n- [ ] first\r\n  * [~] second\r\n3. [~] third\r\nlast line without newline"),
        ];
        for (number, mark, want) in cases {
            let got = set_mark(md, number, mark).unwrap();
            assert_eq!(got, want, "number {number}");
            assert_eq!(got.len(), md.len());
        }
    }

    #[test]
    fn set_mark_round_trip_is_byte_for_byte() {
        for md in [
            "- [ ] a\r\n- [~] b\r\n- [X] c\r\n",
            "- [ ] a\n- [~] b\n- [X] c",
            "intro\r\n\r\n- [ ] a\r\n\r\n```\r\n- [x] fenced\r\n```\r\n- [ ] b",
        ] {
            let count = items(md).len();
            assert!(count >= 2, "{md:?}");
            for number in 1..=count {
                let original = items(md)[number - 1].mark;
                let changed = set_mark(md, number, Mark::Doing).unwrap();
                let changed = if original == Mark::Doing {
                    changed
                } else {
                    assert_ne!(changed, md);
                    set_mark(&changed, number, original).unwrap()
                };
                // `X` is written back as `x`: only the case of the mark may differ.
                assert_eq!(
                    changed.to_lowercase(),
                    md.to_lowercase(),
                    "item {number} of {md:?}"
                );
            }
        }
    }

    #[test]
    fn set_mark_keeps_upper_x_when_not_touched() {
        let md = "- [X] a\n- [ ] b\n";
        assert_eq!(set_mark(md, 2, Mark::Done).unwrap(), "- [X] a\n- [x] b\n");
    }

    #[test]
    fn set_mark_unknown_number_is_none() {
        let md = "- [ ] a\n```\n- [ ] fenced\n```\n- [ ] b\n";
        assert_eq!(items(md).len(), 2);
        assert_eq!(set_mark(md, 0, Mark::Done), None);
        assert_eq!(set_mark(md, 3, Mark::Done), None);
        assert_eq!(set_mark(md, usize::MAX, Mark::Done), None);
        assert_eq!(set_mark("", 1, Mark::Done), None);
        assert_eq!(set_mark("no items\n", 1, Mark::Done), None);
        // The numbering skips the fenced line, like `items`.
        assert_eq!(
            set_mark(md, 2, Mark::Done).unwrap(),
            "- [ ] a\n```\n- [ ] fenced\n```\n- [x] b\n"
        );
    }

    #[test]
    fn percent_counts_done_over_all() {
        let make = |marks: &[Mark]| marks.iter().map(|m| item(*m, "t")).collect::<Vec<_>>();
        use Mark::{Doing, Done, Open};
        let cases: [(&[Mark], u8); 8] = [
            (&[], 0),
            (&[Open], 0),
            (&[Doing], 0),
            (&[Done], 100),
            (&[Done, Open], 50),
            (&[Done, Doing, Open], 33),
            (&[Done, Done, Open], 66),
            (&[Done; 200], 100),
        ];
        for (marks, want) in cases {
            assert_eq!(percent(&make(marks)), want, "{marks:?}");
        }
        let mut almost = vec![Done; 999];
        almost.push(Open);
        assert_eq!(
            percent(&make(&almost)),
            99,
            "100 only when every item is done"
        );
    }

    #[test]
    fn file_name_has_timestamp_and_unicode_slug() {
        let cases = [
            ("Fix the cache", "2026-12-22_050709-fix-the-cache.md"),
            ("  Fix  The--Bug!!  ", "2026-12-22_050709-fix-the-bug.md"),
            ("Починить кэш", "2026-12-22_050709-починить-кэш.md"),
            ("Ёлка №5: ЗАПУСК", "2026-12-22_050709-ёлка-5-запуск.md"),
            ("v2.0 release", "2026-12-22_050709-v2-0-release.md"),
            ("", "2026-12-22_050709-plan.md"),
            ("   \n\t ", "2026-12-22_050709-plan.md"),
            ("!!! ---", "2026-12-22_050709-plan.md"),
        ];
        for (task, want) in cases {
            assert_eq!(file_name(task, at(5, 7, 9)), want, "task {task:?}");
        }
    }

    #[test]
    fn file_name_slug_is_safe_for_hostile_and_emoji_tasks() {
        assert_eq!(
            file_name("Починить /etc/../passwd: кэш", at(23, 59, 1)),
            "2026-12-22_235901-починить-etc-passwd-кэш.md"
        );
        assert_eq!(
            file_name("🔥🚀✨", at(0, 0, 0)),
            "2026-12-22_000000-plan.md"
        );
        for task in [
            "../../etc/passwd",
            "..\\..\\windows",
            "a/b\\c",
            "/abs/path",
            "x..y",
            "name\0with\0nul",
        ] {
            let name = file_name(task, at(1, 2, 3));
            let slug = name
                .strip_prefix("2026-12-22_010203-")
                .and_then(|s| s.strip_suffix(".md"))
                .unwrap_or_else(|| panic!("bad shape: {name}"));
            assert!(!slug.is_empty(), "{task:?}");
            for bad in ['/', '\\', '\0'] {
                assert!(!name.contains(bad), "{task:?} -> {name}");
            }
            assert!(!name.contains(".."), "{task:?} -> {name}");
            assert!(!slug.starts_with('-') && !slug.ends_with('-'), "{name}");
        }
    }

    #[test]
    fn file_name_slug_is_cut_by_char_not_byte() {
        let long = "ж".repeat(60);
        let name = file_name(&long, at(1, 2, 3));
        let slug = name
            .strip_prefix("2026-12-22_010203-")
            .and_then(|s| s.strip_suffix(".md"))
            .unwrap();
        assert_eq!(slug.chars().count(), 40);
        assert_eq!(slug, "ж".repeat(40));

        // A cut that lands right after a separator must not leave a trailing `-`.
        let task = format!("{} tail", "a".repeat(39));
        let name = file_name(&task, at(1, 2, 3));
        assert_eq!(name, format!("2026-12-22_010203-{}.md", "a".repeat(39)));

        // Exactly 40 characters stay whole.
        let exact = "z".repeat(40);
        assert_eq!(
            file_name(&exact, at(1, 2, 3)),
            format!("2026-12-22_010203-{exact}.md")
        );
    }

    #[test]
    fn active_plan_loads_with_only_path() {
        let plan: ActivePlan = serde_json::from_str(r#"{"path":".hermes/plans/p.md"}"#).unwrap();
        assert_eq!(
            plan,
            ActivePlan {
                path: PathBuf::from(".hermes/plans/p.md"),
                base_commit: None,
                review_rounds: 0,
                verdict: None,
            }
        );
    }

    #[test]
    fn active_plan_json_round_trip_uses_snake_case_verdict() {
        let plan = ActivePlan {
            path: PathBuf::from("/tmp/plan.md"),
            base_commit: Some("abc1234".into()),
            review_rounds: 2,
            verdict: Some(Verdict::RequestChanges),
        };
        let json = serde_json::to_string(&plan).unwrap();
        assert!(json.contains(r#""verdict":"request_changes""#), "{json}");
        assert_eq!(serde_json::from_str::<ActivePlan>(&json).unwrap(), plan);
        let approved: ActivePlan =
            serde_json::from_str(r#"{"path":"p.md","verdict":"approve","review_rounds":1}"#)
                .unwrap();
        assert_eq!(approved.verdict, Some(Verdict::Approve));
        assert_eq!(approved.review_rounds, 1);
    }

    fn finding(level: Level, text: &str) -> Finding {
        Finding {
            level,
            text: text.into(),
        }
    }

    #[test]
    fn parse_review_reads_verdict_with_markdown_around_it() {
        let cases = [
            ("VERDICT: APPROVE", Verdict::Approve),
            ("VERDICT: REQUEST_CHANGES", Verdict::RequestChanges),
            ("**VERDICT: APPROVE**", Verdict::Approve),
            ("**VERDICT:** REQUEST_CHANGES", Verdict::RequestChanges),
            ("## VERDICT: APPROVE", Verdict::Approve),
            ("# **Verdict: request_changes**", Verdict::RequestChanges),
            ("verdict: approve", Verdict::Approve),
            ("- VERDICT: APPROVE", Verdict::Approve),
            ("> VERDICT: APPROVE", Verdict::Approve),
            ("`VERDICT: APPROVE`", Verdict::Approve),
            ("VERDICT : REQUEST CHANGES", Verdict::RequestChanges),
            ("VERDICT: REQUEST-CHANGES.", Verdict::RequestChanges),
            ("  VERDICT: APPROVE  \r", Verdict::Approve),
        ];
        for (line, want) in cases {
            let answer = format!("Looks fine overall.\n\n{line}\n");
            let review = parse_review(&answer).unwrap_or_else(|| panic!("no verdict in {line:?}"));
            assert_eq!(review.verdict, want, "line: {line:?}");
            assert!(review.findings.is_empty());
        }
    }

    #[test]
    fn parse_review_without_verdict_line_is_none() {
        for answer in [
            "",
            "Looks good to me.",
            "- [critical] something is broken",
            "VERDICT: MAYBE",
            "VERDICT: APPROVE | REQUEST_CHANGES",
            "VERDICT:",
            "The verdict is APPROVE",
            "- [major] the VERDICT: APPROVE line is missing",
        ] {
            assert_eq!(parse_review(answer), None, "answer: {answer:?}");
        }
    }

    #[test]
    fn parse_review_reads_findings_of_every_level() {
        let answer = "\
VERDICT: REQUEST_CHANGES

- [critical] Writes outside the plan directory
- **[major]** The retry loop never stops
* [MINOR] Name `tmp` is unclear
1. [Recommendation]: Add a test for the empty plan
- **[critical]:** Bold with colon
**[minor] Whole line is bold**
## [major] heading style
- [note] not a level
- [ ] a checkbox is not a finding
Some prose with [critical] in the middle.
";
        let review = parse_review(answer).unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![
                finding(Level::Critical, "Writes outside the plan directory"),
                finding(Level::Major, "The retry loop never stops"),
                finding(Level::Minor, "Name `tmp` is unclear"),
                finding(Level::Recommendation, "Add a test for the empty plan"),
                finding(Level::Critical, "Bold with colon"),
                finding(Level::Minor, "Whole line is bold"),
                finding(Level::Major, "heading style"),
            ]
        );
    }

    #[test]
    fn parse_review_keeps_emphasis_inside_finding_text() {
        let review =
            parse_review("VERDICT: APPROVE\n- **[minor]** keep **this bold** and src/*.rs\n")
                .unwrap();
        assert_eq!(
            review.findings,
            vec![finding(Level::Minor, "keep **this bold** and src/*.rs")]
        );
        assert_eq!(review.verdict, Verdict::Approve);
    }

    #[test]
    fn parse_review_two_different_verdicts_request_changes() {
        for answer in [
            "VERDICT: APPROVE\nVERDICT: REQUEST_CHANGES",
            "VERDICT: REQUEST_CHANGES\n\nlater\n\n**VERDICT: APPROVE**",
        ] {
            assert_eq!(
                parse_review(answer).unwrap().verdict,
                Verdict::RequestChanges,
                "{answer:?}"
            );
        }
        // The same verdict twice is not a conflict.
        assert_eq!(
            parse_review("VERDICT: APPROVE\nVERDICT: APPROVE")
                .unwrap()
                .verdict,
            Verdict::Approve
        );
    }

    #[test]
    fn parse_review_drops_findings_that_say_nothing_was_found() {
        let answer = "VERDICT: APPROVE\n- [critical] none\n- [major] none\n";
        let review = parse_review(answer).unwrap();
        assert_eq!(review.verdict, Verdict::Approve);
        assert!(review.findings.is_empty(), "{:?}", review.findings);

        for text in [
            "None.",
            "NONE",
            "n/a",
            "N/A.",
            "nothing",
            "No findings",
            "no findings.",
            "нет",
            "Нет.",
            "**none**",
            "`none`",
            "none -",
            "- none",
            "—",
            "",
            "  ",
        ] {
            let answer = format!("VERDICT: APPROVE\n- [critical] {text}\n- **[major]** {text}\n");
            let review = parse_review(&answer).unwrap();
            assert_eq!(review.verdict, Verdict::Approve, "{text:?}");
            assert!(review.findings.is_empty(), "{text:?}");
        }
    }

    #[test]
    fn parse_review_keeps_a_real_finding_that_starts_with_none() {
        let answer = "VERDICT: APPROVE\n- [critical] none\n- [major] None of the callers check the result\n- [minor] none\n";
        let review = parse_review(answer).unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![finding(
                Level::Major,
                "None of the callers check the result"
            )]
        );
    }

    #[test]
    fn parse_review_drops_bracketed_and_longer_nothing_found_texts() {
        for text in [
            "(none)",
            "[none]",
            "(None.)",
            "(n/a)",
            "None found",
            "none found.",
            "No issues",
            "No issues found",
            "**No issues found**",
            "(no issues found)",
            "нет замечаний",
            "Нет замечаний.",
            "(нет замечаний)",
            "не найдено",
            "Не найдено.",
        ] {
            let answer = format!("VERDICT: APPROVE\n- [critical] {text}\n- **[major]** {text}\n");
            let review = parse_review(&answer).unwrap();
            assert_eq!(review.verdict, Verdict::Approve, "{text:?}");
            assert!(review.findings.is_empty(), "{text:?}");
        }
        // Brackets around a real text do not make it empty.
        let review =
            parse_review("VERDICT: APPROVE\n- [major] (none of the callers check it)\n").unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
    }

    #[test]
    fn parse_review_takes_the_text_from_the_next_line_when_the_marker_stands_alone() {
        let review =
            parse_review("VERDICT: APPROVE\n**[critical]**\nfoo.rs:3 drops the table").unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![finding(Level::Critical, "foo.rs:3 drops the table")]
        );

        // Blank lines and a bullet before the text are skipped.
        let review =
            parse_review("VERDICT: APPROVE\n- [major]\n\n  - bar.rs:9 leaks the handle\n").unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![finding(Level::Major, "bar.rs:9 leaks the handle")]
        );

        // A non-blocking level keeps its text and does not block.
        let review = parse_review("VERDICT: APPROVE\n- [minor]\ntypo in the docs\n").unwrap();
        assert_eq!(review.verdict, Verdict::Approve);
        assert_eq!(
            review.findings,
            vec![finding(Level::Minor, "typo in the docs")]
        );

        // The rule of the empty finding applies to the text of the next line.
        for next in ["none", "(none)", "No issues found", "нет замечаний"] {
            let answer = format!("VERDICT: APPROVE\n**[critical]**\n{next}\n");
            let review = parse_review(&answer).unwrap();
            assert_eq!(review.verdict, Verdict::Approve, "{next:?}");
            assert!(review.findings.is_empty(), "{next:?}");
        }
    }

    #[test]
    fn parse_review_does_not_take_a_finding_verdict_or_heading_as_the_text_of_a_marker() {
        let review = parse_review("VERDICT: APPROVE\n- [critical]\n- [minor] typo\n").unwrap();
        assert_eq!(review.verdict, Verdict::Approve);
        assert_eq!(review.findings, vec![finding(Level::Minor, "typo")]);

        let review = parse_review("- [critical]\nVERDICT: APPROVE\n").unwrap();
        assert_eq!(review.verdict, Verdict::Approve);
        assert!(review.findings.is_empty());

        let review =
            parse_review("VERDICT: APPROVE\n- [critical]\n## Notes\nsome prose\n").unwrap();
        assert_eq!(review.verdict, Verdict::Approve);
        assert!(review.findings.is_empty());

        // A marker at the very end has no next line.
        let review = parse_review("VERDICT: APPROVE\n- [critical]").unwrap();
        assert_eq!(review.verdict, Verdict::Approve);
        assert!(review.findings.is_empty());
    }

    #[test]
    fn parse_review_reads_the_next_line_when_the_marker_is_followed_only_by_a_separator() {
        for first in [
            "**[critical]** —",
            "**[major]** -",
            "[critical] ...",
            "**[critical]** **",
        ] {
            let answer = format!("VERDICT: APPROVE\n{first}\nsrc/a.rs:9 leaks");
            let review = parse_review(&answer).unwrap();
            assert_eq!(review.verdict, Verdict::RequestChanges, "{first:?}");
            assert_eq!(review.findings.len(), 1, "{first:?}");
            assert_eq!(review.findings[0].text, "src/a.rs:9 leaks", "{first:?}");
        }

        // No text follows: the separator-only finding is dropped as before.
        let review = parse_review("VERDICT: APPROVE\n- [critical] —\n- [minor] typo").unwrap();
        assert_eq!(review.verdict, Verdict::Approve);
        assert_eq!(review.findings, vec![finding(Level::Minor, "typo")]);
        let review =
            parse_review("VERDICT: APPROVE\n- [critical] -\n## Notes\nsome prose").unwrap();
        assert_eq!(review.verdict, Verdict::Approve);
        assert!(review.findings.is_empty());
    }

    #[test]
    fn parse_review_counts_only_a_real_heading_as_the_end_of_the_search() {
        // An issue number and an attribute start with `#` but are no headings.
        for text in [
            "#42 regression: data loss",
            "#[allow(unsafe_code)] hides UB",
        ] {
            let answer = format!("VERDICT: APPROVE\n**[critical]**\n{text}");
            let review = parse_review(&answer).unwrap();
            assert_eq!(review.verdict, Verdict::RequestChanges, "{text:?}");
            assert_eq!(review.findings, vec![finding(Level::Critical, text)]);
        }

        // One to six `#` followed by a space or the line end is a heading; seven are not.
        for heading in ["# Notes", "###### Notes", "#", "##"] {
            let answer = format!("VERDICT: APPROVE\n**[critical]**\n{heading}\nsome prose");
            let review = parse_review(&answer).unwrap();
            assert_eq!(review.verdict, Verdict::Approve, "{heading:?}");
            assert!(review.findings.is_empty(), "{heading:?}");
        }
        let review = parse_review("VERDICT: APPROVE\n**[critical]**\n####### seven").unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![finding(Level::Critical, "####### seven")]
        );
    }

    #[test]
    fn parse_review_skips_a_fence_or_rule_line_between_a_marker_and_its_text() {
        // The text sits inside a fence: the first non-empty line inside it is the text.
        let review = parse_review(
            "VERDICT: APPROVE\n**[critical]**\n```\nfs::remove_dir_all(p)?;\n```\nDeletes any folder",
        )
        .unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![finding(Level::Critical, "fs::remove_dir_all(p)?;")]
        );

        // A shell comment inside a fence is no heading.
        let review = parse_review(
            "VERDICT: APPROVE\n**[critical]**\n```sh\n# wipes the home\nrm -rf ~\n```",
        )
        .unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![finding(Level::Critical, "# wipes the home")]
        );

        // A tilde fence works the same way.
        let review =
            parse_review("VERDICT: APPROVE\n- [major]\n~~~rust\nlet x = y.unwrap();\n~~~").unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![finding(Level::Major, "let x = y.unwrap();")]
        );

        // A rule line before the text is skipped.
        for rule in ["---", "***", "___", "- - -", "-----"] {
            let answer = format!("VERDICT: APPROVE\n**[major]**\n{rule}\nsrc/a.rs:9 leaks");
            let review = parse_review(&answer).unwrap();
            assert_eq!(review.verdict, Verdict::RequestChanges, "{rule:?}");
            assert_eq!(
                review.findings,
                vec![finding(Level::Major, "src/a.rs:9 leaks")],
                "{rule:?}"
            );
        }

        // An empty fence and a rule line are both skipped.
        let review =
            parse_review("VERDICT: APPROVE\n**[major]**\n```\n```\n---\nsrc/a.rs:9 leaks").unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![finding(Level::Major, "src/a.rs:9 leaks")]
        );
    }

    #[test]
    fn parse_review_keeps_a_one_line_code_span_as_the_text_of_a_marker() {
        // A backtick run closed on the same line is a code span, no fence opening.
        let review = parse_review("VERDICT: APPROVE\n**[critical]**\n```rm -rf ~```").unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(review.findings.len(), 1);
        assert_eq!(review.findings[0].level, Level::Critical);
        assert!(review.findings[0].text.contains("rm -rf ~"));

        // A tilde fence may hold anything after the opening run.
        let review =
            parse_review("VERDICT: APPROVE\n- [major]\n~~~ a ~ b\nlet x = y;\n~~~").unwrap();
        assert_eq!(review.findings, vec![finding(Level::Major, "let x = y;")]);
    }

    #[test]
    fn parse_review_keeps_an_empty_finding_empty_behind_a_fence_or_rule_line() {
        // "none" after a rule line, or inside a fence, is still an empty finding.
        for next in ["none", "(none)", "нет"] {
            for before in ["---", "```"] {
                let answer = format!("VERDICT: APPROVE\n**[critical]**\n{before}\n{next}\n");
                let review = parse_review(&answer).unwrap();
                assert_eq!(review.verdict, Verdict::Approve, "{before:?} {next:?}");
                assert!(review.findings.is_empty(), "{before:?} {next:?}");
            }
        }

        // Outside a fence a heading, a verdict line or another finding still ends the search.
        for next in ["## Notes", "VERDICT: APPROVE", "- [minor] typo"] {
            let answer = format!("VERDICT: APPROVE\n**[critical]**\n---\n{next}\nsome prose\n");
            let review = parse_review(&answer).unwrap();
            assert_eq!(review.verdict, Verdict::Approve, "{next:?}");
            assert!(
                review.findings.iter().all(|f| f.level != Level::Critical),
                "{next:?}"
            );
        }

        // Only a rule line and the end of the answer: nothing to take.
        let review = parse_review("VERDICT: APPROVE\n**[critical]**\n---\n").unwrap();
        assert_eq!(review.verdict, Verdict::Approve);
        assert!(review.findings.is_empty());
    }

    #[test]
    fn parse_review_takes_the_code_line_behind_an_elided_line_in_a_fence() {
        let review = parse_review(
            "VERDICT: APPROVE\n**[critical]**\n```rust\n...\nfs::remove_dir_all(&home)?;\n```",
        )
        .unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![finding(Level::Critical, "fs::remove_dir_all(&home)?;")]
        );
    }

    #[test]
    fn parse_review_takes_the_line_behind_a_yaml_rule_in_a_fence() {
        let review =
            parse_review("VERDICT: APPROVE\n**[major]**\n```yaml\n---\napi_key: sk-live-123\n```")
                .unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![finding(Level::Major, "api_key: sk-live-123")]
        );
    }

    #[test]
    fn parse_review_keeps_the_text_of_a_one_line_tilde_block_after_a_marker() {
        let review =
            parse_review("VERDICT: APPROVE\n**[critical]**\n~~~ rm -rf ~ wipes the home ~~~")
                .unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(review.findings.len(), 1);
        assert_eq!(review.findings[0].level, Level::Critical);
        assert!(review.findings[0].text.contains("rm -rf ~ wipes the home"));
    }

    #[test]
    fn parse_review_skips_an_elided_line_outside_a_fence() {
        let review =
            parse_review("VERDICT: APPROVE\n**[critical]**\n...\nsrc/a.rs:9 leaks").unwrap();
        assert_eq!(review.verdict, Verdict::RequestChanges);
        assert_eq!(
            review.findings,
            vec![finding(Level::Critical, "src/a.rs:9 leaks")]
        );
    }

    #[test]
    fn parse_review_approve_with_blocking_finding_requests_changes() {
        let cases = [
            (
                "VERDICT: APPROVE\n- [critical] data loss",
                Verdict::RequestChanges,
            ),
            (
                "VERDICT: APPROVE\n- [major] missing check",
                Verdict::RequestChanges,
            ),
            ("VERDICT: APPROVE\n- [minor] typo", Verdict::Approve),
            (
                "VERDICT: APPROVE\n- [recommendation] rename",
                Verdict::Approve,
            ),
            (
                "VERDICT: APPROVE\n- [minor] typo\n- [recommendation] rename",
                Verdict::Approve,
            ),
            (
                "VERDICT: REQUEST_CHANGES\n- [minor] typo",
                Verdict::RequestChanges,
            ),
            (
                "- [major] before the verdict line\nVERDICT: APPROVE",
                Verdict::RequestChanges,
            ),
        ];
        for (answer, want) in cases {
            assert_eq!(parse_review(answer).unwrap().verdict, want, "{answer:?}");
        }
    }

    fn row(number: usize, mark: Option<Mark>, reason: &str) -> SyncRow {
        SyncRow {
            number,
            mark,
            reason: reason.into(),
        }
    }

    #[test]
    fn parse_sync_reads_table_and_bare_rows() {
        let answer = "\
Сверка плана с репозиторием:

| Пункт | Отметка | Причина |
|-------|---------|---------|
| 1 | [x] | Тест `plan::tests` зелёный |
| 2 | [~] | Код написан, тестов нет |
| 3 | [ ] | Нет следов в `git diff --stat` |
| 4 | ? | Нельзя проверить по diff |
5 | [X] | bare row without outer pipes
| 6 | x | bare mark char |
|7|[x]|no spaces|

Итог: пункты 1-7 проверены.
";
        assert_eq!(
            parse_sync(answer),
            vec![
                row(1, Some(Mark::Done), "Тест `plan::tests` зелёный"),
                row(2, Some(Mark::Doing), "Код написан, тестов нет"),
                row(3, Some(Mark::Open), "Нет следов в `git diff --stat`"),
                row(4, None, "Нельзя проверить по diff"),
                row(5, Some(Mark::Done), "bare row without outer pipes"),
                row(6, Some(Mark::Done), "bare mark char"),
                row(7, Some(Mark::Done), "no spaces"),
            ]
        );
    }

    #[test]
    fn parse_sync_keeps_pipes_inside_the_reason() {
        let got = parse_sync("| 2 | [x] | a | b | c |\n3 | [~] | cmd `a | b` ran\n");
        assert_eq!(
            got,
            vec![
                row(2, Some(Mark::Done), "a | b | c"),
                row(3, Some(Mark::Doing), "cmd `a | b` ran"),
            ]
        );
    }

    #[test]
    fn parse_sync_skips_header_separator_and_prose() {
        for answer in [
            "",
            "| № | Отметка | Причина |\n|---|---|---|\n",
            "| Item | Mark | Reason |\n| :-: | :-: | :-: |",
            "Nothing changed.\nSee the table above.",
            "3 | maybe | unknown mark",
            "x | [x] | not a number",
            "| 1 | [xx] | two chars |",
            "| 1 | | empty mark |",
            "- [x] 1 a list item, not a row",
        ] {
            assert_eq!(
                parse_sync(answer),
                Vec::<SyncRow>::new(),
                "answer: {answer:?}"
            );
        }
    }

    #[test]
    fn parse_sync_tolerates_crlf_and_emphasis() {
        let got = parse_sync("| **1** | `[x]` | ok |\r\n| 2 | **?** | unsure |\r\n");
        assert_eq!(
            got,
            vec![row(1, Some(Mark::Done), "ok"), row(2, None, "unsure")]
        );
    }
}
