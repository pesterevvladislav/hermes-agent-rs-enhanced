//! An interrupt must end a silent stream, a hanging request, a retry backoff
//! and a compression summary at once, and the retry after a stream error
//! must stay a stream without showing the same text twice.

use std::sync::atomic::AtomicU32;

use futures::stream::BoxStream;
use hermes_core::{FunctionCallDelta, StreamDelta, ToolCallDelta};

use super::*;

/// Upper bound for "at once": a test limit, not a product value. It stays under
/// the 12 s activity timer and the 60 s backoff these tests must beat.
const END_WITHIN: Duration = Duration::from_secs(5);

type StreamScript =
    Box<dyn Fn(u32) -> BoxStream<'static, Result<StreamChunk, AgentError>> + Send + Sync>;

/// What the non-stream request does.
enum Chat {
    Hang,
    Fail(&'static str),
}

struct FakeProvider {
    stream_calls: AtomicU32,
    chat_calls: AtomicU32,
    script: StreamScript,
    chat: Chat,
    /// Messages of every stream request.
    seen: Mutex<Vec<Vec<Message>>>,
}

impl FakeProvider {
    fn new(chat: Chat, script: StreamScript) -> Arc<Self> {
        Arc::new(Self {
            stream_calls: AtomicU32::new(0),
            chat_calls: AtomicU32::new(0),
            script,
            chat,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn stream_calls(&self) -> u32 {
        self.stream_calls.load(Ordering::SeqCst)
    }

    fn chat_calls(&self) -> u32 {
        self.chat_calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl LlmProvider for FakeProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.chat_calls.fetch_add(1, Ordering::SeqCst);
        match &self.chat {
            Chat::Hang => std::future::pending().await,
            Chat::Fail(text) => Err(AgentError::LlmApi((*text).to_string())),
        }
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
        self.seen.lock().expect("seen lock").push(messages.to_vec());
        let n = self.stream_calls.fetch_add(1, Ordering::SeqCst) + 1;
        (self.script)(n)
    }
}

fn text_chunk(text: &str) -> StreamChunk {
    StreamChunk {
        delta: Some(StreamDelta {
            content: Some(text.to_string()),
            tool_calls: None,
            extra: None,
        }),
        finish_reason: None,
        usage: None,
    }
}

fn stop_chunk() -> StreamChunk {
    StreamChunk {
        delta: None,
        finish_reason: Some("stop".to_string()),
        usage: None,
    }
}

fn tool_chunk(args: &str) -> StreamChunk {
    StreamChunk {
        delta: Some(StreamDelta {
            content: None,
            tool_calls: Some(vec![ToolCallDelta {
                index: 0,
                id: Some("call_1".to_string()),
                function: Some(FunctionCallDelta {
                    name: Some("read_file".to_string()),
                    arguments: Some(args.to_string()),
                }),
            }]),
            extra: None,
        }),
        finish_reason: None,
        usage: None,
    }
}

fn silent_stream() -> BoxStream<'static, Result<StreamChunk, AgentError>> {
    futures::stream::pending().boxed()
}

fn chunks(
    items: Vec<Result<StreamChunk, AgentError>>,
) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
    futures::stream::iter(items).boxed()
}

struct Rig {
    agent: AgentLoop,
    provider: Arc<FakeProvider>,
    statuses: Arc<Mutex<Vec<(String, String)>>>,
    _home: tempfile::TempDir,
}

fn rig(provider: Arc<FakeProvider>, tune: impl FnOnce(&mut AgentConfig)) -> Rig {
    let home = tempfile::tempdir().expect("tempdir");
    let mut config = AgentConfig {
        // Unknown to the model table: 128K window, 64K token threshold.
        model: "test-model".to_string(),
        hermes_home: Some(home.path().to_string_lossy().into_owned()),
        skip_memory: true,
        max_turns: 2,
        retry: RetryConfig {
            base_delay_ms: 1,
            max_delay_ms: 1,
            ..RetryConfig::default()
        },
        ..AgentConfig::default()
    };
    tune(&mut config);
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
    let agent = AgentLoop::new(config, Arc::new(ToolRegistry::new()), provider.clone())
        .with_callbacks(callbacks);
    Rig {
        agent,
        provider,
        statuses,
        _home: home,
    }
}

/// Interrupt from another task after `after_ms`.
fn interrupt_later(agent: &AgentLoop, after_ms: u64) {
    let ctrl = agent.interrupt.clone();
    tokio::spawn(async move {
        sleep(Duration::from_millis(after_ms)).await;
        ctrl.interrupt(None);
    });
}

fn noop_sink() -> Option<Box<dyn Fn(StreamChunk) + Send + Sync>> {
    Some(Box::new(|_chunk| {}))
}

/// A sink that interrupts the agent when the first chunk reaches it.
fn interrupt_on_first_chunk(agent: &AgentLoop) -> Option<Box<dyn Fn(StreamChunk) + Send + Sync>> {
    let ctrl = agent.interrupt.clone();
    Some(Box::new(move |_chunk| ctrl.interrupt(None)))
}

/// A sink that collects the text it is given.
fn collecting_sink() -> (
    Arc<Mutex<String>>,
    Option<Box<dyn Fn(StreamChunk) + Send + Sync>>,
) {
    let shown = Arc::new(Mutex::new(String::new()));
    let sink = shown.clone();
    let cb: Box<dyn Fn(StreamChunk) + Send + Sync> = Box::new(move |chunk: StreamChunk| {
        if let Some(text) = chunk.delta.and_then(|d| d.content) {
            sink.lock().expect("shown lock").push_str(&text);
        }
    });
    (shown, Some(cb))
}

/// A real answer of the Anthropic API. The request id stands at its end.
const REJECTED: &str = r#"API error 400 Bad Request: {"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0.tool_use.id: String should match pattern '^[a-zA-Z0-9_-]+$'"},"request_id":"req_example0001"}"#;

thread_local! {
    /// Log lines of this thread. Each test runs on its own thread.
    static THREAD_LOG: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct ThreadLog;

impl std::io::Write for ThreadLog {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        THREAD_LOG.with_borrow_mut(|log| log.extend_from_slice(line));
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Runs `turn` and returns its result with the lines it wrote to the log.
///
/// The subscriber is process-wide. With a subscriber for one thread, a test on
/// another thread can reach the same log call first, and tracing then turns
/// this call off for the whole process.
pub(crate) async fn logged<T>(turn: impl std::future::Future<Output = T>) -> (T, String) {
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(|| ThreadLog)
            .init();
    });
    THREAD_LOG.take();
    let result = turn.await;
    let log = String::from_utf8(THREAD_LOG.take()).expect("log text");
    (result, log)
}

/// The log holds the error one time, whole, and names the model.
fn assert_rejection_logged(log: &str) {
    let rows: Vec<&str> = log
        .lines()
        .filter(|row| row.contains("req_example0001"))
        .collect();
    assert_eq!(rows.len(), 1, "log:\n{log}");
    assert!(rows[0].contains("test-model"), "no model: {}", rows[0]);
}

#[tokio::test]
async fn stream_error_that_is_not_retried_is_logged() {
    let r = rig(
        FakeProvider::new(
            Chat::Hang,
            Box::new(|_| chunks(vec![Err(AgentError::LlmApi(REJECTED.into()))])),
        ),
        |_| {},
    );

    let (result, log) = logged(
        r.agent
            .run_stream(vec![Message::user("hi")], None, noop_sink()),
    )
    .await;

    result.expect_err("a rejected request ends the turn");
    assert_eq!(r.provider.stream_calls(), 1, "a 400 is not retried");
    assert_rejection_logged(&log);
}

#[tokio::test]
async fn request_error_is_logged_with_its_request_id() {
    let r = rig(
        FakeProvider::new(Chat::Fail(REJECTED), Box::new(|_| silent_stream())),
        |_| {},
    );

    let (result, log) = logged(r.agent.run(vec![Message::user("hi")], None)).await;

    result.expect_err("a rejected request ends the turn");
    assert_rejection_logged(&log);
}

fn thinking_chunk(text: &str) -> StreamChunk {
    StreamChunk {
        delta: Some(StreamDelta {
            content: None,
            tool_calls: None,
            extra: Some(serde_json::json!({ "thinking": text, "marker": "kept" })),
        }),
        finish_reason: None,
        usage: None,
    }
}

/// A sink that keeps the `extra` of every chunk that has one.
fn extra_sink() -> (
    Arc<Mutex<Vec<Value>>>,
    Option<Box<dyn Fn(StreamChunk) + Send + Sync>>,
) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let cb: Box<dyn Fn(StreamChunk) + Send + Sync> = Box::new(move |chunk: StreamChunk| {
        if let Some(extra) = chunk.delta.and_then(|d| d.extra) {
            sink.lock().expect("extra lock").push(extra);
        }
    });
    (seen, Some(cb))
}

/// Put callbacks on the agent of `r`; `make` may take what it needs from the agent.
fn with_callbacks(r: Rig, make: impl FnOnce(&AgentLoop) -> AgentCallbacks) -> Rig {
    let callbacks = make(&r.agent);
    Rig {
        agent: r.agent.with_callbacks(callbacks),
        ..r
    }
}

/// `on_stream_delta` and `on_thinking` callbacks that collect what they get.
fn collecting_callbacks() -> (Arc<Mutex<String>>, Arc<Mutex<String>>, AgentCallbacks) {
    let deltas = Arc::new(Mutex::new(String::new()));
    let thoughts = Arc::new(Mutex::new(String::new()));
    let (delta_sink, thought_sink) = (deltas.clone(), thoughts.clone());
    let callbacks = AgentCallbacks {
        on_stream_delta: Some(Box::new(move |text| {
            delta_sink.lock().expect("delta lock").push_str(text);
        })),
        on_thinking: Some(Box::new(move |text| {
            thought_sink.lock().expect("thought lock").push_str(text);
        })),
        ..AgentCallbacks::default()
    };
    (deltas, thoughts, callbacks)
}

fn assert_calls_are_complete_and_answered(messages: &[Message]) {
    for (i, m) in messages.iter().enumerate() {
        for tc in m.tool_calls.iter().flatten() {
            assert!(
                serde_json::from_str::<Value>(&tc.function.arguments).is_ok(),
                "tool call {} has half-written arguments: {:?}",
                tc.id,
                tc.function.arguments
            );
            assert!(
                messages[i + 1..].iter().any(|n| n.role == MessageRole::Tool
                    && n.tool_call_id.as_deref() == Some(tc.id.as_str())),
                "tool call {} has no result",
                tc.id
            );
        }
    }
}

async fn silent_stream_interrupt(activity_secs: u64) {
    let r = rig(
        FakeProvider::new(Chat::Hang, Box::new(|_| silent_stream())),
        |c| {
            c.stream_activity_interval_secs = activity_secs;
        },
    );
    interrupt_later(&r.agent, 150);

    let result = tokio::time::timeout(
        END_WITHIN,
        r.agent
            .run_stream(vec![Message::user("hi")], None, noop_sink()),
    )
    .await
    .expect("an interrupt must end a stream that sends nothing")
    .expect("an interrupt is a result, not an error");

    assert!(result.interrupted);
    assert!(!r.agent.interrupt.is_interrupted(), "interrupt is taken");
}

#[tokio::test]
async fn silent_stream_ends_on_interrupt_with_activity_timer() {
    silent_stream_interrupt(12).await;
}

#[tokio::test]
async fn silent_stream_ends_on_interrupt_without_activity_timer() {
    silent_stream_interrupt(0).await;
}

#[tokio::test]
async fn thoughts_of_an_interrupted_answer_reach_the_next_request() {
    let r = rig(
        FakeProvider::new(
            Chat::Hang,
            Box::new(|n| {
                if n == 1 {
                    futures::stream::iter(vec![Ok(thinking_chunk("check the lock first"))])
                        .chain(futures::stream::pending())
                        .boxed()
                } else {
                    chunks(vec![Ok(text_chunk("done")), Ok(stop_chunk())])
                }
            }),
        ),
        |_| {},
    );
    interrupt_later(&r.agent, 150);

    let first = tokio::time::timeout(
        END_WITHIN,
        r.agent
            .run_stream(vec![Message::user("hi")], None, noop_sink()),
    )
    .await
    .expect("an interrupt must end the stream")
    .expect("an interrupt is a result, not an error");
    assert!(first.interrupted);

    let mut history = first.messages;
    history.push(Message::user("go on"));
    tokio::time::timeout(END_WITHIN, r.agent.run_stream(history, None, noop_sink()))
        .await
        .expect("the second turn ends")
        .expect("the second turn works");

    let request = r.provider.seen.lock().expect("seen lock").last().cloned();
    assert!(
        request.expect("a request").iter().any(|m| {
            m.role == MessageRole::Assistant
                && m.content
                    .as_deref()
                    .is_some_and(|c| c.contains("check the lock first"))
        }),
        "the thought of the interrupted answer is not in the request"
    );
}

/// A Claude model gets the last step of the turn, not the thought. The thought stays in a
/// file for the owner.
#[tokio::test]
async fn a_claude_model_gets_the_last_step_and_not_the_thought() {
    let main: fn(&mut AgentConfig) = |c| c.model = "claude-test".into();
    let fallback: fn(&mut AgentConfig) = |c| c.retry.fallback_model = Some("claude-test".into());
    for tune in [main, fallback] {
        let r = rig(
            FakeProvider::new(
                Chat::Hang,
                Box::new(|n| {
                    if n == 1 {
                        futures::stream::iter(vec![Ok(thinking_chunk("check the lock first"))])
                            .chain(futures::stream::pending())
                            .boxed()
                    } else {
                        chunks(vec![Ok(text_chunk("done")), Ok(stop_chunk())])
                    }
                }),
            ),
            |c| {
                tune(c);
                c.session_id = Some("chat-1".into());
            },
        );
        let mut call = Message::assistant("");
        call.tool_calls = Some(vec![hermes_core::ToolCall {
            id: "call_1".into(),
            function: hermes_core::FunctionCall {
                name: "terminal".into(),
                arguments: r#"{"command":"cargo test"}"#.into(),
            },
        }]);
        interrupt_later(&r.agent, 150);
        let first = tokio::time::timeout(
            END_WITHIN,
            r.agent.run_stream(
                vec![
                    Message::user("hi"),
                    call,
                    Message::tool_result("call_1", "ok"),
                ],
                None,
                noop_sink(),
            ),
        )
        .await
        .expect("an interrupt must end the stream")
        .expect("an interrupt is a result, not an error");
        assert!(first.interrupted);

        let mut history = first.messages;
        history.push(Message::user("go on"));
        tokio::time::timeout(END_WITHIN, r.agent.run_stream(history, None, noop_sink()))
            .await
            .expect("the second turn ends")
            .expect("the second turn works");

        let seen = r.provider.seen.lock().expect("seen lock").last().cloned();
        let request = seen.expect("a request");
        let texts: Vec<&str> = request
            .iter()
            .filter_map(|m| m.content.as_deref())
            .collect();
        assert!(
            !texts.iter().any(|t| t.contains("check the lock first")),
            "the thought is in the request: {texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|t| t.contains("[Before the interrupt: terminal cargo test]")),
            "no note about the last step: {texts:?}"
        );
        let kept = std::fs::read_to_string(r._home.path().join("interrupted/chat-1.md"))
            .expect("the file with the thought");
        assert!(kept.contains("check the lock first"), "{kept}");
    }
}

#[tokio::test]
async fn interrupt_during_silence_keeps_the_text_shown_so_far() {
    let r = rig(
        FakeProvider::new(
            Chat::Hang,
            Box::new(|_| {
                futures::stream::iter(vec![Ok(text_chunk("Hello"))])
                    .chain(futures::stream::pending())
                    .boxed()
            }),
        ),
        |_| {},
    );

    let result = tokio::time::timeout(
        END_WITHIN,
        r.agent.run_stream(
            vec![Message::user("hi")],
            None,
            interrupt_on_first_chunk(&r.agent),
        ),
    )
    .await
    .expect("an interrupt must end a stream that went silent")
    .expect("an interrupt is a result, not an error");

    assert!(result.interrupted);
    let last = result.messages.last().expect("messages");
    assert_eq!(last.role, MessageRole::Assistant);
    assert_eq!(last.content.as_deref(), Some("Hello"));
}

#[tokio::test]
async fn interrupt_drops_half_written_tool_call_and_next_request_is_valid() {
    let r = rig(
        FakeProvider::new(
            Chat::Fail("non-stream path must not run"),
            Box::new(|n| match n {
                1 => chunks(vec![
                    Ok(tool_chunk("{\"path\": \"a.tx")),
                    Ok(text_chunk(" more")),
                ]),
                _ => chunks(vec![Ok(text_chunk("ok")), Ok(stop_chunk())]),
            }),
        ),
        |_| {},
    );

    let first = r
        .agent
        .run_stream(
            vec![Message::user("read a.txt")],
            None,
            interrupt_on_first_chunk(&r.agent),
        )
        .await
        .expect("interrupted run");
    assert!(first.interrupted);
    assert!(
        first.messages.iter().all(|m| m.tool_calls.is_none()),
        "a tool call cut off by the interrupt stays in the history"
    );
    assert_calls_are_complete_and_answered(&first.messages);

    let mut history = first.messages.clone();
    history.push(Message::user("go on"));
    let second = r
        .agent
        .run_stream(history, None, noop_sink())
        .await
        .expect("next turn");
    assert!(!second.interrupted);
    let seen = r.provider.seen.lock().expect("seen lock");
    assert_eq!(seen.len(), 2);
    assert_calls_are_complete_and_answered(&seen[1]);
}

#[tokio::test]
async fn hanging_non_stream_request_ends_on_interrupt() {
    let r = rig(
        FakeProvider::new(Chat::Hang, Box::new(|_| silent_stream())),
        |_| {},
    );
    interrupt_later(&r.agent, 150);

    let result = tokio::time::timeout(END_WITHIN, r.agent.run(vec![Message::user("hi")], None))
        .await
        .expect("an interrupt must end a request that never answers")
        .expect("an interrupt is a result, not an error");

    assert!(result.interrupted);
    assert_eq!(r.provider.chat_calls(), 1);
}

#[tokio::test]
async fn interrupt_ends_stream_retry_backoff() {
    let r = rig(
        FakeProvider::new(
            Chat::Hang,
            Box::new(|_| {
                chunks(vec![Err(AgentError::LlmApi(
                    "HTTP 503 Service Unavailable".into(),
                ))])
            }),
        ),
        |c| {
            c.retry.base_delay_ms = 60_000;
            c.retry.max_delay_ms = 60_000;
        },
    );
    interrupt_later(&r.agent, 150);

    let result = tokio::time::timeout(
        END_WITHIN,
        r.agent
            .run_stream(vec![Message::user("hi")], None, noop_sink()),
    )
    .await
    .expect("an interrupt must end the wait before the stream retry")
    .expect("an interrupt is a result, not an error");

    assert!(result.interrupted);
    assert_eq!(r.provider.stream_calls(), 1, "no retry after the interrupt");
}

#[tokio::test]
async fn interrupt_ends_non_stream_retry_backoff() {
    let r = rig(
        FakeProvider::new(
            Chat::Fail("HTTP 503 Service Unavailable"),
            Box::new(|_| silent_stream()),
        ),
        |c| {
            c.retry.base_delay_ms = 60_000;
            c.retry.max_delay_ms = 60_000;
        },
    );
    interrupt_later(&r.agent, 150);

    let result = tokio::time::timeout(END_WITHIN, r.agent.run(vec![Message::user("hi")], None))
        .await
        .expect("an interrupt must end the wait before the request retry")
        .expect("an interrupt is a result, not an error");

    assert!(result.interrupted);
    assert_eq!(r.provider.chat_calls(), 1, "no retry after the interrupt");
}

#[tokio::test]
async fn interrupt_ends_compression_summary_request_and_keeps_history() {
    let r = rig(
        FakeProvider::new(Chat::Hang, Box::new(|_| silent_stream())),
        |_| {},
    );
    let threshold = r.agent.build_token_compressor().await.threshold_tokens() as usize;
    // About 1.3 times the compression threshold, ending on a user message.
    let count = (threshold * 13 / 10 / 1000).max(30) | 1;
    let history: Vec<Message> = (0..count)
        .map(|i| {
            let text = format!("turn {i} {}", "x".repeat(4000));
            if i % 2 == 0 {
                Message::user(&text)
            } else {
                Message::assistant(&text)
            }
        })
        .collect();
    interrupt_later(&r.agent, 150);

    let result = tokio::time::timeout(END_WITHIN, r.agent.run(history.clone(), None))
        .await
        .expect("an interrupt must end the summary request of the compression")
        .expect("an interrupt is a result, not an error");

    assert!(result.interrupted);
    assert_eq!(r.provider.chat_calls(), 1, "only the summary request ran");
    assert!(
        !result.messages.iter().any(|m| m
            .content
            .as_deref()
            .is_some_and(|c| c.starts_with(crate::compression::SUMMARY_PREFIX))),
        "the history must stay uncompressed"
    );
    assert_eq!(result.messages.len(), history.len() + 1, "system + history");
}

#[tokio::test]
async fn stream_error_after_shown_text_is_retried_as_stream_without_repeating_text() {
    let r = rig(
        FakeProvider::new(
            Chat::Fail("non-stream path must not run"),
            Box::new(|n| match n {
                1 => chunks(vec![
                    Ok(text_chunk("Hello wor")),
                    Err(AgentError::LlmApi("HTTP 503 Service Unavailable".into())),
                ]),
                _ => chunks(vec![Ok(text_chunk("Hello world")), Ok(stop_chunk())]),
            }),
        ),
        |_| {},
    );
    let (shown, sink) = collecting_sink();

    let result = r
        .agent
        .run_stream(vec![Message::user("hi")], None, sink)
        .await;

    let result = result.expect("a stream error after shown text is retried");
    assert_eq!(r.provider.stream_calls(), 2);
    assert_eq!(r.provider.chat_calls(), 0, "the retry must stream");
    assert_eq!(*shown.lock().expect("shown lock"), "Hello world");
    let last = result.messages.last().expect("messages");
    assert_eq!(last.content.as_deref(), Some("Hello world"));
    let rows = r.statuses.lock().expect("status lock");
    assert!(
        rows.iter()
            .any(|(kind, msg)| kind == "lifecycle" && msg.contains("retry") && msg.contains("503")),
        "retry notice missing: {rows:?}"
    );
}

#[test]
fn shown_text_lets_through_only_what_the_consumer_has_not_seen() {
    let mut shown = ShownText::default();
    assert_eq!(shown.unseen("Привет, "), "Привет, ");
    assert_eq!(shown.unseen("ми"), "ми");

    // The retry repeats the text, in other chunk sizes, then goes on.
    shown.next_attempt();
    assert_eq!(shown.unseen("Привет"), "");
    assert_eq!(shown.unseen(", мир"), "р");
    assert_eq!(shown.unseen("!"), "!");
    assert_eq!(shown.text, "Привет, мир!");

    // A retry that says something else is shown whole after a break (see
    // `shown_text_*` tests below); this is the old "from the first difference".
    shown.next_attempt();
    assert_eq!(shown.unseen("Привет, всем"), "\n\nПривет, всем");
}

#[test]
fn shown_text_breaks_and_restarts_when_a_retry_says_something_else() {
    let mut shown = ShownText::default();
    assert_eq!(shown.unseen("I'll check the file"), "I'll check the file");

    shown.next_attempt();
    assert_eq!(
        shown.unseen("I will check the file."),
        "\n\nI will check the file."
    );
    assert_eq!(shown.text, "I will check the file.", "one attempt, no mix");
    // The rest of the attempt goes through as it comes.
    assert_eq!(shown.unseen(" Done."), " Done.");
    assert_eq!(shown.text, "I will check the file. Done.");
}

#[test]
fn shown_text_divergence_in_the_middle_of_a_delta_carries_the_matched_part() {
    let mut shown = ShownText::default();
    shown.unseen("Hello world");

    shown.next_attempt();
    // The first delta repeats the shown text, the second leaves it.
    assert_eq!(shown.unseen("Hello "), "");
    assert_eq!(shown.unseen("there"), "\n\nHello there");
    assert_eq!(shown.text, "Hello there");
    assert_eq!(shown.unseen("!"), "!");

    // A divergence inside one delta, and a third attempt that repeats the second.
    shown.next_attempt();
    assert_eq!(shown.unseen("Hello there!"), "");
    shown.next_attempt();
    assert_eq!(shown.unseen("Hello th"), "");
    assert_eq!(shown.unseen("ose"), "\n\nHello those");
    assert_eq!(shown.text, "Hello those");
}

#[test]
fn shown_text_divergence_at_a_russian_letter_cuts_on_a_char_boundary() {
    let mut shown = ShownText::default();
    shown.unseen("Привет, мир");

    shown.next_attempt();
    assert_eq!(shown.unseen("Привет, мор"), "\n\nПривет, мор");
    assert_eq!(shown.text, "Привет, мор");
    assert_eq!(shown.unseen("е"), "е");
    assert_eq!(shown.text, "Привет, море");
}

#[test]
fn shown_text_adds_no_break_for_the_first_attempt_or_after_no_shown_text() {
    let mut shown = ShownText::default();
    assert_eq!(shown.unseen("ok"), "ok");

    // A retry that goes on from the shown text is not a divergence.
    shown.next_attempt();
    assert_eq!(shown.unseen("ok, then more"), ", then more");

    // A retry after an attempt that showed nothing starts without a break.
    let mut nothing = ShownText::default();
    nothing.next_attempt();
    assert_eq!(nothing.unseen("fresh"), "fresh");
    assert_eq!(nothing.text, "fresh");
}

#[tokio::test]
async fn empty_stream_answer_retry_stays_a_stream() {
    let r = rig(
        FakeProvider::new(
            Chat::Fail("non-stream path must not run"),
            Box::new(|n| match n {
                1 => chunks(vec![Ok(stop_chunk())]),
                _ => chunks(vec![Ok(text_chunk("ok")), Ok(stop_chunk())]),
            }),
        ),
        |_| {},
    );
    let (shown, sink) = collecting_sink();

    let result = r
        .agent
        .run_stream(vec![Message::user("hi")], None, sink)
        .await
        .expect("the retry of an empty answer succeeds");

    assert_eq!(r.provider.stream_calls(), 2);
    assert_eq!(r.provider.chat_calls(), 0, "the retry must stream");
    assert_eq!(*shown.lock().expect("shown lock"), "ok");
    let last = result.messages.last().expect("messages");
    assert_eq!(last.content.as_deref(), Some("ok"));
}

#[tokio::test]
async fn retry_with_other_text_shows_a_break_then_the_whole_new_text() {
    let r = rig(
        FakeProvider::new(
            Chat::Fail("non-stream path must not run"),
            Box::new(|n| match n {
                1 => chunks(vec![
                    Ok(text_chunk("I'll check the file")),
                    Err(AgentError::LlmApi("HTTP 503 Service Unavailable".into())),
                ]),
                _ => chunks(vec![
                    Ok(text_chunk("I will check the file.")),
                    Ok(stop_chunk()),
                ]),
            }),
        ),
        |_| {},
    );
    let (deltas, _thoughts, callbacks) = collecting_callbacks();
    let r = with_callbacks(r, |_| callbacks);
    let (shown, sink) = collecting_sink();

    let result = r
        .agent
        .run_stream(vec![Message::user("hi")], None, sink)
        .await
        .expect("a stream error after shown text is retried");

    assert_eq!(r.provider.stream_calls(), 2);
    let expected = "I'll check the file\n\nI will check the file.";
    assert_eq!(*shown.lock().expect("shown lock"), expected);
    assert_eq!(
        *deltas.lock().expect("delta lock"),
        expected,
        "on_chunk and on_stream_delta get the same text"
    );
    let last = result.messages.last().expect("messages");
    assert_eq!(last.content.as_deref(), Some("I will check the file."));
}

#[tokio::test]
async fn interrupt_in_backoff_after_a_diverged_retry_keeps_only_the_last_attempt() {
    let r = rig(
        FakeProvider::new(
            Chat::Fail("non-stream path must not run"),
            Box::new(|n| match n {
                1 => chunks(vec![
                    Ok(text_chunk("I'll check the file")),
                    Err(AgentError::LlmApi("HTTP 503 Service Unavailable".into())),
                ]),
                2 => chunks(vec![
                    Ok(text_chunk("I will check")),
                    Err(AgentError::LlmApi("HTTP 503 Service Unavailable".into())),
                ]),
                _ => silent_stream(),
            }),
        ),
        |_| {},
    );
    // The interrupt comes in the backoff after the second failed attempt.
    let r = with_callbacks(r, |agent| {
        let ctrl = agent.interrupt.clone();
        let notices = AtomicU32::new(0);
        AgentCallbacks {
            status_callback: Some(Arc::new(move |_kind, message| {
                if message.contains("LLM API retry")
                    && notices.fetch_add(1, Ordering::SeqCst) + 1 == 2
                {
                    ctrl.interrupt(None);
                }
            })),
            ..AgentCallbacks::default()
        }
    });
    let (shown, sink) = collecting_sink();

    let result = tokio::time::timeout(
        END_WITHIN,
        r.agent.run_stream(vec![Message::user("hi")], None, sink),
    )
    .await
    .expect("the interrupt must end the backoff")
    .expect("an interrupt is a result, not an error");

    assert!(result.interrupted);
    assert_eq!(r.provider.stream_calls(), 2, "no retry after the interrupt");
    let last = result.messages.last().expect("messages");
    assert_eq!(last.role, MessageRole::Assistant);
    assert_eq!(
        last.content.as_deref(),
        Some("I will check"),
        "the partial answer is the text of one attempt, not a mix"
    );
    assert_eq!(
        *shown.lock().expect("shown lock"),
        "I'll check the file\n\nI will check"
    );
}

/// The thinking the consumer got through `on_chunk`, in order.
fn thinking_seen(extras: &[Value]) -> String {
    extras
        .iter()
        .filter_map(|extra| extra.get("thinking").and_then(Value::as_str))
        .collect()
}

#[tokio::test]
async fn retry_does_not_show_the_same_reasoning_twice() {
    let r = rig(
        FakeProvider::new(
            Chat::Fail("non-stream path must not run"),
            Box::new(|n| match n {
                1 => chunks(vec![
                    Ok(thinking_chunk("Let me look")),
                    Err(AgentError::LlmApi("HTTP 529 overloaded".into())),
                ]),
                _ => chunks(vec![
                    Ok(thinking_chunk("Let me look")),
                    Ok(text_chunk("ok")),
                    Ok(stop_chunk()),
                ]),
            }),
        ),
        |_| {},
    );
    let (_deltas, thoughts, callbacks) = collecting_callbacks();
    let r = with_callbacks(r, |_| callbacks);
    let (extras, sink) = extra_sink();

    let result = r
        .agent
        .run_stream(vec![Message::user("hi")], None, sink)
        .await
        .expect("an overloaded stream is retried");

    assert_eq!(r.provider.stream_calls(), 2);
    let extras = extras.lock().expect("extra lock");
    assert_eq!(thinking_seen(&extras), "Let me look", "on_chunk: once");
    assert_eq!(
        *thoughts.lock().expect("thought lock"),
        "Let me look",
        "on_thinking: once"
    );
    assert!(
        extras
            .iter()
            .all(|extra| extra.get("marker") == Some(&Value::from("kept"))),
        "the other keys of `extra` stay: {extras:?}"
    );
    let last = result.messages.last().expect("messages");
    assert_eq!(
        last.reasoning_content.as_deref(),
        Some("Let me look"),
        "the message keeps the full reasoning of the successful attempt"
    );
}

#[tokio::test]
async fn retry_with_other_reasoning_shows_a_break_then_the_whole_new_reasoning() {
    let r = rig(
        FakeProvider::new(
            Chat::Fail("non-stream path must not run"),
            Box::new(|n| match n {
                1 => chunks(vec![
                    Ok(thinking_chunk("Let me look")),
                    Err(AgentError::LlmApi("HTTP 529 overloaded".into())),
                ]),
                _ => chunks(vec![
                    Ok(thinking_chunk("Let me read")),
                    Ok(text_chunk("ok")),
                    Ok(stop_chunk()),
                ]),
            }),
        ),
        |_| {},
    );
    let (_deltas, thoughts, callbacks) = collecting_callbacks();
    let r = with_callbacks(r, |_| callbacks);
    let (extras, sink) = extra_sink();

    let result = r
        .agent
        .run_stream(vec![Message::user("hi")], None, sink)
        .await
        .expect("an overloaded stream is retried");

    let expected = "Let me look\n\nLet me read";
    assert_eq!(thinking_seen(&extras.lock().expect("extra lock")), expected);
    assert_eq!(*thoughts.lock().expect("thought lock"), expected);
    let last = result.messages.last().expect("messages");
    assert_eq!(last.reasoning_content.as_deref(), Some("Let me read"));
}
