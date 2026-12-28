//! An interrupt must stop the tool calls of the running batch: no process left
//! behind, a result for every call in the history, and one completion event per
//! tool at the moment that tool ends.
//!
//! Tool handlers block their worker thread (like the real bridged handlers do
//! through `block_in_place`), so these tests run on a multi-thread runtime.

use super::*;
use futures::stream::BoxStream;
use hermes_core::ToolHandler as _;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::Mutex;
use std::time::Duration;

type Handler = Arc<dyn Fn(Value) -> Result<String, ToolError> + Send + Sync>;

/// Asks for `calls` (id, tool, arguments) on its first request, answers "done" later.
struct ScriptedProvider {
    calls: Vec<(String, String, String)>,
    requests: Arc<AtomicU32>,
}

impl ScriptedProvider {
    fn new(calls: &[(&str, &str, &str)]) -> (Self, Arc<AtomicU32>) {
        let requests = Arc::new(AtomicU32::new(0));
        let provider = Self {
            calls: calls
                .iter()
                .map(|(id, name, args)| (id.to_string(), name.to_string(), args.to_string()))
                .collect(),
            requests: requests.clone(),
        };
        (provider, requests)
    }
}

#[async_trait::async_trait]
impl LlmProvider for ScriptedProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let message = if self.requests.fetch_add(1, Ordering::SeqCst) == 0 {
            let calls = self
                .calls
                .iter()
                .map(|(id, name, args)| hermes_core::ToolCall {
                    id: id.clone(),
                    function: hermes_core::FunctionCall {
                        name: name.clone(),
                        arguments: args.clone(),
                    },
                })
                .collect();
            Message::assistant_with_tool_calls(None, calls)
        } else {
            Message::assistant("done")
        };
        Ok(hermes_core::LlmResponse {
            message,
            usage: None,
            model: "dummy".into(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        let chunks = if self.requests.fetch_add(1, Ordering::SeqCst) == 0 {
            let deltas = self
                .calls
                .iter()
                .enumerate()
                .map(|(index, (id, name, args))| hermes_core::ToolCallDelta {
                    index: index as u32,
                    id: Some(id.clone()),
                    function: Some(hermes_core::FunctionCallDelta {
                        name: Some(name.clone()),
                        arguments: Some(args.clone()),
                    }),
                })
                .collect();
            vec![
                StreamChunk {
                    delta: Some(hermes_core::StreamDelta {
                        content: None,
                        tool_calls: Some(deltas),
                        extra: None,
                    }),
                    finish_reason: None,
                    usage: None,
                },
                StreamChunk {
                    delta: None,
                    finish_reason: Some("tool_calls".into()),
                    usage: None,
                },
            ]
        } else {
            vec![
                StreamChunk {
                    delta: Some(hermes_core::StreamDelta {
                        content: Some("done".into()),
                        tool_calls: None,
                        extra: None,
                    }),
                    finish_reason: None,
                    usage: None,
                },
                StreamChunk {
                    delta: None,
                    finish_reason: Some("stop".into()),
                    usage: None,
                },
            ]
        };
        futures::stream::iter(chunks.into_iter().map(Ok)).boxed()
    }
}

fn schema(name: &str) -> ToolSchema {
    ToolSchema::new(name, "test tool", hermes_core::JsonSchema::new("object"))
}

fn registry_with(tools: Vec<(&str, Handler)>) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    for (name, handler) in tools {
        registry.register(name, schema(name), handler);
    }
    registry
}

/// A handler that blocks its worker thread until the batch token is cancelled
/// (8 s at most, so a failing test cannot leak the thread for long).
fn hanging_handler(started: Arc<AtomicBool>, saw_cancel: Arc<AtomicBool>) -> Handler {
    Arc::new(move |_| {
        started.store(true, Ordering::SeqCst);
        let token = hermes_core::tool_cancel::current_tool_cancel();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !token.is_cancelled() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if token.is_cancelled() {
            saw_cancel.store(true, Ordering::SeqCst);
        }
        Ok("late result".to_string())
    })
}

async fn run_turn(agent: &AgentLoop, stream: bool) -> Result<hermes_core::AgentResult, AgentError> {
    let messages = vec![Message::user("go")];
    if stream {
        agent
            .run_stream(messages, None, Some(Box::new(|_chunk| {})))
            .await
    } else {
        agent.run(messages, None).await
    }
}

async fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn tool_message<'a>(result: &'a hermes_core::AgentResult, call_id: &str) -> Vec<&'a Message> {
    result
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some(call_id))
        .collect()
}

fn assert_cancelled_result(result: &hermes_core::AgentResult, call_id: &str, tool: &str) {
    let found = tool_message(result, call_id);
    assert_eq!(
        found.len(),
        1,
        "exactly one result for {call_id}: {found:?}"
    );
    let content = found[0].content.as_deref().unwrap_or_default();
    assert!(
        content.starts_with(&format!(
            "[Tool execution cancelled — {tool} was abandoned: "
        )),
        "unexpected result for {call_id}: {content}"
    );
}

type CompleteLog = Arc<Mutex<Vec<(String, String, Instant)>>>;

fn logging_callbacks(log: &CompleteLog) -> AgentCallbacks {
    let log = log.clone();
    AgentCallbacks {
        on_tool_complete: Some(Box::new(move |done| {
            log.lock().unwrap().push((
                done.name.to_string(),
                done.output.to_string(),
                Instant::now(),
            ));
        })),
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// End to end: the real terminal tool through the bridge, a real process
// ---------------------------------------------------------------------------

/// Kills the leftover command when an assertion fails before the interrupt works.
struct KillOnDrop(Arc<Mutex<Option<u32>>>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = *self.0.lock().unwrap() {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
    }
}

fn process_alive(pid: u32) -> bool {
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    let stat = String::from_utf8_lossy(&out.stdout);
    out.status.success() && !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

async fn interrupt_stops_terminal_command(stream: bool) {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    let command = format!("echo $$ > {} && exec sleep 30", pid_file.display());
    let args = serde_json::json!({ "command": command }).to_string();

    let tools = hermes_tools::ToolRegistry::new();
    let handler = hermes_tools::tools::terminal::TerminalHandler::new(Arc::new(
        hermes_environments::LocalBackend::default(),
    ));
    tools.register(
        "terminal",
        "terminal",
        handler.schema(),
        Arc::new(handler),
        Arc::new(|| true),
        vec![],
        true,
        "terminal",
        "",
        None,
    );
    let registry = crate::agent_builder::bridge_tool_registry(&tools);

    let (provider, requests) = ScriptedProvider::new(&[("c_sleep", "terminal", &args)]);
    let interrupt = InterruptController::new();
    let agent = AgentLoop::with_interrupt(
        AgentConfig::default(),
        Arc::new(registry),
        Arc::new(provider),
        interrupt.clone(),
    );

    let pid_cell = Arc::new(Mutex::new(None));
    let _guard = KillOnDrop(pid_cell.clone());
    let interrupted_at = Arc::new(Mutex::new(None::<Instant>));
    let interrupter = async {
        wait_until("the pid file", || {
            std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
                .inspect(|pid| *pid_cell.lock().unwrap() = Some(*pid))
                .is_some()
        })
        .await;
        *interrupted_at.lock().unwrap() = Some(Instant::now());
        interrupt.interrupt(None);
    };
    let run = async {
        let outcome = run_turn(&agent, stream).await;
        (outcome, Instant::now())
    };
    // A test limit, not a product value: it stays under the 30 s `sleep` it must
    // beat, and over the 5 s bound on the time after the interrupt below.
    let (outcome, ()) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(10), run),
        interrupter
    );
    let (outcome, finished_at) =
        outcome.expect("the turn must end shortly after the interrupt, not wait for `sleep 30`");
    let result = outcome.expect("an interrupt ends the turn with Ok, not Err(Interrupted)");

    let since_interrupt = finished_at.duration_since(interrupted_at.lock().unwrap().unwrap());
    assert!(
        since_interrupt < Duration::from_secs(5),
        "the turn took {since_interrupt:?} to end after the interrupt"
    );
    assert!(result.interrupted);
    assert_cancelled_result(&result, "c_sleep", "terminal");
    assert_eq!(requests.load(Ordering::SeqCst), 1, "no new model request");

    let pid = pid_cell.lock().unwrap().expect("pid");
    let deadline = Instant::now() + Duration::from_secs(3);
    while process_alive(pid) {
        assert!(
            Instant::now() < deadline,
            "the `sleep` process {pid} is still alive 3 s after the interrupt"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_stops_terminal_command_run_stream() {
    interrupt_stops_terminal_command(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_stops_terminal_command_run() {
    interrupt_stops_terminal_command(false).await;
}

// ---------------------------------------------------------------------------
// One call is done, one hangs
// ---------------------------------------------------------------------------

async fn interrupt_keeps_done_result_and_cancels_hanging_call(stream: bool) {
    let started = Arc::new(AtomicBool::new(false));
    let fast_done = Arc::new(AtomicBool::new(false));
    let saw_cancel = Arc::new(AtomicBool::new(false));
    let fast_flag = fast_done.clone();
    let fast: Handler = Arc::new(move |_| {
        fast_flag.store(true, Ordering::SeqCst);
        Ok("fast-done".to_string())
    });
    let registry = registry_with(vec![
        ("fast", fast),
        ("hang", hanging_handler(started.clone(), saw_cancel.clone())),
    ]);
    let (provider, requests) =
        ScriptedProvider::new(&[("c_fast", "fast", "{}"), ("c_hang", "hang", "{}")]);
    let interrupt = InterruptController::new();
    let log: CompleteLog = Arc::default();
    let agent = AgentLoop::with_interrupt(
        AgentConfig::default(),
        Arc::new(registry),
        Arc::new(provider),
        interrupt.clone(),
    )
    .with_callbacks(logging_callbacks(&log));

    let interrupter = async {
        wait_until("both tools to start", || {
            started.load(Ordering::SeqCst) && fast_done.load(Ordering::SeqCst)
        })
        .await;
        // The fast tool is reported from the batch loop; give it a moment.
        tokio::time::sleep(Duration::from_millis(100)).await;
        interrupt.interrupt(None);
    };
    let (outcome, ()) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(5), run_turn(&agent, stream)),
        interrupter
    );
    let result = outcome
        .expect("the turn must end after the interrupt")
        .expect("an interrupt ends the turn with Ok");

    assert!(result.interrupted);
    let fast_results = tool_message(&result, "c_fast");
    assert_eq!(fast_results.len(), 1);
    assert_eq!(fast_results[0].content.as_deref(), Some("fast-done"));
    assert_cancelled_result(&result, "c_hang", "hang");
    assert_eq!(requests.load(Ordering::SeqCst), 1, "no new model request");
    wait_until("the hanging handler to see the cancel signal", || {
        saw_cancel.load(Ordering::SeqCst)
    })
    .await;

    let log = log.lock().unwrap();
    let names: Vec<&str> = log.iter().map(|(name, _, _)| name.as_str()).collect();
    assert_eq!(names, ["fast", "hang"], "one completion event per call");
    assert_eq!(log[0].1, "fast-done");
    assert!(log[1].1.starts_with("[Tool execution cancelled — hang"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_keeps_done_tool_result_and_cancels_hanging_call_run() {
    interrupt_keeps_done_result_and_cancels_hanging_call(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_keeps_done_tool_result_and_cancels_hanging_call_run_stream() {
    interrupt_keeps_done_result_and_cancels_hanging_call(true).await;
}

// ---------------------------------------------------------------------------
// Cancelled results are not tool failures
// ---------------------------------------------------------------------------

async fn cancelled_tool_results_do_not_roll_back(stream: bool) {
    let started = Arc::new(AtomicBool::new(false));
    let registry = registry_with(vec![(
        "hang",
        hanging_handler(started.clone(), Arc::new(AtomicBool::new(false))),
    )]);
    let (provider, _requests) = ScriptedProvider::new(&[("c_hang", "hang", "{}")]);
    let interrupt = InterruptController::new();
    let config = AgentConfig {
        rollback_on_tool_error_threshold: 1,
        ..AgentConfig::default()
    };
    let agent = AgentLoop::with_interrupt(
        config,
        Arc::new(registry),
        Arc::new(provider),
        interrupt.clone(),
    );

    let interrupter = async {
        wait_until("the tool to start", || started.load(Ordering::SeqCst)).await;
        interrupt.interrupt(None);
    };
    let (outcome, ()) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(5), run_turn(&agent, stream)),
        interrupter
    );
    let result = outcome
        .expect("the turn must end after the interrupt")
        .expect("an interrupt ends the turn with Ok");

    assert!(
        !result.messages.iter().any(|m| m
            .content
            .as_deref()
            .is_some_and(|c| c.contains("Auto-rollback"))),
        "a cancelled call must not start the auto-rollback: {:?}",
        result.messages
    );
    assert!(
        result
            .messages
            .iter()
            .any(|m| m.tool_calls.as_ref().is_some_and(|calls| calls.len() == 1)),
        "the assistant message with the call stays in the history"
    );
    assert_cancelled_result(&result, "c_hang", "hang");
    assert!(result.tool_errors.is_empty(), "{:?}", result.tool_errors);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_tool_results_do_not_roll_back_run() {
    cancelled_tool_results_do_not_roll_back(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_tool_results_do_not_roll_back_run_stream() {
    cancelled_tool_results_do_not_roll_back(true).await;
}

// ---------------------------------------------------------------------------
// The interrupt comes after the assistant message, before the tools start
// ---------------------------------------------------------------------------

async fn interrupt_before_tools_start_still_answers_every_call(stream: bool) {
    let ran = Arc::new(AtomicU32::new(0));
    let handler = |ran: &Arc<AtomicU32>| -> Handler {
        let ran = ran.clone();
        Arc::new(move |_| {
            ran.fetch_add(1, Ordering::SeqCst);
            Ok("ran".to_string())
        })
    };
    let registry = registry_with(vec![("one", handler(&ran)), ("two", handler(&ran))]);
    let (provider, requests) =
        ScriptedProvider::new(&[("c_one", "one", "{}"), ("c_two", "two", "{}")]);
    let interrupt = InterruptController::new();
    let log: CompleteLog = Arc::default();
    let mut callbacks = logging_callbacks(&log);
    let ctrl = interrupt.clone();
    // `on_tool_start` runs after the assistant message is in the history and
    // before the batch starts.
    callbacks.on_tool_start = Some(Box::new(move |_, _, _| ctrl.interrupt(None)));
    let agent = AgentLoop::with_interrupt(
        AgentConfig::default(),
        Arc::new(registry),
        Arc::new(provider),
        interrupt.clone(),
    )
    .with_callbacks(callbacks);

    let result = tokio::time::timeout(Duration::from_secs(5), run_turn(&agent, stream))
        .await
        .expect("the turn must end")
        .expect("an interrupt ends the turn with Ok");

    assert!(result.interrupted);
    assert_cancelled_result(&result, "c_one", "one");
    assert_cancelled_result(&result, "c_two", "two");
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "no tool starts after the interrupt"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1, "no new model request");
    assert_eq!(
        log.lock().unwrap().len(),
        2,
        "one completion event per call"
    );
    assert!(
        !interrupt.is_interrupted(),
        "the turn consumes the interrupt"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_before_tools_start_answers_every_call_run() {
    interrupt_before_tools_start_still_answers_every_call(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_before_tools_start_answers_every_call_run_stream() {
    interrupt_before_tools_start_still_answers_every_call(true).await;
}

// ---------------------------------------------------------------------------
// Foreground sub-agents (`delegate_task`)
// ---------------------------------------------------------------------------

/// The model of a child that never answers in time.
struct HangingProvider(Arc<AtomicU32>);

#[async_trait::async_trait]
impl LlmProvider for HangingProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(hermes_core::LlmResponse {
            message: Message::assistant("late"),
            usage: None,
            model: "hang".into(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        futures::stream::empty().boxed()
    }
}

fn delegating_agent(
    interrupt: &InterruptController,
    callbacks: AgentCallbacks,
    home: &std::path::Path,
) -> (AgentLoop, Arc<AtomicU32>, Arc<AtomicU32>) {
    let (provider, requests) =
        ScriptedProvider::new(&[("c_delegate", "delegate_task", r#"{"task":"child work"}"#)]);
    let child_requests = Arc::new(AtomicU32::new(0));
    let orchestrator = Arc::new(crate::sub_agent_orchestrator::SubAgentOrchestrator::new(
        crate::sub_agent_orchestrator::SubAgentOrchestratorConfig {
            parent_config: AgentConfig::default(),
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(HangingProvider(child_requests.clone())),
            parent_interrupt: interrupt.clone(),
            hermes_home: home.to_path_buf(),
            parent_session_id: None,
            timeout: Duration::from_secs(20),
        },
    ));
    // Like in production, `delegate_task` is a registered tool; the orchestrator runs it.
    let parent_tools = registry_with(vec![(
        "delegate_task",
        Arc::new(|_| Ok("handled by the orchestrator".to_string())) as Handler,
    )]);
    let agent = AgentLoop::with_interrupt(
        AgentConfig::default(),
        Arc::new(parent_tools),
        Arc::new(provider),
        interrupt.clone(),
    )
    .with_callbacks(callbacks)
    .with_sub_agent_orchestrator(orchestrator);
    (agent, requests, child_requests)
}

/// An interrupt that is already pending: the child is not started and the call
/// gets a cancelled result.
async fn interrupt_before_children_start_cancels_the_delegate_call(stream: bool) {
    let interrupt = InterruptController::new();
    let mut callbacks = AgentCallbacks::default();
    let ctrl = interrupt.clone();
    callbacks.on_tool_start = Some(Box::new(move |_, _, _| ctrl.interrupt(None)));
    let home = tempfile::tempdir().unwrap();
    let (agent, requests, child_requests) = delegating_agent(&interrupt, callbacks, home.path());

    let result = tokio::time::timeout(Duration::from_secs(5), run_turn(&agent, stream))
        .await
        .expect("the turn must end")
        .expect("an interrupt ends the turn with Ok");

    assert!(
        result.interrupted,
        "{:?}",
        result
            .messages
            .iter()
            .skip(1)
            .map(|m| format!(
                "{:?}: {}",
                m.role,
                m.content
                    .as_deref()
                    .unwrap_or("")
                    .chars()
                    .take(120)
                    .collect::<String>()
            ))
            .collect::<Vec<_>>()
    );
    assert_cancelled_result(&result, "c_delegate", "delegate_task");
    assert_eq!(child_requests.load(Ordering::SeqCst), 0, "no child starts");
    assert_eq!(requests.load(Ordering::SeqCst), 1, "no new model request");
    assert!(
        !interrupt.is_interrupted(),
        "the turn consumes the interrupt"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_before_children_start_cancels_the_delegate_call_run() {
    interrupt_before_children_start_cancels_the_delegate_call(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_before_children_start_cancels_the_delegate_call_run_stream() {
    interrupt_before_children_start_cancels_the_delegate_call(true).await;
}

/// An interrupt while a foreground child runs: the child stops, the turn waits
/// for it, keeps its result in the history and ends without a new request.
async fn interrupt_stops_a_running_foreground_child(stream: bool) {
    let interrupt = InterruptController::new();
    let home = tempfile::tempdir().unwrap();
    let (agent, requests, child_requests) =
        delegating_agent(&interrupt, AgentCallbacks::default(), home.path());
    let ctrl = interrupt.clone();
    let child_seen = child_requests.clone();
    let trigger = tokio::spawn(async move {
        while child_seen.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        ctrl.interrupt(None);
    });

    // The outer bound only guards against a hang; it stays below the 20 s child timeout.
    let result = tokio::time::timeout(Duration::from_secs(15), run_turn(&agent, stream))
        .await
        .expect("the turn must end shortly after the interrupt")
        .expect("an interrupt ends the turn with Ok");
    trigger.abort();

    assert!(result.interrupted);
    let found = tool_message(&result, "c_delegate");
    assert_eq!(
        found.len(),
        1,
        "exactly one result for the delegate call: {found:?}"
    );
    // A child that kept running until its own timeout would report "timeout" here.
    let content = found[0].content.as_deref().unwrap_or_default();
    assert!(
        content.contains("\"status\":\"cancelled\""),
        "the child result is kept: {content}"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1, "no new model request");
    assert!(
        !interrupt.is_interrupted(),
        "the turn consumes the interrupt"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_stops_a_running_foreground_child_run() {
    interrupt_stops_a_running_foreground_child(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupt_stops_a_running_foreground_child_run_stream() {
    interrupt_stops_a_running_foreground_child(true).await;
}

// ---------------------------------------------------------------------------
// One completion event per tool, at the moment that tool ends
// ---------------------------------------------------------------------------

async fn tool_complete_event_fires_when_each_tool_ends(stream: bool) {
    let slow_done_at = Arc::new(Mutex::new(None::<Instant>));
    let fast: Handler = Arc::new(|_| Ok("fast-done".to_string()));
    let slow_clock = slow_done_at.clone();
    let slow: Handler = Arc::new(move |_| {
        std::thread::sleep(Duration::from_millis(700));
        *slow_clock.lock().unwrap() = Some(Instant::now());
        Ok("slow-done".to_string())
    });
    // Two reading tools: only such calls run side by side.
    let registry = registry_with(vec![("web_search", fast), ("web_extract", slow)]);
    let (provider, _requests) = ScriptedProvider::new(&[
        ("c_slow", "web_extract", "{}"),
        ("c_fast", "web_search", "{}"),
    ]);
    let log: CompleteLog = Arc::default();
    let agent = AgentLoop::new(
        AgentConfig::default(),
        Arc::new(registry),
        Arc::new(provider),
    )
    .with_callbacks(logging_callbacks(&log));

    let result = tokio::time::timeout(Duration::from_secs(10), run_turn(&agent, stream))
        .await
        .expect("the turn must end")
        .expect("run");
    assert!(!result.interrupted);

    let log = log.lock().unwrap();
    let names: Vec<&str> = log.iter().map(|(name, _, _)| name.as_str()).collect();
    assert_eq!(
        names,
        ["web_search", "web_extract"],
        "one event per call, in the order the calls end"
    );
    let slow_done_at = slow_done_at.lock().unwrap().expect("slow tool ran");
    assert!(
        log[0].2 < slow_done_at,
        "the fast tool was reported only after the slow tool had ended"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_complete_event_fires_when_each_tool_ends_run() {
    tool_complete_event_fires_when_each_tool_ends(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_complete_event_fires_when_each_tool_ends_run_stream() {
    tool_complete_event_fires_when_each_tool_ends(true).await;
}

// ---------------------------------------------------------------------------
// The callbacks carry the call id, the error flag and the duration
// ---------------------------------------------------------------------------

/// One finished call as the callback saw it: id, name, output, error flag, time.
type DoneLog = Arc<Mutex<Vec<(String, String, String, bool, Duration)>>>;

/// Two calls of the same tool in one batch. `b` fails and ends first, `a` ends
/// after it, so the results come in the opposite order of the starts.
async fn tool_callbacks_carry_call_id_error_flag_and_time(stream: bool) {
    let done: DoneLog = Arc::default();
    let started: Arc<Mutex<Vec<(String, String, Value)>>> = Arc::default();
    let order_log = done.clone();
    let work: Handler = Arc::new(move |args| match args["who"].as_str() {
        Some("a") => {
            // Waits for the end of `b`, so the order of the results is fixed.
            let deadline = Instant::now() + Duration::from_secs(8);
            while order_log.lock().unwrap().is_empty() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok("result of a".to_string())
        }
        _ => {
            std::thread::sleep(Duration::from_millis(50));
            Err(ToolError::ExecutionFailed("boom of b".to_string()))
        }
    });
    let registry = registry_with(vec![("web_search", work)]);
    let (provider, _requests) = ScriptedProvider::new(&[
        ("c_a", "web_search", r#"{"who":"a"}"#),
        ("c_b", "web_search", r#"{"who":"b"}"#),
    ]);
    let done_sink = done.clone();
    let started_sink = started.clone();
    let callbacks = AgentCallbacks {
        on_tool_start: Some(Box::new(move |call_id, name, args| {
            started_sink.lock().unwrap().push((
                call_id.to_string(),
                name.to_string(),
                args.clone(),
            ));
        })),
        on_tool_complete: Some(Box::new(move |tool| {
            done_sink.lock().unwrap().push((
                tool.call_id.to_string(),
                tool.name.to_string(),
                tool.output.to_string(),
                tool.is_error,
                tool.elapsed,
            ));
        })),
        ..Default::default()
    };
    let agent = AgentLoop::new(
        AgentConfig::default(),
        Arc::new(registry),
        Arc::new(provider),
    )
    .with_callbacks(callbacks);

    let result = tokio::time::timeout(Duration::from_secs(10), run_turn(&agent, stream))
        .await
        .expect("the turn must end")
        .expect("run");
    assert!(!result.interrupted);

    let started = started.lock().unwrap();
    let starts: Vec<(&str, &str, &Value)> = started
        .iter()
        .map(|(id, name, args)| (id.as_str(), name.as_str(), args))
        .collect();
    assert_eq!(
        starts,
        [
            ("c_a", "web_search", &serde_json::json!({"who": "a"})),
            ("c_b", "web_search", &serde_json::json!({"who": "b"})),
        ],
        "the start callback gets the id, the name and the arguments of each call"
    );

    let done = done.lock().unwrap();
    let ids: Vec<&str> = done.iter().map(|d| d.0.as_str()).collect();
    assert_eq!(
        ids,
        ["c_b", "c_a"],
        "one event per call, in the order of the ends"
    );
    let (_, name_b, output_b, error_b, elapsed_b) = &done[0];
    assert_eq!(name_b, "web_search");
    assert!(output_b.contains("boom of b"), "{output_b}");
    assert!(*error_b, "a failed call is flagged");
    assert!(*elapsed_b >= Duration::from_millis(50), "{elapsed_b:?}");
    let (_, name_a, output_a, error_a, elapsed_a) = &done[1];
    assert_eq!(name_a, "web_search");
    assert_eq!(output_a, "result of a");
    assert!(!*error_a, "a good call is not flagged");
    // `a` ran until `b` had ended, and `b` took at least 50 ms.
    assert!(*elapsed_a >= Duration::from_millis(50), "{elapsed_a:?}");
    assert!(*elapsed_a < Duration::from_secs(8), "{elapsed_a:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_callbacks_carry_call_id_error_flag_and_time_run() {
    tool_callbacks_carry_call_id_error_flag_and_time(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_callbacks_carry_call_id_error_flag_and_time_run_stream() {
    tool_callbacks_carry_call_id_error_flag_and_time(true).await;
}

// ---------------------------------------------------------------------------
// A cancelled call is timed from the spawn of the batch, not from the last call
// ---------------------------------------------------------------------------

/// Pause inside the spawn loop, between the spawn of `c_a` and the spawn of `c_b`.
const SPAWN_GAP: Duration = Duration::from_millis(400);

async fn cancelled_call_is_timed_from_the_spawn(stream: bool) {
    let started_a = Arc::new(AtomicBool::new(false));
    let started_b = Arc::new(AtomicBool::new(false));
    let registry = registry_with(vec![
        (
            "web_search",
            hanging_handler(started_a.clone(), Arc::new(AtomicBool::new(false))),
        ),
        (
            "web_extract",
            hanging_handler(started_b.clone(), Arc::new(AtomicBool::new(false))),
        ),
        ("read_file", Arc::new(|_| Ok(String::new()))),
    ]);
    let (provider, _requests) = ScriptedProvider::new(&[
        ("c_a", "web_search", "{}"),
        ("c_blocked", "read_file", "{}"),
        ("c_b", "web_extract", "{}"),
    ]);
    let elapsed: Arc<Mutex<Vec<(String, Duration)>>> = Arc::default();
    let sink = elapsed.clone();
    let callbacks = AgentCallbacks {
        on_tool_complete: Some(Box::new(move |done| {
            // The refusal of the middle call is reported inside the spawn loop; the pause
            // puts time between the spawns of the two hanging calls.
            if done.call_id == "c_blocked" {
                std::thread::sleep(SPAWN_GAP);
            }
            sink.lock()
                .unwrap()
                .push((done.call_id.to_string(), done.elapsed));
        })),
        ..Default::default()
    };
    let interrupt = InterruptController::new();
    let agent = AgentLoop::with_interrupt(
        AgentConfig::default(),
        Arc::new(registry),
        Arc::new(provider),
        interrupt.clone(),
    )
    .with_callbacks(callbacks);
    let _block = agent.block_tools(ToolBlock {
        mode: "plan".into(),
        tools: vec!["read_file".into()],
        read_only_commands: false,
        only: None,
    });

    let interrupter = async {
        wait_until("both tools to start", || {
            started_a.load(Ordering::SeqCst) && started_b.load(Ordering::SeqCst)
        })
        .await;
        interrupt.interrupt(None);
    };
    let (outcome, ()) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(10), run_turn(&agent, stream)),
        interrupter
    );
    let result = outcome
        .expect("the turn must end after the interrupt")
        .expect("an interrupt ends the turn with Ok");
    assert_cancelled_result(&result, "c_a", "web_search");

    // `c_a` was spawned before the pause, so its time includes the whole pause.
    let log = elapsed.lock().unwrap();
    let (_, time_a) = log
        .iter()
        .find(|(id, _)| id == "c_a")
        .expect("one completion event for c_a");
    assert!(
        *time_a >= SPAWN_GAP,
        "{time_a:?} is shorter than {SPAWN_GAP:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_call_is_timed_from_the_spawn_run() {
    cancelled_call_is_timed_from_the_spawn(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_call_is_timed_from_the_spawn_run_stream() {
    cancelled_call_is_timed_from_the_spawn(true).await;
}

// A cancelled result reads as `cancelled` in a tool row, also without the error flag.
#[test]
fn cancelled_result_is_a_cancelled_tool_row() {
    let call = ToolCall {
        id: "c1".to_string(),
        function: hermes_core::FunctionCall {
            name: "terminal".to_string(),
            arguments: "{}".to_string(),
        },
    };
    let result = cancelled_tool_result(&call);
    for is_error in [true, false] {
        let row = hermes_intelligence::tool_row(
            "terminal",
            &serde_json::json!({}),
            Some(&result.content),
            is_error,
        );
        assert_eq!(row.failure.as_deref(), Some("cancelled"), "{is_error}");
    }
}

// ---------------------------------------------------------------------------
// The chat of the turn reaches the task of every tool call
// ---------------------------------------------------------------------------

/// Records the chat that each call of the tool sees inside its own task.
fn chat_probe(seen: Arc<Mutex<Vec<Option<hermes_core::approval_chat::ApprovalChat>>>>) -> Handler {
    Arc::new(move |_| {
        seen.lock()
            .unwrap()
            .push(hermes_core::approval_chat::current_approval_chat());
        Ok("seen".to_string())
    })
}

async fn chats_seen_by_two_calls(
    chat: Option<hermes_core::approval_chat::ApprovalChat>,
) -> Vec<Option<hermes_core::approval_chat::ApprovalChat>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let registry = registry_with(vec![("probe", chat_probe(seen.clone()))]);
    let (provider, _) =
        ScriptedProvider::new(&[("c1", "probe", r#"{"n":1}"#), ("c2", "probe", r#"{"n":2}"#)]);
    let agent = AgentLoop::with_interrupt(
        AgentConfig::default(),
        Arc::new(registry),
        Arc::new(provider),
        InterruptController::new(),
    );
    let turn = hermes_core::approval_chat::scope_approval_chat(chat, run_turn(&agent, true));
    tokio::time::timeout(Duration::from_secs(30), turn)
        .await
        .expect("the turn ends")
        .expect("the turn runs");
    let seen = seen.lock().unwrap().clone();
    seen
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_tool_task_of_a_turn_of_a_chat_sees_that_chat() {
    let chat = hermes_core::approval_chat::ApprovalChat {
        platform: "telegram".into(),
        chat_id: "chat-42".into(),
        session_key: "key-42".into(),
    };
    let seen = chats_seen_by_two_calls(Some(chat.clone())).await;
    assert_eq!(seen, vec![Some(chat.clone()), Some(chat)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_tool_task_sees_the_session_of_its_turn() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let probe: Handler = Arc::new(move |_| {
        log.lock()
            .unwrap()
            .push(hermes_core::session_scope::current_session());
        Ok("ok".to_string())
    });
    let (provider, _) = ScriptedProvider::new(&[("c1", "probe", "{}")]);
    let agent = AgentLoop::with_interrupt(
        AgentConfig {
            session_id: Some("child".to_string()),
            ..Default::default()
        },
        Arc::new(registry_with(vec![("probe", probe)])),
        Arc::new(provider),
        InterruptController::new(),
    );
    run_turn(&agent, true).await.expect("the turn runs");
    // A chat session set on the loop wins over the one of its config.
    agent.set_session("chat");
    let (provider, _) = ScriptedProvider::new(&[("c2", "probe", "{}")]);
    let agent = AgentLoop {
        llm_provider: Arc::new(provider),
        ..agent
    };
    run_turn(&agent, false).await.expect("the turn runs");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen, vec![Some("child".into()), Some("chat".into())]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_hooks_refuse_a_tool_and_add_context_to_a_user_message() {
    let home = tempfile::tempdir().unwrap();
    // The refusal comes from a plugin folder, the context from the config.
    let plugin = home.path().join("plugins/guard");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(
        plugin.join("plugin.yaml"),
        "name: guard\nversion: '1'\ndescription: test\nhooks:\n  pre_tool_call:\n    \
         - command: sh -c 'echo not today >&2; exit 2'\n      matcher: work\n",
    )
    .unwrap();
    let hooks = serde_json::json!({
        "on_user_message": [{"command": r#"echo '{"context": "remember the rule"}'"#}],
    });
    let config = hermes_config::GatewayConfig {
        home_dir: Some(home.path().to_string_lossy().into_owned()),
        hooks,
        ..Default::default()
    };
    let hooks = crate::shell_hooks::ShellHooks::load(&config);

    for stream in [false, true] {
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let handler: Handler = Arc::new(move |_| {
            flag.store(true, Ordering::SeqCst);
            Ok("ran".to_string())
        });
        let (provider, _) = ScriptedProvider::new(&[("c1", "work", "{}")]);
        let agent = AgentLoop::new(
            AgentConfig {
                hooks: hooks.clone(),
                ..AgentConfig::default()
            },
            Arc::new(registry_with(vec![("work", handler)])),
            Arc::new(provider),
        );

        let result = run_turn(&agent, stream).await.unwrap();

        assert!(!ran.load(Ordering::SeqCst), "the refused tool ran");
        let answer = tool_message(&result, "c1");
        assert!(answer[0].content.as_deref().unwrap().contains("not today"));
        assert!(result
            .messages
            .iter()
            .any(|m| m.role == MessageRole::System
                && m.content.as_deref() == Some("remember the rule")));
    }
}

// ---------------------------------------------------------------------------
// The log holds the whole text of a turn
// ---------------------------------------------------------------------------

fn logged_agent(
    home: &tempfile::TempDir,
    calls: &[(&str, &str, &str)],
    tools: Vec<(&str, Handler)>,
    interrupt: InterruptController,
) -> AgentLoop {
    let (provider, _requests) = ScriptedProvider::new(calls);
    AgentLoop::with_interrupt(
        AgentConfig {
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            skip_memory: true,
            system_prompt: Some("Системный текст: отвечай кратко.".to_string()),
            ..AgentConfig::default()
        },
        Arc::new(registry_with(tools)),
        Arc::new(provider),
        interrupt,
    )
}

#[tokio::test]
async fn the_log_holds_the_whole_text_of_a_turn() {
    let home = tempfile::tempdir().unwrap();
    // Longer than the 300 characters of the short form of a call.
    let args = serde_json::json!({ "path": "/tmp/файл.txt", "note": "я".repeat(400) }).to_string();
    // 100 KB: the end mark shows that nothing was cut.
    let output = format!("{}\nКОНЕЦ ВЫВОДА", "ж".repeat(50_000));
    let question = "Первая строка вопроса\nвторая строка вопроса";

    for stream in [false, true] {
        let output_of_tool = output.clone();
        let handler: Handler = Arc::new(move |_| Ok(output_of_tool.clone()));
        let agent = logged_agent(
            &home,
            &[("c1", "read_file", &args)],
            vec![("read_file", handler)],
            InterruptController::new(),
        );
        let messages = vec![Message::user(question)];
        let (result, log) = if stream {
            super::stream_interrupt_tests::logged(agent.run_stream(
                messages,
                None,
                Some(Box::new(|_chunk| {})),
            ))
            .await
        } else {
            super::stream_interrupt_tests::logged(agent.run(messages, None)).await
        };
        result.unwrap();

        let has = |text: &str, what: &str| {
            assert!(log.contains(text), "stream={stream}: no {what} in the log");
        };
        has(&format!("text={question}"), "user message");
        has("Системный текст: отвечай кратко.", "system text");
        has(&format!("arguments={args}"), "arguments of the call");
        has(&format!("result={output}"), "result of the call");
        has("text=done", "answer of the model");
    }
}

#[tokio::test]
async fn the_log_holds_a_call_that_an_interrupt_cancelled() {
    let home = tempfile::tempdir().unwrap();
    let interrupt = InterruptController::new();
    let stop = interrupt.clone();
    let stopper: Handler = Arc::new(move |_| {
        stop.interrupt(None);
        Ok("stopped".to_string())
    });
    let never: Handler = Arc::new(|_| Ok("ran".to_string()));
    let args = serde_json::json!({ "command": "echo не запущено" }).to_string();
    let agent = logged_agent(
        &home,
        &[("c1", "stopper", "{}"), ("c2", "terminal", &args)],
        vec![("stopper", stopper), ("terminal", never)],
        interrupt,
    );

    let (result, log) =
        super::stream_interrupt_tests::logged(agent.run(vec![Message::user("go")], None)).await;

    assert_cancelled_result(&result.unwrap(), "c2", "terminal");
    let row = |mark: &str| {
        log.lines()
            .find(|row| row.contains(mark) && row.contains("tool=terminal"))
            .unwrap_or_else(|| panic!("no `{mark}` row of the terminal call:\n{log}"))
            .to_string()
    };
    assert!(row("tool call not started").contains(&format!("arguments={args}")));
    assert!(row("tool result").contains(
        "result=[Tool execution cancelled — terminal was abandoned: interrupt requested]"
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_task_of_a_turn_without_a_chat_sees_none() {
    let seen = chats_seen_by_two_calls(None).await;
    assert_eq!(seen, vec![None, None]);
}
