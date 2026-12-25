//! Input history kept in `<home>/.hermes_history`, in the format of the
//! reference: a `# <time>` line, then one `+` line for each line of the entry.

use std::io::Write;
use std::path::{Path, PathBuf};

use hermes_core::{Message, MessageRole};

/// The reference keeps the newest 1000 entries.
const MAX_ENTRIES: usize = 1000;

/// User messages that the program writes itself start with one of these.
const GENERATED: [&str; 7] = [
    "Work on this standing goal.",
    "[CONTEXT COMPACTION]",
    "[CONTEXT SUMMARY]:",
    "[/review]",
    "[/sync]",
    "[/plan",
    "[System",
];

#[derive(Debug, Default)]
pub(crate) struct InputHistory {
    pub(crate) entries: Vec<String>,
    /// Without a path nothing is written.
    path: Option<PathBuf>,
}

impl InputHistory {
    pub(crate) fn load(path: PathBuf) -> Self {
        let text = match std::fs::read(&path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("Cannot read {}: {error}", path.display());
                }
                String::new()
            }
        };
        let mut history = Self {
            entries: Vec::new(),
            path: Some(path),
        };
        let mut entry = Vec::new();
        for line in text.split('\n').chain([""]) {
            if let Some(rest) = line.strip_prefix('+') {
                entry.push(rest);
            } else if !entry.is_empty() {
                history.remember(&entry.join("\n"));
                entry.clear();
            }
        }
        history
    }

    /// Keep `text` in memory. False when it is empty or repeats the last entry.
    fn remember(&mut self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() || self.entries.last().is_some_and(|last| last == text) {
            return false;
        }
        self.entries.push(text.to_owned());
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
        }
        true
    }

    /// Keep `text` and append it to the file.
    pub(crate) fn push(&mut self, text: &str) {
        if !self.remember(text) {
            return;
        }
        let Some(path) = &self.path else { return };
        if let Err(error) = append(path, text.trim()) {
            tracing::warn!("Cannot write {}: {error}", path.display());
        }
    }

    /// Put the user messages of a session at the new end, so that the arrow up
    /// finds them in a resumed chat. The file is not changed.
    pub(crate) fn add_session(&mut self, messages: &[Message]) {
        let texts = messages
            .iter()
            .filter(|message| message.role == MessageRole::User)
            .filter_map(|message| message.content.as_deref())
            .map(str::trim)
            .filter(|text| !GENERATED.iter().any(|prefix| text.starts_with(prefix)));
        for text in texts {
            self.entries.retain(|entry| entry != text);
            self.remember(text);
        }
    }
}

fn append(path: &Path, text: &str) -> std::io::Result<()> {
    let mut block = format!(
        "\n# {}\n",
        chrono::Utc::now().format("%Y-%m-%d %H:%M:%S%.3f")
    );
    for line in text.split('\n') {
        block.push('+');
        block.push_str(line);
        block.push('\n');
    }
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(block.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_return_from_the_file_and_generated_prompts_stay_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".hermes_history");
        let mut history = InputHistory::load(path.clone());
        history.push("one");
        history.push("two\nlines");
        history.push("two\nlines");

        let mut loaded = InputHistory::load(path);
        assert_eq!(loaded.entries, ["one", "two\nlines"]);
        loaded.add_session(&[
            Message::user("one"),
            Message::assistant("answer"),
            Message::user("[/review]\nrules"),
        ]);
        assert_eq!(loaded.entries, ["two\nlines", "one"]);
    }
}
