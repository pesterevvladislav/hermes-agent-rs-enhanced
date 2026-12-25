//! Placeholder backend for programs that have no cron store.
//!
//! The job store lives in `hermes-cron`, which depends on this crate. A program with a
//! store registers `hermes_cron::register_cronjob_tool` over this one.

use async_trait::async_trait;

use crate::tools::cronjob::CronjobBackend;
use hermes_core::ToolError;

/// Every call fails: a success here would report a job that was never saved.
pub struct SignalCronjobBackend;

impl SignalCronjobBackend {
    pub fn new() -> Self {
        Self
    }

    fn unavailable() -> Result<String, ToolError> {
        Err(ToolError::ExecutionFailed(
            "cron jobs are not available here: this program has no job store. Nothing was saved."
                .to_string(),
        ))
    }
}

impl Default for SignalCronjobBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl CronjobBackend for SignalCronjobBackend {
    async fn create(
        &self,
        _name: &str,
        _schedule: &str,
        _task: &str,
        _toolset: Option<&str>,
        _deliver: Option<&str>,
    ) -> Result<String, ToolError> {
        Self::unavailable()
    }

    async fn list(&self) -> Result<String, ToolError> {
        Self::unavailable()
    }

    async fn update(
        &self,
        _id: &str,
        _schedule: Option<&str>,
        _task: Option<&str>,
        _enabled: Option<bool>,
    ) -> Result<String, ToolError> {
        Self::unavailable()
    }

    async fn pause(&self, _id: &str) -> Result<String, ToolError> {
        Self::unavailable()
    }

    async fn resume(&self, _id: &str) -> Result<String, ToolError> {
        Self::unavailable()
    }

    async fn remove(&self, _id: &str) -> Result<String, ToolError> {
        Self::unavailable()
    }

    async fn run(&self, _id: &str) -> Result<String, ToolError> {
        Self::unavailable()
    }
}
