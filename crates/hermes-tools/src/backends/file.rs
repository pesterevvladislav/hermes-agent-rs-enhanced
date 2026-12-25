//! Real file tool backends: patch (fuzzy match) and search (regex/glob).

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use regex::Regex;
use serde_json::{json, Value};

use crate::tools::file::{PatchBackend, SearchBackend};
use hermes_core::ToolError;

// ---------------------------------------------------------------------------
// LocalPatchBackend
// ---------------------------------------------------------------------------

/// Byte range of one match in a file.
type Span = (usize, usize);

/// Real file patch backend using fuzzy string matching.
///
/// Strategies from the exact one to the loosest, after the reference
/// `tools/builtin/files/fuzzy.py`. The first one that matches wins, and it must
/// match once unless `replace_all` is set (exact matches only):
/// 1. exact text
/// 2. lines equal after trimming
/// 3. runs of whitespace equal
/// 4. `\n`, `\t`, `\r` written as two characters
/// 5. first and last line equal, the middle similar
/// 6. every line similar (two lines or more)
pub struct LocalPatchBackend;

impl LocalPatchBackend {
    pub fn new() -> Self {
        Self
    }

    /// All matches of `needle` by the first strategy that finds any.
    fn find_matches(content: &str, needle: &str) -> Vec<Span> {
        let exact = exact_spans(content, needle);
        // Blank text is a part of any normalized file: only the exact match counts.
        if !exact.is_empty() || needle.trim().is_empty() {
            return exact;
        }
        let strategies: [fn(&str, &str) -> Vec<Span>; 5] = [
            line_trimmed,
            whitespace_normalized,
            escape_normalized,
            block_anchor,
            context_aware,
        ];
        strategies
            .iter()
            .map(|find| find(content, needle))
            .find(|spans| !spans.is_empty())
            .unwrap_or_default()
    }
}

fn exact_spans(content: &str, needle: &str) -> Vec<Span> {
    content
        .match_indices(needle)
        .map(|(start, found)| (start, start + found.len()))
        .collect()
}

/// Spans of the windows of `n` lines that `accept` takes. The ending of the last
/// line is part of a span only when `needle` ends with one.
fn line_windows(
    content: &str,
    needle: &str,
    n: usize,
    accept: impl Fn(&[&str]) -> bool,
) -> Vec<Span> {
    let lines: Vec<&str> = content.lines().collect();
    if n == 0 || n > lines.len() {
        return Vec::new();
    }
    let starts: Vec<usize> = content
        .split_inclusive('\n')
        .scan(0, |next, line| {
            let start = *next;
            *next += line.len();
            Some(start)
        })
        .collect();
    lines
        .windows(n)
        .enumerate()
        .filter(|(_, window)| accept(window))
        .map(|(i, _)| {
            let end = if needle.ends_with('\n') {
                starts.get(i + n).copied().unwrap_or(content.len())
            } else {
                starts[i + n - 1] + lines[i + n - 1].len()
            };
            (starts[i], end)
        })
        .collect()
}

fn line_trimmed(content: &str, needle: &str) -> Vec<Span> {
    let want: Vec<&str> = needle.lines().map(str::trim).collect();
    line_windows(content, needle, want.len(), |window| {
        window
            .iter()
            .map(|line| line.trim())
            .eq(want.iter().copied())
    })
}

/// `text` with every run of whitespace as one space and no leading one, and for
/// each byte of the result its offset in `text`.
fn collapse_whitespace(text: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(text.len());
    let mut offsets = Vec::with_capacity(text.len());
    for (at, mut c) in text.char_indices() {
        if c.is_whitespace() {
            if out.is_empty() || out.ends_with(' ') {
                continue;
            }
            c = ' ';
        }
        out.push(c);
        offsets.extend(at..at + c.len_utf8());
    }
    (out, offsets)
}

fn whitespace_normalized(content: &str, needle: &str) -> Vec<Span> {
    let (haystack, offsets) = collapse_whitespace(content);
    let want = collapse_whitespace(needle).0;
    let want = want.trim_end();
    exact_spans(&haystack, want)
        .into_iter()
        .map(|(from, to)| {
            let (mut start, mut end) = (offsets[from], offsets[to - 1] + 1);
            // The indentation and the line ending that `needle` names belong to
            // the match, or `new_string` would repeat them.
            if needle.starts_with([' ', '\t']) {
                start = content[..start].trim_end_matches([' ', '\t']).len();
            }
            if needle.ends_with('\n') {
                if let Some(rest) = content[end..].find('\n') {
                    if content[end..end + rest].trim().is_empty() {
                        end += rest + 1;
                    }
                }
            }
            (start, end)
        })
        .collect()
}

fn escape_normalized(content: &str, needle: &str) -> Vec<Span> {
    let unescaped = needle
        .replace("\\n", "\n")
        .replace("\\t", "\t")
        .replace("\\r", "\r");
    if unescaped == needle {
        return Vec::new();
    }
    exact_spans(content, &unescaped)
}

fn block_anchor(content: &str, needle: &str) -> Vec<Span> {
    let want: Vec<&str> = needle.lines().collect();
    let n = want.len();
    if n < 2 {
        return Vec::new();
    }
    let anchored = |window: &[&str]| {
        window[0].trim() == want[0].trim() && window[n - 1].trim() == want[n - 1].trim()
    };
    // Lower thresholds matched unrelated blocks.
    let threshold = if line_windows(content, needle, n, anchored).len() == 1 {
        0.50
    } else {
        0.70
    };
    let middle = want[1..n - 1].join("\n");
    line_windows(content, needle, n, |window| {
        anchored(window)
            && (n == 2 || similarity(&window[1..n - 1].join("\n"), &middle) >= threshold)
    })
}

fn context_aware(content: &str, needle: &str) -> Vec<Span> {
    let want: Vec<&str> = needle.lines().map(str::trim).collect();
    let n = want.len();
    // One line has nothing around it to vouch for a similar one.
    if n < 2 {
        return Vec::new();
    }
    line_windows(content, needle, n, |window| {
        window
            .iter()
            .zip(&want)
            .enumerate()
            .all(|(i, (line, want))| {
                (want.is_empty() && i != 0 && i != n - 1) || similarity(line.trim(), want) >= 0.80
            })
    })
}

/// `difflib.SequenceMatcher.ratio` of the reference: twice the characters in the
/// common blocks, longest block first, over the characters of both texts.
fn similarity(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    2.0 * common_chars(&a, &b) as f64 / (a.len() + b.len()) as f64
}

fn common_chars(a: &[char], b: &[char]) -> usize {
    // Longest common substring: its length and its end in `a` and in `b`.
    let (mut length, mut end_a, mut end_b) = (0, 0, 0);
    let mut row = vec![0usize; b.len() + 1];
    for (i, c) in a.iter().enumerate() {
        for j in (0..b.len()).rev() {
            row[j + 1] = if *c == b[j] { row[j] + 1 } else { 0 };
            if row[j + 1] > length {
                (length, end_a, end_b) = (row[j + 1], i + 1, j + 1);
            }
        }
    }
    if length == 0 {
        return 0;
    }
    length
        + common_chars(&a[..end_a - length], &b[..end_b - length])
        + common_chars(&a[end_a..], &b[end_b..])
}

impl Default for LocalPatchBackend {
    fn default() -> Self {
        Self::new()
    }
}

async fn write_patched(path: &str, content: &str) -> Result<(), ToolError> {
    tokio::fs::write(path, content)
        .await
        .map_err(|e| ToolError::ExecutionFailed(format!("Failed to write '{}': {}", path, e)))
}

#[async_trait]
impl PatchBackend for LocalPatchBackend {
    async fn patch_file(
        &self,
        path: &str,
        old_string: &str,
        new_string: &str,
        replace_all: bool,
    ) -> Result<String, ToolError> {
        let content = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("Failed to read '{}': {}", path, e)))?;

        if old_string.is_empty() {
            // Empty old_string means create new file or append
            let new_content = if content.is_empty() {
                new_string.to_string()
            } else {
                format!("{}\n{}", content, new_string)
            };
            write_patched(path, &new_content).await?;
            return Ok(json!({"status": "ok", "message": "Content appended"}).to_string());
        }

        // A model writes `\n`; a CRLF file stays a CRLF file.
        let crlf = content.contains("\r\n");
        let in_file_endings = |text: &str| {
            if crlf && !text.contains('\r') {
                text.replace('\n', "\r\n")
            } else {
                text.to_string()
            }
        };
        let new_string = in_file_endings(new_string);
        let old_string = if content.contains(old_string) {
            old_string.to_string()
        } else {
            in_file_endings(old_string)
        };

        let exact = content.matches(&old_string).count();
        let (new_content, replacements) = if replace_all {
            if exact == 0 {
                return Err(ToolError::ExecutionFailed(format!(
                    "Could not find '{}' in '{}'",
                    &old_string[..old_string.floor_char_boundary(100)],
                    path
                )));
            }
            (content.replace(&old_string, &new_string), exact)
        } else {
            match Self::find_matches(&content, &old_string).as_slice() {
                [] => {
                    return Err(ToolError::ExecutionFailed(format!(
                        "Could not find a match for the specified text in '{}'",
                        path
                    )))
                }
                &[(start, end)] => {
                    let (head, tail) = (&content[..start], &content[end..]);
                    (format!("{head}{new_string}{tail}"), 1)
                }
                many => {
                    let all = if exact > 1 {
                        " Or set replace_all to change them all."
                    } else {
                        ""
                    };
                    return Err(ToolError::ExecutionFailed(format!(
                        "Found {} matches for old_string in '{path}', the file is not changed. \
                         Add the lines around it so that it matches once.{all}",
                        many.len()
                    )));
                }
            }
        };

        write_patched(path, &new_content).await?;
        Ok(json!({"status": "ok", "replacements": replacements}).to_string())
    }
}

// ---------------------------------------------------------------------------
// LocalSearchBackend
// ---------------------------------------------------------------------------

/// Real file search backend using regex for content and glob for filenames.
pub struct LocalSearchBackend;

impl LocalSearchBackend {
    pub fn new() -> Self {
        Self
    }
}

impl Default for LocalSearchBackend {
    fn default() -> Self {
        Self::new()
    }
}

const MAX_SEARCH_DEPTH: usize = 12;
/// A larger file is a dump or a build product: its content is not searched.
const MAX_SEARCH_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// The entries under `root` without the hidden ones, those a `.gitignore` names
/// and the build folders.
fn walk(root: &Path) -> impl Iterator<Item = ignore::DirEntry> {
    ignore::WalkBuilder::new(root)
        .require_git(false)
        .follow_links(true)
        .max_depth(Some(MAX_SEARCH_DEPTH))
        .filter_entry(|entry| {
            !matches!(
                entry.file_name().to_str(),
                Some("node_modules" | "target" | "__pycache__")
            )
        })
        .build()
        .filter_map(Result::ok)
}

fn matches_glob(name: &str, pattern: &str) -> bool {
    // Simple glob matching: * matches any sequence, ? matches single char
    let re_pattern = pattern
        .replace('.', "\\.")
        .replace('*', ".*")
        .replace('?', ".");
    Regex::new(&format!("^{}$", re_pattern))
        .map(|re| re.is_match(name))
        .unwrap_or(false)
}

/// Matching lines of the text files under `root`, and the files left out for
/// their size.
fn grep(re: &Regex, root: &Path, file_glob: Option<&str>, max: usize) -> (Vec<Value>, Vec<String>) {
    let mut results = Vec::new();
    let mut large = Vec::new();
    for entry in walk(root) {
        if results.len() >= max {
            break;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy();
        // What `read_file` refuses is not shown by a search either.
        if !path.is_file()
            || crate::credential_guard::is_protected_file(path)
            || file_glob.is_some_and(|glob| !matches_glob(&name, glob))
        {
            continue;
        }
        if path
            .metadata()
            .is_ok_and(|meta| meta.len() > MAX_SEARCH_FILE_BYTES)
        {
            large.push(path.display().to_string());
            continue;
        }
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        for (line_num, line) in content.lines().enumerate() {
            if results.len() >= max {
                break;
            }
            if re.is_match(line) {
                results.push(json!({
                    "file": path.display().to_string(),
                    "line": line_num + 1,
                    "content": line.chars().take(500).collect::<String>(),
                }));
            }
        }
    }
    (results, large)
}

fn existing(path: &str) -> Result<PathBuf, ToolError> {
    let path = PathBuf::from(path);
    if !path.exists() {
        return Err(ToolError::ExecutionFailed(format!(
            "Path '{}' does not exist",
            path.display()
        )));
    }
    Ok(path)
}

/// Run a walk of the tree off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ToolError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| ToolError::ExecutionFailed(format!("Search failed: {e}")))
}

#[async_trait]
impl SearchBackend for LocalSearchBackend {
    async fn search_content(
        &self,
        pattern: &str,
        path: &str,
        file_glob: Option<&str>,
        max_results: Option<usize>,
    ) -> Result<String, ToolError> {
        let re = Regex::new(pattern)
            .map_err(|e| ToolError::InvalidParams(format!("Invalid regex pattern: {}", e)))?;
        let max = max_results.unwrap_or(50);
        let root = existing(path)?;
        let file_glob = file_glob.map(str::to_owned);

        let (results, large) =
            blocking(move || grep(&re, &root, file_glob.as_deref(), max)).await?;

        let mut found = json!({
            "matches": results,
            "total": results.len(),
            "pattern": pattern,
        });
        if !large.is_empty() {
            found["skipped_large_files"] = json!(large);
        }
        Ok(found.to_string())
    }

    async fn search_files(&self, pattern: &str, path: &str) -> Result<String, ToolError> {
        let root = existing(path)?;
        let glob = pattern.to_owned();

        let results: Vec<Value> = blocking(move || {
            walk(&root)
                .filter(|entry| entry.depth() > 0)
                // As `grep`: neither a key file nor a link into a key folder.
                .filter(|entry| !crate::credential_guard::is_protected_file(entry.path()))
                .filter(|entry| matches_glob(&entry.file_name().to_string_lossy(), &glob))
                .map(|entry| {
                    json!({
                        "path": entry.path().display().to_string(),
                        "name": entry.file_name().to_string_lossy(),
                        "is_dir": entry.path().is_dir(),
                    })
                })
                .collect()
        })
        .await?;

        Ok(json!({
            "files": results,
            "total": results.len(),
            "pattern": pattern,
        })
        .to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes `content`, patches it and returns the tool result and the file.
    async fn patch(
        content: &str,
        old: &str,
        new: &str,
        replace_all: bool,
    ) -> (Result<String, ToolError>, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.txt");
        std::fs::write(&path, content).unwrap();
        let result = LocalPatchBackend::new()
            .patch_file(path.to_str().unwrap(), old, new, replace_all)
            .await;
        (result, std::fs::read_to_string(&path).unwrap())
    }

    #[tokio::test]
    async fn absent_one_line_old_string_changes_nothing() {
        let content = "fn alpha() {}\nfn beta() {}\n";
        let (result, after) = patch(content, "completely unrelated text", "X", false).await;
        assert!(result.is_err(), "patched an absent line: {result:?}");
        assert_eq!(after, content);
    }

    #[tokio::test]
    async fn block_with_an_unrelated_middle_is_not_replaced() {
        let content = "{\n    alpha_beta_gamma();\n}\n";
        let (result, after) = patch(content, "{\n    let total = 0;\n}", "X", false).await;
        assert!(result.is_err(), "patched an unrelated block: {result:?}");
        assert_eq!(after, content);
    }

    #[tokio::test]
    async fn blank_old_string_is_not_inserted_at_the_start() {
        let content = "alpha\nbeta\n";
        let (result, after) = patch(content, "\t\t\t", "X", false).await;
        assert!(result.is_err(), "patched blank text: {result:?}");
        assert_eq!(after, content);
    }

    #[tokio::test]
    async fn several_matches_need_replace_all() {
        for (content, old) in [
            ("x = 1\ny = 2\nx = 1\n", "x = 1"),
            ("  x = 1  \ny = 2\n  x = 1  \n", "x = 1   "),
            ("x  =  1\ny = 2\nx  =  1\n", "x = 1"),
        ] {
            let (result, after) = patch(content, old, "x = 3", false).await;
            let error = result.expect_err(content).to_string();
            assert!(error.contains("2 matches"), "{error}");
            assert_eq!(after, content);
        }
        let (result, after) = patch("x = 1\ny\nx = 1\n", "x = 1", "x = 3", true).await;
        assert!(result.unwrap().contains("\"replacements\":2"));
        assert_eq!(after, "x = 3\ny\nx = 3\n");
    }

    #[tokio::test]
    async fn crlf_file_changes_only_the_matched_lines() {
        let content: String = (1..=60)
            .map(|i| format!("    value_{i} = {i}\r\n"))
            .collect();
        let old = "    value_50 = 50\n    value_51 = 51";
        let new = "    value_50 = 5000\n    value_51 = 51";
        let (result, after) = patch(&content, old, new, false).await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            after,
            content.replace("value_50 = 50\r\n", "value_50 = 5000\r\n")
        );
    }

    #[tokio::test]
    async fn spacing_difference_after_leading_blank_line_keeps_the_rest() {
        let (result, after) = patch("\nfoo  bar\nbaz\n", "foo bar", "qux", false).await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(after, "\nqux\nbaz\n");
    }

    #[tokio::test]
    async fn spacing_difference_does_not_repeat_indentation_or_line_ending() {
        let content = "a {\n    x  =  1\n}\n";
        let (result, after) = patch(content, "    x = 1\n", "    x = 2\n", false).await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(after, "a {\n    x = 2\n}\n");
    }

    #[tokio::test]
    async fn search_skips_gitignored_and_huge_files() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        std::fs::create_dir(dir.path().join("vendor")).unwrap();
        write(".gitignore", "vendor/\n");
        write("vendor/lib.php", "needle\n");
        write("app.php", "needle\n");
        write("auth.json", "needle\n");
        write(".env", "needle\n");
        write(
            "dump.sql",
            &format!("needle\n{}", "x".repeat(11 * 1024 * 1024)),
        );
        let root = dir.path().to_str().unwrap();
        let search = LocalSearchBackend::new();

        let found = search.search_content("needle", root, None, None).await;
        let found: Value = serde_json::from_str(&found.unwrap()).unwrap();
        let names = search.search_files("*.php", root).await.unwrap();
        let env = dir.path().join(".env");
        let env = search.search_content("needle", env.to_str().unwrap(), None, None);

        assert!(env.await.unwrap().contains("\"total\":0"));
        assert_eq!(found["total"], 1, "{found}");
        assert!(found["matches"][0]["file"]
            .as_str()
            .unwrap()
            .ends_with("app.php"));
        assert!(found["skipped_large_files"][0]
            .as_str()
            .is_some_and(|file| file.ends_with("dump.sql")));
        assert!(!names.contains("lib.php"), "{names}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn search_does_not_go_through_a_link_to_a_key() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".ssh")).unwrap();
        std::fs::write(dir.path().join(".ssh/config"), "needle").unwrap();
        std::os::unix::fs::symlink(".ssh/config", dir.path().join("link.txt")).unwrap();
        let backend = LocalSearchBackend::new();
        let root = dir.path().to_str().unwrap();
        let by_name = backend.search_files("link.txt", root).await.unwrap();
        assert!(by_name.contains("\"total\":0"), "{by_name}");
        let by_text = backend
            .search_content("needle", root, None, None)
            .await
            .unwrap();
        assert!(by_text.contains("\"total\":0"), "{by_text}");
    }

    #[tokio::test]
    async fn long_cyrillic_old_string_is_reported_not_panicking() {
        let old = format!("a{}", "я".repeat(200));
        let (result, _) = patch("text\n", &old, "X", true).await;
        assert!(result.is_err());
    }
}
