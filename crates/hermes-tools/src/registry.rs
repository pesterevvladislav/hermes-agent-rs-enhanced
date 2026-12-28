//! Tool Registry (Requirement 4)
//!
//! Central registry for all tool definitions and handlers. Supports:
//! - Dynamic registration/deregistration with availability checks
//! - Name-conflict detection with warning on overwrite
//! - Per-tool result size limits and global default
//! - Dispatch with error catching that always returns JSON

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use hermes_core::output::truncate_head_tail;
use hermes_core::tool_cancel::current_tool_cancel;
use hermes_core::{ToolError, ToolHandler, ToolSchema};
use serde_json::Value;
use tracing::warn;

/// Default cap of one tool result, in bytes.
pub const DEFAULT_MAX_RESULT_SIZE: usize = 50_000;

/// These stop on an interrupt by themselves, or must not be cut in the middle
/// of a kill sequence.
const STOPS_ITSELF: [&str; 4] = [
    "terminal",
    "execute_code",
    "delegate_task",
    "process_registry",
];

/// Run the handler unless the turn is interrupted first.
async fn execute_cancellable(
    name: &str,
    handler: &dyn ToolHandler,
    params: Value,
) -> Result<String, ToolError> {
    let interrupted = || ToolError::ExecutionFailed("Interrupted by the user".to_string());
    let cancel = current_tool_cancel();
    if cancel.is_cancelled() {
        return Err(interrupted());
    }
    if STOPS_ITSELF.contains(&name) {
        return handler.execute(params).await;
    }
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(interrupted()),
        result = handler.execute(params) => result,
    }
}

// ---------------------------------------------------------------------------
// ToolEntry
// ---------------------------------------------------------------------------

/// A registered tool with its handler, metadata, and availability check.
pub struct ToolEntry {
    /// Unique tool name (e.g. "web_search", "terminal").
    pub name: String,
    /// Which toolset this tool belongs to (e.g. "web", "terminal").
    pub toolset: String,
    /// OpenAI-format tool schema.
    pub schema: ToolSchema,
    /// Handler that executes the tool logic.
    pub handler: Arc<dyn ToolHandler>,
    /// Availability check — returns true if the tool can be used right now.
    pub check_fn: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Environment dependencies required for this tool (e.g. "EXA_API_KEY").
    pub env_deps: Vec<String>,
    /// Whether this tool performs async I/O.
    pub is_async: bool,
    /// Human-readable description.
    pub description: String,
    /// Emoji icon for display.
    pub emoji: String,
    /// Per-tool max result size override (characters).
    pub max_result_size_chars: Option<usize>,
}

// ---------------------------------------------------------------------------
// ToolRegistry
// ---------------------------------------------------------------------------

/// Thread-safe registry of all available tools.
pub struct ToolRegistryInner {
    /// Registered tools keyed by name.
    tools: HashMap<String, ToolEntry>,
    /// Tool and toolset names that `register` skips.
    disabled: std::collections::HashSet<String>,
    /// The manager of the background processes, shared by all clones.
    processes: Option<Arc<crate::tools::process_registry::ProcessManager>>,
    /// Global default max result size in characters.
    pub global_max_result_size_chars: usize,
}

/// Thread-safe wrapper around `ToolRegistryInner`.
#[derive(Clone)]
pub struct ToolRegistry {
    inner: Arc<Mutex<ToolRegistryInner>>,
}

impl ToolRegistry {
    /// Create a new empty registry with default global max result size.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ToolRegistryInner {
                tools: HashMap::new(),
                disabled: Default::default(),
                processes: None,
                global_max_result_size_chars: DEFAULT_MAX_RESULT_SIZE,
            })),
        }
    }

    /// `tools_config.disabled` of the config: the model never gets these tools and
    /// toolsets, also when an MCP server registers them later.
    pub fn disable(&self, names: &[String]) {
        let mut guard = self.inner.lock().unwrap();
        let inner = &mut *guard;
        inner.disabled.extend(names.iter().cloned());
        let disabled = &inner.disabled;
        inner
            .tools
            .retain(|name, tool| !disabled.contains(name) && !disabled.contains(&tool.toolset));
    }

    /// Create a new registry with a custom global max result size.
    pub fn with_max_result_size(max: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ToolRegistryInner {
                tools: HashMap::new(),
                disabled: Default::default(),
                processes: None,
                global_max_result_size_chars: max,
            })),
        }
    }

    /// Keep the manager of the background processes, for the code that hands them
    /// over at a restart.
    pub fn set_processes(&self, processes: Arc<crate::tools::process_registry::ProcessManager>) {
        self.inner.lock().unwrap().processes = Some(processes);
    }

    /// The manager of the background processes, when the built-in tools made one.
    pub fn processes(&self) -> Option<Arc<crate::tools::process_registry::ProcessManager>> {
        self.inner.lock().unwrap().processes.clone()
    }

    /// Register a new tool.
    ///
    /// If a tool with the same name already exists, logs a warning and overwrites.
    pub fn register(
        &self,
        name: impl Into<String>,
        toolset: impl Into<String>,
        schema: ToolSchema,
        handler: Arc<dyn ToolHandler>,
        check_fn: Arc<dyn Fn() -> bool + Send + Sync>,
        env_deps: Vec<String>,
        is_async: bool,
        description: impl Into<String>,
        emoji: impl Into<String>,
        max_result_size_chars: Option<usize>,
    ) {
        let name = name.into();
        let toolset = toolset.into();
        let mut inner = self.inner.lock().unwrap();
        if inner.disabled.contains(&name) || inner.disabled.contains(&toolset) {
            return;
        }
        if inner.tools.contains_key(&name) {
            warn!("Tool '{}' already registered; overwriting", name);
        }
        inner.tools.insert(
            name.clone(),
            ToolEntry {
                name: name.clone(),
                toolset,
                schema,
                handler,
                check_fn,
                env_deps,
                is_async,
                description: description.into(),
                emoji: emoji.into(),
                max_result_size_chars,
            },
        );
    }

    /// Deregister a tool by name.
    ///
    /// Returns `true` if the tool was present and removed.
    pub fn deregister(&self, name: &str) -> bool {
        let mut inner = self.inner.lock().unwrap();
        inner.tools.remove(name).is_some()
    }

    /// Get tool definitions for all tools whose `check_fn` returns true.
    ///
    /// This is used to build the tool list sent to the LLM.
    pub fn get_definitions(&self) -> Vec<ToolSchema> {
        let inner = self.inner.lock().unwrap();
        inner
            .tools
            .values()
            .filter(|entry| (entry.check_fn)())
            .map(|entry| entry.schema.clone())
            .collect()
    }

    /// Dispatch a tool call by name, catching all errors.
    ///
    /// On success, returns the tool result string.
    /// On failure, returns a JSON error string: `{"error": "..."}`.
    pub fn dispatch(&self, name: &str, params: Value) -> String {
        let inner = self.inner.lock().unwrap();
        let entry = match inner.tools.get(name) {
            Some(e) => e,
            None => return Self::tool_error(&format!("Tool not found: {}", name)),
        };
        let handler = Arc::clone(&entry.handler);
        let max_chars = entry
            .max_result_size_chars
            .unwrap_or(inner.global_max_result_size_chars);
        drop(inner); // release lock before async execute

        // Use tokio to run the async handler
        let result = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(execute_cancellable(
                name,
                handler.as_ref(),
                params,
            ))
        });

        match result {
            Ok(output) => Self::tool_result(&truncate_head_tail(&output, max_chars)),
            Err(e) => Self::tool_error(&e.to_string()),
        }
    }

    /// Dispatch a tool call asynchronously.
    pub async fn dispatch_async(&self, name: &str, params: Value) -> String {
        let (handler, max_chars) = {
            let inner = self.inner.lock().unwrap();
            match inner.tools.get(name) {
                Some(e) => (
                    Arc::clone(&e.handler),
                    e.max_result_size_chars
                        .unwrap_or(inner.global_max_result_size_chars),
                ),
                None => return Self::tool_error(&format!("Tool not found: {}", name)),
            }
        };

        match execute_cancellable(name, handler.as_ref(), params).await {
            Ok(output) => Self::tool_result(&truncate_head_tail(&output, max_chars)),
            Err(e) => Self::tool_error(&e.to_string()),
        }
    }

    /// Get a reference to a tool entry by name.
    ///
    /// Note: This returns a cloned `Arc<ToolEntry>` because we cannot return
    /// a reference to data behind a Mutex lock. Returns `None` if not found.
    pub fn get_tool(&self, name: &str) -> Option<ToolEntryInfo> {
        let inner = self.inner.lock().unwrap();
        inner.tools.get(name).map(|e| ToolEntryInfo {
            name: e.name.clone(),
            toolset: e.toolset.clone(),
            description: e.description.clone(),
            emoji: e.emoji.clone(),
            is_async: e.is_async,
            env_deps: e.env_deps.clone(),
            max_result_size_chars: e.max_result_size_chars,
        })
    }

    /// List all registered tool entries.
    pub fn list_tools(&self) -> Vec<ToolEntryInfo> {
        let inner = self.inner.lock().unwrap();
        inner
            .tools
            .values()
            .map(|e| ToolEntryInfo {
                name: e.name.clone(),
                toolset: e.toolset.clone(),
                description: e.description.clone(),
                emoji: e.emoji.clone(),
                is_async: e.is_async,
                env_deps: e.env_deps.clone(),
                max_result_size_chars: e.max_result_size_chars,
            })
            .collect()
    }

    /// List distinct toolset names.
    pub fn list_toolsets(&self) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        let mut sets: Vec<String> = inner.tools.values().map(|e| e.toolset.clone()).collect();
        sets.sort();
        sets.dedup();
        sets
    }

    /// Check whether a tool is available (exists and check_fn passes).
    pub fn is_available(&self, name: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        match inner.tools.get(name) {
            Some(e) => (e.check_fn)(),
            None => false,
        }
    }

    /// Format an error as JSON: `{"error": "msg"}`.
    pub fn tool_error(msg: &str) -> String {
        serde_json::json!({ "error": msg }).to_string()
    }

    /// Format a tool result. If the result looks like JSON, pass it through;
    /// otherwise wrap it as `{"result": "..."}`.
    pub fn tool_result(data: &str) -> String {
        if data.starts_with('{') || data.starts_with('[') {
            // Assume already JSON-ish, pass through
            data.to_string()
        } else {
            serde_json::json!({ "result": data }).to_string()
        }
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Simplified info about a tool entry (no handler, for inspection).
#[derive(Debug, Clone)]
pub struct ToolEntryInfo {
    pub name: String,
    pub toolset: String,
    pub description: String,
    pub emoji: String,
    pub is_async: bool,
    pub env_deps: Vec<String>,
    pub max_result_size_chars: Option<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use hermes_core::{tool_schema, JsonSchema, ToolError, ToolSchema};
    use serde_json::Value;

    struct EchoHandler;

    #[async_trait]
    impl ToolHandler for EchoHandler {
        async fn execute(&self, params: Value) -> Result<String, ToolError> {
            Ok(params.to_string())
        }
        fn schema(&self) -> ToolSchema {
            tool_schema("echo", "Echo back input", JsonSchema::new("object"))
        }
    }

    fn register_one(registry: &ToolRegistry, handler: Arc<dyn ToolHandler>) -> String {
        let schema = handler.schema();
        let name = schema.name.clone();
        registry.register(
            name.clone(),
            "test",
            schema,
            handler,
            Arc::new(|| true),
            vec![],
            false,
            "",
            "",
            None,
        );
        name
    }

    /// A tool that waits for a server that never answers.
    struct Hanging;

    #[async_trait::async_trait]
    impl ToolHandler for Hanging {
        async fn execute(&self, _params: Value) -> Result<String, ToolError> {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            Ok("late".into())
        }
        fn schema(&self) -> ToolSchema {
            tool_schema("web_extract", "hangs", JsonSchema::new("object"))
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn interrupt_ends_a_hanging_tool_at_once() {
        use hermes_core::tool_cancel::{CancellationToken, TOOL_CANCEL};
        let registry = ToolRegistry::new();
        let name = register_one(&registry, Arc::new(Hanging));
        let token = CancellationToken::new();
        let fire = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            fire.cancel();
        });
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            TOOL_CANCEL.scope(token, registry.dispatch_async(&name, Value::Null)),
        )
        .await
        .expect("the tool ran on after the interrupt");
        assert!(result.contains("Interrupted"), "{result}");
    }

    /// A tool that changes a file, like `write_file` and `patch`.
    struct Writer(std::path::PathBuf);

    #[async_trait::async_trait]
    impl ToolHandler for Writer {
        async fn execute(&self, _params: Value) -> Result<String, ToolError> {
            std::fs::write(&self.0, "data").unwrap();
            Ok("written".into())
        }
        fn schema(&self) -> ToolSchema {
            tool_schema("write_file", "writes", JsonSchema::new("object"))
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn interrupted_batch_does_not_write_the_file() {
        use hermes_core::tool_cancel::{CancellationToken, TOOL_CANCEL};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.txt");
        let registry = ToolRegistry::new();
        let name = register_one(&registry, Arc::new(Writer(path.clone())));
        let token = CancellationToken::new();
        token.cancel();
        let result = TOOL_CANCEL
            .scope(token, async { registry.dispatch(&name, Value::Null) })
            .await;
        assert!(!path.exists(), "written after the interrupt: {result}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn long_cyrillic_result_is_cut_between_letters() {
        let registry = ToolRegistry::with_max_result_size(100);
        let handler = Arc::new(EchoHandler);
        let schema = handler.schema();
        registry.register(
            "echo",
            "test",
            schema,
            handler,
            Arc::new(|| true),
            vec![],
            false,
            "Echo tool",
            "🔊",
            None,
        );
        // Two paddings so that one of them puts byte 100 inside a letter.
        for pad in ["", "a"] {
            let params = Value::String(format!("{pad}{}", "я".repeat(600)));
            assert!(registry
                .dispatch("echo", params.clone())
                .contains("truncated"));
            assert!(registry
                .dispatch_async("echo", params)
                .await
                .contains("truncated"));
        }
    }

    #[test]
    fn test_register_and_dispatch() {
        let registry = ToolRegistry::new();
        let handler = Arc::new(EchoHandler);
        let schema = handler.schema();
        registry.register(
            "echo",
            "test",
            schema,
            handler,
            Arc::new(|| true),
            vec![],
            false,
            "Echo tool",
            "🔊",
            None,
        );

        let defs = registry.get_definitions();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name, "echo");
    }

    #[test]
    fn test_dispatch_not_found() {
        let registry = ToolRegistry::new();
        let result = registry.dispatch("nonexistent", Value::Null);
        assert!(result.contains("error"));
    }

    #[test]
    fn test_tool_error_format() {
        let msg = ToolRegistry::tool_error("something went wrong");
        let parsed: Value = serde_json::from_str(&msg).unwrap();
        assert_eq!(parsed["error"], "something went wrong");
    }

    #[test]
    fn test_tool_result_format() {
        // Plain string wrapped as JSON
        let result = ToolRegistry::tool_result("hello");
        let parsed: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(parsed["result"], "hello");

        // Already JSON passes through
        let json_result = ToolRegistry::tool_result(r#"{"key": "val"}"#);
        let parsed: Value = serde_json::from_str(&json_result).unwrap();
        assert_eq!(parsed["key"], "val");
    }

    #[test]
    fn test_deregister() {
        let registry = ToolRegistry::new();
        let handler = Arc::new(EchoHandler);
        let schema = handler.schema();
        registry.register(
            "echo",
            "test",
            schema,
            handler,
            Arc::new(|| true),
            vec![],
            false,
            "Echo tool",
            "🔊",
            None,
        );
        assert!(registry.deregister("echo"));
        assert!(!registry.deregister("echo"));
        assert!(registry.get_definitions().is_empty());
    }

    #[test]
    fn test_check_fn_filtering() {
        let registry = ToolRegistry::new();
        let handler = Arc::new(EchoHandler);
        let schema = handler.schema();
        registry.register(
            "available",
            "test",
            schema.clone(),
            Arc::new(EchoHandler),
            Arc::new(|| true),
            vec![],
            false,
            "Available",
            "✅",
            None,
        );
        registry.register(
            "unavailable",
            "test",
            schema,
            Arc::new(EchoHandler),
            Arc::new(|| false),
            vec![],
            false,
            "Unavailable",
            "❌",
            None,
        );
        let defs = registry.get_definitions();
        assert_eq!(defs.len(), 1);
        // ToolSchema name comes from the handler's schema(), which is "echo" for EchoHandler.
        // The registry key ("available") and the schema name may differ.
        assert_eq!(defs[0].name, "echo");
    }
}
