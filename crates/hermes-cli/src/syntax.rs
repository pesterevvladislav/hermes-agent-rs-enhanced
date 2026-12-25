//! Per-language syntax highlighting for code output.
//!
//! Ported from hermes-agent `ui-tui/src/lib/syntax.ts` (MIT License,
//! <https://github.com/NousResearch/hermes-agent>).
//!
//! This module classifies spans only; colors belong to the caller. When the
//! spans are rendered with [`Theme`](crate::theme::Theme), map
//! [`TokenKind`] like this:
//!
//! - [`TokenKind::String`] → `syntaxString` (accent)
//! - [`TokenKind::Number`] → `syntaxNumber` (text)
//! - [`TokenKind::Keyword`] → `syntaxKeyword` (border)
//! - [`TokenKind::Comment`] → `syntaxComment` (muted)
//! - [`TokenKind::Plain`] → default foreground
//!
//! Supported languages: go, json, py, rust, sh, sql, ts, yaml. Aliases:
//! bash/shell/zsh → sh, javascript/js/jsx/tsx/typescript → ts, python → py,
//! rs → rust, yml → yaml. An unknown language yields one plain span.

use std::sync::LazyLock;

use regex::Regex;

/// Classification of one span of a code line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Plain,
    String,
    Number,
    Keyword,
    Comment,
}

/// A consecutive piece of a line with its classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub kind: TokenKind,
    pub text: String,
}

struct LangSpec {
    comment: Option<&'static str>,
    /// Whitespace-separated keyword list, same shape as the reference's `KW()`.
    keywords: &'static str,
}

const TS: &str = "
  abstract as async await break case catch class const continue debugger default delete do else enum export extends
  false finally for from function get if implements import in instanceof interface is let new null of package private
  protected public readonly return set static super switch this throw true try type typeof undefined var void while
  with yield
";

const PY: &str = "
  False None True and as assert async await break class continue def del elif else except finally for from global if
  import in is lambda nonlocal not or pass raise return try while with yield
";

const SH: &str = "
  if then else elif fi for in do done while until case esac function return break continue local export readonly
  declare typeset
";

const GO: &str = "
  break case chan const continue default defer else fallthrough for func go goto if import interface map package range
  return select struct switch type var nil true false
";

const RUST: &str = "
  as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut
  pub ref return self Self static struct super trait true type unsafe use where while yield
";

const SQL: &str = "
  select from where and or not in is null as by group order limit offset insert into values update set delete create
  table drop alter add column primary key foreign references join left right inner outer on
";

fn resolve(lang: &str) -> Option<LangSpec> {
    let lang = match lang {
        "bash" | "shell" | "zsh" => "sh",
        "javascript" | "js" | "jsx" | "tsx" | "typescript" => "ts",
        "python" => "py",
        "rs" => "rust",
        "yml" => "yaml",
        other => other,
    };

    let spec = match lang {
        "go" => LangSpec {
            comment: Some("//"),
            keywords: GO,
        },
        "json" => LangSpec {
            comment: None,
            keywords: "true false null",
        },
        "py" => LangSpec {
            comment: Some("#"),
            keywords: PY,
        },
        "rust" => LangSpec {
            comment: Some("//"),
            keywords: RUST,
        },
        "sh" => LangSpec {
            comment: Some("#"),
            keywords: SH,
        },
        "sql" => LangSpec {
            comment: Some("--"),
            keywords: SQL,
        },
        "ts" => LangSpec {
            comment: Some("//"),
            keywords: TS,
        },
        "yaml" => LangSpec {
            comment: Some("#"),
            keywords: "true false null yes no on off",
        },
        _ => return None,
    };
    Some(spec)
}

/// Whether `lang` (or one of its aliases) has highlighting rules.
pub fn is_highlightable(lang: &str) -> bool {
    resolve(lang).is_some()
}

// Same token classes as the reference: quoted strings (with escapes),
// numbers, and identifiers. ASCII classes keep JS regex semantics.
static TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*"|`(?:[^`\\]|\\.)*`|\b[0-9]+(?:\.[0-9]+)?\b|[A-Za-z_$][A-Za-z0-9_$]*"#,
    )
    .expect("token regex is valid")
});

/// Split one line of `lang` code into classified spans covering it fully.
pub fn highlight(lang: &str, line: &str) -> Vec<Span> {
    let Some(spec) = resolve(lang) else {
        return vec![Span {
            kind: TokenKind::Plain,
            text: line.to_string(),
        }];
    };

    if let Some(comment) = spec.comment {
        if line.trim_start().starts_with(comment) {
            return vec![Span {
                kind: TokenKind::Comment,
                text: line.to_string(),
            }];
        }
    }

    let mut spans = Vec::new();
    let mut last = 0;

    for m in TOKEN_RE.find_iter(line) {
        let start = m.start();
        if start > last {
            spans.push(Span {
                kind: TokenKind::Plain,
                text: line[last..start].to_string(),
            });
        }

        let tok = m.as_str();
        let first = tok.chars().next().unwrap_or_default();
        let kind = if matches!(first, '"' | '\'' | '`') {
            TokenKind::String
        } else if first.is_ascii_digit() {
            TokenKind::Number
        } else if spec.keywords.split_whitespace().any(|kw| kw == tok) {
            TokenKind::Keyword
        } else {
            TokenKind::Plain
        };

        spans.push(Span {
            kind,
            text: tok.to_string(),
        });
        last = start + tok.len();
    }

    if last < line.len() {
        spans.push(Span {
            kind: TokenKind::Plain,
            text: line[last..].to_string(),
        });
    }

    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(lang: &str, line: &str) -> Vec<(TokenKind, String)> {
        highlight(lang, line)
            .into_iter()
            .map(|s| (s.kind, s.text))
            .collect()
    }

    #[test]
    fn rust_keyword_number_and_comment() {
        assert_eq!(
            kinds("rust", "let x = 42;"),
            vec![
                (TokenKind::Keyword, "let".to_string()),
                (TokenKind::Plain, " ".to_string()),
                (TokenKind::Plain, "x".to_string()),
                (TokenKind::Plain, " = ".to_string()),
                (TokenKind::Number, "42".to_string()),
                (TokenKind::Plain, ";".to_string()),
            ]
        );

        // Whole-line comments win over tokenizing.
        assert_eq!(
            kinds("rust", "  // note"),
            vec![(TokenKind::Comment, "  // note".to_string())]
        );
    }

    #[test]
    fn json_line() {
        let spans = kinds("json", r#"{"a": true, "b": 1}"#);
        assert!(spans.contains(&(TokenKind::String, "\"a\"".to_string())));
        assert!(spans.contains(&(TokenKind::Keyword, "true".to_string())));
        assert!(spans.contains(&(TokenKind::Number, "1".to_string())));
    }

    #[test]
    fn sh_hash_comment() {
        assert_eq!(
            kinds("sh", "# build"),
            vec![(TokenKind::Comment, "# build".to_string())]
        );
        let spans = kinds("sh", "if [ -f x ]; then");
        assert!(spans.contains(&(TokenKind::Keyword, "if".to_string())));
        assert!(spans.contains(&(TokenKind::Keyword, "then".to_string())));
    }

    #[test]
    fn yaml_line() {
        let spans = kinds("yaml", "enabled: true");
        assert!(spans.contains(&(TokenKind::Keyword, "true".to_string())));
        assert_eq!(
            kinds("yaml", "# config"),
            vec![(TokenKind::Comment, "# config".to_string())]
        );
    }

    #[test]
    fn python_alias_resolves_to_py() {
        assert!(is_highlightable("python"));
        assert_eq!(
            kinds("python", "def f(): pass"),
            kinds("py", "def f(): pass")
        );
        assert_eq!(
            kinds("python", "def f():").first().unwrap().0,
            TokenKind::Keyword
        );
    }

    #[test]
    fn unknown_language_is_one_plain_span() {
        assert!(!is_highlightable("brainfuck"));
        assert_eq!(
            kinds("brainfuck", "let x = 1"),
            vec![(TokenKind::Plain, "let x = 1".to_string())]
        );
    }

    #[test]
    fn spans_cover_the_line() {
        let lines = [
            "",
            "let x = 42;",
            "  // note",
            r#"{"a": true, "b": [1.5]}"#,
            "if [ -f x ]; then echo 'hi'; fi",
            "SELECT * FROM t WHERE id = 1;",
            "const s = `tpl ${x}`;",
            "ключ: значение",
        ];
        for lang in [
            "go", "json", "py", "rust", "sh", "sql", "ts", "yaml", "nope",
        ] {
            for line in lines {
                let joined: String = highlight(lang, line)
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect();
                assert_eq!(joined, line, "lang={lang} line={line:?}");
            }
        }
    }
}
