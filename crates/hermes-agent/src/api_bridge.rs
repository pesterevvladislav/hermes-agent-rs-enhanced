//! OpenAI Responses API (Codex) protocol implementation.
//!
//! The Responses API (`POST /v1/responses`) is used by OpenAI Codex and similar
//! models. It differs from chat completions in request/response format.

use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use eventsource_stream::{EventStreamError, Eventsource};
use futures::stream::BoxStream;
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use hermes_config::LlmProviderConfig;

use hermes_core::{
    AgentError, FunctionCall, FunctionCallDelta, LlmProvider, LlmResponse, Message, MessageRole,
    StreamChunk, StreamDelta, ToolCall, ToolCallDelta, ToolSchema, UsageStats,
};

use crate::credential_pool::CredentialPool;
use crate::provider::{
    is_local_address, request_limit, send_error, stream_idle_limit, watched_body, within,
};
use crate::rate_limit::RateLimitTracker;

/// OpenAI Responses API provider for Codex models.
#[derive(Debug, Clone)]
pub struct CodexProvider {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    client: Client,
    subscription: bool,
    key_cmd: Option<String>,
    key_timeout: Duration,
    headers: HashMap<String, String>,
    pub rate_limiter: Option<Arc<RateLimitTracker>>,
    pub credential_pool: Option<Arc<CredentialPool>>,
}

impl CodexProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: api_key.into(),
            model: "codex-mini-latest".to_string(),
            client: hermes_tools::net::shared_client(),
            subscription: false,
            key_cmd: None,
            key_timeout: Duration::ZERO,
            headers: HashMap::new(),
            rate_limiter: None,
            credential_pool: None,
        }
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    pub fn with_subscription(mut self) -> Self {
        self.subscription = true;
        self
    }

    /// Workspace hints for the Codex backend. Authentication is checked by the server.
    pub fn subscription_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("originator", HeaderValue::from_static("hermes-agent"));
        headers.insert(
            "user-agent",
            HeaderValue::from_static(concat!("HermesAgent/", env!("CARGO_PKG_VERSION"))),
        );
        let Some(claims) = token
            .split('.')
            .nth(1)
            .and_then(|payload| URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok())
            .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
        else {
            return headers;
        };
        let auth = &claims["https://api.openai.com/auth"];
        let claim = |name: &str| {
            auth[name]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| HeaderValue::from_str(s).ok())
        };
        if let Some(id) = claim("chatgpt_account_id") {
            headers.insert("chatgpt-account-id", id);
        }
        if let Some(region) =
            claim("chatgpt_data_residency").or_else(|| claim("chatgpt_compute_residency"))
        {
            headers.insert("x-openai-internal-codex-residency", region);
        }
        headers
    }

    pub(crate) fn with_custom_config(
        mut self,
        config: &LlmProviderConfig,
        timeout: u64,
        session_id: &str,
    ) -> Self {
        self.key_cmd = config.key_cmd.clone();
        self.key_timeout = Duration::from_secs(timeout);
        self.headers = config.extra_headers.clone();
        if let Some(header) = &config.session_affinity_header {
            self.headers.insert(header.clone(), session_id.to_owned());
        }
        self
    }

    pub fn with_rate_limiter(mut self, tracker: Arc<RateLimitTracker>) -> Self {
        self.rate_limiter = Some(tracker);
        self
    }

    pub fn with_credential_pool(mut self, pool: Arc<CredentialPool>) -> Self {
        self.credential_pool = Some(pool);
        self
    }

    async fn effective_api_key(&self) -> Result<String, AgentError> {
        if let Some(ref pool) = self.credential_pool {
            return Ok(pool.get_key());
        }
        let Some(command) = &self.key_cmd else {
            return if self.api_key.trim().is_empty() {
                Err(AgentError::AuthFailed(
                    "Missing Responses API credential".into(),
                ))
            } else {
                Ok(self.api_key.clone())
            };
        };
        return crate::agent_builder::run_key_cmd(command, self.key_timeout).await;
    }

    fn request(&self, api_key: &str, body: &Value) -> reqwest::RequestBuilder {
        let url = format!("{}/responses", self.base_url.trim_end_matches('/'));
        let mut request = self.client.post(url).bearer_auth(api_key).json(body);
        if self.subscription {
            request = request
                .headers(Self::subscription_headers(api_key))
                .header("accept", "text/event-stream");
        }
        for (name, value) in &self.headers {
            if !name.eq_ignore_ascii_case("authorization") {
                request = request.header(name, value);
            }
        }
        request
    }

    async fn check_rate_limit(&self) {
        if let Some(ref tracker) = self.rate_limiter {
            if let Some(wait_duration) = tracker.should_wait() {
                tracing::info!("Rate limited, waiting {:?}", wait_duration);
                tokio::time::sleep(wait_duration).await;
            }
        }
    }

    fn update_rate_limit(&self, headers: &reqwest::header::HeaderMap) {
        if let Some(ref tracker) = self.rate_limiter {
            tracker.update_from_headers(headers);
        }
    }

    /// Convert internal messages to the Responses API input format.
    ///
    /// The Responses API uses a flat `input` array with items of different types:
    /// - `{ "role": "user", "content": "..." }`
    /// - `{ "role": "assistant", "content": "..." }`
    /// - `{ "type": "function_call", "name": "...", "arguments": "...", "call_id": "..." }`
    /// - `{ "type": "function_call_output", "call_id": "...", "output": "..." }`
    fn convert_input(messages: &[Message]) -> Vec<Value> {
        let mut input = Vec::new();
        for msg in messages {
            match msg.role {
                MessageRole::System => {
                    input.push(serde_json::json!({
                        "role": "system",
                        "content": msg.content.as_deref().unwrap_or("")
                    }));
                }
                MessageRole::User if !msg.images.is_empty() => {
                    input.push(serde_json::json!({
                        "role": "user",
                        "content": crate::images::responses_content(msg.content.as_deref(), &msg.images)
                    }));
                }
                MessageRole::User => {
                    input.push(serde_json::json!({
                        "role": "user",
                        "content": msg.content.as_deref().unwrap_or("")
                    }));
                }
                MessageRole::Assistant => {
                    if let Some(ref text) = msg.content {
                        if !text.is_empty() {
                            input.push(serde_json::json!({
                                "role": "assistant",
                                "content": text
                            }));
                        }
                    }
                    if let Some(ref tool_calls) = msg.tool_calls {
                        for tc in tool_calls {
                            input.push(serde_json::json!({
                                "type": "function_call",
                                "name": tc.function.name,
                                "arguments": tc.function.arguments,
                                "call_id": tc.id
                            }));
                        }
                    }
                }
                MessageRole::Tool => {
                    input.push(serde_json::json!({
                        "type": "function_call_output",
                        "call_id": msg.tool_call_id.as_deref().unwrap_or(""),
                        "output": msg.content.as_deref().unwrap_or("")
                    }));
                }
            }
        }
        input
    }

    /// Convert tool schemas to Responses API function format.
    fn convert_tools(tools: &[ToolSchema]) -> Vec<Value> {
        tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters
                })
            })
            .collect()
    }

    /// Parse a Responses API response.
    fn parse_response(json: &Value) -> Result<LlmResponse, AgentError> {
        let mut content_text = String::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();

        if let Some(output) = json.get("output").and_then(|o| o.as_array()) {
            for item in output {
                let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
                match item_type {
                    "message" => {
                        if let Some(content) = item.get("content").and_then(|c| c.as_array()) {
                            for block in content {
                                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                                    content_text.push_str(text);
                                }
                            }
                        }
                    }
                    "function_call" => {
                        let id = item
                            .get("call_id")
                            .and_then(|i| i.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(|n| n.as_str())
                            .unwrap_or("")
                            .to_string();
                        let arguments = item
                            .get("arguments")
                            .and_then(|a| a.as_str())
                            .unwrap_or("{}")
                            .to_string();
                        tool_calls.push(ToolCall {
                            id,
                            function: FunctionCall { name, arguments },
                        });
                    }
                    _ => {}
                }
            }
        }

        let usage = json.get("usage").map(|u| {
            // Responses `input_tokens` already holds the cached part.
            let input = u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
            let output = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
            let details = u.get("input_tokens_details");
            let detail = |key: &str| {
                details
                    .and_then(|d| d.get(key))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
            };
            UsageStats {
                prompt_tokens: input,
                completion_tokens: output,
                total_tokens: input + output,
                estimated_cost: None,
                cache_read_tokens: detail("cached_tokens"),
                cache_write_tokens: detail("cache_creation_tokens"),
            }
        });

        let model = json
            .get("model")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown")
            .to_string();

        let stop_reason = json
            .get("status")
            .and_then(|s| s.as_str())
            .map(|s| match s {
                "completed" => "stop".to_string(),
                "incomplete" => "length".to_string(),
                other => other.to_string(),
            });

        let message = Message {
            role: MessageRole::Assistant,
            content: if content_text.is_empty() {
                None
            } else {
                Some(content_text)
            },
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            cache_control: None,
            reasoning_signature: None,
            sent_at: None,
            images: Vec::new(),
            finish_reason: None,
        };

        Ok(LlmResponse {
            message,
            usage,
            model,
            finish_reason: stop_reason,
        })
    }

    fn request_body(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Value {
        let model = model.unwrap_or(&self.model);
        let messages = crate::images::visible_to(messages, model);
        let messages = &messages[..];
        let mut input = Self::convert_input(messages);
        let mut body = serde_json::json!({"model": model});
        if !tools.is_empty() {
            body["tools"] = Value::Array(Self::convert_tools(tools));
        }
        if self.subscription {
            let instructions = messages
                .iter()
                .filter(|m| m.role == MessageRole::System)
                .filter_map(|m| m.content.as_deref())
                .collect::<Vec<_>>()
                .join("\n\n");
            input.retain(|item| item["role"] != "system");
            // GPT-6.2+ appends top-level instructions after input, losing prefix caching.
            lazy_static::lazy_static! {
                static ref DEVELOPER_PROMPT: regex::Regex = regex::Regex::new(
                    r"(?i)(?:^|[/:.])gpt-(?:6\.(?:[2-9]|[1-9]\d+)|[7-9]|[1-9]\d+)(?:[-.]|$)"
                ).unwrap();
            }
            if DEVELOPER_PROMPT.is_match(model) && !instructions.trim().is_empty() {
                input.insert(
                    0,
                    serde_json::json!({
                        "type": "message", "role": "developer",
                        "content": [{"type": "input_text", "text": instructions}],
                    }),
                );
            } else {
                body["instructions"] = Value::String(instructions);
            }
            body["stream"] = Value::Bool(true);
            body["store"] = Value::Bool(false);
            if let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) {
                for tool in tools {
                    tool["strict"] = Value::Bool(false);
                }
                body["tool_choice"] = "auto".into();
                body["parallel_tool_calls"] = true.into();
            }
        } else {
            if let Some(mt) = max_tokens {
                body["max_output_tokens"] = mt.into();
            }
            if let Some(temp) = temperature {
                body["temperature"] = temp.into();
            }
        }
        body["input"] = Value::Array(input);
        if let Some(effort) = extra_body
            .and_then(|e| e.get("reasoning_effort"))
            .and_then(Value::as_str)
            .filter(|e| !matches!(*e, "none" | "off"))
        {
            // Python codex transport: reasoning {effort, summary: "auto"} so summaries are returned.
            body["reasoning"] = serde_json::json!({"effort": effort, "summary": "auto"});
        }
        if let Some(Value::Object(extra)) = extra_body {
            for (key, value) in extra {
                if key == "reasoning_effort" {
                    continue;
                }
                if self.subscription
                    && matches!(
                        key.as_str(),
                        "stream"
                            | "store"
                            | "temperature"
                            | "max_output_tokens"
                            | "max_tokens"
                            | "strict_api"
                            | "strict_tool_calls"
                            | "provider_strict"
                    )
                {
                    continue;
                }
                body[key] = value.clone();
            }
        }
        body
    }

    async fn send(&self, body: &Value) -> Result<reqwest::Response, AgentError> {
        self.check_rate_limit().await;
        let api_key = self.effective_api_key().await?;
        // A streamed answer starts at once, a whole one only when it is ready
        let limit = if body["stream"] == true {
            stream_idle_limit(None, is_local_address(&self.base_url))
        } else {
            request_limit(None)
        };
        let resp = within(limit, async {
            self.request(&api_key, body)
                .send()
                .await
                .map_err(|e| send_error("HTTP request failed", &e))
        })
        .await?;
        self.update_rate_limit(resp.headers());
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        if status == StatusCode::UNAUTHORIZED {
            return Err(AgentError::AuthFailed(format!(
                "Responses API HTTP {status}"
            )));
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(AgentError::RateLimited {
                retry_after_secs: resp
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse().ok()),
            });
        }
        let body = resp.text().await.unwrap_or_default();
        Err(AgentError::LlmApi(format!("API error {status}: {body}")))
    }

    fn events(
        resp: reqwest::Response,
        idle: Duration,
    ) -> BoxStream<'static, Result<ResponseEvent, AgentError>> {
        async_stream::try_stream! {
            let mut events = watched_body(resp, idle).eventsource();
            // output_index includes reasoning and message items; tool indices must be dense.
            let mut items = BTreeMap::<u64, Value>::new();
            while let Some(event) = events.next().await {
                let event = event.map_err(|e| match e {
                    // The body's own error keeps its type for the retry loop
                    EventStreamError::Transport(e) => e,
                    e => AgentError::LlmApi(format!("Responses stream: {e}")),
                })?;
                if event.data.trim() == "[DONE]" {
                    break;
                }
                let json: Value = serde_json::from_str(&event.data)
                    .map_err(|e| AgentError::LlmApi(format!("Invalid Responses event: {e}")))?;
                let kind = json["type"].as_str().unwrap_or(&event.event);
                let index = json["output_index"].as_u64().unwrap_or(0);
                match kind {
                    "response.output_text.delta" | "response.refusal.delta" => {
                        if let Some(delta) = json["delta"].as_str() {
                            yield ResponseEvent::Text(delta.to_owned());
                        }
                    }
                    "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                        if let Some(delta) = json["delta"].as_str() {
                            yield ResponseEvent::Thinking(delta.to_owned());
                        }
                    }
                    "response.output_item.added" | "response.output_item.done"
                        if json["item"]["type"] == "function_call" ||
                           (kind == "response.output_item.done" && json["item"]["type"] == "message") => {
                            items.insert(index, json["item"].clone());
                        }
                    "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                        let item = items.entry(index).or_insert_with(|| serde_json::json!({
                            "type": "function_call",
                            "call_id": json["call_id"],
                            "name": json["name"],
                            "arguments": ""
                        }));
                        if let Some(args) = json["arguments"].as_str() {
                            item["arguments"] = args.into();
                        } else if let Some(delta) = json["delta"].as_str() {
                            if let Value::String(args) = &mut item["arguments"] {
                                args.push_str(delta);
                            } else {
                                Err(AgentError::InvalidToolCall("Missing Responses arguments".into()))?;
                            }
                        }
                    }
                    "response.completed" | "response.incomplete" => {
                        let mut response = json["response"].clone();
                        if !response.is_object() {
                            Err(AgentError::LlmApi("Missing Responses result".into()))?;
                        }
                        response["status"] = kind.trim_start_matches("response.").into();
                        if !items.is_empty() {
                            let mut output = response["output"].as_array().cloned().unwrap_or_default();
                            let has_message = output.iter().any(|i| i["type"] == "message");
                            for item in items.into_values() {
                                let duplicate = if item["type"] == "message" {
                                    has_message
                                } else {
                                    output.iter().any(|i| i["call_id"] == item["call_id"])
                                };
                                if !duplicate {
                                    output.push(item);
                                }
                            }
                            response["output"] = Value::Array(output);
                        }
                        let result = Self::parse_response(&response)?;
                        if let Some(tools) = &result.message.tool_calls {
                            for call in tools {
                                if call.id.is_empty() || call.function.name.is_empty() ||
                                   serde_json::from_str::<Value>(&call.function.arguments).is_err() {
                                    Err(AgentError::InvalidToolCall("Incomplete Responses function call".into()))?;
                                }
                            }
                        }
                        yield ResponseEvent::Complete(Box::new(result));
                        return;
                    }
                    "error" | "response.failed" => {
                        let reason = json["response"]["error"]["message"].as_str()
                            .or_else(|| json["error"]["message"].as_str())
                            .or_else(|| json["message"].as_str())
                            .unwrap_or("Responses request failed");
                        Err(AgentError::LlmApi(reason.to_string()))?;
                    }
                    _ => {}
                }
            }
            Err(AgentError::Io("Responses stream ended before completion".into()))?;
        }.boxed()
    }
}

enum ResponseEvent {
    Text(String),
    Thinking(String),
    Complete(Box<LlmResponse>),
}

#[async_trait]
impl LlmProvider for CodexProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        let body = self.request_body(messages, tools, max_tokens, temperature, model, extra_body);
        let resp = self.send(&body).await?;
        if !self.subscription {
            let json = within(request_limit(None), async {
                resp.json()
                    .await
                    .map_err(|e| AgentError::Io(format!("Failed to parse response: {e}")))
            })
            .await?;
            return Self::parse_response(&json);
        }
        let idle = stream_idle_limit(None, is_local_address(&self.base_url));
        let mut events = Self::events(resp, idle);
        let mut text = String::new();
        while let Some(event) = events.next().await {
            match event? {
                ResponseEvent::Text(delta) => text.push_str(&delta),
                ResponseEvent::Thinking(_) => {}
                ResponseEvent::Complete(mut result) => {
                    if result.message.content.is_none() && !text.is_empty() {
                        result.message.content = Some(text);
                    }
                    return Ok(*result);
                }
            }
        }
        Err(AgentError::LlmApi("Missing Responses result".into()))
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        let provider = self.clone();
        let mut body =
            self.request_body(messages, tools, max_tokens, temperature, model, extra_body);
        body["stream"] = true.into();
        async_stream::try_stream! {
            let idle = stream_idle_limit(None, is_local_address(&provider.base_url));
            let mut events = Self::events(provider.send(&body).await?, idle);
            let mut saw_text = false;
            while let Some(event) = events.next().await {
                match event? {
                    ResponseEvent::Text(delta) => {
                        saw_text |= !delta.is_empty();
                        yield StreamChunk {
                            delta: Some(StreamDelta { content: Some(delta), tool_calls: None, extra: None }),
                            finish_reason: None,
                            usage: None,
                        };
                    }
                    ResponseEvent::Thinking(delta) => {
                        yield StreamChunk {
                            delta: Some(StreamDelta {
                                content: None,
                                tool_calls: None,
                                extra: Some(serde_json::json!({"thinking": delta})),
                            }),
                            finish_reason: None,
                            usage: None,
                        };
                    }
                    ResponseEvent::Complete(result) => {
                        let content = result.message.content.filter(|_| !saw_text);
                        let tool_calls = result.message.tool_calls.map(|calls| {
                            calls.into_iter().enumerate().map(|(index, call)| ToolCallDelta {
                                index: index as u32,
                                id: Some(call.id),
                                function: Some(FunctionCallDelta {
                                    name: Some(call.function.name),
                                    arguments: Some(call.function.arguments),
                                }),
                            }).collect()
                        });
                        yield StreamChunk {
                            delta: (content.is_some() || tool_calls.is_some())
                                .then_some(StreamDelta { content, tool_calls, extra: None }),
                            finish_reason: result.finish_reason,
                            usage: result.usage,
                        };
                    }
                }
            }
        }.boxed()
    }

    /// A ChatGPT subscription enforces a smaller window than the direct API gives for
    /// the same model, so the model table of the caller would be too large.
    async fn context_window(&self, model: &str) -> Option<u64> {
        if !self.subscription {
            return None;
        }
        codex_oauth_context_window(model)
    }
}

/// Windows that Codex enforces for a ChatGPT subscription (OAuth). The same entries as
/// `_CODEX_OAUTH_CONTEXT_FALLBACK` of the Python reference (`agent/model_metadata.py`).
/// `gpt-5.3-codex-spark` is listed so that `gpt-5.3-codex` does not win for it.
const CODEX_OAUTH_CONTEXT_FALLBACK: &[(&str, u64)] = &[
    ("gpt-6.2-astra", 272_000),
    ("gpt-6.2-sol", 500_000),
    ("gpt-6-astra", 272_000),
    ("gpt-6.1-sol", 500_000),
    ("gpt-6.1-terra", 500_000),
    ("gpt-6-sol", 272_000),
    ("gpt-6-luna", 272_000),
    ("gpt-5.1-codex-max", 272_000),
    ("gpt-5.1-codex-mini", 272_000),
    ("gpt-5.3-codex", 272_000),
    ("gpt-5.3-codex-spark", 128_000),
    ("gpt-5.2-codex", 272_000),
    ("gpt-5.4-mini", 272_000),
    ("gpt-5.6-sol", 272_000),
    ("gpt-5.6-terra", 272_000),
    ("gpt-5.6-luna", 272_000),
    ("gpt-daybreak-blue-latest", 272_000),
    ("gpt-5.5", 272_000),
    ("gpt-5.4", 272_000),
    ("gpt-5.2", 272_000),
    ("gpt-5", 272_000),
];

/// The window of the longest table key that the model name contains. Dots and dashes in
/// the version are the same (`gpt-5.5` and `gpt-5-5`), as in the Python reference.
fn codex_oauth_context_window(model: &str) -> Option<u64> {
    let model = model.to_lowercase().replace('.', "-");
    CODEX_OAUTH_CONTEXT_FALLBACK
        .iter()
        .filter(|(key, _)| model.contains(&key.replace('.', "-")))
        .max_by_key(|(key, _)| key.len())
        .map(|(_, window)| *window)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn responses_input_holds_the_picture_once_as_a_data_url() {
        use base64::Engine;
        let tmp = tempfile::tempdir().unwrap();
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(tmp.path());
        let attachment = crate::images::store_bytes(tmp.path(), crate::images::tiny_png()).unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(crate::images::tiny_png());
        let mut message = Message::user("what is this");
        message.images = vec![attachment];
        let input = Value::Array(CodexProvider::convert_input(&[message]));
        assert_eq!(input.to_string().matches(&data).count(), 1);
        assert_eq!(input[0]["content"][0]["type"], "input_text");
        assert_eq!(input[0]["content"][1]["type"], "input_image");
        assert_eq!(
            input[0]["content"][1]["image_url"],
            format!("data:image/png;base64,{data}")
        );
    }

    #[test]
    fn responses_input_without_a_picture_is_unchanged() {
        let input = CodexProvider::convert_input(&[Message::user("hi")]);
        assert_eq!(
            input,
            vec![serde_json::json!({"role": "user", "content": "hi"})]
        );
    }

    async fn responses_server(
        status: &'static str,
        body: &'static str,
    ) -> (CodexProvider, tokio::task::JoinHandle<Value>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = CodexProvider::new("test").with_base_url(format!(
            "http://{}/backend-api/codex",
            listener.local_addr().unwrap()
        ));
        let request = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            let request = loop {
                assert_ne!(socket.read_buf(&mut data).await.unwrap(), 0);
                let Some(end) = data.windows(4).position(|s| s == b"\r\n\r\n") else {
                    continue;
                };
                if let Ok(json) = serde_json::from_slice(&data[end + 4..]) {
                    break json;
                }
            };
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            request
        });
        (provider, request)
    }

    #[tokio::test]
    async fn responses_stream_keeps_parallel_tool_ids_and_arguments() {
        let (provider, request) = responses_server("200 OK", concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Привет\"}\r\n\r\n",
            "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"call_id\":\"a\",\"name\":\"one\",\"arguments\":\"\"}}\n\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":1,\"delta\":\"{}\"}\n\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":2,\"item\":{\"type\":\"function_call\",\"call_id\":\"b\",\"name\":\"two\",\"arguments\":\"{}\"}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":4,\"output_tokens\":2}}}\n\n",
        )).await;
        let mut stream = provider.chat_completion_stream(&[], &[], None, None, None, None);
        let mut text = String::new();
        let mut calls = Vec::new();
        let mut usage = None;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            if let Some(delta) = chunk.delta {
                text.push_str(&delta.content.unwrap_or_default());
                calls.extend(delta.tool_calls.unwrap_or_default());
            }
            usage = chunk.usage;
        }
        assert_eq!(request.await.unwrap()["stream"], true);
        assert_eq!(text, "Привет");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id.as_deref(), Some("a"));
        assert_eq!(
            calls[0].function.as_ref().unwrap().arguments.as_deref(),
            Some("{}")
        );
        assert_eq!(calls[1].index, 1);
        assert_eq!(calls[1].id.as_deref(), Some("b"));
        assert_eq!(usage.unwrap().total_tokens, 6);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn custom_responses_request_uses_helper_token_and_session_header() {
        let config = LlmProviderConfig {
            key_cmd: Some("printf '%s' '{\"access_token\":\"fixture-token\"}'".into()),
            extra_headers: HashMap::from([("x-fixture-client".into(), "hermes".into())]),
            session_affinity_header: Some("x-opencode-session".into()),
            ..Default::default()
        };
        let provider = CodexProvider::new("")
            .with_base_url("https://example.test/openai/v1")
            .with_custom_config(&config, 5, "fixture-session");
        let key = provider.effective_api_key().await.unwrap();
        let request = provider
            .request(&key, &serde_json::json!({}))
            .build()
            .unwrap();
        assert_eq!(request.url().path(), "/openai/v1/responses");
        assert_eq!(request.headers()["authorization"], "Bearer fixture-token");
        assert_eq!(request.headers()["x-opencode-session"], "fixture-session");
        assert_eq!(request.headers()["x-fixture-client"], "hermes");
        assert!(!request.headers().contains_key("originator"));
    }

    #[tokio::test]
    async fn subscription_window_follows_the_codex_oauth_table() {
        let provider = CodexProvider::new("test").with_subscription();
        for (model, window) in [
            // The direct API gives 1 050 000 for gpt-5.5; a subscription gets less.
            ("gpt-5.5", Some(272_000)),
            ("gpt-5.3-codex-spark", Some(128_000)),
            ("gpt-5.3-codex", Some(272_000)),
            ("gpt-6.2-sol", Some(500_000)),
            // The longest key that the name contains wins; a prefix or a date does not matter.
            ("gpt-5.4-mini", Some(272_000)),
            ("openai/gpt-5.5", Some(272_000)),
            ("gpt-5.5-2026-04-23", Some(272_000)),
            ("GPT-5.3-Codex-Spark", Some(128_000)),
            ("gpt-5-5", Some(272_000)),
            ("openai/gpt-5.3-codex-spark-2026-02-12", Some(128_000)),
            ("llama3:8b", None),
            ("", None),
        ] {
            assert_eq!(provider.context_window(model).await, window, "{model}");
        }
    }

    #[tokio::test]
    async fn window_without_subscription_is_left_to_the_model_table() {
        let provider = CodexProvider::new("test");
        assert_eq!(provider.context_window("gpt-5.5").await, None);
    }

    #[test]
    fn subscription_uses_account_and_residency_hints() {
        let claims = URL_SAFE_NO_PAD.encode(
            br#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct","chatgpt_compute_residency":"eu"}}"#,
        );
        let headers = CodexProvider::subscription_headers(&format!("a.{claims}.b"));
        assert_eq!(headers["chatgpt-account-id"], "acct");
        assert_eq!(headers["x-openai-internal-codex-residency"], "eu");
        assert!(!CodexProvider::subscription_headers("opaque").contains_key("chatgpt-account-id"));
    }

    #[test]
    fn subscription_keeps_developer_prompt_in_cached_prefix_for_new_models() {
        let provider = CodexProvider::new("test").with_subscription();
        let messages = [Message::system("Rules"), Message::user("Question")];
        let body = provider.request_body(&messages, &[], None, None, Some("gpt-6.2-sol"), None);
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(body["input"][0]["content"][0]["text"], "Rules");
        assert_eq!(body["input"][1]["role"], "user");
        assert!(body.get("instructions").is_none());
    }

    #[tokio::test]
    async fn subscription_uses_sse_even_for_one_shot_requests() {
        let (provider, request) = responses_server("200 OK", concat!(
            "event: response.output_text.delta\ndata: {\"delta\":\"OK\"}\n\n",
            "event: response.completed\ndata: {\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n",
        )).await;
        let reply = provider
            .with_subscription()
            .chat_completion(
                &[Message::system("Instructions"), Message::user("Hello")],
                &[],
                Some(100),
                Some(0.5),
                None,
                Some(&serde_json::json!({"strict_api":true})),
            )
            .await
            .unwrap();
        let body = request.await.unwrap();
        assert_eq!(body["instructions"], "Instructions");
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
        assert_eq!(body["input"][0]["role"], "user");
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert!(body.get("temperature").is_none());
        assert!(body.get("max_output_tokens").is_none());
        assert!(body.get("strict_api").is_none());
        assert_eq!(reply.message.content.as_deref(), Some("OK"));
    }

    #[tokio::test]
    async fn reasoning_summary_is_requested_and_streamed_as_thinking() {
        let (provider, request) = responses_server("200 OK", concat!(
            "event: response.reasoning_summary_text.delta\ndata: {\"delta\":\"Думаю\"}\n\n",
            "event: response.output_text.delta\ndata: {\"delta\":\"OK\"}\n\n",
            "event: response.completed\ndata: {\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n",
        )).await;
        let extra = serde_json::json!({"reasoning_effort":"high"});
        let chunks: Vec<_> = provider
            .with_subscription()
            .chat_completion_stream(&[Message::user("Hi")], &[], None, None, None, Some(&extra))
            .collect()
            .await;
        let body = request.await.unwrap();
        assert_eq!(body["reasoning"]["effort"], "high");
        assert_eq!(body["reasoning"]["summary"], "auto");
        assert!(body.get("reasoning_effort").is_none());
        let thinking = chunks
            .iter()
            .filter_map(|c| c.as_ref().ok()?.delta.as_ref()?.extra.as_ref()?["thinking"].as_str())
            .collect::<String>();
        assert_eq!(thinking, "Думаю");
    }

    #[tokio::test]
    async fn subscription_rejects_failed_or_truncated_streams() {
        for data in [
            "data: {\"type\":\"response.failed\"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
        ] {
            let (provider, request) = responses_server("200 OK", data).await;
            let result = provider
                .with_subscription()
                .chat_completion(&[], &[], None, None, None, None)
                .await;
            request.await.unwrap();
            // A cut stream is an I/O error: the retry loop tries it again
            assert!(matches!(
                result,
                Err(AgentError::LlmApi(_) | AgentError::Io(_))
            ));
        }
    }

    #[tokio::test]
    async fn subscription_distinguishes_auth_and_rate_limits() {
        for status in [
            "401 Unauthorized",
            "429 Too Many Requests\r\nRetry-After: 7",
        ] {
            let (provider, request) = responses_server(status, "").await;
            let error = provider
                .with_subscription()
                .chat_completion(&[], &[], None, None, None, None)
                .await
                .unwrap_err();
            request.await.unwrap();
            if status.starts_with("401") {
                assert!(matches!(error, AgentError::AuthFailed(_)));
            } else {
                assert!(matches!(
                    error,
                    AgentError::RateLimited {
                        retry_after_secs: Some(7)
                    }
                ));
            }
        }
    }

    #[test]
    fn test_convert_input_basic() {
        let messages = vec![
            Message::system("You are helpful"),
            Message::user("Hello"),
            Message::assistant("Hi!"),
        ];
        let input = CodexProvider::convert_input(&messages);
        assert_eq!(input.len(), 3);
        assert_eq!(input[0]["role"], "system");
        assert_eq!(input[1]["role"], "user");
        assert_eq!(input[2]["role"], "assistant");
    }

    #[test]
    fn test_convert_input_with_tool_calls() {
        let messages = vec![
            Message::user("Read file"),
            Message {
                role: MessageRole::Assistant,
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_1".to_string(),
                    function: FunctionCall {
                        name: "read_file".to_string(),
                        arguments: r#"{"path":"test.txt"}"#.to_string(),
                    },
                }]),
                tool_call_id: None,
                name: None,
                reasoning_content: None,
                cache_control: None,
                reasoning_signature: None,
                sent_at: None,
                images: Vec::new(),
                finish_reason: None,
            },
            Message::tool_result("call_1", "file contents"),
        ];
        let input = CodexProvider::convert_input(&messages);
        assert_eq!(input.len(), 3);
        assert_eq!(input[1]["type"], "function_call");
        assert_eq!(input[1]["name"], "read_file");
        assert_eq!(input[2]["type"], "function_call_output");
        assert_eq!(input[2]["call_id"], "call_1");
    }

    #[test]
    fn test_parse_response_text() {
        let json = serde_json::json!({
            "output": [
                {
                    "type": "message",
                    "content": [{"type": "output_text", "text": "Hello!"}]
                }
            ],
            "model": "codex-mini-latest",
            "status": "completed",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        });
        let resp = CodexProvider::parse_response(&json).unwrap();
        assert_eq!(resp.message.content.as_deref(), Some("Hello!"));
        assert_eq!(resp.finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn test_parse_response_tool_call() {
        let json = serde_json::json!({
            "output": [
                {
                    "type": "function_call",
                    "call_id": "fc_1",
                    "name": "read_file",
                    "arguments": "{\"path\":\"test.txt\"}"
                }
            ],
            "model": "codex-mini-latest",
            "status": "completed"
        });
        let resp = CodexProvider::parse_response(&json).unwrap();
        let tc = resp.message.tool_calls.as_ref().unwrap();
        assert_eq!(tc.len(), 1);
        assert_eq!(tc[0].id, "fc_1");
        assert_eq!(tc[0].function.name, "read_file");
    }
}
