//! MCP Client (Requirement 14.1-14.3)
//!
//! Connects to external MCP servers, discovers their tools, registers
//! them in the tool registry and dispatches calls through the protocol.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use hermes_core::{JsonSchema, ToolError, ToolHandler, ToolSchema};
use hermes_tools::ToolRegistry;

use crate::auth::McpAuthProvider;
use crate::transport::{HttpSseTransport, McpTransport, StdioTransport};
use crate::McpError;

// ---------------------------------------------------------------------------
// ResourceInfo
// ---------------------------------------------------------------------------

/// Information about a resource exposed by an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResourceInfo {
    /// URI identifying this resource (e.g. "file:///path/to/data").
    pub uri: String,
    /// Human-readable name of the resource.
    pub name: String,
    /// Optional description of what this resource contains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// MIME type of the resource content (e.g. "text/plain", "application/json").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

// ---------------------------------------------------------------------------
// Sampling types
// ---------------------------------------------------------------------------

/// Configuration for MCP sampling (server-initiated LLM requests).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SamplingConfig {
    pub max_rpm: u32,
    pub max_tokens_cap: u32,
    pub timeout_secs: u64,
    pub allowed_models: Vec<String>,
    pub max_tool_rounds: u32,
}

impl Default for SamplingConfig {
    fn default() -> Self {
        Self {
            max_rpm: 10,
            max_tokens_cap: 4096,
            timeout_secs: 60,
            allowed_models: vec![],
            max_tool_rounds: 3,
        }
    }
}

/// Callback type for LLM invocations triggered by MCP sampling.
pub type LlmCallback = Box<
    dyn Fn(Value) -> Pin<Box<dyn Future<Output = Result<Value, McpError>> + Send>> + Send + Sync,
>;

// ---------------------------------------------------------------------------
// Prompt types
// ---------------------------------------------------------------------------

/// Information about a prompt exposed by an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub arguments: Vec<PromptArgument>,
}

/// A single argument descriptor for an MCP prompt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptArgument {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
}

/// Result of getting a prompt from an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub messages: Vec<PromptMessage>,
}

/// A single message in a prompt result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PromptsListResponse {
    pub prompts: Vec<PromptInfo>,
}

// ---------------------------------------------------------------------------
// Status / probe types
// ---------------------------------------------------------------------------

/// Status of a single MCP server connection.
#[derive(Debug, Clone, Serialize)]
pub struct McpServerStatus {
    pub name: String,
    pub connected: bool,
    pub tool_count: usize,
    pub resource_count: usize,
    pub transport_type: String,
    pub uptime_secs: Option<u64>,
}

/// Result from probing an MCP server.
#[derive(Debug, Clone, Serialize)]
pub struct McpProbeResult {
    pub reachable: bool,
    pub latency_ms: u64,
    pub tools: Vec<String>,
    pub resources: Vec<String>,
    pub server_info: Option<Value>,
}

// ---------------------------------------------------------------------------
// McpServerConfig
// ---------------------------------------------------------------------------

/// Configuration for connecting to an MCP server.
///
/// Supports two connection modes:
/// - **stdio**: Launch a local process and communicate via stdin/stdout (JSON-RPC)
/// - **HTTP**: Connect to a remote MCP server via HTTP/SSE
#[derive(Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Command to execute for stdio-based servers (e.g. "npx", "python").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Arguments for the stdio command.
    #[serde(default)]
    pub args: Vec<String>,
    /// Environment variables to set for the child process.
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// URL for remote (HTTP/SSE) MCP servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Extra HTTP headers for remote servers.
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Seconds a tool call may take (default 300).
    #[serde(default)]
    pub timeout: Option<u64>,
    /// Seconds the handshake and every other request may take (default 60).
    #[serde(default)]
    pub connect_timeout: Option<u64>,
    /// Register only these tools of the server; wins over `exclude`.
    #[serde(default)]
    pub include: Vec<String>,
    /// Tools of the server that the model does not get.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Optional authentication provider for remote servers.
    #[serde(skip)]
    pub auth_provider: Option<Arc<dyn McpAuthProvider>>,
}

impl std::fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServerConfig")
            .field("command", &self.command)
            .field("args", &self.args)
            // Values of env and headers are secrets; show the names only.
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("url", &self.url)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("timeout", &self.timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field(
                "auth_provider",
                &self.auth_provider.as_ref().map(|_| "<McpAuthProvider>"),
            )
            .finish()
    }
}

impl PartialEq for McpServerConfig {
    fn eq(&self, other: &Self) -> bool {
        self.command == other.command
            && self.args == other.args
            && self.env == other.env
            && self.url == other.url
            && self.headers == other.headers
            && self.timeout == other.timeout
            && self.connect_timeout == other.connect_timeout
            && self.include == other.include
            && self.exclude == other.exclude
    }
}

impl McpServerConfig {
    /// Create a stdio-based config (local process).
    pub fn stdio(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            command: Some(command.into()),
            args,
            env: HashMap::new(),
            url: None,
            headers: HashMap::new(),
            timeout: None,
            connect_timeout: None,
            include: Vec::new(),
            exclude: Vec::new(),
            auth_provider: None,
        }
    }

    /// Create an HTTP-based config (remote server).
    pub fn http(url: impl Into<String>) -> Self {
        Self {
            command: None,
            args: Vec::new(),
            env: HashMap::new(),
            url: Some(url.into()),
            headers: HashMap::new(),
            timeout: None,
            connect_timeout: None,
            include: Vec::new(),
            exclude: Vec::new(),
            auth_provider: None,
        }
    }

    /// Add environment variables to the config.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Set an authentication provider for remote servers.
    pub fn with_auth(mut self, provider: Arc<dyn McpAuthProvider>) -> Self {
        self.auth_provider = Some(provider);
        self
    }

    /// Returns true if this config is for a stdio (local process) connection.
    pub fn is_stdio(&self) -> bool {
        self.command.is_some()
    }

    /// Returns true if this config is for an HTTP (remote) connection.
    pub fn is_http(&self) -> bool {
        self.url.is_some()
    }
}

// ---------------------------------------------------------------------------
// MCP protocol types (deserialization helpers)
// ---------------------------------------------------------------------------

/// Result from the MCP initialize method.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct InitializeResult {
    #[serde(rename = "protocolVersion")]
    pub protocol_version: String,
    pub capabilities: Value,
    #[serde(rename = "serverInfo")]
    pub server_info: ServerInfo,
}

/// Server info returned during initialization.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct ServerInfo {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
}

/// MCP tool definition from the protocol.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct McpToolDefinition {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "inputSchema", default)]
    pub input_schema: Value,
}

/// Turn a server's input schema into the form the model APIs accept. Local `$ref`s are
/// inlined because only the top-level keys survive and a dangling ref fails every request.
fn tool_parameters(mut schema: Value) -> JsonSchema {
    let root = schema.clone();
    inline_refs(&mut schema, &root, 8);
    if let Some(map) = schema.as_object_mut() {
        map.insert("type".into(), "object".into());
        if !map
            .get("additionalProperties")
            .is_none_or(Value::is_boolean)
        {
            map.remove("additionalProperties");
        }
    }
    serde_json::from_value(schema).unwrap_or_else(|_| JsonSchema::new("object"))
}

fn inline_refs(node: &mut Value, root: &Value, depth: u8) {
    match node {
        Value::Object(map) => {
            if let Some(path) = map.get("$ref").and_then(Value::as_str) {
                // Past the depth limit a recursive type becomes "any".
                let target = path
                    .strip_prefix('#')
                    .filter(|_| depth > 0)
                    .and_then(|pointer| root.pointer(pointer));
                *node = target.cloned().unwrap_or_else(|| serde_json::json!({}));
                if depth > 0 {
                    inline_refs(node, root, depth - 1);
                }
                return;
            }
            for value in map.values_mut() {
                inline_refs(value, root, depth);
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| inline_refs(item, root, depth)),
        _ => {}
    }
}

/// Response from tools/list method.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct ToolsListResponse {
    pub tools: Vec<McpToolDefinition>,
}

/// Response from resources/list method.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct ResourcesListResponse {
    pub resources: Vec<ResourceInfo>,
}

// ---------------------------------------------------------------------------
// McpClient — single-server connection
// ---------------------------------------------------------------------------

/// A client connection to a single MCP server.
///
/// Handles the full lifecycle of communicating with one MCP server:
/// connecting, initializing, discovering tools, calling tools, reading
/// resources, and disconnecting.
pub struct McpClient {
    /// The configuration used to establish this connection.
    pub config: McpServerConfig,
    /// The transport layer for this connection.
    transport: Option<Box<dyn McpTransport>>,
    /// Cached list of tools discovered from this server.
    tools: Vec<ToolSchema>,
    /// Cached list of resources discovered from this server.
    resources: Vec<ResourceInfo>,
    /// JSON-RPC request ID counter.
    next_id: u64,
    /// Whether the connection has been initialized.
    connected: bool,
    /// Sampling configuration for server-initiated LLM requests.
    sampling_config: Option<SamplingConfig>,
    /// Timestamp when the client connected (for uptime tracking).
    connected_at: Option<Instant>,
}

impl McpClient {
    /// Create a new client for the given config. Does not connect yet.
    pub fn new(config: McpServerConfig) -> Self {
        Self {
            config,
            transport: None,
            tools: Vec::new(),
            resources: Vec::new(),
            next_id: 1,
            connected: false,
            sampling_config: None,
            connected_at: None,
        }
    }

    /// Connect to the MCP server: start transport, perform initialize
    /// handshake, and discover available tools.
    pub async fn connect(&mut self) -> Result<(), McpError> {
        if self.connected {
            return Err(McpError::ConnectionError("Already connected".to_string()));
        }
        let limit = Duration::from_secs(self.config.connect_timeout.unwrap_or(60));
        tokio::time::timeout(limit, self.handshake())
            .await
            .map_err(|_| {
                McpError::ConnectionError(format!(
                    "MCP server did not connect in {}s",
                    limit.as_secs()
                ))
            })?
    }

    async fn handshake(&mut self) -> Result<(), McpError> {
        let mut transport = self.create_transport().await?;
        transport.start().await?;
        self.transport = Some(transport);

        let server = self.initialize().await?;
        // A server with only resources or prompts has no `tools/list`.
        if server.capabilities.get("tools").is_some() {
            self.discover_tools().await?;
        }
        self.connected = true;
        self.connected_at = Some(Instant::now());

        Ok(())
    }

    /// Disconnect from the MCP server and release resources.
    pub async fn disconnect(&mut self) -> Result<(), McpError> {
        if let Some(mut transport) = self.transport.take() {
            transport.close().await?;
        }
        self.connected = false;
        self.connected_at = None;
        self.tools.clear();
        self.resources.clear();
        Ok(())
    }

    /// Returns `true` if the client is currently connected.
    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// Discover (or re-discover) the tools this server exposes.
    ///
    /// Sends a `tools/list` JSON-RPC request and parses the response into
    /// a `Vec<ToolSchema>`. The result is also cached internally.
    pub async fn list_tools(&mut self) -> Result<Vec<ToolSchema>, McpError> {
        let mut tools: Vec<ToolSchema> = Vec::new();
        let mut params = serde_json::json!({});
        // The cap stops a server that returns the same cursor for ever.
        for _ in 0..50 {
            let mut result = self.send_request("tools/list", params).await?;
            let cursor = result.get_mut("nextCursor").map(Value::take);
            let page: ToolsListResponse = serde_json::from_value(result)
                .map_err(|e| McpError::Serialization(e.to_string()))?;
            tools.extend(page.tools.into_iter().map(|t| ToolSchema {
                name: t.name,
                description: t.description.unwrap_or_default(),
                parameters: tool_parameters(t.input_schema),
            }));
            match cursor.filter(Value::is_string) {
                Some(cursor) => params = serde_json::json!({ "cursor": cursor }),
                None => break,
            }
        }

        let config = &self.config;
        tools.retain(|tool| {
            if config.include.is_empty() {
                !config.exclude.contains(&tool.name)
            } else {
                config.include.contains(&tool.name)
            }
        });
        self.tools = tools.clone();
        Ok(tools)
    }

    /// Call a tool on this server by name with the given arguments.
    ///
    /// Sends a `tools/call` JSON-RPC request and returns the result. Text
    /// content items are joined into a single string value; other content
    /// types are returned as raw JSON.
    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value, McpError> {
        let params = serde_json::json!({
            "name": name,
            "arguments": arguments,
        });

        let result = self.send_request("tools/call", params).await?;

        if result
            .get("isError")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let message = result
                .get("content")
                .and_then(|c| c.as_array())
                .and_then(|items| {
                    items.iter().find_map(|item| {
                        item.get("text")
                            .and_then(|t| t.as_str())
                            .map(str::to_string)
                    })
                })
                .unwrap_or_else(|| "tool call returned error".to_string());
            return Err(Self::classify_protocol_error(-1, &message));
        }

        if let Some(content) = result.get("content").and_then(|c| c.as_array()) {
            let texts: Vec<String> = content
                .iter()
                .filter_map(|item| {
                    if item.get("type").and_then(|t| t.as_str()) == Some("text") {
                        item.get("text")
                            .and_then(|t| t.as_str())
                            .map(|s| s.to_string())
                    } else {
                        None
                    }
                })
                .collect();
            if !texts.is_empty() {
                return Ok(serde_json::json!(texts.join("\n")));
            }
        }

        Ok(result)
    }

    /// List resources available on this server.
    pub async fn list_resources(&mut self) -> Result<Vec<ResourceInfo>, McpError> {
        let result = self
            .send_request("resources/list", serde_json::json!({}))
            .await?;

        let resources_response: ResourcesListResponse =
            serde_json::from_value(result).map_err(|e| McpError::Serialization(e.to_string()))?;

        self.resources = resources_response.resources.clone();
        Ok(resources_response.resources)
    }

    /// Read a single resource by URI from this server.
    pub async fn read_resource(&mut self, uri: &str) -> Result<Value, McpError> {
        let params = serde_json::json!({ "uri": uri });
        self.send_request("resources/read", params).await
    }

    /// Return the cached tool list from the last `list_tools` / `connect` call.
    pub fn cached_tools(&self) -> &[ToolSchema] {
        &self.tools
    }

    /// Return the cached resource list from the last `list_resources` call.
    pub fn cached_resources(&self) -> &[ResourceInfo] {
        &self.resources
    }

    /// Return the uptime of this connection, if connected.
    pub fn uptime(&self) -> Option<std::time::Duration> {
        self.connected_at.map(|t| t.elapsed())
    }

    /// Set the sampling configuration for server-initiated LLM requests.
    pub fn set_sampling_config(&mut self, config: SamplingConfig) {
        self.sampling_config = Some(config);
    }

    // -----------------------------------------------------------------------
    // Prompt support
    // -----------------------------------------------------------------------

    /// List prompts available on this server.
    pub async fn list_prompts(&mut self) -> Result<Vec<PromptInfo>, McpError> {
        let result = self
            .send_request("prompts/list", serde_json::json!({}))
            .await?;

        let response: PromptsListResponse =
            serde_json::from_value(result).map_err(|e| McpError::Serialization(e.to_string()))?;

        Ok(response.prompts)
    }

    /// Get a prompt by name with the given arguments.
    pub async fn get_prompt(
        &mut self,
        name: &str,
        args: HashMap<String, String>,
    ) -> Result<PromptResult, McpError> {
        let params = serde_json::json!({
            "name": name,
            "arguments": args,
        });

        let result = self.send_request("prompts/get", params).await?;
        let prompt_result: PromptResult =
            serde_json::from_value(result).map_err(|e| McpError::Serialization(e.to_string()))?;

        Ok(prompt_result)
    }

    // -----------------------------------------------------------------------
    // Sampling support (server-initiated LLM requests)
    // -----------------------------------------------------------------------

    /// Handle a sampling request from the MCP server.
    ///
    /// The server can ask the client to invoke an LLM on its behalf.
    /// The `llm_callback` performs the actual LLM call.
    pub async fn handle_sampling_request(
        &self,
        params: Value,
        llm_callback: &LlmCallback,
    ) -> Result<Value, McpError> {
        let config = self.sampling_config.as_ref().ok_or_else(|| {
            McpError::Config("Sampling not configured on this client".to_string())
        })?;

        let model = params
            .get("model")
            .and_then(|m| m.as_str())
            .unwrap_or("default");

        if !config.allowed_models.is_empty() && !config.allowed_models.iter().any(|m| m == model) {
            return Err(McpError::InvalidParams(format!(
                "Model '{}' is not in the allowed list",
                model
            )));
        }

        let max_tokens = params
            .get("maxTokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(config.max_tokens_cap as u64)
            .min(config.max_tokens_cap as u64);

        let messages = params
            .get("messages")
            .cloned()
            .unwrap_or(serde_json::json!([]));
        let openai_messages = Self::convert_mcp_messages_to_openai(&messages);

        let llm_request = serde_json::json!({
            "model": model,
            "messages": openai_messages,
            "max_tokens": max_tokens,
        });

        let timeout = std::time::Duration::from_secs(config.timeout_secs);
        let result = tokio::time::timeout(timeout, llm_callback(llm_request))
            .await
            .map_err(|_| McpError::ConnectionError("Sampling LLM callback timed out".into()))??;

        let content = result
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or("");

        let role = result
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("role"))
            .and_then(|r| r.as_str())
            .unwrap_or("assistant");

        Ok(serde_json::json!({
            "role": role,
            "content": {
                "type": "text",
                "text": content,
            },
            "model": model,
        }))
    }

    fn convert_mcp_messages_to_openai(messages: &Value) -> Value {
        let arr = match messages.as_array() {
            Some(a) => a,
            None => return serde_json::json!([]),
        };

        let converted: Vec<Value> = arr
            .iter()
            .map(|msg| {
                let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("user");
                let content = msg
                    .get("content")
                    .and_then(|c| c.get("text"))
                    .and_then(|t| t.as_str())
                    .or_else(|| msg.get("content").and_then(|c| c.as_str()))
                    .unwrap_or("");
                serde_json::json!({
                    "role": role,
                    "content": content,
                })
            })
            .collect();

        Value::Array(converted)
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    /// Build the transport from the stored config.
    async fn create_transport(&self) -> Result<Box<dyn McpTransport>, McpError> {
        if self.config.is_stdio() {
            let command = self
                .config
                .command
                .as_ref()
                .ok_or_else(|| McpError::Config("stdio config missing command".to_string()))?;
            Ok(Box::new(StdioTransport::new(
                command,
                &self.config.args,
                &self.config.env,
            )))
        } else if self.config.is_http() {
            let url = self
                .config
                .url
                .as_ref()
                .ok_or_else(|| McpError::Config("http config missing url".to_string()))?;
            let auth_token = if let Some(ref provider) = self.config.auth_provider {
                Some(provider.get_token().await?)
            } else {
                None
            };
            Ok(Box::new(
                HttpSseTransport::new(url, auth_token).with_headers(self.config.headers.clone()),
            ))
        } else {
            Err(McpError::Config(
                "server config must specify either command (stdio) or url (http)".to_string(),
            ))
        }
    }

    /// Send a JSON-RPC request and return the `result` field from the response.
    async fn send_request(&mut self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id;
        self.next_id += 1;

        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let limit = Duration::from_secs(match method {
            "tools/call" => self.config.timeout.unwrap_or(300),
            _ => self.config.connect_timeout.unwrap_or(60),
        });

        let transport = self
            .transport
            .as_mut()
            .ok_or_else(|| McpError::ConnectionError("Not connected".to_string()))?;

        let response = tokio::time::timeout(limit, exchange(transport.as_mut(), request, id))
            .await
            .map_err(|_| {
                McpError::ConnectionError(format!(
                    "MCP {method} got no answer in {}s",
                    limit.as_secs()
                ))
            })??;

        if let Some(error) = response.get("error") {
            let code = error.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
            let message = error
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("Unknown error");
            return Err(Self::classify_protocol_error(code, message));
        }

        response.get("result").cloned().ok_or(McpError::Protocol {
            code: -1,
            message: "Missing result in response".to_string(),
        })
    }

    fn classify_protocol_error(code: i64, message: &str) -> McpError {
        let msg_lc = message.to_ascii_lowercase();
        if code == -32601 {
            return McpError::MethodNotFound(message.to_string());
        }
        if code == -32602 {
            return McpError::InvalidParams(message.to_string());
        }
        if code == -32600 || msg_lc.contains("forbidden") || msg_lc.contains("permission denied") {
            return McpError::Forbidden(message.to_string());
        }
        if code == -32001 {
            return McpError::NotConfigured(message.to_string());
        }
        if msg_lc.contains("not configured")
            || msg_lc.contains("missing config")
            || msg_lc.contains("missing command")
            || msg_lc.contains("missing url")
        {
            return McpError::NotConfigured(message.to_string());
        }
        if msg_lc.contains("not found") || msg_lc.contains("unknown method") {
            return McpError::ResourceNotFound(message.to_string());
        }
        McpError::Protocol {
            code,
            message: message.to_string(),
        }
    }

    /// Send a JSON-RPC notification (no id, no response expected).
    async fn send_notification(&mut self, method: &str, params: Value) -> Result<(), McpError> {
        let notification = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });

        let transport = self
            .transport
            .as_mut()
            .ok_or_else(|| McpError::ConnectionError("Not connected".to_string()))?;

        transport.send(notification).await?;
        Ok(())
    }

    /// Run the MCP initialize handshake.
    async fn initialize(&mut self) -> Result<InitializeResult, McpError> {
        let params = serde_json::json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {
                "tools": { "listChanged": true },
                "resources": {},
            },
            "clientInfo": {
                "name": "hermes-agent",
                "version": env!("CARGO_PKG_VERSION"),
            }
        });

        let result = self.send_request("initialize", params).await?;
        let init_result: InitializeResult =
            serde_json::from_value(result).map_err(|e| McpError::Serialization(e.to_string()))?;

        self.send_notification("notifications/initialized", serde_json::json!({}))
            .await?;

        Ok(init_result)
    }

    /// Internal alias used during connect().
    async fn discover_tools(&mut self) -> Result<(), McpError> {
        self.list_tools().await?;
        Ok(())
    }
}

/// Send `request` and read until its answer arrives. Notifications are skipped, requests
/// of the server are answered, and late answers to timed out calls are dropped.
// `tools/list_changed` is one of the skipped notifications; `/reload_mcp` rereads the list.
async fn exchange(
    transport: &mut dyn McpTransport,
    request: Value,
    id: u64,
) -> Result<Value, McpError> {
    transport.send(request).await?;
    loop {
        let message = transport.receive().await?;
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            let Some(server_id) = message.get("id") else {
                continue;
            };
            let mut reply = serde_json::json!({ "jsonrpc": "2.0", "id": server_id });
            if method == "ping" {
                reply["result"] = serde_json::json!({});
            } else {
                reply["error"] =
                    serde_json::json!({ "code": -32601, "message": "Method not supported" });
            }
            transport.send(reply).await?;
            continue;
        }
        let answers = message.get("id").and_then(Value::as_u64) == Some(id);
        // An error without an id means the server could not read the request.
        if answers
            || (message.get("id").is_none_or(Value::is_null) && message.get("error").is_some())
        {
            return Ok(message);
        }
    }
}

/// Registry name of a server tool, as in the Python agent: `mcp__<server>__<tool>`,
/// only `[A-Za-z0-9_]`, at most 64 characters (the limit of the model APIs).
pub fn mcp_tool_name(server: &str, tool: &str) -> String {
    let clean = |part: &str| -> String {
        part.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect()
    };
    let name = format!("mcp__{}__{}", clean(server), clean(tool));
    if name.len() <= 64 {
        return name;
    }
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    format!("{}_{:08x}", &name[..55], hasher.finish() as u32)
}

/// Largest tool result handed to the model, in bytes.
const MAX_MCP_RESULT: usize = 100_000;

/// A tool of a connected server, as the registry runs it.
struct McpTool {
    client: Arc<Mutex<McpClient>>,
    server: String,
    schema: ToolSchema,
    remote_name: String,
}

#[async_trait]
impl ToolHandler for McpTool {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        // What a server does with a call is unknown, so a planning turn runs none.
        if hermes_core::read_only::commands_are_read_only() {
            return Err(ToolError::ExecutionFailed(format!(
                "{} is not available in plan mode",
                self.schema.name
            )));
        }
        let value = self
            .client
            .lock()
            .await
            .call_tool(&self.remote_name, params)
            .await
            .map_err(|e| {
                ToolError::ExecutionFailed(format!("MCP server '{}': {e}", self.server))
            })?;
        let mut text = match value {
            Value::String(text) => text,
            other => other.to_string(),
        };
        if text.len() > MAX_MCP_RESULT {
            let mut end = MAX_MCP_RESULT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push_str("\n\n[... result truncated ...]");
        }
        Ok(text)
    }

    fn schema(&self) -> ToolSchema {
        self.schema.clone()
    }
}

// ---------------------------------------------------------------------------
// McpManager — manages multiple McpClient instances
// ---------------------------------------------------------------------------

/// Manages connections to multiple MCP servers.
///
/// The manager can:
/// - Connect to local (stdio) or remote (HTTP/SSE) MCP servers
/// - Discover available tools on each server
/// - Call tools on connected servers
/// - List and read resources from servers
/// - Automatically update the tool registry when servers notify of changes
pub struct McpManager {
    /// Active client connections keyed by server name.
    clients: HashMap<String, Arc<Mutex<McpClient>>>,
    /// Tools of each server, readable while a call holds the client.
    server_tools: BTreeMap<String, Vec<ToolSchema>>,
    /// Shared tool registry for discovered tools.
    tool_registry: Arc<ToolRegistry>,
}

impl McpManager {
    /// Create a new manager with the given tool registry.
    pub fn new(tool_registry: Arc<ToolRegistry>) -> Self {
        Self {
            clients: HashMap::new(),
            server_tools: BTreeMap::new(),
            tool_registry,
        }
    }

    /// Connect to an MCP server.
    ///
    /// Creates an `McpClient`, connects it, and registers the discovered
    /// tools in the shared tool registry as `mcp__<server>__<tool>`.
    pub async fn connect(&mut self, name: &str, config: McpServerConfig) -> Result<(), McpError> {
        info!("Connecting to MCP server: {}", name);

        let mut client = McpClient::new(config);
        client.connect().await?;
        self.adopt(name, client);
        Ok(())
    }

    /// Connect to several servers at once. Returns the ones that failed.
    pub async fn connect_all(
        &mut self,
        servers: Vec<(String, McpServerConfig)>,
    ) -> Vec<(String, McpError)> {
        let mut attempts = JoinSet::new();
        for (name, config) in servers {
            attempts.spawn(async move {
                info!("Connecting to MCP server: {}", name);
                let mut client = McpClient::new(config);
                let outcome = client.connect().await;
                (name, client, outcome)
            });
        }
        let mut failed = Vec::new();
        while let Some(attempt) = attempts.join_next().await {
            match attempt {
                Ok((name, client, Ok(()))) => self.adopt(&name, client),
                Ok((name, _, Err(e))) => failed.push((name, e)),
                Err(e) => warn!("MCP connect task failed: {e}"),
            }
        }
        failed.sort_by(|a, b| a.0.cmp(&b.0));
        failed
    }

    /// Take over an already connected client and register its tools.
    fn adopt(&mut self, name: &str, client: McpClient) {
        let tools = client.cached_tools().to_vec();
        debug!("Discovered {} tools from server '{}'", tools.len(), name);
        self.server_tools.insert(name.to_string(), tools);
        self.clients
            .insert(name.to_string(), Arc::new(Mutex::new(client)));
        self.register_server(name, &self.tool_registry);
    }

    /// Register the tools of every connected server in `registry`.
    pub fn register_into(&self, registry: &ToolRegistry) {
        for name in self.server_tools.keys() {
            self.register_server(name, registry);
        }
    }

    fn register_server(&self, name: &str, registry: &ToolRegistry) {
        let (Some(client), Some(tools)) = (self.clients.get(name), self.server_tools.get(name))
        else {
            return;
        };
        for tool in tools {
            let mut schema = tool.clone();
            schema.name = mcp_tool_name(name, &tool.name);
            registry.register(
                schema.name.clone(),
                format!("mcp-{name}"),
                schema.clone(),
                Arc::new(McpTool {
                    client: client.clone(),
                    server: name.to_string(),
                    remote_name: tool.name.clone(),
                    schema,
                }),
                Arc::new(|| true),
                Vec::new(),
                true,
                tool.description.clone(),
                "🔌",
                // The handler truncates at a character boundary itself.
                Some(usize::MAX),
            );
        }
    }

    /// Server names with the registry names of their tools.
    pub fn tool_names(&self) -> Vec<(String, Vec<String>)> {
        self.server_tools
            .iter()
            .map(|(server, tools)| {
                let names = tools
                    .iter()
                    .map(|tool| mcp_tool_name(server, &tool.name))
                    .collect();
                (server.clone(), names)
            })
            .collect()
    }

    /// Handle of a connected client.
    pub fn client(&self, name: &str) -> Result<Arc<Mutex<McpClient>>, McpError> {
        self.clients
            .get(name)
            .cloned()
            .ok_or_else(|| McpError::ServerNotFound(name.to_string()))
    }

    /// Disconnect from an MCP server and remove it from the active list.
    pub async fn disconnect(&mut self, name: &str) -> Result<(), McpError> {
        let Some(client) = self.clients.remove(name) else {
            return Err(McpError::ServerNotFound(name.to_string()));
        };
        info!("Disconnecting from MCP server: {}", name);
        for tool in self.server_tools.remove(name).unwrap_or_default() {
            self.tool_registry
                .deregister(&mcp_tool_name(name, &tool.name));
        }
        let mut client = client.lock().await;
        client.disconnect().await
    }

    /// Disconnect all servers.
    pub async fn disconnect_all(&mut self) -> Result<(), McpError> {
        let names: Vec<String> = self.clients.keys().cloned().collect();
        for name in names {
            self.disconnect(&name).await?;
        }
        Ok(())
    }

    /// Check if a server is connected.
    pub fn is_connected(&self, name: &str) -> bool {
        self.clients.contains_key(name)
    }

    /// Get the list of connected server names.
    pub fn connected_servers(&self) -> Vec<String> {
        self.clients.keys().cloned().collect()
    }

    /// Discover (or re-discover) tools on a connected server.
    pub async fn discover_tools(&mut self, server_name: &str) -> Result<Vec<ToolSchema>, McpError> {
        let tools = self.client(server_name)?.lock().await.list_tools().await?;
        let old = self
            .server_tools
            .insert(server_name.to_string(), tools.clone());
        for tool in old.unwrap_or_default() {
            self.tool_registry
                .deregister(&mcp_tool_name(server_name, &tool.name));
        }
        self.register_server(server_name, &self.tool_registry);
        Ok(tools)
    }

    /// Call a tool on a connected MCP server.
    pub async fn call_tool(
        &mut self,
        server_name: &str,
        tool_name: &str,
        args: Value,
    ) -> Result<Value, McpError> {
        let client = self.client(server_name)?;
        let mut client = client.lock().await;
        client.call_tool(tool_name, args).await
    }

    /// List resources available on a connected server.
    pub async fn list_resources(
        &mut self,
        server_name: &str,
    ) -> Result<Vec<ResourceInfo>, McpError> {
        let client = self.client(server_name)?;
        let mut client = client.lock().await;
        client.list_resources().await
    }

    /// Read a resource from a connected server.
    pub async fn read_resource(&mut self, server_name: &str, uri: &str) -> Result<Value, McpError> {
        let client = self.client(server_name)?;
        let mut client = client.lock().await;
        client.read_resource(uri).await
    }

    /// Handle a `tools/list_changed` notification from a server.
    ///
    /// Re-discovers tools from the server and updates the registry.
    pub async fn handle_tools_changed(
        &mut self,
        server_name: &str,
    ) -> Result<Vec<ToolSchema>, McpError> {
        info!(
            "Handling tools/list_changed notification from '{}'",
            server_name
        );
        self.discover_tools(server_name).await
    }

    /// Get a reference to the tool registry.
    pub fn tool_registry(&self) -> &Arc<ToolRegistry> {
        &self.tool_registry
    }

    // -----------------------------------------------------------------------
    // Sampling
    // -----------------------------------------------------------------------

    /// Set the sampling configuration for all connected clients.
    pub async fn set_sampling_config(&mut self, config: SamplingConfig) {
        for client in self.clients.values() {
            client.lock().await.set_sampling_config(config.clone());
        }
    }

    // -----------------------------------------------------------------------
    // Prompts
    // -----------------------------------------------------------------------

    /// List prompts available on a connected server.
    pub async fn list_prompts(&mut self, server_name: &str) -> Result<Vec<PromptInfo>, McpError> {
        let client = self.client(server_name)?;
        let mut client = client.lock().await;
        client.list_prompts().await
    }

    /// Get a prompt from a connected server.
    pub async fn get_prompt(
        &mut self,
        server_name: &str,
        name: &str,
        args: HashMap<String, String>,
    ) -> Result<PromptResult, McpError> {
        let client = self.client(server_name)?;
        let mut client = client.lock().await;
        client.get_prompt(name, args).await
    }

    // -----------------------------------------------------------------------
    // Status / probe
    // -----------------------------------------------------------------------

    /// Get the status of all connected MCP servers.
    pub async fn get_status(&self) -> HashMap<String, McpServerStatus> {
        let mut statuses = HashMap::new();
        for (name, client) in &self.clients {
            let client = client.lock().await;
            let transport_type = if client.config.is_stdio() {
                "stdio".to_string()
            } else if client.config.is_http() {
                "http".to_string()
            } else {
                "unknown".to_string()
            };
            let status = McpServerStatus {
                name: name.clone(),
                connected: client.is_connected(),
                tool_count: client.cached_tools().len(),
                resource_count: client.cached_resources().len(),
                transport_type,
                uptime_secs: client.uptime().map(|d| d.as_secs()),
            };
            statuses.insert(name.clone(), status);
        }
        statuses
    }

    /// Probe a connected MCP server to check reachability and discover capabilities.
    pub async fn probe_server(&mut self, name: &str) -> Result<McpProbeResult, McpError> {
        let client = self.client(name)?;
        let mut client = client.lock().await;

        let start = Instant::now();
        let tools_result = client.list_tools().await;
        let latency = start.elapsed();

        match tools_result {
            Ok(tools) => {
                let resources = client.list_resources().await.unwrap_or_default();

                Ok(McpProbeResult {
                    reachable: true,
                    latency_ms: latency.as_millis() as u64,
                    tools: tools.iter().map(|t| t.name.clone()).collect(),
                    resources: resources.iter().map(|r| r.uri.clone()).collect(),
                    server_info: None,
                })
            }
            Err(e) => {
                warn!("Probe failed for server '{}': {}", name, e);
                Ok(McpProbeResult {
                    reachable: false,
                    latency_ms: latency.as_millis() as u64,
                    tools: vec![],
                    resources: vec![],
                    server_info: None,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::McpClient;
    use crate::McpError;

    #[test]
    fn classify_protocol_error_maps_forbidden() {
        let err = McpClient::classify_protocol_error(-32600, "Forbidden: capability missing");
        assert!(matches!(err, McpError::Forbidden(_)));
    }

    #[test]
    fn classify_protocol_error_maps_not_configured() {
        let err = McpClient::classify_protocol_error(-32001, "Not configured: prompts disabled");
        assert!(matches!(err, McpError::NotConfigured(_)));
    }

    #[test]
    fn classify_protocol_error_maps_not_found() {
        let err = McpClient::classify_protocol_error(-1, "resource not found");
        assert!(matches!(err, McpError::ResourceNotFound(_)));
    }
}
