//! Markdown to Telegram HTML (`parse_mode` HTML).
//!
//! The model writes Markdown; Telegram shows `**bold**` and backquotes as they are unless the
//! text is sent as HTML. `markdown_to_html` is pure: no I/O, no state. Long sources are cut
//! first by `crate::markdown_split::split_markdown`, then each part is rendered.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

/// A horizontal rule: as wide as the shortest rule of the source (`---`).
const RULE: &str = "———";

/// Link targets that Telegram opens. Others are shown as `text (target)`.
const LINK_PREFIXES: [&str; 4] = ["http://", "https://", "tg://", "mailto:"];

/// Telegram HTML of `markdown`. Only the tags Telegram knows are written, every `&`, `<` and
/// `>` of the text is escaped, and the visible text is, as a rule, not longer than the source
/// (so a source part of the Telegram limit fits the limit once rendered). Two cases make it
/// longer: a list nested with tabs, and a reference link used many times. Telegram then
/// refuses the text, and the caller sends the plain source instead. A draft that stops in the
/// middle of a fence or a `**` gives valid HTML: the parser closes what is open.
pub fn markdown_to_html(markdown: &str) -> String {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut renderer = Renderer::new(markdown);
    for (event, range) in Parser::new_ext(markdown, options).into_offset_iter() {
        renderer.event(event, range);
    }
    renderer.finish()
}

/// The entities that `escape_into` writes: each is one character in the chat.
const ENTITIES: [&str; 4] = ["&amp;", "&lt;", "&gt;", "&quot;"];

/// The length, in UTF-16 units, of the text that a chat shows for `html` from
/// `markdown_to_html`: the tags are no text and an entity is one character. The Bot API
/// counts the limit of a message on this text, not on the HTML that carries it.
pub fn visible_len(html: &str) -> usize {
    let mut units = 0;
    let mut in_tag = false;
    let mut rest = html;
    while let Some(c) = rest.chars().next() {
        let width = match (in_tag, c) {
            (true, _) => {
                in_tag = c != '>';
                c.len_utf8()
            }
            (false, '<') => {
                in_tag = true;
                1
            }
            (false, '&') => {
                units += 1;
                ENTITIES
                    .iter()
                    .find(|entity| rest.starts_with(**entity))
                    .map_or(1, |entity| entity.len())
            }
            (false, c) => {
                units += c.len_utf16();
                c.len_utf8()
            }
        };
        rest = &rest[width..];
    }
    units
}

fn escape_into(out: &mut String, text: &str, quotes: bool) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if quotes => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

fn is_telegram_link(target: &str) -> bool {
    let target = target.to_ascii_lowercase();
    LINK_PREFIXES
        .iter()
        .any(|prefix| target.starts_with(prefix))
}

/// The language of a fence (`rust` of ```` ```rust title=x ````), when it is safe in a class name.
fn code_language(info: &str) -> Option<&str> {
    info.split_whitespace().next().filter(|lang| {
        lang.chars()
            .all(|c| c.is_alphanumeric() || "+-_#.".contains(c))
    })
}

/// The `12.` or `12)` that opens the list item at `at` in the source.
fn ordered_marker(src: &str, at: usize) -> Option<&str> {
    let tail = src.get(at..)?;
    let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
    let delimiter = tail.as_bytes().get(digits)?;
    (digits > 0 && matches!(delimiter, b'.' | b')')).then(|| &tail[..=digits])
}

/// An inline tag that is open: closed at the matching end event.
struct Open {
    /// `None` when no tag is written (the same tag is already open, or Telegram has no tag).
    tag: Option<&'static str>,
    open_at: usize,
    body_at: usize,
    link: Option<Link>,
}

struct Link {
    target: String,
    /// The target follows the text because it has no `<a>`: `text (target)`.
    show_after: bool,
}

struct CodeBlock {
    lang: Option<String>,
    text: String,
}

struct Renderer<'a> {
    src: &'a str,
    out: String,
    /// `out.len()` right after a container (item, quote) opened: its first block needs no
    /// separator.
    fresh_at: usize,
    /// End of the event handled last, to measure the gap to the next block in the source.
    prev_end: usize,
    inline: Vec<Open>,
    links_open: usize,
    /// One entry per open list: the next number of an ordered list, `None` for a bullet list.
    lists: Vec<Option<u64>>,
    bullet_at: Option<usize>,
    quote_depth: usize,
    quote_open_at: usize,
    code: Option<CodeBlock>,
    table_from: Option<usize>,
}

impl<'a> Renderer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            out: String::new(),
            fresh_at: 0,
            prev_end: 0,
            inline: Vec::new(),
            links_open: 0,
            lists: Vec::new(),
            bullet_at: None,
            quote_depth: 0,
            quote_open_at: 0,
            code: None,
            table_from: None,
        }
    }

    fn finish(mut self) -> String {
        let end = self.out.trim_end().len();
        self.out.truncate(end);
        self.out
    }

    fn event(&mut self, event: Event<'_>, range: Range<usize>) {
        if let Some(from) = self.table_from {
            // The table is written from its source rows: its cells are skipped.
            if matches!(event, Event::End(TagEnd::Table)) {
                self.table_from = None;
                self.table(from..range.end);
            }
        } else {
            match event {
                Event::Start(tag) => self.start(tag, range.clone()),
                Event::End(end) => self.end(end),
                Event::Text(text) => match self.code.as_mut() {
                    Some(code) => code.text.push_str(&text),
                    None => escape_into(&mut self.out, &text, false),
                },
                Event::Code(text) => self.inline_code(&text),
                // The model's HTML is shown as text, never run as a tag.
                Event::Html(text) | Event::InlineHtml(text) => {
                    escape_into(&mut self.out, &text, false);
                }
                Event::SoftBreak | Event::HardBreak => self.out.push('\n'),
                Event::Rule => {
                    self.block_start(range.start);
                    self.out.push_str(RULE);
                }
                Event::TaskListMarker(done) => {
                    if let Some(at) = self.bullet_at.take() {
                        self.out.truncate(at);
                    }
                    self.out.push_str(if done { "☑ " } else { "☐ " });
                    self.fresh_at = self.out.len();
                }
                _ => {}
            }
        }
        self.prev_end = range.end;
    }

    /// Separator before a block: the line breaks the source has between it and the previous
    /// event (one, or two for a blank line), so rendering never adds text to the source.
    fn block_start(&mut self, start: usize) {
        if self.out.len() == self.fresh_at {
            return;
        }
        let before = self
            .src
            .get(..self.prev_end)
            .unwrap_or(self.src)
            .trim_end()
            .len();
        let gap = self.src.get(before..start).unwrap_or_default();
        for _ in 0..gap.matches('\n').count().clamp(1, 2) {
            self.out.push('\n');
        }
    }

    fn start(&mut self, tag: Tag<'_>, range: Range<usize>) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.block_start(range.start),
            Tag::Heading { .. } => {
                self.block_start(range.start);
                self.open_style("b");
            }
            Tag::BlockQuote(_) => {
                self.block_start(range.start);
                self.quote_depth += 1;
                // Telegram does not nest quotes: the outer one holds the inner text.
                if self.quote_depth == 1 {
                    self.quote_open_at = self.out.len();
                    self.out.push_str("<blockquote>");
                }
                self.fresh_at = self.out.len();
            }
            Tag::CodeBlock(kind) => {
                self.block_start(range.start);
                let lang = match &kind {
                    CodeBlockKind::Fenced(info) => code_language(info).map(str::to_string),
                    CodeBlockKind::Indented => None,
                };
                self.code = Some(CodeBlock {
                    lang,
                    text: String::new(),
                });
            }
            Tag::List(first) => {
                self.block_start(range.start);
                self.lists.push(first);
                self.fresh_at = self.out.len();
            }
            Tag::Item => self.item(range.start),
            Tag::Table(_) => {
                self.block_start(range.start);
                self.table_from = Some(range.start);
            }
            Tag::Emphasis => self.open_style("i"),
            Tag::Strong => self.open_style("b"),
            Tag::Strikethrough => self.open_style("s"),
            Tag::Link {
                link_type,
                dest_url,
                ..
            }
            | Tag::Image {
                link_type,
                dest_url,
                ..
            } => self.open_link(link_type, &dest_url),
            _ => {}
        }
    }

    fn end(&mut self, end: TagEnd) {
        match end {
            TagEnd::Heading(_)
            | TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Link
            | TagEnd::Image => self.close_inline(),
            TagEnd::BlockQuote(_) => {
                self.quote_depth = self.quote_depth.saturating_sub(1);
                if self.quote_depth == 0 {
                    let empty = self.out.len() == self.quote_open_at + "<blockquote>".len();
                    if empty {
                        self.out.truncate(self.quote_open_at);
                    } else {
                        self.out.push_str("</blockquote>");
                    }
                }
            }
            TagEnd::CodeBlock => {
                if let Some(code) = self.code.take() {
                    self.code_block(&code);
                }
            }
            TagEnd::List(_) => {
                self.lists.pop();
            }
            // The last line of the block ends with a line break the next separator replaces.
            TagEnd::HtmlBlock if self.out.ends_with('\n') => {
                self.out.pop();
            }
            _ => {}
        }
    }

    fn item(&mut self, start: usize) {
        self.block_start(start);
        for _ in 1..self.lists.len() {
            self.out.push_str("  ");
        }
        self.bullet_at = None;
        match self.lists.last_mut() {
            Some(Some(next)) => {
                let counted = format!("{next}.");
                *next += 1;
                self.out
                    .push_str(ordered_marker(self.src, start).unwrap_or(&counted));
                self.out.push(' ');
            }
            _ => {
                self.bullet_at = Some(self.out.len());
                self.out.push_str("• ");
            }
        }
        self.fresh_at = self.out.len();
    }

    fn open_style(&mut self, tag: &'static str) {
        // `<b>` inside `<b>` adds nothing.
        let nested = self.inline.iter().any(|open| open.tag == Some(tag));
        let open_at = self.out.len();
        if !nested {
            self.out.push('<');
            self.out.push_str(tag);
            self.out.push('>');
        }
        self.inline.push(Open {
            tag: (!nested).then_some(tag),
            open_at,
            body_at: self.out.len(),
            link: None,
        });
    }

    fn open_link(&mut self, link_type: LinkType, dest: &str) {
        let target = if link_type == LinkType::Email {
            format!("mailto:{dest}")
        } else {
            dest.to_string()
        };
        let supported = is_telegram_link(&target);
        // Telegram has no link inside a link: the inner text stays plain.
        let tag = (supported && self.links_open == 0).then_some("a");
        let open_at = self.out.len();
        if tag.is_some() {
            self.out.push_str("<a href=\"");
            escape_into(&mut self.out, &target, true);
            self.out.push_str("\">");
            self.links_open += 1;
        }
        let show_after = !supported
            && !target.is_empty()
            && !matches!(link_type, LinkType::Autolink | LinkType::Email);
        self.inline.push(Open {
            tag,
            open_at,
            body_at: self.out.len(),
            link: Some(Link { target, show_after }),
        });
    }

    fn close_inline(&mut self) {
        let Some(open) = self.inline.pop() else {
            return;
        };
        let empty = self.out.len() == open.body_at;
        if empty {
            match &open.link {
                // A link without text shows its address.
                Some(link) => escape_into(&mut self.out, &link.target, false),
                None => {
                    self.out.truncate(open.open_at);
                    return;
                }
            }
        }
        if let Some(tag) = open.tag {
            self.out.push_str("</");
            self.out.push_str(tag);
            self.out.push('>');
            if tag == "a" {
                self.links_open -= 1;
            }
        }
        if let Some(link) = open.link.filter(|link| link.show_after && !empty) {
            self.out.push_str(" (");
            escape_into(&mut self.out, &link.target, false);
            self.out.push(')');
        }
    }

    fn inline_code(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        // Telegram cannot put code inside a link.
        if self.links_open > 0 {
            escape_into(&mut self.out, text, false);
            return;
        }
        self.out.push_str("<code>");
        escape_into(&mut self.out, text, false);
        self.out.push_str("</code>");
    }

    fn code_block(&mut self, code: &CodeBlock) {
        let body = code.text.trim_end_matches('\n');
        // Telegram refuses an empty entity.
        if body.is_empty() {
            return;
        }
        match &code.lang {
            Some(lang) => {
                self.out.push_str("<pre><code class=\"language-");
                self.out.push_str(lang);
                self.out.push_str("\">");
            }
            None => self.out.push_str("<pre>"),
        }
        escape_into(&mut self.out, body, false);
        self.out.push_str(if code.lang.is_some() {
            "</code></pre>"
        } else {
            "</pre>"
        });
    }

    /// The rows of a table as the model wrote them, so the columns stay aligned.
    fn table(&mut self, range: Range<usize>) {
        let quoted = self.quote_depth > 0;
        let rows: Vec<&str> = self
            .src
            .get(range)
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let line = line.trim_start();
                let line = if quoted {
                    line.trim_start_matches(['>', ' '])
                } else {
                    line
                };
                line.trim_end()
            })
            .collect();
        self.out.push_str("<pre>");
        escape_into(&mut self.out, &rows.join("\n"), false);
        self.out.push_str("</pre>");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown_split::split_markdown;
    use crate::stream::utf16_len;

    /// The text a chat shows for `html`: tags dropped, entities decoded.
    fn visible(html: &str) -> String {
        let mut text = String::new();
        let mut in_tag = false;
        for c in html.chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                c if !in_tag => text.push(c),
                _ => {}
            }
        }
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
    }

    fn assert_text_escaped(text: &str, html: &str) {
        assert!(!text.contains(['<', '>']), "raw angle bracket in {html:?}");
        for (at, _) in text.match_indices('&') {
            let tail = &text[at..];
            assert!(
                ["&amp;", "&lt;", "&gt;", "&quot;"]
                    .iter()
                    .any(|entity| tail.starts_with(entity)),
                "bare & in {html:?}"
            );
        }
    }

    /// Panics unless `html` has only the tags Telegram knows, nested as Telegram accepts, and
    /// every `<`, `>` and `&` of the text is escaped.
    fn assert_valid(html: &str) {
        let mut stack: Vec<String> = Vec::new();
        let mut rest = html;
        while let Some(at) = rest.find(['<', '>']) {
            assert_text_escaped(&rest[..at], html);
            assert!(rest[at..].starts_with('<'), "raw > in {html:?}");
            let end = rest[at..]
                .find('>')
                .map(|end| end + at)
                .unwrap_or_else(|| panic!("unclosed tag in {html:?}"));
            let tag = &rest[at + 1..end];
            if let Some(name) = tag.strip_prefix('/') {
                assert_eq!(stack.pop().as_deref(), Some(name), "misnested {html:?}");
            } else {
                let name = tag.split(' ').next().unwrap_or_default();
                assert!(
                    ["b", "i", "s", "code", "pre", "a", "blockquote"].contains(&name),
                    "unknown tag {tag:?} in {html:?}"
                );
                match stack.last().map(String::as_str) {
                    Some("code") => panic!("tag inside code in {html:?}"),
                    Some("pre") => assert_eq!(name, "code", "tag inside pre in {html:?}"),
                    _ => {}
                }
                if name == "a" {
                    assert!(!stack.iter().any(|open| open == "a"), "link in link");
                }
                stack.push(name.to_string());
            }
            rest = &rest[end + 1..];
        }
        assert_text_escaped(rest, html);
        assert!(stack.is_empty(), "unclosed {stack:?} in {html:?}");
    }

    fn assert_cases(cases: &[(&str, &str)]) {
        for (source, want) in cases {
            let got = markdown_to_html(source);
            assert_eq!(&got, want, "source {source:?}");
            assert_valid(&got);
            assert!(
                utf16_len(&visible(&got)) <= utf16_len(source),
                "rendered text longer than the source {source:?}"
            );
        }
    }

    #[test]
    fn inline_rules_become_telegram_tags() {
        assert_cases(&[
            ("", ""),
            ("# Title\n\ntext", "<b>Title</b>\n\ntext"),
            (
                "**b** *i* ~~s~~ `c`",
                "<b>b</b> <i>i</i> <s>s</s> <code>c</code>",
            ),
            ("**a *b* c**", "<b>a <i>b</i> c</b>"),
            ("# **x** and `y`", "<b>x and <code>y</code></b>"),
            ("a\nb\n\nc", "a\nb\n\nc"),
            ("a  \nb", "a\nb"),
            ("a\\*b", "a*b"),
            ("a < b && c > d", "a &lt; b &amp;&amp; c &gt; d"),
            ("&amp; &lt;", "&amp; &lt;"),
            (
                "use snake_case_name and my_var_2",
                "use snake_case_name and my_var_2",
            ),
            ("Привет, **мир** 🙂!", "Привет, <b>мир</b> 🙂!"),
        ]);
    }

    #[test]
    fn code_keeps_its_text_and_holds_no_tag() {
        assert_cases(&[
            (
                "```\n<div>**x**</div>\n```",
                "<pre>&lt;div&gt;**x**&lt;/div&gt;</pre>",
            ),
            (
                "```rust\nfn main() {}\n```",
                "<pre><code class=\"language-rust\">fn main() {}</code></pre>",
            ),
            (
                "```c++ title=x\nint a;\n```",
                "<pre><code class=\"language-c++\">int a;</code></pre>",
            ),
            ("```{.py}\nx\n```", "<pre>x</pre>"),
            ("~~~\ntilde\n~~~", "<pre>tilde</pre>"),
            (
                "para\n\n    indented <b>\n    more",
                "para\n\n<pre>indented &lt;b&gt;\nmore</pre>",
            ),
            ("`a<b>&c`", "<code>a&lt;b&gt;&amp;c</code>"),
            ("```\n```", ""),
        ]);
    }

    #[test]
    fn lists_keep_numbers_and_indent_nested_items() {
        assert_cases(&[
            ("- a\n- b\n  - c\n    - d", "• a\n• b\n  • c\n    • d"),
            ("1. one\n2. two\n   - x", "1. one\n2. two\n  • x"),
            ("3. a\n4. b", "3. a\n4. b"),
            ("1. a\n1. b\n1. c", "1. a\n1. b\n1. c"),
            ("1) a\n2) b", "1) a\n2) b"),
            ("- [x] done\n- [ ] todo", "☑ done\n☐ todo"),
            ("1. [x] done", "1. ☑ done"),
            ("- a\n\n- b", "• a\n\n• b"),
            ("text\n- a", "text\n• a"),
        ]);
    }

    #[test]
    fn links_images_and_addresses() {
        assert_cases(&[
            (
                "[a](http://x.com/?q=\"1\"&b=2)",
                "<a href=\"http://x.com/?q=&quot;1&quot;&amp;b=2\">a</a>",
            ),
            ("[a](http://x.y \"title\")", "<a href=\"http://x.y\">a</a>"),
            ("[a](ftp://h/f)", "a (ftp://h/f)"),
            ("[a](docs/x.md)", "a (docs/x.md)"),
            ("[js](javascript:alert(1))", "js (javascript:alert(1))"),
            ("[a](mailto:x@y.z)", "<a href=\"mailto:x@y.z\">a</a>"),
            ("<http://x.y>", "<a href=\"http://x.y\">http://x.y</a>"),
            ("<a@b.c>", "<a href=\"mailto:a@b.c\">a@b.c</a>"),
            ("<foo:bar>", "foo:bar"),
            (
                "![logo](https://i.png)",
                "<a href=\"https://i.png\">logo</a>",
            ),
            ("![logo](i.png)", "logo (i.png)"),
            ("[`code`](http://x.y)", "<a href=\"http://x.y\">code</a>"),
            ("[**b**](http://x.y)", "<a href=\"http://x.y\"><b>b</b></a>"),
            ("[](http://x.y)", "<a href=\"http://x.y\">http://x.y</a>"),
            (
                "[![alt](https://i.png)](https://s.io)",
                "<a href=\"https://s.io\">alt</a>",
            ),
        ]);
    }

    #[test]
    fn tables_rules_html_and_quotes() {
        assert_cases(&[
            (
                "| a | b |\n|---|---|\n| 1 | <2 |",
                "<pre>| a | b |\n|---|---|\n| 1 | &lt;2 |</pre>",
            ),
            (
                "x\n\n| a | b |\n|:--|--:|\n| 1 | 2 |\n\ny",
                "x\n\n<pre>| a | b |\n|:--|--:|\n| 1 | 2 |</pre>\n\ny",
            ),
            (
                "> | a | b |\n> |---|---|\n> | 1 | 2 |",
                "<blockquote><pre>| a | b |\n|---|---|\n| 1 | 2 |</pre></blockquote>",
            ),
            ("a\n\n---\n\nb", "a\n\n———\n\nb"),
            ("a\n***\nb", "a\n———\nb"),
            (
                "<script>alert(1)</script>",
                "&lt;script&gt;alert(1)&lt;/script&gt;",
            ),
            ("a <b>x</b> c", "a &lt;b&gt;x&lt;/b&gt; c"),
            (
                "<div>\nhi\n</div>\n\nafter",
                "&lt;div&gt;\nhi\n&lt;/div&gt;\n\nafter",
            ),
            (
                "> one\n> two\n>\n> three",
                "<blockquote>one\ntwo\n\nthree</blockquote>",
            ),
            ("> a\n>\n> > b", "<blockquote>a\n\nb</blockquote>"),
        ]);
    }

    #[test]
    fn unfinished_drafts_give_valid_html() {
        assert_cases(&[
            (
                "```rust\nlet x",
                "<pre><code class=\"language-rust\">let x</code></pre>",
            ),
            ("text **bold", "text **bold"),
            ("~~del", "~~del"),
            ("[a](http://x", "[a](http://x"),
            ("<b", "&lt;b"),
            ("| a | b |\n|---", "| a | b |\n|---"),
        ]);
    }

    const SAMPLE: &str = "# Заголовок 🙂\n\nТекст с **жирным**, *курсивом*, ~~зачёркнутым~~ и `кодом <b>`.\nВторая строка и snake_case_name.\n\n- пункт\n  - вложенный [ссылка](https://example.com/?a=1&b=\"2\")\n- [x] сделано\n\n1. раз\n2. два\n\n> цитата\n> ещё\n\n```rust\nlet a = 1 < 2 && **x**;\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n---\n\n<div>raw</div> <https://x.y> ![альт](tg://x) [нет](ftp://h)\n";

    #[test]
    fn every_prefix_of_a_text_gives_balanced_html_not_longer_than_the_source() {
        let mut cuts = 0;
        for (at, _) in SAMPLE.char_indices().chain([(SAMPLE.len(), ' ')]) {
            let prefix = &SAMPLE[..at];
            let html = markdown_to_html(prefix);
            assert_valid(&html);
            assert!(
                utf16_len(&visible(&html)) <= utf16_len(prefix),
                "rendered text longer than the source {prefix:?}: {html:?}"
            );
            cuts += 1;
        }
        assert!(cuts > 300, "{cuts}");
    }

    #[test]
    fn the_parts_of_a_long_fence_render_as_closed_blocks() {
        let source = format!("```rust\n{}```\n", "let a = 1 < 2 && 3;\n".repeat(600));
        let parts = split_markdown(&source, 4096);
        assert!(parts.len() > 2, "{}", parts.len());
        for part in &parts {
            let html = markdown_to_html(part);
            assert_valid(&html);
            assert!(
                html.starts_with("<pre><code class=\"language-rust\">"),
                "{html:?}"
            );
            assert!(html.ends_with("</code></pre>"), "{html:?}");
            assert!(utf16_len(&visible(&html)) <= 4096);
        }
    }

    /// Every text of up to four lines out of a set that holds each construct: the HTML is
    /// valid and short enough, and the parts of a split are valid, short and lose no letter.
    #[test]
    fn every_combination_of_lines_renders_and_splits() {
        const LINES: [&str; 14] = [
            "# h",
            "- a",
            "  - b",
            "1. x",
            "> q",
            "```",
            "~~~",
            "text **b** `c`",
            "| a | b |",
            "|---|---|",
            "---",
            "<div>",
            "    code",
            "",
        ];
        let letters = |text: &str| text.replace(['`', '~', '\n'], "");
        for count in 1..=4u32 {
            for mut n in 0..LINES.len().pow(count) {
                let mut lines = Vec::new();
                for _ in 0..count {
                    lines.push(LINES[n % LINES.len()]);
                    n /= LINES.len();
                }
                let source = lines.join("\n");
                let html = markdown_to_html(&source);
                assert_valid(&html);
                assert!(
                    utf16_len(&visible(&html)) <= utf16_len(&source),
                    "{source:?} gave {html:?}"
                );
                for max in [8, 12, 20] {
                    let parts = split_markdown(&source, max);
                    assert_eq!(letters(&parts.concat()), letters(&source), "{source:?}");
                    for part in &parts {
                        assert!(utf16_len(part) <= max, "{source:?} gave {parts:?}");
                        assert_valid(&markdown_to_html(part));
                    }
                }
            }
        }
    }

    /// Whatever the markup does (trailing white space, list markers, empty tags, quotes), the
    /// letters and digits of the source reach the chat. Link targets and the language of a
    /// fence are no text: they are left out of what is wanted.
    #[test]
    fn markdown_to_html_loses_no_visible_text() {
        let letters =
            |text: &str| -> String { text.chars().filter(|c| c.is_alphanumeric()).collect() };
        let cases = [
            ("end   \n\n", "end"),
            ("*a*  \n**b**   ", "ab"),
            ("- one\n- two\n", "onetwo"),
            ("- [x] done\n- [ ] todo", "donetodo"),
            ("1. first\n2. second", "1first2second"),
            ("> quote\n> more", "quotemore"),
            (">\n> x", "x"),
            ("> > nested\n\nafter", "nestedafter"),
            ("**a** *b* ~~c~~ `d`", "abcd"),
            ("a ** b", "ab"),
            ("| a | b |\n|---|---|\n| 1 | 2 |", "ab12"),
            ("text\n\n```\ncode here\n```\n\ntail", "textcodeheretail"),
            ("<b>raw</b> & more", "brawbmore"),
            ("# Title\n\n- a\n  - b\n\n> q", "Titleabq"),
        ];
        for (source, want) in cases {
            let html = markdown_to_html(source);
            assert_eq!(letters(&visible(&html)), want, "{source:?} gave {html:?}");
        }
    }

    /// The count of the limit is the count of the shown text: tags are none, an entity is one.
    #[test]
    fn visible_len_is_the_length_of_the_shown_text() {
        for source in [
            "plain",
            "**bold** & `code<b>` > \"q\"",
            "[link](https://x.com/?a=1&b=\"2\") 😀",
            "```rust\nlet a = 1 < 2;\n```",
            "> quote\n\n- item & item",
            "",
        ] {
            let html = markdown_to_html(source);
            assert_eq!(visible_len(&html), utf16_len(&visible(&html)), "{html:?}");
        }
        assert_eq!(visible_len("<b>a &amp; b</b> 😀"), 8);
    }
}
