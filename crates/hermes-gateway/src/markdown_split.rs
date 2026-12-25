//! Markdown-safe message splitting.
//!
//! `split_markdown` cuts the Markdown source of a message into parts that fit a platform limit
//! counted in UTF-16 units, at a line break where possible, and keeps every code fence whole:
//! a cut inside a fence closes it at the end of the part and opens it again in the next one.
//! The module is pure (no I/O, no parser), so it is not gated by a platform feature.

use crate::stream::{truncate_utf16, utf16_len};

/// A code fence that is open: its marker, length and info string (the language).
#[derive(Clone)]
struct Fence {
    marker: char,
    len: usize,
    info: String,
}

impl Fence {
    fn marker_text(&self) -> String {
        self.marker.to_string().repeat(self.len)
    }

    /// The line that opens the fence again at the start of the next part.
    fn reopen(&self) -> String {
        format!("{}{}\n", self.marker_text(), self.info)
    }

    /// The line that ends a part cut inside the fence, on a line of its own.
    fn close(&self, body: &str) -> String {
        let lead = if body.ends_with('\n') { "" } else { "\n" };
        format!("{lead}{}", self.marker_text())
    }
}

enum Line {
    Open,
    Close,
    Text,
}

/// Move `fence` over one line of the source, as CommonMark reads fences: up to three spaces of
/// indent, at least three backquotes or tildes, a closing fence of the same kind and no info.
fn scan_line(fence: &mut Option<Fence>, line: &str) -> Line {
    let line = line.trim_end_matches(['\n', '\r']);
    let body = line.trim_start_matches(' ');
    let marker = match body.chars().next() {
        Some(c @ ('`' | '~')) if line.len() - body.len() <= 3 => c,
        _ => return Line::Text,
    };
    let len = body.chars().take_while(|&c| c == marker).count();
    if len < 3 {
        return Line::Text;
    }
    let tail = body[len..].trim();
    let closes = fence
        .as_ref()
        .map(|open| marker == open.marker && len >= open.len && tail.is_empty());
    match closes {
        Some(true) => {
            *fence = None;
            Line::Close
        }
        Some(false) => Line::Text,
        // A backquote fence has no backquote in its info: that is inline code.
        None if marker == '`' && tail.contains('`') => Line::Text,
        None => {
            *fence = Some(Fence {
                marker,
                len,
                info: tail.to_string(),
            });
            Line::Open
        }
    }
}

/// The fence that is open after `text`, when it starts with `fence` open.
fn fence_after(fence: &Option<Fence>, text: &str) -> Option<Fence> {
    let mut state = fence.clone();
    for line in text.split_inclusive('\n') {
        scan_line(&mut state, line);
    }
    state
}

/// Whether `text` holds a line that is neither blank nor a fence line: a part of only fence
/// lines would show an empty code block.
fn has_content(fence: &Option<Fence>, text: &str) -> bool {
    let mut state = fence.clone();
    text.split_inclusive('\n')
        .any(|line| matches!(scan_line(&mut state, line), Line::Text) && !line.trim().is_empty())
}

/// End of the next part of `rest`: at most `budget` UTF-16 units, after a line break when the
/// part keeps some content (the rule of `split_message`).
fn choose_cut(rest: &str, fence: &Option<Fence>, budget: usize) -> usize {
    let mut end = truncate_utf16(rest, budget).len();
    if end == 0 {
        // One letter is wider than the limit: take it whole so the loop advances.
        end = rest.chars().next().map_or(1, char::len_utf8);
    }
    match rest[..end].rfind('\n') {
        Some(pos) if has_content(fence, &rest[..=pos]) => pos + 1,
        _ => end,
    }
}

/// Split Markdown source into parts of at most `max_units` UTF-16 units, cut at a line break
/// where possible. A cut inside a fenced code block closes the fence at the end of the part
/// and opens it again, with the same language, at the start of the next one; the two added
/// lines count in the limit. Without the added fence lines the parts joined give `markdown`
/// back.
pub fn split_markdown(markdown: &str, max_units: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = markdown;
    // The fence that is open at the start of `rest`.
    let mut fence: Option<Fence> = None;
    loop {
        if rest.is_empty() && !parts.is_empty() {
            return parts;
        }
        let head = fence.as_ref().map(Fence::reopen).unwrap_or_default();
        let head_units = utf16_len(&head);
        if head_units + utf16_len(rest) <= max_units {
            parts.push(format!("{head}{rest}"));
            return parts;
        }
        let mut reserve = 0;
        let (mut cut, mut after, wrap) = loop {
            if head_units + reserve >= max_units {
                // No room for the fence lines: cut like plain text.
                let cut = choose_cut(rest, &fence, max_units);
                break (cut, fence_after(&fence, &rest[..cut]), false);
            }
            let cut = choose_cut(rest, &fence, max_units - head_units - reserve);
            let after = fence_after(&fence, &rest[..cut]);
            let need = after
                .as_ref()
                .map_or(0, |open| utf16_len(&open.close(&rest[..cut])));
            if need <= reserve {
                break (cut, after, true);
            }
            reserve = need;
        };
        if let Some(open) = &after {
            // Only the closing fence would be left for the next part: an empty code block.
            let mut state = Some(open.clone());
            let alone = rest[..cut].ends_with('\n')
                && !rest[cut..].trim().contains('\n')
                && matches!(scan_line(&mut state, rest[cut..].trim()), Line::Close);
            let body = rest[..cut].trim_end_matches('\n');
            if let Some(pos) = body.rfind('\n').filter(|_| alone) {
                if has_content(&fence, &rest[..=pos]) {
                    cut = pos + 1;
                    after = fence_after(&fence, &rest[..cut]);
                }
            }
        }
        let body = &rest[..cut];
        let (open_line, close_line) = match (wrap, &after) {
            (true, Some(open)) => (head.as_str(), open.close(body)),
            (true, None) => (head.as_str(), String::new()),
            (false, _) => ("", String::new()),
        };
        parts.push(format!("{open_line}{body}{close_line}"));
        rest = &rest[cut..];
        fence = after;
    }
}

// ---------------------------------------------------------------------------
// Cross-platform format conversion (Task 18.4)
// ---------------------------------------------------------------------------

/// Escape special characters for Telegram MarkdownV2 format.
pub fn to_telegram_markdown_v2(text: &str) -> String {
    let special_chars = [
        '_', '*', '[', ']', '(', ')', '~', '`', '>', '#', '+', '-', '=', '|', '{', '}', '.', '!',
    ];
    let mut result = String::with_capacity(text.len() * 2);

    let mut in_code_block = false;
    let mut in_inline_code = false;
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        // Track code blocks (don't escape inside them)
        if c == '`' {
            if chars.peek() == Some(&'`') {
                chars.next();
                if chars.peek() == Some(&'`') {
                    chars.next();
                    in_code_block = !in_code_block;
                    result.push_str("```");
                    continue;
                } else {
                    result.push_str("``");
                    continue;
                }
            } else {
                in_inline_code = !in_inline_code;
                result.push('`');
                continue;
            }
        }

        if in_code_block || in_inline_code {
            result.push(c);
        } else if special_chars.contains(&c) {
            result.push('\\');
            result.push(c);
        } else {
            result.push(c);
        }
    }

    result
}

/// Convert standard Markdown to Slack mrkdwn format.
pub fn to_slack_mrkdwn(text: &str) -> String {
    let mut result = text.to_string();

    // Bold: **text** → *text*
    // But first handle bold-italic ***text*** → *_text_*
    result = result.replace("***", "§BOLDITALIC§");
    result = result.replace("**", "*");
    result = result.replace("§BOLDITALIC§", "*_");

    // Italic: *text* is already correct in Slack, but _text_ also works
    // Links: [text](url) → <url|text>
    let link_re = regex::Regex::new(r"\[([^\]]+)\]\(([^)]+)\)").unwrap_or_else(|_| {
        regex::Regex::new(r"$^").unwrap() // never matches
    });
    result = link_re.replace_all(&result, "<$2|$1>").to_string();

    // Strikethrough: ~~text~~ → ~text~
    result = result.replace("~~", "~");

    result
}

/// Adjust Markdown for Discord (mostly compatible, minor tweaks).
pub fn to_discord_markdown(text: &str) -> String {
    // Discord supports standard Markdown mostly as-is.
    // Main difference: headers don't render, use bold instead.
    let mut result = String::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("# ") {
            result.push_str("**");
            result.push_str(trimmed.trim_start_matches("# "));
            result.push_str("**");
        } else if trimmed.starts_with("## ") {
            result.push_str("**");
            result.push_str(trimmed.trim_start_matches("## "));
            result.push_str("**");
        } else if trimmed.starts_with("### ") {
            result.push_str("**");
            result.push_str(trimmed.trim_start_matches("### "));
            result.push_str("**");
        } else {
            result.push_str(line);
        }
        result.push('\n');
    }
    // Remove trailing newline
    if result.ends_with('\n') {
        result.pop();
    }
    result
}

/// Strip all Markdown formatting for plain-text platforms.
pub fn strip_markdown(text: &str) -> String {
    let mut result = text.to_string();

    // Remove code blocks
    let code_block_re =
        regex::Regex::new(r"```[\s\S]*?```").unwrap_or_else(|_| regex::Regex::new(r"$^").unwrap());
    result = code_block_re
        .replace_all(&result, |caps: &regex::Captures| {
            let block = caps[0].trim_start_matches("```").trim_end_matches("```");
            // Remove language identifier from first line
            let content = block
                .split_once('\n')
                .map(|(_, rest)| rest)
                .unwrap_or(block);
            content.to_string()
        })
        .to_string();

    // Remove inline code backticks
    result = result.replace('`', "");

    // Remove bold/italic markers
    result = result.replace("***", "");
    result = result.replace("**", "");
    result = result.replace("~~", "");

    // Convert links: [text](url) → text (url)
    let link_re = regex::Regex::new(r"\[([^\]]+)\]\(([^)]+)\)")
        .unwrap_or_else(|_| regex::Regex::new(r"$^").unwrap());
    result = link_re.replace_all(&result, "$1 ($2)").to_string();

    // Remove heading markers
    let heading_re =
        regex::Regex::new(r"(?m)^#{1,6}\s+").unwrap_or_else(|_| regex::Regex::new(r"$^").unwrap());
    result = heading_re.replace_all(&result, "").to_string();

    // Remove image markers: ![alt](url) → alt
    let img_re = regex::Regex::new(r"!\[([^\]]*)\]\([^)]+\)")
        .unwrap_or_else(|_| regex::Regex::new(r"$^").unwrap());
    result = img_re.replace_all(&result, "$1").to_string();

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_short_text() {
        let chunks = split_markdown("hello world", 100);
        assert_eq!(chunks, vec!["hello world"]);
    }

    #[test]
    fn test_split_at_paragraph() {
        let text = "paragraph one\n\nparagraph two that is quite long";
        let chunks = split_markdown(text, 20);
        assert!(chunks.len() >= 2);
        // Should split at paragraph boundary
        assert!(chunks[0].contains("paragraph one"));
    }

    fn lines_of_code(count: usize) -> String {
        (0..count).map(|i| format!("let v{i} = {i};\n")).collect()
    }

    /// The parts joined without the fence lines the splitter added: `head` opens every part
    /// but the first, `close` ends every part but the last.
    fn join_without_added(parts: &[String], head: &str, close: &str) -> String {
        let last = parts.len() - 1;
        let mut joined = String::new();
        for (i, part) in parts.iter().enumerate() {
            let mut text = part.as_str();
            if i > 0 {
                text = text.strip_prefix(head).expect("part reopens the fence");
            }
            if i < last {
                text = text.strip_suffix(close).expect("part closes the fence");
            }
            joined.push_str(text);
        }
        joined
    }

    #[test]
    fn a_long_fence_splits_into_parts_that_are_fences() {
        let source = format!("```\n{}\n```", "a".repeat(10_000));
        let parts = split_markdown(&source, 4096);
        assert_eq!(
            parts.len(),
            3,
            "{:?}",
            parts.iter().map(|p| p.len()).collect::<Vec<_>>()
        );
        for part in &parts {
            assert!(part.starts_with("```\n"), "{part:?}");
            assert!(part.ends_with("```"), "{part:?}");
            assert!(utf16_len(part) <= 4096);
        }
        assert_eq!(join_without_added(&parts, "```\n", "\n```"), source);
    }

    #[test]
    fn a_cut_inside_a_fence_reopens_it_with_the_same_language() {
        let source = format!("intro\n```rust\n{}```\nafter\n", lines_of_code(400));
        let parts = split_markdown(&source, 1000);
        assert!(parts.len() > 3);
        for part in &parts {
            assert!(utf16_len(part) <= 1000, "{}", utf16_len(part));
        }
        assert!(parts[0].starts_with("intro\n```rust\n"));
        assert!(parts[1].starts_with("```rust\n"), "{:?}", parts[1]);
        assert_eq!(join_without_added(&parts, "```rust\n", "```"), source);
    }

    #[test]
    fn no_part_is_only_the_end_of_a_fence() {
        let source = "```\naaaaa\nbbbbbb\n```\n";
        assert_eq!(
            split_markdown(source, 20),
            vec!["```\naaaaa\n```", "```\nbbbbbb\n```\n"]
        );
    }

    #[test]
    fn plain_text_is_cut_at_a_line_break() {
        assert_eq!(
            split_markdown("aaaa\nbbbb\ncc", 6),
            vec!["aaaa\n", "bbbb\n", "cc"]
        );
        assert_eq!(split_markdown("", 4096), vec![String::new()]);
        assert_eq!(split_markdown("short", 4096), vec!["short"]);
    }

    #[test]
    fn a_line_longer_than_the_limit_is_cut_inside_the_line() {
        let source = "x".repeat(10_000);
        let parts = split_markdown(&source, 4096);
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|part| utf16_len(part) <= 4096));
        assert_eq!(parts.concat(), source);
    }

    #[test]
    fn an_emoji_on_the_border_is_not_torn() {
        let source = format!("{}🙂🙂", "a".repeat(4095));
        let parts = split_markdown(&source, 4096);
        assert_eq!(parts[0], "a".repeat(4095));
        assert_eq!(parts[1], "🙂🙂");
        assert_eq!(parts.concat(), source);
    }

    #[test]
    fn a_tiny_limit_ends_and_loses_nothing() {
        let source = "```\nabc\n```\nxyz 🙂";
        for max in 1..=3 {
            let parts = split_markdown(source, max);
            assert_eq!(parts.concat(), source, "limit {max}");
            assert!(parts.iter().all(|part| utf16_len(part) <= max.max(2)));
        }
    }

    #[test]
    fn a_multibyte_text_is_cut_on_a_letter_not_inside_it() {
        let source = "я".repeat(3000);
        let parts = split_markdown(&source, 1000);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts.concat(), source);
    }

    #[test]
    fn test_telegram_markdown_v2_escaping() {
        let result = to_telegram_markdown_v2("Hello_world! Test.");
        assert!(result.contains("\\_"));
        assert!(result.contains("\\!"));
        assert!(result.contains("\\."));
    }

    #[test]
    fn test_telegram_preserves_code_blocks() {
        let result = to_telegram_markdown_v2("```\ncode_here\n```");
        // Inside code blocks, underscores should NOT be escaped
        assert!(result.contains("code_here"));
    }

    #[test]
    fn test_slack_mrkdwn_conversion() {
        let result = to_slack_mrkdwn("**bold** and [link](https://example.com)");
        assert!(result.contains("*bold*"));
        assert!(result.contains("<https://example.com|link>"));
    }

    #[test]
    fn test_discord_markdown_headers() {
        let result = to_discord_markdown("# Title\n## Subtitle\nNormal text");
        assert!(result.contains("**Title**"));
        assert!(result.contains("**Subtitle**"));
        assert!(result.contains("Normal text"));
    }

    #[test]
    fn test_strip_markdown() {
        let result = strip_markdown("**bold** and `code` and [link](url)");
        assert!(!result.contains("**"));
        assert!(!result.contains('`'));
        assert!(result.contains("bold"));
        assert!(result.contains("code"));
        assert!(result.contains("link (url)"));
    }

    #[test]
    fn test_strip_markdown_code_block() {
        let result = strip_markdown("```python\nprint('hello')\n```");
        assert!(result.contains("print('hello')"));
        assert!(!result.contains("```"));
    }
}
