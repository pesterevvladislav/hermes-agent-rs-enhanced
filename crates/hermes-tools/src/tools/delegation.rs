//! Delegation tool: spawn sub-agents with isolated contexts

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

use std::sync::Arc;

// ---------------------------------------------------------------------------
// DelegationBackend trait
// ---------------------------------------------------------------------------

/// Backend for task delegation operations.
#[async_trait]
pub trait DelegationBackend: Send + Sync {
    /// Delegate a task to a sub-agent.
    async fn delegate(
        &self,
        task: &str,
        context: Option<&str>,
        toolset: Option<&str>,
        model: Option<&str>,
        child_depth: Option<u32>,
        max_depth: Option<u32>,
        parent_budget_remaining_usd: Option<f64>,
    ) -> Result<String, ToolError>;
}

// ---------------------------------------------------------------------------
// DelegateTaskHandler
// ---------------------------------------------------------------------------

/// Tool for delegating tasks to sub-agents.
pub struct DelegateTaskHandler {
    backend: Arc<dyn DelegationBackend>,
}

impl DelegateTaskHandler {
    pub fn new(backend: Arc<dyn DelegationBackend>) -> Self {
        Self { backend }
    }
}

/// Schema of the `subagents` tool; the agent loop answers it from its orchestrator.
pub struct SubagentsHandler;

#[async_trait]
impl ToolHandler for SubagentsHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Err(ToolError::ExecutionFailed(
            "No sub-agent orchestrator is attached to this agent.".into(),
        ))
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "action".into(),
            json!({"type": "string", "enum": ["list", "result", "steer", "stop"],
                   "description": "Manage sub-agents started with delegate_task background=true"}),
        );
        props.insert(
            "id".into(),
            json!({"type": "string", "description": "Sub-agent id"}),
        );
        props.insert(
            "text".into(),
            json!({"type": "string", "description": "Note for steer"}),
        );
        tool_schema(
            "subagents",
            "List background sub-agents, read a result, send one a note (steer) or stop it.",
            JsonSchema::object(props, vec!["action".into()]),
        )
    }
}

#[async_trait]
impl ToolHandler for DelegateTaskHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        if let Some(list) = params.get("tasks").and_then(|v| v.as_array()) {
            // Batch: delegate each entry; the orchestrator layer runs them concurrently.
            let mut out = Vec::new();
            for item in list {
                let mut single = item.clone();
                if single.get("task").is_none() {
                    if let Some(goal) = item.get("goal").cloned() {
                        single["task"] = goal;
                    }
                }
                out.push(Box::pin(self.execute(single)).await?);
            }
            return Ok(out.join("\n"));
        }
        let task = params.get("task").and_then(|v| v.as_str()).ok_or_else(|| {
            ToolError::InvalidParams("Missing 'task' or 'tasks' parameter".into())
        })?;

        let context = params.get("context").and_then(|v| v.as_str());
        let toolset = params.get("toolset").and_then(|v| v.as_str());
        let model = params.get("model").and_then(|v| v.as_str());
        let child_depth = params
            .get("child_depth")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok());
        let max_depth = params
            .get("max_depth")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok());
        let parent_budget_remaining_usd = params
            .get("parent_budget_remaining_usd")
            .and_then(|v| v.as_f64());

        self.backend
            .delegate(
                task,
                context,
                toolset,
                model,
                child_depth,
                max_depth,
                parent_budget_remaining_usd,
            )
            .await
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "task".into(),
            json!({
                "type": "string",
                "description": "The task description for the sub-agent"
            }),
        );
        props.insert(
            "tasks".into(),
            json!({
                "type": "array",
                "description": "Batch: several independent tasks run concurrently, results returned in order. Use instead of 'task'.",
                "items": {
                    "type": "object",
                    "properties": {
                        "task": {"type": "string", "description": "The task for this sub-agent"},
                        "title": {"type": "string", "description": "Short name of this sub-agent's work"},
                        "context": {"type": "string"},
                        "toolset": {"type": "string"},
                        "model": {"type": "string"},
                        "profile": {"type": "string"},
                        "role":{"type": "string", "description": "Role of the sub-agent, e.g. 'researcher' or 'reviewer'"}
                    },
                    "required": ["task"]
                }
            }),
        );
        props.insert(
            "title".into(),
            json!({
                "type": "string",
                "description": "Short name of the sub-agent's work, a few words. It marks the messages of the sub-agent and its row in the list. Default: the start of the task."
            }),
        );
        props.insert(
            "reasoning_effort".into(),
            json!({
                "type": "string",
                "description": "Reasoning effort for the sub-agent (low, medium, high, ...). Clamped to what its model supports; ignored when the model has no effort control."
            }),
        );
        props.insert(
            "role".into(),
            json!({
                "type": "string",
                "description": "Role of the sub-agent, e.g. 'researcher' or 'reviewer'"
            }),
        );
        props.insert(
            "background".into(),
            json!({
                "type": "boolean",
                "description": "Start the sub-agents and return their ids at once; manage them with the 'subagents' tool"
            }),
        );
        props.insert(
            "context".into(),
            json!({
                "type": "string",
                "description": "Additional context or instructions for the sub-agent"
            }),
        );
        props.insert(
            "toolset".into(),
            json!({
                "type": "string",
                "description": "Toolset name to assign to the sub-agent (e.g. 'web', 'terminal')"
            }),
        );
        props.insert(
            "model".into(),
            json!({
                "type": "string",
                "description": "Model to use for the sub-agent (default: same as parent)"
            }),
        );
        props.insert(
            "profile".into(),
            json!({
                "type": "string",
                "description": "Name of a Hermes profile: the sub-agent takes the model and tools of that profile, and 'model' is ignored. Also a field of each entry of 'tasks'."
            }),
        );
        props.insert(
            "child_depth".into(),
            json!({
                "type": "integer",
                "description": "Current child-agent depth (injected by orchestration layer)"
            }),
        );
        props.insert(
            "max_depth".into(),
            json!({
                "type": "integer",
                "description": "Maximum delegation depth allowed for this request"
            }),
        );
        props.insert(
            "parent_budget_remaining_usd".into(),
            json!({
                "type": "number",
                "description": "Remaining parent budget in USD to propagate to child orchestration"
            }),
        );

        tool_schema(
            "delegate_task",
            "Delegate a task to a sub-agent with an isolated context. The sub-agent will work independently and return results.",
            JsonSchema::object(props, vec![]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockDelegationBackend;
    #[async_trait]
    impl DelegationBackend for MockDelegationBackend {
        async fn delegate(
            &self,
            task: &str,
            _context: Option<&str>,
            _toolset: Option<&str>,
            _model: Option<&str>,
            _child_depth: Option<u32>,
            _max_depth: Option<u32>,
            _parent_budget_remaining_usd: Option<f64>,
        ) -> Result<String, ToolError> {
            Ok(format!("Delegated task: {}", task))
        }
    }

    #[tokio::test]
    async fn test_delegate_task_schema() {
        let handler = DelegateTaskHandler::new(Arc::new(MockDelegationBackend));
        assert_eq!(handler.schema().name, "delegate_task");
    }

    #[tokio::test]
    async fn batch_tasks_are_delegated_in_order() {
        let handler = DelegateTaskHandler::new(Arc::new(MockDelegationBackend));
        let result = handler
            .execute(json!({"tasks": [{"task": "one"}, {"goal": "two", "role": "reviewer"}]}))
            .await
            .unwrap();
        assert_eq!(result, "Delegated task: one\nDelegated task: two");
        let schema = serde_json::to_string(&handler.schema()).unwrap();
        assert!(schema.contains("\"tasks\"") && schema.contains("\"role\""));
    }

    /// One call and each entry of a batch can name the sub-agent.
    #[test]
    fn the_schema_has_a_title_for_a_call_and_for_a_batch_entry() {
        let handler = DelegateTaskHandler::new(Arc::new(MockDelegationBackend));
        let schema = serde_json::to_value(handler.schema()).unwrap();
        let props = &schema["parameters"]["properties"];
        assert_eq!(props["title"]["type"], "string", "{schema}");
        assert_eq!(
            props["tasks"]["items"]["properties"]["title"]["type"], "string",
            "{schema}"
        );
    }

    #[tokio::test]
    async fn test_delegate_task_execute() {
        let handler = DelegateTaskHandler::new(Arc::new(MockDelegationBackend));
        let result = handler
            .execute(json!({"task": "Research AI trends"}))
            .await
            .unwrap();
        assert!(result.contains("Research AI trends"));
    }
}
