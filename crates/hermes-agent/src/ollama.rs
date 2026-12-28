//! Native ollama provider.
//!
//! Talks to `POST {root}/api/chat` (NDJSON stream), `POST {root}/api/show` and
//! `GET {root}/api/tags`. The OpenAI-compatible `/v1` routes of ollama ignore
//! `options.num_ctx`, so they are never used: the window would stay at 4096.
//! No key and no setting are needed for a local server: `ollama:<model>` works
//! on `http://127.0.0.1:11434`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::StreamExt;
use hermes_config::config::LlmProviderConfig;
use hermes_core::{
    AgentError, FunctionCall, FunctionCallDelta, LlmProvider, LlmResponse, Message, MessageRole,
    StreamChunk, StreamDelta, ToolCall, ToolCallDelta, ToolSchema, UsageStats,
};
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::provider::{is_local_address, request_limit, stream_idle_limit, watched_body, within};

/// Address of a default local install.
pub const DEFAULT_ROOT: &str = "http://127.0.0.1:11434";
const DEFAULT_PORT: &str = "11434";

/// Window sent when neither the config nor the model says anything. 65 536
/// tokens cost 5.3 GB for a 4B model; the prompt of an agent with tools needs
/// at least 64 000 (the Python `MINIMUM_CONTEXT_LENGTH`).
pub const DEFAULT_NUM_CTX: u64 = 65_536;

/// Only the connect phase is bounded: a cold start plus a 20 000 token prompt
/// takes 30 s and more on a slow machine, so a request has no total timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// `/api/show` and `/api/tags` answer from metadata and must be quick.
const META_TIMEOUT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Root URL
// ---------------------------------------------------------------------------

/// Root URL of the server: the configured `base_url`, else `OLLAMA_HOST`, else
/// the local default. Pure: the caller reads the environment.
pub fn resolve_root(configured: Option<&str>, env_host: Option<&str>) -> String {
    if let Some(url) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        return clean_root(url);
    }
    if let Some(host) = env_host.map(str::trim).filter(|s| !s.is_empty()) {
        return clean_root(&host_with_default_port(host));
    }
    DEFAULT_ROOT.to_owned()
}

/// [`resolve_root`] with `OLLAMA_HOST` read from the environment.
pub fn root_from_env(configured: Option<&str>) -> String {
    resolve_root(configured, std::env::var("OLLAMA_HOST").ok().as_deref())
}

/// Add the scheme, drop the API tails, turn a listen address into a loopback.
fn clean_root(raw: &str) -> String {
    let mut root = raw.trim().trim_end_matches('/').to_owned();
    if root.starts_with(':') && !root.starts_with("::") {
        root = format!("127.0.0.1{root}");
    }
    if !root.contains("://") {
        root = format!("http://{root}");
    }
    for tail in [
        "/api/chat",
        "/api/tags",
        "/v1/chat/completions",
        "/v1/models",
        "/api",
        "/v1",
    ] {
        if let Some(stripped) = root.strip_suffix(tail) {
            root = stripped.trim_end_matches('/').to_owned();
            break;
        }
    }
    connectable(&root)
}

/// `0.0.0.0` and `[::]` are listen addresses: connect to the loopback.
fn connectable(root: &str) -> String {
    let Some((scheme, rest)) = root.split_once("://") else {
        return root.to_owned();
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (userinfo, hostport) = authority.split_at(authority.rfind('@').map_or(0, |i| i + 1));
    let swap = |any: &str, local: &str| {
        hostport
            .strip_prefix(any)
            .filter(|tail| tail.is_empty() || tail.starts_with(':'))
            .map(|tail| format!("{local}{tail}"))
    };
    let hostport = swap("0.0.0.0", "127.0.0.1")
        .or_else(|| swap("[::]", "[::1]"))
        .unwrap_or_else(|| hostport.to_owned());
    format!("{scheme}://{userinfo}{hostport}{path}")
}

/// Ollama's own `OLLAMA_HOST` defaults: `:PORT` is local, a missing port is
/// 11434, a bare IPv6 address gets brackets.
fn host_with_default_port(raw: &str) -> String {
    let (scheme, rest) = match raw.split_once("://") {
        Some((scheme, rest)) => (format!("{scheme}://"), rest),
        None => (String::new(), raw),
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (userinfo, hostport) = authority.split_at(authority.rfind('@').map_or(0, |i| i + 1));
    let hostport = if hostport.is_empty() {
        "127.0.0.1".to_owned()
    } else if hostport.starts_with(':') && !hostport.starts_with("::") {
        format!("127.0.0.1{hostport}")
    } else {
        hostport.to_owned()
    };
    let colons = hostport.matches(':').count();
    let hostport = if hostport.starts_with('[') {
        if hostport.contains("]:") {
            hostport
        } else {
            format!("{hostport}:{DEFAULT_PORT}")
        }
    } else if colons > 1 {
        format!("[{hostport}]:{DEFAULT_PORT}")
    } else if colons == 0 {
        format!("{hostport}:{DEFAULT_PORT}")
    } else {
        hostport
    };
    format!("{scheme}{userinfo}{hostport}{path}")
}

// ---------------------------------------------------------------------------
// /api/show
// ---------------------------------------------------------------------------

/// What `/api/show` says about a model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ShowInfo {
    /// `num_ctx` of the Modelfile (`parameters`).
    modelfile_num_ctx: Option<u64>,
    /// `*.context_length` of `model_info`: the window the model was trained for.
    model_window: Option<u64>,
    /// `thinking` is listed in `capabilities`.
    thinking: bool,
    /// `capabilities` is reported and lacks `tools`: such a request is refused.
    no_tools: bool,
}

fn parse_show(json: &Value) -> ShowInfo {
    let modelfile_num_ctx = json
        .get("parameters")
        .and_then(Value::as_str)
        .and_then(|text| {
            text.lines().find_map(|line| {
                let mut words = line.split_whitespace();
                (words.next() == Some("num_ctx"))
                    .then(|| words.next()?.parse::<u64>().ok())
                    .flatten()
            })
        })
        .filter(|n| *n > 0);
    let model_window = json
        .get("model_info")
        .and_then(Value::as_object)
        .and_then(|info| {
            info.iter()
                .filter(|(key, _)| key.ends_with(".context_length"))
                .find_map(|(_, value)| value.as_u64())
        })
        .filter(|n| *n > 0);
    let capabilities = json.get("capabilities").and_then(Value::as_array);
    let has = |name: &str| capabilities.map(|c| c.iter().any(|v| v.as_str() == Some(name)));
    ShowInfo {
        modelfile_num_ctx,
        model_window,
        thinking: has("thinking") == Some(true),
        // Older servers report no capabilities: keep the tools for them.
        no_tools: has("tools") == Some(false),
    }
}

/// `num_ctx` of the config, then of the Modelfile, then the smaller of the
/// model window and [`DEFAULT_NUM_CTX`]; [`DEFAULT_NUM_CTX`] without `/api/show`.
fn pick_num_ctx(configured: Option<u32>, info: Option<&ShowInfo>) -> u64 {
    if let Some(n) = configured.filter(|n| *n > 0) {
        return u64::from(n);
    }
    let Some(info) = info else {
        return DEFAULT_NUM_CTX;
    };
    info.modelfile_num_ctx
        .or_else(|| info.model_window.map(|w| w.min(DEFAULT_NUM_CTX)))
        .unwrap_or(DEFAULT_NUM_CTX)
}

// ---------------------------------------------------------------------------
// Wire format
// ---------------------------------------------------------------------------

/// `think` value for an effort level; `none` switches thinking off.
fn think_value(effort: &str) -> Option<Value> {
    match effort.trim().to_lowercase().as_str() {
        "none" | "off" | "false" | "disabled" => Some(json!(false)),
        "minimal" | "low" => Some(json!("low")),
        "medium" => Some(json!("medium")),
        "high" | "xhigh" | "max" | "ultra" => Some(json!("high")),
        _ => None,
    }
}

/// Tool arguments are an object on the wire and a JSON string inside.
fn arguments_object(arguments: &str) -> Value {
    match serde_json::from_str::<Value>(arguments.trim()) {
        Ok(object @ Value::Object(_)) => object,
        _ => json!({}),
    }
}

fn arguments_string(arguments: Option<&Value>) -> String {
    match arguments {
        None | Some(Value::Null) => "{}".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

fn wire_messages(messages: &[Message]) -> Vec<Value> {
    let mut call_names: HashMap<&str, &str> = HashMap::new();
    let mut wire = Vec::with_capacity(messages.len());
    for message in messages {
        let content = message.content.as_deref().unwrap_or_default();
        let value = match message.role {
            MessageRole::System => json!({"role": "system", "content": content}),
            MessageRole::User => {
                let mut value = json!({"role": "user", "content": content});
                let images = crate::images::ollama_images(&message.images);
                if !images.is_empty() {
                    value["images"] = json!(images);
                }
                value
            }
            MessageRole::Assistant => {
                let mut value = json!({"role": "assistant", "content": content});
                if let Some(calls) = message.tool_calls.as_ref().filter(|c| !c.is_empty()) {
                    for call in calls {
                        call_names.insert(&call.id, &call.function.name);
                    }
                    value["tool_calls"] = calls
                        .iter()
                        .enumerate()
                        .map(|(index, call)| {
                            let mut wire_call = json!({
                                "function": {
                                    "index": index,
                                    "name": call.function.name,
                                    "arguments": arguments_object(&call.function.arguments),
                                }
                            });
                            if !call.id.is_empty() {
                                wire_call["id"] = json!(call.id);
                            }
                            wire_call
                        })
                        .collect();
                }
                value
            }
            MessageRole::Tool => {
                let mut value = json!({"role": "tool", "content": content});
                let name = message.name.as_deref().or_else(|| {
                    message
                        .tool_call_id
                        .as_deref()
                        .and_then(|id| call_names.get(id).copied())
                });
                if let Some(name) = name {
                    value["tool_name"] = json!(name);
                }
                if let Some(id) = &message.tool_call_id {
                    value["tool_call_id"] = json!(id);
                }
                value
            }
        };
        wire.push(value);
    }
    wire
}

fn wire_tools(tools: &[ToolSchema]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                }
            })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn build_body(
    model: &str,
    messages: &[Message],
    tools: &[ToolSchema],
    max_tokens: Option<u32>,
    temperature: Option<f64>,
    think: Option<Value>,
    num_ctx: u64,
    stream: bool,
) -> Value {
    // Same `num_ctx` in every request: another value reloads the model.
    let mut options = json!({"num_ctx": num_ctx});
    if let Some(max_tokens) = max_tokens {
        options["num_predict"] = json!(max_tokens);
    }
    if let Some(temperature) = temperature {
        options["temperature"] = json!(temperature);
    }
    let mut body = json!({
        "model": model,
        "messages": wire_messages(&crate::images::visible_to(messages, model)),
        "stream": stream,
        "options": options,
    });
    if !tools.is_empty() {
        body["tools"] = Value::Array(wire_tools(tools));
    }
    if let Some(think) = think {
        body["think"] = think;
    }
    body
}

/// One tool call of a reply. Every call gets the next index of the answer:
/// ollama repeats `function.index` (0, 0) for two calls of one answer.
fn parse_tool_call(call: &Value, index: u32) -> Option<ToolCallDelta> {
    let function = call.get("function")?;
    let name = function.get("name").and_then(Value::as_str)?.to_owned();
    if name.is_empty() {
        return None;
    }
    // Older servers send no id.
    let id = call
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map_or_else(
            || format!("call_{}", &uuid::Uuid::new_v4().simple().to_string()[..24]),
            str::to_owned,
        );
    Some(ToolCallDelta {
        index,
        id: Some(id),
        function: Some(FunctionCallDelta {
            name: Some(name),
            arguments: Some(arguments_string(function.get("arguments"))),
        }),
    })
}

fn usage_from(json: &Value) -> Option<UsageStats> {
    let count = |key: &str| json.get(key).and_then(Value::as_u64);
    let prompt = count("prompt_eval_count");
    let completion = count("eval_count");
    if prompt.is_none() && completion.is_none() {
        return None;
    }
    let prompt = prompt.unwrap_or(0);
    let completion = completion.unwrap_or(0);
    Some(UsageStats {
        // `prompt_eval_count` is the whole prompt, the cached part included.
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
        estimated_cost: None,
        cache_read_tokens: count("prompt_eval_cached_count").unwrap_or(0),
        cache_write_tokens: 0,
    })
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ErrorContext {
    root: String,
    model: String,
    num_ctx: u64,
}

/// The text of an `error` field: a string as it is, anything else as JSON.
fn error_value_text(error: &Value) -> String {
    match error {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn error_text(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").map(error_value_text))
        .unwrap_or_else(|| body.trim().to_owned())
}

/// Keep the server text and add the way out. The wording of the window error
/// holds "context length": the agent loop reads it as a context overflow and
/// compresses the history.
fn map_error(status: Option<u16>, text: &str, ctx: &ErrorContext) -> AgentError {
    let lower = text.to_lowercase();
    if matches!(status, Some(401 | 403)) {
        return AgentError::AuthFailed(format!(
            "ollama at {} refused the request ({text}); set llm_providers.ollama.api_key",
            ctx.root
        ));
    }
    if lower.contains("exceeds the available context")
        || lower.contains("context length")
        || lower.contains("context window")
    {
        return AgentError::LlmApi(format!(
            "ollama: the request is larger than the context length of {} tokens (num_ctx); \
             raise llm_providers.ollama.num_ctx or compress the history. Server: {text}",
            ctx.num_ctx
        ));
    }
    if status == Some(404) && lower.contains("not found") {
        return AgentError::LlmApi(format!(
            "ollama: model '{model}' not found; run `ollama pull {model}`. Server: {text}",
            model = ctx.model
        ));
    }
    match status {
        Some(status) => AgentError::LlmApi(format!("API error {status}: {text}")),
        None => AgentError::LlmApi(format!("ollama: {text}")),
    }
}

fn send_error(error: &reqwest::Error, root: &str) -> AgentError {
    if error.is_connect() {
        return AgentError::LlmApi(format!(
            "ollama: cannot reach the server at {root}; start it with `ollama serve` \
             or set llm_providers.ollama.base_url / OLLAMA_HOST"
        ));
    }
    crate::provider::send_error("ollama: request failed", error)
}

// ---------------------------------------------------------------------------
// NDJSON stream
// ---------------------------------------------------------------------------

/// Turns network pieces into chunks. A network piece may end inside a line and
/// inside a multi-byte letter, so the buffer holds bytes up to a newline.
struct LineParser {
    buf: Vec<u8>,
    next_index: u32,
    saw_tool_calls: bool,
    done: bool,
    ctx: ErrorContext,
}

impl LineParser {
    fn new(ctx: ErrorContext) -> Self {
        Self {
            buf: Vec::new(),
            next_index: 0,
            saw_tool_calls: false,
            done: false,
            ctx,
        }
    }

    fn feed(&mut self, bytes: &[u8]) -> Vec<Result<StreamChunk, AgentError>> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(end) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=end).collect();
            self.line(&line, &mut out);
        }
        out
    }

    /// The body ended: parse a last line without a newline and demand `done`.
    fn finish(&mut self) -> Vec<Result<StreamChunk, AgentError>> {
        let rest = std::mem::take(&mut self.buf);
        let mut out = Vec::new();
        self.line(&rest, &mut out);
        if !self.done && out.iter().all(Result::is_ok) {
            out.push(Err(AgentError::Io(
                "ollama: the stream ended before the final line; the server may have stopped"
                    .into(),
            )));
        }
        out
    }

    fn line(&mut self, raw: &[u8], out: &mut Vec<Result<StreamChunk, AgentError>>) {
        let text = String::from_utf8_lossy(raw);
        let text = text.trim();
        if text.is_empty() || self.done {
            return;
        }
        let value = match serde_json::from_str::<Value>(text) {
            Ok(value) => value,
            Err(e) => {
                self.done = true;
                out.push(Err(AgentError::LlmApi(format!(
                    "ollama: unreadable stream line: {e}"
                ))));
                return;
            }
        };
        if let Some(error) = value.get("error") {
            self.done = true;
            let text = error_value_text(error);
            out.push(Err(map_error(None, &text, &self.ctx)));
            return;
        }
        if let Some(chunk) = self.chunk(&value) {
            out.push(Ok(chunk));
        }
    }

    fn chunk(&mut self, value: &Value) -> Option<StreamChunk> {
        let message = value.get("message");
        let text_of = |key: &str| {
            message
                .and_then(|m| m.get(key))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let content = text_of("content");
        let thinking = text_of("thinking");
        let mut calls = Vec::new();
        for call in message
            .and_then(|m| m.get("tool_calls"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(delta) = parse_tool_call(call, self.next_index) {
                self.next_index += 1;
                calls.push(delta);
            }
        }
        self.saw_tool_calls |= !calls.is_empty();
        let delta =
            (content.is_some() || thinking.is_some() || !calls.is_empty()).then(|| StreamDelta {
                content,
                tool_calls: (!calls.is_empty()).then_some(calls),
                extra: thinking.map(|t| json!({ "thinking": t })),
            });
        let (finish_reason, usage) = if value.get("done").and_then(Value::as_bool) == Some(true) {
            self.done = true;
            let reason = if self.saw_tool_calls {
                "tool_calls".to_owned()
            } else {
                value
                    .get("done_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("stop")
                    .to_owned()
            };
            (Some(reason), usage_from(value))
        } else {
            (None, None)
        };
        (delta.is_some() || finish_reason.is_some()).then_some(StreamChunk {
            delta,
            finish_reason,
            usage,
        })
    }
}

// ---------------------------------------------------------------------------
// Provider
// ---------------------------------------------------------------------------

/// Provider for a local or remote ollama server.
#[derive(Clone)]
pub struct OllamaProvider {
    root: String,
    model: String,
    api_key: Option<String>,
    extra_headers: Vec<(String, String)>,
    num_ctx: Option<u32>,
    client: Client,
    /// `/api/show` answers by model; a failed answer is never stored.
    shown: Arc<Mutex<HashMap<String, ShowInfo>>>,
    /// Configured idle limit of a response; `None` picks it by the address.
    stream_idle: Option<std::time::Duration>,
}

impl std::fmt::Debug for OllamaProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OllamaProvider")
            .field("root", &self.root)
            .field("model", &self.model)
            .field("has_key", &self.api_key.is_some())
            .field("num_ctx", &self.num_ctx)
            .finish()
    }
}

impl OllamaProvider {
    pub fn new(root: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            root: root.into().trim_end_matches('/').to_owned(),
            model: model.into(),
            api_key: None,
            extra_headers: Vec::new(),
            num_ctx: None,
            client: Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .unwrap_or_default(),
            shown: Arc::default(),
            stream_idle: None,
        }
    }

    /// End a request when the server sends nothing for `limit`.
    pub fn with_stream_idle(mut self, limit: std::time::Duration) -> Self {
        self.stream_idle = Some(limit);
        self
    }

    /// Build from the `llm_providers.ollama` block. `api_key` is the resolved
    /// key of that block only: another provider's key never goes to ollama.
    pub fn from_config(
        config: Option<&LlmProviderConfig>,
        api_key: Option<String>,
        model: &str,
    ) -> Self {
        let mut provider = Self::new(
            root_from_env(config.and_then(|c| c.base_url.as_deref())),
            model,
        );
        provider.api_key = api_key.filter(|k| !k.trim().is_empty());
        if let Some(config) = config {
            provider.num_ctx = config.num_ctx;
            provider.extra_headers = config
                .extra_headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
        }
        provider
    }

    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into()).filter(|k| !k.trim().is_empty());
        self
    }

    pub fn with_num_ctx(mut self, num_ctx: u32) -> Self {
        self.num_ctx = Some(num_ctx);
        self
    }

    pub fn with_extra_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.extra_headers = headers;
        self
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    fn with_headers(&self, request: RequestBuilder) -> RequestBuilder {
        let mut request = request;
        for (name, value) in &self.extra_headers {
            request = request.header(name, value);
        }
        match &self.api_key {
            Some(key) => request.bearer_auth(key),
            None => request,
        }
    }

    async fn show(&self, model: &str) -> Option<ShowInfo> {
        if let Some(hit) = self.shown.lock().await.get(model) {
            return Some(hit.clone());
        }
        let response = self
            .with_headers(self.client.post(format!("{}/api/show", self.root)))
            .timeout(META_TIMEOUT)
            .json(&json!({ "model": model }))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let info = parse_show(&response.json::<Value>().await.ok()?);
        self.shown
            .lock()
            .await
            .insert(model.to_owned(), info.clone());
        Some(info)
    }

    /// Body of a chat request and the window it carries.
    #[allow(clippy::too_many_arguments)]
    async fn prepare(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        extra_body: Option<&Value>,
        stream: bool,
    ) -> (Value, ErrorContext) {
        let info = self.show(model).await;
        let num_ctx = pick_num_ctx(self.num_ctx, info.as_ref());
        // A model without the `thinking` capability rejects `think`.
        let think = extra_body
            .and_then(|b| b.get("reasoning_effort"))
            .and_then(Value::as_str)
            .and_then(think_value)
            .filter(|_| info.as_ref().is_some_and(|i| i.thinking));
        let tools = if !tools.is_empty() && info.as_ref().is_some_and(|i| i.no_tools) {
            tracing::warn!("ollama: {model} has no tool support, the request goes without tools");
            &[]
        } else {
            tools
        };
        let body = build_body(
            model,
            messages,
            tools,
            max_tokens,
            temperature,
            think,
            num_ctx,
            stream,
        );
        let ctx = ErrorContext {
            root: self.root.clone(),
            model: model.to_owned(),
            num_ctx,
        };
        (body, ctx)
    }

    async fn post_chat(
        &self,
        body: &Value,
        ctx: &ErrorContext,
    ) -> Result<reqwest::Response, AgentError> {
        let response = self
            .with_headers(self.client.post(format!("{}/api/chat", self.root)))
            .json(body)
            .send()
            .await
            .map_err(|e| send_error(&e, &self.root))?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.unwrap_or_default();
        Err(map_error(Some(status.as_u16()), &error_text(&text), ctx))
    }

    /// Names of the models the server holds, or `None` when it does not answer
    /// within `timeout`. No cache: a model may have been pulled a minute ago.
    pub async fn list_models(&self, timeout: Duration) -> Option<Vec<String>> {
        let response = self
            .with_headers(self.client.get(format!("{}/api/tags", self.root)))
            .timeout(timeout)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let tags = response.json::<Value>().await.ok()?;
        Some(
            tags.get("models")?
                .as_array()?
                .iter()
                .filter_map(|m| m.get("name").or_else(|| m.get("model"))?.as_str())
                .map(str::to_owned)
                .collect(),
        )
    }
}

#[async_trait]
impl LlmProvider for OllamaProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        let model = model.unwrap_or(&self.model);
        let (body, ctx) = self
            .prepare(
                model,
                messages,
                tools,
                max_tokens,
                temperature,
                extra_body,
                false,
            )
            .await;
        // A server without streaming answers only when the whole text is ready
        let exchange = async {
            self.post_chat(&body, &ctx)
                .await?
                .json::<Value>()
                .await
                .map_err(|e| AgentError::Io(format!("ollama: unreadable reply: {e}")))
        };
        let reply = within(request_limit(self.stream_idle), exchange).await?;
        if let Some(error) = reply.get("error") {
            return Err(map_error(None, &error_value_text(error), &ctx));
        }
        let message = reply.get("message");
        let text_of = |key: &str| {
            message
                .and_then(|m| m.get(key))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let tool_calls: Vec<ToolCall> = message
            .and_then(|m| m.get("tool_calls"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|call| {
                // Each call is numbered by its place in the answer.
                parse_tool_call(call, 0)
            })
            .map(|delta| {
                let function = delta.function.unwrap_or(FunctionCallDelta {
                    name: None,
                    arguments: None,
                });
                ToolCall {
                    id: delta.id.unwrap_or_default(),
                    function: FunctionCall {
                        name: function.name.unwrap_or_default(),
                        arguments: function.arguments.unwrap_or_else(|| "{}".into()),
                    },
                }
            })
            .collect();
        let finish_reason = if tool_calls.is_empty() {
            reply
                .get("done_reason")
                .and_then(Value::as_str)
                .unwrap_or("stop")
                .to_owned()
        } else {
            "tool_calls".to_owned()
        };
        let content = text_of("content");
        let mut assistant = if tool_calls.is_empty() {
            Message::assistant(content.unwrap_or_default())
        } else {
            Message::assistant_with_tool_calls(content, tool_calls)
        };
        assistant.reasoning_content = text_of("thinking");
        Ok(LlmResponse {
            message: assistant,
            usage: usage_from(&reply),
            model: reply
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(model)
                .to_owned(),
            finish_reason: Some(finish_reason),
        })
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
        let messages = messages.to_vec();
        let tools = tools.to_vec();
        let model = model.unwrap_or(&self.model).to_owned();
        let extra_body = extra_body.cloned();
        // The response lives inside the stream: dropping the stream (an
        // interrupt) drops the connection. No detached task.
        Box::pin(async_stream::stream! {
            let (body, ctx) = provider
                .prepare(
                    &model,
                    &messages,
                    &tools,
                    max_tokens,
                    temperature,
                    extra_body.as_ref(),
                    true,
                )
                .await;
            let idle = stream_idle_limit(provider.stream_idle, is_local_address(&provider.root));
            let response = match within(idle, provider.post_chat(&body, &ctx)).await {
                Ok(response) => response,
                Err(e) => {
                    yield Err(e);
                    return;
                }
            };
            let mut parser = LineParser::new(ctx);
            let mut bytes = watched_body(response, idle);
            while let Some(piece) = bytes.next().await {
                let piece = match piece {
                    Ok(piece) => piece,
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                };
                for item in parser.feed(piece.as_ref()) {
                    let failed = item.is_err();
                    yield item;
                    if failed {
                        return;
                    }
                }
                if parser.done {
                    return;
                }
            }
            for item in parser.finish() {
                yield item;
            }
        })
    }

    async fn context_window(&self, model: &str) -> Option<u64> {
        let info = self.show(model).await;
        Some(pick_num_ctx(self.num_ctx, info.as_ref()))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex as StdMutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn ollama_body_carries_the_picture_in_the_images_list() {
        use base64::Engine;
        let tmp = tempfile::tempdir().unwrap();
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(tmp.path());
        let attachment = crate::images::store_bytes(tmp.path(), crate::images::tiny_png()).unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(crate::images::tiny_png());
        let mut message = Message::user("what is this");
        message.images = vec![attachment];
        let body = build_body("llava:7b", &[message], &[], None, None, None, 4096, false);
        assert_eq!(body["messages"][0]["images"], json!([data]));
        assert_eq!(body.to_string().matches(&data).count(), 1);
        let plain = build_body(
            "llava:7b",
            &[Message::user("hi")],
            &[],
            None,
            None,
            None,
            4096,
            false,
        );
        assert_eq!(
            plain["messages"][0],
            json!({"role": "user", "content": "hi"})
        );
    }
    use tokio::net::{TcpListener, TcpStream};

    // -- fake server -------------------------------------------------------

    #[derive(Debug, Clone)]
    struct Seen {
        path: String,
        headers: Vec<(String, String)>,
        body: Value,
    }

    impl Seen {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        }
    }

    enum Reply {
        Json(u16, Value),
        /// NDJSON pieces; every piece is its own network write.
        Stream(Vec<Vec<u8>>),
        /// Pieces, then silence until the client closes the connection.
        StreamThenHold(Vec<Vec<u8>>),
    }

    struct Fake {
        url: String,
        seen: Arc<StdMutex<Vec<Seen>>>,
        closed: Arc<AtomicBool>,
    }

    impl Fake {
        fn requests(&self, path: &str) -> Vec<Seen> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .filter(|s| s.path == path)
                .cloned()
                .collect()
        }
    }

    async fn read_request(socket: &mut TcpStream) -> Option<Seen> {
        let mut data = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            let n = socket.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            data.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&data[..head_end]).to_string();
        let mut lines = head.lines();
        let path = lines.next()?.split_whitespace().nth(1)?.to_owned();
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_owned()))
            .collect();
        let length: usize = headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(0);
        while data.len() < head_end + length {
            let n = socket.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&chunk[..n]);
        }
        let body = serde_json::from_slice(&data[head_end..]).unwrap_or(Value::Null);
        Some(Seen {
            path,
            headers,
            body,
        })
    }

    async fn serve(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(handler);
        let (seen_for_task, closed_for_task) = (seen.clone(), closed.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                socket.set_nodelay(true).unwrap();
                let (handler, seen, closed) = (
                    handler.clone(),
                    seen_for_task.clone(),
                    closed_for_task.clone(),
                );
                tokio::spawn(async move {
                    let Some(request) = read_request(&mut socket).await else {
                        return;
                    };
                    seen.lock().unwrap().push(request.clone());
                    match handler(&request) {
                        Reply::Json(status, body) => {
                            let text = body.to_string();
                            let head = format!(
                                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n\
                                 content-length: {}\r\nconnection: close\r\n\r\n",
                                text.len()
                            );
                            let _ = socket.write_all(head.as_bytes()).await;
                            let _ = socket.write_all(text.as_bytes()).await;
                        }
                        Reply::Stream(pieces) | Reply::StreamThenHold(pieces) => {
                            let hold = matches!(handler(&request), Reply::StreamThenHold(_));
                            let head = "HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\n\
                                        transfer-encoding: chunked\r\nconnection: close\r\n\r\n";
                            let _ = socket.write_all(head.as_bytes()).await;
                            for piece in pieces {
                                let mut framed = format!("{:x}\r\n", piece.len()).into_bytes();
                                framed.extend_from_slice(&piece);
                                framed.extend_from_slice(b"\r\n");
                                let _ = socket.write_all(&framed).await;
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                            if hold {
                                let mut buf = [0u8; 64];
                                while matches!(socket.read(&mut buf).await, Ok(n) if n > 0) {}
                                closed.store(true, Ordering::SeqCst);
                            } else {
                                let _ = socket.write_all(b"0\r\n\r\n").await;
                            }
                        }
                    }
                });
            }
        });
        Fake { url, seen, closed }
    }

    fn show_reply() -> Value {
        json!({
            "parameters": null,
            "capabilities": ["completion", "tools", "thinking"],
            "model_info": {"qwen35.context_length": 262144}
        })
    }

    fn line(value: Value) -> Vec<u8> {
        format!("{value}\n").into_bytes()
    }

    fn done_line() -> Value {
        json!({
            "message": {"role": "assistant", "content": ""},
            "done": true, "done_reason": "stop",
            "prompt_eval_count": 321, "prompt_eval_cached_count": 270, "eval_count": 64
        })
    }

    async fn collect(
        provider: &OllamaProvider,
        extra: Option<&Value>,
    ) -> Vec<Result<StreamChunk, AgentError>> {
        provider
            .chat_completion_stream(
                &[Message::user("hi")],
                &[],
                None,
                None,
                Some("qwen:latest"),
                extra,
            )
            .collect()
            .await
    }

    // -- URL table ---------------------------------------------------------

    #[test]
    fn root_url_table() {
        let cases: [(Option<&str>, Option<&str>, &str); 17] = [
            (None, None, "http://127.0.0.1:11434"),
            (Some("http://gpu:11434"), None, "http://gpu:11434"),
            (Some("http://gpu:11434/"), None, "http://gpu:11434"),
            (Some("http://gpu:11434/v1"), None, "http://gpu:11434"),
            (Some("http://gpu:11434/v1/"), None, "http://gpu:11434"),
            (Some("http://gpu:11434/api"), None, "http://gpu:11434"),
            (
                Some("https://proxy.example/ollama/v1"),
                None,
                "https://proxy.example/ollama",
            ),
            (Some("gpu:8080"), None, "http://gpu:8080"),
            (Some(":8080"), None, "http://127.0.0.1:8080"),
            (Some("  "), Some("box"), "http://box:11434"),
            (None, Some("0.0.0.0"), "http://127.0.0.1:11434"),
            (None, Some("0.0.0.0:9999"), "http://127.0.0.1:9999"),
            (None, Some(":9999"), "http://127.0.0.1:9999"),
            (
                None,
                Some("https://ollama.example"),
                "https://ollama.example:11434",
            ),
            (None, Some("[::1]"), "http://[::1]:11434"),
            (None, Some("fe80::1"), "http://[fe80::1]:11434"),
            // The config wins over the environment.
            (Some("http://cfg:1"), Some("env:2"), "http://cfg:1"),
        ];
        for (configured, env, want) in cases {
            assert_eq!(
                resolve_root(configured, env),
                want,
                "{configured:?} {env:?}"
            );
        }
    }

    // -- request body ------------------------------------------------------

    #[test]
    fn history_round_trip_sends_object_arguments_and_tool_names() {
        let call = ToolCall {
            id: "call_1".into(),
            function: FunctionCall {
                name: "terminal".into(),
                arguments: r#"{"command":"echo hello"}"#.into(),
            },
        };
        let broken = ToolCall {
            id: "call_2".into(),
            function: FunctionCall {
                name: "noop".into(),
                arguments: "{not json".into(),
            },
        };
        let empty = ToolCall {
            id: String::new(),
            function: FunctionCall {
                name: "noop".into(),
                arguments: "  ".into(),
            },
        };
        let history = [
            Message::system("rules"),
            Message::user("run it"),
            Message::assistant_with_tool_calls(None, vec![call, broken, empty]),
            Message::tool_result("call_1", "hello"),
            Message::tool_result("call_2", "ok"),
        ];
        let wire = wire_messages(&history);
        assert_eq!(wire[0], json!({"role": "system", "content": "rules"}));
        assert_eq!(wire[2]["content"], "");
        let calls = wire[2]["tool_calls"].as_array().unwrap();
        assert_eq!(calls[0]["id"], "call_1");
        assert_eq!(calls[0]["function"]["index"], 0);
        assert_eq!(
            calls[0]["function"]["arguments"],
            json!({"command": "echo hello"})
        );
        // Invalid and empty strings go out as an empty object.
        assert_eq!(calls[1]["function"]["arguments"], json!({}));
        assert_eq!(calls[2]["function"]["arguments"], json!({}));
        assert!(calls[2].get("id").is_none());
        assert_eq!(
            wire[3],
            json!({"role": "tool", "content": "hello", "tool_name": "terminal", "tool_call_id": "call_1"})
        );
        assert_eq!(wire[4]["tool_name"], "noop");
    }

    #[test]
    fn body_carries_window_in_every_request_and_optional_fields_only_when_set() {
        let tool = hermes_core::tool_schema::tool_schema(
            "ping",
            "No arguments",
            hermes_core::JsonSchema::new("object"),
        );
        let body = build_body("m", &[], &[tool], None, None, None, 65_536, true);
        assert_eq!(body["options"], json!({"num_ctx": 65536}));
        assert!(body.get("think").is_none());
        assert_eq!(body["stream"], true);
        // The schema fix reaches the wire: ollama answers 500 without it.
        assert_eq!(
            body["tools"][0]["function"]["parameters"],
            json!({"type": "object", "properties": {}})
        );
        let body = build_body(
            "m",
            &[],
            &[],
            Some(100),
            Some(0.5),
            Some(json!("low")),
            8192,
            false,
        );
        assert_eq!(
            body["options"],
            json!({"num_ctx": 8192, "num_predict": 100, "temperature": 0.5})
        );
        assert_eq!(body["think"], "low");
        assert!(body.get("tools").is_none());
    }

    #[test]
    fn num_ctx_order_is_config_then_modelfile_then_capped_model_window() {
        let show = parse_show(&json!({
            "parameters": "stop \"<x>\"\nnum_ctx                        8192\ntemperature 0.7",
            "model_info": {"general.architecture": "qwen35", "qwen35.context_length": 262144},
            "capabilities": ["thinking"]
        }));
        assert_eq!(show.modelfile_num_ctx, Some(8192));
        assert_eq!(show.model_window, Some(262_144));
        assert!(show.thinking);
        assert_eq!(pick_num_ctx(Some(4096), Some(&show)), 4096);
        assert_eq!(pick_num_ctx(None, Some(&show)), 8192);
        let no_modelfile = parse_show(&json!({
            "parameters": null,
            "model_info": {"llama.context_length": 262144}
        }));
        assert_eq!(pick_num_ctx(None, Some(&no_modelfile)), DEFAULT_NUM_CTX);
        let small = parse_show(&json!({"model_info": {"llama.context_length": 8192}}));
        assert_eq!(pick_num_ctx(None, Some(&small)), 8192);
        let nothing = parse_show(&json!({}));
        assert_eq!(pick_num_ctx(None, Some(&nothing)), DEFAULT_NUM_CTX);
        assert!(!nothing.thinking);
        assert_eq!(pick_num_ctx(None, None), DEFAULT_NUM_CTX);
        assert_eq!(pick_num_ctx(Some(0), None), DEFAULT_NUM_CTX);
    }

    #[test]
    fn effort_levels_map_to_think_values() {
        assert_eq!(think_value("none"), Some(json!(false)));
        assert_eq!(think_value("minimal"), Some(json!("low")));
        assert_eq!(think_value("low"), Some(json!("low")));
        assert_eq!(think_value("medium"), Some(json!("medium")));
        for level in ["high", "xhigh", "max", "ultra"] {
            assert_eq!(think_value(level), Some(json!("high")), "{level}");
        }
        assert_eq!(think_value("weird"), None);
    }

    // -- streaming ---------------------------------------------------------

    #[tokio::test]
    async fn stream_joins_a_line_split_between_chunks_and_inside_a_russian_letter() {
        let first =
            line(json!({"message": {"role": "assistant", "content": "Привет"}, "done": false}));
        // Cut after the first byte of "П" (two bytes), and again mid-line.
        let cut = first.iter().position(|b| *b == 0xD0).unwrap() + 1;
        let (a, rest) = first.split_at(cut);
        let (b, c) = rest.split_at(10);
        let mut tail =
            line(json!({"message": {"role": "assistant", "content": ", мир"}, "done": false}));
        tail.extend(line(done_line()));
        let pieces = vec![a.to_vec(), b.to_vec(), c.to_vec(), tail];
        let fake = serve(move |seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(200, show_reply()),
            _ => Reply::Stream(pieces.clone()),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        let chunks: Vec<StreamChunk> = collect(&provider, None)
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        let text: String = chunks
            .iter()
            .filter_map(|c| c.delta.as_ref()?.content.clone())
            .collect();
        assert_eq!(text, "Привет, мир");
        let last = chunks.last().unwrap();
        assert_eq!(last.finish_reason.as_deref(), Some("stop"));
        let usage = last.usage.as_ref().unwrap();
        assert_eq!(usage.prompt_tokens, 321);
        assert_eq!(usage.cache_read_tokens, 270);
        assert_eq!(usage.completion_tokens, 64);
        assert_eq!(usage.total_tokens, 385);
    }

    #[tokio::test]
    async fn stream_keeps_thinking_and_text_apart() {
        let mut body = line(
            json!({"message": {"role": "assistant", "content": "", "thinking": "The"}, "done": false}),
        );
        body.extend(line(
            json!({"message": {"role": "assistant", "content": "Hi"}, "done": false}),
        ));
        body.extend(line(done_line()));
        let fake = serve(move |seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(200, show_reply()),
            _ => Reply::Stream(vec![body.clone()]),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        let chunks: Vec<StreamChunk> =
            collect(&provider, Some(&json!({"reasoning_effort": "xhigh"})))
                .await
                .into_iter()
                .map(Result::unwrap)
                .collect();
        let thinking = chunks[0].delta.as_ref().unwrap().extra.clone().unwrap();
        assert_eq!(thinking, json!({"thinking": "The"}));
        assert_eq!(chunks[0].delta.as_ref().unwrap().content, None);
        assert_eq!(
            chunks[1].delta.as_ref().unwrap().content.as_deref(),
            Some("Hi")
        );
        // The model lists `thinking`: the level goes out, mapped to "high".
        assert_eq!(fake.requests("/api/chat")[0].body["think"], "high");
    }

    #[tokio::test]
    async fn two_tool_calls_with_the_same_index_get_distinct_indices_and_ids() {
        let calls = json!({"message": {"role": "assistant", "content": "", "tool_calls": [
            {"id": "a1", "function": {"index": 0, "name": "terminal", "arguments": {"command": "ls"}}},
            {"function": {"index": 0, "name": "read_file", "arguments": {"path": "x"}}}
        ]}, "done": false});
        let mut body = line(calls);
        body.extend(line(done_line()));
        let fake = serve(move |seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(200, show_reply()),
            _ => Reply::Stream(vec![body.clone()]),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        let chunks: Vec<StreamChunk> = collect(&provider, None)
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        let deltas = chunks[0]
            .delta
            .as_ref()
            .unwrap()
            .tool_calls
            .clone()
            .unwrap();
        assert_eq!(deltas.len(), 2);
        assert_eq!((deltas[0].index, deltas[1].index), (0, 1));
        assert_eq!(deltas[0].id.as_deref(), Some("a1"));
        let generated = deltas[1].id.clone().unwrap();
        assert!(generated.starts_with("call_") && generated.len() > 10);
        let first = deltas[0].function.as_ref().unwrap();
        assert_eq!(first.arguments.as_deref(), Some(r#"{"command":"ls"}"#));
        assert_eq!(
            deltas[1].function.as_ref().unwrap().name.as_deref(),
            Some("read_file")
        );
        // A call was made: the answer does not finish as plain "stop".
        assert_eq!(
            chunks.last().unwrap().finish_reason.as_deref(),
            Some("tool_calls")
        );
    }

    #[tokio::test]
    async fn tool_call_in_the_done_line_is_delivered_with_usage() {
        let done = json!({
            "message": {"role": "assistant", "content": "", "tool_calls": [
                {"id": "z9", "function": {"index": 0, "name": "terminal", "arguments": {"command": "pwd"}}}
            ]},
            "done": true, "done_reason": "stop",
            "prompt_eval_count": 10, "prompt_eval_cached_count": 0, "eval_count": 5
        });
        let body = line(done);
        let fake = serve(move |seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(200, show_reply()),
            _ => Reply::Stream(vec![body.clone()]),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        let chunks: Vec<StreamChunk> = collect(&provider, None)
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(chunks.len(), 1);
        let calls = chunks[0]
            .delta
            .as_ref()
            .unwrap()
            .tool_calls
            .clone()
            .unwrap();
        assert_eq!(calls[0].id.as_deref(), Some("z9"));
        assert_eq!(chunks[0].finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(chunks[0].usage.as_ref().unwrap().prompt_tokens, 10);
    }

    #[tokio::test]
    async fn error_line_in_mid_stream_ends_the_stream_with_the_server_text() {
        let mut body =
            line(json!({"message": {"role": "assistant", "content": "ab"}, "done": false}));
        body.extend(line(
            json!({"error": "model runner has unexpectedly stopped"}),
        ));
        body.extend(line(
            json!({"message": {"role": "assistant", "content": "never"}, "done": false}),
        ));
        let fake = serve(move |seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(200, show_reply()),
            _ => Reply::Stream(vec![body.clone()]),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        let items = collect(&provider, None).await;
        assert_eq!(items.len(), 2, "{items:?}");
        assert!(items[0].is_ok());
        let error = items[1].as_ref().unwrap_err().to_string();
        assert!(
            error.contains("model runner has unexpectedly stopped"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn stream_cut_before_the_final_line_is_an_error() {
        let body = line(json!({"message": {"role": "assistant", "content": "ab"}, "done": false}));
        let fake = serve(move |seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(200, show_reply()),
            _ => Reply::Stream(vec![body.clone()]),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        let items = collect(&provider, None).await;
        assert!(items[0].is_ok());
        assert!(items[1]
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("final line"));
    }

    #[tokio::test]
    async fn dropping_the_stream_closes_the_connection() {
        let body = line(json!({"message": {"role": "assistant", "content": "ab"}, "done": false}));
        let fake = serve(move |seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(200, show_reply()),
            _ => Reply::StreamThenHold(vec![body.clone()]),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        let mut stream = provider.chat_completion_stream(
            &[Message::user("hi")],
            &[],
            None,
            None,
            Some("qwen:latest"),
            None,
        );
        assert!(stream.next().await.unwrap().is_ok());
        assert!(!fake.closed.load(Ordering::SeqCst));
        drop(stream);
        for _ in 0..100 {
            if fake.closed.load(Ordering::SeqCst) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the server never saw the connection close");
    }

    // -- requests ----------------------------------------------------------

    #[tokio::test]
    async fn no_authorization_header_without_a_key_and_bearer_with_one() {
        let fake = serve(|seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(200, show_reply()),
            _ => Reply::Json(
                200,
                json!({"message": {"role": "assistant", "content": "ok"}, "done": true}),
            ),
        })
        .await;
        let plain = OllamaProvider::new(&fake.url, "qwen:latest");
        plain
            .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
            .await
            .unwrap();
        for request in fake.seen.lock().unwrap().iter() {
            assert!(request.header("authorization").is_none(), "{request:?}");
        }
        let keyed = OllamaProvider::new(&fake.url, "qwen:latest")
            .with_api_key("sekret")
            .with_extra_headers(vec![("X-Team".into(), "blue".into())]);
        keyed
            .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
            .await
            .unwrap();
        let chat = fake.requests("/api/chat");
        assert_eq!(chat[1].header("authorization"), Some("Bearer sekret"));
        assert_eq!(chat[1].header("x-team"), Some("blue"));
    }

    #[tokio::test]
    async fn every_request_carries_the_same_window_and_show_is_asked_once() {
        let fake = serve(|seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(200, show_reply()),
            _ => Reply::Json(
                200,
                json!({"message": {"role": "assistant", "content": "ok"}, "done": true}),
            ),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        for _ in 0..2 {
            provider
                .chat_completion(&[Message::user("hi")], &[], Some(50), None, None, None)
                .await
                .unwrap();
        }
        let chat = fake.requests("/api/chat");
        assert_eq!(chat.len(), 2);
        for request in &chat {
            assert_eq!(request.body["options"]["num_ctx"], 65_536);
            assert_eq!(request.body["options"]["num_predict"], 50);
            assert_eq!(request.body["stream"], false);
            assert_eq!(request.body["model"], "qwen:latest");
        }
        assert_eq!(fake.requests("/api/show").len(), 1);
        assert_eq!(provider.context_window("qwen:latest").await, Some(65_536));
    }

    #[tokio::test]
    async fn failed_show_falls_back_to_the_default_window_omits_think_and_is_not_cached() {
        let calls = Arc::new(StdMutex::new(0));
        let counter = calls.clone();
        let fake = serve(move |seen| match seen.path.as_str() {
            "/api/show" => {
                *counter.lock().unwrap() += 1;
                Reply::Json(500, json!({"error": "boom"}))
            }
            _ => Reply::Json(
                200,
                json!({"message": {"role": "assistant", "content": "ok"}, "done": true}),
            ),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        let extra = json!({"reasoning_effort": "high"});
        for _ in 0..2 {
            provider
                .chat_completion(&[Message::user("hi")], &[], None, None, None, Some(&extra))
                .await
                .unwrap();
        }
        for request in fake.requests("/api/chat") {
            assert_eq!(request.body["options"]["num_ctx"], DEFAULT_NUM_CTX);
            assert!(request.body.get("think").is_none());
        }
        assert_eq!(*calls.lock().unwrap(), 2);
        // The config value wins even when show fails.
        let configured = OllamaProvider::new(&fake.url, "qwen:latest").with_num_ctx(32_768);
        assert_eq!(configured.context_window("qwen:latest").await, Some(32_768));
    }

    #[tokio::test]
    async fn think_is_not_sent_to_a_model_without_the_capability() {
        let fake = serve(|seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(
                200,
                json!({"capabilities": ["completion"], "model_info": {}}),
            ),
            _ => Reply::Json(
                200,
                json!({"message": {"role": "assistant", "content": "ok"}, "done": true}),
            ),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "plain:latest");
        provider
            .chat_completion(
                &[Message::user("hi")],
                &[],
                None,
                None,
                None,
                Some(&json!({"reasoning_effort": "none"})),
            )
            .await
            .unwrap();
        assert!(fake.requests("/api/chat")[0].body.get("think").is_none());
    }

    #[tokio::test]
    async fn tools_are_not_sent_to_a_model_without_the_capability() {
        let fake = serve(|seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(
                200,
                json!({"capabilities": ["completion"], "model_info": {}}),
            ),
            _ => Reply::Json(
                200,
                json!({"message": {"role": "assistant", "content": "ok"}, "done": true}),
            ),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "plain:latest");
        let tool = ToolSchema::new(
            "terminal",
            "run a command",
            hermes_core::JsonSchema::new("object"),
        );
        provider
            .chat_completion(&[Message::user("hi")], &[tool], None, None, None, None)
            .await
            .unwrap();
        let body = &fake.requests("/api/chat")[0].body;
        assert!(body.get("tools").is_none(), "{body}");
    }

    #[tokio::test]
    async fn non_stream_reply_maps_text_thinking_tools_and_usage() {
        let fake = serve(|seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(200, show_reply()),
            _ => Reply::Json(200, json!({
                "model": "qwen:latest",
                "message": {"role": "assistant", "content": "", "thinking": "hmm", "tool_calls": [
                    {"id": "t1", "function": {"index": 0, "name": "terminal", "arguments": {"command": "echo hello"}}}
                ]},
                "done": true, "done_reason": "stop",
                "prompt_eval_count": 321, "prompt_eval_cached_count": 270, "eval_count": 64
            })),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        let reply = provider
            .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
            .await
            .unwrap();
        let calls = reply.message.tool_calls.unwrap();
        assert_eq!(calls[0].id, "t1");
        assert_eq!(calls[0].function.arguments, r#"{"command":"echo hello"}"#);
        assert_eq!(reply.message.reasoning_content.as_deref(), Some("hmm"));
        assert_eq!(reply.finish_reason.as_deref(), Some("tool_calls"));
        let usage = reply.usage.unwrap();
        assert_eq!((usage.prompt_tokens, usage.cache_read_tokens), (321, 270));
    }

    // -- errors ------------------------------------------------------------

    #[tokio::test]
    async fn server_errors_keep_the_text_and_name_the_way_out() {
        let fake = serve(|seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(404, json!({"error": "model 'nope:latest' not found"})),
            _ => {
                let model = seen.body["model"].as_str().unwrap_or_default();
                if model == "nope:latest" {
                    Reply::Json(404, json!({"error": "model 'nope:latest' not found"}))
                } else {
                    Reply::Json(400, json!({"error": "request (7020 tokens) exceeds the available context size (4096 tokens), try increasing it"}))
                }
            }
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "nope:latest");
        let missing = provider
            .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(missing.contains("ollama pull nope:latest"), "{missing}");
        assert!(missing.contains("not found"), "{missing}");

        let big = provider
            .chat_completion(
                &[Message::user("hi")],
                &[],
                None,
                None,
                Some("qwen:latest"),
                None,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(big.contains("llm_providers.ollama.num_ctx"), "{big}");
        assert!(big.contains("7020 tokens"), "{big}");
        // The agent loop reads this wording as a context overflow.
        assert!(big.to_lowercase().contains("context length"), "{big}");
    }

    #[tokio::test]
    async fn error_field_of_a_200_reply_is_shown_without_json_quoting() {
        let fake = serve(|seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(200, show_reply()),
            _ => Reply::Json(200, json!({"error": "model \"x\" failed to load"})),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");

        let error = provider
            .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
            .await
            .unwrap_err();

        assert!(
            matches!(&error, AgentError::LlmApi(m) if m == "ollama: model \"x\" failed to load"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn unauthorized_server_maps_to_auth_failed() {
        let fake = serve(|seen| match seen.path.as_str() {
            "/api/show" => Reply::Json(401, json!({"error": "unauthorized"})),
            _ => Reply::Json(401, json!({"error": "unauthorized"})),
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        let error = provider
            .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, AgentError::AuthFailed(m) if m.contains("api_key")),
            "{error}"
        );
    }

    #[tokio::test]
    async fn refused_connection_names_the_url_and_ollama_serve() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let provider = OllamaProvider::new(&url, "qwen:latest");
        let error = provider
            .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&url) && error.contains("ollama serve"),
            "{error}"
        );
        let items = collect(&provider, None).await;
        assert!(items[0]
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("ollama serve"));
        assert!(provider
            .list_models(Duration::from_millis(500))
            .await
            .is_none());
    }

    #[tokio::test]
    async fn list_models_reads_api_tags() {
        let fake = serve(|_| {
            Reply::Json(
                200,
                json!({"models": [
                    {"name": "qwen:latest", "model": "qwen:latest"},
                    {"name": "llama3.2:3b", "model": "llama3.2:3b"}
                ]}),
            )
        })
        .await;
        let provider = OllamaProvider::new(&fake.url, "qwen:latest");
        assert_eq!(
            provider.list_models(Duration::from_secs(1)).await.unwrap(),
            ["qwen:latest", "llama3.2:3b"]
        );
        assert_eq!(fake.requests("/api/tags").len(), 1);
    }

    #[test]
    fn from_config_takes_only_the_ollama_block() {
        let mut config = LlmProviderConfig {
            base_url: Some("http://box:11434/v1".into()),
            num_ctx: Some(16_384),
            ..Default::default()
        };
        config.extra_headers.insert("X-A".into(), "1".into());
        let provider = OllamaProvider::from_config(Some(&config), Some("k".into()), "qwen:latest");
        assert_eq!(provider.root(), "http://box:11434");
        assert_eq!(provider.num_ctx, Some(16_384));
        assert_eq!(provider.api_key.as_deref(), Some("k"));
        assert_eq!(provider.extra_headers, [("X-A".to_owned(), "1".to_owned())]);
        let bare = OllamaProvider::from_config(None, None, "qwen:latest");
        assert!(bare.api_key.is_none());
        assert!(format!("{provider:?}").contains("has_key: true"));
        assert!(!format!("{provider:?}").contains("\"k\""));
    }
}
