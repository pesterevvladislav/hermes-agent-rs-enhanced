//! The watch of the subscription window in the loop: the number from a response or from the
//! fallback probe, the first step, the stop at the limit, the mode `urgent_finalization` and the
//! report of the plan file.
//!
//! The provider is a fake. Tool handlers block their worker thread, so these tests run on a
//! multi-thread runtime like the tool block tests.

use super::*;
use crate::urgent::Report;
use futures::stream::BoxStream;
use hermes_core::SubscriptionWindow;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::AtomicU32;
use std::time::Duration;

type Handler = Arc<dyn Fn(Value) -> Result<String, ToolError> + Send + Sync>;

fn in_one_hour() -> i64 {
    chrono::Utc::now().timestamp() + 3600
}

/// What one request carried.
struct Seen {
    tools: String,
    messages: Vec<Message>,
    /// The text of the watched file when the request came.
    watched: String,
}

/// Answers the scripted tool calls in order, then "done". Reports `window` as the number of the
/// last response.
struct Fake {
    replies: Mutex<VecDeque<Vec<(String, String, String)>>>,
    seen: Mutex<Vec<Seen>>,
    window: Mutex<Option<SubscriptionWindow>>,
    watch: Mutex<Option<PathBuf>>,
    /// The stored login that the fake reports, like a provider of a subscription.
    account: Mutex<Option<(PathBuf, String)>>,
}

impl Fake {
    fn new(window: Option<(f64, i64)>, replies: &[&[(&str, &str, &str)]]) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(
                replies
                    .iter()
                    .map(|calls| {
                        calls
                            .iter()
                            .map(|(id, name, args)| {
                                (id.to_string(), name.to_string(), args.to_string())
                            })
                            .collect()
                    })
                    .collect(),
            ),
            seen: Mutex::new(Vec::new()),
            window: Mutex::new(window.map(|(left_percent, reset_at)| SubscriptionWindow {
                left_percent,
                reset_at,
            })),
            watch: Mutex::new(None),
            account: Mutex::new(None),
        })
    }

    fn next(&self, messages: &[Message], tools: &[ToolSchema]) -> Message {
        let watched = self
            .watch
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        self.seen.lock().unwrap().push(Seen {
            tools: serde_json::to_string(tools).unwrap(),
            messages: messages.to_vec(),
            watched,
        });
        match self.replies.lock().unwrap().pop_front() {
            Some(calls) => Message::assistant_with_tool_calls(
                None,
                calls
                    .into_iter()
                    .map(|(id, name, arguments)| hermes_core::ToolCall {
                        id,
                        function: hermes_core::FunctionCall { name, arguments },
                    })
                    .collect(),
            ),
            None => Message::assistant("done"),
        }
    }

    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn history(&self, index: usize) -> Vec<Message> {
        self.seen.lock().unwrap()[index].messages.clone()
    }
}

#[async_trait::async_trait]
impl LlmProvider for Fake {
    fn subscription_window(&self) -> Option<SubscriptionWindow> {
        *self.window.lock().unwrap()
    }

    fn subscription_account(&self) -> Option<(PathBuf, String)> {
        self.account.lock().unwrap().clone()
    }

    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        Ok(hermes_core::LlmResponse {
            message: self.next(messages, tools),
            usage: None,
            model: "dummy".into(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        let message = self.next(messages, tools);
        let (content, tool_calls, finish) = match message.tool_calls {
            Some(calls) => (
                None,
                Some(
                    calls
                        .into_iter()
                        .enumerate()
                        .map(|(index, tc)| hermes_core::ToolCallDelta {
                            index: index as u32,
                            id: Some(tc.id),
                            function: Some(hermes_core::FunctionCallDelta {
                                name: Some(tc.function.name),
                                arguments: Some(tc.function.arguments),
                            }),
                        })
                        .collect(),
                ),
                "tool_calls",
            ),
            None => (message.content, None, "stop"),
        };
        let chunks = vec![
            StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content,
                    tool_calls,
                    extra: None,
                }),
                finish_reason: None,
                usage: None,
            },
            StreamChunk {
                delta: None,
                finish_reason: Some(finish.into()),
                usage: None,
            },
        ];
        futures::stream::iter(chunks.into_iter().map(Ok)).boxed()
    }
}

fn schema(name: &str) -> ToolSchema {
    ToolSchema::new(name, "test tool", hermes_core::JsonSchema::new("object"))
}

/// The tools of the turn: `write_file` really writes its `path`, the rest only count.
fn tools(writes: &Arc<AtomicU32>) -> ToolRegistry {
    let write_counter = writes.clone();
    let write_file: Handler = Arc::new(move |args| {
        write_counter.fetch_add(1, Ordering::SeqCst);
        let path = args["path"].as_str().unwrap_or_default();
        std::fs::write(path, "notes").map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        Ok("written".to_string())
    });
    let mut registry = ToolRegistry::new();
    registry.register("write_file", schema("write_file"), write_file);
    registry.register(
        "read_file",
        schema("read_file"),
        Arc::new(|_| Ok("read ok".to_string())),
    );
    registry.register(
        "delegate_task",
        schema("delegate_task"),
        Arc::new(|_| Ok("never reached".to_string())),
    );
    registry.register(
        crate::urgent::TOOL,
        schema(crate::urgent::TOOL),
        Arc::new(|_| Err(ToolError::ExecutionFailed("answered by the loop".into()))),
    );
    registry
}

fn config(home: &Path) -> AgentConfig {
    AgentConfig {
        hermes_home: Some(home.to_string_lossy().to_string()),
        skip_memory: true,
        quiet_mode: true,
        memory_nudge_interval: 0,
        skill_creation_nudge_interval: 0,
        background_review_enabled: false,
        ..Default::default()
    }
}

fn agent_for(fake: &Arc<Fake>, registry: ToolRegistry, home: &Path) -> AgentLoop {
    AgentLoop::new(config(home), Arc::new(registry), fake.clone())
}

fn write_args(path: &Path) -> String {
    serde_json::json!({"path": path, "content": "x"}).to_string()
}

async fn run_turn(
    agent: &AgentLoop,
    stream: bool,
    messages: Vec<Message>,
) -> Result<hermes_core::AgentResult, AgentError> {
    let turn = async {
        if stream {
            agent
                .run_stream(messages, None, Some(Box::new(|_chunk| {})))
                .await
        } else {
            agent.run(messages, None).await
        }
    };
    tokio::time::timeout(Duration::from_secs(10), turn)
        .await
        .expect("the turn must end")
}

fn tool_content(result: &hermes_core::AgentResult, call_id: &str) -> String {
    result
        .messages
        .iter()
        .find(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some(call_id))
        .and_then(|m| m.content.clone())
        .unwrap_or_else(|| panic!("no tool message for {call_id}"))
}

fn go() -> Vec<Message> {
    vec![Message::user("go")]
}

fn text_of(message: &Message) -> String {
    message.content.clone().unwrap_or_default()
}

/// How many notes of the program the history of request `index` holds.
fn notes_in(fake: &Fake, index: usize) -> usize {
    fake.history(index)
        .iter()
        .filter(|m| text_of(m).starts_with("[System note:"))
        .count()
}

/// A project folder with a plan file under `docs/plans`.
fn project(dir: &Path) -> PathBuf {
    let plans = dir.join("docs").join("plans");
    std::fs::create_dir_all(&plans).unwrap();
    let plan = plans.join("work.md");
    std::fs::write(&plan, "# Plan\n").unwrap();
    plan.canonicalize().unwrap()
}

// ---------------------------------------------------------------------------
// The number
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_number_from_the_response_takes_the_first_step_once() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(
        Some((6.0, in_one_hour())),
        &[
            &[("c_read", "read_file", "{}")],
            &[("c_read2", "read_file", "{}")],
        ],
    );
    let writes = Arc::new(AtomicU32::new(0));
    let agent = agent_for(&fake, tools(&writes), home.path());

    run_turn(&agent, false, go()).await.expect("run");

    assert_eq!(fake.requests(), 3);
    let notes = |index: usize| {
        fake.history(index)
            .iter()
            .filter(|m| text_of(m).starts_with("[System note:") && text_of(m).contains("6 %"))
            .count()
    };
    assert_eq!(
        notes(0),
        1,
        "the master gets the note before its first request"
    );
    assert_eq!(notes(2), 1, "and only one note in the whole window");
    assert!(!agent.urgent().is_stopped(), "6 % left is above the stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_child_starts_no_child_at_the_first_step() {
    let home = tempfile::tempdir().unwrap();
    let account = account();
    let fake = Fake::new(
        Some((60.0, in_one_hour())),
        &[
            &[("c_delegate", "delegate_task", r#"{"task":"look"}"#)],
            &[("c_child_read", "read_file", "{}")],
        ],
    );
    *fake.account.lock().unwrap() = Some(account);
    let writes = Arc::new(AtomicU32::new(0));
    let mut registry = tools(&writes);
    // The child reads the file, and the window drops to the first step meanwhile.
    let lowered = fake.clone();
    let reset_at = in_one_hour();
    registry.register(
        "read_file",
        schema("read_file"),
        Arc::new(move |_| {
            *lowered.window.lock().unwrap() = Some(SubscriptionWindow {
                left_percent: 6.0,
                reset_at,
            });
            Ok("read ok".to_string())
        }),
    );
    let agent = agent_for(&fake, registry, home.path());
    let orch = Arc::new(
        crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
            &agent,
            home.path().to_path_buf(),
        ),
    );
    let agent = agent.with_sub_agent_orchestrator(orch);

    run_turn(&agent, false, go()).await.expect("run");

    // The child saw the first step in its own answer and shares the guard of the master: the
    // spawn of another child is refused with the reason, and no second child asked the model.
    let refusal = agent
        .urgent()
        .spawn_refusal(chrono::Utc::now().timestamp())
        .expect("the spawn is refused");
    assert!(
        refusal.contains("No new sub-agent starts"),
        "reason: {refusal}"
    );
    assert_eq!(
        fake.requests(),
        4,
        "master, child twice, master: no second child"
    );
}

fn account() -> (PathBuf, String) {
    (PathBuf::from("/home/user/.state"), "anthropic".to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_background_child_ends_itself_at_the_stop() {
    for stream in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let fake = Fake::new(Some((4.0, in_one_hour())), &[]);
        *fake.account.lock().unwrap() = Some(account());
        let writes = Arc::new(AtomicU32::new(0));
        let mut child = agent_for(&fake, tools(&writes), home.path());
        child.delegate_depth = 1;
        // The master of the same account has stored its login.
        child.urgent().set_master_account(Some(account()));

        let mut messages = go();
        messages.push(Message::assistant("half of the files are done"));
        messages.push(Message::assistant("   "));
        let result = run_turn(&child, stream, messages).await.expect("run");

        assert_eq!(fake.requests(), 0, "the child asks no model at the stop");
        let last = result.messages.last().expect("a message");
        assert_eq!(last.role, MessageRole::Assistant);
        assert!(
            text_of(last).starts_with("Stopped by the program: 4 % of the 5-hour window"),
            "{}",
            text_of(last)
        );
        assert!(
            text_of(last).contains("Last text before the stop:\nhalf of the files are done"),
            "the last text of the child is kept: {}",
            text_of(last)
        );
        assert_eq!(
            result.error.as_deref(),
            Some("stopped by the program: 4 % of the 5-hour window is left")
        );
        assert!(
            !child.urgent().is_stopped(),
            "only the master enters the mode"
        );
        assert!(child.take_urgent_report().is_none());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_child_of_another_account_works_on() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some((4.0, in_one_hour())), &[]);
    *fake.account.lock().unwrap() = Some(account());
    let writes = Arc::new(AtomicU32::new(0));
    let mut child = agent_for(&fake, tools(&writes), home.path());
    child.delegate_depth = 1;
    child.urgent().set_master_account(Some((
        PathBuf::from("/home/user/.state"),
        "openai-codex".into(),
    )));

    let result = run_turn(&child, false, go()).await.expect("run");

    assert_eq!(
        fake.requests(),
        1,
        "the window of another account is not its window"
    );
    assert!(result.finished_naturally);
    assert_eq!(text_of(result.messages.last().unwrap()), "done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_of_a_child_is_not_the_plan_of_the_master() {
    let home = tempfile::tempdir().unwrap();
    let project_dir = tempfile::tempdir().unwrap();
    let plan = project(project_dir.path());
    let fake = Fake::new(None, &[&[("c_plan", "write_file", &write_args(&plan))]]);
    let writes = Arc::new(AtomicU32::new(0));
    let mut child = agent_for(&fake, tools(&writes), home.path());
    child.delegate_depth = 1;

    let result = run_turn(&child, false, go()).await.expect("run");

    assert_eq!(tool_content(&result, "c_plan"), "written");
    assert_eq!(child.urgent().changed_files(), vec![plan.clone()]);
    assert_eq!(
        child.urgent().plan_file(home.path(), "chat"),
        crate::urgent::fallback_plan_file(home.path(), "chat"),
        "a file of a child is no plan file"
    );

    // The master has recorded the plan file and the files before: a write of a child to the
    // plan file changes neither its mark nor the order.
    let fake = Fake::new(None, &[&[("c_plan", "write_file", &write_args(&plan))]]);
    let mut child = agent_for(&fake, tools(&writes), home.path());
    child.delegate_depth = 1;
    let other = project_dir.path().join("other.rs");
    child
        .urgent()
        .note_write_in(plan.clone(), project_dir.path());
    child
        .urgent()
        .note_write_in(other.clone(), project_dir.path());
    run_turn(&child, false, go()).await.expect("run");
    assert_eq!(child.urgent().changed_files(), vec![plan.clone(), other]);
    assert_eq!(child.urgent().plan_file(home.path(), "chat"), plan);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_first_step_starts_no_new_child() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(
        Some((6.0, in_one_hour())),
        &[&[("c_delegate", "delegate_task", r#"{"task":"more work"}"#)]],
    );
    let writes = Arc::new(AtomicU32::new(0));
    let agent = agent_for(&fake, tools(&writes), home.path());
    let orch = Arc::new(
        crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
            &agent,
            home.path().to_path_buf(),
        ),
    );
    let agent = agent.with_sub_agent_orchestrator(orch);

    let result = run_turn(&agent, false, go()).await.expect("run");

    let reply = tool_content(&result, "c_delegate");
    assert!(reply.contains("No new sub-agent starts"), "reason: {reply}");
    assert!(reply.contains("6 %"), "reason names the share: {reply}");
    assert_eq!(fake.requests(), 2, "no child asked the model");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_above_the_first_step_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(
        Some((40.0, in_one_hour())),
        &[&[("c_read", "read_file", "{}")]],
    );
    let writes = Arc::new(AtomicU32::new(0));
    let agent = agent_for(&fake, tools(&writes), home.path());

    run_turn(&agent, false, go()).await.expect("run");

    for index in 0..fake.requests() {
        assert_eq!(notes_in(&fake, index), 0, "no note above the first step");
    }
    assert!(agent.take_urgent_report().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_window_of_the_past_does_not_count() {
    let home = tempfile::tempdir().unwrap();
    let past = chrono::Utc::now().timestamp() - 60;
    let fake = Fake::new(Some((1.0, past)), &[&[("c_read", "read_file", "{}")]]);
    let writes = Arc::new(AtomicU32::new(0));
    let agent = agent_for(&fake, tools(&writes), home.path());

    run_turn(&agent, false, go()).await.expect("run");

    assert!(!agent.urgent().is_stopped());
    assert_eq!(notes_in(&fake, 0), 0, "no note for a window that is over");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_provider_without_a_window_gets_no_steps() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(None, &[&[("c_read", "read_file", "{}")]]);
    let writes = Arc::new(AtomicU32::new(0));
    let agent = agent_for(&fake, tools(&writes), home.path());

    run_turn(&agent, false, go()).await.expect("run");

    assert!(!agent.urgent().is_stopped());
    assert!(fake
        .history(1)
        .iter()
        .all(|m| !text_of(m).starts_with("[System note:")));
    assert!(agent.take_urgent_report().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_probe_stands_in_for_a_missing_header_once_a_minute() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(
        None,
        &[
            &[("c_read", "read_file", "{}")],
            &[("c_read2", "read_file", "{}")],
        ],
    );
    let writes = Arc::new(AtomicU32::new(0));
    let mut agent = agent_for(&fake, tools(&writes), home.path());
    let asked = Arc::new(AtomicU32::new(0));
    let counter = asked.clone();
    let reset_at = in_one_hour();
    agent.set_window_probe(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Some(SubscriptionWindow {
                left_percent: 3.0,
                reset_at,
            })
        })
    }));

    run_turn(&agent, false, go()).await.expect("run");

    assert_eq!(asked.load(Ordering::SeqCst), 1, "at most once a minute");
    assert!(
        agent.urgent().is_stopped(),
        "3 % left from the probe stops the work"
    );
    assert!(text_of(fake.history(0).last().unwrap()).contains("urgent_finalization"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_probe_finishes_after_the_turn_went_on() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(None, &[]);
    let writes = Arc::new(AtomicU32::new(0));
    let mut agent = agent_for(&fake, tools(&writes), home.path());
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let done_tx = Arc::new(Mutex::new(Some(done_tx)));
    agent.set_window_probe(Arc::new(move || {
        let done_tx = done_tx.clone();
        Box::pin(async move {
            // Longer than the wait of the loop.
            tokio::time::sleep(Duration::from_millis(3300)).await;
            if let Some(tx) = done_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            None
        })
    }));

    let result = run_turn(&agent, false, go()).await.expect("run");

    assert!(
        result.finished_naturally,
        "the turn did not wait for the probe"
    );
    tokio::time::timeout(Duration::from_secs(5), done_rx)
        .await
        .expect("the probe was dropped before it finished")
        .expect("the probe sent its mark");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_failed_probe_never_fails_the_turn() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(None, &[&[("c_read", "read_file", "{}")]]);
    let writes = Arc::new(AtomicU32::new(0));
    let mut agent = agent_for(&fake, tools(&writes), home.path());
    agent.set_window_probe(Arc::new(|| Box::pin(async { None })));

    let result = run_turn(&agent, false, go()).await.expect("run");

    assert!(result.finished_naturally);
    assert!(!agent.urgent().is_stopped());
}

// ---------------------------------------------------------------------------
// The stop
// ---------------------------------------------------------------------------

/// The stop at 5 % in a turn that goes on to the end of the mode, plain or streamed.
async fn stop_and_finish(stream: bool) {
    let home = tempfile::tempdir().unwrap();
    let project_dir = tempfile::tempdir().unwrap();
    let plan = project(project_dir.path());
    let other_file = project_dir.path().join("other.txt");
    let fake = Fake::new(
        Some((4.0, in_one_hour())),
        &[
            &[
                ("c_other", "write_file", &write_args(&other_file)),
                ("c_read", "read_file", "{}"),
                ("c_delegate", "delegate_task", r#"{"task":"more"}"#),
                ("c_plan", "write_file", &write_args(&plan)),
            ],
            &[("c_final", "urgent_finalization", "{}")],
        ],
    );
    *fake.watch.lock().unwrap() = Some(plan.clone());
    let writes = Arc::new(AtomicU32::new(0));
    let agent = agent_for(&fake, tools(&writes), home.path());
    // The chat changed the plan file before the stop.
    agent
        .urgent()
        .note_write_in(plan.clone(), &project_dir.path().canonicalize().unwrap());
    let earlier = vec![
        Message::user("earlier question"),
        Message::assistant("earlier answer"),
        Message::user("go"),
    ];

    let result = run_turn(&agent, stream, earlier.clone())
        .await
        .expect("run");

    // The section is in the plan file before the first model request after the stop.
    let at_request = fake.seen.lock().unwrap()[0].watched.clone();
    assert!(
        at_request.contains("## Stop at the limit"),
        "section first: {at_request}"
    );
    assert!(at_request.contains("Left in the 5-hour window: 4.0 %"));
    // Old messages stay, one message is added at the end, the tool list does not change.
    let first = fake.history(0);
    let offset = first.len() - earlier.len() - 1;
    assert!(offset <= 1, "at most the system prompt before the history");
    assert_eq!(&first[offset..offset + 2], &earlier[..2]);
    assert!(text_of(&first[offset + 2]).ends_with("go"));
    // The second request holds the first history unchanged, then only new messages.
    let second = fake.history(1);
    assert_eq!(&second[..first.len()], &first[..]);
    let note = text_of(first.last().unwrap());
    assert!(note.starts_with("[System note:") && note.contains("urgent_finalization"));
    assert!(
        note.contains(&plan.display().to_string()),
        "the note gives the path"
    );
    let all_tools: Vec<String> = fake
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.tools.clone())
        .collect();
    assert!(
        all_tools.windows(2).all(|pair| pair[0] == pair[1]),
        "tool list is stable"
    );
    // Only the plan file is writable; any other tool names the mode.
    let refused = tool_content(&result, "c_other");
    assert!(refused.contains("urgent_finalization") && refused.contains("not available"));
    assert!(!other_file.exists());
    assert_eq!(tool_content(&result, "c_read"), "read ok");
    let delegate = tool_content(&result, "c_delegate");
    assert!(
        delegate.contains("urgent_finalization"),
        "mode named: {delegate}"
    );
    assert_eq!(tool_content(&result, "c_plan"), "written");
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    // The tool succeeds after the change, and the front end gets the path once.
    assert!(tool_content(&result, "c_final").contains(&plan.display().to_string()));
    assert_eq!(agent.take_urgent_report(), Some(Report::Finished(plan)));
    assert_eq!(agent.take_urgent_report(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_stop_writes_the_section_and_opens_the_plan_file_only() {
    stop_and_finish(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_stop_streamed_turn_does_the_same() {
    stop_and_finish(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_tool_refuses_without_a_change_of_the_plan_file() {
    let home = tempfile::tempdir().unwrap();
    let project_dir = tempfile::tempdir().unwrap();
    let plan = project(project_dir.path());
    let fake = Fake::new(
        Some((4.0, in_one_hour())),
        &[&[("c_early", "urgent_finalization", "{}")]],
    );
    let writes = Arc::new(AtomicU32::new(0));
    let agent = agent_for(&fake, tools(&writes), home.path());
    agent
        .urgent()
        .note_write_in(plan.clone(), &project_dir.path().canonicalize().unwrap());

    let result = run_turn(&agent, false, go()).await.expect("run");

    let reply = tool_content(&result, "c_early");
    assert!(reply.contains("did not change"), "reason: {reply}");
    // The turn ended without success: the front end shows the same path and the state.
    assert_eq!(agent.take_urgent_report(), Some(Report::Unfinished(plan)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_tool_refuses_outside_of_the_mode() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(
        Some((60.0, in_one_hour())),
        &[&[("c_out", "urgent_finalization", "{}")]],
    );
    let writes = Arc::new(AtomicU32::new(0));
    let agent = agent_for(&fake, tools(&writes), home.path());

    let result = run_turn(&agent, false, go()).await.expect("run");

    let reply = tool_content(&result, "c_out");
    assert!(reply.contains("is not in it"), "reason: {reply}");
    assert!(agent.take_urgent_report().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_without_a_plan_file_uses_a_private_file_in_the_home() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some((2.0, in_one_hour())), &[]);
    let writes = Arc::new(AtomicU32::new(0));
    let agent = agent_for(&fake, tools(&writes), home.path());
    *agent.session.lock().unwrap() = Some("chat-1".to_string());

    run_turn(&agent, false, go()).await.expect("run");

    let plan = agent.urgent().stopped_plan().expect("mode");
    assert!(
        plan.starts_with(
            home.path()
                .canonicalize()
                .unwrap_or(home.path().to_path_buf())
        ) || plan.starts_with(home.path())
    );
    assert!(plan.ends_with("plans/chat-1.md"), "{}", plan.display());
    assert!(std::fs::read_to_string(&plan)
        .unwrap()
        .contains("## Stop at the limit"));
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&plan).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    // The turn ended with a final answer and no call: the path is reported.
    assert_eq!(agent.take_urgent_report(), Some(Report::Unfinished(plan)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_turn_error_still_reports_the_plan_path() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some((2.0, in_one_hour())), &[]);
    let writes = Arc::new(AtomicU32::new(0));
    let mut agent = agent_for(&fake, tools(&writes), home.path());
    agent.config.max_turns = 0;

    let _ = run_turn(&agent, false, go()).await;

    assert!(matches!(
        agent.take_urgent_report(),
        Some(Report::Unfinished(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_sub_agent_never_starts_the_workflow() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some((1.0, in_one_hour())), &[]);
    let writes = Arc::new(AtomicU32::new(0));
    let mut agent = agent_for(&fake, tools(&writes), home.path());
    agent.delegate_depth = 1;

    run_turn(&agent, false, go()).await.expect("run");

    assert!(!agent.urgent().is_stopped());
    assert_eq!(notes_in(&fake, 0), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn urgent_finalization_window_reset_ends_the_mode() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(Some((2.0, in_one_hour())), &[]);
    let writes = Arc::new(AtomicU32::new(0));
    let agent = agent_for(&fake, tools(&writes), home.path());
    run_turn(&agent, false, go()).await.expect("run");
    assert!(agent.urgent().is_stopped());
    let _ = agent.take_urgent_report();

    // The reset time has passed.
    assert!(agent.urgent().end_if_reset(in_one_hour() + 1));

    assert!(!agent.urgent().is_stopped());
    assert_eq!(agent.take_urgent_report(), Some(Report::Reset));
}
