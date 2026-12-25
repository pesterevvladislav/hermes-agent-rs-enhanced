use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

pub struct EnvPassthroughHandler;

/// Lets commands inherit the secrets in `list`, the value of
/// `terminal.env_passthrough`. Secrets of the agent itself stay out.
pub(crate) fn allow_listed(list: Option<serde_yaml::Value>) {
    let names = list.as_ref().and_then(|v| v.as_sequence());
    for name in names.into_iter().flatten().filter_map(|v| v.as_str()) {
        hermes_core::secret_env::allow_env_passthrough(name);
    }
}

#[async_trait]
impl ToolHandler for EnvPassthroughHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let keys = params
            .get("keys")
            .and_then(|v| v.as_array())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'keys'".into()))?;

        let mut out = serde_json::Map::new();
        for key in keys.iter().filter_map(|v| v.as_str()) {
            // The model gets no secret. The user names the ones that commands
            // inherit in `terminal.env_passthrough` of config.yaml.
            if hermes_core::secret_env::is_removed(key) {
                continue;
            }
            if let Ok(value) = std::env::var(key) {
                out.insert(key.to_string(), json!(value));
            }
        }
        Ok(Value::Object(out).to_string())
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "keys".into(),
            json!({"type":"array","items":{"type":"string"}}),
        );
        tool_schema(
            "env_passthrough",
            "Expose selected env vars to tool workflows.",
            JsonSchema::object(props, vec!["keys".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_model_gets_no_secret_of_the_user() {
        std::env::set_var("PASSTHROUGH_TEST_PASSWORD", "hunter2");
        std::env::set_var("PASSTHROUGH_TEST_PLAIN", "plain-value");
        let out = EnvPassthroughHandler
            .execute(json!({"keys": ["PASSTHROUGH_TEST_PASSWORD", "PASSTHROUGH_TEST_PLAIN"]}))
            .await
            .unwrap();
        assert!(!out.contains("hunter2"), "{out}");
        assert!(out.contains("plain-value"), "{out}");
    }

    #[test]
    fn a_secret_named_in_the_config_is_passed_through() {
        let list = serde_yaml::from_str("[PASSTHROUGH_LISTED_TOKEN]").unwrap();
        allow_listed(Some(list));
        assert!(!hermes_core::secret_env::is_removed(
            "PASSTHROUGH_LISTED_TOKEN"
        ));
    }
}
