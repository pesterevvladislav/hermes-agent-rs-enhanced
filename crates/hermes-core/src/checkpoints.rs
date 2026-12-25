//! Copies of files from before the agent changed them, so that `/rollback`, `/undo`
//! and `/rewind` can put them back. One folder per turn:
//! `<home>/checkpoints/<session>/<turn>/`.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::types::{Message, MessageRole};

/// Limits of the reference (`checkpoints.max_snapshots`, `checkpoints.max_file_size_mb`).
const KEEP_TURNS: usize = 20;
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// The copies of one turn.
#[derive(Debug)]
pub struct Checkpoints {
    session: PathBuf,
    turn: PathBuf,
    /// The user message of the turn, so that `/undo` finds the copies of that message.
    mark: String,
    /// Tool calls of one batch run side by side.
    saving: std::sync::Mutex<()>,
}

/// Names each user message from index `from` on: its text and how many equal ones the
/// history holds up to it. Positions would not survive a compressed history.
fn marks_of(messages: &[Message], from: usize) -> Vec<String> {
    let user = |m: &&Message| m.role == MessageRole::User;
    (from..messages.len())
        .filter(|&i| user(&&messages[i]))
        .map(|i| {
            let text = &messages[i].content;
            let nth = messages[..=i]
                .iter()
                .filter(user)
                .filter(|m| m.content == *text)
                .count();
            format!("{nth}\n{}", text.as_deref().unwrap_or_default())
        })
        .collect()
}

fn session_dir(home: &Path, session: &str) -> PathBuf {
    let name: String = session
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    home.join("checkpoints").join(name)
}

/// The turns of a session, the oldest first.
fn turns_of(session: &Path) -> Vec<PathBuf> {
    let mut turns: Vec<PathBuf> = std::fs::read_dir(session)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    turns.sort();
    turns
}

/// The records of one turn: the files that say which path was saved.
fn records_of(turn: &Path) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut records = Vec::new();
    for entry in std::fs::read_dir(turn)? {
        let record = entry?.path();
        if record.extension().is_some_and(|e| e == "path") {
            let file = PathBuf::from(std::fs::read_to_string(&record)?);
            records.push((record, file));
        }
    }
    records.sort();
    Ok(records)
}

impl Checkpoints {
    /// A new turn of `session`, which answers the last user message of `messages`.
    pub fn new(home: &Path, session: &str, messages: &[Message]) -> Self {
        let session = session_dir(home, session);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let turn = session.join(format!("{nanos:032}"));
        let last = messages.iter().rposition(|m| m.role == MessageRole::User);
        Self {
            session,
            turn,
            mark: last
                .and_then(|i| marks_of(messages, i).pop())
                .unwrap_or_default(),
            saving: std::sync::Mutex::default(),
        }
    }

    /// Keep `file` as it is now, once per turn. Returns the record to drop when the
    /// change does not happen.
    pub fn save(&self, file: &Path) -> io::Result<Option<PathBuf>> {
        let file = std::path::absolute(file)?;
        let _saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        // The copies can hold secrets of the files.
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.turn)?;
        std::fs::write(self.turn.join("mark"), &self.mark)?;
        let records = records_of(&self.turn)?;
        if records.iter().any(|(_, saved)| *saved == file) {
            return Ok(None);
        }
        let record = self.turn.join(format!("{:04}.path", records.len()));
        match std::fs::metadata(&file) {
            Ok(meta) if meta.len() <= MAX_FILE_BYTES => {
                std::fs::copy(&file, record.with_extension("data"))?;
            }
            // Too large: the record has no copy, and rollback says so.
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::fs::write(record.with_extension("absent"), "")?;
            }
            Err(e) => return Err(e),
        }
        std::fs::write(&record, file.to_string_lossy().as_bytes())?;
        let turns = turns_of(&self.session);
        for old in turns.iter().take(turns.len().saturating_sub(KEEP_TURNS)) {
            std::fs::remove_dir_all(old)?;
        }
        Ok(Some(record))
    }

    /// Forget a record of [`Self::save`]: the file was not changed.
    pub fn discard(&self, record: &Path) {
        let _ = std::fs::remove_file(record);
        let _ = std::fs::remove_file(record.with_extension("data"));
        let _ = std::fs::remove_file(record.with_extension("absent"));
        if records_of(&self.turn).is_ok_and(|records| records.is_empty()) {
            let _ = std::fs::remove_dir_all(&self.turn);
        }
    }

    /// Put back the files of the last `turns` turns that changed files. Returns one
    /// line per file.
    pub fn rollback(home: &Path, session: &str, turns: usize) -> io::Result<Vec<String>> {
        let newest = turns_of(&session_dir(home, session)).into_iter().rev();
        Self::restore(newest.take(turns))
    }

    /// Put back the files that the answers to `history[from..]` changed: `/undo` and
    /// `/rewind` remove those messages. A turn that changed no file has no folder, so
    /// the walk stops at the first folder of a message that stays.
    pub fn rollback_removed(
        home: &Path,
        session: &str,
        history: &[Message],
        from: usize,
    ) -> io::Result<Vec<String>> {
        let removed = marks_of(history, from);
        let newest = turns_of(&session_dir(home, session)).into_iter().rev();
        Self::restore(newest.take_while(|turn| {
            std::fs::read_to_string(turn.join("mark")).is_ok_and(|mark| removed.contains(&mark))
        }))
    }

    /// Restore the given turns, the newest first, and forget their copies.
    fn restore(turns: impl Iterator<Item = PathBuf>) -> io::Result<Vec<String>> {
        let mut report = std::collections::BTreeMap::new();
        for turn in &turns.collect::<Vec<_>>() {
            for (record, file) in records_of(turn)? {
                let data = record.with_extension("data");
                let what = if data.exists() {
                    if let Some(parent) = file.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    // Not a copy: the file keeps its permissions.
                    std::fs::write(&file, std::fs::read(&data)?)?;
                    "restored"
                } else if record.with_extension("absent").exists() {
                    match std::fs::remove_file(&file) {
                        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                        _ => "removed",
                    }
                } else {
                    "kept as it is (too large for a copy)"
                };
                // An older turn comes later and has the last word.
                report.insert(file, what);
            }
            std::fs::remove_dir_all(turn)?;
        }
        Ok(report
            .into_iter()
            .map(|(file, what)| format!("{what}: {}", file.display()))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_brings_back_the_files_of_the_last_turns_only() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old.txt"), dir.path().join("new.txt"));
        std::fs::write(&old, "first").unwrap();

        let first = Checkpoints::new(dir.path(), "tg:1", &[]);
        first.save(&old).unwrap();
        std::fs::write(&old, "second").unwrap();
        let second = Checkpoints::new(dir.path(), "tg:1", &[]);
        second.save(&old).unwrap();
        std::fs::write(&old, "third").unwrap();
        second.save(&new).unwrap();
        std::fs::write(&new, "made").unwrap();
        // Saved once per turn: the second save keeps the older content.
        assert!(second.save(&old).unwrap().is_none());

        let report = Checkpoints::rollback(dir.path(), "tg:1", 1).unwrap();
        assert_eq!(report.len(), 2, "{report:?}");
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "second");
        assert!(!new.exists());

        Checkpoints::rollback(dir.path(), "tg:1", 1).unwrap();
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "first");
        assert!(Checkpoints::rollback(dir.path(), "tg:1", 1)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn removed_messages_take_back_their_own_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "before").unwrap();
        // Two equal messages: the second one changed no file.
        let history = [Message::user("go on"), Message::user("go on")];
        Checkpoints::new(dir.path(), "s", &history[..1])
            .save(&file)
            .unwrap();
        std::fs::write(&file, "after").unwrap();

        let second = Checkpoints::rollback_removed(dir.path(), "s", &history, 1).unwrap();
        assert!(second.is_empty(), "{second:?}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "after");

        Checkpoints::rollback_removed(dir.path(), "s", &history[..1], 0).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "before");
    }
}
