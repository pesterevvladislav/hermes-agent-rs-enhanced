//! Bounded command output: the head and the tail stay in memory, the whole
//! stream goes to a file. Follows the reference
//! `terminal_backends/environment_output.py`.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A spill file stops growing here.
const SPILL_CAP: usize = 5_000_000;
const SPILL_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// Cut `text` to at most `max` bytes: 40% from the start, 60% from the end.
pub fn truncate_head_tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    cut(text, text, text.len(), max, None)
}

/// `head` starts the stream and `tail` ends it. The result fits into `max`
/// bytes, so the path of the full output goes last and a later cut keeps it.
fn cut(head: &str, tail: &str, total: usize, max: usize, file: Option<&Path>) -> String {
    let saved = file
        .map(|path| format!("\n[full output saved to: {}]", path.display()))
        .unwrap_or_default();
    let notice =
        |omitted| format!("\n\n[... output truncated: {omitted} of {total} bytes omitted ...]\n\n");
    let extra = notice(total).len() + saved.len();
    if max <= extra {
        return head[..head.floor_char_boundary(max)].to_string();
    }
    let room = max - extra;
    let head = &head[..head.floor_char_boundary(room * 2 / 5)];
    let start = tail.ceil_char_boundary(tail.len().saturating_sub(room - head.len()));
    let tail = &tail[start..];
    let omitted = total.saturating_sub(head.len() + tail.len());
    format!("{head}{}{tail}{saved}", notice(omitted))
}

/// A new owner-only `*.log` file in `dir`. Files older than a week are removed.
pub fn create_output_file(dir: &Path, prefix: &str) -> io::Result<(PathBuf, File)> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(dir)?;
    for entry in std::fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|time| time.elapsed().is_ok_and(|age| age > SPILL_MAX_AGE));
        if old && path.extension().is_some_and(|ext| ext == "log") {
            let _ = std::fs::remove_file(path);
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = dir.join(format!(
        "{prefix}-{nanos}-{}-{}.log",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&path)?;
    Ok((path, file))
}

/// Collects one output stream of a command in bounded memory.
pub struct OutputCapture {
    max: usize,
    spill_dir: Option<PathBuf>,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: usize,
    file: Option<(PathBuf, File)>,
}

impl OutputCapture {
    pub fn new(max: usize, spill_dir: Option<PathBuf>) -> Self {
        Self {
            max,
            spill_dir,
            head: Vec::new(),
            tail: VecDeque::new(),
            total: 0,
            file: None,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        if self.total <= self.max && self.total + chunk.len() > self.max {
            // First overflow: `head` still holds everything read so far.
            if let Some(dir) = &self.spill_dir {
                self.file = create_output_file(dir, "output")
                    .and_then(|(path, mut file)| {
                        file.write_all(&self.head)?;
                        Ok((path, file))
                    })
                    .map_err(|e| tracing::warn!("cannot save the full output: {e}"))
                    .ok();
            }
        }
        if let Some((_, file)) = &mut self.file {
            let room = SPILL_CAP.saturating_sub(self.total);
            let _ = file.write_all(&chunk[..room.min(chunk.len())]);
        }
        let room = self.max.saturating_sub(self.head.len());
        self.head.extend_from_slice(&chunk[..room.min(chunk.len())]);
        self.tail.extend(chunk);
        let excess = self.tail.len().saturating_sub(self.max);
        self.tail.drain(..excess);
        self.total += chunk.len();
    }

    /// The text for the caller, at most `max` bytes.
    pub fn finish(mut self) -> String {
        let head = String::from_utf8_lossy(&self.head);
        if self.total <= self.max && head.len() <= self.max {
            return head.into_owned();
        }
        tracing::warn!("command output of {} bytes is truncated", self.total);
        let tail = String::from_utf8_lossy(self.tail.make_contiguous());
        let file = self.file.as_ref().map(|(path, _)| path.as_path());
        cut(&head, &tail, self.total, self.max, file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_and_tail_stay_and_the_stream_goes_to_a_file() {
        let dir = std::env::temp_dir().join(format!("hermes-output-{}", std::process::id()));
        let mut capture = OutputCapture::new(1000, Some(dir.clone()));
        let mut all = String::from("FIRST\n");
        all.push_str(&"я".repeat(5000));
        all.push_str("\nLAST");
        // Chunks of 7 bytes cut letters in half.
        for chunk in all.as_bytes().chunks(7) {
            capture.push(chunk);
        }
        let text = capture.finish();
        assert!(text.len() <= 1000, "{}", text.len());
        assert!(text.starts_with("FIRST\n"), "{text}");
        assert!(text.contains("LAST"), "{text}");
        assert!(!text.contains('\u{FFFD}'), "{text}");
        let path = text.rsplit("saved to: ").next().unwrap();
        let path = path.trim_end_matches(']');
        assert_eq!(std::fs::read_to_string(path).unwrap(), all);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn short_output_is_unchanged_and_a_tiny_limit_still_holds() {
        let mut capture = OutputCapture::new(100, None);
        capture.push(b"hello");
        assert_eq!(capture.finish(), "hello");
        assert_eq!(truncate_head_tail(&"x".repeat(200), 50), "x".repeat(50));
    }
}
