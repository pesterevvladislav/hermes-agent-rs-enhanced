//! The tool that ends the mode of the stop at the limit of the subscription window.
//!
//! The agent loop answers the call itself: it knows the mode, the plan file and the
//! sub-agents. This handler gives the schema, so the tool is in the list from the start of a
//! chat, and it refuses a call that no agent loop answers.

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::Value;

use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

/// Schema of `urgent_finalization`.
pub struct UrgentFinalizationHandler;

#[async_trait]
impl ToolHandler for UrgentFinalizationHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Err(ToolError::ExecutionFailed(
            "urgent_finalization works only inside an agent loop that watches the window.".into(),
        ))
    }

    fn schema(&self) -> ToolSchema {
        tool_schema(
            "urgent_finalization",
            "Ends the mode that the program starts when the 5-hour subscription window is almost \
             used up. Call it after you wrote done, in work and open items into the plan file. \
             It succeeds only in that mode, when the plan file changed after the stop and no \
             sub-agent runs; else it returns the reason.",
            JsonSchema::object(IndexMap::new(), vec![]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urgent_finalization_schema_needs_no_argument() {
        let schema = UrgentFinalizationHandler.schema();
        assert_eq!(schema.name, "urgent_finalization");
        let params = serde_json::to_value(&schema.parameters).unwrap();
        let required = params.get("required").and_then(Value::as_array);
        assert!(required.is_none_or(|list| list.is_empty()));
    }

    #[tokio::test]
    async fn urgent_finalization_handler_alone_never_reports_success() {
        let result = UrgentFinalizationHandler.execute(Value::Null).await;
        assert!(result.is_err());
    }
}
