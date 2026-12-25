//! Helpers for CLI / tooling: build a [`CronScheduler`] backed by disk + a minimal LLM stub.
//!
//! The stub provider is only suitable for **manual `run`** smoke tests and job CRUD;
//! production gateways should inject a real [`hermes_core::LlmProvider`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::{self, StreamExt};
use hermes_agent::agent_builder::{
    bridge_session_tools, build_agent_config, build_session_provider,
};
use hermes_agent::agent_loop::ToolRegistry;
use hermes_config::GatewayConfig;
use hermes_core::{
    AgentError, LlmProvider, LlmResponse, Message, StreamChunk, StreamDelta, ToolHandler,
    ToolSchema,
};
use hermes_tools::tools::cronjob::CronjobHandler;

use crate::backend::ScheduledCronjobBackend;
use crate::persistence::FileJobPersistence;
use crate::runner::CronRunner;
use crate::scheduler::CronScheduler;

/// Minimal LLM used when the CLI constructs a scheduler without a real provider.
#[derive(Debug)]
pub struct MinimalCronLlm;

#[async_trait]
impl LlmProvider for MinimalCronLlm {
    async fn chat_completion(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        Ok(LlmResponse {
            message: Message::assistant(
                "CLI cron manual run (minimal stub LLM — configure gateway for real execution).",
            ),
            usage: None,
            model: model.unwrap_or("stub").to_string(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        stream::iter(vec![
            Ok(StreamChunk {
                delta: Some(StreamDelta {
                    content: Some("ok".into()),
                    tool_calls: None,
                    extra: None,
                }),
                finish_reason: None,
                usage: None,
            }),
            Ok(StreamChunk {
                delta: None,
                finish_reason: Some("stop".into()),
                usage: None,
            }),
        ])
        .boxed()
    }
}

/// Build a scheduler that persists jobs under `data_dir` and runs them with `llm`.
pub fn cron_scheduler_for_data_dir_with_llm(
    data_dir: PathBuf,
    llm: Arc<dyn LlmProvider>,
) -> CronScheduler {
    let persistence = Arc::new(FileJobPersistence::with_dir(data_dir));
    let runner = Arc::new(CronRunner::new(llm, Arc::new(ToolRegistry::new())));
    CronScheduler::new(persistence, runner)
}

/// Build a scheduler that persists jobs under `data_dir` (e.g. `$HERMES_HOME/cron`).
pub fn cron_scheduler_for_data_dir(data_dir: PathBuf) -> CronScheduler {
    cron_scheduler_for_data_dir_with_llm(data_dir, Arc::new(MinimalCronLlm))
}

/// Build a scheduler whose jobs run as the agent of `config` with the tools of `tools`.
pub fn cron_scheduler_for_config(
    data_dir: PathBuf,
    config: &GatewayConfig,
    tools: &hermes_tools::ToolRegistry,
) -> CronScheduler {
    let model = config.model.clone().unwrap_or_else(|| "gpt-4o".to_string());
    let session = uuid::Uuid::new_v4().to_string();
    let runner = CronRunner::new(
        build_session_provider(config, &model, &session),
        Arc::new(bridge_session_tools(tools, config, &model, &session)),
    )
    .with_agent_config(build_agent_config(config, &model, Some("cron")));
    let persistence = Arc::new(FileJobPersistence::with_dir(data_dir));
    CronScheduler::new(persistence, Arc::new(runner))
}

/// Give the `cronjob` tool of `tools` the job store of the Hermes home `home`.
pub fn register_cronjob_tool(tools: &hermes_tools::ToolRegistry, home: &Path) {
    let scheduler = Arc::new(cron_scheduler_for_data_dir(home.join("cron")));
    let handler = Arc::new(CronjobHandler::new(Arc::new(ScheduledCronjobBackend::new(
        scheduler,
    ))));
    let schema = handler.schema();
    let description = schema.description.clone();
    // The built-ins registered a placeholder under the same name.
    tools.deregister(&schema.name);
    tools.register(
        schema.name.clone(),
        "cronjob",
        schema,
        handler,
        Arc::new(|| true),
        Vec::new(),
        true,
        description,
        "⏰",
        None,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_cronjob_tool_saves_the_job_in_the_home_of_the_program() {
        let home = tempfile::tempdir().unwrap();
        let tools = hermes_tools::ToolRegistry::new();
        register_cronjob_tool(&tools, home.path());

        let answer = tools
            .dispatch_async(
                "cronjob",
                serde_json::json!({
                    "action": "create",
                    "name": "report",
                    "schedule": "0 9 * * *",
                    "task": "Say hello",
                }),
            )
            .await;

        let jobs = cron_scheduler_for_data_dir(home.path().join("cron"))
            .list_jobs()
            .await;
        assert_eq!(jobs.len(), 1, "{answer}");
        assert_eq!(jobs[0].prompt, "Say hello");
    }

    /// A model that refuses every request.
    struct BrokenLlm;

    #[async_trait]
    impl LlmProvider for BrokenLlm {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            Err(AgentError::Config("model is down".into()))
        }

        fn chat_completion_stream(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
            stream::iter(vec![Err(AgentError::Config("model is down".into()))]).boxed()
        }
    }

    #[tokio::test]
    async fn a_failed_run_keeps_the_next_run_of_a_repeat_job() {
        let dir = tempfile::tempdir().unwrap();
        let scheduler =
            cron_scheduler_for_data_dir_with_llm(dir.path().into(), Arc::new(BrokenLlm));
        let job = crate::job::CronJob::new("0 9 * * *", "Say hello");
        let id = scheduler.create_job(job).await.unwrap();

        let outcome = scheduler.run_job(&id).await;

        let job = scheduler.get_job(&id).await.unwrap();
        assert_eq!(job.status, crate::job::JobStatus::Active);
        assert!(job.next_run.is_some());
        let error = job.last_error.unwrap_or_else(|| panic!("{outcome:?}"));
        assert!(error.contains("model is down"), "{error}");
    }
}
