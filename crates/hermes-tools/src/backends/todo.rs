//! Real todo backend: JSON file-based task list.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Mutex;

use crate::tools::todo::{TodoBackend, TodoSnapshotItem};
use hermes_core::ToolError;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TodoItem {
    id: String,
    title: String,
    description: Option<String>,
    status: String,
    priority: String,
    created_at: String,
    /// id of the parent todo, for the tree panel
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
}

/// File-based todo backend storing tasks as JSON, one list per session.
pub struct FileTodoBackend {
    file_path: std::path::PathBuf,
    /// One change at a time: each is a read and a write of the file.
    lock: Mutex<()>,
}

/// The list of one session, next to the list without a session.
pub fn session_file(file_path: &std::path::Path, session: &str) -> std::path::PathBuf {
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
    file_path
        .with_file_name("todos")
        .join(format!("{name}.json"))
}

impl FileTodoBackend {
    pub fn new(file_path: std::path::PathBuf) -> Self {
        Self {
            file_path,
            lock: Mutex::new(()),
        }
    }

    /// The list of the session of the running call.
    fn path(&self) -> std::path::PathBuf {
        match hermes_core::session_scope::current_session() {
            Some(session) => session_file(&self.file_path, &session),
            None => self.file_path.clone(),
        }
    }

    /// A damaged file is an error: an empty list would be saved over it.
    fn load(&self) -> Result<Vec<TodoItem>, ToolError> {
        let path = self.path();
        let damaged = |e: String| {
            ToolError::ExecutionFailed(format!(
                "The todo list {} cannot be read: {e}",
                path.display()
            ))
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| damaged(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(damaged(e.to_string())),
        }
    }

    /// The list, locked until the guard goes.
    fn items(&self) -> Result<(std::sync::MutexGuard<'_, ()>, Vec<TodoItem>), ToolError> {
        let guard = self
            .lock
            .lock()
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        Ok((guard, self.load()?))
    }

    pub fn default_path() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        let path = std::path::Path::new(&home)
            .join(".hermes")
            .join("todos.json");
        Self::new(path)
    }

    fn save(&self, items: &[TodoItem]) -> Result<(), ToolError> {
        let path = self.path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| ToolError::ExecutionFailed(format!("Failed to create dir: {}", e)))?;
        }
        let json = serde_json::to_string_pretty(items)
            .map_err(|e| ToolError::ExecutionFailed(format!("Failed to serialize todos: {}", e)))?;
        // Written aside and renamed: a crash leaves the old list whole.
        let aside = path.with_extension("tmp");
        std::fs::write(&aside, json)
            .and_then(|()| std::fs::rename(&aside, &path))
            .map_err(|e| ToolError::ExecutionFailed(format!("Failed to write todos: {}", e)))?;
        Ok(())
    }
}

/// Finds an item by id: an exact id wins, else a prefix that fits one item.
/// Returns the index of the item in `items`.
fn find_item(items: &[TodoItem], id: &str) -> Result<usize, ToolError> {
    if let Some(at) = items.iter().position(|i| !id.is_empty() && i.id == id) {
        return Ok(at);
    }
    let hits: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, i)| !id.is_empty() && i.id.starts_with(id))
        .map(|(at, _)| at)
        .collect();
    match hits.as_slice() {
        [one] => Ok(*one),
        [] => Err(ToolError::InvalidParams(format!(
            "no todo item has the id '{}'. List the items to get the full ids.",
            id
        ))),
        many => Err(ToolError::InvalidParams(format!(
            "the id '{}' fits several todo items: {}. Use a full id.",
            id,
            many.iter()
                .map(|at| items[*at].id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

#[async_trait]
impl TodoBackend for FileTodoBackend {
    async fn create(
        &self,
        title: &str,
        description: Option<&str>,
        priority: Option<&str>,
        parent: Option<&str>,
    ) -> Result<String, ToolError> {
        let (_guard, mut items) = self.items()?;
        if let Some(p) = parent {
            if !items.iter().any(|i| i.id == p) {
                return Err(ToolError::InvalidParams(format!(
                    "Parent todo '{}' not found",
                    p
                )));
            }
        }
        let parent = match parent {
            Some(p) => Some(items[find_item(&items, p)?].id.clone()),
            None => None,
        };
        let parent = parent.as_deref();
        let id = uuid::Uuid::new_v4().to_string();
        let item = TodoItem {
            id: id.clone(),
            title: title.to_string(),
            description: description.map(String::from),
            status: "pending".to_string(),
            priority: priority.unwrap_or("medium").to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            parent: parent.map(String::from),
        };
        items.push(item.clone());
        self.save(&items)?;
        Ok(json!({"status": "ok", "id": id, "title": title}).to_string())
    }

    async fn update(
        &self,
        id: &str,
        title: Option<&str>,
        description: Option<&str>,
        status: Option<&str>,
        priority: Option<&str>,
        parent: Option<&str>,
    ) -> Result<String, ToolError> {
        let (_guard, mut items) = self.items()?;
        let at = find_item(&items, id)?;
        let id = items[at].id.clone();
        let id = id.as_str();
        let parent = match parent {
            Some(p) => Some(items[find_item(&items, p)?].id.clone()),
            None => None,
        };
        let parent = parent.as_deref();
        if parent == Some(id) {
            return Err(ToolError::InvalidParams(
                "A todo cannot be its own parent".into(),
            ));
        }
        let item = &mut items[at];

        if let Some(t) = title {
            item.title = t.to_string();
        }
        if let Some(d) = description {
            item.description = Some(d.to_string());
        }
        if let Some(s) = status {
            item.status = s.to_string();
        }
        if let Some(p) = priority {
            item.priority = p.to_string();
        }
        if let Some(p) = parent {
            item.parent = Some(p.to_string());
        }

        self.save(&items)?;
        Ok(json!({"status": "ok", "id": id, "action": "updated"}).to_string())
    }

    async fn delete(&self, id: &str) -> Result<String, ToolError> {
        let (_guard, mut items) = self.items()?;
        let id = items[find_item(&items, id)?].id.clone();
        let id = id.as_str();
        // Collect the subtree, then drop it in one pass.
        let mut gone = vec![id.to_string()];
        let mut grew = true;
        while grew {
            grew = false;
            for i in items.iter() {
                if i.parent.as_ref().is_some_and(|p| gone.contains(p)) && !gone.contains(&i.id) {
                    gone.push(i.id.clone());
                    grew = true;
                }
            }
        }
        items.retain(|i| !gone.contains(&i.id));
        self.save(&items)?;
        Ok(
            json!({"status": "ok", "id": id, "action": "deleted", "removed": gone.len()})
                .to_string(),
        )
    }

    async fn move_to(&self, id: &str, position: usize) -> Result<String, ToolError> {
        let (_guard, mut items) = self.items()?;
        let from = find_item(&items, id)?;
        let id = items[from].id.clone();
        let item = items.remove(from);
        let to = position.min(items.len());
        items.insert(to, item);
        self.save(&items)?;
        Ok(json!({"status": "ok", "id": id, "action": "moved", "position": to}).to_string())
    }

    async fn list(&self, status: Option<&str>) -> Result<String, ToolError> {
        let (_guard, items) = self.items()?;
        let filtered: Vec<&TodoItem> = match status {
            Some(s) => items.iter().filter(|i| i.status == s).collect(),
            None => items.iter().collect(),
        };
        let result: Vec<serde_json::Value> = filtered
            .iter()
            .map(|i| {
                json!({
                    "id": i.id,
                    "title": i.title,
                    "description": i.description,
                    "status": i.status,
                    "priority": i.priority,
                    "created_at": i.created_at,
                })
            })
            .collect();
        Ok(json!({"todos": result, "total": result.len()}).to_string())
    }

    async fn snapshot(&self) -> Result<Vec<TodoSnapshotItem>, ToolError> {
        let (_guard, items) = self.items()?;
        Ok(items
            .iter()
            .map(|i| TodoSnapshotItem {
                id: i.id.clone(),
                text: i.title.clone(),
                status: i.status.clone(),
                parent: i.parent.clone(),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backend(dir: &tempfile::TempDir) -> FileTodoBackend {
        FileTodoBackend::new(dir.path().join("todos.json"))
    }

    fn created_id(response: &str) -> String {
        serde_json::from_str::<serde_json::Value>(response).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn saved_items(dir: &tempfile::TempDir) -> Vec<TodoItem> {
        let raw = std::fs::read_to_string(dir.path().join("todos.json")).unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    #[tokio::test]
    async fn an_unknown_id_names_the_item_not_the_tool() {
        let dir = tempfile::tempdir().unwrap();
        let b = backend(&dir);
        b.create("One", None, None, None).await.unwrap();
        let errors = [
            b.update("nope", None, None, Some("completed"), None, None)
                .await
                .unwrap_err(),
            b.delete("nope").await.unwrap_err(),
            b.move_to("nope", 0).await.unwrap_err(),
        ];
        for e in errors {
            let text = e.to_string();
            assert!(text.contains("nope"), "{text}");
            assert!(!text.contains("Tool not found"), "{text}");
        }
    }

    #[tokio::test]
    async fn a_unique_id_prefix_selects_the_item() {
        let dir = tempfile::tempdir().unwrap();
        let b = backend(&dir);
        let id = created_id(&b.create("One", None, None, None).await.unwrap());
        b.create("Two", None, None, None).await.unwrap();
        let short: String = id.chars().take(8).collect();
        let out = b
            .update(&short, None, None, Some("completed"), None, None)
            .await
            .unwrap();
        assert!(out.contains(&id), "{out}");
        assert_eq!(saved_items(&dir)[0].status, "completed");

        assert!(b.delete("").await.is_err());

        // Two ids that share a prefix: the prefix is ambiguous.
        let path = dir.path().join("todos.json");
        let row = |id: &str| {
            format!(
                r#"{{"id":"{id}","title":"T","description":null,"status":"pending","priority":"medium","created_at":"2020-01-01T00:00:00Z"}}"#
            )
        };
        std::fs::write(&path, format!("[{},{}]", row("abc-1"), row("abc-2"))).unwrap();
        let err = b.delete("abc").await.unwrap_err().to_string();
        assert!(err.contains("abc-1") && err.contains("abc-2"), "{err}");
        assert!(b.delete("abc-1").await.is_ok());
    }

    #[tokio::test]
    async fn create_with_parent_carries_parent_in_snapshot_and_file() {
        let dir = tempfile::tempdir().unwrap();
        let b = backend(&dir);

        let root_id = created_id(&b.create("Root", None, None, None).await.unwrap());
        let child_id = created_id(&b.create("Child", None, None, Some(&root_id)).await.unwrap());

        let snap = b.snapshot().await.unwrap();
        let child = snap.iter().find(|i| i.id == child_id).unwrap();
        assert_eq!(child.parent.as_deref(), Some(root_id.as_str()));

        let saved = saved_items(&dir);
        assert_eq!(saved[0].parent, None);
        assert_eq!(saved[1].parent.as_deref(), Some(root_id.as_str()));
        // A root item writes no parent key at all.
        let raw = std::fs::read_to_string(dir.path().join("todos.json")).unwrap();
        let values: Vec<serde_json::Value> = serde_json::from_str(&raw).unwrap();
        assert!(values[0].get("parent").is_none());
        assert_eq!(values[1]["parent"], root_id);
    }

    #[tokio::test]
    async fn old_file_without_parent_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("todos.json");
        std::fs::write(
            &path,
            r#"[{"id":"a","title":"Old","description":null,"status":"pending","priority":"medium","created_at":"2020-01-01T00:00:00Z"}]"#,
        )
        .unwrap();

        let b = FileTodoBackend::new(path);
        let snap = b.snapshot().await.unwrap();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].parent, None);

        // The old item still updates and saves without a parent key.
        b.update("a", None, None, Some("completed"), None, None)
            .await
            .unwrap();
        let raw = std::fs::read_to_string(dir.path().join("todos.json")).unwrap();
        assert!(!raw.contains("\"parent\""));
    }

    #[tokio::test]
    async fn each_session_keeps_its_own_list_and_a_damaged_one_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let b = backend(&dir);
        let in_session = |id: &str| {
            hermes_core::session_scope::SESSION.scope(id.to_string(), async { b.snapshot().await })
        };
        hermes_core::session_scope::SESSION
            .scope("a".to_string(), b.create("Root", None, None, None))
            .await
            .unwrap();

        assert_eq!(in_session("a").await.unwrap().len(), 1);
        assert!(in_session("b").await.unwrap().is_empty());

        // The background review has its own list, also for an item with the id of the chat.
        let item = in_session("a").await.unwrap().remove(0);
        let review = session_file(&dir.path().join("todos.json"), "review-a");
        std::fs::copy(session_file(&dir.path().join("todos.json"), "a"), &review).unwrap();
        hermes_core::session_scope::SESSION
            .scope(
                "review-a".to_string(),
                b.update(&item.id, None, None, Some("completed"), None, None),
            )
            .await
            .unwrap();
        assert_eq!(in_session("review-a").await.unwrap()[0].status, "completed");
        assert_eq!(in_session("a").await.unwrap()[0].status, item.status);

        let damaged = session_file(&dir.path().join("todos.json"), "a");
        std::fs::write(&damaged, "[{").unwrap();
        assert!(in_session("a").await.is_err());
        assert!(hermes_core::session_scope::SESSION
            .scope("a".to_string(), b.create("New", None, None, None))
            .await
            .is_err());
        assert_eq!(std::fs::read_to_string(&damaged).unwrap(), "[{");
    }

    #[tokio::test]
    async fn create_rejects_unknown_parent() {
        let dir = tempfile::tempdir().unwrap();
        let b = backend(&dir);

        let err = b
            .create("Child", None, None, Some("missing"))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidParams(_)));
        assert!(b.snapshot().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn update_rejects_unknown_parent() {
        let dir = tempfile::tempdir().unwrap();
        let b = backend(&dir);
        let id = created_id(&b.create("Root", None, None, None).await.unwrap());

        let err = b
            .update(&id, None, None, None, None, Some("missing"))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidParams(_)));
        assert_eq!(b.snapshot().await.unwrap()[0].parent, None);
    }

    #[tokio::test]
    async fn update_rejects_self_parent() {
        let dir = tempfile::tempdir().unwrap();
        let b = backend(&dir);
        let id = created_id(&b.create("Root", None, None, None).await.unwrap());

        let err = b
            .update(&id, None, None, None, None, Some(&id))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidParams(_)));
        assert_eq!(b.snapshot().await.unwrap()[0].parent, None);
    }

    #[tokio::test]
    async fn delete_removes_subtree_and_move_reorders() {
        let dir = tempfile::tempdir().unwrap();
        let b = backend(&dir);
        let a = created_id(&b.create("A", None, None, None).await.unwrap());
        let child = created_id(&b.create("A1", None, None, Some(&a)).await.unwrap());
        let c = created_id(&b.create("C", None, None, None).await.unwrap());

        b.move_to(&c, 0).await.unwrap();
        let order: Vec<_> = saved_items(&dir).into_iter().map(|i| i.id).collect();
        assert_eq!(order, [c.clone(), a.clone(), child]);

        let out = b.delete(&a).await.unwrap();
        assert!(out.contains("\"removed\":2"));
        let left: Vec<_> = saved_items(&dir).into_iter().map(|i| i.id).collect();
        assert_eq!(left, [c]);
        assert!(b.delete("nope").await.is_err());
        assert!(b.move_to("nope", 0).await.is_err());
    }
}
