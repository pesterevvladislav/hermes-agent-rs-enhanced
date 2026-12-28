//! Todo management tool

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

use std::sync::Arc;

use tokio::sync::broadcast;

// ---------------------------------------------------------------------------
// Todo events
// ---------------------------------------------------------------------------

/// One todo as a live UI panel sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoSnapshotItem {
    pub id: String,
    pub text: String,
    pub status: String,
    pub parent: Option<String>,
}

/// The whole todo list at one moment, with header counters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TodoSnapshot {
    pub items: Vec<TodoSnapshotItem>,
    pub done: usize,
    pub total: usize,
}

impl TodoSnapshot {
    pub fn from_items(items: Vec<TodoSnapshotItem>) -> Self {
        let done = items.iter().filter(|i| i.status == "completed").count();
        Self {
            total: items.len(),
            done,
            items,
        }
    }
}

// ---------------------------------------------------------------------------
// TodoBackend trait
// ---------------------------------------------------------------------------

/// Backend for todo/task list management.
#[async_trait]
pub trait TodoBackend: Send + Sync {
    /// Create a new todo item.
    async fn create(
        &self,
        title: &str,
        description: Option<&str>,
        priority: Option<&str>,
        parent: Option<&str>,
    ) -> Result<String, ToolError>;
    /// Update a todo item.
    async fn update(
        &self,
        id: &str,
        title: Option<&str>,
        description: Option<&str>,
        status: Option<&str>,
        priority: Option<&str>,
        parent: Option<&str>,
    ) -> Result<String, ToolError>;
    /// Delete a todo and its children.
    async fn delete(&self, _id: &str) -> Result<String, ToolError> {
        Err(ToolError::InvalidParams("delete is not supported".into()))
    }
    /// Move a todo to a 0-based position in the list.
    async fn move_to(&self, _id: &str, _position: usize) -> Result<String, ToolError> {
        Err(ToolError::InvalidParams("move is not supported".into()))
    }
    /// List all todo items.
    async fn list(&self, status: Option<&str>) -> Result<String, ToolError>;
    /// Snapshot of the whole list for live UI panels.
    async fn snapshot(&self) -> Result<Vec<TodoSnapshotItem>, ToolError>;
}

// ---------------------------------------------------------------------------
// TodoHandler
// ---------------------------------------------------------------------------

/// Tool for managing a task/todo list.
pub struct TodoHandler {
    backend: Arc<dyn TodoBackend>,
    events: broadcast::Sender<TodoSnapshot>,
}

/// Process-wide todo event bus, so a live UI can subscribe without holding
/// the handler (the tool registry only exposes metadata).
pub fn todo_events() -> broadcast::Sender<TodoSnapshot> {
    static TODO_EVENTS: std::sync::OnceLock<broadcast::Sender<TodoSnapshot>> =
        std::sync::OnceLock::new();
    TODO_EVENTS.get_or_init(|| broadcast::channel(16).0).clone()
}

impl TodoHandler {
    pub fn new(backend: Arc<dyn TodoBackend>) -> Self {
        let (events, _) = broadcast::channel(16);
        Self { backend, events }
    }

    /// Route snapshots into an existing event bus instead of the internal one.
    pub fn with_events(mut self, events: broadcast::Sender<TodoSnapshot>) -> Self {
        self.events = events;
        self
    }

    /// Receive a snapshot after every successful mutation.
    pub fn subscribe(&self) -> broadcast::Receiver<TodoSnapshot> {
        self.events.subscribe()
    }

    async fn emit_snapshot(&self) {
        // The panel shows the list of the chat, not of its sub-agents or background review.
        if hermes_core::session_scope::current_session()
            .is_some_and(|s| hermes_core::session_topic::chat_of_session(&s) != s)
        {
            return;
        }
        if let Ok(items) = self.backend.snapshot().await {
            let _ = self.events.send(TodoSnapshot::from_items(items));
        }
    }
}

#[async_trait]
impl ToolHandler for TodoHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'action' parameter".into()))?;

        let result = match action {
            "create" => {
                let title = params
                    .get("title")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'title' parameter".into()))?;
                let description = params.get("description").and_then(|v| v.as_str());
                let priority = params.get("priority").and_then(|v| v.as_str());
                let parent = params.get("parent").and_then(|v| v.as_str());
                self.backend
                    .create(title, description, priority, parent)
                    .await
            }
            "update" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'id' parameter".into()))?;
                let title = params.get("title").and_then(|v| v.as_str());
                let description = params.get("description").and_then(|v| v.as_str());
                let status = params.get("status").and_then(|v| v.as_str());
                let priority = params.get("priority").and_then(|v| v.as_str());
                let parent = params.get("parent").and_then(|v| v.as_str());
                self.backend
                    .update(id, title, description, status, priority, parent)
                    .await
            }
            "delete" | "move" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'id' parameter".into()))?;
                if action == "delete" {
                    self.backend.delete(id).await
                } else {
                    let position =
                        params
                            .get("position")
                            .and_then(|v| v.as_u64())
                            .ok_or_else(|| {
                                ToolError::InvalidParams("Missing 'position' parameter".into())
                            })?;
                    self.backend.move_to(id, position as usize).await
                }
            }
            "list" => {
                let status = params.get("status").and_then(|v| v.as_str());
                self.backend.list(status).await
            }
            other => Err(ToolError::InvalidParams(format!(
                "Unknown action: '{}'. Use 'create', 'update', 'delete', 'move' or 'list'.",
                other
            ))),
        };
        if matches!(action, "create" | "update" | "delete" | "move") && result.is_ok() {
            self.emit_snapshot().await;
        }
        result
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "action".into(),
            json!({
                "type": "string",
                "description": "Action to perform: create, update (also renames via title), delete (with children), move (to position), or list",
                "enum": ["create", "update", "delete", "move", "list"]
            }),
        );
        props.insert(
            "id".into(),
            json!({
                "type": "string",
                "description": "Todo item ID (for update/delete/move)"
            }),
        );
        props.insert(
            "title".into(),
            json!({
                "type": "string",
                "description": "Todo item title (for create/update)"
            }),
        );
        props.insert(
            "description".into(),
            json!({
                "type": "string",
                "description": "Todo item description"
            }),
        );
        props.insert("status".into(), json!({
            "type": "string",
            "description": "Todo status: pending, in_progress, completed (for update/list filter)",
            "enum": ["pending", "in_progress", "completed"]
        }));
        props.insert(
            "priority".into(),
            json!({
                "type": "string",
                "description": "Priority level: low, medium, high",
                "enum": ["low", "medium", "high"]
            }),
        );
        props.insert(
            "position".into(),
            json!({
                "type": "integer",
                "minimum": 0,
                "description": "0-based list position (for move)"
            }),
        );
        props.insert(
            "parent".into(),
            json!({
                "type": "string",
                "description": "ID of the parent todo item (for create/update)"
            }),
        );

        tool_schema(
            "todo",
            "Manage task/todo items: create, update, rename, delete, move or list tasks.",
            JsonSchema::object(props, vec!["action".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MockTodoBackend {
        items: std::sync::Mutex<Vec<TodoSnapshotItem>>,
    }

    #[async_trait]
    impl TodoBackend for MockTodoBackend {
        async fn create(
            &self,
            title: &str,
            _description: Option<&str>,
            _priority: Option<&str>,
            parent: Option<&str>,
        ) -> Result<String, ToolError> {
            let mut items = self.items.lock().unwrap();
            let id = format!("t{}", items.len() + 1);
            items.push(TodoSnapshotItem {
                id,
                text: title.to_string(),
                status: "pending".to_string(),
                parent: parent.map(String::from),
            });
            Ok(format!("Created todo: {}", title))
        }
        async fn update(
            &self,
            id: &str,
            _title: Option<&str>,
            _description: Option<&str>,
            status: Option<&str>,
            _priority: Option<&str>,
            parent: Option<&str>,
        ) -> Result<String, ToolError> {
            let mut items = self.items.lock().unwrap();
            if let Some(item) = items.iter_mut().find(|i| i.id == id) {
                if let Some(s) = status {
                    item.status = s.to_string();
                }
                if let Some(p) = parent {
                    item.parent = Some(p.to_string());
                }
            }
            Ok(format!("Updated todo: {}", id))
        }
        async fn list(&self, _status: Option<&str>) -> Result<String, ToolError> {
            Ok("[]".to_string())
        }
        async fn snapshot(&self) -> Result<Vec<TodoSnapshotItem>, ToolError> {
            Ok(self.items.lock().unwrap().clone())
        }
    }

    #[tokio::test]
    async fn test_todo_create() {
        let handler = TodoHandler::new(Arc::new(MockTodoBackend::default()));
        let result = handler
            .execute(json!({"action": "create", "title": "Test task"}))
            .await
            .unwrap();
        assert!(result.contains("Created"));
    }

    #[tokio::test]
    async fn test_todo_list() {
        let handler = TodoHandler::new(Arc::new(MockTodoBackend::default()));
        let result = handler.execute(json!({"action": "list"})).await.unwrap();
        assert_eq!(result, "[]");
    }

    #[tokio::test]
    async fn test_todo_schema() {
        let handler = TodoHandler::new(Arc::new(MockTodoBackend::default()));
        assert_eq!(handler.schema().name, "todo");
    }

    #[tokio::test]
    async fn test_todo_mutation_emits_snapshot() {
        let handler = TodoHandler::new(Arc::new(MockTodoBackend::default()));
        let mut rx = handler.subscribe();

        handler
            .execute(json!({"action": "create", "title": "Test task"}))
            .await
            .unwrap();
        let snap = rx.recv().await.unwrap();
        assert_eq!(snap.total, 1);
        assert_eq!(snap.done, 0);
        assert_eq!(snap.items[0].text, "Test task");

        handler
            .execute(json!({"action": "update", "id": "t1", "status": "completed"}))
            .await
            .unwrap();
        let snap = rx.recv().await.unwrap();
        assert_eq!(snap.total, 1);
        assert_eq!(snap.done, 1);
        assert_eq!(snap.items[0].status, "completed");
    }

    #[tokio::test]
    async fn test_todo_parent_passes_through_to_snapshot() {
        let handler = TodoHandler::new(Arc::new(MockTodoBackend::default()));
        let mut rx = handler.subscribe();

        handler
            .execute(json!({"action": "create", "title": "Root"}))
            .await
            .unwrap();
        let snap = rx.recv().await.unwrap();
        let root = snap.items[0].id.clone();

        handler
            .execute(json!({"action": "create", "title": "Child", "parent": root}))
            .await
            .unwrap();
        let snap = rx.recv().await.unwrap();
        assert_eq!(snap.items[1].parent.as_deref(), Some(root.as_str()));

        handler
            .execute(json!({"action": "update", "id": "t1", "parent": "t2"}))
            .await
            .unwrap();
        let snap = rx.recv().await.unwrap();
        assert_eq!(snap.items[0].parent.as_deref(), Some("t2"));
    }

    #[tokio::test]
    async fn only_the_list_of_the_chat_reaches_the_panel() {
        for (session, shown) in [
            ("chat-1", true),
            ("chat-1::subagent-1", false),
            ("review-chat-1", false),
        ] {
            let handler = TodoHandler::new(Arc::new(MockTodoBackend::default()));
            let mut rx = handler.subscribe();
            hermes_core::session_scope::SESSION
                .scope(session.to_string(), async {
                    handler
                        .execute(json!({"action": "create", "title": "Test task"}))
                        .await
                        .unwrap();
                })
                .await;
            assert_eq!(rx.try_recv().is_ok(), shown, "{session}");
        }
    }

    #[tokio::test]
    async fn test_todo_snapshot_empty_list() {
        let handler = TodoHandler::new(Arc::new(MockTodoBackend::default()));
        let mut rx = handler.subscribe();

        handler
            .execute(json!({"action": "update", "id": "missing", "status": "completed"}))
            .await
            .unwrap();
        let snap = rx.recv().await.unwrap();
        assert_eq!(snap.total, 0);
        assert_eq!(snap.done, 0);
        assert!(snap.items.is_empty());
    }
}
