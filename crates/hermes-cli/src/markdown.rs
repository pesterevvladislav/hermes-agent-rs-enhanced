//! Markdown block and inline parsing for the TUI transcript.
//!
//! Ported from hermes-agent `ui-tui/src/components/markdown.tsx` (MIT License,
//! <https://github.com/NousResearch/hermes-agent>).
//!
//! The module parses only: [`parse`] turns Markdown into [`Block`]s of
//! [`Inline`] spans and [`render_lines`] renders them back as uncolored text.
//! Colors, terminal-width wrapping and syntax highlighting belong to the
//! caller; a [`Block::Code`] keeps its language so the view can feed each line
//! to [`crate::syntax::highlight`].
//!
//! Supported: headings (`#`…`######` and setext), horizontal rules, quotes,
//! bullets and ordered lists (with `☑`/`☐` task markers), tables, fenced code
//! (`md` fences recurse as Markdown), display math (`$$`/`\[`) and inline
//! bold, italic, code, strikethrough, links, bare URLs and `$…$` math. Math is
//! passed through verbatim, without TeX-to-Unicode conversion.

use std::sync::LazyLock;

use regex::Regex;
use unicode_width::UnicodeWidthStr;

/// Minimum column width of a rendered table.
const MIN_COL_WIDTH: usize = 3;
/// Gap between table columns.
const COL_GAP: usize = 2;
/// Width of the horizontal-rule line.
const RULE_WIDTH: usize = 36;
/// Guard against pathological nesting; each level consumes delimiters, so a
/// real document stays far below this.
const MAX_INLINE_DEPTH: usize = 8;

static FENCE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(`{3,}|~{3,})(.*)$").expect("fence regex"));
static FENCE_CLOSE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(`{3,}|~{3,})\s*$").expect("fence close regex"));
static HEADING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s{0,3}(#{1,6})\s+(.*?)(?:\s+#+\s*)?$").expect("heading regex"));
static SETEXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s{0,3}(=+|-+)\s*$").expect("setext regex"));
static BULLET_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\s*)[-+*]\s+(.*)$").expect("bullet regex"));
static TASK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[( |x|X)\]\s+(.*)$").expect("task regex"));
static NUMBERED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\s*)(\d+)[.)]\s+(.*)$").expect("numbered regex"));
static QUOTE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:>\s*)+").expect("quote regex"));

/// Class of one inline span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineKind {
    Plain,
    Bold,
    Italic,
    Code,
    Strike,
    Highlight,
    Link,
    /// `![alt](path)`: `url` is the image path or URL.
    Image,
    Math,
}

/// One inline span: its [`InlineKind`], visible text and, for links, target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inline {
    pub kind: InlineKind,
    pub text: String,
    /// Target of a [`InlineKind::Link`]; `None` for every other kind.
    pub url: Option<String>,
}

impl Inline {
    fn plain(text: impl Into<String>) -> Self {
        Self {
            kind: InlineKind::Plain,
            text: text.into(),
            url: None,
        }
    }

    fn styled(kind: InlineKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            url: None,
        }
    }

    fn link(text: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            kind: InlineKind::Link,
            text: text.into(),
            url: Some(url.into()),
        }
    }

    fn image(text: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            kind: InlineKind::Image,
            text: text.into(),
            url: Some(url.into()),
        }
    }
}

/// One top-level Markdown construct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// `# Heading` or a setext heading; `level` is 1-6.
    Heading { level: u8, content: Vec<Inline> },
    /// One line of prose.
    Paragraph(Vec<Inline>),
    /// `- item`, `1. item` or `- [x] item`; `marker` is the rendered bullet.
    ListItem {
        marker: String,
        depth: usize,
        content: Vec<Inline>,
    },
    /// A `>` quote line; `depth` counts nested `>`.
    Quote { depth: usize, content: Vec<Inline> },
    /// `---`, `***` or `___`.
    Rule,
    /// A fenced code block; `lang` is lowercased and empty when absent.
    Code { lang: String, lines: Vec<String> },
    /// A `$$ … $$` or `\[ … \]` display-math block, kept verbatim.
    Math { lines: Vec<String> },
    /// Pipe-table cells, trimmed, exactly as written (inline markup intact).
    Table { rows: Vec<Vec<String>> },
    /// An empty source line; a run of blank lines collapses into one.
    Blank,
}

/// Parse `markdown` into top-level blocks.
pub fn parse(markdown: &str) -> Vec<Block> {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];

        if line.trim().is_empty() {
            if !matches!(blocks.last(), None | Some(Block::Blank)) {
                blocks.push(Block::Blank);
            }
            i += 1;
            continue;
        }

        if let Some(fence) = FENCE_RE.captures(line) {
            let marker = fence[1].to_string();
            let fence_char = marker.chars().next().unwrap_or('`');
            let lang = fence[2].trim().to_lowercase();
            let mut body = Vec::new();

            i += 1;
            while i < lines.len() {
                let closed = FENCE_CLOSE_RE.captures(lines[i]).is_some_and(|close| {
                    let candidate = &close[1];
                    candidate.starts_with(fence_char) && candidate.len() >= marker.len()
                });
                if closed {
                    i += 1;
                    break;
                }
                body.push(lines[i].to_string());
                i += 1;
            }

            if lang == "md" || lang == "markdown" {
                blocks.extend(parse(&body.join("\n")));
            } else {
                blocks.push(Block::Code { lang, lines: body });
            }
            continue;
        }

        if let Some((opener, head)) = math_open(line) {
            if let Some(inner) = math_close(head, opener) {
                let inner = inner.trim();
                blocks.push(Block::Math {
                    lines: if inner.is_empty() {
                        Vec::new()
                    } else {
                        vec![inner.to_string()]
                    },
                });
                i += 1;
                continue;
            }

            let mut close = None;
            for (j, next) in lines.iter().enumerate().skip(i + 1) {
                if let Some(tail) = math_close(next, opener) {
                    close = Some((j, tail));
                    break;
                }
            }

            if let Some((close_idx, tail)) = close {
                let mut body = Vec::new();
                if !head.trim().is_empty() {
                    body.push(head.to_string());
                }
                for next in &lines[i + 1..close_idx] {
                    body.push((*next).to_string());
                }
                let tail = tail.trim_end();
                if !tail.trim().is_empty() {
                    body.push(tail.to_string());
                }
                blocks.push(Block::Math { lines: body });
                i = close_idx + 1;
                continue;
            }
            // No closer in the rest of the document: the line is a paragraph.
        }

        if let Some(heading) = HEADING_RE.captures(line) {
            blocks.push(Block::Heading {
                level: heading[1].len() as u8,
                content: parse_inline(&heading[2]),
            });
            i += 1;
            continue;
        }

        if let Some(underline) = lines.get(i + 1).and_then(|next| SETEXT_RE.captures(next)) {
            blocks.push(Block::Heading {
                level: if underline[1].starts_with('=') { 1 } else { 2 },
                content: parse_inline(line.trim()),
            });
            i += 2;
            continue;
        }

        if is_rule(line) {
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }

        if let Some(bullet) = BULLET_RE.captures(line) {
            let depth = indent_depth(&bullet[1]);
            let (marker, content) = match TASK_RE.captures(&bullet[2]) {
                Some(task) => (
                    if task[1].eq_ignore_ascii_case("x") {
                        "☑"
                    } else {
                        "☐"
                    }
                    .to_string(),
                    parse_inline(&task[2]),
                ),
                None => ("•".to_string(), parse_inline(&bullet[2])),
            };
            blocks.push(Block::ListItem {
                marker,
                depth,
                content,
            });
            i += 1;
            continue;
        }

        if let Some(numbered) = NUMBERED_RE.captures(line) {
            blocks.push(Block::ListItem {
                marker: format!("{}.", &numbered[2]),
                depth: indent_depth(&numbered[1]),
                content: parse_inline(&numbered[3]),
            });
            i += 1;
            continue;
        }

        if QUOTE_RE.is_match(line) {
            while i < lines.len() {
                let Some(prefix) = QUOTE_RE.find(lines[i]) else {
                    break;
                };
                let depth = prefix.as_str().matches('>').count();
                blocks.push(Block::Quote {
                    depth,
                    content: parse_inline(&lines[i][prefix.end()..]),
                });
                i += 1;
            }
            continue;
        }

        if line.contains('|') && lines.get(i + 1).is_some_and(|next| is_table_divider(next)) {
            let mut rows = vec![split_row(line)];
            i += 2;
            while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
                rows.push(split_row(lines[i]));
                i += 1;
            }
            blocks.push(Block::Table { rows });
            continue;
        }

        if line.contains('|') && line.trim().starts_with('|') {
            let mut rows = Vec::new();
            while i < lines.len() && lines[i].trim().starts_with('|') {
                let row = lines[i].trim();
                if !is_divider_only_row(row) {
                    rows.push(split_row(row));
                }
                i += 1;
            }
            if !rows.is_empty() {
                blocks.push(Block::Table { rows });
            }
            continue;
        }

        blocks.push(Block::Paragraph(parse_inline(line)));
        i += 1;
    }

    while matches!(blocks.last(), Some(Block::Blank)) {
        blocks.pop();
    }
    blocks
}

/// Split one line of Markdown into inline spans.
///
/// Priority follows the reference: code, strikethrough, bold (`**`, `__`),
/// italic (`*`, `_`), links, bare URLs and `$…$` math. Code is verbatim; the
/// other styles recurse so nested tokens lose only their markers.
pub fn parse_inline(text: &str) -> Vec<Inline> {
    parse_inline_depth(text, 0)
}

/// Render inline spans as plain text: markers are dropped and math keeps its
/// `$` delimiters (there is no TeX conversion). A link renders as its label.
pub fn render_inline_text(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for inline in inlines {
        if inline.kind == InlineKind::Math {
            out.push('$');
            out.push_str(&inline.text);
            out.push('$');
        } else {
            out.push_str(&inline.text);
        }
    }
    out
}

/// Render blocks as plain text lines, one string per output line.
pub fn render_lines(blocks: &[Block]) -> Vec<String> {
    blocks.iter().flat_map(render_block).collect()
}

fn render_block(block: &Block) -> Vec<String> {
    match block {
        Block::Heading { content, .. } | Block::Paragraph(content) => {
            vec![render_inline_text(content)]
        }
        Block::ListItem {
            marker,
            depth,
            content,
        } => vec![format!(
            "{}{} {}",
            "  ".repeat(*depth),
            marker,
            render_inline_text(content)
        )],
        Block::Quote { depth, content } => vec![format!(
            "{}│ {}",
            "  ".repeat(depth.saturating_sub(1)),
            render_inline_text(content)
        )],
        Block::Rule => vec!["─".repeat(RULE_WIDTH)],
        Block::Code { lines, .. } | Block::Math { lines } => lines.clone(),
        Block::Table { rows } => render_table(rows),
        Block::Blank => vec![String::new()],
    }
}

fn render_table(rows: &[Vec<String>]) -> Vec<String> {
    let Some(header) = rows.first() else {
        return Vec::new();
    };
    let columns = header.len();
    if columns == 0 {
        return Vec::new();
    }

    let normalized: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            let mut row: Vec<String> = row.iter().map(|cell| render_cell(cell)).collect();
            row.resize(columns, String::new());
            row.truncate(columns);
            row
        })
        .collect();

    let widths: Vec<usize> = (0..columns)
        .map(|ci| {
            normalized
                .iter()
                .map(|row| display_width(&row[ci]))
                .max()
                .unwrap_or(0)
                .max(MIN_COL_WIDTH)
        })
        .collect();

    let separator = widths
        .iter()
        .map(|width| "─".repeat(*width))
        .collect::<Vec<_>>()
        .join(&" ".repeat(COL_GAP));

    let mut lines = Vec::new();
    for (ri, row) in normalized.iter().enumerate() {
        let mut line = String::new();
        for (ci, cell) in row.iter().enumerate() {
            if ci > 0 {
                line.push_str(&" ".repeat(COL_GAP));
            }
            line.push_str(cell);
            line.push_str(&" ".repeat(widths[ci].saturating_sub(display_width(cell))));
        }
        lines.push(line.trim_end().to_string());
        if ri == 0 && normalized.len() > 1 {
            lines.push(separator.clone());
        }
    }
    lines
}

/// A table cell as the plain reader sees it: inline markup resolved.
fn render_cell(cell: &str) -> String {
    render_inline_text(&parse_inline(cell))
}

fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn math_open(line: &str) -> Option<(&'static str, &str)> {
    let trimmed = line.trim_start();
    if let Some(head) = trimmed.strip_prefix("$$") {
        Some(("$$", head))
    } else {
        trimmed.strip_prefix("\\[").map(|head| ("\\[", head))
    }
}

fn math_close(line: &str, opener: &str) -> Option<String> {
    let close = if opener == "$$" { "$$" } else { "\\]" };
    line.trim_end()
        .strip_suffix(close)
        .map(|head| head.to_string())
}

fn is_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if line.len() - line.trim_start().len() > 3 {
        return false;
    }
    let mut symbol = None;
    let mut count = 0;
    for ch in trimmed.chars() {
        match ch {
            ' ' => {}
            '-' | '*' | '_' => {
                if symbol.is_some_and(|s| s != ch) {
                    return false;
                }
                symbol = Some(ch);
                count += 1;
            }
            _ => return false,
        }
    }
    count >= 3
}

fn indent_depth(indent: &str) -> usize {
    indent.replace('\t', "  ").chars().count() / 2
}

fn split_row(row: &str) -> Vec<String> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let row = row.strip_suffix('|').unwrap_or(row);
    row.split('|').map(|cell| cell.trim().to_string()).collect()
}

fn is_divider_cell(cell: &str) -> bool {
    let cell = cell.strip_prefix(':').unwrap_or(cell);
    let cell = cell.strip_suffix(':').unwrap_or(cell);
    cell.len() >= 3 && cell.chars().all(|c| c == '-')
}

fn is_table_divider(row: &str) -> bool {
    let cells = split_row(row);
    cells.len() > 1 && cells.iter().all(|cell| is_divider_cell(cell))
}

fn is_divider_only_row(row: &str) -> bool {
    row.chars()
        .all(|c| matches!(c, '|' | ':' | '-') || c.is_whitespace())
}

fn parse_inline_depth(text: &str, depth: usize) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut i = 0;

    while i < text.len() {
        let rest = &text[i..];
        let prev = text[..i].chars().next_back();
        let token = if depth >= MAX_INLINE_DEPTH {
            None
        } else {
            next_token(rest, prev, depth)
        };

        match token {
            Some((inline, len)) => {
                if !plain.is_empty() {
                    out.push(Inline::plain(std::mem::take(&mut plain)));
                }
                out.push(inline);
                i += len;
            }
            None => {
                let ch = rest.chars().next().expect("rest is non-empty");
                plain.push(ch);
                i += ch.len_utf8();
            }
        }
    }

    if !plain.is_empty() {
        out.push(Inline::plain(plain));
    }
    out
}

/// The reference's inline alternation, in priority order, for the subset this
/// module ports. Returns the span and how many bytes it consumed.
fn next_token(rest: &str, prev: Option<char>, depth: usize) -> Option<(Inline, usize)> {
    if rest.starts_with('`') {
        let (inner, len) = delimited(rest, "`")?;
        return Some((Inline::styled(InlineKind::Code, inner), len));
    }

    if rest.starts_with("~~") {
        let (inner, len) = delimited(rest, "~~")?;
        return Some((
            Inline::styled(InlineKind::Strike, flatten(inner, depth)),
            len,
        ));
    }

    if rest.starts_with("==") {
        let (inner, len) = delimited(rest, "==")?;
        return Some((
            Inline::styled(InlineKind::Highlight, flatten(inner, depth)),
            len,
        ));
    }

    if rest.starts_with("**") {
        let (inner, len) = delimited(rest, "**")?;
        return Some((Inline::styled(InlineKind::Bold, flatten(inner, depth)), len));
    }

    if rest.starts_with("__") {
        return underscore(rest, prev, true).map(|(inner, len)| {
            (
                Inline::styled(InlineKind::Bold, flatten(&inner, depth)),
                len,
            )
        });
    }

    if rest.starts_with('*') {
        let (inner, len) = delimited(rest, "*")?;
        return Some((
            Inline::styled(InlineKind::Italic, flatten(inner, depth)),
            len,
        ));
    }

    if rest.starts_with('_') {
        return underscore(rest, prev, false).map(|(inner, len)| {
            (
                Inline::styled(InlineKind::Italic, flatten(&inner, depth)),
                len,
            )
        });
    }

    if rest.starts_with("![") {
        return link(&rest[1..])
            .map(|(label, url, len)| (Inline::image(label.trim().to_string(), url), len + 1));
    }

    if rest.starts_with('[') {
        return link(rest).map(|(label, url, len)| {
            let text = if label.trim().is_empty() {
                url.clone()
            } else {
                label.trim().to_string()
            };
            (Inline::link(text, url), len)
        });
    }

    if rest.starts_with("http://") || rest.starts_with("https://") {
        let scheme = if rest.starts_with("https://") {
            "https://"
        } else {
            "http://"
        };
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '<')
            .unwrap_or(rest.len());
        // Trailing prose punctuation re-enters the stream as plain text.
        let url = rest[..end].trim_end_matches([')', ',', '.', ';', ':', '!', '?']);
        if url.len() <= scheme.len() {
            return None;
        }
        return Some((Inline::link(url, url), url.len()));
    }

    if rest.starts_with('$') && prev != Some('$') {
        if let Some((inner, len)) = inline_math(rest) {
            return Some((Inline::styled(InlineKind::Math, inner), len));
        }
    }

    None
}

/// `open … close` where both delimiters are the same marker, non-empty body.
fn delimited<'a>(rest: &'a str, marker: &str) -> Option<(&'a str, usize)> {
    let after = &rest[marker.len()..];
    let end = after.find(marker)?;
    if end == 0 {
        return None;
    }
    Some((&after[..end], marker.len() + end + marker.len()))
}

/// Underscore emphasis with the reference's word-boundary guards, so
/// `snake_case_name` stays plain and `__init__` is not bold.
fn underscore(rest: &str, prev: Option<char>, double: bool) -> Option<(String, usize)> {
    let marker = if double { "__" } else { "_" };
    if prev.is_some_and(is_word_char) {
        return None;
    }
    let after = &rest[marker.len()..];
    if !double && after.starts_with('_') {
        return None;
    }
    let end = after.find(marker)?;
    let content = &after[..end];
    if content.is_empty() {
        return None;
    }
    let next = after[end + marker.len()..].chars().next();
    if next.is_some_and(is_word_char) {
        return None;
    }
    if !double {
        if content.ends_with('_') || next == Some('_') {
            return None;
        }
    } else if is_identifier(content) {
        return None;
    }
    Some((content.to_string(), marker.len() + end + marker.len()))
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `[label](url)` with the reference's URL shape: runs of non-space,
/// non-paren characters plus balanced `(…)` groups.
fn link(rest: &str) -> Option<(String, String, usize)> {
    let close = rest.find("](")?;
    let label = &rest[1..close];
    if label.is_empty() {
        return None;
    }
    let url_start = close + 2;
    let tail = &rest[url_start..];
    let url_end = scan_url(tail)?;
    if !tail[url_end..].starts_with(')') {
        return None;
    }
    Some((
        label.to_string(),
        tail[..url_end].to_string(),
        url_start + url_end + 1,
    ))
}

fn scan_url(tail: &str) -> Option<usize> {
    let bytes = tail.as_bytes();
    let mut end = 0;
    loop {
        while end < bytes.len() && !matches!(bytes[end], b' ' | b'\t' | b'\r' | b'\n' | b'(' | b')')
        {
            end += 1;
        }
        if end < bytes.len() && bytes[end] == b'(' {
            if let Some(close) = tail[end..].find(')') {
                let inner = &tail[end + 1..end + close];
                if !inner
                    .chars()
                    .any(|c| c.is_whitespace() || c == '(' || c == ')')
                {
                    end += close + 1;
                    continue;
                }
            }
        }
        break;
    }
    (end > 0).then_some(end)
}

/// `$…$` math with the reference's guards: no space next to the delimiters,
/// a single `$` on each side and no newline inside. The body is kept raw.
fn inline_math(rest: &str) -> Option<(String, usize)> {
    let after = &rest[1..];
    let first = after.chars().next()?;
    if first == '$' || first.is_whitespace() {
        return None;
    }
    let end = after.find('$')?;
    let content = &after[..end];
    if content.contains('\n') || content.chars().next_back().is_some_and(char::is_whitespace) {
        return None;
    }
    if after[end + 1..].starts_with('$') {
        return None;
    }
    Some((content.to_string(), 1 + end + 1))
}

/// Parse the body of a styled span so nested tokens lose their markers.
fn flatten(inner: &str, depth: usize) -> String {
    render_inline_text(&parse_inline_depth(inner, depth + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Inline {
        Inline::plain(text)
    }

    fn styled(kind: InlineKind, text: &str) -> Inline {
        Inline::styled(kind, text)
    }

    fn link(text: &str, url: &str) -> Inline {
        Inline::link(text, url)
    }

    fn text(value: &str) -> String {
        value.to_string()
    }

    #[test]
    fn inline_bold_italic_code() {
        assert_eq!(
            parse_inline("a **b** *c* `d`"),
            vec![
                plain("a "),
                styled(InlineKind::Bold, "b"),
                plain(" "),
                styled(InlineKind::Italic, "c"),
                plain(" "),
                styled(InlineKind::Code, "d"),
            ]
        );
        assert_eq!(
            parse_inline("__hi there__ _ho_"),
            vec![
                styled(InlineKind::Bold, "hi there"),
                plain(" "),
                styled(InlineKind::Italic, "ho"),
            ]
        );
    }

    #[test]
    fn inline_code_is_verbatim() {
        assert_eq!(
            parse_inline("`**not bold**`"),
            vec![styled(InlineKind::Code, "**not bold**")]
        );
    }

    #[test]
    fn inline_strike() {
        assert_eq!(
            parse_inline("~~gone~~"),
            vec![styled(InlineKind::Strike, "gone")]
        );
    }

    #[test]
    fn inline_highlight() {
        assert_eq!(
            parse_inline("keep ==this== now"),
            vec![
                plain("keep "),
                styled(InlineKind::Highlight, "this"),
                plain(" now")
            ]
        );
    }

    #[test]
    fn inline_underscores_in_words_stay_plain() {
        assert_eq!(
            parse_inline("snake_case_name"),
            vec![plain("snake_case_name")]
        );
        assert_eq!(parse_inline("__init__"), vec![plain("__init__")]);
    }

    #[test]
    fn inline_link_and_bare_url() {
        let spans = parse_inline("[docs](https://example.com/x) and https://a.b/c.");
        assert_eq!(spans[0], link("docs", "https://example.com/x"));
        assert_eq!(spans[2], link("https://a.b/c", "https://a.b/c"));
        assert_eq!(spans[3], plain("."));
    }

    #[test]
    fn inline_math_passthrough() {
        assert_eq!(
            parse_inline("$E = mc^2$"),
            vec![styled(InlineKind::Math, "E = mc^2")]
        );
        assert_eq!(
            render_inline_text(&parse_inline("$E = mc^2$")),
            "$E = mc^2$"
        );
        // Currency prose is not math: a space sits next to the closing `$`.
        assert_eq!(parse_inline("$5 to $10"), vec![plain("$5 to $10")]);
    }

    #[test]
    fn display_math_block() {
        assert_eq!(
            parse("$$\nx^2 + y\n$$"),
            vec![Block::Math {
                lines: vec![text("x^2 + y")]
            }]
        );
        assert_eq!(
            parse("$$a + b$$"),
            vec![Block::Math {
                lines: vec![text("a + b")]
            }]
        );
    }

    #[test]
    fn table_is_width_aligned() {
        let blocks = parse("| name | value |\n| --- | --- |\n| a | 42 |\n| bb | 7 |");
        assert_eq!(
            blocks,
            vec![Block::Table {
                rows: vec![
                    vec![text("name"), text("value")],
                    vec![text("a"), text("42")],
                    vec![text("bb"), text("7")],
                ]
            }]
        );
        assert_eq!(
            render_lines(&blocks),
            vec!["name  value", "────  ─────", "a     42", "bb    7"]
        );
    }

    #[test]
    fn table_widths_count_wide_chars() {
        let blocks = parse("| h | x |\n| --- | --- |\n| 表表 | y |");
        assert_eq!(
            render_lines(&blocks),
            vec!["h     x", "────  ───", "表表  y"]
        );
    }

    #[test]
    fn code_block_keeps_language() {
        let blocks = parse("```rust\nlet x = 1;\n```");
        assert_eq!(
            blocks,
            vec![Block::Code {
                lang: text("rust"),
                lines: vec![text("let x = 1;")],
            }]
        );
        assert_eq!(render_lines(&blocks), vec!["let x = 1;"]);
    }

    #[test]
    fn md_fence_recurses_as_markdown() {
        assert_eq!(
            parse("```md\n# Title\n```"),
            vec![Block::Heading {
                level: 1,
                content: vec![plain("Title")],
            }]
        );
    }

    #[test]
    fn quote_lines_keep_depth() {
        let blocks = parse("> outer\n>> inner");
        assert_eq!(
            blocks,
            vec![
                Block::Quote {
                    depth: 1,
                    content: vec![plain("outer")],
                },
                Block::Quote {
                    depth: 2,
                    content: vec![plain("inner")],
                },
            ]
        );
        assert_eq!(render_lines(&blocks), vec!["│ outer", "  │ inner"]);
    }

    #[test]
    fn headings_atx_and_setext() {
        let blocks = parse("# One\n\n### Three\n\nTitle\n=====\n\nSub\n---");
        assert_eq!(
            blocks,
            vec![
                Block::Heading {
                    level: 1,
                    content: vec![plain("One")],
                },
                Block::Blank,
                Block::Heading {
                    level: 3,
                    content: vec![plain("Three")],
                },
                Block::Blank,
                Block::Heading {
                    level: 1,
                    content: vec![plain("Title")],
                },
                Block::Blank,
                Block::Heading {
                    level: 2,
                    content: vec![plain("Sub")],
                },
            ]
        );
    }

    #[test]
    fn lists_and_rule() {
        let blocks = parse("- one\n- [x] done\n1. first\n\n---");
        assert_eq!(
            blocks,
            vec![
                Block::ListItem {
                    marker: text("•"),
                    depth: 0,
                    content: vec![plain("one")],
                },
                Block::ListItem {
                    marker: text("☑"),
                    depth: 0,
                    content: vec![plain("done")],
                },
                Block::ListItem {
                    marker: text("1."),
                    depth: 0,
                    content: vec![plain("first")],
                },
                Block::Blank,
                Block::Rule,
            ]
        );
        assert_eq!(
            render_lines(&blocks),
            vec![
                "• one",
                "☑ done",
                "1. first",
                "",
                "────────────────────────────────────"
            ]
        );
    }

    #[test]
    fn multiline_text() {
        let blocks = parse("first line\nsecond line\n\nnew paragraph");
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph(vec![plain("first line")]),
                Block::Paragraph(vec![plain("second line")]),
                Block::Blank,
                Block::Paragraph(vec![plain("new paragraph")]),
            ]
        );
        assert_eq!(
            render_lines(&blocks),
            vec!["first line", "second line", "", "new paragraph"]
        );
    }
}
