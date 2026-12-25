//! How a turn ends and what goes into its requests: thought-only and cut answers, tool order,
//! finish reasons, the fallback model, the message time and the turn limit. Each scripted answer
//! serves the plain and the streaming loop.

use std::collections::VecDeque;

use futures::stream::BoxStream;
use hermes_core::{FunctionCall, FunctionCallDelta, JsonSchema, StreamDelta, ToolCallDelta};

use super::*;

type Answer = Result<LlmResponse, AgentError>;

/// One request as the provider got it.
#[derive(Clone)]
struct Seen {
    messages: Vec<Message>,
    model: Option<String>,
}

struct Scripted {
    script: Mutex<VecDeque<Answer>>,
    /// Answer for a request the script has nothing for.
    rest: Answer,
    seen: Mutex<Vec<Seen>>,
}

impl Scripted {
    fn take(&self, messages: &[Message], model: Option<&str>) -> Answer {
        self.seen.lock().expect("seen lock").push(Seen {
            messages: messages.to_vec(),
            model: model.map(str::to_string),
        });
        let next = self.script.lock().expect("script lock").pop_front();
        next.unwrap_or_else(|| match &self.rest {
            Ok(response) => Ok(response.clone()),
            Err(error) => Err(AgentError::LlmApi(error.to_string())),
        })
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("seen lock").clone()
    }
}

#[async_trait::async_trait]
impl LlmProvider for Scripted {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.take(messages, model)
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        let items = match self.take(messages, model) {
            Ok(response) => chunks_of(response).into_iter().map(Ok).collect(),
            Err(error) => vec![Err(error)],
        };
        futures::stream::iter(items).boxed()
    }
}

fn delta(
    content: Option<String>,
    tool_calls: Option<Vec<ToolCallDelta>>,
    thinking: Option<String>,
) -> StreamChunk {
    StreamChunk {
        delta: Some(StreamDelta {
            content,
            tool_calls,
            extra: thinking.map(|t| serde_json::json!({ "thinking": t })),
        }),
        finish_reason: None,
        usage: None,
    }
}

fn chunks_of(response: LlmResponse) -> Vec<StreamChunk> {
    let message = response.message;
    let mut chunks = Vec::new();
    if let Some(thought) = message.reasoning_content {
        chunks.push(delta(None, None, Some(thought)));
    }
    if let Some(text) = message.content.filter(|t| !t.is_empty()) {
        chunks.push(delta(Some(text), None, None));
    }
    if let Some(calls) = message.tool_calls {
        let deltas = calls
            .into_iter()
            .enumerate()
            .map(|(index, call)| ToolCallDelta {
                index: index as u32,
                id: Some(call.id),
                function: Some(FunctionCallDelta {
                    name: Some(call.function.name),
                    arguments: Some(call.function.arguments),
                }),
            })
            .collect();
        chunks.push(delta(None, Some(deltas), None));
    }
    chunks.push(StreamChunk {
        delta: None,
        finish_reason: response.finish_reason,
        usage: response.usage,
    });
    chunks
}

fn answer(message: Message, finish_reason: &str) -> Answer {
    Ok(LlmResponse {
        message,
        usage: None,
        model: "test-model".into(),
        finish_reason: Some(finish_reason.into()),
    })
}

fn text(body: &str, finish_reason: &str) -> Answer {
    answer(Message::assistant(body), finish_reason)
}

/// An answer that holds only reasoning.
fn thought(body: &str, finish_reason: &str) -> Answer {
    let mut message = Message::assistant("");
    message.content = None;
    message.reasoning_content = Some(body.into());
    answer(message, finish_reason)
}

fn call(id: &str, name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        function: FunctionCall {
            name: name.into(),
            arguments: arguments.to_string(),
        },
    }
}

fn calls(list: Vec<ToolCall>) -> Answer {
    answer(Message::assistant_with_tool_calls(None, list), "tool_calls")
}

struct Run {
    agent: AgentLoop,
    provider: Arc<Scripted>,
    _home: tempfile::TempDir,
}

fn run_with_tools(
    registry: ToolRegistry,
    script: Vec<Answer>,
    rest: Answer,
    tune: impl FnOnce(&mut AgentConfig),
) -> Run {
    let home = tempfile::tempdir().expect("tempdir");
    let mut config = AgentConfig {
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
    let provider = Arc::new(Scripted {
        script: Mutex::new(script.into()),
        rest,
        seen: Mutex::new(Vec::new()),
    });
    let agent = AgentLoop::new(config, Arc::new(registry), provider.clone());
    Run {
        agent,
        provider,
        _home: home,
    }
}

fn read_file_registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(
        "read_file",
        ToolSchema::new("read_file", "Read a file", JsonSchema::new("object")),
        Arc::new(|_args| Ok("file body".to_string())),
    );
    registry
}

fn run(script: Vec<Answer>) -> Run {
    run_with_tools(read_file_registry(), script, text("done", "stop"), |_| {})
}

impl Run {
    async fn turn(&self, stream: bool, history: Vec<Message>) -> Result<AgentResult, AgentError> {
        if stream {
            self.agent
                .run_stream(history, None, Some(Box::new(|_| {})))
                .await
        } else {
            self.agent.run(history, None).await
        }
    }

    async fn ask(&self, stream: bool) -> AgentResult {
        self.turn(stream, vec![Message::user("question")])
            .await
            .expect("turn")
    }
}

fn contents(messages: &[Message]) -> Vec<&str> {
    messages
        .iter()
        .map(|m| m.content.as_deref().unwrap_or(""))
        .collect()
}

fn last_content(messages: &[Message]) -> &str {
    messages
        .last()
        .and_then(|m| m.content.as_deref())
        .unwrap_or("")
}

// ---- thought-only answers --------------------------------------------------------------

#[tokio::test]
async fn a_thought_only_answer_gets_a_nudge_instead_of_the_same_request() {
    for stream in [false, true] {
        let run = run(vec![thought("hmm", "length"), text("the answer", "stop")]);
        let result = run.ask(stream).await;
        let seen = run.provider.seen();
        assert_eq!(seen.len(), 2, "stream={stream}");
        let nudge = last_content(&seen[1].messages);
        assert!(
            nudge.contains("only internal reasoning"),
            "stream={stream} second request ends with: {nudge}"
        );
        assert!(result.finished_naturally, "stream={stream}");
        assert!(result.error.is_none(), "stream={stream}");
        // The nudge is scaffolding of this turn, not a part of the chat.
        assert_eq!(
            contents(&result.messages)
                .iter()
                .filter(|c| c.contains("only internal reasoning"))
                .count(),
            0,
            "stream={stream}"
        );
        assert_eq!(
            last_content(&result.messages),
            "the answer",
            "stream={stream}"
        );
    }
}

#[tokio::test]
async fn thought_only_answers_end_the_turn_with_an_error() {
    for stream in [false, true] {
        let run = run_with_tools(
            read_file_registry(),
            Vec::new(),
            thought("still thinking", "stop"),
            |_| {},
        );
        let result = run.ask(stream).await;
        assert!(!result.finished_naturally, "stream={stream}");
        let error = result.error.as_deref().unwrap_or("");
        assert!(
            error.contains("only reasoning"),
            "stream={stream}: {error:?}"
        );
        let tries = run.provider.seen().len() as u32;
        assert_eq!(
            tries,
            AgentConfig::default().thinking_prefill_max_retries + 1,
            "stream={stream}"
        );
    }
}

// ---- answers cut by the output limit ---------------------------------------------------

#[tokio::test]
async fn an_answer_cut_by_the_output_limit_is_continued() {
    for stream in [false, true] {
        let run = run(vec![
            text("The first half, ", "length"),
            text("the rest.", "stop"),
        ]);
        let result = run.ask(stream).await;
        let seen = run.provider.seen();
        assert_eq!(seen.len(), 2, "stream={stream}");
        assert!(
            last_content(&seen[1].messages).contains("Continue exactly where you left off"),
            "stream={stream}: {}",
            last_content(&seen[1].messages)
        );
        assert!(result.finished_naturally, "stream={stream}");
        // The chat keeps one whole answer, without the continuation requests.
        assert_eq!(
            contents(&result.messages)
                .iter()
                .filter(|c| c.contains("half") || c.contains("Continue exactly"))
                .collect::<Vec<_>>(),
            vec![&"The first half, the rest."],
            "stream={stream}"
        );
    }
}

#[tokio::test]
async fn an_answer_that_stays_cut_keeps_the_text_and_ends_with_an_error() {
    for stream in [false, true] {
        let run = run_with_tools(
            read_file_registry(),
            Vec::new(),
            text("more ", "length"),
            |_| {},
        );
        let result = run.ask(stream).await;
        assert_eq!(
            run.provider.seen().len(),
            5,
            "1 request + 4 continuations, stream={stream}"
        );
        assert!(!result.finished_naturally, "stream={stream}");
        let error = result.error.as_deref().unwrap_or("");
        assert!(error.contains("truncated"), "stream={stream}: {error:?}");
        assert_eq!(
            last_content(&result.messages),
            "more more more more more ",
            "stream={stream}"
        );
    }
}

// ---- tool order ------------------------------------------------------------------------

/// `patch` rewrites one file in two steps with a pause between them, as a slow
/// writer does; `read_file` returns the file.
fn file_registry(path: std::path::PathBuf) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    let target = path.clone();
    registry.register(
        "patch",
        ToolSchema::new("patch", "Patch the file", JsonSchema::new("object")),
        Arc::new(move |args| {
            let body = std::fs::read_to_string(&target).expect("read");
            std::thread::sleep(Duration::from_millis(60));
            let word = args["word"].as_str().expect("word");
            std::fs::write(&target, body.replace(word, &word.to_uppercase())).expect("write");
            Ok("patched".to_string())
        }),
    );
    registry.register(
        "read_file",
        ToolSchema::new("read_file", "Read the file", JsonSchema::new("object")),
        Arc::new(move |_| Ok(std::fs::read_to_string(&path).expect("read"))),
    );
    registry
}

fn tool_results(messages: &[Message]) -> Vec<(&str, &str)> {
    messages
        .iter()
        .filter(|m| m.role == MessageRole::Tool)
        .map(|m| {
            (
                m.tool_call_id.as_deref().unwrap_or(""),
                m.content.as_deref().unwrap_or(""),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_patches_of_one_file_are_both_applied() {
    for stream in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "alpha beta").expect("write");
        let run = run_with_tools(
            file_registry(file.clone()),
            vec![
                calls(vec![
                    call("c1", "patch", serde_json::json!({"word": "alpha"})),
                    call("c2", "patch", serde_json::json!({"word": "beta"})),
                    call("c3", "read_file", serde_json::json!({})),
                ]),
                text("done", "stop"),
            ],
            text("done", "stop"),
            |_| {},
        );
        let result = run.ask(stream).await;
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            "ALPHA BETA",
            "stream={stream}"
        );
        let read = tool_results(&result.messages)[2];
        assert!(
            read.1.starts_with("ALPHA BETA"),
            "stream={stream}: {read:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_results_follow_the_order_of_the_calls() {
    for stream in [false, true] {
        let mut registry = ToolRegistry::new();
        registry.register(
            "web_search",
            ToolSchema::new("web_search", "Search", JsonSchema::new("object")),
            Arc::new(|args| {
                std::thread::sleep(Duration::from_millis(args["ms"].as_u64().unwrap_or(0)));
                Ok("found".to_string())
            }),
        );
        let run = run_with_tools(
            registry,
            vec![
                calls(vec![
                    call("slow", "web_search", serde_json::json!({"ms": 80})),
                    call("fast", "web_search", serde_json::json!({"ms": 0})),
                ]),
                text("done", "stop"),
            ],
            text("done", "stop"),
            |_| {},
        );
        let result = run.ask(stream).await;
        let ids: Vec<&str> = tool_results(&result.messages).iter().map(|r| r.0).collect();
        assert_eq!(ids, ["slow", "fast"], "stream={stream}");
    }
}

// ---- finish reason ---------------------------------------------------------------------

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn run_once(stream: bool) {
    run(vec![text("warm-up", "stop")]).ask(stream).await;
}

#[tokio::test]
async fn the_finish_reason_is_logged_and_kept_in_the_message() {
    for stream in [false, true] {
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        // A test thread without a subscriber can register the log line first and
        // cache it as disabled: register it here, then rebuild the cache.
        run_once(stream).await;
        tracing::callsite::rebuild_interest_cache();
        log.0.lock().expect("log lock").clear();
        let run = run(vec![text("half ", "length"), text("end", "stop")]);
        let result = run.ask(stream).await;
        let lines = String::from_utf8(log.0.lock().expect("log lock").clone()).expect("utf8");
        assert!(
            lines.contains("finish_reason=\"length\""),
            "stream={stream} log: {lines}"
        );
        let last = result.messages.last().expect("answer");
        assert_eq!(
            last.finish_reason.as_deref(),
            Some("stop"),
            "stream={stream}"
        );
    }
}

// ---- fallback model --------------------------------------------------------------------

#[tokio::test]
async fn the_fallback_model_answers_after_the_retries() {
    for stream in [false, true] {
        let down = || Err(AgentError::LlmApi("500 internal server error".into()));
        let run = run_with_tools(
            read_file_registry(),
            vec![
                down(),
                down(),
                down(),
                down(),
                text("from the spare", "stop"),
            ],
            text("unexpected", "stop"),
            |c| {
                c.retry.max_retries = 3;
                c.retry.fallback_model = Some("spare-model".into());
            },
        );
        let result = run
            .turn(stream, vec![Message::user("question")])
            .await
            .unwrap_or_else(|e| panic!("stream={stream}: {e}"));
        assert_eq!(
            last_content(&result.messages),
            "from the spare",
            "stream={stream}"
        );
        let last = run.provider.seen().pop().expect("requests");
        assert_eq!(
            last.model.as_deref(),
            Some("spare-model"),
            "stream={stream}"
        );
    }
}

// ---- message time ----------------------------------------------------------------------

#[tokio::test]
async fn the_user_message_carries_the_time_and_the_system_prompt_stays_the_same() {
    for stream in [false, true] {
        let run = run(vec![
            calls(vec![call(
                "c1",
                "read_file",
                serde_json::json!({"path": "a"}),
            )]),
            text("first", "stop"),
            text("second", "stop"),
        ]);
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let first = run.ask(stream).await;
        let mut history = first.messages.clone();
        history.push(Message::user("and now?"));
        let second = run.turn(stream, history).await.expect("turn");

        let seen = run.provider.seen();
        let question = |request: &Seen, needle: &str| -> String {
            request
                .messages
                .iter()
                .filter(|m| m.role == MessageRole::User)
                .filter_map(|m| m.content.clone())
                .find(|c| c.ends_with(needle))
                .unwrap_or_default()
        };
        let asked = question(&seen[0], "question");
        assert!(
            asked.starts_with('[') && asked.contains(&today) && asked.contains(':'),
            "stream={stream}: {asked:?}"
        );
        // The same message keeps the same bytes, so the prompt cache holds.
        assert_eq!(question(&seen[1], "question"), asked, "stream={stream}");
        assert_eq!(question(&seen[2], "question"), asked, "stream={stream}");
        assert!(
            question(&seen[2], "and now?").contains(&today),
            "stream={stream}"
        );
        let systems = |request: &Seen| -> Vec<String> {
            request
                .messages
                .iter()
                .filter(|m| m.role == MessageRole::System)
                .filter_map(|m| m.content.clone())
                .collect()
        };
        assert_eq!(
            systems(&seen[0])[0],
            systems(&seen[2])[0],
            "stream={stream}"
        );
        // What the chat shows and saves is the text the user typed.
        assert_eq!(
            contents(&second.messages)
                .iter()
                .filter(|c| c.ends_with("question"))
                .collect::<Vec<_>>(),
            vec![&"question"],
            "stream={stream}"
        );
    }
}

// ---- turn limit ------------------------------------------------------------------------

#[test]
fn there_is_no_turn_limit_by_default() {
    assert_eq!(AgentConfig::default().max_turns, u32::MAX);
    let parsed: AgentConfig = serde_json::from_value(serde_json::json!({})).unwrap_or_default();
    assert_eq!(parsed.max_turns, u32::MAX);
}

#[tokio::test]
async fn a_failed_summary_at_the_turn_limit_keeps_the_work() {
    for stream in [false, true] {
        let run = run_with_tools(
            read_file_registry(),
            vec![calls(vec![call(
                "c1",
                "read_file",
                serde_json::json!({"path": "a"}),
            )])],
            Err(AgentError::LlmApi("401 unauthorized".into())),
            |c| c.max_turns = 1,
        );
        let result = run
            .turn(stream, vec![Message::user("question")])
            .await
            .unwrap_or_else(|e| panic!("stream={stream}: the turn lost its work: {e}"));
        assert!(!result.finished_naturally, "stream={stream}");
        assert!(
            result.error.as_deref().unwrap_or("").contains("401"),
            "stream={stream}: {:?}",
            result.error
        );
        // The tool result carries the budget warning behind the file text.
        assert!(
            contents(&result.messages)
                .iter()
                .any(|c| c.starts_with("file body")),
            "stream={stream}"
        );
    }
}
