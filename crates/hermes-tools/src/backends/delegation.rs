//! Delegation backends: in-process without a child vs HTTP RPC.
//!
//! [`SignalDelegationBackend`] is the backend of an agent that has no sub-agent orchestrator:
//! it starts no child and fails the call. [`RpcDelegationBackend`] POSTs JSON to
//! a user-provided HTTP endpoint and returns the response body as the tool
//! result — use when a remote worker implements delegation.

use async_trait::async_trait;
use serde_json::json;

use crate::tools::delegation::DelegationBackend;
use hermes_core::ToolError;

/// Delegation backend of an agent without an orchestrator. The orchestration layer
/// (hermes-agent) answers `delegate_task` before the call gets here; a call that does reach
/// this backend started no child, so it fails and the model reads why.
pub struct SignalDelegationBackend {
    current_depth: u32,
    max_depth: u32,
    parent_budget_remaining_usd: Option<f64>,
}

/// What the model reads when no orchestrator is attached to its agent.
const NO_ORCHESTRATOR: &str =
    "delegate_task needs a sub-agent orchestrator; none is attached, no child was started.";

impl SignalDelegationBackend {
    pub fn new() -> Self {
        Self {
            current_depth: 0,
            max_depth: 4,
            parent_budget_remaining_usd: None,
        }
    }

    pub fn with_depth(mut self, current: u32, max: u32) -> Self {
        self.current_depth = current;
        self.max_depth = max;
        self
    }

    pub fn with_parent_budget(mut self, remaining_usd: f64) -> Self {
        self.parent_budget_remaining_usd = Some(remaining_usd);
        self
    }
}

impl Default for SignalDelegationBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DelegationBackend for SignalDelegationBackend {
    async fn delegate(
        &self,
        task: &str,
        _context: Option<&str>,
        _toolset: Option<&str>,
        _model: Option<&str>,
        child_depth: Option<u32>,
        max_depth: Option<u32>,
        parent_budget_remaining_usd: Option<f64>,
    ) -> Result<String, ToolError> {
        let effective_child_depth = child_depth.unwrap_or(self.current_depth + 1);
        let effective_max_depth = max_depth.unwrap_or(self.max_depth);
        if effective_child_depth > effective_max_depth {
            return Err(ToolError::ExecutionFailed(format!(
                "Delegation depth limit reached ({}/{}); cannot spawn further sub-agents",
                effective_child_depth, effective_max_depth
            )));
        }
        // The agent of this call has no orchestrator: nothing can run the child. The task is
        // text of the model and may hold text of the user: the log gets its length only.
        tracing::warn!(
            task_chars = task.chars().count(),
            budget_usd = ?parent_budget_remaining_usd.or(self.parent_budget_remaining_usd),
            "delegate_task refused: no sub-agent orchestrator is attached"
        );
        Err(ToolError::ExecutionFailed(NO_ORCHESTRATOR.to_string()))
    }
}

/// Delegation backend that forwards requests to an RPC endpoint.
pub struct RpcDelegationBackend {
    endpoint: String,
    client: reqwest::Client,
}

impl RpcDelegationBackend {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            client: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl DelegationBackend for RpcDelegationBackend {
    async fn delegate(
        &self,
        task: &str,
        context: Option<&str>,
        toolset: Option<&str>,
        model: Option<&str>,
        child_depth: Option<u32>,
        max_depth: Option<u32>,
        parent_budget_remaining_usd: Option<f64>,
    ) -> Result<String, ToolError> {
        let payload = json!({
            "task": task,
            "context": context,
            "toolset": toolset,
            "model": model,
            "child_depth": child_depth,
            "max_depth": max_depth,
            "parent_budget_remaining_usd": parent_budget_remaining_usd,
        });
        let resp = self
            .client
            .post(&self.endpoint)
            .json(&payload)
            .send()
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("RPC delegation failed: {}", e)))?;
        let text = resp.text().await.map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed reading RPC response: {}", e))
        })?;
        Ok(text)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A turn without an orchestrator reaches this backend. It must not answer with a
    /// success: the model would believe that a child is running.
    #[tokio::test]
    async fn signal_backend_refuses_without_an_orchestrator() {
        let outcome = SignalDelegationBackend::new()
            .delegate("write the tests", None, None, None, None, None, None)
            .await;

        let error = outcome.expect_err("no child was started, so the call is an error");
        assert!(
            error.to_string().contains(
                "delegate_task needs a sub-agent orchestrator; none is attached, no child was started."
            ),
            "{error}"
        );
    }

    #[tokio::test]
    async fn signal_backend_still_refuses_a_depth_over_the_limit() {
        let outcome = SignalDelegationBackend::new()
            .with_depth(4, 4)
            .delegate("deep", None, None, None, None, None, None)
            .await;

        assert!(outcome
            .expect_err("depth limit")
            .to_string()
            .contains("Delegation depth limit reached (5/4)"));
    }

    /// Collects every event as a `LEVEL field=value ...` line.
    pub(crate) struct LogLines(pub(crate) std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl tracing::Subscriber for LogLines {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Fields(String);
            impl tracing::field::Visit for Fields {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    self.0.push_str(&format!("{}={:?} ", field.name(), value));
                }
            }
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.0
                .lock()
                .unwrap()
                .push(format!("{} {}", event.metadata().level(), fields.0));
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// The task comes from the model and may hold text of the user: the log of the refusal
    /// gets the length of the task, never its text.
    #[tokio::test]
    async fn signal_backend_logs_the_length_of_the_task_not_its_text() {
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let task = "найди пароль SECRET-42 в письме";
        let _log = tracing::subscriber::set_default(LogLines(lines.clone()));

        let outcome = SignalDelegationBackend::new()
            .delegate(task, None, None, None, None, None, None)
            .await;

        outcome.expect_err("no child was started, so the call is an error");
        let lines = lines.lock().unwrap();
        let log = lines.join("\n");
        assert!(lines.iter().any(|l| l.starts_with("WARN")), "{log}");
        assert!(
            !log.contains("SECRET-42"),
            "the task text is in the log: {log}"
        );
        assert!(
            !log.contains("пароль"),
            "the task text is in the log: {log}"
        );
        assert!(
            log.contains(&format!("task_chars={}", task.chars().count())),
            "the log names the length of the task: {log}"
        );
    }
}
