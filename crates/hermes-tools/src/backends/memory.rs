//! Real memory backend: read/write MEMORY.md and USER.md in ~/.hermes/

use async_trait::async_trait;
use serde_json::json;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::tools::memory::MemoryBackend;
use hermes_core::ToolError;

const ENTRY_DELIMITER: &str = "\n§\n";
const MEMORY_CHAR_LIMIT: usize = 2200;
const USER_CHAR_LIMIT: usize = 1375;

static MEMORY_LIMIT: AtomicUsize = AtomicUsize::new(MEMORY_CHAR_LIMIT);
static USER_LIMIT: AtomicUsize = AtomicUsize::new(USER_CHAR_LIMIT);

/// `memory.*` of config.yaml: the character limits of the two stores; `0` turns one off.
pub fn set_char_limits(memory: usize, user: usize) {
    MEMORY_LIMIT.store(memory, Ordering::Relaxed);
    USER_LIMIT.store(user, Ordering::Relaxed);
}

/// Character limit of the store `target` (`memory` or `user`); `0` is turned off.
pub fn char_limit(target: &str) -> usize {
    let limit = if target == "user" {
        &USER_LIMIT
    } else {
        &MEMORY_LIMIT
    };
    limit.load(Ordering::Relaxed)
}

/// Real memory backend that stores entries in `<hermes home>/memories/MEMORY.md` and USER.md.
pub struct FileMemoryBackend {
    hermes_dir: std::path::PathBuf,
}

impl FileMemoryBackend {
    pub fn new() -> Self {
        Self {
            hermes_dir: hermes_config::hermes_home().join("memories"),
        }
    }

    pub fn with_dir(dir: std::path::PathBuf) -> Self {
        Self { hermes_dir: dir }
    }

    fn path_for(&self, target: &str) -> Result<std::path::PathBuf, ToolError> {
        match target {
            "memory" => Ok(self.hermes_dir.join("MEMORY.md")),
            "user" => Ok(self.hermes_dir.join("USER.md")),
            _ => Err(ToolError::InvalidParams(format!(
                "Invalid target '{}'. Use 'memory' or 'user'.",
                target
            ))),
        }
    }

    async fn ensure_dir(&self) -> Result<(), ToolError> {
        tokio::fs::create_dir_all(&self.hermes_dir)
            .await
            .map_err(|e| {
                ToolError::ExecutionFailed(format!("Failed to create ~/.hermes/memories: {}", e))
            })
    }

    async fn read_file(&self, path: &std::path::Path) -> Result<String, ToolError> {
        match tokio::fs::read_to_string(path).await {
            Ok(content) => Ok(content),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(ToolError::ExecutionFailed(format!(
                "Failed to read '{}': {}",
                path.display(),
                e
            ))),
        }
    }

    async fn write_file(&self, path: &std::path::Path, content: &str) -> Result<(), ToolError> {
        self.ensure_dir().await?;
        tokio::fs::write(path, content).await.map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to write '{}': {}", path.display(), e))
        })
    }

    /// Exclusive lock of one store for a read-modify-write: a second writer, also in
    /// another process, waits. Dropping the file releases it.
    async fn lock(&self, path: &std::path::Path) -> Result<std::fs::File, ToolError> {
        self.ensure_dir().await?;
        let lock_path = path.with_extension("md.lock");
        let failed = |e: String| ToolError::ExecutionFailed(format!("Failed to lock memory: {e}"));
        tokio::task::spawn_blocking(move || {
            let file = std::fs::File::options()
                .create(true)
                .append(true)
                .open(lock_path)?;
            file.lock()?;
            Ok::<_, std::io::Error>(file)
        })
        .await
        .map_err(|e| failed(e.to_string()))?
        .map_err(|e| failed(e.to_string()))
    }

    /// The refusal of a write that does not fit: what happened and both ways out.
    fn over_limit(target: &str, total: usize, limit: usize) -> ToolError {
        let key = if target == "user" {
            "user_char_limit"
        } else {
            "memory_char_limit"
        };
        ToolError::ExecutionFailed(format!(
            "NOT saved: the {target} store would hold {total}/{limit} chars. Remove or shorten \
             entries with this tool, or raise memory.{key} in config.yaml."
        ))
    }

    fn parse_entries(content: &str) -> Vec<String> {
        if content.trim().is_empty() {
            return Vec::new();
        }
        content
            .split(ENTRY_DELIMITER)
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(ToString::to_string)
            .collect()
    }

    fn format_entries(entries: &[String]) -> String {
        entries.join(ENTRY_DELIMITER)
    }

    fn preview(text: &str) -> String {
        if text.chars().count() <= 80 {
            text.to_string()
        } else {
            let head: String = text.chars().take(80).collect();
            format!("{head}...")
        }
    }

    fn success_response(target: &str, entries: &[String], message: &str) -> String {
        let limit = char_limit(target);
        let current = entries.join(ENTRY_DELIMITER).chars().count();
        let pct = current
            .checked_mul(100)
            .and_then(|v| v.checked_div(limit))
            .unwrap_or(0)
            .min(100);
        json!({
            "success": true,
            "target": target,
            "message": message,
            "entries": entries,
            "entry_count": entries.len(),
            "usage": format!("{pct}% - {current}/{limit} chars")
        })
        .to_string()
    }

    fn check_enabled(target: &str) -> Result<(), ToolError> {
        if char_limit(target) == 0 {
            return Err(ToolError::ExecutionFailed(format!(
                "The '{target}' memory store is turned off in config.yaml (memory.*)."
            )));
        }
        Ok(())
    }
}

impl Default for FileMemoryBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl MemoryBackend for FileMemoryBackend {
    async fn add(&self, target: &str, content: &str) -> Result<String, ToolError> {
        let path = self.path_for(target)?;
        Self::check_enabled(target)?;
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err(ToolError::InvalidParams(
                "Content cannot be empty for action='add'.".to_string(),
            ));
        }

        let _lock = self.lock(&path).await?;
        let content = self.read_file(&path).await?;
        let mut entries = Self::parse_entries(&content);

        if entries.iter().any(|e| e == trimmed) {
            return Ok(Self::success_response(
                target,
                &entries,
                "Entry already exists (no duplicate added).",
            ));
        }

        let mut new_entries = entries.clone();
        new_entries.push(trimmed.to_string());
        let new_total = new_entries.join(ENTRY_DELIMITER).chars().count();
        let limit = char_limit(target);
        if new_total > limit {
            return Err(Self::over_limit(target, new_total, limit));
        }

        // Append to the text as it is: the file can be a link to a file kept by hand.
        let updated = if entries.is_empty() {
            trimmed.to_string()
        } else {
            let body = content.trim_end_matches('\n');
            let end = &content[body.len()..];
            format!("{body}{ENTRY_DELIMITER}{trimmed}{end}")
        };
        entries = new_entries;
        self.write_file(&path, &updated).await?;
        Ok(Self::success_response(target, &entries, "Entry added."))
    }

    async fn replace(
        &self,
        target: &str,
        old_text: &str,
        new_content: &str,
    ) -> Result<String, ToolError> {
        let path = self.path_for(target)?;
        let old_text = old_text.trim();
        let new_content = new_content.trim();
        if old_text.is_empty() {
            return Err(ToolError::InvalidParams(
                "old_text cannot be empty for action='replace'.".to_string(),
            ));
        }
        if new_content.is_empty() {
            return Err(ToolError::InvalidParams(
                "content cannot be empty for action='replace'.".to_string(),
            ));
        }

        let _lock = self.lock(&path).await?;
        let content = self.read_file(&path).await?;
        let mut entries = Self::parse_entries(&content);

        let matches: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| {
                if e.contains(old_text) {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect();

        if matches.is_empty() {
            return Err(ToolError::ExecutionFailed(format!(
                "No entry matched '{}'.",
                old_text
            )));
        }

        if matches.len() > 1 {
            let distinct: HashSet<String> = matches.iter().map(|i| entries[*i].clone()).collect();
            if distinct.len() > 1 {
                let previews: Vec<String> = matches
                    .iter()
                    .map(|i| Self::preview(&entries[*i]))
                    .collect();
                return Err(ToolError::ExecutionFailed(format!(
                    "Multiple entries matched '{}'. Be more specific. Matches: {}",
                    old_text,
                    previews.join(" | ")
                )));
            }
        }

        let idx = matches[0];
        let mut candidate = entries.clone();
        candidate[idx] = new_content.to_string();
        let new_total = candidate.join(ENTRY_DELIMITER).chars().count();
        Self::check_enabled(target)?;
        let limit = char_limit(target);
        // A store over its limit must still accept the edit that makes it smaller.
        if new_total > limit && new_total > entries.join(ENTRY_DELIMITER).chars().count() {
            return Err(Self::over_limit(target, new_total, limit));
        }
        entries = candidate;
        self.write_file(&path, &Self::format_entries(&entries))
            .await?;
        Ok(Self::success_response(target, &entries, "Entry replaced."))
    }

    async fn remove(&self, target: &str, old_text: &str) -> Result<String, ToolError> {
        let path = self.path_for(target)?;
        let old_text = old_text.trim();
        if old_text.is_empty() {
            return Err(ToolError::InvalidParams(
                "old_text cannot be empty for action='remove'.".to_string(),
            ));
        }

        let _lock = self.lock(&path).await?;
        let content = self.read_file(&path).await?;
        let mut entries = Self::parse_entries(&content);
        let matches: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| {
                if e.contains(old_text) {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect();

        if matches.is_empty() {
            return Err(ToolError::ExecutionFailed(format!(
                "No entry matched '{}'.",
                old_text
            )));
        }

        if matches.len() > 1 {
            let distinct: HashSet<String> = matches.iter().map(|i| entries[*i].clone()).collect();
            if distinct.len() > 1 {
                let previews: Vec<String> = matches
                    .iter()
                    .map(|i| Self::preview(&entries[*i]))
                    .collect();
                return Err(ToolError::ExecutionFailed(format!(
                    "Multiple entries matched '{}'. Be more specific. Matches: {}",
                    old_text,
                    previews.join(" | ")
                )));
            }
        }

        let idx = matches[0];
        entries.remove(idx);
        self.write_file(&path, &Self::format_entries(&entries))
            .await?;

        Ok(Self::success_response(target, &entries, "Entry removed."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_config::managed_gateway::test_lock;

    /// Point `HERMES_HOME` at `home` and restore the old value on drop.
    struct HomeScope {
        previous: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl HomeScope {
        fn set(home: &std::path::Path) -> Self {
            let lock = test_lock::lock();
            let previous = std::env::var_os("HERMES_HOME");
            std::env::set_var("HERMES_HOME", home);
            Self {
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for HomeScope {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("HERMES_HOME", value),
                None => std::env::remove_var("HERMES_HOME"),
            }
        }
    }

    #[test]
    fn new_stores_memories_in_hermes_home_env() {
        // The memory tool must write into the hermes-rs home, not into ~/.hermes.
        let tmp = tempfile::tempdir().unwrap();
        let _scope = HomeScope::set(tmp.path());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let backend = FileMemoryBackend::new();
        runtime
            .block_on(backend.add("memory", "hermes-rs home memory entry"))
            .unwrap();

        let stored = std::fs::read_to_string(tmp.path().join("memories").join("MEMORY.md"))
            .expect("MEMORY.md is written under HERMES_HOME/memories");
        assert!(stored.contains("hermes-rs home memory entry"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_writers_keep_every_entry() {
        let tmp = tempfile::tempdir().unwrap();
        // Two backends, as two processes have: nothing in memory is shared.
        let writer = |name: &'static str| {
            let backend = FileMemoryBackend::with_dir(tmp.path().to_path_buf());
            tokio::spawn(async move {
                for i in 0..50 {
                    backend.add("memory", &format!("{name}{i}")).await.unwrap();
                }
            })
        };
        let (a, b) = (writer("a"), writer("b"));
        a.await.unwrap();
        b.await.unwrap();

        let stored = std::fs::read_to_string(tmp.path().join("MEMORY.md")).unwrap();
        assert_eq!(FileMemoryBackend::parse_entries(&stored).len(), 100);
    }

    /// A store whose MEMORY.md is a link to a file kept by hand.
    #[cfg(unix)]
    fn linked_store(content: &str) -> (tempfile::TempDir, std::path::PathBuf, FileMemoryBackend) {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared.md");
        std::fs::write(&shared, content).unwrap();
        std::os::unix::fs::symlink(&shared, tmp.path().join("MEMORY.md")).unwrap();
        let backend = FileMemoryBackend::with_dir(tmp.path().to_path_buf());
        (tmp, shared, backend)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn add_keeps_a_linked_file_as_it_is() {
        let before = "one\n§\n    indented code\n§\nlast\n";
        let (tmp, shared, backend) = linked_store(before);

        backend.add("memory", "a new lesson").await.unwrap();

        assert!(tmp.path().join("MEMORY.md").is_symlink());
        assert_eq!(
            std::fs::read_to_string(shared).unwrap(),
            "one\n§\n    indented code\n§\nlast\n§\na new lesson\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_over_the_limit_is_refused_with_the_way_out() {
        let before = "old lesson ".repeat(300);
        let (_tmp, shared, backend) = linked_store(&before);

        let error = backend
            .add("memory", "a new lesson")
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains("NOT saved"), "{error}");
        assert!(error.contains("memory.memory_char_limit"), "{error}");
        assert_eq!(std::fs::read_to_string(shared).unwrap(), before);
    }

    #[tokio::test]
    async fn replace_may_shrink_a_store_over_its_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let before = format!("big {}\n§\nother {}", "x".repeat(2500), "y".repeat(2400));
        std::fs::write(tmp.path().join("MEMORY.md"), before).unwrap();
        let backend = FileMemoryBackend::with_dir(tmp.path().to_path_buf());

        let shrunk = backend.replace("memory", "big ", "small").await;

        assert!(shrunk.is_ok(), "{shrunk:?}");
    }
}
