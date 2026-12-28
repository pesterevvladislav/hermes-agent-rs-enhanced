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
    tools: Vec<ToolSchema>,
}

struct Scripted {
    script: Mutex<VecDeque<Answer>>,
    /// Answer for a request the script has nothing for.
    rest: Answer,
    seen: Mutex<Vec<Seen>>,
}

impl Scripted {
    fn take(&self, messages: &[Message], tools: &[ToolSchema], model: Option<&str>) -> Answer {
        self.seen.lock().expect("seen lock").push(Seen {
            messages: messages.to_vec(),
            model: model.map(str::to_string),
            tools: tools.to_vec(),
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
        tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.take(messages, tools, model)
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        let items = match self.take(messages, tools, model) {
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

#[tokio::test]
async fn review_reuses_prompt_and_skips_turn_hook() {
    let run = run_with_tools(read_file_registry(), vec![], text("done", "stop"), |cfg| {
        let config = hermes_config::GatewayConfig {
            home_dir: cfg.hermes_home.clone(),
            hooks: serde_json::json!({"pre_llm_call":[{"command":r#"echo '{"decision":"block","reason":"veto"}'"#}]}),
            ..Default::default()
        };
        cfg.hooks = crate::shell_hooks::ShellHooks::load(&config);
    });
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
    run.agent.set_session("chat");
    let mut ctx = ContextManager::default_budget();
    ctx.add_message(Message::system("original"));
    ctx.add_message(Message::system("instructions"));
    ctx.add_message(Message::user("question"));
    ctx.add_message(Message::assistant("answer"));
    let schemas = vec![ToolSchema::new(
        "read_file",
        "Explicit read schema",
        JsonSchema::new("object"),
    )];
    run.agent.spawn_background_review(1, &ctx, true, &schemas);
    tokio::time::timeout(Duration::from_secs(3), async {
        while run.provider.seen().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let seen = run.provider.seen();
    assert_eq!(
        &contents(&seen[0].messages)[..4],
        &["original", "instructions", "question", "answer"]
    );
    assert_eq!(seen[0].messages.len(), 5);
    assert_eq!(seen[0].tools, schemas);
    let lines = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(lines.contains("session=review-chat"), "{lines}");
}

/// The prompt cache serves the review only when its request starts with the last request of the
/// chat: the same tools, the same roles and the same text.
#[tokio::test]
async fn the_review_request_starts_with_the_last_request_of_the_chat() {
    let json = |messages: &[Message]| serde_json::to_value(messages).unwrap();
    for stream in [true, false] {
        let mut registry = read_file_registry();
        registry.register(
            "skill_manage",
            ToolSchema::new("skill_manage", "Save a skill", JsonSchema::new("object")),
            Arc::new(|_args| Ok("skill saved".to_string())),
        );
        let run = run_with_tools(
            registry,
            vec![calls(vec![call("c1", "read_file", serde_json::json!({}))])],
            text("done", "stop"),
            |cfg| {
                cfg.skill_creation_nudge_interval = 1;
                cfg.background_review_enabled = true;
            },
        );
        run.agent.set_session("chat");
        run.turn(
            stream,
            vec![Message::system("instructions"), Message::user("question")],
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while run.provider.seen().len() < 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        let seen = run.provider.seen();
        let (chat, review) = (&seen[1], &seen[2]);
        assert_eq!(
            json(&review.messages[..chat.messages.len()]),
            json(&chat.messages),
            "stream={stream}"
        );
        assert_eq!(review.tools, chat.tools, "stream={stream}");
    }
}

/// The review works on a copy of the chat: a later message stays out of it, a tool call without
/// a result gets one, and a failed review reports nothing.
#[tokio::test]
async fn the_review_works_on_a_copy_and_reports_no_failure() {
    for answer in [refused(None), text("", "stop")] {
        let mut run = run_with_tools(read_file_registry(), vec![], answer, |cfg| {
            cfg.background_review_enabled = true;
        });
        let shown = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = shown.clone();
        run.agent.callbacks = Arc::new(AgentCallbacks {
            background_review_callback: Some(Arc::new(move |summary: &str| {
                log.lock().unwrap().push(summary.to_string());
            })),
            ..Default::default()
        });
        let holders = Arc::strong_count(&run.provider);
        let mut ctx = ContextManager::default_budget();
        ctx.add_message(Message::user("question"));
        // The start of a history that compression cut: the result of the call is gone.
        ctx.add_message(Message::assistant_with_tool_calls(
            None,
            vec![call("c1", "read_file", serde_json::json!({}))],
        ));
        ctx.add_message(Message::user("next question"));
        run.agent.spawn_background_review(1, &ctx, true, &[]);
        ctx.add_message(Message::user("message of the new turn"));
        // The review task holds the provider until it ends.
        tokio::time::timeout(Duration::from_secs(5), async {
            while Arc::strong_count(&run.provider) > holders {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();

        let seen = run.provider.seen();
        assert!(!seen.is_empty());
        for request in &seen {
            assert!(!contents(&request.messages).contains(&"message of the new turn"));
            assert!(request
                .messages
                .iter()
                .any(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some("c1")));
        }
        assert_eq!(*shown.lock().unwrap(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn turn_hook_runs_once_and_can_block() {
    for stream in [true, false] {
        for block in [false, true] {
            let run = run_with_tools(
                read_file_registry(),
                vec![thought("wait", "stop")],
                text("done", "stop"),
                |cfg| {
                    let mut config = hermes_config::GatewayConfig {
                        home_dir: cfg.hermes_home.clone(),
                        ..Default::default()
                    };
                    let reply = if block {
                        r#"{"decision":"block","reason":"veto"}"#
                    } else {
                        r#"{"context":"extra-marker"}"#
                    };
                    config.hooks =
                        serde_json::json!({"pre_llm_call":[{"command":format!("echo '{reply}'")}]});
                    cfg.hooks = crate::shell_hooks::ShellHooks::load(&config);
                    cfg.quiet_mode = !stream;
                },
            );
            let result = run.turn(stream, vec![Message::user("question")]).await;
            let seen = run.provider.seen();
            if block {
                assert!(result.err().unwrap().to_string().contains("veto"));
                assert!(seen.is_empty());
            } else {
                result.unwrap();
                assert_eq!(seen.len(), 2);
                for request in seen {
                    assert_eq!(
                        contents(&request.messages)
                            .join("")
                            .matches("extra-marker")
                            .count(),
                        1
                    );
                }
            }
        }
    }
}

/// A run whose turn hooks are `entries` of `pre_llm_call`.
fn run_with_turn_hooks(entries: serde_json::Value) -> Run {
    run_with_tools(
        read_file_registry(),
        Vec::new(),
        text("done", "stop"),
        |cfg| {
            let config = hermes_config::GatewayConfig {
                home_dir: cfg.hermes_home.clone(),
                hooks: serde_json::json!({ "pre_llm_call": entries }),
                ..Default::default()
            };
            cfg.hooks = crate::shell_hooks::ShellHooks::load(&config);
            cfg.session_id = Some("chat-1".into());
        },
    )
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_or_slow_turn_hook_does_not_stop_the_turn() {
    for stream in [true, false] {
        let run = run_with_turn_hooks(serde_json::json!([
            {"command": "sh -c 'echo failed >&2; exit 3'"},
            {"command": "/nonexistent/hook-command"},
            {"command": "sleep 20", "timeout": 1},
        ]));
        let result = run.ask(stream).await;
        assert!(!result.interrupted);
        let seen = run.provider.seen();
        assert_eq!(seen.len(), 1);
        let sent = contents(&seen[0].messages).pop().unwrap_or("");
        assert!(sent.ends_with("] question"), "{sent}");
    }
}

/// The hook gets the last message of the user and the id of the chat. Its text stays
/// once in the message it was made for and is not added to that message again.
#[cfg(unix)]
#[tokio::test]
async fn the_turn_hook_reads_the_new_message_and_its_text_is_not_repeated() {
    for stream in [true, false] {
        let dir = tempfile::tempdir().expect("tempdir");
        let seen_by_hook = dir.path().join("payload");
        let command = format!(
            r#"sh -c 'cat >> {}; echo "{{\"context\":\"hook-text\"}}"'"#,
            seen_by_hook.display()
        );
        let run = run_with_turn_hooks(serde_json::json!([{ "command": command }]));

        let first = run.ask(stream).await;
        let mut history = first.messages;
        history.push(Message::user("second question"));
        run.turn(stream, history).await.expect("second turn");

        let payloads = std::fs::read_to_string(&seen_by_hook).expect("payload");
        let payloads: Vec<serde_json::Value> = serde_json::Deserializer::from_str(&payloads)
            .into_iter()
            .collect::<Result<_, _>>()
            .expect("JSON objects");
        let messages: Vec<&str> = payloads
            .iter()
            .map(|p| p["extra"]["message"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(messages, ["question", "second question"]);
        for payload in &payloads {
            assert_eq!(payload["hook_event_name"], "pre_llm_call");
            assert_eq!(payload["session_id"], "chat-1");
            assert_eq!(payload["extra"]["session_id"], "chat-1");
        }

        let request = run.provider.seen().pop().expect("second request");
        let users: Vec<&str> = request
            .messages
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .map(|m| m.content.as_deref().unwrap_or(""))
            .collect();
        // Each message starts with its time.
        assert_eq!(users.len(), 2);
        assert!(users[0].ends_with("] question\n\nhook-text"), "{users:?}");
        assert!(
            users[1].ends_with("] second question\n\nhook-text"),
            "{users:?}"
        );
    }
}

/// A stop during the hook: the turn ends and takes no text from that hook.
#[cfg(unix)]
#[tokio::test]
async fn a_turn_stopped_during_its_hook_takes_no_text_from_it() {
    for stream in [true, false] {
        let run = run_with_turn_hooks(serde_json::json!([
            {"command": r#"sh -c 'sleep 1; echo "{\"context\":\"late-text\"}"'"#},
        ]));
        let interrupt = run.agent.interrupt.clone();
        let stop = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            interrupt.interrupt(None);
        });
        let result = run.ask(stream).await;
        stop.await.expect("stop");
        assert!(result.interrupted);
        assert!(run.provider.seen().is_empty());
        assert!(
            !contents(&result.messages).join("").contains("late-text"),
            "the text of the stopped hook is in the history"
        );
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

// ---- tool calls in the log -------------------------------------------------------------

#[tokio::test]
async fn a_tool_call_is_in_the_log_while_the_tool_runs() {
    for stream in [false, true] {
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let mut registry = ToolRegistry::new();
        let seen = log.clone();
        registry.register(
            "lookup",
            ToolSchema::new("lookup", "Look up", JsonSchema::new("object")),
            Arc::new(move |_args| {
                let lines = String::from_utf8(seen.0.lock().expect("log lock").clone());
                Ok(lines.expect("utf8"))
            }),
        );
        let ask = || {
            let query = serde_json::json!({"query": "first token=abc123\n\u{1b}[31msecond"});
            calls(vec![call("c1", "lookup", query)])
        };
        // The first turn registers the log line, see `the_finish_reason_is_logged…`.
        let script = vec![ask(), text("warm-up", "stop"), ask()];
        let run = run_with_tools(registry, script, text("done", "stop"), |_| {});
        run.ask(stream).await;
        tracing::callsite::rebuild_interest_cache();
        log.0.lock().expect("log lock").clear();

        let result = run.ask(stream).await;

        let at_call = tool_results(&result.messages)[0].1;
        let lines: Vec<&str> = at_call
            .lines()
            .filter(|line| line.contains("tool call"))
            .collect();
        assert_eq!(lines.len(), 1, "stream={stream} log: {at_call}");
        assert!(lines[0].contains("tool=lookup"), "{}", lines[0]);
        assert!(lines[0].contains("first token=abc123"), "{}", lines[0]);
        assert!(lines[0].contains("second"), "{}", lines[0]);
        assert!(!lines[0].contains('\u{1b}'), "{}", lines[0]);
    }
}

#[tokio::test]
async fn the_log_follows_a_turn_from_its_start_to_its_end() {
    for stream in [false, true] {
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let mut registry = ToolRegistry::new();
        registry.register(
            "lookup",
            ToolSchema::new("lookup", "Look up", JsonSchema::new("object")),
            Arc::new(|_args| {
                Err(ToolError::ExecutionFailed(
                    "refused\n\u{1b}[31mtoken=abc123".into(),
                ))
            }),
        );
        let ask = || calls(vec![call("c1", "lookup", serde_json::json!({}))]);
        let end = || {
            text("done", "stop").map(|mut response| {
                response.usage = Some(UsageStats {
                    prompt_tokens: 120,
                    completion_tokens: 7,
                    total_tokens: 127,
                    cache_read_tokens: 100,
                    ..UsageStats::default()
                });
                response
            })
        };
        // The first turn registers the log lines, see `the_finish_reason_is_logged…`.
        let script = vec![ask(), end(), ask(), end()];
        let run = run_with_tools(registry, script, text("unexpected", "stop"), |c| {
            c.model = "anthropic:test-model".into();
            c.session_id = Some("chat-1".into());
        });
        run.ask(stream).await;
        tracing::callsite::rebuild_interest_cache();
        log.0.lock().expect("log lock").clear();

        run.ask(stream).await;

        let lines = String::from_utf8(log.0.lock().expect("log lock").clone()).expect("utf8");
        assert!(!lines.contains("model=anthropic:"));
        let wanted = [
            "turn started",
            "tool call",
            "tool result",
            "input_tokens=120 output_tokens=7 cached_tokens=100",
            "turn ended",
        ];
        let mut rest = lines.as_str();
        for needle in wanted {
            let line = rest.lines().find(|line| line.contains(needle));
            let line = line.unwrap_or_else(|| panic!("stream={stream} no {needle} in: {lines}"));
            assert!(line.contains("session=chat-1"), "{line}");
            rest = &rest[rest.find(line).expect("line") + line.len()..];
        }
        let result = lines.lines().find(|line| line.contains("tool result"));
        let result = result.expect("tool result");
        assert!(result.contains("tool=lookup"), "{result}");
        assert!(result.contains("is_error=true"), "{result}");
        assert!(result.contains("token=abc123"), "{result}");
        // The short field `error` is one clean line. The field `result` holds the text as it is.
        assert!(!result.contains('\u{1b}'), "{result}");
        let whole = "result=Tool execution failed: refused\n\u{1b}[31mtoken=abc123";
        assert!(lines.contains(whole), "{lines}");
    }
}

#[tokio::test]
async fn a_failed_command_is_an_error_in_the_log_with_its_whole_output() {
    for stream in [false, true] {
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let mut registry = ToolRegistry::new();
        registry.register(
            "terminal",
            ToolSchema::new("terminal", "Run", JsonSchema::new("object")),
            Arc::new(|_args| Ok("private text\n[exit code: 3]".into())),
        );
        let ask = || {
            let command = serde_json::json!({"command": "./check"});
            calls(vec![call("c1", "terminal", command)])
        };
        // The first turn registers the log line, see `the_finish_reason_is_logged…`.
        let script = vec![ask(), text("warm-up", "stop"), ask()];
        let run = run_with_tools(registry, script, text("done", "stop"), |_| {});
        run.ask(stream).await;
        tracing::callsite::rebuild_interest_cache();
        log.0.lock().expect("log lock").clear();

        run.ask(stream).await;

        let lines = String::from_utf8(log.0.lock().expect("log lock").clone()).expect("utf8");
        let result = lines.lines().find(|line| line.contains("tool result"));
        let result = result.expect("tool result");
        assert!(result.contains("is_error=true exit_code=3"), "{result}");
        assert!(!result.contains(" error="), "{result}");
        assert!(
            lines.contains("result=private text\n[exit code: 3]"),
            "{lines}"
        );
    }
}

/// The tool registry of the app returns each failed call as the text `{"error":"..."}`.
#[tokio::test]
async fn an_error_that_a_tool_reports_is_an_error_in_the_log() {
    let cases = [
        ("patch", r#"{"error":"no match in the file"}"#, true),
        ("read_file", r#"{"error":"no match in the file"}"#, true),
        ("read_file", r#"{"error":"private text","id":7}"#, false),
        ("patch", r#"{"result":"private text"}"#, false),
    ];
    for (tool, output, failed) in cases {
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let mut registry = ToolRegistry::new();
        registry.register(
            tool,
            ToolSchema::new(tool, "Work", JsonSchema::new("object")),
            Arc::new(move |_args| Ok(output.into())),
        );
        let ask = || calls(vec![call("c1", tool, serde_json::json!({}))]);
        // The first turn registers the log line, see `the_finish_reason_is_logged…`.
        let script = vec![ask(), text("warm-up", "stop"), ask()];
        let run = run_with_tools(registry, script, text("done", "stop"), |_| {});
        run.ask(false).await;
        tracing::callsite::rebuild_interest_cache();
        log.0.lock().expect("log lock").clear();

        run.ask(false).await;

        let lines = String::from_utf8(log.0.lock().expect("log lock").clone()).expect("utf8");
        let line = |needle: &str| {
            let found = lines.lines().find(|line| line.contains(needle));
            found.unwrap_or_else(|| panic!("no {needle} in: {lines}"))
        };
        let result = line("tool result");
        assert!(result.contains(&format!("is_error={failed}")), "{result}");
        // The short field `error` is there only for a failed call.
        assert_eq!(result.contains(" error="), failed, "{result}");
        assert!(result.contains(&format!("result={output}")), "{result}");
        let ended = line("turn ended");
        let count = format!("tool_errors={}", usize::from(failed));
        assert!(ended.contains(&count), "{ended}");
    }
}

// ---- the history of a running turn -----------------------------------------------------

#[tokio::test]
async fn a_failed_turn_leaves_its_finished_steps_to_the_watcher() {
    for stream in [false, true] {
        let ask = calls(vec![call(
            "c1",
            "read_file",
            serde_json::json!({"path": "a"}),
        )]);
        let refused = Err(AgentError::LlmApi("401 unauthorized".into()));
        let run = run_with_tools(read_file_registry(), vec![ask], refused, |_| {});
        let history = run.agent.watch_history();

        let turn = run.turn(stream, vec![Message::user("question")]).await;

        assert!(turn.is_err(), "stream={stream}");
        let messages = history.borrow().clone();
        assert_eq!(
            tool_results(&messages),
            [("c1", "file body")],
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

// ---- declined requests -----------------------------------------------------------------

/// A Messages API server that declines every request. Returns its address and the bodies it got.
async fn declining_server(category: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}/v1", listener.local_addr().expect("addr"));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut raw = Vec::new();
            let mut buf = [0u8; 65536];
            let body = loop {
                let n = socket.read(&mut buf).await.unwrap_or(0);
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).into_owned();
                let whole = text.split_once("\r\n\r\n").filter(|(head, body)| {
                    head.lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .is_none_or(|length| body.len() >= length)
                });
                match whole {
                    Some((_, body)) => break body.to_string(),
                    None if n == 0 => break String::new(),
                    None => {}
                }
            };
            let details = serde_json::json!({
                "stop_reason": "refusal",
                "stop_details": {
                    "type": "refusal", "category": category, "explanation": "policy text",
                },
            });
            let (kind, reply) = if body.contains(r#""stream":true"#) {
                let event = serde_json::json!({
                    "type": "message_delta", "delta": details, "usage": {"output_tokens": 0},
                });
                let stop = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
                (
                    "text/event-stream",
                    format!("event: message_delta\ndata: {event}\n\n{stop}"),
                )
            } else {
                let mut answer = details;
                answer["content"] = serde_json::json!([]);
                answer["model"] = "claude-opus-5-5".into();
                ("application/json", answer.to_string())
            };
            seen.lock().expect("seen lock").push(body);
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\
                 request-id: req_000000000000000000000000\r\nconnection: close\r\n\r\n",
                reply.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    (url, requests)
}

#[tokio::test]
async fn a_declined_request_is_sent_once_and_the_error_names_the_reason() {
    for stream in [false, true] {
        let (url, requests) = declining_server("cyber").await;
        let home = tempfile::tempdir().expect("tempdir");
        let config = AgentConfig {
            model: "claude-opus-5-5".to_string(),
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            skip_memory: true,
            ..AgentConfig::default()
        };
        let provider = crate::provider::AnthropicProvider::new("fixture").with_base_url(url);
        let agent = AgentLoop::new(config, Arc::new(read_file_registry()), Arc::new(provider));
        let history = vec![Message::user("question")];
        let result = if stream {
            agent.run_stream(history, None, None).await
        } else {
            agent.run(history, None).await
        };
        assert_eq!(requests.lock().unwrap().len(), 1, "stream={stream}");
        let error = result.expect_err("a declined request is no answer");
        let error = error.to_string();
        for part in [
            "claude-opus-5-5",
            "cyber",
            "policy text",
            "req_000000000000000000000000",
        ] {
            assert!(error.contains(part), "stream={stream}: {error}");
        }
    }
}

#[test]
fn the_log_keeps_a_model_id_that_has_a_colon_of_its_own() {
    let config = AgentConfig {
        model: "ollama:qwen3:latest".to_string(),
        skip_memory: true,
        ..AgentConfig::default()
    };
    let provider = crate::provider::AnthropicProvider::new("fixture");
    let agent = AgentLoop::new(config, Arc::new(read_file_registry()), Arc::new(provider));
    // A server answers with its bare id; a stream answer carries the configured name.
    assert_eq!(agent.logged_model("qwen3:latest"), "qwen3:latest");
    assert_eq!(agent.logged_model("ollama:qwen3:latest"), "qwen3:latest");
    assert_eq!(agent.logged_model("gpt-4o"), "gpt-4o");
}

fn refused(category: Option<&str>) -> Answer {
    Err(AgentError::Refused {
        model: "test-model".into(),
        category: category.map(str::to_string),
        // Words that the text classifier reads as a lost connection
        explanation: Some("connection timeout".into()),
        request_id: None,
    })
}

#[tokio::test]
async fn a_declined_request_gets_one_try_on_the_fallback_model() {
    for stream in [false, true] {
        let run = run_with_tools(
            read_file_registry(),
            vec![refused(Some("cyber")), text("from the spare", "stop")],
            refused(None),
            |c| c.retry.fallback_model = Some("spare-model".into()),
        );
        let result = run.ask(stream).await;
        assert_eq!(last_content(&result.messages), "from the spare");
        let seen = run.provider.seen();
        assert_eq!(seen.len(), 2, "stream={stream}");
        assert_eq!(seen[1].model.as_deref(), Some("spare-model"));
    }
}

#[tokio::test]
async fn a_refusal_about_the_request_itself_asks_no_other_model() {
    for stream in [false, true] {
        for category in ["reasoning_extraction", "general_harms"] {
            let run = run_with_tools(
                read_file_registry(),
                vec![refused(Some(category))],
                text("unexpected", "stop"),
                |c| c.retry.fallback_model = Some("spare-model".into()),
            );
            let error = run
                .turn(stream, vec![Message::user("question")])
                .await
                .expect_err("declined");
            assert!(matches!(error, AgentError::Refused { .. }), "{error}");
            assert_eq!(run.provider.seen().len(), 1, "{category} stream={stream}");
        }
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
async fn the_summary_at_the_turn_limit_names_the_model_without_its_provider() {
    for stream in [false, true] {
        let run = run_with_tools(
            read_file_registry(),
            vec![calls(vec![call(
                "c1",
                "read_file",
                serde_json::json!({"path": "a"}),
            )])],
            text("summary", "stop"),
            |c| {
                c.model = "anthropic:test-model".into();
                c.max_turns = 1;
            },
        );
        run.turn(stream, vec![Message::user("question")])
            .await
            .unwrap_or_else(|e| panic!("stream={stream}: {e}"));
        let models: Vec<_> = run.provider.seen().into_iter().map(|s| s.model).collect();
        assert_eq!(models.len(), 2, "stream={stream}: {models:?}");
        assert_eq!(models[1].as_deref(), Some("test-model"), "stream={stream}");
    }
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
