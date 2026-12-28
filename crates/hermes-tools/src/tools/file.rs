//! File tools: read, write, patch, and search

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::{tool_schema, JsonSchema, TerminalBackend, ToolError, ToolHandler, ToolSchema};
use hermes_skills::{FileSkillStore, SkillGuard};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

/// A file written into the skills folder meets the content rules of
/// `skill_manage`, or the model could go around them with `write_file`.
fn check_skill_writes(path: &str, content: &str) -> Result<(), ToolError> {
    FileSkillStore::known_dirs()
        .iter()
        .try_for_each(|skills| check_skill_write(skills, path, content))
}

fn check_skill_write(skills: &Path, path: &str, content: &str) -> Result<(), ToolError> {
    let real = |path: &Path| {
        // The file can be new: resolve the deepest folder that exists.
        let resolved = path.ancestors().find_map(|dir| {
            let rest = path.strip_prefix(dir).ok()?;
            Some(std::fs::canonicalize(dir).ok()?.join(rest))
        });
        resolved.unwrap_or_else(|| path.to_path_buf())
    };
    let file = std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path));
    // Both forms: a skill folder can be a link, and a link can point into one.
    if !file.starts_with(skills) && !real(&file).starts_with(real(skills)) {
        return Ok(());
    }
    let skill = hermes_core::types::Skill {
        name: path.to_string(),
        content: content.to_string(),
        category: None,
        description: None,
    };
    SkillGuard::default()
        .validate_content(&skill)
        .map_err(|e| ToolError::ExecutionFailed(e.to_string()))
}

// ---------------------------------------------------------------------------
// Versions of the files the model has seen
// ---------------------------------------------------------------------------

type SeenFiles = HashMap<(String, PathBuf), (SystemTime, u64)>;

/// What `read_file` and our own writes last saw of a file, per chat.
// One entry per file and chat for the life of the process.
static SEEN: LazyLock<Mutex<SeenFiles>> = LazyLock::new(Default::default);

fn seen_key(path: &str) -> (String, PathBuf) {
    let chat = hermes_core::approval_chat::current_approval_chat()
        .map(|chat| chat.session_key)
        .unwrap_or_default();
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    (chat, path)
}

fn file_version(path: &str) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn remember(path: &str, version: Option<(SystemTime, u64)>) {
    if let Some(version) = version {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        seen.insert(seen_key(path), version);
    }
}

/// Refuse to change a file that someone else changed after the model read it.
fn check_unchanged(path: &str) -> Result<(), ToolError> {
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    match (seen.get(&seen_key(path)), file_version(path)) {
        (Some(before), Some(now)) if *before != now => Err(ToolError::ExecutionFailed(format!(
            "'{path}' changed after you last read it. The file is not changed. \
             Call read_file on it again, then repeat the change."
        ))),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// ReadFileHandler
// ---------------------------------------------------------------------------

const DEFAULT_READ_LIMIT: u64 = 2000;
const MAX_LINE_CHARS: usize = 2000;
/// Under the tool result limit, with room for the note about the next offset.
const READ_BUDGET: usize = crate::registry::DEFAULT_MAX_RESULT_SIZE - 200;

/// `content` from line `offset` (1-based) as `number|line`, at most `limit`
/// lines and `READ_BUDGET` bytes, with a note where to go on.
fn number_lines(content: &str, offset: u64, limit: u64) -> String {
    let skip = offset.saturating_sub(1) as usize;
    let mut out = String::new();
    for (index, line) in content.lines().enumerate().skip(skip) {
        let number = index + 1;
        let row = match line.char_indices().nth(MAX_LINE_CHARS) {
            Some((cut, _)) => format!("{number}|{}... [line truncated]\n", &line[..cut]),
            None => format!("{number}|{line}\n"),
        };
        if (index - skip) as u64 >= limit || out.len() + row.len() > READ_BUDGET {
            out.push_str(&format!(
                "[more lines follow: call read_file with offset={number}]"
            ));
            return out;
        }
        out.push_str(&row);
    }
    if out.is_empty() {
        let lines = content.lines().count();
        out = format!("[no lines at offset {offset}: the file has {lines} lines]");
    }
    out
}

/// Tool for reading file contents via the terminal backend.
pub struct ReadFileHandler {
    backend: Arc<dyn TerminalBackend>,
}

impl ReadFileHandler {
    pub fn new(backend: Arc<dyn TerminalBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for ReadFileHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let path = params
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'path' parameter".into()))?;

        crate::guarded_files::check_read_access(Path::new(path))?;

        let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(1);
        let limit = params
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_READ_LIMIT);

        // Taken before the read, so that an edit made during it counts.
        let version = file_version(path);
        // The whole file, and the range is cut here: the backends do not agree
        // on how an offset counts.
        let content = self
            .backend
            .read_file(path, None, None)
            .await
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        remember(path, version);
        Ok(number_lines(&content, offset.max(1), limit))
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "path".into(),
            json!({
                "type": "string",
                "description": "The file path to read"
            }),
        );
        props.insert(
            "offset".into(),
            json!({
                "type": "integer",
                "description": "Line number to start reading from (1-indexed)"
            }),
        );
        props.insert(
            "limit".into(),
            json!({
                "type": "integer",
                "description": "Maximum number of lines to read"
            }),
        );

        tool_schema(
            "read_file",
            "Read a text file. Returns lines as NUMBER|CONTENT, at most 2000 lines per call; use offset and limit for the rest. The NUMBER| prefix is not part of the file.",
            JsonSchema::object(props, vec!["path".into()]),
        )
    }
}

// ---------------------------------------------------------------------------
// WriteFileHandler
// ---------------------------------------------------------------------------

/// Tool for writing content to files via the terminal backend.
pub struct WriteFileHandler {
    backend: Arc<dyn TerminalBackend>,
}

impl WriteFileHandler {
    pub fn new(backend: Arc<dyn TerminalBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for WriteFileHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let path = params
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'path' parameter".into()))?;

        let content = params
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'content' parameter".into()))?;

        crate::guarded_files::check_write_access(Path::new(path), content)?;
        check_skill_writes(path, content)?;
        check_unchanged(path)?;

        self.backend
            .write_file(path, content)
            .await
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        remember(path, file_version(path));

        Ok(format!(
            "Successfully wrote {} bytes to {}",
            content.len(),
            path
        ))
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "path".into(),
            json!({
                "type": "string",
                "description": "The file path to write to"
            }),
        );
        props.insert(
            "content".into(),
            json!({
                "type": "string",
                "description": "The content to write to the file"
            }),
        );

        tool_schema(
            "write_file",
            "Write content to a file. Creates the file and parent directories if they don't exist. Overwrites existing content.",
            JsonSchema::object(props, vec!["path".into(), "content".into()]),
        )
    }
}

// ---------------------------------------------------------------------------
// PatchHandler
// ---------------------------------------------------------------------------

/// Backend trait for file patching operations.
#[async_trait]
pub trait PatchBackend: Send + Sync {
    /// Apply a patch to a file using fuzzy matching.
    async fn patch_file(
        &self,
        path: &str,
        old_string: &str,
        new_string: &str,
        replace_all: bool,
    ) -> Result<String, ToolError>;
}

/// Tool for patching files with fuzzy matching (find-and-replace).
pub struct PatchHandler {
    backend: Arc<dyn PatchBackend>,
}

impl PatchHandler {
    pub fn new(backend: Arc<dyn PatchBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for PatchHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let path = params
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'path' parameter".into()))?;

        let old_string = params
            .get("old_string")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'old_string' parameter".into()))?;

        let new_string = params
            .get("new_string")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let replace_all = params
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        crate::guarded_files::check_write_access(Path::new(path), new_string)?;
        check_skill_writes(path, new_string)?;
        check_unchanged(path)?;

        let result = self
            .backend
            .patch_file(path, old_string, new_string, replace_all)
            .await?;
        remember(path, file_version(path));
        Ok(result)
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "path".into(),
            json!({
                "type": "string",
                "description": "The file path to patch"
            }),
        );
        props.insert(
            "old_string".into(),
            json!({
                "type": "string",
                "description": "The text to find in the file (fuzzy matching supported)"
            }),
        );
        props.insert(
            "new_string".into(),
            json!({
                "type": "string",
                "description": "The replacement text (use empty string to delete)"
            }),
        );
        props.insert("replace_all".into(), json!({
            "type": "boolean",
            "description": "Replace all occurrences instead of requiring a unique match (default: false)",
            "default": false
        }));

        tool_schema(
            "patch",
            "Apply targeted find-and-replace edits to a file using fuzzy matching. Minor whitespace/indentation differences won't break matching.",
            JsonSchema::object(props, vec!["path".into(), "old_string".into()]),
        )
    }
}

// ---------------------------------------------------------------------------
// SearchFilesHandler
// ---------------------------------------------------------------------------

/// Backend trait for file search operations.
#[async_trait]
pub trait SearchBackend: Send + Sync {
    /// Search file contents by regex pattern.
    async fn search_content(
        &self,
        pattern: &str,
        path: &str,
        file_glob: Option<&str>,
        max_results: Option<usize>,
    ) -> Result<String, ToolError>;

    /// Search files by name (glob pattern).
    async fn search_files(&self, pattern: &str, path: &str) -> Result<String, ToolError>;
}

/// Tool for searching files by content or filename.
pub struct SearchFilesHandler {
    backend: Arc<dyn SearchBackend>,
}

impl SearchFilesHandler {
    pub fn new(backend: Arc<dyn SearchBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for SearchFilesHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let pattern = params
            .get("pattern")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'pattern' parameter".into()))?;

        let path = params.get("path").and_then(|v| v.as_str()).unwrap_or(".");

        let target = params
            .get("target")
            .and_then(|v| v.as_str())
            .unwrap_or("content");

        let file_glob = params.get("file_glob").and_then(|v| v.as_str());

        let max_results = params
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);

        match target {
            "content" => {
                self.backend
                    .search_content(pattern, path, file_glob, max_results)
                    .await
            }
            "files" => self.backend.search_files(pattern, path).await,
            other => Err(ToolError::InvalidParams(format!(
                "Unknown target: '{}'. Use 'content' or 'files'.",
                other
            ))),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "pattern".into(),
            json!({
                "type": "string",
                "description": "Regex pattern to search for (content) or glob pattern (files)"
            }),
        );
        props.insert(
            "path".into(),
            json!({
                "type": "string",
                "description": "Directory or file to search in (default: '.')"
            }),
        );
        props.insert("target".into(), json!({
            "type": "string",
            "description": "Search target: 'content' for file contents or 'files' for filenames",
            "enum": ["content", "files"],
            "default": "content"
        }));
        props.insert(
            "file_glob".into(),
            json!({
                "type": "string",
                "description": "Filter files by glob pattern when searching content (e.g. '*.py')"
            }),
        );
        props.insert(
            "limit".into(),
            json!({
                "type": "integer",
                "description": "Maximum number of results to return"
            }),
        );

        tool_schema(
            "search_files",
            "Search file contents or find files by name. Uses ripgrep-backed regex search for content and glob patterns for filenames.",
            JsonSchema::object(props, vec!["pattern".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_core::{AgentError, CommandOutput};

    struct MockBackend;
    #[async_trait]
    impl TerminalBackend for MockBackend {
        async fn execute_command(
            &self,
            _cmd: &str,
            _timeout: Option<u64>,
            _workdir: Option<&str>,
            _bg: bool,
            _pty: bool,
        ) -> Result<CommandOutput, AgentError> {
            Ok(CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        async fn read_file(
            &self,
            path: &str,
            _offset: Option<u64>,
            _limit: Option<u64>,
        ) -> Result<String, AgentError> {
            Ok(format!("contents of {}", path))
        }
        async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
            Ok(())
        }
        async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
            Ok(true)
        }
    }

    #[tokio::test]
    async fn test_read_file_handler() {
        let handler = ReadFileHandler::new(Arc::new(MockBackend));
        let result = handler
            .execute(json!({"path": "/tmp/test.txt"}))
            .await
            .unwrap();
        assert!(result.contains("/tmp/test.txt"));
    }

    #[tokio::test]
    async fn test_write_file_handler() {
        let handler = WriteFileHandler::new(Arc::new(MockBackend));
        let result = handler
            .execute(json!({"path": "/tmp/test.txt", "content": "hello"}))
            .await
            .unwrap();
        assert!(result.contains("Successfully wrote"));
    }

    #[tokio::test]
    async fn test_read_file_schema() {
        let handler = ReadFileHandler::new(Arc::new(MockBackend));
        let schema = handler.schema();
        assert_eq!(schema.name, "read_file");
    }

    #[tokio::test]
    async fn test_write_file_schema() {
        let handler = WriteFileHandler::new(Arc::new(MockBackend));
        let schema = handler.schema();
        assert_eq!(schema.name, "write_file");
    }

    fn local_read() -> ReadFileHandler {
        ReadFileHandler::new(Arc::new(hermes_environments::LocalBackend::default()))
    }

    fn local_patch() -> PatchHandler {
        PatchHandler::new(Arc::new(crate::backends::file::LocalPatchBackend::new()))
    }

    #[tokio::test]
    async fn read_file_numbers_lines_from_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.txt");
        std::fs::write(&path, "alpha\nbeta\ngamma\n\n").unwrap();
        let path = path.to_str().unwrap();

        let all = local_read()
            .execute(json!({"path": path, "offset": 1}))
            .await
            .unwrap();
        assert_eq!(all, "1|alpha\n2|beta\n3|gamma\n4|\n");

        let one = local_read()
            .execute(json!({"path": path, "offset": 2, "limit": 1}))
            .await
            .unwrap();
        assert!(one.starts_with("2|beta\n"), "{one}");
        assert!(one.contains("offset=3"), "{one}");
        assert!(!one.contains("gamma"), "{one}");
    }

    #[tokio::test]
    async fn read_file_stops_at_a_default_limit_and_a_size_budget() {
        let dir = tempfile::tempdir().unwrap();
        let many = dir.path().join("many.txt");
        std::fs::write(&many, "x\n".repeat(2500)).unwrap();
        let wide = dir.path().join("wide.txt");
        std::fs::write(&wide, format!("{}\n", "я".repeat(2500)).repeat(100)).unwrap();

        let read = local_read();
        let many = read.execute(json!({"path": many.to_str()})).await.unwrap();
        assert!(many.contains("\n2000|x\n"), "{}", &many[many.len() - 200..]);
        assert!(!many.contains("2001|"));
        assert!(many.contains("offset=2001"));

        let wide = read.execute(json!({"path": wide.to_str()})).await.unwrap();
        assert!(wide.len() <= crate::registry::DEFAULT_MAX_RESULT_SIZE);
        assert!(wide.contains("line truncated"));
        assert!(wide.contains("offset="));
    }

    #[tokio::test]
    async fn patch_refuses_a_protected_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, "KEY=old\n").unwrap();

        let result = local_patch()
            .execute(json!({"path": path.to_str(), "old_string": "old", "new_string": "new"}))
            .await;

        let error = result.expect_err("patched a protected file").to_string();
        assert!(error.contains("protected"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "KEY=old\n");
    }

    #[test]
    fn a_skill_folder_takes_only_what_the_skill_guard_allows() {
        let dir = tempfile::tempdir().unwrap();
        let skills = dir.path().join("skills");
        std::fs::create_dir(&skills).unwrap();
        let bad = "# x\nrm -rf /";
        let inside = skills.join("new-skill/SKILL.md");
        let refused = |path: &Path| check_skill_write(&skills, path.to_str().unwrap(), bad);

        let error = refused(&inside).unwrap_err().to_string();
        assert!(error.contains("Blocked content"), "{error}");
        // Through a link to the skills folder.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&skills, &link).unwrap();
        assert!(refused(&link.join("s.md")).is_err());
        // Other folders are not skills.
        refused(&dir.path().join("notes.md")).unwrap();
        check_skill_write(&skills, inside.to_str().unwrap(), "plain words").unwrap();
    }

    #[tokio::test]
    async fn a_file_changed_after_the_read_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.txt");
        std::fs::write(&path, "alpha\nbeta\n").unwrap();
        let name = path.to_str().unwrap();
        let write = WriteFileHandler::new(Arc::new(hermes_environments::LocalBackend::default()));
        let patch = json!({"path": name, "old_string": "beta", "new_string": "BETA"});
        let overwrite = json!({"path": name, "content": "mine\n"});

        local_read().execute(json!({"path": name})).await.unwrap();
        // The user edits the file in an editor.
        std::fs::write(&path, "alpha\nbeta\nedited by hand\n").unwrap();

        for result in [
            local_patch().execute(patch.clone()).await,
            write.execute(overwrite.clone()).await,
        ] {
            let error = result
                .expect_err("overwrote an edit it has not seen")
                .to_string();
            assert!(error.contains("read_file"), "{error}");
        }
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .ends_with("edited by hand\n"));

        // After a new read the change goes in, and our own changes do not count.
        local_read().execute(json!({"path": name})).await.unwrap();
        local_patch().execute(patch).await.unwrap();
        local_patch()
            .execute(json!({"path": name, "old_string": "alpha", "new_string": "ALPHA"}))
            .await
            .unwrap();
        write.execute(overwrite).await.unwrap();
    }
}
