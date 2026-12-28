//! LLM provider implementations.
//!
//! Provides concrete implementations of the `LlmProvider` trait for
//! OpenAI, Anthropic, and OpenRouter APIs.

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::StreamExt;
use reqwest::Client;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hermes_tools::net::{renew_shared_client, shared_client};

use hermes_core::{
    AgentError, FunctionCall, FunctionCallDelta, LlmProvider, LlmResponse, Message, MessageRole,
    StreamChunk, StreamDelta, ToolCall, ToolCallDelta, ToolSchema, UsageStats,
};

use crate::credential_pool::CredentialPool;
use crate::rate_limit::RateLimitTracker;

// ---------------------------------------------------------------------------
// Faults of a response: time limits, broken bodies, errors inside a body
// ---------------------------------------------------------------------------

/// Longest pause inside a streamed answer of a remote server.
const STREAM_IDLE: Duration = Duration::from_secs(180);
/// A local model can read a long prompt for minutes before its first token.
const LOCAL_STREAM_IDLE: Duration = Duration::from_secs(900);
/// Longest wait for a whole answer that is not streamed.
const REQUEST_LIMIT: Duration = Duration::from_secs(1800);

/// Idle limit of a stream: the provider setting, else
/// `HERMES_STREAM_STALE_TIMEOUT` (seconds), else by the address.
pub(crate) fn stream_idle_limit(configured: Option<Duration>, local: bool) -> Duration {
    configured
        .or_else(configured_idle)
        .or_else(|| {
            let secs = std::env::var("HERMES_STREAM_STALE_TIMEOUT").ok()?;
            Duration::try_from_secs_f64(secs.trim().parse().ok()?)
                .ok()
                .filter(|limit| !limit.is_zero())
        })
        .unwrap_or(if local {
            LOCAL_STREAM_IDLE
        } else {
            STREAM_IDLE
        })
}

/// Total limit of a request that is not streamed.
pub(crate) fn request_limit(configured: Option<Duration>) -> Duration {
    configured.or_else(configured_idle).unwrap_or(REQUEST_LIMIT)
}

tokio::task_local! {
    /// `stale_timeout_seconds` of the provider whose request is in progress.
    static CONFIGURED_IDLE: Duration;
}

fn configured_idle() -> Option<Duration> {
    CONFIGURED_IDLE.try_with(|limit| *limit).ok()
}

// ---------------------------------------------------------------------------
// Settings of an `llm_providers` block
// ---------------------------------------------------------------------------

/// What the user set for one provider, applied to each of its requests.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RequestSettings {
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub extra_body: Option<Value>,
    /// Requests per minute.
    pub rate_limit: Option<u32>,
    pub stale_timeout_seconds: Option<u64>,
}

impl From<&hermes_config::LlmProviderConfig> for RequestSettings {
    fn from(config: &hermes_config::LlmProviderConfig) -> Self {
        Self {
            max_tokens: config.max_tokens,
            temperature: config.temperature.map(f64::from),
            extra_body: config.extra_body.clone(),
            rate_limit: config.rate_limit.filter(|n| *n > 0),
            stale_timeout_seconds: config.stale_timeout_seconds.filter(|n| *n > 0),
        }
    }
}

impl RequestSettings {
    /// `provider` with these settings; `name` shares one rate limit.
    pub(crate) fn apply(self, name: &str, provider: Arc<dyn LlmProvider>) -> Arc<dyn LlmProvider> {
        if self.max_tokens.is_none()
            && self.temperature.is_none()
            && self.extra_body.is_none()
            && self.rate_limit.is_none()
            && self.stale_timeout_seconds.is_none()
        {
            return provider;
        }
        Arc::new(ConfiguredProvider {
            inner: provider,
            name: name.to_string(),
            settings: self,
        })
    }

    /// The config fields, overlaid by the fields of this call.
    fn extra_body_for(&self, call: Option<&Value>) -> Option<Value> {
        let Some(Value::Object(base)) = &self.extra_body else {
            return call.cloned();
        };
        let mut merged = base.clone();
        if let Some(Value::Object(over)) = call {
            merged.extend(over.clone());
        }
        Some(Value::Object(merged))
    }
}

/// Wait until the provider `name` may be asked again.
async fn wait_for_slot(name: &str, per_minute: u32) {
    static NEXT: std::sync::LazyLock<
        Mutex<std::collections::HashMap<String, tokio::time::Instant>>,
    > = std::sync::LazyLock::new(Default::default);
    let at = {
        let mut next = NEXT.lock().unwrap_or_else(|e| e.into_inner());
        let now = tokio::time::Instant::now();
        let at = next.get(name).map_or(now, |at| (*at).max(now));
        next.insert(name.to_string(), at + Duration::from_secs(60) / per_minute);
        at
    };
    tokio::time::sleep_until(at).await;
}

struct ConfiguredProvider {
    inner: Arc<dyn LlmProvider>,
    name: String,
    settings: RequestSettings,
}

#[async_trait]
impl LlmProvider for ConfiguredProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        if let Some(per_minute) = self.settings.rate_limit {
            wait_for_slot(&self.name, per_minute).await;
        }
        let extra_body = self.settings.extra_body_for(extra_body);
        let request = self.inner.chat_completion(
            messages,
            tools,
            max_tokens.or(self.settings.max_tokens),
            temperature.or(self.settings.temperature),
            model,
            extra_body.as_ref(),
        );
        match self.settings.stale_timeout_seconds {
            Some(secs) => {
                CONFIGURED_IDLE
                    .scope(Duration::from_secs(secs), request)
                    .await
            }
            None => request.await,
        }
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
        let extra_body = self.settings.extra_body_for(extra_body);
        let mut stream = self.inner.chat_completion_stream(
            messages,
            tools,
            max_tokens.or(self.settings.max_tokens),
            temperature.or(self.settings.temperature),
            model,
            extra_body.as_ref(),
        );
        let idle = self.settings.stale_timeout_seconds.map(Duration::from_secs);
        if let Some(limit) = idle {
            stream = futures::stream::poll_fn(move |cx| {
                CONFIGURED_IDLE.sync_scope(limit, || stream.poll_next_unpin(cx))
            })
            .boxed();
        }
        let Some(per_minute) = self.settings.rate_limit else {
            return stream;
        };
        let name = self.name.clone();
        futures::stream::once(async move {
            wait_for_slot(&name, per_minute).await;
            stream
        })
        .flatten()
        .boxed()
    }

    async fn context_window(&self, model: &str) -> Option<u64> {
        self.inner.context_window(model).await
    }
}

/// Newer Claude models answer 400 to sampling parameters, on any wire.
fn drop_unsupported_sampling(body: &mut Value, model: &str) {
    if !crate::reasoning_effort::anthropic_forbids_sampling(model) {
        return;
    }
    if let Some(object) = body.as_object_mut() {
        for key in ["temperature", "top_p", "top_k"] {
            object.remove(key);
        }
    }
}

/// Claude and Kimi cache a prompt only up to an explicit marker.
pub(crate) fn takes_cache_markers(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.contains("claude") || model.contains("kimi")
}

/// True for an address on this machine or the local network.
pub(crate) fn is_local_address(base_url: &str) -> bool {
    hermes_intelligence::model_metadata::is_local_endpoint(base_url)
        || reqwest::Url::parse(base_url)
            .ok()
            .and_then(|url| url.host_str()?.parse::<std::net::Ipv4Addr>().ok())
            .is_some_and(|ip| ip.is_private())
}

fn no_answer(limit: Duration) -> AgentError {
    AgentError::Timeout(format!(
        "the model server sent nothing for {}s",
        limit.as_secs_f64()
    ))
}

/// Run one exchange with the server and give up after `limit`.
pub(crate) async fn within<T>(
    limit: Duration,
    exchange: impl std::future::Future<Output = Result<T, AgentError>>,
) -> Result<T, AgentError> {
    tokio::time::timeout(limit, exchange)
        .await
        .unwrap_or_else(|_| Err(no_answer(limit)))
}

/// Body of a streamed answer. A broken connection is an I/O error and `idle`
/// without a byte is a timeout, so the retry loop tells them by type.
pub(crate) fn watched_body(
    response: reqwest::Response,
    idle: Duration,
) -> impl futures::Stream<Item = Result<impl AsRef<[u8]> + Send, AgentError>> + Send + Unpin {
    let body = Box::pin(response.bytes_stream());
    Box::pin(futures::stream::unfold(
        Some(body),
        move |body| async move {
            let mut body = body?;
            match tokio::time::timeout(idle, body.next()).await {
                Ok(Some(Ok(bytes))) => Some((Ok(bytes), Some(body))),
                Ok(Some(Err(e))) => {
                    Some((Err(AgentError::Io(format!("Stream read error: {e}"))), None))
                }
                Ok(None) => None,
                Err(_) => Some((Err(no_answer(idle)), None)),
            }
        },
    ))
}

/// The stream stopped before the model said that the answer is complete.
pub(crate) fn dropped_stream() -> AgentError {
    AgentError::Io(
        "Stream read error: the connection closed before the answer was complete".to_string(),
    )
}

/// A request that got no response. Connection trouble can be tried again.
pub(crate) fn send_error(context: &str, e: &reqwest::Error) -> AgentError {
    let text = format!("{context}: {e}");
    if e.is_builder() {
        AgentError::LlmApi(text)
    } else if e.is_timeout() {
        AgentError::Timeout(text)
    } else {
        AgentError::Io(text)
    }
}

/// `Retry-After` in seconds: a number or an HTTP date.
pub(crate) fn retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(secs) = value.parse::<f64>() {
        return (secs >= 0.0).then(|| secs.ceil() as u64);
    }
    let when = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    Some((when.timestamp() - chrono::Utc::now().timestamp()).max(0) as u64)
}

/// Error for a non-2xx answer. Keeps the server's Retry-After for the retry loop.
pub(crate) async fn status_error(response: reqwest::Response) -> AgentError {
    let status = response.status();
    let hint = retry_after_secs(response.headers())
        .map(|secs| format!(" (retry-after: {secs}s)"))
        .unwrap_or_default();
    let body = tokio::time::timeout(Duration::from_secs(30), response.text())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_else(|| "<no body>".to_string());
    AgentError::LlmApi(format!("API error {status}: {body}{hint}"))
}

/// An error object inside a 200 answer, worded like an HTTP error so the retry
/// loop reads both the same way.
pub(crate) fn in_body_error(error: &Value) -> AgentError {
    let kind = error
        .get("type")
        .or_else(|| error.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("error");
    let status = error
        .get("code")
        .and_then(Value::as_u64)
        .unwrap_or(match kind {
            "invalid_request_error" => 400,
            "authentication_error" => 401,
            "billing_error" | "insufficient_quota" => 402,
            "permission_error" => 403,
            "not_found_error" => 404,
            "request_too_large" => 413,
            "rate_limit_error" | "rate_limit_exceeded" => 429,
            "timeout_error" => 504,
            "overloaded_error" => 529,
            _ => 500,
        });
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .map_or_else(|| error.to_string(), str::to_string);
    AgentError::LlmApi(format!(
        "API error {status} in the response: {kind}: {message}"
    ))
}

/// The next complete server-sent event of `buffer`. Text is decoded per event:
/// a network chunk can end inside a letter.
fn next_sse_event(buffer: &mut Vec<u8>) -> Option<String> {
    let end = buffer.windows(2).position(|pair| pair == b"\n\n")?;
    let event = String::from_utf8_lossy(&buffer[..end]).into_owned();
    buffer.drain(..end + 2);
    Some(event)
}

// ---------------------------------------------------------------------------
// GenericProvider — a flexible, config-driven provider
// ---------------------------------------------------------------------------

/// A generic LLM provider that can be configured for any OpenAI-compatible API.
///
/// This is the primary provider used by the agent loop. It supports
/// OpenAI-compatible APIs via configuration.
#[derive(Debug, Clone)]
pub struct GenericProvider {
    /// Base URL for the API endpoint.
    pub base_url: String,
    /// API key for authentication.
    pub api_key: String,
    /// Default model identifier.
    pub model: String,
    /// HTTP client.
    client: Arc<Mutex<Client>>,
    /// Last time we rebuilt the client transport.
    client_refreshed_at: Arc<Mutex<Instant>>,
    /// Optional custom headers to send with every request.
    pub extra_headers: Vec<(String, String)>,
    /// Optional rate limit tracker.
    pub rate_limiter: Option<Arc<RateLimitTracker>>,
    /// Optional credential pool for key rotation.
    pub credential_pool: Option<Arc<CredentialPool>>,
    /// Configured idle limit of a response; `None` picks it by the address.
    stream_idle: Option<Duration>,
}

impl GenericProvider {
    /// The tool list is cut only on request: `openrouter_max_tools` in
    /// `extra_body` or `HERMES_OPENROUTER_MAX_TOOLS`.
    fn openrouter_tool_limit(extra_body: Option<&Value>) -> Option<usize> {
        extra_body
            .and_then(|v| v.get("openrouter_max_tools"))
            .and_then(|v| v.as_u64())
            .map(|limit| limit as usize)
            .or_else(|| {
                std::env::var("HERMES_OPENROUTER_MAX_TOOLS")
                    .ok()?
                    .parse()
                    .ok()
            })
    }

    fn tool_priority(name: &str) -> usize {
        // Prefer filesystem/search primitives first when we must trim toolset size.
        // These are the most common "remote mode" requests and preserve core utility.
        if name.starts_with("read_")
            || name.starts_with("write_")
            || name.starts_with("list_")
            || name.starts_with("glob")
            || name.starts_with("search")
            || name.starts_with("grep")
            || name.contains("file")
            || name.contains("dir")
            || name.contains("path")
        {
            return 0;
        }
        if name.starts_with("exec") || name.contains("terminal") || name.contains("shell") {
            return 1;
        }
        if name.starts_with("browser_") {
            return 2;
        }
        3
    }

    fn normalize_tools_payload(&self, tools: &[ToolSchema], extra_body: Option<&Value>) -> Value {
        let mut normalized: Vec<Value> = tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();

        let limit = Self::openrouter_tool_limit(extra_body)
            .filter(|limit| *limit < normalized.len() && self.base_url.contains("openrouter.ai"));
        if let Some(limit) = limit {
            let name = |v: &Value| {
                v["function"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            };
            normalized.sort_by_key(|v| Self::tool_priority(&name(v)));
            let dropped: Vec<String> = normalized.split_off(limit).iter().map(name).collect();
            tracing::warn!(
                "openrouter: tool limit {limit}, tools not sent: {}",
                dropped.join(", ")
            );
        }

        Value::Array(normalized)
    }

    /// Create a new generic provider.
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: api_key.into(),
            model: model.into(),
            client: Arc::new(Mutex::new(shared_client())),
            client_refreshed_at: Arc::new(Mutex::new(Instant::now())),
            extra_headers: Vec::new(),
            rate_limiter: None,
            credential_pool: None,
            stream_idle: None,
        }
    }

    /// End a request when the server sends nothing for `limit`.
    pub fn with_stream_idle(mut self, limit: Duration) -> Self {
        self.stream_idle = Some(limit);
        self
    }

    /// Add a custom header to be sent with every request.
    pub fn with_header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.push((key.into(), value.into()));
        self
    }

    /// Set a custom base URL.
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    /// Set the default model.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Attach a rate limit tracker.
    pub fn with_rate_limiter(mut self, tracker: Arc<RateLimitTracker>) -> Self {
        self.rate_limiter = Some(tracker);
        self
    }

    /// Attach a credential pool for API key rotation.
    pub fn with_credential_pool(mut self, pool: Arc<CredentialPool>) -> Self {
        self.credential_pool = Some(pool);
        self
    }

    /// Get the effective API key, using the credential pool if available.
    fn effective_api_key(&self) -> String {
        if let Some(ref pool) = self.credential_pool {
            pool.get_key()
        } else {
            self.api_key.clone()
        }
    }

    /// Check rate limits before making a request. Waits if needed.
    async fn check_rate_limit(&self) {
        if let Some(ref tracker) = self.rate_limiter {
            if let Some(wait_duration) = tracker.should_wait() {
                tracing::info!(
                    "Rate limited, waiting {:?} before next request",
                    wait_duration
                );
                tokio::time::sleep(wait_duration).await;
            }
        }
    }

    /// Update rate limit state from response headers.
    fn update_rate_limit(&self, headers: &reqwest::header::HeaderMap) {
        if let Some(ref tracker) = self.rate_limiter {
            tracker.update_from_headers(headers);
        }
    }

    /// Inject optional runtime hints: reasoning effort, vision preprocessing,
    /// and service tier.
    fn apply_runtime_hints(
        &self,
        body: &mut Value,
        messages: &[Message],
        extra_body: Option<&Value>,
    ) {
        // Reasoning effort passthrough (`low|medium|high`) using extra_body.reasoning_effort.
        if let Some(eb) = extra_body
            .and_then(|v| v.get("reasoning_effort"))
            .and_then(|v| v.as_str())
        {
            body["reasoning_effort"] = serde_json::json!(eb);
        }

        // OpenAI service tier passthrough.
        if let Some(st) = extra_body
            .and_then(|v| v.get("service_tier"))
            .and_then(|v| v.as_str())
        {
            body["service_tier"] = serde_json::json!(st);
        }

        // Vision preprocessing: if user content contains local file-like paths,
        // add a hint field used by downstream adapters.
        let needs_vision_preprocess = messages.iter().any(|m| {
            m.content
                .as_deref()
                .map(|c| c.contains(".png") || c.contains(".jpg") || c.contains("data:image/"))
                .unwrap_or(false)
        });
        if needs_vision_preprocess {
            body["vision_preprocessed"] = serde_json::json!(true);
        }
    }

    /// Force-close helper for future explicit TCP cleanup hooks.
    pub fn force_close_tcp_sockets(&self) {
        // reqwest handles connection pooling internally; dropping clones and relying
        // on idle timeout is currently sufficient for our runtime.
    }

    fn current_client(&self) -> Client {
        self.client
            .lock()
            .map(|c| c.clone())
            .unwrap_or_else(|_| Client::new())
    }

    fn refresh_client(&self, reason: &str) {
        tracing::warn!("rebuilding primary HTTP client: {}", reason);
        if let Ok(mut c) = self.client.lock() {
            *c = renew_shared_client();
        }
        if let Ok(mut t) = self.client_refreshed_at.lock() {
            *t = Instant::now();
        }
    }

    async fn maybe_refresh_stale_client(&self, probe_url: &str) {
        const STALE_CLIENT_REFRESH_SECS: u64 = 300;
        let stale_after = Duration::from_secs(STALE_CLIENT_REFRESH_SECS);
        let should_refresh = self
            .client_refreshed_at
            .lock()
            .map(|t| t.elapsed() >= stale_after)
            .unwrap_or(false);
        if !should_refresh {
            return;
        }
        let probe_client = self.current_client();
        match probe_client
            .get(probe_url)
            .timeout(Duration::from_secs(3))
            .send()
            .await
        {
            Ok(_) => {
                if let Ok(mut t) = self.client_refreshed_at.lock() {
                    *t = Instant::now();
                }
            }
            Err(e) => {
                if Self::is_connection_recoverable(&e) {
                    self.refresh_client(&format!("stale connection probe failed: {e}"));
                } else if let Ok(mut t) = self.client_refreshed_at.lock() {
                    *t = Instant::now();
                }
            }
        }
    }

    fn is_connection_recoverable(err: &reqwest::Error) -> bool {
        if err.is_connect() || err.is_timeout() || err.is_request() {
            return true;
        }
        let msg = err.to_string().to_lowercase();
        msg.contains("connection reset")
            || msg.contains("connection closed")
            || msg.contains("broken pipe")
            || msg.contains("pool")
            || msg.contains("eof")
    }

    fn should_sanitize_tool_calls(extra_body: Option<&Value>) -> bool {
        extra_body
            .and_then(|v| {
                v.get("strict_tool_calls")
                    .or_else(|| v.get("strict_api"))
                    .or_else(|| v.get("provider_strict"))
            })
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    fn sanitize_messages_for_strict_api(messages: &[Message], enabled: bool) -> Value {
        let mut out = Vec::with_capacity(messages.len());
        for msg in messages {
            let mut api_msg = serde_json::to_value(msg).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(tool_calls) = api_msg.get_mut("tool_calls").and_then(|v| v.as_array_mut()) {
                let mut rebuilt_tool_calls: Vec<Value> = Vec::with_capacity(tool_calls.len());
                for tc in tool_calls.iter() {
                    if let Some(obj) = tc.as_object() {
                        let id = obj.get("id").cloned();
                        let function = obj.get("function").cloned().or_else(|| {
                            let name = obj.get("name").and_then(|v| v.as_str())?;
                            let arguments = obj
                                .get("arguments")
                                .cloned()
                                .map(|v| {
                                    if let Some(s) = v.as_str() {
                                        Value::String(s.to_string())
                                    } else {
                                        Value::String(v.to_string())
                                    }
                                })
                                .unwrap_or_else(|| Value::String("{}".to_string()));
                            Some(serde_json::json!({
                                "name": name,
                                "arguments": arguments,
                            }))
                        });
                        // Defensive: drop malformed legacy tool_call items that cannot be
                        // converted into OpenAI-compatible {"function": {...}} shape.
                        if function.is_none() {
                            continue;
                        }
                        let mut stripped = serde_json::Map::new();
                        if let Some(v) = id {
                            stripped.insert("id".to_string(), v);
                        }
                        stripped.insert(
                            "type".to_string(),
                            obj.get("type")
                                .cloned()
                                .unwrap_or_else(|| Value::String("function".to_string())),
                        );
                        if let Some(v) = function {
                            stripped.insert("function".to_string(), v);
                        }
                        if enabled {
                            rebuilt_tool_calls.push(Value::Object(stripped));
                        } else {
                            // Always keep an OpenAI-compatible representation to avoid provider
                            // deserialization errors when replaying tool call messages.
                            let mut merged = obj.clone();
                            if let Some(v) = stripped.get("function").cloned() {
                                merged.insert("function".to_string(), v);
                            }
                            merged.insert(
                                "type".to_string(),
                                stripped
                                    .get("type")
                                    .cloned()
                                    .unwrap_or_else(|| Value::String("function".to_string())),
                            );
                            rebuilt_tool_calls.push(Value::Object(merged));
                        }
                    }
                }
                if let Some(api_obj) = api_msg.as_object_mut() {
                    if rebuilt_tool_calls.is_empty() {
                        api_obj.remove("tool_calls");
                    } else {
                        api_obj.insert("tool_calls".to_string(), Value::Array(rebuilt_tool_calls));
                    }
                }
            }
            // Session bookkeeping, not part of the Chat Completions message.
            if let Some(api_obj) = api_msg.as_object_mut() {
                api_obj.remove("reasoning_signature");
                api_obj.remove("finish_reason");
                api_obj.remove("sent_at");
                api_obj.remove("images");
                if !msg.images.is_empty() && msg.role == MessageRole::User {
                    api_obj.insert(
                        "content".to_string(),
                        crate::images::chat_content(msg.content.as_deref(), &msg.images),
                    );
                }
            }
            out.push(api_msg);
        }
        Value::Array(out)
    }

    /// Messages as they go on the Chat Completions wire. Claude and Kimi behind
    /// OpenRouter take a cache marker on a content part; no server knows the
    /// internal `cache_control` field of a message.
    fn wire_messages(&self, messages: &[Message], model: &str, strict: bool) -> Value {
        let messages = crate::images::visible_to(messages, model);
        let messages = &messages[..];
        let mut out = Self::sanitize_messages_for_strict_api(messages, strict);
        let markers = self.base_url.contains("openrouter.ai") && takes_cache_markers(model);
        for message in out.as_array_mut().into_iter().flatten() {
            let Some(object) = message.as_object_mut() else {
                continue;
            };
            if object.remove("cache_control").is_none() || !markers {
                continue;
            }
            // An empty text part cannot carry a marker.
            let Some(text) = object
                .get("content")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            else {
                continue;
            };
            let part = serde_json::json!([
                {"type": "text", "text": text, "cache_control": cache_marker()}
            ]);
            object.insert("content".to_string(), part);
        }
        out
    }

    fn build_request(
        &self,
        client: &Client,
        url: &str,
        api_key: &str,
        body: &Value,
    ) -> reqwest::RequestBuilder {
        let mut req = client
            .post(url)
            .header("Authorization", format!("Bearer {}", api_key))
            .header("Content-Type", "application/json")
            .json(body);
        for (key, value) in &self.extra_headers {
            req = req.header(key.as_str(), value.as_str());
        }
        req
    }

    async fn send_with_dead_connection_recovery(
        &self,
        url: &str,
        api_key: &str,
        body: &Value,
    ) -> Result<reqwest::Response, AgentError> {
        self.maybe_refresh_stale_client(url).await;
        let client = self.current_client();
        match self.build_request(&client, url, api_key, body).send().await {
            Ok(resp) => Ok(resp),
            Err(e) => {
                if !Self::is_connection_recoverable(&e) {
                    return Err(send_error("HTTP request failed", &e));
                }
                self.refresh_client(&format!("recoverable transport error: {e}"));
                let retry_client = self.current_client();
                self.build_request(&retry_client, url, api_key, body)
                    .send()
                    .await
                    .map_err(|e2| send_error("HTTP request failed after reconnect retry", &e2))
            }
        }
    }
}

/// The effort as OpenRouter reads it (`plugins/model-providers/openrouter` of the
/// Python project): `reasoning.effort`, and `verbosity` for a Claude model that
/// always thinks, because such a model answers 400 to a `reasoning` field.
fn openrouter_extra_body(extra_body: Option<&Value>, model: &str) -> Option<Value> {
    let mut extra = extra_body?.clone();
    let Some(effort) = extra
        .as_object_mut()
        .and_then(|fields| fields.remove("reasoning_effort"))
    else {
        return Some(extra);
    };
    let off = effort == "none";
    if crate::reasoning_effort::anthropic_is_adaptive(model) {
        if !off {
            extra["verbosity"] = effort;
        }
    } else if !(off
        && model.starts_with("openai/")
        && crate::reasoning_effort::supported_efforts("codex", model)
            .is_some_and(|levels| !levels.contains(&"none")))
    {
        extra["reasoning"] = serde_json::json!({ "effort": effort });
    }
    Some(extra)
}

fn merge_wire_options(body: &mut Value, extra_body: Option<&Value>) {
    if let Some(Value::Object(map)) = extra_body {
        for (k, v) in map {
            // Settings of this program, not fields of the API.
            if !matches!(
                k.as_str(),
                "strict_api" | "strict_tool_calls" | "provider_strict" | "openrouter_max_tools"
            ) {
                body[k] = v.clone();
            }
        }
    }
}

#[async_trait]
impl LlmProvider for GenericProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.check_rate_limit().await;

        let effective_model = model.unwrap_or(&self.model);
        let api_key = self.effective_api_key();
        let strict_tool_sanitize = Self::should_sanitize_tool_calls(extra_body);
        let api_messages = self.wire_messages(messages, effective_model, strict_tool_sanitize);

        let mut body = serde_json::json!({
            "model": effective_model,
            "messages": api_messages,
        });

        if let Some(mt) = max_tokens {
            body["max_tokens"] = serde_json::json!(mt);
        }
        if let Some(temp) = temperature {
            body["temperature"] = serde_json::json!(temp);
        }
        if !tools.is_empty() {
            body["tools"] = self.normalize_tools_payload(tools, extra_body);
        }
        merge_wire_options(&mut body, extra_body);
        drop_unsupported_sampling(&mut body, effective_model);
        self.apply_runtime_hints(&mut body, messages, extra_body);

        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));

        let exchange = async {
            let resp = self
                .send_with_dead_connection_recovery(&url, &api_key, &body)
                .await?;

            self.update_rate_limit(resp.headers());

            if !resp.status().is_success() {
                return Err(status_error(resp).await);
            }

            resp.json::<Value>()
                .await
                .map_err(|e| AgentError::Io(format!("Failed to parse response: {e}")))
        };
        let resp_json = within(request_limit(self.stream_idle), exchange).await?;

        parse_openai_response(&resp_json)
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
        let model = model.map(|s| s.to_string());
        let extra_body = extra_body.cloned();

        async_stream::stream! {
            provider.check_rate_limit().await;

            let effective_model = model.as_deref().unwrap_or(&provider.model);
            let api_key = provider.effective_api_key();
            let strict_tool_sanitize = GenericProvider::should_sanitize_tool_calls(extra_body.as_ref());
            let api_messages =
                provider.wire_messages(&messages, effective_model, strict_tool_sanitize);

            let mut body = serde_json::json!({
                "model": effective_model,
                "messages": api_messages,
                "stream": true,
            });

            if let Some(mt) = max_tokens {
                body["max_tokens"] = serde_json::json!(mt);
            }
            if let Some(temp) = temperature {
                body["temperature"] = serde_json::json!(temp);
            }
            if !tools.is_empty() {
                body["tools"] = provider.normalize_tools_payload(&tools, extra_body.as_ref());
            }
            merge_wire_options(&mut body, extra_body.as_ref());
            drop_unsupported_sampling(&mut body, effective_model);
            provider.apply_runtime_hints(&mut body, &messages, extra_body.as_ref());
            // Request usage in the final streaming chunk
            body["stream_options"] = serde_json::json!({"include_usage": true});

            let url = format!("{}/chat/completions", provider.base_url.trim_end_matches('/'));

            let idle = stream_idle_limit(provider.stream_idle, is_local_address(&provider.base_url));
            let send = provider.send_with_dead_connection_recovery(&url, &api_key, &body);
            let resp = match within(idle, send).await {
                Ok(r) => r,
                Err(e) => {
                    yield Err(e);
                    return;
                }
            };

            provider.update_rate_limit(resp.headers());

            if !resp.status().is_success() {
                yield Err(status_error(resp).await);
                return;
            }

            let mut byte_stream = watched_body(resp, idle);
            let mut buffer = Vec::new();
            // The model has said that the answer is complete
            let mut finished = false;
            let mut open = true;

            while open {
                match byte_stream.next().await {
                    Some(Ok(bytes)) => buffer.extend_from_slice(bytes.as_ref()),
                    // Only the tail of a complete answer is lost
                    Some(Err(_)) if finished => return,
                    Some(Err(e)) => {
                        yield Err(e);
                        return;
                    }
                    None => {
                        open = false;
                        buffer.extend_from_slice(b"\n\n");
                    }
                }

                // Process complete SSE events (separated by double newlines)
                while let Some(event_block) = next_sse_event(&mut buffer) {
                    for line in event_block.lines() {
                        let Some(data) = line.trim().strip_prefix("data: ") else {
                            continue;
                        };
                        let data = data.trim();
                        if data == "[DONE]" {
                            // Stream finished
                            return;
                        }
                        let json = match serde_json::from_str::<Value>(data) {
                            Ok(json) => json,
                            Err(e) => {
                                tracing::warn!("Failed to parse SSE data: {e}");
                                continue;
                            }
                        };
                        if let Some(error) = json.get("error").filter(|e| !e.is_null()) {
                            yield Err(in_body_error(error));
                            return;
                        }
                        if let Some(chunk) = parse_sse_chunk(&json) {
                            finished |= chunk.finish_reason.is_some();
                            yield Ok(chunk);
                        }
                    }
                }
            }

            if !finished {
                yield Err(dropped_stream());
            }
        }
        .boxed()
    }
}

// ---------------------------------------------------------------------------
// OpenAiProvider
// ---------------------------------------------------------------------------

/// OpenAI API provider.
#[derive(Debug, Clone)]
pub struct OpenAiProvider {
    inner: GenericProvider,
}

impl OpenAiProvider {
    /// Create a new OpenAI provider with the given API key.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            inner: GenericProvider::new("https://api.openai.com/v1", api_key, "gpt-4o"),
        }
    }

    /// Use a custom base URL (e.g., for Azure OpenAI).
    pub fn with_base_url(self, base_url: impl Into<String>) -> Self {
        Self {
            inner: self.inner.with_base_url(base_url),
        }
    }

    /// Set the default model.
    pub fn with_model(self, model: impl Into<String>) -> Self {
        Self {
            inner: self.inner.with_model(model),
        }
    }

    /// Attach a credential pool for API key rotation.
    pub fn with_credential_pool(self, pool: Arc<CredentialPool>) -> Self {
        Self {
            inner: self.inner.with_credential_pool(pool),
        }
    }
}

#[async_trait]
impl LlmProvider for OpenAiProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.inner
            .chat_completion(messages, tools, max_tokens, temperature, model, extra_body)
            .await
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
        self.inner.chat_completion_stream(
            messages,
            tools,
            max_tokens,
            temperature,
            model,
            extra_body,
        )
    }
}

// ---------------------------------------------------------------------------
// AnthropicProvider
// ---------------------------------------------------------------------------

// Subscription (OAuth) requests must look like Claude Code, or Anthropic bills them
// as third-party API use and answers 429/400. Mirrors ../hermes-agent
// agent/anthropic_adapter.py `_apply_claude_code_identity`.
// UA version is the Python fallback; Anthropic rejects versions below 2.1.280.
const CLAUDE_CODE_VERSION: &str = "2.1.358";
const CLAUDE_CODE_ENTRYPOINT: &str = "sdk-cli";
const CLAUDE_CODE_USER_AGENT: &str = "claude-cli/2.1.358 (external, sdk-cli)";
const CLAUDE_CODE_SYSTEM_PREFIX: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

fn sanitize_oauth_text(text: &str) -> String {
    text.replace("Hermes Agent", "Claude Code")
        .replace("Hermes agent", "Claude Code")
        .replace("Nous Research", "Anthropic")
}

fn claude_code_fingerprint(messages: Option<&Value>) -> String {
    let text = messages
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|m| m["role"] == "user")
        .and_then(|m| match &m["content"] {
            Value::String(s) => Some(s.clone()),
            Value::Array(blocks) => blocks
                .iter()
                .find(|b| b["type"] == "text")
                .and_then(|b| b["text"].as_str().map(str::to_string)),
            _ => None,
        })
        .unwrap_or_default();
    // JS `text[i]` is a UTF-16 code unit; a lone surrogate becomes U+FFFD in UTF-8.
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut chars = String::new();
    for i in [4usize, 7, 20] {
        match units.get(i) {
            Some(&u) => chars.push_str(&String::from_utf16_lossy(&[u])),
            None => chars.push('0'),
        }
    }
    let mut input = b"59cf53e54c78".to_vec();
    input.extend_from_slice(chars.as_bytes());
    input.extend_from_slice(CLAUDE_CODE_VERSION.as_bytes());
    let hash = ring::digest::digest(&ring::digest::SHA256, &input);
    let hex: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    hex[..3].to_string()
}

fn apply_claude_code_identity(body: &mut Value) {
    let fp = claude_code_fingerprint(body.get("messages"));
    let mut system = vec![
        serde_json::json!({"type":"text","text": format!("x-anthropic-billing-header: cc_version={CLAUDE_CODE_VERSION}.{fp}; cc_entrypoint={CLAUDE_CODE_ENTRYPOINT};")}),
        serde_json::json!({"type":"text","text": CLAUDE_CODE_SYSTEM_PREFIX}),
    ];
    match body.get("system") {
        Some(Value::String(text)) if !text.is_empty() => {
            system.push(serde_json::json!({"type":"text","text":sanitize_oauth_text(text)}))
        }
        Some(Value::Array(blocks)) => system.extend(blocks.iter().cloned().map(|mut block| {
            if let Some(text) = block["text"].as_str().map(sanitize_oauth_text) {
                block["text"] = Value::String(text);
            }
            block
        })),
        _ => {}
    }
    body["system"] = Value::Array(system);
}

/// The only `cache_control` value Anthropic accepts. The internal `CacheType`
/// (e.g. `Persistent`) never goes on the wire: any other value is a 400.
fn cache_marker() -> Value {
    serde_json::json!({"type": "ephemeral"})
}

/// Put the cache marker on the last block that may carry one. Anthropic
/// rejects `cache_control` on an empty text block, so such blocks are skipped.
fn mark_last_block(blocks: &mut [Value]) {
    let carries_marker = |block: &Value| {
        block["type"] != "text" || block["text"].as_str().is_some_and(|t| !t.is_empty())
    };
    if let Some(block) = blocks.iter_mut().rev().find(|b| carries_marker(b)) {
        block["cache_control"] = cache_marker();
    }
}

/// Anthropic allows at most this many `cache_control` blocks per request.
const MAX_CACHE_MARKERS: usize = 4;

/// A system message that comes after the conversation has started, as a user
/// message at its own place. `None` for blank text: Anthropic rejects empty
/// text blocks. The cache marker of the note stays on its block.
fn system_note_message(msg: &Message) -> Option<Value> {
    let text = msg.content.as_deref().filter(|t| !t.trim().is_empty())?;
    let mut blocks = vec![serde_json::json!({"type": "text", "text": text})];
    if msg.cache_control.is_some() {
        mark_last_block(&mut blocks);
    }
    Some(serde_json::json!({"role": "user", "content": blocks}))
}

/// Keep the request under the marker cap: the `system` marker and the newest
/// message markers survive, the oldest message markers are dropped first.
fn enforce_cache_marker_limit(body: &mut Value) {
    let in_system = body["system"].as_array().map_or(0, |blocks| {
        blocks
            .iter()
            .filter(|b| b.get("cache_control").is_some())
            .count()
    });
    let allowed = MAX_CACHE_MARKERS.saturating_sub(in_system);
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let mut marked: Vec<&mut Value> = messages
        .iter_mut()
        .filter_map(|m| m.get_mut("content").and_then(Value::as_array_mut))
        .flatten()
        .filter(|b| b.get("cache_control").is_some())
        .collect();
    let excess = marked.len().saturating_sub(allowed);
    for block in marked.iter_mut().take(excess) {
        if let Some(object) = block.as_object_mut() {
            object.remove("cache_control");
        }
    }
}

// The stream parser has only chunks to hand out, so it leaves the signed thinking block here,
// keyed by the first tool_use id. The agent loop moves it into the assistant `Message`
// (see `signed_thinking`), which is what a saved session keeps.
static SIGNED_THINKING: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, Value>>,
> = std::sync::LazyLock::new(Default::default);

/// Thinking text and signature of the answer that starts with this tool_use id.
pub(crate) fn signed_thinking(first_tool_id: &str) -> Option<(String, String)> {
    let table = SIGNED_THINKING.lock().unwrap();
    let block = table.get(first_tool_id)?;
    Some((
        block["thinking"].as_str()?.to_string(),
        block["signature"].as_str()?.to_string(),
    ))
}

pub(crate) fn remember_signed_thinking(tool_ids: &[String], thinking: &str, signature: &str) {
    let Some(first) = tool_ids.first() else {
        return;
    };
    if signature.is_empty() {
        return;
    }
    let mut table = SIGNED_THINKING.lock().unwrap();
    if table.len() >= 256 {
        table.clear();
    }
    table.insert(
        first.clone(),
        serde_json::json!({"type": "thinking", "thinking": thinking, "signature": signature}),
    );
}

/// Anthropic API provider with native Messages API support.
///
/// Uses Anthropic's own message format rather than OpenAI-compatible format:
/// - System message goes in `system` parameter, not in messages array
/// - Uses either an API key or a subscription bearer token
/// - Content blocks use array format with typed blocks
/// - Tool use returns `type: "tool_use"` content blocks
#[derive(Debug, Clone)]
pub struct AnthropicProvider {
    oauth: bool,
    session_id: Option<String>,
    /// Base URL for the Anthropic API.
    pub base_url: String,
    /// API key for authentication.
    pub api_key: String,
    /// Default model identifier.
    pub model: String,
    /// HTTP client.
    client: Arc<Mutex<Client>>,
    /// Last time we rebuilt the client transport.
    client_refreshed_at: Arc<Mutex<Instant>>,
    /// Anthropic API version header.
    pub api_version: String,
    /// Optional rate limit tracker.
    pub rate_limiter: Option<Arc<RateLimitTracker>>,
    /// Optional credential pool.
    pub credential_pool: Option<Arc<CredentialPool>>,
    /// Configured idle limit of a response; `None` picks it by the address.
    stream_idle: Option<Duration>,
    /// The 5-hour window of the subscription from the last response. Only an OAuth login has one.
    window: Arc<Mutex<Option<hermes_core::SubscriptionWindow>>>,
}

impl AnthropicProvider {
    /// End a request when the server sends nothing for `limit`.
    pub fn with_stream_idle(mut self, limit: Duration) -> Self {
        self.stream_idle = Some(limit);
        self
    }

    pub fn with_oauth(mut self) -> Self {
        self.oauth = true;
        self
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// Create a new Anthropic provider with the given API key.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.anthropic.com".to_string(),
            oauth: false,
            session_id: None,
            api_key: api_key.into(),
            model: "claude-3-5-sonnet-20241022".to_string(),
            client: Arc::new(Mutex::new(shared_client())),
            client_refreshed_at: Arc::new(Mutex::new(Instant::now())),
            api_version: "2023-06-01".to_string(),
            rate_limiter: None,
            credential_pool: None,
            stream_idle: None,
            window: Arc::default(),
        }
    }

    /// Put the window of the response headers where [`LlmProvider::subscription_window`] reads it.
    fn record_window(&self, headers: &reqwest::header::HeaderMap) {
        if !self.oauth {
            return;
        }
        if let Some(window) = window_from_headers(headers) {
            *self.window.lock().unwrap_or_else(|e| e.into_inner()) = Some(window);
        }
    }

    /// Set the default model.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Set a custom base URL.
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    /// Attach a rate limit tracker.
    pub fn with_rate_limiter(mut self, tracker: Arc<RateLimitTracker>) -> Self {
        self.rate_limiter = Some(tracker);
        self
    }

    /// Attach a credential pool.
    pub fn with_credential_pool(mut self, pool: Arc<CredentialPool>) -> Self {
        self.credential_pool = Some(pool);
        self
    }

    fn effective_api_key(&self) -> String {
        if let Some(ref pool) = self.credential_pool {
            pool.get_key()
        } else {
            self.api_key.clone()
        }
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

    fn current_client(&self) -> Client {
        self.client
            .lock()
            .map(|c| c.clone())
            .unwrap_or_else(|_| Client::new())
    }

    fn refresh_client(&self, reason: &str) {
        tracing::warn!("rebuilding anthropic HTTP client: {}", reason);
        if let Ok(mut c) = self.client.lock() {
            *c = renew_shared_client();
        }
        if let Ok(mut t) = self.client_refreshed_at.lock() {
            *t = Instant::now();
        }
    }

    async fn maybe_refresh_stale_client(&self, probe_url: &str) {
        const STALE_CLIENT_REFRESH_SECS: u64 = 300;
        let stale_after = Duration::from_secs(STALE_CLIENT_REFRESH_SECS);
        let should_refresh = self
            .client_refreshed_at
            .lock()
            .map(|t| t.elapsed() >= stale_after)
            .unwrap_or(false);
        if !should_refresh {
            return;
        }
        let probe_client = self.current_client();
        match probe_client
            .get(probe_url)
            .timeout(Duration::from_secs(3))
            .send()
            .await
        {
            Ok(_) => {
                if let Ok(mut t) = self.client_refreshed_at.lock() {
                    *t = Instant::now();
                }
            }
            Err(e) => {
                if GenericProvider::is_connection_recoverable(&e) {
                    self.refresh_client(&format!("stale connection probe failed: {e}"));
                } else if let Ok(mut t) = self.client_refreshed_at.lock() {
                    *t = Instant::now();
                }
            }
        }
    }

    fn build_request(
        &self,
        client: &Client,
        url: &str,
        api_key: &str,
        body: &Value,
    ) -> reqwest::RequestBuilder {
        let request = client.post(url);
        let mut wire_body = body.clone();
        let mut betas = Vec::new();
        let request = if self.oauth {
            apply_claude_code_identity(&mut wire_body);
            betas.push(crate::auth::ANTHROPIC_OAUTH_BETAS);
            request
                .bearer_auth(api_key)
                .header("x-app", "cli")
                .header("user-agent", CLAUDE_CODE_USER_AGENT)
                .header("anthropic-dangerous-direct-browser-access", "true")
                .header("x-stainless-arch", "x64")
                .header("x-stainless-lang", "js")
                .header("x-stainless-os", "Linux")
                .header("x-stainless-package-version", "0.128.0")
                .header("x-stainless-retry-count", "0")
                .header("x-stainless-runtime", "node")
                .header("x-stainless-runtime-version", "v26.12.1")
                .header("x-stainless-timeout", "600")
        } else {
            request.header("x-api-key", api_key)
        };
        // billion-context counts a 1M model as 200K until the request carries this beta.
        let long_context = crate::agent_builder::billion_context_upstream(url).is_some()
            && body["model"].as_str().is_some_and(|model| {
                hermes_intelligence::model_metadata::get_model_context_length(model) >= 1_000_000
            });
        if long_context {
            betas.push("context-1m-2025-08-07");
        }
        let request = if betas.is_empty() {
            request
        } else {
            request.header("anthropic-beta", betas.join(","))
        };
        let request = request
            .header("anthropic-version", &self.api_version)
            .header("Content-Type", "application/json");
        let request = match (&self.oauth, &self.session_id) {
            (true, Some(sid)) if !sid.is_empty() => request.header("x-claude-code-session-id", sid),
            _ => request,
        };
        request.json(&wire_body)
    }

    async fn send_with_dead_connection_recovery(
        &self,
        url: &str,
        api_key: &str,
        body: &Value,
    ) -> Result<reqwest::Response, AgentError> {
        self.maybe_refresh_stale_client(url).await;
        let client = self.current_client();
        let response = match self.build_request(&client, url, api_key, body).send().await {
            Ok(resp) => Ok(resp),
            Err(e) => {
                if !GenericProvider::is_connection_recoverable(&e) {
                    return Err(send_error("HTTP request failed", &e));
                }
                self.refresh_client(&format!("recoverable transport error: {e}"));
                let retry_client = self.current_client();
                self.build_request(&retry_client, url, api_key, body)
                    .send()
                    .await
                    .map_err(|e2| send_error("HTTP request failed after reconnect retry", &e2))
            }
        }?;
        self.update_rate_limit(response.headers());
        // The window of an answer that was refused is not the window of the account.
        if response.status().is_success() {
            self.record_window(response.headers());
        }
        match response.status() {
            reqwest::StatusCode::UNAUTHORIZED => {
                Err(AgentError::AuthFailed("Anthropic HTTP 401".into()))
            }
            reqwest::StatusCode::TOO_MANY_REQUESTS => {
                // The number of an earlier answer is stale now: the next check asks the account.
                *self.window.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let retry_after_secs = retry_after_secs(response.headers());
                let headers = loggable_headers(response.headers());
                let body = response.text().await.unwrap_or_default();
                tracing::warn!(
                    status = 429,
                    %headers,
                    body = %body.chars().take(500).collect::<String>(),
                    "Anthropic rate limited"
                );
                Err(AgentError::RateLimited { retry_after_secs })
            }
            _ => Ok(response),
        }
    }

    fn messages_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/').trim_end_matches("/v1");
        if self.oauth {
            format!("{base}/v1/messages?beta=true")
        } else {
            format!("{base}/v1/messages")
        }
    }

    /// Convert internal messages to Anthropic format, extracting system message.
    fn convert_messages(messages: &[Message]) -> (Option<String>, Vec<Value>) {
        let mut system_text: Option<String> = None;
        let mut anthropic_messages: Vec<Value> = Vec::new();
        // Only system messages before the first conversation message form `system`.
        // `system` stands before every message, so a note added mid-run must not
        // change it: that would drop the whole prompt cache. A later note goes in
        // place as user text instead.
        let mut seen_conversation = false;
        // Tool results the last assistant message still waits for. A note that arrives
        // meanwhile waits too, so every tool_result stays right after its tool_use.
        let mut pending_results = 0usize;
        let mut deferred_notes: Vec<Value> = Vec::new();

        for msg in messages {
            if matches!(msg.role, MessageRole::User | MessageRole::Assistant) {
                // A new turn ends the wait (a tool_use without results): hold no note longer.
                pending_results = 0;
                anthropic_messages.append(&mut deferred_notes);
            }
            if msg.role != MessageRole::System {
                seen_conversation = true;
            }
            match msg.role {
                MessageRole::System if !seen_conversation => {
                    // Anthropic: system goes in a separate `system` parameter
                    let content = msg.content.as_deref().unwrap_or("");
                    system_text = Some(match system_text {
                        Some(existing) => format!("{existing}\n\n{content}"),
                        None => content.to_string(),
                    });
                }
                MessageRole::System => {
                    if let Some(note) = system_note_message(msg) {
                        if pending_results > 0 {
                            deferred_notes.push(note);
                        } else {
                            anthropic_messages.push(note);
                        }
                    }
                }
                MessageRole::User => {
                    let mut content_blocks = crate::images::anthropic_blocks(&msg.images);
                    if let Some(ref text) = msg.content {
                        content_blocks.push(serde_json::json!({"type": "text", "text": text}));
                    }
                    if msg.cache_control.is_some() {
                        mark_last_block(&mut content_blocks);
                    }
                    anthropic_messages.push(serde_json::json!({
                        "role": "user",
                        "content": content_blocks,
                    }));
                }
                MessageRole::Assistant => {
                    let mut content_blocks = Vec::new();
                    if let Some(ref text) = msg.content {
                        if !text.is_empty() {
                            content_blocks.push(serde_json::json!({"type": "text", "text": text}));
                        }
                    }
                    // Anthropic wants the signed thinking block back, before the tool_use blocks.
                    if let Some(first) = msg.tool_calls.as_ref().and_then(|calls| calls.first()) {
                        let kept = msg.reasoning_signature.clone().map(|signature| {
                            (msg.reasoning_content.clone().unwrap_or_default(), signature)
                        });
                        if let Some((thinking, signature)) =
                            kept.or_else(|| signed_thinking(&first.id))
                        {
                            content_blocks.insert(
                                0,
                                serde_json::json!({"type": "thinking", "thinking": thinking, "signature": signature}),
                            );
                        }
                    }
                    // Convert tool_calls to Anthropic tool_use blocks
                    if let Some(ref tool_calls) = msg.tool_calls {
                        for tc in tool_calls {
                            let input: Value = serde_json::from_str(&tc.function.arguments)
                                .unwrap_or(serde_json::json!({}));
                            content_blocks.push(serde_json::json!({
                                "type": "tool_use",
                                "id": tc.id,
                                "name": tc.function.name,
                                "input": input,
                            }));
                        }
                    }
                    if msg.cache_control.is_some() {
                        mark_last_block(&mut content_blocks);
                    }
                    if !content_blocks.is_empty() {
                        anthropic_messages.push(serde_json::json!({
                            "role": "assistant",
                            "content": content_blocks,
                        }));
                    }
                    pending_results = msg.tool_calls.as_ref().map_or(0, Vec::len);
                }
                MessageRole::Tool => {
                    // Anthropic: tool results go as user messages with tool_result content blocks
                    let mut content_blocks = vec![serde_json::json!({
                        "type": "tool_result",
                        "tool_use_id": msg.tool_call_id.as_deref().unwrap_or(""),
                        "content": msg.content.as_deref().unwrap_or(""),
                    })];
                    if msg.cache_control.is_some() {
                        mark_last_block(&mut content_blocks);
                    }
                    anthropic_messages.push(serde_json::json!({
                        "role": "user",
                        "content": content_blocks,
                    }));
                    pending_results = pending_results.saturating_sub(1);
                    if pending_results == 0 {
                        anthropic_messages.append(&mut deferred_notes);
                    }
                }
            }
        }

        // Notes behind a tool_use that never got its results still go out.
        anthropic_messages.append(&mut deferred_notes);
        (system_text, anthropic_messages)
    }

    /// Convert tool schemas to Anthropic tool format.
    fn convert_tools(tools: &[ToolSchema]) -> Vec<Value> {
        tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect()
    }

    /// `system` request parameter: one text block, with the cache marker when the
    /// caller marked a leading system message. A marked later note must not move
    /// the marker of `system`. Empty text is left out because Anthropic
    /// rejects empty text blocks.
    fn system_param(messages: &[Message], system_text: Option<String>) -> Option<Value> {
        let text = system_text.filter(|t| !t.is_empty())?;
        let mut blocks = vec![serde_json::json!({"type": "text", "text": text})];
        if messages
            .iter()
            .take_while(|m| m.role == MessageRole::System)
            .any(|m| m.cache_control.is_some())
        {
            mark_last_block(&mut blocks);
        }
        Some(Value::Array(blocks))
    }

    /// Assemble the `/v1/messages` body; shared by the plain and the streaming call.
    fn build_body(
        effective_model: &str,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        stream: bool,
        extra_body: Option<&Value>,
    ) -> Value {
        let (system_text, anthropic_messages) = Self::convert_messages(messages);

        let mut body = serde_json::json!({
            "model": effective_model,
            "messages": anthropic_messages,
            "max_tokens": max_tokens.unwrap_or_else(|| {
                crate::reasoning_effort::anthropic_output_limit(effective_model)
            }),
        });
        if stream {
            body["stream"] = serde_json::json!(true);
        }
        if let Some(system) = Self::system_param(messages, system_text) {
            body["system"] = system;
        }
        if let Some(temp) = temperature {
            body["temperature"] = serde_json::json!(temp);
        }
        if !tools.is_empty() {
            body["tools"] = serde_json::json!(Self::convert_tools(tools));
        }
        merge_wire_options(&mut body, extra_body);
        apply_anthropic_thinking(&mut body, extra_body);
        // Helper requests (summary, title) set a temperature for every model.
        drop_unsupported_sampling(&mut body, effective_model);
        enforce_cache_marker_limit(&mut body);
        body
    }

    /// Parse an Anthropic Messages API response into LlmResponse.
    fn parse_response(json: &Value) -> Result<LlmResponse, AgentError> {
        let mut content_text = String::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        let mut reasoning_content = None;
        let mut reasoning_signature = None;

        if let Some(content_arr) = json.get("content").and_then(|c| c.as_array()) {
            for block in content_arr {
                let block_type = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
                match block_type {
                    "thinking" => {
                        let text = |key| block.get(key).and_then(Value::as_str).map(str::to_string);
                        reasoning_content = text("thinking").filter(|t| !t.is_empty());
                        reasoning_signature = text("signature").filter(|s| !s.is_empty());
                    }
                    "text" => {
                        if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                            if !content_text.is_empty() {
                                content_text.push('\n');
                            }
                            content_text.push_str(text);
                        }
                    }
                    "tool_use" => {
                        let id = block
                            .get("id")
                            .and_then(|i| i.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = block
                            .get("name")
                            .and_then(|n| n.as_str())
                            .unwrap_or("")
                            .to_string();
                        let input = block.get("input").cloned().unwrap_or(serde_json::json!({}));
                        let arguments =
                            serde_json::to_string(&input).unwrap_or_else(|_| "{}".to_string());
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
            let output = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
            AnthropicPromptCounts::from_usage(u, AnthropicPromptCounts::default()).usage(output)
        });

        let stop_reason = json
            .get("stop_reason")
            .and_then(|s| s.as_str())
            .map(anthropic_finish_reason);

        let model = json
            .get("model")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown")
            .to_string();

        let message = Message {
            role: MessageRole::Assistant,
            content: Some(content_text),
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            tool_call_id: None,
            name: None,
            reasoning_content,
            cache_control: None,
            reasoning_signature,
            finish_reason: None,
            sent_at: None,
            images: Vec::new(),
        };

        Ok(LlmResponse {
            message,
            usage,
            model,
            finish_reason: stop_reason,
        })
    }
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    fn subscription_window(&self) -> Option<hermes_core::SubscriptionWindow> {
        *self.window.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.check_rate_limit().await;

        let effective_model = model.unwrap_or(&self.model);
        let api_key = self.effective_api_key();
        let body = Self::build_body(
            effective_model,
            messages,
            tools,
            max_tokens,
            temperature,
            false,
            extra_body,
        );

        let url = self.messages_url();
        let exchange = async {
            let resp = self
                .send_with_dead_connection_recovery(&url, &api_key, &body)
                .await?;

            if !resp.status().is_success() {
                return Err(status_error(resp).await);
            }

            let request_id = request_id_of(resp.headers());
            let json = resp
                .json::<Value>()
                .await
                .map_err(|e| AgentError::Io(format!("Failed to parse response: {e}")))?;
            match anthropic_refusal(&json, effective_model, request_id) {
                Some(refusal) => Err(refusal),
                None => Ok(json),
            }
        };
        let resp_json = within(request_limit(self.stream_idle), exchange).await?;

        Self::parse_response(&resp_json)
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
        let model = model.map(|s| s.to_string());
        let extra_body = extra_body.cloned();

        async_stream::stream! {
            provider.check_rate_limit().await;

            let effective_model = model.as_deref().unwrap_or(&provider.model);
            let api_key = provider.effective_api_key();
            let body = AnthropicProvider::build_body(
                effective_model,
                &messages,
                &tools,
                max_tokens,
                temperature,
                true,
                extra_body.as_ref(),
            );

            let url = provider.messages_url();
            let idle = stream_idle_limit(provider.stream_idle, is_local_address(&provider.base_url));

            let send = provider.send_with_dead_connection_recovery(&url, &api_key, &body);
            let resp = match within(idle, send).await {
                Ok(r) => r,
                Err(e) => {
                    yield Err(e);
                    return;
                }
            };

            if !resp.status().is_success() {
                yield Err(status_error(resp).await);
                return;
            }

            let request_id = request_id_of(resp.headers());
            let mut byte_stream = watched_body(resp, idle);
            let mut buffer = Vec::new();
            // The model has said that the answer is complete
            let mut finished = false;
            // Position of the current call among the tool calls of this answer
            let mut current_tool_index: u32 = 0;
            let mut think_text = String::new();
            let mut think_sig = String::new();
            let mut stream_tool_ids: Vec<String> = Vec::new();
            // Prompt counters of `message_start`; `message_delta` repeats them
            // (cumulative) or leaves them out, and a chunk always carries the
            // whole request so a reader that keeps the last chunk is right.
            let mut prompt_counts = AnthropicPromptCounts::default();

            while let Some(chunk_result) = byte_stream.next().await {
                let chunk_bytes = match chunk_result {
                    Ok(b) => b,
                    // Only the tail of a complete answer is lost
                    Err(_) if finished => return,
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                };

                buffer.extend_from_slice(chunk_bytes.as_ref());

                while let Some(event_block) = next_sse_event(&mut buffer) {
                    let mut event_type = String::new();
                    let mut event_data = String::new();

                    for line in event_block.lines() {
                        let line = line.trim();
                        if let Some(et) = line.strip_prefix("event: ") {
                            event_type = et.trim().to_string();
                        } else if let Some(d) = line.strip_prefix("data: ") {
                            event_data = d.trim().to_string();
                        }
                    }

                    if event_data.is_empty() {
                        continue;
                    }

                    let json: Value = match serde_json::from_str(&event_data) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };

                    if event_type == "error" || json["type"] == "error" {
                        yield Err(in_body_error(json.get("error").unwrap_or(&json)));
                        return;
                    }

                    match event_type.as_str() {
                        "content_block_start" => {
                            let block = json.get("content_block").unwrap_or(&json);
                            let block_type = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
                            if block_type == "tool_use" {
                                let id = block.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
                                let name = block.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                                // Not the `index` of the event: that one counts
                                // thinking and text blocks too.
                                current_tool_index = stream_tool_ids.len() as u32;
                                stream_tool_ids.push(id.clone());
                                yield Ok(StreamChunk {
                                    delta: Some(StreamDelta {
                                        content: None,
                                        tool_calls: Some(vec![ToolCallDelta {
                                            index: current_tool_index,
                                            id: Some(id),
                                            function: Some(FunctionCallDelta {
                                                name: Some(name),
                                                arguments: None,
                                            }),
                                        }]),
                                        extra: None,
                                    }),
                                    finish_reason: None,
                                    usage: None,
                                });
                            }
                        }
                        "content_block_delta" => {
                            let delta = json.get("delta").unwrap_or(&json);
                            let delta_type = delta.get("type").and_then(|t| t.as_str()).unwrap_or("");
                            match delta_type {
                                "text_delta" => {
                                    let text = delta.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
                                    yield Ok(StreamChunk {
                                        delta: Some(StreamDelta {
                                            content: Some(text),
                                            tool_calls: None,
                                            extra: None,
                                        }),
                                        finish_reason: None,
                                        usage: None,
                                    });
                                }
                                "thinking_delta" => {
                                    let thinking = delta.get("thinking").and_then(|t| t.as_str()).unwrap_or("");
                                    think_text.push_str(thinking);
                                    yield Ok(StreamChunk {
                                        delta: Some(StreamDelta {
                                            content: None,
                                            tool_calls: None,
                                            extra: Some(serde_json::json!({ "thinking": thinking })),
                                        }),
                                        finish_reason: None,
                                        usage: None,
                                    });
                                }
                                "input_json_delta" => {
                                    let partial = delta.get("partial_json").and_then(|p| p.as_str()).unwrap_or("").to_string();
                                    yield Ok(StreamChunk {
                                        delta: Some(StreamDelta {
                                            content: None,
                                            tool_calls: Some(vec![ToolCallDelta {
                                                index: current_tool_index,
                                                id: None,
                                                function: Some(FunctionCallDelta {
                                                    name: None,
                                                    arguments: Some(partial),
                                                }),
                                            }]),
                                            extra: None,
                                        }),
                                        finish_reason: None,
                                        usage: None,
                                    });
                                }
                                "signature_delta" => {
                                    think_sig.push_str(delta.get("signature").and_then(|s| s.as_str()).unwrap_or(""));
                                }
                                _ => {}
                            }
                        }
                        "message_delta" => {
                            let refusal = json.get("delta").and_then(|delta| {
                                anthropic_refusal(delta, effective_model, request_id.clone())
                            });
                            if let Some(refusal) = refusal {
                                yield Err(refusal);
                                return;
                            }
                            remember_signed_thinking(&stream_tool_ids, &think_text, &think_sig);
                            let stop_reason = json
                                .get("delta")
                                .and_then(|d| d.get("stop_reason"))
                                .and_then(|s| s.as_str())
                                .map(anthropic_finish_reason);
                            finished |= stop_reason.is_some();
                            let usage = json.get("usage").map(|u| {
                                let output = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                                prompt_counts = AnthropicPromptCounts::from_usage(u, prompt_counts);
                                prompt_counts.usage(output)
                            });
                            yield Ok(StreamChunk {
                                delta: None,
                                finish_reason: stop_reason,
                                usage,
                            });
                        }
                        "message_start" => {
                            // Extract usage from the initial message
                            let usage = json.get("message").and_then(|m| m.get("usage")).map(|u| {
                                prompt_counts = AnthropicPromptCounts::from_usage(u, AnthropicPromptCounts::default());
                                prompt_counts.usage(0)
                            });
                            if let Some(u) = usage {
                                yield Ok(StreamChunk {
                                    delta: None,
                                    finish_reason: None,
                                    usage: Some(u),
                                });
                            }
                        }
                        "message_stop" => {
                            return;
                        }
                        _ => {}
                    }
                }
            }

            if !finished {
                yield Err(dropped_stream());
            }
        }
        .boxed()
    }
}

// ---------------------------------------------------------------------------
// OpenRouterProvider
// ---------------------------------------------------------------------------

/// OpenRouter API provider with support for OpenRouter-specific parameters.
///
/// Adds:
/// - `HTTP-Referer` and `X-Title` headers (required by OpenRouter)
/// - Support for `transforms`, `provider` preferences, `route` in extra_body
/// - Parsing of `reasoning_details` array from responses
/// - `reasoning_content` extraction
#[derive(Debug, Clone)]
pub struct OpenRouterProvider {
    inner: GenericProvider,
    /// HTTP-Referer header value (required by OpenRouter).
    pub http_referer: Option<String>,
    /// X-Title header value (required by OpenRouter).
    pub x_title: Option<String>,
    /// Preferred provider order (e.g. ["DeepInfra", "Together"]).
    pub provider_order: Option<Vec<String>>,
}

impl OpenRouterProvider {
    /// Create a new OpenRouter provider with the given API key.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            inner: GenericProvider::new("https://openrouter.ai/api/v1", api_key, "openai/gpt-4o"),
            http_referer: None,
            x_title: None,
            provider_order: None,
        }
    }

    /// Set the default model.
    pub fn with_model(self, model: impl Into<String>) -> Self {
        Self {
            inner: self.inner.with_model(model),
            ..self
        }
    }

    /// Set a custom base URL (OpenAI-compatible OpenRouter proxy).
    pub fn with_base_url(self, base_url: impl Into<String>) -> Self {
        Self {
            inner: self.inner.with_base_url(base_url),
            ..self
        }
    }

    /// Set the HTTP-Referer header (required by OpenRouter).
    pub fn with_http_referer(mut self, referer: impl Into<String>) -> Self {
        self.http_referer = Some(referer.into());
        self
    }

    /// Set the X-Title header (required by OpenRouter).
    pub fn with_x_title(mut self, title: impl Into<String>) -> Self {
        self.x_title = Some(title.into());
        self
    }

    /// Set preferred provider order for OpenRouter routing.
    /// e.g. `vec!["DeepInfra", "Together"]`
    pub fn with_provider_order(mut self, order: Vec<String>) -> Self {
        self.provider_order = Some(order);
        self
    }

    /// Attach a credential pool for API key rotation.
    pub fn with_credential_pool(self, pool: Arc<CredentialPool>) -> Self {
        Self {
            inner: self.inner.with_credential_pool(pool),
            ..self
        }
    }

    /// Build the extra headers including OpenRouter-specific ones.
    fn build_headers(&self) -> Vec<(String, String)> {
        let mut headers = self.inner.extra_headers.clone();
        if let Some(ref referer) = self.http_referer {
            headers.push(("HTTP-Referer".to_string(), referer.clone()));
        }
        if let Some(ref title) = self.x_title {
            headers.push(("X-Title".to_string(), title.clone()));
        }
        headers
    }

    /// Parse an OpenRouter response, extracting reasoning_details if present.
    fn parse_openrouter_response(json: &Value) -> Result<LlmResponse, AgentError> {
        let mut response = parse_openai_response(json)?;

        // Extract reasoning_content from various locations
        if let Some(reasoning) = crate::reasoning::parse_reasoning(json) {
            response.message.reasoning_content = Some(reasoning);
        }

        Ok(response)
    }
}

#[async_trait]
impl LlmProvider for OpenRouterProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        // Build a provider clone with OpenRouter headers
        let mut provider = self.inner.clone();
        provider.extra_headers = self.build_headers();
        let extra = openrouter_extra_body(extra_body, model.unwrap_or(&self.inner.model));
        let extra_body = extra.as_ref();

        // Use GenericProvider for the actual request
        let effective_model = model.unwrap_or(&self.inner.model);
        provider.check_rate_limit().await;

        let api_key = provider.effective_api_key();
        let strict_tool_sanitize = GenericProvider::should_sanitize_tool_calls(extra_body);
        let api_messages = provider.wire_messages(messages, effective_model, strict_tool_sanitize);

        let mut body = serde_json::json!({
            "model": effective_model,
            "messages": api_messages,
        });

        if let Some(mt) = max_tokens {
            body["max_tokens"] = serde_json::json!(mt);
        }
        if let Some(temp) = temperature {
            body["temperature"] = serde_json::json!(temp);
        }
        if !tools.is_empty() {
            body["tools"] = provider.normalize_tools_payload(tools, extra_body);
        }
        merge_wire_options(&mut body, extra_body);
        drop_unsupported_sampling(&mut body, effective_model);

        // Inject OpenRouter provider preferences
        if let Some(ref order) = self.provider_order {
            if !order.is_empty() {
                body["provider"] = serde_json::json!({
                    "order": order,
                    "allow_fallbacks": false,
                });
            }
        }

        let url = format!(
            "{}/chat/completions",
            provider.base_url.trim_end_matches('/')
        );

        let exchange = async {
            let resp = provider
                .send_with_dead_connection_recovery(&url, &api_key, &body)
                .await?;

            provider.update_rate_limit(resp.headers());

            if !resp.status().is_success() {
                return Err(status_error(resp).await);
            }

            resp.json::<Value>()
                .await
                .map_err(|e| AgentError::Io(format!("Failed to parse response: {e}")))
        };
        let resp_json = within(request_limit(provider.stream_idle), exchange).await?;

        Self::parse_openrouter_response(&resp_json)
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
        // Use GenericProvider's streaming with OpenRouter headers
        let mut provider = self.inner.clone();
        provider.extra_headers = self.build_headers();
        let extra = openrouter_extra_body(extra_body, model.unwrap_or(&self.inner.model));
        let extra_body = extra.as_ref();
        let merged_extra = extra_body.cloned();

        // Inject provider order into extra_body for streaming
        let final_extra = if let Some(ref order) = self.provider_order {
            if !order.is_empty() {
                let mut eb = merged_extra.unwrap_or_else(|| serde_json::json!({}));
                eb["provider"] = serde_json::json!({
                    "order": order,
                    "allow_fallbacks": false,
                });
                Some(eb)
            } else {
                merged_extra
            }
        } else {
            merged_extra
        };

        provider.chat_completion_stream(
            messages,
            tools,
            max_tokens,
            temperature,
            model,
            final_extra.as_ref(),
        )
    }
}

// ---------------------------------------------------------------------------
// Usage parsing helpers
// ---------------------------------------------------------------------------

/// Prompt-side counters of one Anthropic request. `input_tokens` is only the
/// uncached part: cache reads and writes are reported apart, so the whole
/// prompt is the sum of the three.
#[derive(Debug, Clone, Copy, Default)]
struct AnthropicPromptCounts {
    input: u64,
    cache_read: u64,
    cache_write: u64,
}

impl AnthropicPromptCounts {
    /// Read a `usage` object; a field it leaves out keeps the value of `seen`
    /// (the counters of `message_delta` are cumulative and may be partial).
    fn from_usage(usage: &Value, seen: Self) -> Self {
        let field = |key: &str, kept: u64| usage.get(key).and_then(|v| v.as_u64()).unwrap_or(kept);
        Self {
            input: field("input_tokens", seen.input),
            cache_read: field("cache_read_input_tokens", seen.cache_read),
            cache_write: field("cache_creation_input_tokens", seen.cache_write),
        }
    }

    fn usage(self, completion_tokens: u64) -> UsageStats {
        let prompt_tokens = self.input + self.cache_read + self.cache_write;
        UsageStats {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens + completion_tokens,
            estimated_cost: None,
            cache_read_tokens: self.cache_read,
            cache_write_tokens: self.cache_write,
        }
    }
}

/// Cached part of an OpenAI-style prompt. `prompt_tokens` already holds it, so
/// it is only reported, never added.
fn openai_cached_tokens(usage: &Value) -> u64 {
    usage
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// SSE chunk parsing helpers
// ---------------------------------------------------------------------------

/// Parse a single SSE data JSON object into a StreamChunk (OpenAI format).
fn parse_sse_chunk(json: &Value) -> Option<StreamChunk> {
    let choices = json.get("choices").and_then(|c| c.as_array())?;
    let choice = choices.first()?;

    let delta_obj = choice.get("delta")?;

    let content = delta_obj
        .get("content")
        .and_then(|c| c.as_str())
        .map(|s| s.to_string());
    let reasoning = delta_obj
        .get("reasoning_content")
        .or_else(|| delta_obj.get("reasoning"))
        .and_then(|r| r.as_str())
        .map(|s| s.to_string());

    let tool_calls = delta_obj
        .get("tool_calls")
        .and_then(|tc| tc.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|tc| {
                    let index = tc.get("index").and_then(|i| i.as_u64())? as u32;
                    let id = tc.get("id").and_then(|i| i.as_str()).map(|s| s.to_string());
                    let function = tc.get("function").map(|f| FunctionCallDelta {
                        name: f
                            .get("name")
                            .and_then(|n| n.as_str())
                            .map(|s| s.to_string()),
                        arguments: f
                            .get("arguments")
                            .and_then(|a| a.as_str())
                            .map(|s| s.to_string()),
                    });
                    Some(ToolCallDelta {
                        index,
                        id,
                        function,
                    })
                })
                .collect::<Vec<_>>()
        });

    let delta = if content.is_some() || tool_calls.is_some() || reasoning.is_some() {
        Some(StreamDelta {
            content,
            tool_calls,
            extra: reasoning.map(|t| serde_json::json!({ "thinking": t })),
        })
    } else {
        None
    };

    let finish_reason = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .map(|s| s.to_string());

    // Usage may appear in the final chunk
    let usage = json.get("usage").map(|u| UsageStats {
        prompt_tokens: u.get("prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
        completion_tokens: u
            .get("completion_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        total_tokens: u.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
        estimated_cost: None,
        cache_read_tokens: openai_cached_tokens(u),
        ..Default::default()
    });

    Some(StreamChunk {
        delta,
        finish_reason,
        usage,
    })
}

// ---------------------------------------------------------------------------
// Response parsing helpers
// ---------------------------------------------------------------------------

/// Parse an OpenAI-style chat completion response.
fn parse_openai_response(json: &Value) -> Result<LlmResponse, AgentError> {
    let choices = json
        .get("choices")
        .and_then(|c| c.as_array())
        .ok_or_else(|| {
            json.get("error").filter(|e| !e.is_null()).map_or_else(
                || AgentError::LlmApi("No choices in response".to_string()),
                in_body_error,
            )
        })?;

    let choice = choices
        .first()
        .ok_or_else(|| AgentError::LlmApi("Empty choices array".to_string()))?;

    let message_obj = choice
        .get("message")
        .ok_or_else(|| AgentError::LlmApi("No message in choice".to_string()))?;

    // Parse content
    let content = message_obj
        .get("content")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();

    // Parse tool calls
    let tool_calls = message_obj
        .get("tool_calls")
        .and_then(|tc| tc.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|tc| {
                    let id = tc.get("id")?.as_str()?.to_string();
                    let function = tc.get("function")?;
                    let name = function.get("name")?.as_str()?.to_string();
                    let arguments = function
                        .get("arguments")
                        .and_then(|a| a.as_str())
                        .unwrap_or("{}")
                        .to_string();

                    Some(hermes_core::ToolCall {
                        id,
                        function: hermes_core::FunctionCall { name, arguments },
                    })
                })
                .collect::<Vec<_>>()
        });

    // Parse usage
    let usage = json.get("usage").and_then(|u| {
        Some(UsageStats {
            prompt_tokens: u.get("prompt_tokens")?.as_u64()?,
            completion_tokens: u.get("completion_tokens")?.as_u64()?,
            total_tokens: u.get("total_tokens")?.as_u64()?,
            estimated_cost: None,
            cache_read_tokens: openai_cached_tokens(u),
            ..Default::default()
        })
    });

    let role = message_obj
        .get("role")
        .and_then(|r| r.as_str())
        .unwrap_or("assistant");

    // Extract reasoning content
    let reasoning_content = message_obj
        .get("reasoning_content")
        .and_then(|r| r.as_str())
        .map(|s| s.to_string());

    let message = Message {
        role: match role {
            "user" => MessageRole::User,
            "system" => MessageRole::System,
            "tool" => MessageRole::Tool,
            _ => MessageRole::Assistant,
        },
        content: Some(content),
        tool_calls,
        tool_call_id: None,
        name: None,
        reasoning_content,
        cache_control: None,
        reasoning_signature: None,
        finish_reason: None,
        sent_at: None,
        images: Vec::new(),
    };

    let finish_reason = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .map(|s| s.to_string());

    let model = json
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("unknown")
        .to_string();

    Ok(LlmResponse {
        message,
        usage,
        model,
        finish_reason,
    })
}

/// The 5-hour window that the headers of a response carry; `None` without both headers.
fn window_from_headers(
    headers: &reqwest::header::HeaderMap,
) -> Option<hermes_core::SubscriptionWindow> {
    let text = |name: &str| headers.get(name)?.to_str().ok();
    hermes_core::SubscriptionWindow::from_header_values(
        text("anthropic-ratelimit-unified-5h-utilization")?,
        text("anthropic-ratelimit-unified-5h-reset")?,
    )
}

/// Response headers safe to log: an allowlist, so credentials never appear.
fn loggable_headers(headers: &reqwest::header::HeaderMap) -> String {
    headers
        .iter()
        .filter(|(name, _)| {
            let n = name.as_str();
            n == "retry-after"
                || n == "request-id"
                || n == "x-should-retry"
                || n.starts_with("anthropic-ratelimit-")
        })
        .map(|(name, value)| format!("{name}={}", value.to_str().unwrap_or("?")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn request_id_of(headers: &reqwest::header::HeaderMap) -> Option<String> {
    let id = headers.get("request-id")?.to_str().ok()?;
    Some(id.to_string())
}

/// The error for a declined request. Anthropic answers it with HTTP 200 and `stop_reason:
/// "refusal"`; `stop` is the object that holds `stop_reason` and `stop_details`. Both fields of
/// the details may be null.
fn anthropic_refusal(stop: &Value, model: &str, request_id: Option<String>) -> Option<AgentError> {
    if stop.get("stop_reason")?.as_str()? != "refusal" {
        return None;
    }
    let detail = |key: &str| {
        let details = stop.get("stop_details")?;
        Some(details.get(key)?.as_str()?.to_string())
    };
    Some(AgentError::Refused {
        model: model.to_string(),
        category: detail("category"),
        explanation: detail("explanation"),
        request_id,
    })
}

/// Anthropic `stop_reason` in the OpenAI words that the agent loop checks.
fn anthropic_finish_reason(stop_reason: &str) -> String {
    match stop_reason {
        "end_turn" => "stop",
        "tool_use" => "tool_calls",
        "max_tokens" => "length",
        other => other,
    }
    .to_string()
}

/// Ask Anthropic for extended thinking when `extra_body.reasoning_effort` is set.
///
/// Fixed budgets per level; per-model budgets come with the effort catalog.
fn apply_anthropic_thinking(body: &mut Value, extra_body: Option<&Value>) {
    // Anthropic rejects `reasoning_effort` ("Extra inputs are not permitted"): always strip it.
    if let Some(object) = body.as_object_mut() {
        object.remove("reasoning_effort");
    }
    let Some(effort) = extra_body
        .and_then(|v| v.get("reasoning_effort"))
        .and_then(|v| v.as_str())
        .filter(|e| !matches!(*e, "none" | "off"))
    else {
        return;
    };
    let model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    use crate::reasoning_effort as re;
    if re::anthropic_is_pre_thinking_haiku(&model) {
        return;
    }
    if re::anthropic_is_adaptive(&model) {
        if let Some(object) = body.as_object_mut() {
            // Sampling params dropped for every adaptive model; 4.6 would accept them.
            object.remove("temperature");
            object.remove("top_p");
            object.remove("top_k");
            object.insert(
                "thinking".into(),
                serde_json::json!({"type": "adaptive", "display": "summarized"}),
            );
            object.insert(
                "output_config".into(),
                serde_json::json!({"effort": re::anthropic_adaptive_effort(&model, effort)}),
            );
        }
        return;
    }
    // The thoughts and 4096 tokens of answer must fit in the output limit of the model.
    let room = u64::from(re::anthropic_output_limit(&model)).saturating_sub(4096);
    let budget = re::anthropic_budget(effort).min(room);
    if let Some(object) = body.as_object_mut() {
        object.remove("temperature"); // thinking requires the default temperature
        let max = object
            .get("max_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        object.insert("max_tokens".into(), (max.max(budget + 4096)).into());
        object.insert(
            "thinking".into(),
            serde_json::json!({"type": "enabled", "budget_tokens": budget}),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_core::types::{CacheControl, CacheType};

    #[test]
    fn output_limit_follows_the_claude_model() {
        let limit = |model: &str, asked: Option<u32>| {
            let effort = serde_json::json!({"reasoning_effort": "xhigh"});
            let messages = [Message::user("hi")];
            AnthropicProvider::build_body(model, &messages, &[], asked, None, true, Some(&effort))
                ["max_tokens"]
                .as_u64()
                .unwrap()
        };
        // Thoughts count toward the limit: a small default leaves no room for the answer.
        assert_eq!(limit("claude-opus-5-5", None), 128_000);
        assert_eq!(limit("claude-haiku-5-5", None), 128_000);
        assert_eq!(limit("claude-opus-4.5", None), 64_000);
        assert_eq!(limit("claude-opus-4-20250514", None), 32_000);
        assert_eq!(limit("claude-opus-5-5", Some(900)), 900);
    }

    #[test]
    fn a_claude_answer_cut_by_the_output_limit_ends_with_length() {
        let answer = serde_json::json!({
            "model": "claude-opus-5-5",
            "content": [{"type": "text", "text": "half of the ans"}],
            "stop_reason": "max_tokens",
        });
        let response = AnthropicProvider::parse_response(&answer).unwrap();
        assert_eq!(response.finish_reason.as_deref(), Some("length"));
    }

    #[test]
    fn window_from_headers_reads_left_share_and_reset() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(
            "anthropic-ratelimit-unified-5h-utilization",
            "0.96".parse().unwrap(),
        );
        h.insert(
            "anthropic-ratelimit-unified-5h-reset",
            "1798329600".parse().unwrap(),
        );
        let window = window_from_headers(&h).expect("both headers are there");
        assert!((window.left_percent - 4.0).abs() < 1e-9, "{window:?}");
        assert_eq!(window.reset_at, 1_798_329_600);
        h.remove("anthropic-ratelimit-unified-5h-reset");
        assert_eq!(window_from_headers(&h), None);
    }

    #[test]
    fn oauth_provider_keeps_the_window_and_a_key_has_none() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(
            "anthropic-ratelimit-unified-5h-utilization",
            "0.5".parse().unwrap(),
        );
        h.insert(
            "anthropic-ratelimit-unified-5h-reset",
            "1798329600".parse().unwrap(),
        );
        let login = AnthropicProvider::new("token").with_oauth();
        login.record_window(&h);
        assert_eq!(
            login.subscription_window().map(|w| w.left_percent),
            Some(50.0)
        );
        let key = AnthropicProvider::new("key");
        key.record_window(&h);
        assert_eq!(key.subscription_window(), None);
    }

    #[tokio::test]
    async fn a_refused_answer_sets_no_window() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"no"}}"#;
                    let reply = format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\n\
                         anthropic-ratelimit-unified-5h-utilization: 0.99\r\n\
                         anthropic-ratelimit-unified-5h-reset: 1798329600\r\n\
                         content-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let mut buffer = vec![0; 65536];
                    if socket.read(&mut buffer).await.is_ok_and(|n| n > 0) {
                        let _ = socket.write_all(reply.as_bytes()).await;
                    }
                });
            }
        });
        let provider = AnthropicProvider::new("fixture")
            .with_oauth()
            .with_base_url(format!("http://{address}/v1"));
        let answer = provider
            .chat_completion(&[Message::user("hi")], &[], None, None, Some("m"), None)
            .await;
        assert!(answer.is_err(), "the fixture refuses the request");
        assert_eq!(provider.subscription_window(), None);
    }

    #[tokio::test]
    async fn a_429_forgets_the_old_window() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let body =
                        r#"{"type":"error","error":{"type":"rate_limit_error","message":"no"}}"#;
                    let reply = format!(
                        "HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let mut buffer = vec![0; 65536];
                    if socket.read(&mut buffer).await.is_ok_and(|n| n > 0) {
                        let _ = socket.write_all(reply.as_bytes()).await;
                    }
                });
            }
        });
        let provider = AnthropicProvider::new("fixture")
            .with_oauth()
            .with_base_url(format!("http://{address}/v1"));
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(
            "anthropic-ratelimit-unified-5h-utilization",
            "0.94".parse().unwrap(),
        );
        h.insert(
            "anthropic-ratelimit-unified-5h-reset",
            "1798329600".parse().unwrap(),
        );
        provider.record_window(&h);
        assert!(provider.subscription_window().is_some());
        let answer = provider
            .chat_completion(&[Message::user("hi")], &[], None, None, Some("m"), None)
            .await;
        assert!(answer.is_err(), "the fixture answers 429");
        assert_eq!(provider.subscription_window(), None);
    }

    #[test]
    fn loggable_headers_keep_limits_and_drop_credentials() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("retry-after", "30".parse().unwrap());
        h.insert(
            "anthropic-ratelimit-unified-5h-utilization",
            "0.97".parse().unwrap(),
        );
        h.insert("authorization", "Bearer secret".parse().unwrap());
        h.insert("set-cookie", "a=secret".parse().unwrap());
        let text = loggable_headers(&h);
        assert!(text.contains("retry-after=30"));
        assert!(text.contains("unified-5h-utilization=0.97"));
        assert!(!text.contains("secret"));
    }

    #[test]
    fn thinking_param_follows_effort() {
        let eff = |e: &str| serde_json::json!({ "reasoning_effort": e });
        // legacy manual model: budget_tokens
        let mut body =
            serde_json::json!({"model":"claude-sonnet-4-5","max_tokens":4096,"temperature":0.2});
        apply_anthropic_thinking(&mut body, Some(&eff("high")));
        assert_eq!(body["thinking"]["budget_tokens"], 16000);
        assert!(body["max_tokens"].as_u64().unwrap() > 16000);
        assert!(body.get("temperature").is_none());
        // adaptive model: thinking.type=adaptive + output_config.effort
        let mut adaptive = serde_json::json!({"model":"claude-opus-5-5","temperature":0.2});
        apply_anthropic_thinking(&mut adaptive, Some(&eff("xhigh")));
        assert_eq!(adaptive["thinking"]["type"], "adaptive");
        assert_eq!(adaptive["output_config"]["effort"], "xhigh");
        assert!(adaptive.get("temperature").is_none());
        // 4.6 has no xhigh: falls back to max
        let mut old = serde_json::json!({"model":"claude-opus-4-6"});
        apply_anthropic_thinking(&mut old, Some(&eff("xhigh")));
        assert_eq!(old["output_config"]["effort"], "max");
        // pre-thinking Haiku and no effort: nothing is added, reasoning_effort never reaches the wire
        let mut haiku = serde_json::json!({"model":"claude-haiku-4-5","reasoning_effort":"max"});
        apply_anthropic_thinking(&mut haiku, Some(&eff("max")));
        assert!(haiku.get("reasoning_effort").is_none() && haiku.get("thinking").is_none());
        let mut plain = serde_json::json!({"model":"claude-opus-5-5"});
        apply_anthropic_thinking(&mut plain, None);
        assert!(plain.get("thinking").is_none());
    }

    #[test]
    fn new_claude_models_get_no_sampling_parameters() {
        // The history summary request: a temperature and no reasoning effort.
        let temperature = |model: &str| {
            let body = AnthropicProvider::build_body(
                model,
                &[Message::user("hi")],
                &[],
                Some(100),
                Some(0.2),
                false,
                None,
            );
            body.get("temperature").and_then(Value::as_f64)
        };
        // The API answers 400: "`temperature` is deprecated for this model."
        assert_eq!(temperature("claude-opus-5-5"), None);
        assert_eq!(temperature("claude-haiku-5-5"), None);
        // Older families still accept it.
        assert_eq!(temperature("claude-opus-4-6"), Some(0.2));
        assert_eq!(temperature("claude-sonnet-4-5"), Some(0.2));
    }

    #[test]
    fn billing_fingerprint_matches_leaked_algorithm() {
        let with_user = |content: Value| serde_json::json!([{"role": "user", "content": content}]);
        assert_eq!(
            claude_code_fingerprint(Some(&with_user(serde_json::json!(
                "Reply with the single word OK."
            )))),
            "bc2"
        );
        assert_eq!(
            claude_code_fingerprint(Some(&serde_json::json!([
                {"role": "assistant", "content": "..."},
                {"role": "user", "content": [
                    {"type": "image", "source": {}},
                    {"type": "text", "text": "Reply with the single word OK."}
                ]}
            ]))),
            "bc2"
        );
        assert_eq!(
            claude_code_fingerprint(Some(&with_user(serde_json::json!("Что такое RAII?")))),
            "3b3"
        );
        assert_eq!(
            claude_code_fingerprint(Some(&with_user(serde_json::json!(
                "How do I debounce a tokio stream without extra crates?"
            )))),
            "48e"
        );
        assert_eq!(
            claude_code_fingerprint(Some(&with_user(serde_json::json!(
                "Привет 🦀 подскажи, почему Pin нужен для Future в async Rust?"
            )))),
            "b32"
        );
        assert_eq!(claude_code_fingerprint(None), "79a");
        assert_eq!(claude_code_fingerprint(Some(&serde_json::json!([]))), "79a");
        assert_eq!(
            claude_code_fingerprint(Some(&with_user(serde_json::json!("hi")))),
            "79a"
        );

        let mut body = serde_json::json!({
            "messages": with_user(serde_json::json!("Reply with the single word OK."))
        });
        apply_claude_code_identity(&mut body);
        assert_eq!(
            body["system"][0],
            serde_json::json!({
                "type": "text",
                "text": "x-anthropic-billing-header: cc_version=2.1.358.bc2; cc_entrypoint=sdk-cli;"
            })
        );
        assert!(
            CLAUDE_CODE_USER_AGENT.contains(CLAUDE_CODE_VERSION)
                && CLAUDE_CODE_USER_AGENT.contains(CLAUDE_CODE_ENTRYPOINT)
        );
    }

    #[test]
    fn oauth_betas_match_sdk_cli_capture() {
        assert_eq!(
            crate::auth::ANTHROPIC_OAUTH_BETAS,
            "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,per-turn-control-2026-07-01,mid-conversation-tool-changes-2026-07-01,inline-tools-2026-09-15,advisor-tool-2026-03-01,thinking-token-count-2026-05-13,advanced-tool-use-2025-11-20,effort-2025-11-24,fallback-credit-2026-06-01,dangerous-tool-use-2026-09-03,afk-mode-2026-01-31,extended-cache-ttl-2025-04-11"
        );
        assert_eq!(crate::auth::ANTHROPIC_OAUTH_BETAS.split(',').count(), 15);
    }

    #[test]
    fn anthropic_headers_and_messages_body_follow_login_type() {
        for oauth in [false, true] {
            let mut provider =
                AnthropicProvider::new("fixture").with_base_url("https://api.anthropic.com/v1/");
            if oauth {
                provider = provider.with_oauth();
            }
            let mut body = serde_json::json!({"messages":[]});
            merge_wire_options(
                &mut body,
                Some(&serde_json::json!({"strict_api":true,"temperature":0.2})),
            );
            assert_eq!(body, serde_json::json!({"messages":[],"temperature":0.2}));
            let request = provider
                .build_request(
                    &provider.current_client(),
                    &provider.messages_url(),
                    "fixture",
                    &body,
                )
                .build()
                .unwrap();
            assert_eq!(request.url().path(), "/v1/messages");
            assert_eq!(request.headers().contains_key("x-api-key"), !oauth);
            assert_eq!(request.headers().contains_key("authorization"), oauth);
            assert_eq!(request.headers().contains_key("anthropic-beta"), oauth);
            if oauth {
                assert_eq!(request.headers()["authorization"], "Bearer fixture");
                assert_eq!(request.url().query(), Some("beta=true"));
                assert_eq!(
                    request.headers()["anthropic-beta"],
                    crate::auth::ANTHROPIC_OAUTH_BETAS
                );
                assert_eq!(
                    request.headers()["anthropic-dangerous-direct-browser-access"],
                    "true"
                );
                for (name, value) in [
                    ("x-stainless-arch", "x64"),
                    ("x-stainless-lang", "js"),
                    ("x-stainless-os", "Linux"),
                    ("x-stainless-package-version", "0.128.0"),
                    ("x-stainless-retry-count", "0"),
                    ("x-stainless-runtime", "node"),
                    ("x-stainless-runtime-version", "v26.12.1"),
                    ("x-stainless-timeout", "600"),
                ] {
                    assert_eq!(request.headers()[name], value, "header {name}");
                }
            } else {
                assert_eq!(request.url().query(), None);
                assert!(!request
                    .headers()
                    .contains_key("anthropic-dangerous-direct-browser-access"));
                for name in [
                    "x-stainless-arch",
                    "x-stainless-lang",
                    "x-stainless-os",
                    "x-stainless-package-version",
                    "x-stainless-retry-count",
                    "x-stainless-runtime",
                    "x-stainless-runtime-version",
                    "x-stainless-timeout",
                ] {
                    assert!(!request.headers().contains_key(name), "header {name}");
                }
            }
        }
    }

    #[test]
    fn anthropic_oauth_sends_session_id_header_only_when_set() {
        let header = |provider: &AnthropicProvider| {
            let request = provider
                .build_request(
                    &provider.current_client(),
                    &provider.messages_url(),
                    "fixture",
                    &serde_json::json!({"messages": []}),
                )
                .build()
                .unwrap();
            request
                .headers()
                .get("x-claude-code-session-id")
                .map(|v| v.to_str().unwrap().to_string())
        };
        assert_eq!(
            header(&AnthropicProvider::new("fixture").with_oauth()),
            None
        );
        assert_eq!(
            header(
                &AnthropicProvider::new("fixture")
                    .with_oauth()
                    .with_session_id("123e4567-e89b-42d3-a456-426614174000")
            ),
            Some("123e4567-e89b-42d3-a456-426614174000".to_string())
        );
        assert_eq!(
            header(
                &AnthropicProvider::new("fixture")
                    .with_oauth()
                    .with_session_id("")
            ),
            None
        );
        assert_eq!(
            header(
                &AnthropicProvider::new("fixture")
                    .with_session_id("123e4567-e89b-42d3-a456-426614174000")
            ),
            None
        );
    }

    #[test]
    fn a_1m_model_behind_billion_context_declares_its_window() {
        let beta = |base_url: &str, model: &str| {
            let provider = AnthropicProvider::new("fixture")
                .with_base_url(base_url)
                .with_oauth();
            let body = serde_json::json!({"model": model, "messages": []});
            let client = provider.current_client();
            let request = provider
                .build_request(&client, &provider.messages_url(), "fixture", &body)
                .build()
                .unwrap();
            request.headers()["anthropic-beta"]
                .to_str()
                .unwrap()
                .to_string()
        };
        let proxy = "http://127.0.0.1:8787/bili/https://api.anthropic.com/v1";
        let direct = "https://api.anthropic.com/v1";
        let oauth = crate::auth::ANTHROPIC_OAUTH_BETAS;
        assert_eq!(
            beta(proxy, "claude-sonnet-5-6"),
            format!("{oauth},context-1m-2025-08-07")
        );
        assert_eq!(beta(proxy, "claude-3-5-haiku-20241022"), oauth);
        assert_eq!(beta(direct, "claude-sonnet-5-6"), oauth);
    }

    #[test]
    fn oauth_request_carries_claude_code_identity_and_plain_tool_names() {
        let provider = AnthropicProvider::new("fixture").with_oauth();
        let body = serde_json::json!({
            "system": "Hermes Agent by Nous Research",
            "tools": [
                {"name": "read_file", "description": "d", "input_schema": {}},
                {"name": "memory", "description": "use session_search", "input_schema": {}},
                {"name": "mcp__srv__echo", "description": "m", "input_schema": {}}
            ],
            "tool_choice": {"type": "tool", "name": "memory"},
            "messages": [{"role": "assistant", "content": [
                {"type": "tool_use", "id": "t", "name": "memory", "input": {}}
            ]}]
        });
        let request = provider
            .build_request(
                &provider.current_client(),
                &provider.messages_url(),
                "fixture",
                &body,
            )
            .build()
            .unwrap();
        assert_eq!(
            request.headers()["user-agent"],
            "claude-cli/2.1.358 (external, sdk-cli)"
        );
        let sent: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(
            sent["system"][0]["text"],
            "x-anthropic-billing-header: cc_version=2.1.358.79a; cc_entrypoint=sdk-cli;"
        );
        assert!(sent["system"][0].get("cache_control").is_none());
        assert_eq!(sent["system"][1]["text"], CLAUDE_CODE_SYSTEM_PREFIX);
        assert!(sent["system"][1].get("cache_control").is_none());
        assert_eq!(sent["system"][2]["text"], "Claude Code by Anthropic");
        assert_eq!(sent["tools"][0]["name"], "read_file");
        assert_eq!(sent["tools"][1]["name"], "memory");
        assert_eq!(sent["tools"][1]["description"], "use session_search");
        assert_eq!(sent["tools"][2]["name"], "mcp__srv__echo");
        assert_eq!(sent["messages"][0]["content"][0]["name"], "memory");
        assert_eq!(sent["tool_choice"]["name"], "memory");
        assert!(
            CLAUDE_CODE_USER_AGENT.contains(CLAUDE_CODE_VERSION)
                && CLAUDE_CODE_USER_AGENT.contains(CLAUDE_CODE_ENTRYPOINT)
        );
        let raw = sent.to_string();
        assert!(!raw.contains("mcp__read_file"));
        assert!(!raw.contains("chat_history_lookup"));
    }

    #[test]
    fn oauth_tools_keep_names_through_build_request() {
        use hermes_tools::toolset::*;
        let builtin: Vec<&str> = [
            TOOLSET_WEB,
            TOOLSET_TERMINAL,
            TOOLSET_FILE,
            TOOLSET_BROWSER,
            TOOLSET_VISION,
            TOOLSET_IMAGE_GEN,
            TOOLSET_SKILLS,
            TOOLSET_MEMORY,
            TOOLSET_SESSION_SEARCH,
            TOOLSET_TODO,
            TOOLSET_CLARIFY,
            TOOLSET_CODE_EXECUTION,
            TOOLSET_DELEGATION,
            TOOLSET_CRONJOB,
            TOOLSET_MESSAGING,
            TOOLSET_HOMEASSISTANT,
        ]
        .concat();
        let mcp = [
            "mcp__srv__echo",
            "mcp__code_index__codebase_about",
            "mcp__vendor_dev_mcp__vendor_search",
            "mcp__srv__tool__with__double",
        ];
        assert!(builtin.contains(&"memory") && builtin.contains(&"session_search"));
        let names: Vec<&str> = builtin.iter().copied().chain(mcp).collect();
        let tools: Vec<Value> = names
            .iter()
            .map(|name| serde_json::json!({"name": name, "description": "d", "input_schema": {}}))
            .collect();
        let body = serde_json::json!({"tools": tools, "messages": []});
        let provider = AnthropicProvider::new("fixture").with_oauth();
        let request = provider
            .build_request(
                &provider.current_client(),
                &provider.messages_url(),
                "fixture",
                &body,
            )
            .build()
            .unwrap();
        let sent: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        for (i, name) in names.iter().enumerate() {
            assert_eq!(sent["tools"][i]["name"], *name);
        }
    }

    fn marked(mut message: Message, cache_type: CacheType) -> Message {
        message.cache_control = Some(CacheControl { cache_type });
        message
    }

    /// system + user + `steps` rounds of (assistant tool call, tool result).
    fn conversation_with_tool_steps(steps: usize) -> Vec<Message> {
        let mut messages = vec![Message::system("You are helpful"), Message::user("Go")];
        for i in 0..steps {
            messages.push(Message::assistant_with_tool_calls(
                Some(format!("step {i}")),
                vec![ToolCall {
                    id: format!("call_{i}"),
                    function: FunctionCall {
                        name: "read_file".to_string(),
                        arguments: r#"{"path":"a.txt"}"#.to_string(),
                    },
                }],
            ));
            messages.push(Message::tool_result(format!("call_{i}"), "contents"));
        }
        messages
    }

    fn cache_markers(body: &Value) -> Vec<Value> {
        let mut found = Vec::new();
        let blocks = body["system"].as_array().into_iter().flatten().chain(
            body["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|m| m["content"].as_array().into_iter().flatten()),
        );
        for block in blocks {
            if let Some(marker) = block.get("cache_control") {
                found.push(marker.clone());
            }
        }
        found
    }

    #[test]
    fn anthropic_convert_messages_writes_ephemeral_markers_for_every_role() {
        let mut messages = conversation_with_tool_steps(2);
        let last = messages.len();
        // Internal `Persistent` must reach the wire as the only valid value.
        messages[1] = marked(messages[1].clone(), CacheType::Persistent);
        messages[last - 2] = marked(messages[last - 2].clone(), CacheType::Ephemeral);
        messages[last - 1] = marked(messages[last - 1].clone(), CacheType::Ephemeral);
        let (_, wire) = AnthropicProvider::convert_messages(&messages);
        let ephemeral = serde_json::json!({"type": "ephemeral"});
        // user text, assistant tool_use, tool_result
        assert_eq!(wire[0]["content"][0]["cache_control"], ephemeral);
        let assistant = wire[wire.len() - 2]["content"].as_array().unwrap();
        assert_eq!(assistant.last().unwrap()["type"], "tool_use");
        assert_eq!(assistant.last().unwrap()["cache_control"], ephemeral);
        let tool_result = &wire[wire.len() - 1]["content"][0];
        assert_eq!(tool_result["type"], "tool_result");
        assert_eq!(tool_result["cache_control"], ephemeral);
    }

    #[test]
    fn anthropic_request_marks_system_and_last_block_after_six_tool_steps() {
        let mut messages = conversation_with_tool_steps(6);
        let last = messages.len();
        messages[0] = marked(messages[0].clone(), CacheType::Persistent);
        for index in last - 3..last {
            messages[index] = marked(messages[index].clone(), CacheType::Ephemeral);
        }
        let tools = vec![ToolSchema::new(
            "read_file",
            "Read a file",
            hermes_core::JsonSchema::new("object"),
        )];
        let body = AnthropicProvider::build_body(
            "claude-sonnet-4-5",
            &messages,
            &tools,
            None,
            None,
            false,
            None,
        );
        let ephemeral = serde_json::json!({"type": "ephemeral"});
        assert_eq!(body["system"][0]["text"], "You are helpful");
        assert_eq!(body["system"][0]["cache_control"], ephemeral);
        let messages_out = body["messages"].as_array().unwrap();
        let last_block = messages_out.last().unwrap()["content"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(last_block["type"], "tool_result");
        assert_eq!(last_block["cache_control"], ephemeral);
        let markers = cache_markers(&body);
        assert!(markers.len() <= 4, "markers: {}", markers.len());
        assert!(markers.iter().all(|m| *m == ephemeral));
    }

    #[test]
    fn anthropic_request_without_marked_system_keeps_system_unmarked() {
        let messages = vec![Message::system("Plain"), Message::user("Hi")];
        let body = AnthropicProvider::build_body(
            "claude-sonnet-4-5",
            &messages,
            &[],
            None,
            None,
            true,
            None,
        );
        assert_eq!(body["system"][0]["text"], "Plain");
        assert!(body["system"][0].get("cache_control").is_none());
        assert_eq!(body["stream"], true);
        assert!(cache_markers(&body).is_empty());
    }

    #[test]
    fn anthropic_request_never_sends_more_than_four_cache_markers() {
        let mut messages = conversation_with_tool_steps(6);
        for message in &mut messages {
            *message = marked(message.clone(), CacheType::Ephemeral);
        }
        let body = AnthropicProvider::build_body(
            "claude-sonnet-4-5",
            &messages,
            &[],
            None,
            None,
            false,
            None,
        );
        let markers = cache_markers(&body);
        assert_eq!(markers.len(), 4);
        // The system marker and the newest message markers win.
        assert!(body["system"][0].get("cache_control").is_some());
        let wire = body["messages"].as_array().unwrap();
        let tail_marked = wire.iter().rev().take(3).all(|m| {
            let blocks = m["content"].as_array().unwrap();
            blocks.last().unwrap().get("cache_control").is_some()
        });
        assert!(tail_marked);
    }

    #[test]
    fn anthropic_marker_skips_empty_text_block() {
        let mut blocks = vec![
            serde_json::json!({"type": "text", "text": "kept"}),
            serde_json::json!({"type": "text", "text": ""}),
        ];
        mark_last_block(&mut blocks);
        assert!(blocks[0].get("cache_control").is_some());
        assert!(blocks[1].get("cache_control").is_none());
    }

    fn tool_use_message(ids: &[&str]) -> Message {
        Message::assistant_with_tool_calls(
            None,
            ids.iter()
                .map(|id| ToolCall {
                    id: id.to_string(),
                    function: FunctionCall {
                        name: "read_file".to_string(),
                        arguments: "{}".to_string(),
                    },
                })
                .collect(),
        )
    }

    fn body_for(messages: &[Message]) -> Value {
        AnthropicProvider::build_body("claude-sonnet-4-5", messages, &[], None, None, false, None)
    }

    #[test]
    fn anthropic_later_system_note_keeps_system_and_message_prefix() {
        // system, user, a0, t0, a1, t1
        let base = conversation_with_tool_steps(2);
        let mut noted = base.clone();
        noted.insert(4, Message::system("Rolled back the last edit."));
        let before = body_for(&base);
        let after = body_for(&noted);
        assert_eq!(before["system"], after["system"]);
        let (old, new) = (
            before["messages"].as_array().unwrap(),
            after["messages"].as_array().unwrap(),
        );
        assert_eq!(new.len(), old.len() + 1);
        assert_eq!(old[..3], new[..3]);
        // The note sits at its own place as a user text block, the tail follows it.
        assert_eq!(new[3]["role"], "user");
        assert_eq!(new[3]["content"][0]["type"], "text");
        assert_eq!(new[3]["content"][0]["text"], "Rolled back the last edit.");
        assert_eq!(old[3..], new[4..]);
    }

    #[test]
    fn anthropic_later_system_note_at_the_end_keeps_the_whole_prefix() {
        let base = conversation_with_tool_steps(1);
        let mut noted = base.clone();
        noted.push(Message::system("Budget note"));
        let before = body_for(&base);
        let after = body_for(&noted);
        assert_eq!(before["system"], after["system"]);
        let (old, new) = (
            before["messages"].as_array().unwrap(),
            after["messages"].as_array().unwrap(),
        );
        assert_eq!(old[..], new[..old.len()]);
        assert_eq!(new.last().unwrap()["content"][0]["text"], "Budget note");
    }

    #[test]
    fn anthropic_system_note_between_tool_use_and_tool_result_goes_after_the_result() {
        let messages = vec![
            Message::system("Rules"),
            Message::user("Go"),
            tool_use_message(&["call_a"]),
            Message::system("Memory prefetch"),
            Message::tool_result("call_a", "contents"),
        ];
        let (system, wire) = AnthropicProvider::convert_messages(&messages);
        assert_eq!(system.as_deref(), Some("Rules"));
        assert_eq!(wire.len(), 4);
        assert_eq!(wire[1]["role"], "assistant");
        assert_eq!(wire[2]["content"][0]["type"], "tool_result");
        assert_eq!(wire[2]["content"][0]["tool_use_id"], "call_a");
        assert_eq!(wire[3]["role"], "user");
        assert_eq!(wire[3]["content"][0]["text"], "Memory prefetch");
    }

    #[test]
    fn anthropic_system_note_inside_parallel_tool_results_goes_after_the_last_one() {
        let messages = vec![
            Message::system("Rules"),
            Message::user("Go"),
            tool_use_message(&["call_a", "call_b"]),
            Message::tool_result("call_a", "first"),
            Message::system("Cost guard"),
            Message::tool_result("call_b", "second"),
            Message::assistant("Done"),
        ];
        let (_, wire) = AnthropicProvider::convert_messages(&messages);
        assert_eq!(wire.len(), 6);
        assert_eq!(wire[2]["content"][0]["tool_use_id"], "call_a");
        assert_eq!(wire[3]["content"][0]["tool_use_id"], "call_b");
        assert_eq!(wire[4]["content"][0]["text"], "Cost guard");
        assert_eq!(wire[5]["role"], "assistant");
    }

    #[test]
    fn anthropic_leading_system_messages_still_join_into_system() {
        let messages = vec![
            Message::system("Prompt"),
            Message::system("Ephemeral"),
            Message::user("Hi"),
        ];
        let (system, wire) = AnthropicProvider::convert_messages(&messages);
        assert_eq!(system.as_deref(), Some("Prompt\n\nEphemeral"));
        assert_eq!(wire.len(), 1);
        let body = body_for(&messages);
        assert_eq!(body["system"][0]["text"], "Prompt\n\nEphemeral");
    }

    #[test]
    fn anthropic_later_system_note_with_empty_text_is_skipped() {
        let messages = vec![
            Message::system("Rules"),
            Message::user("Go"),
            Message::system(""),
            Message::system("  \n"),
            Message::assistant("Hi"),
        ];
        let (_, wire) = AnthropicProvider::convert_messages(&messages);
        assert_eq!(wire.len(), 2);
        assert_eq!(wire[0]["role"], "user");
        assert_eq!(wire[1]["role"], "assistant");
    }

    #[test]
    fn anthropic_later_marked_note_keeps_its_marker_and_leaves_system_unmarked() {
        let messages = vec![
            Message::system("Rules"),
            Message::user("Go"),
            marked(Message::system("Note"), CacheType::Ephemeral),
        ];
        let body = body_for(&messages);
        let ephemeral = serde_json::json!({"type": "ephemeral"});
        assert!(body["system"][0].get("cache_control").is_none());
        let wire = body["messages"].as_array().unwrap();
        assert_eq!(wire[1]["content"][0]["text"], "Note");
        assert_eq!(wire[1]["content"][0]["cache_control"], ephemeral);
        assert_eq!(cache_markers(&body), vec![ephemeral]);
    }

    #[test]
    fn anthropic_marked_system_and_many_marked_notes_stay_within_four_markers() {
        let mut messages = vec![
            marked(Message::system("Rules"), CacheType::Persistent),
            Message::user("Go"),
        ];
        for i in 0..6 {
            messages.push(marked(
                Message::system(format!("Note {i}")),
                CacheType::Ephemeral,
            ));
        }
        let body = body_for(&messages);
        assert_eq!(cache_markers(&body).len(), 4);
        assert!(body["system"][0].get("cache_control").is_some());
    }

    #[test]
    fn oauth_identity_keeps_the_system_cache_marker_on_the_last_block() {
        let mut messages = conversation_with_tool_steps(1);
        messages[0] = marked(messages[0].clone(), CacheType::Persistent);
        let mut body = AnthropicProvider::build_body(
            "claude-sonnet-4-5",
            &messages,
            &[],
            None,
            None,
            false,
            None,
        );
        apply_claude_code_identity(&mut body);
        let system = body["system"].as_array().unwrap();
        assert!(system[0]["text"]
            .as_str()
            .unwrap()
            .starts_with("x-anthropic-billing-header: cc_version=2.1.358."));
        assert!(system[0].get("cache_control").is_none());
        assert_eq!(system[1]["text"], CLAUDE_CODE_SYSTEM_PREFIX);
        assert!(system[1].get("cache_control").is_none());
        assert_eq!(
            system.last().unwrap()["cache_control"],
            serde_json::json!({"type": "ephemeral"})
        );
    }

    #[test]
    fn test_parse_openai_response_basic() {
        let json = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Hello!"
                },
                "finish_reason": "stop"
            }],
            "model": "gpt-4o",
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "total_tokens": 15
            }
        });
        let resp = parse_openai_response(&json).unwrap();
        assert_eq!(resp.message.content.as_deref(), Some("Hello!"));
        assert_eq!(resp.finish_reason.as_deref(), Some("stop"));
        assert_eq!(resp.usage.as_ref().unwrap().total_tokens, 15);
    }

    #[test]
    fn test_parse_openai_response_with_tool_calls() {
        let json = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call_123",
                        "type": "function",
                        "function": {
                            "name": "read_file",
                            "arguments": "{\"path\": \"test.txt\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "model": "gpt-4o"
        });
        let resp = parse_openai_response(&json).unwrap();
        let tc = resp.message.tool_calls.as_ref().unwrap();
        assert_eq!(tc.len(), 1);
        assert_eq!(tc[0].function.name, "read_file");
    }

    #[test]
    fn test_parse_sse_chunk_content() {
        let json = serde_json::json!({
            "choices": [{
                "delta": {
                    "content": "Hello"
                },
                "finish_reason": null
            }]
        });
        let chunk = parse_sse_chunk(&json).unwrap();
        assert_eq!(
            chunk.delta.as_ref().unwrap().content.as_deref(),
            Some("Hello")
        );
        assert!(chunk.finish_reason.is_none());
    }

    #[test]
    fn test_parse_sse_chunk_tool_call() {
        let json = serde_json::json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_abc",
                        "function": {
                            "name": "search",
                            "arguments": ""
                        }
                    }]
                },
                "finish_reason": null
            }]
        });
        let chunk = parse_sse_chunk(&json).unwrap();
        let tc = chunk.delta.as_ref().unwrap().tool_calls.as_ref().unwrap();
        assert_eq!(tc[0].index, 0);
        assert_eq!(tc[0].id.as_deref(), Some("call_abc"));
    }

    #[test]
    fn test_parse_sse_chunk_finish() {
        let json = serde_json::json!({
            "choices": [{
                "delta": {},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 50,
                "total_tokens": 150
            }
        });
        let chunk = parse_sse_chunk(&json).unwrap();
        assert_eq!(chunk.finish_reason.as_deref(), Some("stop"));
        assert_eq!(chunk.usage.as_ref().unwrap().total_tokens, 150);
    }

    #[test]
    fn test_anthropic_convert_messages() {
        let messages = vec![
            Message::system("You are helpful"),
            Message::user("Hello"),
            Message::assistant("Hi there!"),
        ];
        let (system, msgs) = AnthropicProvider::convert_messages(&messages);
        assert_eq!(system.as_deref(), Some("You are helpful"));
        assert_eq!(msgs.len(), 2); // user + assistant, system extracted
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
    }

    #[test]
    fn test_anthropic_convert_messages_with_tool_result() {
        let messages = vec![
            Message::system("System"),
            Message::user("Do something"),
            Message {
                role: MessageRole::Assistant,
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "tc_1".to_string(),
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
                finish_reason: None,
                sent_at: None,
                images: Vec::new(),
            },
            Message::tool_result("tc_1", "file contents here"),
        ];
        let (system, msgs) = AnthropicProvider::convert_messages(&messages);
        assert_eq!(system.as_deref(), Some("System"));
        assert_eq!(msgs.len(), 3); // user, assistant with tool_use, user with tool_result
                                   // Assistant message should have tool_use block
        let assistant_content = msgs[1]["content"].as_array().unwrap();
        assert_eq!(assistant_content[0]["type"], "tool_use");
        assert_eq!(assistant_content[0]["name"], "read_file");
        // Tool result should be a user message with tool_result block
        let tool_content = msgs[2]["content"].as_array().unwrap();
        assert_eq!(tool_content[0]["type"], "tool_result");
        assert_eq!(tool_content[0]["tool_use_id"], "tc_1");
    }

    #[test]
    fn test_anthropic_parse_response() {
        let json = serde_json::json!({
            "content": [
                {"type": "text", "text": "Here is the answer."}
            ],
            "model": "claude-3-5-sonnet-20241022",
            "stop_reason": "end_turn",
            "usage": {
                "input_tokens": 100,
                "output_tokens": 50
            }
        });
        let resp = AnthropicProvider::parse_response(&json).unwrap();
        assert_eq!(resp.message.content.as_deref(), Some("Here is the answer."));
        assert_eq!(resp.finish_reason.as_deref(), Some("stop"));
        assert_eq!(resp.usage.as_ref().unwrap().prompt_tokens, 100);
        assert_eq!(resp.usage.as_ref().unwrap().completion_tokens, 50);
    }

    #[test]
    fn test_anthropic_parse_response_with_tool_use() {
        let json = serde_json::json!({
            "content": [
                {"type": "text", "text": "Let me read that file."},
                {
                    "type": "tool_use",
                    "id": "toolu_123",
                    "name": "read_file",
                    "input": {"path": "test.txt"}
                }
            ],
            "model": "claude-3-5-sonnet-20241022",
            "stop_reason": "tool_use",
            "usage": {
                "input_tokens": 200,
                "output_tokens": 80
            }
        });
        let resp = AnthropicProvider::parse_response(&json).unwrap();
        assert_eq!(resp.finish_reason.as_deref(), Some("tool_calls"));
        let tc = resp.message.tool_calls.as_ref().unwrap();
        assert_eq!(tc.len(), 1);
        assert_eq!(tc[0].id, "toolu_123");
        assert_eq!(tc[0].function.name, "read_file");
    }

    #[test]
    fn anthropic_prompt_counts_input_read_and_write_together() {
        let json = serde_json::json!({
            "content": [{"type": "text", "text": "ok"}],
            "model": "claude-3-5-sonnet-20241022",
            "stop_reason": "end_turn",
            "usage": {
                "input_tokens": 100,
                "cache_read_input_tokens": 50_000,
                "cache_creation_input_tokens": 2_000,
                "output_tokens": 50
            }
        });
        let usage = AnthropicProvider::parse_response(&json)
            .unwrap()
            .usage
            .unwrap();
        assert_eq!(usage.prompt_tokens, 52_100);
        assert_eq!(usage.cache_read_tokens, 50_000);
        assert_eq!(usage.cache_write_tokens, 2_000);
        assert_eq!(usage.completion_tokens, 50);
        assert_eq!(usage.total_tokens, 52_150);
    }

    /// Serve one canned SSE body and collect every chunk.
    async fn anthropic_stream_chunks(events: &'static str) -> Vec<StreamChunk> {
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0; 65536];
            let _ = socket.read(&mut buffer).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                events.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(events.as_bytes()).await.unwrap();
        });
        let provider =
            AnthropicProvider::new("fixture").with_base_url(format!("http://{address}/v1"));
        let mut stream = provider.chat_completion_stream(
            &[Message::user("hi")],
            &[],
            None,
            None,
            Some("claude-opus-5-5"),
            None,
        );
        let mut chunks = Vec::new();
        while let Some(chunk) = stream.next().await {
            chunks.push(chunk.unwrap());
        }
        chunks
    }

    /// Every turn builds its own provider. The connection to the host stays for the next one.
    #[tokio::test]
    async fn a_new_provider_uses_the_open_connection() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = connections.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                counted.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let body = r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let mut buffer = vec![0; 65536];
                    while socket.read(&mut buffer).await.is_ok_and(|n| n > 0) {
                        if socket.write_all(reply.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        for _ in 0..2 {
            let provider =
                OpenAiProvider::new("fixture").with_base_url(format!("http://{address}/v1"));
            provider
                .chat_completion(&[Message::user("hi")], &[], None, None, Some("m"), None)
                .await
                .unwrap();
        }
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }

    async fn anthropic_stream_usages(events: &'static str) -> Vec<UsageStats> {
        let chunks = anthropic_stream_chunks(events).await;
        chunks.into_iter().filter_map(|chunk| chunk.usage).collect()
    }

    /// Anthropic numbers every content block, so a call after a thought has
    /// block number 1. The delta index is the position in the call list: a gap
    /// there becomes an empty call, and the next request fails with 400 on
    /// `tool_use.id`.
    #[tokio::test]
    async fn anthropic_stream_numbers_tool_calls_without_the_thinking_block() {
        let chunks = anthropic_stream_chunks(concat!(
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"plan it\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_a\",\"name\":\"terminal\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"a\\\":1}\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_b\",\"name\":\"read_file\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"b\\\":2}\"}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ))
        .await;
        let calls: Vec<(u32, Option<String>, Option<String>)> = chunks
            .into_iter()
            .filter_map(|chunk| chunk.delta?.tool_calls)
            .flatten()
            .map(|call| (call.index, call.id, call.function.and_then(|f| f.arguments)))
            .collect();
        assert_eq!(
            calls,
            [
                (0, Some("toolu_a".to_string()), None),
                (0, None, Some(r#"{"a":1}"#.to_string())),
                (1, Some("toolu_b".to_string()), None),
                (1, None, Some(r#"{"b":2}"#.to_string())),
            ]
        );
    }

    #[tokio::test]
    async fn anthropic_stream_prompt_counts_cache_and_is_not_counted_twice() {
        let usages = anthropic_stream_usages(concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":50000,\"cache_creation_input_tokens\":2000,\"output_tokens\":1}}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":7}}\n\n",
        ))
        .await;
        // A reader keeps the last chunk: it must hold the whole request.
        let last = usages.last().unwrap();
        assert_eq!(last.prompt_tokens, 52_100);
        assert_eq!(last.cache_read_tokens, 50_000);
        assert_eq!(last.cache_write_tokens, 2_000);
        assert_eq!(last.completion_tokens, 7);
        // The start chunk alone already tells the prompt size.
        assert_eq!(usages.first().unwrap().prompt_tokens, 52_100);
    }

    #[tokio::test]
    async fn anthropic_stream_delta_that_repeats_the_prompt_does_not_double_it() {
        let usages = anthropic_stream_usages(concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":50000,\"cache_creation_input_tokens\":2000,\"output_tokens\":1}}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":50000,\"cache_creation_input_tokens\":2000,\"output_tokens\":7}}\n\n",
        ))
        .await;
        let last = usages.last().unwrap();
        assert_eq!(last.prompt_tokens, 52_100);
        assert_eq!(last.cache_read_tokens, 50_000);
        assert_eq!(last.completion_tokens, 7);
    }

    #[test]
    fn openai_prompt_keeps_cached_part_inside_and_reports_it() {
        let json = serde_json::json!({
            "choices": [{
                "message": {"role": "assistant", "content": "ok"},
                "finish_reason": "stop"
            }],
            "model": "gpt-4o",
            "usage": {
                "prompt_tokens": 1000,
                "completion_tokens": 20,
                "total_tokens": 1020,
                "prompt_tokens_details": {"cached_tokens": 800}
            }
        });
        let usage = parse_openai_response(&json).unwrap().usage.unwrap();
        assert_eq!(usage.prompt_tokens, 1000);
        assert_eq!(usage.cache_read_tokens, 800);
        assert_eq!(usage.cache_write_tokens, 0);

        let chunk = parse_sse_chunk(&serde_json::json!({
            "choices": [{"delta": {}, "finish_reason": "stop"}],
            "usage": {
                "prompt_tokens": 1000,
                "completion_tokens": 20,
                "total_tokens": 1020,
                "prompt_tokens_details": {"cached_tokens": 800}
            }
        }))
        .unwrap();
        let usage = chunk.usage.unwrap();
        assert_eq!(usage.prompt_tokens, 1000);
        assert_eq!(usage.cache_read_tokens, 800);
    }

    #[test]
    fn test_openrouter_parse_response_with_reasoning() {
        let json = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "The answer is 42.",
                    "reasoning_content": "Let me think step by step..."
                },
                "finish_reason": "stop"
            }],
            "model": "deepseek/deepseek-r1",
            "usage": {
                "prompt_tokens": 50,
                "completion_tokens": 30,
                "total_tokens": 80
            }
        });
        let resp = OpenRouterProvider::parse_openrouter_response(&json).unwrap();
        assert_eq!(resp.message.content.as_deref(), Some("The answer is 42."));
        assert_eq!(
            resp.message.reasoning_content.as_deref(),
            Some("Let me think step by step...")
        );
    }

    #[test]
    fn test_openrouter_parse_response_with_reasoning_details() {
        let json = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Final answer.",
                    "reasoning_details": [
                        {"type": "text", "text": "Step 1"},
                        {"type": "text", "text": "Step 2"}
                    ]
                },
                "finish_reason": "stop"
            }],
            "model": "openai/o1-preview"
        });
        let resp = OpenRouterProvider::parse_openrouter_response(&json).unwrap();
        let reasoning = resp.message.reasoning_content.as_deref().unwrap();
        assert!(reasoning.contains("Step 1"));
        assert!(reasoning.contains("Step 2"));
    }

    #[test]
    fn test_openrouter_build_headers() {
        let provider = OpenRouterProvider::new("key")
            .with_http_referer("https://example.com")
            .with_x_title("My App");
        let headers = provider.build_headers();
        assert!(headers
            .iter()
            .any(|(k, v)| k == "HTTP-Referer" && v == "https://example.com"));
        assert!(headers.iter().any(|(k, v)| k == "X-Title" && v == "My App"));
    }

    #[test]
    fn test_anthropic_convert_tools() {
        let tools = vec![ToolSchema::new(
            "read_file",
            "Read a file",
            hermes_core::JsonSchema::new("object"),
        )];
        let converted = AnthropicProvider::convert_tools(&tools);
        assert_eq!(converted.len(), 1);
        assert_eq!(converted[0]["name"], "read_file");
        assert_eq!(converted[0]["description"], "Read a file");
        assert!(converted[0].get("input_schema").is_some());
    }

    #[tokio::test]
    async fn anthropic_stream_forwards_thinking_delta() {
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0; 65536];
            let _ = socket.read(&mut buffer).await;
            let events = concat!(
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"plan it\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                events.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(events.as_bytes()).await.unwrap();
        });
        let provider =
            AnthropicProvider::new("fixture").with_base_url(format!("http://{address}/v1"));
        let mut stream = provider.chat_completion_stream(
            &[Message::user("hi")],
            &[],
            None,
            None,
            Some("claude-opus-5-5"),
            None,
        );
        let mut thinking = String::new();
        let mut text = String::new();
        while let Some(chunk) = stream.next().await {
            let Some(delta) = chunk.unwrap().delta else {
                continue;
            };
            if let Some(t) = delta.extra.as_ref().and_then(|e| e.get("thinking")) {
                thinking.push_str(t.as_str().unwrap());
            }
            text.push_str(&delta.content.unwrap_or_default());
        }
        assert_eq!(thinking, "plan it");
        assert_eq!(text, "hi");
    }

    #[test]
    fn a_resumed_session_sends_the_signed_thought_back() {
        let saved = serde_json::json!({
            "role": "assistant",
            "reasoning_content": "plan it",
            "reasoning_signature": "sig-saved",
            "tool_calls": [{"id": "toolu_saved", "name": "read_file", "arguments": "{}"}]
        });
        let history: Message = serde_json::from_value(saved).unwrap();
        let (_, msgs) = AnthropicProvider::convert_messages(&[Message::user("hi"), history]);
        let blocks = msgs[1]["content"].as_array().unwrap();
        assert_eq!(
            blocks[0],
            serde_json::json!({"type": "thinking", "thinking": "plan it", "signature": "sig-saved"})
        );
        assert_eq!(blocks[1]["type"], "tool_use");
    }

    #[test]
    fn a_non_streamed_answer_keeps_its_signed_thought() {
        let answer = serde_json::json!({
            "content": [
                {"type": "thinking", "thinking": "plan it", "signature": "sig-2"},
                {"type": "tool_use", "id": "toolu_ns", "name": "read_file", "input": {}}
            ],
            "stop_reason": "tool_use",
            "model": "claude-opus-5-5"
        });
        let message = AnthropicProvider::parse_response(&answer).unwrap().message;
        assert_eq!(message.reasoning_content.as_deref(), Some("plan it"));
        assert_eq!(message.reasoning_signature.as_deref(), Some("sig-2"));
    }

    #[test]
    fn chat_completions_requests_leave_out_session_fields() {
        let mut message = Message::assistant("done");
        message.reasoning_signature = Some("sig".into());
        message.finish_reason = Some("stop".into());
        let sent = GenericProvider::sanitize_messages_for_strict_api(&[message], false);
        assert_eq!(
            sent,
            serde_json::json!([{"role": "assistant", "content": "done"}])
        );
    }

    #[test]
    fn openrouter_reads_the_effort_as_the_python_project_sends_it() {
        let body = |effort: &str, model: &str| {
            let extra = serde_json::json!({ "reasoning_effort": effort });
            openrouter_extra_body(Some(&extra), model).unwrap()
        };
        assert_eq!(
            body("high", "openai/gpt-5.5"),
            serde_json::json!({ "reasoning": { "effort": "high" } })
        );
        assert_eq!(
            body("high", "anthropic/claude-sonnet-4.6"),
            serde_json::json!({ "verbosity": "high" })
        );
        assert_eq!(
            body("none", "anthropic/claude-sonnet-4.6"),
            serde_json::json!({})
        );
    }

    #[test]
    fn openrouter_request_keeps_every_tool() {
        let tools: Vec<ToolSchema> = (0..51)
            .map(|i| {
                ToolSchema::new(
                    format!("tool_{i}"),
                    "d",
                    hermes_core::JsonSchema::new("object"),
                )
            })
            .collect();
        let provider = GenericProvider::new("https://openrouter.ai/api/v1", "k", "m");
        let payload = provider.normalize_tools_payload(&tools, None);
        assert_eq!(payload.as_array().map(Vec::len), Some(51));
    }

    #[test]
    fn openrouter_claude_messages_carry_cache_markers_on_content() {
        let mut system = Message::system("rules");
        system.cache_control = Some(CacheControl {
            cache_type: CacheType::Persistent,
        });
        let messages = [system, Message::user("hi")];
        let router = GenericProvider::new("https://openrouter.ai/api/v1", "k", "m");
        let sent = router.wire_messages(&messages, "anthropic/claude-opus-5-5", false);
        assert_eq!(
            sent[0]["content"],
            serde_json::json!([{
                "type": "text",
                "text": "rules",
                "cache_control": {"type": "ephemeral"},
            }])
        );
        assert!(sent[0].get("cache_control").is_none(), "{sent}");
        assert_eq!(sent[1]["content"], "hi");
        // Other servers get the plain message, without the internal field.
        let other = GenericProvider::new("https://api.example.test/v1", "k", "m");
        let sent = other.wire_messages(&messages, "anthropic/claude-opus-5-5", false);
        assert_eq!(
            sent[0],
            serde_json::json!({"role": "system", "content": "rules"})
        );
    }

    fn stored_picture(dir: &std::path::Path) -> (hermes_core::ImageAttachment, String) {
        use base64::Engine;
        let attachment = crate::images::store_bytes(dir, crate::images::tiny_png()).unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(crate::images::tiny_png());
        (attachment, data)
    }

    #[test]
    fn anthropic_body_holds_the_picture_once() {
        let tmp = tempfile::tempdir().unwrap();
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(tmp.path());
        let (attachment, data) = stored_picture(tmp.path());
        let mut message = Message::user("what is this");
        message.images = vec![attachment];
        let (_, wire) = AnthropicProvider::convert_messages(&[message]);
        let body = Value::Array(wire);
        assert_eq!(body.to_string().matches(&data).count(), 1);
        let blocks = &body[0]["content"];
        assert_eq!(blocks[0]["type"], "image");
        assert_eq!(blocks[0]["source"]["type"], "base64");
        assert_eq!(blocks[0]["source"]["media_type"], "image/png");
        assert_eq!(blocks[1]["text"], "what is this");
    }

    #[test]
    fn anthropic_body_without_a_picture_is_unchanged() {
        let (_, wire) = AnthropicProvider::convert_messages(&[Message::user("hi")]);
        assert_eq!(
            Value::Array(wire),
            serde_json::json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]}])
        );
    }

    #[test]
    fn chat_body_holds_the_picture_once_as_a_data_url() {
        let tmp = tempfile::tempdir().unwrap();
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(tmp.path());
        let (attachment, data) = stored_picture(tmp.path());
        let mut message = Message::user("what is this");
        message.images = vec![attachment];
        let provider = GenericProvider::new("https://api.example.test/v1", "k", "m");
        let sent = provider.wire_messages(&[message], "gpt-5.5", false);
        assert_eq!(sent.to_string().matches(&data).count(), 1);
        assert!(sent[0].get("images").is_none(), "{sent}");
        assert_eq!(sent[0]["content"][0]["text"], "what is this");
        assert_eq!(
            sent[0]["content"][1]["image_url"]["url"],
            format!("data:image/png;base64,{data}")
        );
    }

    #[test]
    fn chat_body_without_a_picture_is_unchanged() {
        let provider = GenericProvider::new("https://api.example.test/v1", "k", "m");
        let sent = provider.wire_messages(&[Message::user("hi")], "gpt-5.5", false);
        assert_eq!(
            sent[0],
            serde_json::json!({"role": "user", "content": "hi"})
        );
    }

    #[test]
    fn a_blind_model_gets_no_picture_part() {
        let tmp = tempfile::tempdir().unwrap();
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(tmp.path());
        let (attachment, data) = stored_picture(tmp.path());
        let mut message = Message::user("what is this");
        message.images = vec![attachment];
        let provider = GenericProvider::new("https://api.example.test/v1", "k", "m");
        let sent = provider.wire_messages(&[message], "o3-mini", false);
        assert!(!sent.to_string().contains(&data));
        // The note stands in for the picture.
        assert_eq!(
            sent[0]["content"],
            format!("what is this\n{}", crate::images::BLIND_MODEL_IMAGE_TEXT)
        );
    }

    #[test]
    fn a_missing_copy_becomes_a_short_text_part() {
        let mut message = Message::user("what is this");
        message.images = vec![hermes_core::ImageAttachment {
            path: "/nonexistent/gone.png".into(),
            media_type: "image/png".into(),
        }];
        let (_, wire) = AnthropicProvider::convert_messages(&[message]);
        assert_eq!(
            wire[0]["content"][0]["text"],
            crate::images::MISSING_IMAGE_TEXT
        );
    }

    #[tokio::test]
    async fn signed_thinking_returns_before_tool_use_on_next_request() {
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0; 65536];
            let _ = socket.read(&mut buffer).await;
            let events = concat!(
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"plan \"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"it\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig-1\"}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_sig\",\"name\":\"read_file\"}}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":3}}\n\n",
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                events.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(events.as_bytes()).await.unwrap();
        });
        let provider =
            AnthropicProvider::new("fixture").with_base_url(format!("http://{address}/v1"));
        let mut stream = provider.chat_completion_stream(
            &[Message::user("hi")],
            &[],
            None,
            None,
            Some("claude-opus-5-5"),
            None,
        );
        while let Some(chunk) = stream.next().await {
            chunk.unwrap();
        }
        let history = [
            Message::user("hi"),
            Message::assistant_with_tool_calls(
                None,
                vec![ToolCall {
                    id: "toolu_sig".into(),
                    function: FunctionCall {
                        name: "read_file".into(),
                        arguments: "{}".into(),
                    },
                }],
            ),
        ];
        let (_, msgs) = AnthropicProvider::convert_messages(&history);
        let blocks = msgs[1]["content"].as_array().unwrap();
        assert_eq!(blocks[0]["type"], "thinking");
        assert_eq!(blocks[0]["thinking"], "plan it");
        assert_eq!(blocks[0]["signature"], "sig-1");
        assert_eq!(blocks[1]["type"], "tool_use");
    }
}
