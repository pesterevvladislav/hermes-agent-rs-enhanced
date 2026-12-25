use indexmap::IndexMap;
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};

/// JSON Schema definition used for tool parameter validation.
///
/// An object schema always serializes with `properties` (`{}` when there are
/// none): ollama and strict OpenAI-compatible servers reject it otherwise.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct JsonSchema {
    #[serde(rename = "type")]
    pub schema_type: Option<String>,
    pub properties: Option<IndexMap<String, serde_json::Value>>,
    pub required: Option<Vec<String>>,
    #[serde(rename = "additionalProperties")]
    pub additional_properties: Option<bool>,
}

impl Serialize for JsonSchema {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        if let Some(schema_type) = &self.schema_type {
            map.serialize_entry("type", schema_type)?;
        }
        match &self.properties {
            Some(properties) => map.serialize_entry("properties", properties)?,
            None if self.schema_type.as_deref() == Some("object") => {
                map.serialize_entry("properties", &serde_json::Map::new())?
            }
            None => {}
        }
        if let Some(required) = &self.required {
            map.serialize_entry("required", required)?;
        }
        if let Some(additional) = &self.additional_properties {
            map.serialize_entry("additionalProperties", additional)?;
        }
        map.end()
    }
}

impl JsonSchema {
    /// Create a new JSON Schema with the given type.
    pub fn new(schema_type: impl Into<String>) -> Self {
        let schema_type = schema_type.into();
        // An object keeps an empty property map so a serde round trip is stable.
        let properties = (schema_type == "object").then(IndexMap::new);
        Self {
            schema_type: Some(schema_type),
            properties,
            required: None,
            additional_properties: None,
        }
    }

    /// Create an object-type schema with the given properties and required fields.
    pub fn object(properties: IndexMap<String, serde_json::Value>, required: Vec<String>) -> Self {
        Self {
            schema_type: Some("object".to_string()),
            properties: Some(properties),
            required: Some(required),
            additional_properties: Some(false),
        }
    }
}

/// Schema definition for a tool, describing its name, description, and parameters.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub parameters: JsonSchema,
}

impl ToolSchema {
    /// Create a new tool schema.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: JsonSchema,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }
}

/// Helper function to create a tool schema concisely.
pub fn tool_schema(
    name: impl Into<String>,
    description: impl Into<String>,
    params_schema: JsonSchema,
) -> ToolSchema {
    ToolSchema::new(name, description, params_schema)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_json_schema_new() {
        let schema = JsonSchema::new("string");
        assert_eq!(schema.schema_type.as_deref(), Some("string"));
        assert!(schema.properties.is_none());
    }

    #[test]
    fn test_json_schema_object() {
        let mut props = IndexMap::new();
        props.insert("name".to_string(), json!({"type": "string"}));
        let schema = JsonSchema::object(props, vec!["name".to_string()]);
        assert_eq!(schema.schema_type.as_deref(), Some("object"));
        assert!(schema.properties.unwrap().contains_key("name"));
    }

    #[test]
    fn test_tool_schema_creation() {
        let ts = tool_schema("read_file", "Read a file", JsonSchema::new("object"));
        assert_eq!(ts.name, "read_file");
    }

    #[test]
    fn object_schema_always_serializes_properties() {
        // A literal, a constructor and an MCP-style deserialized schema all
        // go out with "properties": ollama answers 500 without it.
        let literal = JsonSchema {
            schema_type: Some("object".into()),
            properties: None,
            required: None,
            additional_properties: None,
        };
        assert_eq!(
            serde_json::to_value(&literal).unwrap(),
            json!({"type": "object", "properties": {}})
        );
        let from_mcp: JsonSchema = serde_json::from_value(json!({"type": "object"})).unwrap();
        assert_eq!(
            serde_json::to_value(&from_mcp).unwrap(),
            json!({"type": "object", "properties": {}})
        );
        let tool = tool_schema("ping", "No arguments", JsonSchema::new("object"));
        assert_eq!(
            serde_json::to_value(&tool).unwrap()["parameters"],
            json!({"type": "object", "properties": {}})
        );
        // Filled properties and non-object schemas stay as they are.
        let mut props = IndexMap::new();
        props.insert("name".to_string(), json!({"type": "string"}));
        let filled = JsonSchema::object(props, vec!["name".into()]);
        assert_eq!(
            serde_json::to_value(&filled).unwrap(),
            json!({
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "required": ["name"],
                "additionalProperties": false
            })
        );
        assert_eq!(
            serde_json::to_value(JsonSchema::new("string")).unwrap(),
            json!({"type": "string"})
        );
    }

    #[test]
    fn test_serde_roundtrip() {
        let ts = tool_schema("test", "A test tool", JsonSchema::new("object"));
        let json = serde_json::to_string(&ts).unwrap();
        let ts2: ToolSchema = serde_json::from_str(&json).unwrap();
        assert_eq!(ts, ts2);
    }
}
