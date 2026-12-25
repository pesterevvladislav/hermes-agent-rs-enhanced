//! The `clarify` backend of a program without a user to ask.

use async_trait::async_trait;

use crate::tools::clarify::ClarifyBackend;
use hermes_core::ToolError;

/// What `register_builtin_tools` installs. A program with a user replaces it with
/// `register_clarify`; without one the model must not wait for an answer.
pub struct SignalClarifyBackend;

impl SignalClarifyBackend {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SignalClarifyBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ClarifyBackend for SignalClarifyBackend {
    async fn ask(&self, _question: &str, _choices: Option<&[String]>) -> Result<String, ToolError> {
        Err(ToolError::ExecutionFailed(
            "nobody can answer in this run: decide yourself and say what you assumed".to_string(),
        ))
    }
}
