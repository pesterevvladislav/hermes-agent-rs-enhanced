//! Background task management for the gateway.
//!
//! Supports /background and /btw commands that run agent tasks asynchronously.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use hermes_core::tool_cancel::CancellationToken;

/// Status of a background task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskStatus {
    Running,
    Completed,
    Failed(String),
    Cancelled,
}

/// A background task entry.
pub struct BackgroundTask {
    pub id: String,
    /// The session whose chat started the task.
    pub session_key: String,
    /// Fires when the task is cancelled; the agent of the task watches it.
    cancel: CancellationToken,
    pub prompt: String,
    pub status: TaskStatus,
    pub result: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// Manages background tasks.
pub struct BackgroundTaskManager {
    tasks: Arc<Mutex<HashMap<String, BackgroundTask>>>,
    max_concurrent: usize,
}

impl BackgroundTaskManager {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            tasks: Arc::new(Mutex::new(HashMap::new())),
            max_concurrent,
        }
    }

    /// Submit a background task of the session `session_key` with a caller-chosen id (e.g.
    /// Python-shaped `bg_…` / `btw_…`). `cancel` is the token that its agent watches.
    pub fn submit_with_id(
        &self,
        id: String,
        session_key: &str,
        prompt: String,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        let mut tasks = self.tasks.lock().unwrap();
        let running_count = tasks
            .values()
            .filter(|t| t.status == TaskStatus::Running)
            .count();
        if running_count >= self.max_concurrent {
            return Err(format!(
                "Maximum concurrent background tasks ({}) reached. Wait for a task to complete.",
                self.max_concurrent
            ));
        }
        if tasks.contains_key(&id) {
            return Err("Task id already exists".to_string());
        }

        let task = BackgroundTask {
            id: id.clone(),
            session_key: session_key.to_string(),
            cancel,
            prompt,
            status: TaskStatus::Running,
            result: None,
            created_at: chrono::Utc::now(),
        };

        tasks.insert(id.clone(), task);
        Ok(id)
    }

    /// End the running task `id` with `status`. False when it does not run any more: a cancelled
    /// task stays cancelled when its agent returns.
    fn end(&self, id: &str, status: TaskStatus, result: Option<String>) -> bool {
        let mut tasks = self.tasks.lock().unwrap();
        match tasks.get_mut(id) {
            Some(task) if task.status == TaskStatus::Running => {
                task.status = status;
                task.result = result;
                true
            }
            _ => false,
        }
    }

    /// Mark a running task as completed with a result; false: see `end`.
    pub fn complete(&self, id: &str, result: String) -> bool {
        self.end(id, TaskStatus::Completed, Some(result))
    }

    /// Mark a running task as failed; false: see `end`.
    pub fn fail(&self, id: &str, error: String) -> bool {
        self.end(id, TaskStatus::Failed(error), None)
    }

    /// Cancel a running task and stop its agent.
    pub fn cancel(&self, id: &str) -> bool {
        let cancelled = self.end(id, TaskStatus::Cancelled, None);
        if cancelled {
            if let Some(task) = self.tasks.lock().unwrap().get(id) {
                task.cancel.cancel();
            }
        }
        cancelled
    }

    /// Cancel the running tasks of the session `session_key`; returns how many there were.
    pub fn cancel_session(&self, session_key: &str) -> usize {
        let ids: Vec<String> = {
            let tasks = self.tasks.lock().unwrap();
            let own = tasks.values().filter(|t| t.session_key == session_key);
            own.map(|t| t.id.clone()).collect()
        };
        ids.iter().filter(|id| self.cancel(id)).count()
    }

    /// Get the status of a task.
    pub fn get_status(&self, id: &str) -> Option<TaskStatus> {
        self.tasks.lock().unwrap().get(id).map(|t| t.status.clone())
    }

    /// List all tasks.
    pub fn list_tasks(&self) -> Vec<(String, TaskStatus, String)> {
        self.tasks
            .lock()
            .unwrap()
            .values()
            .map(|t| (t.id.clone(), t.status.clone(), t.prompt.clone()))
            .collect()
    }

    /// Get a task's result.
    pub fn get_result(&self, id: &str) -> Option<String> {
        self.tasks
            .lock()
            .unwrap()
            .get(id)
            .and_then(|t| t.result.clone())
    }

    /// Clean up completed/failed/cancelled tasks older than the given duration.
    pub fn cleanup(&self, max_age: chrono::Duration) {
        let cutoff = chrono::Utc::now() - max_age;
        let mut tasks = self.tasks.lock().unwrap();
        tasks.retain(|_, t| t.status == TaskStatus::Running || t.created_at > cutoff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Submit the task `id` of the session `key`; returns the token that its agent watches.
    fn submit(mgr: &BackgroundTaskManager, id: &str, key: &str) -> CancellationToken {
        let cancel = CancellationToken::new();
        mgr.submit_with_id(id.to_string(), key, "task".to_string(), cancel.clone())
            .unwrap();
        cancel
    }

    #[test]
    fn test_submit_and_complete() {
        let mgr = BackgroundTaskManager::new(5);
        submit(&mgr, "a", "chat");
        assert_eq!(mgr.get_status("a"), Some(TaskStatus::Running));
        assert!(mgr.complete("a", "done".to_string()));
        assert_eq!(mgr.get_status("a"), Some(TaskStatus::Completed));
        assert_eq!(mgr.get_result("a"), Some("done".to_string()));
    }

    #[test]
    fn test_max_concurrent() {
        let mgr = BackgroundTaskManager::new(1);
        submit(&mgr, "a", "chat");
        let second = mgr.submit_with_id(
            "b".to_string(),
            "chat",
            "task".to_string(),
            CancellationToken::new(),
        );
        assert!(second.is_err());
    }

    #[test]
    fn a_cancelled_task_stops_its_agent_and_stays_cancelled() {
        let mgr = BackgroundTaskManager::new(5);
        let token = submit(&mgr, "a", "chat");
        assert!(mgr.cancel("a"));
        assert!(token.is_cancelled());
        // The agent returns what it had: that is no result any more.
        assert!(!mgr.complete("a", "half".to_string()));
        assert_eq!(mgr.get_status("a"), Some(TaskStatus::Cancelled));
        assert_eq!(mgr.get_result("a"), None);
    }

    #[test]
    fn the_tasks_of_another_session_are_not_cancelled() {
        let mgr = BackgroundTaskManager::new(5);
        let own = submit(&mgr, "a", "chat");
        let other = submit(&mgr, "b", "other chat");
        assert_eq!(mgr.cancel_session("chat"), 1);
        assert_eq!(mgr.cancel_session("chat"), 0);
        assert!(own.is_cancelled() && !other.is_cancelled());
        assert_eq!(mgr.list_tasks().len(), 2);
    }
}
