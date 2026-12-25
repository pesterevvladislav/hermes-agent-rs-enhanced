//! A context overflow of the provider ends in one forced compaction and one
//! repeat of the request per user turn. Endless automatic compaction is
//! paused, and the size of the next request counts the tool results the
//! history gained since the last response.

use std::collections::VecDeque;
use std::sync::atomic::AtomicU32;

use futures::stream::BoxStream;
use futures::StreamExt;
use hermes_core::{FunctionCall, JsonSchema, LlmResponse, StreamDelta};

use super::*;

const SUMMARY_MARKS: [&str; 2] = [
    "structured handoff summary",
    "updating a context compaction summary",
];

/// A summary request is the only request of one message that holds a mark.
fn is_summary_request(messages: &[Message]) -> bool {
    messages.len() == 1
        && messages[0]
            .content
            .as_deref()
            .is_some_and(|c| SUMMARY_MARKS.iter().any(|mark| c.contains(mark)))
}

/// Tells the requests of the main model from the summary requests, which go
/// through the same provider. The script answers the main requests only.
struct SplitProvider {
    main: Mutex<Vec<Vec<Message>>>,
    summaries: AtomicU32,
    script: Mutex<VecDeque<Result<LlmResponse, AgentError>>>,
}

impl SplitProvider {
    fn new(script: Vec<Result<LlmResponse, AgentError>>) -> Arc<Self> {
        Arc::new(Self {
            main: Mutex::new(Vec::new()),
            summaries: AtomicU32::new(0),
            script: Mutex::new(script.into()),
        })
    }

    fn main_requests(&self) -> Vec<Vec<Message>> {
        self.main.lock().expect("main lock").clone()
    }

    fn summary_calls(&self) -> u32 {
        self.summaries.load(Ordering::SeqCst)
    }

    fn answer(&self, messages: &[Message]) -> Result<LlmResponse, AgentError> {
        if is_summary_request(messages) {
            self.summaries.fetch_add(1, Ordering::SeqCst);
            return Ok(response("SUMMARY BODY", None));
        }
        self.main.lock().expect("main lock").push(messages.to_vec());
        self.script
            .lock()
            .expect("script lock")
            .pop_front()
            .unwrap_or_else(|| Ok(response("fallback reply", None)))
    }
}

#[async_trait::async_trait]
impl LlmProvider for SplitProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.answer(messages)
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        match self.answer(messages) {
            Ok(reply) => futures::stream::iter(vec![
                Ok(StreamChunk {
                    delta: Some(StreamDelta {
                        content: reply.message.content.clone(),
                        tool_calls: None,
                        extra: None,
                    }),
                    finish_reason: None,
                    usage: None,
                }),
                Ok(StreamChunk {
                    delta: None,
                    finish_reason: Some("stop".into()),
                    usage: reply.usage,
                }),
            ])
            .boxed(),
            Err(err) => futures::stream::iter(vec![Err(err)]).boxed(),
        }
    }
}

fn response(text: &str, usage: Option<UsageStats>) -> LlmResponse {
    LlmResponse {
        message: Message::assistant(text),
        usage,
        model: "scripted".into(),
        finish_reason: Some("stop".into()),
    }
}

fn answer(text: &str) -> Result<LlmResponse, AgentError> {
    Ok(response(text, None))
}

/// An assistant turn that calls `read_file`, reporting `prompt_tokens`.
fn tool_reply(id: &str, prompt_tokens: u64) -> Result<LlmResponse, AgentError> {
    Ok(LlmResponse {
        message: Message::assistant_with_tool_calls(
            None,
            vec![ToolCall {
                id: id.to_string(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: "{}".into(),
                },
            }],
        ),
        usage: Some(UsageStats {
            prompt_tokens,
            completion_tokens: 10,
            total_tokens: prompt_tokens + 10,
            ..Default::default()
        }),
        model: "scripted".into(),
        finish_reason: Some("tool_calls".into()),
    })
}

fn overflow(tokens: u64) -> Result<LlmResponse, AgentError> {
    Err(AgentError::LlmApi(format!(
        "prompt is too long: {tokens} tokens > 200000 maximum"
    )))
}

/// `count` alternating user/assistant messages of `chars` characters; an odd
/// count ends on the user's new prompt.
fn history(count: usize, chars: usize) -> Vec<Message> {
    (0..count)
        .map(|i| {
            let text = format!("turn {i} {}", "x".repeat(chars));
            if i % 2 == 0 {
                Message::user(&text)
            } else {
                Message::assistant(&text)
            }
        })
        .collect()
}

fn is_summary(m: &Message) -> bool {
    m.role == MessageRole::User
        && m.content
            .as_deref()
            .is_some_and(|c| c.starts_with(crate::compression::SUMMARY_PREFIX))
}

struct Rig {
    agent: AgentLoop,
    provider: Arc<SplitProvider>,
    statuses: Arc<Mutex<Vec<(String, String)>>>,
    _home: tempfile::TempDir,
}

impl Rig {
    /// `tool_body` is what `read_file` returns.
    fn new(
        script: Vec<Result<LlmResponse, AgentError>>,
        tool_body: &str,
        tune: impl FnOnce(&mut AgentConfig),
    ) -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        let mut config = AgentConfig {
            // Unknown to the model table: 128K window, 64K token threshold.
            model: "test-model".to_string(),
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            skip_memory: true,
            retry: RetryConfig {
                base_delay_ms: 1,
                max_delay_ms: 1,
                ..RetryConfig::default()
            },
            ..AgentConfig::default()
        };
        tune(&mut config);
        let mut registry = ToolRegistry::new();
        let body = tool_body.to_string();
        registry.register(
            "read_file",
            ToolSchema::new("read_file", "Read a file", JsonSchema::new("object")),
            Arc::new(move |_args| Ok(body.clone())),
        );
        let provider = SplitProvider::new(script);
        let statuses = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let sink = statuses.clone();
        let callbacks = AgentCallbacks {
            status_callback: Some(Arc::new(move |kind, message| {
                sink.lock()
                    .expect("status lock")
                    .push((kind.to_string(), message.to_string()));
            })),
            ..AgentCallbacks::default()
        };
        let agent =
            AgentLoop::new(config, Arc::new(registry), provider.clone()).with_callbacks(callbacks);
        Self {
            agent,
            provider,
            statuses,
            _home: home,
        }
    }

    fn status_texts(&self) -> Vec<String> {
        self.statuses
            .lock()
            .expect("status lock")
            .iter()
            .filter(|(kind, _)| kind == "lifecycle")
            .map(|(_, message)| message.clone())
            .collect()
    }
}

fn noop_sink() -> Option<Box<dyn Fn(StreamChunk) + Send + Sync>> {
    Some(Box::new(|_chunk| {}))
}

// ---------------------------------------------------------------------------
// Error class
// ---------------------------------------------------------------------------

#[test]
fn prompt_size_phrases_are_a_context_overflow_even_with_429_in_the_numbers() {
    for text in [
        "prompt is too long: 208310 tokens > 200000 maximum",
        // "142900" holds "429": not a rate limit.
        "LLM API error: prompt is too long: 142900 tokens > 100000 maximum",
        "API error 400: Input is too long for requested model",
    ] {
        assert_eq!(classify_error(text), ErrorClass::ContextOverflow, "{text}");
    }
    // Unchanged: a plain 429 stays a rate limit.
    assert_eq!(classify_error("HTTP 429"), ErrorClass::RateLimit);
}

#[test]
fn context_length_phrases_win_over_429_in_the_token_counts() {
    assert_eq!(
        classify_error(
            "This model's maximum context length is 128000 tokens. However, your messages \
             resulted in 142900 tokens."
        ),
        ErrorClass::ContextOverflow
    );
    assert_eq!(
        classify_error("context length exceeded: 242900 > 128000"),
        ErrorClass::ContextOverflow
    );
    assert_eq!(
        classify_error("code: context_length_exceeded (429000 tokens)"),
        ErrorClass::ContextOverflow
    );
    // "token limit" stays behind the rate limit check, as before.
    assert_eq!(
        classify_error("429 daily token limit reached"),
        ErrorClass::RateLimit
    );
    assert_eq!(classify_error("token limit"), ErrorClass::ContextOverflow);
}

// ---------------------------------------------------------------------------
// Overflow: one forced compaction and one repeat
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_compacts_once_and_repeats_the_request_after_an_overflow() {
    // 41K tokens by estimate: under the 64K threshold, so only the overflow
    // can start the pass.
    let rig = Rig::new(vec![overflow(208_310), answer("done")], "file body", |_| {});

    let result = rig
        .agent
        .run(history(41, 4000), None)
        .await
        .expect("the repeat succeeds");

    let main = rig.provider.main_requests();
    assert_eq!(main.len(), 2, "the refused request and one repeat");
    assert!(main[1].len() < main[0].len(), "the repeat is shorter");
    assert_eq!(main[1].iter().filter(|m| is_summary(m)).count(), 1);
    assert_eq!(rig.provider.summary_calls(), 1);
    assert_eq!(
        result.messages.last().and_then(|m| m.content.as_deref()),
        Some("done")
    );
    assert!(rig.status_texts().iter().any(|n| n.starts_with("сжато")));
}

#[tokio::test]
async fn run_stream_compacts_once_and_repeats_the_request_after_an_overflow() {
    let rig = Rig::new(vec![overflow(208_310), answer("done")], "file body", |_| {});

    let result = rig
        .agent
        .run_stream(history(41, 4000), None, noop_sink())
        .await
        .expect("the repeat succeeds");

    let main = rig.provider.main_requests();
    assert_eq!(main.len(), 2, "the refused request and one repeat");
    assert!(main[1].len() < main[0].len(), "the repeat is shorter");
    assert_eq!(main[1].iter().filter(|m| is_summary(m)).count(), 1);
    assert_eq!(
        result.messages.last().and_then(|m| m.content.as_deref()),
        Some("done")
    );
}

#[tokio::test]
async fn run_returns_the_first_error_when_the_repeat_overflows_too() {
    let rig = Rig::new(
        vec![overflow(208_310), overflow(150_000), answer("never asked")],
        "file body",
        |_| {},
    );

    let err = rig
        .agent
        .run(history(41, 4000), None)
        .await
        .expect_err("both requests are refused");

    assert!(err.to_string().contains("208310"), "{err}");
    assert_eq!(rig.provider.main_requests().len(), 2, "one repeat only");
    assert_eq!(rig.provider.summary_calls(), 1);
}

#[tokio::test]
async fn run_stream_returns_the_first_error_when_the_repeat_overflows_too() {
    let rig = Rig::new(
        vec![overflow(208_310), overflow(150_000), answer("never asked")],
        "file body",
        |_| {},
    );

    let err = rig
        .agent
        .run_stream(history(41, 4000), None, noop_sink())
        .await
        .expect_err("both requests are refused");

    assert!(err.to_string().contains("208310"), "{err}");
    assert_eq!(rig.provider.main_requests().len(), 2, "one repeat only");
    assert_eq!(rig.provider.summary_calls(), 1);
}

#[tokio::test]
async fn overflow_with_compression_off_is_returned_at_once() {
    let rig = Rig::new(vec![overflow(208_310), answer("never asked")], "x", |c| {
        c.compression_enabled = false
    });

    let err = rig
        .agent
        .run(history(41, 4000), None)
        .await
        .expect_err("no recovery");

    assert!(err.to_string().contains("208310"), "{err}");
    assert_eq!(rig.provider.main_requests().len(), 1);
    assert_eq!(rig.provider.summary_calls(), 0);
}

#[tokio::test]
async fn overflow_with_nothing_to_compact_returns_the_error_without_a_repeat() {
    let rig = Rig::new(vec![overflow(208_310), answer("never asked")], "x", |_| {});

    let err = rig
        .agent
        .run(vec![Message::user("hi")], None)
        .await
        .expect_err("nothing to drop");

    assert!(err.to_string().contains("208310"), "{err}");
    assert_eq!(rig.provider.main_requests().len(), 1);
}

#[tokio::test]
async fn an_error_that_is_no_overflow_is_not_repeated() {
    let rig = Rig::new(
        vec![
            Err(AgentError::LlmApi("invalid request shape".into())),
            answer("never asked"),
        ],
        "x",
        |_| {},
    );

    let err = rig
        .agent
        .run(history(41, 4000), None)
        .await
        .expect_err("fatal as before");

    assert!(err.to_string().contains("invalid request shape"), "{err}");
    assert_eq!(rig.provider.main_requests().len(), 1);
    assert_eq!(rig.provider.summary_calls(), 0);
}

// ---------------------------------------------------------------------------
// Size of the next request
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tool_results_push_the_next_request_over_the_threshold() {
    // The last real prompt (90K) is under the 96K threshold, but the tool
    // result the loop just appended takes it over.
    let rig = Rig::new(
        vec![
            tool_reply("call_1", 90_000),
            answer("all done"),
            answer("never asked"),
        ],
        &"x".repeat(200_000),
        |_| {},
    );

    rig.agent.run(history(25, 400), None).await.expect("run");

    let main = rig.provider.main_requests();
    assert_eq!(rig.provider.summary_calls(), 1, "the pass ran");
    assert_eq!(main.len(), 2, "main request, then the one after the pass");
    assert_eq!(main[1].iter().filter(|m| is_summary(m)).count(), 1);
}

// ---------------------------------------------------------------------------
// Pause of endless compaction
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_constant_part_over_the_threshold_does_not_compact_on_every_turn() {
    // The provider says 900K for every request: the system prompt and the
    // tool schemas alone are over the threshold, nothing a pass can fix.
    // Every tool result is 10K tokens, so each pass finds a middle to cut.
    let mut script: Vec<_> = (0..6)
        .map(|i| tool_reply(&format!("call_{i}"), 900_000))
        .collect();
    script.push(answer("all done"));
    let rig = Rig::new(script, &"y".repeat(40_000), |c| c.max_turns = 12);

    rig.agent.run(history(25, 4000), None).await.expect("run");

    assert_eq!(rig.provider.main_requests().len(), 7, "six tool turns");
    assert!(
        rig.provider.summary_calls() <= 2,
        "got {} summary requests",
        rig.provider.summary_calls()
    );
    let pauses: Vec<_> = rig
        .status_texts()
        .into_iter()
        .filter(|n| n.starts_with("автосжатие приостановлено"))
        .collect();
    assert_eq!(pauses.len(), 1, "one note when the pause starts");
}

// ---------------------------------------------------------------------------
// Route to ollama
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ollama_route_needs_no_key_and_talks_to_the_route_address() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let request_line = Arc::new(Mutex::new(String::new()));
    let seen = request_line.clone();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut buf = vec![0u8; 4096];
        let n = socket.read(&mut buf).await.unwrap_or(0);
        let head = String::from_utf8_lossy(&buf[..n]).into_owned();
        *seen.lock().expect("seen lock") = head.lines().next().unwrap_or_default().to_string();
        let body = r#"{"model_info":{"qwen.context_length":32768}}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = socket.write_all(reply.as_bytes()).await;
    });
    let rig = Rig::new(Vec::new(), "x", |_| {});

    let provider = rig
        .agent
        .build_runtime_provider("ollama", "qwen", Some(&url), None, None, None, None)
        .expect("ollama needs no key and no stored credential");
    let window = provider.context_window("qwen").await;

    assert!(window.is_some(), "the server of the route answered");
    let line = request_line.lock().expect("seen lock").clone();
    assert!(line.starts_with("POST /api/show"), "got: {line}");
}

/// A route provider must carry `num_ctx` and `extra_headers` of its own
/// `llm_providers` block: another window reloads the model on every switch.
#[tokio::test]
async fn ollama_route_keeps_num_ctx_and_extra_headers_of_its_config() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    // Raw text of every request that reached the fake server.
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if body.len() >= length {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&raw).into_owned();
                let body = if text.starts_with("POST /api/chat") {
                    seen.lock().expect("seen lock").push(text);
                    r#"{"message":{"role":"assistant","content":"ok"},"done":true}"#
                } else {
                    r#"{"model_info":{"qwen.context_length":32768}}"#
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                     connection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    let mut gateway = hermes_config::GatewayConfig::default();
    gateway.llm_providers.insert(
        "ollama".to_string(),
        hermes_config::LlmProviderConfig {
            num_ctx: Some(16_384),
            extra_headers: HashMap::from([("X-A".to_string(), "1".to_string())]),
            ..Default::default()
        },
    );
    let built = crate::agent_builder::build_agent_config(&gateway, "ollama:qwen", None);
    let rig = Rig::new(Vec::new(), "x", |c| {
        c.runtime_providers = built.runtime_providers.clone();
    });

    let provider = rig
        .agent
        .build_runtime_provider("ollama", "qwen", Some(&url), None, None, None, None)
        .expect("ollama needs no key and no stored credential");
    provider
        .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
        .await
        .expect("chat");

    let chats = requests.lock().expect("seen lock").clone();
    assert_eq!(chats.len(), 1, "one chat request");
    let (head, body) = chats[0].split_once("\r\n\r\n").expect("head and body");
    assert!(
        head.to_lowercase().contains("\r\nx-a: 1"),
        "extra header is missing: {head}"
    );
    let body: Value = serde_json::from_str(body).expect("json body");
    assert_eq!(body["options"]["num_ctx"], 16_384, "got: {body}");
}
