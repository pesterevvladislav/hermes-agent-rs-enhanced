//! Planning mode: a turn that holds a `ToolBlockGuard` refuses the blocked
//! tools with a result that names the mode, keeps the tool schemas of the
//! request as they are (they are the head of the cached prompt prefix) and ends
//! the block with the turn. A child agent runs under the same block.
//!
//! Tool handlers block their worker thread, so these tests run on a
//! multi-thread runtime like the interrupt tests.

use super::*;
use crate::sub_agent_orchestrator::{
    SubAgentOrchestrator, SubAgentOrchestratorConfig, SubAgentRequest,
};
use futures::stream::BoxStream;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::AtomicU32;
use std::time::Duration;

type Handler = Arc<dyn Fn(Value) -> Result<String, ToolError> + Send + Sync>;

const PLAN_REFUSAL: &str = "write_file is not available in plan mode";

enum Reply {
    /// Tool calls as (id, tool, arguments).
    Calls(Vec<(String, String, String)>),
    Fail,
}

impl Reply {
    fn calls(calls: &[(&str, &str, &str)]) -> Self {
        Reply::Calls(
            calls
                .iter()
                .map(|(id, name, args)| (id.to_string(), name.to_string(), args.to_string()))
                .collect(),
        )
    }
}

/// What one request carried: the tool schemas as JSON text and the history.
struct Seen {
    tools: String,
    messages: Vec<Message>,
}

/// Answers the scripted replies in order, then "done". Records every request.
struct Script {
    replies: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<Seen>>,
}

impl Script {
    fn new(replies: Vec<Reply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn next(&self, messages: &[Message], tools: &[ToolSchema]) -> Result<Message, AgentError> {
        self.seen.lock().unwrap().push(Seen {
            tools: serde_json::to_string(tools).unwrap(),
            messages: messages.to_vec(),
        });
        match self.replies.lock().unwrap().pop_front() {
            Some(Reply::Calls(calls)) => Ok(Message::assistant_with_tool_calls(
                None,
                calls
                    .into_iter()
                    .map(|(id, name, arguments)| hermes_core::ToolCall {
                        id,
                        function: hermes_core::FunctionCall { name, arguments },
                    })
                    .collect(),
            )),
            Some(Reply::Fail) => Err(AgentError::Config("scripted failure".into())),
            None => Ok(Message::assistant("done")),
        }
    }

    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    /// Content of the tool message for `call_id` in the history of request `index`.
    fn tool_content(&self, index: usize, call_id: &str) -> Option<String> {
        self.seen.lock().unwrap()[index]
            .messages
            .iter()
            .find(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some(call_id))
            .and_then(|m| m.content.clone())
    }
}

#[async_trait::async_trait]
impl LlmProvider for Script {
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
            message: self.next(messages, tools)?,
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
        let message = match self.next(messages, tools) {
            Ok(message) => message,
            Err(error) => return futures::stream::iter(vec![Err(error)]).boxed(),
        };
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

fn counting_handler(counter: &Arc<AtomicU32>, output: &'static str) -> Handler {
    let counter = counter.clone();
    Arc::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(output.to_string())
    })
}

/// The tools of a planning turn: `write_file` really writes its `path`.
struct Tools {
    registry: ToolRegistry,
    writes: Arc<AtomicU32>,
    reads: Arc<AtomicU32>,
}

fn tools() -> Tools {
    let writes = Arc::new(AtomicU32::new(0));
    let reads = Arc::new(AtomicU32::new(0));
    let write_counter = writes.clone();
    let write_file: Handler = Arc::new(move |args| {
        write_counter.fetch_add(1, Ordering::SeqCst);
        let path = args["path"].as_str().unwrap_or_default();
        std::fs::write(path, "written").map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        Ok("written".to_string())
    });
    let mut registry = ToolRegistry::new();
    registry.register("write_file", schema("write_file"), write_file);
    registry.register(
        "read_file",
        schema("read_file"),
        counting_handler(&reads, "read ok"),
    );
    registry.register(
        "delegate_task",
        schema("delegate_task"),
        counting_handler(&Arc::default(), "never reached"),
    );
    Tools {
        registry,
        writes,
        reads,
    }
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

fn agent_for(script: &Arc<Script>, registry: ToolRegistry, home: &Path) -> AgentLoop {
    AgentLoop::new(config(home), Arc::new(registry), script.clone())
}

fn plan_block() -> ToolBlock {
    ToolBlock {
        mode: "plan".into(),
        tools: PLANNING_BLOCKED_TOOLS
            .iter()
            .map(|t| t.to_string())
            .collect(),
        read_only_commands: false,
        only: None,
    }
}

fn write_args(path: &Path) -> String {
    serde_json::json!({"path": path, "content": "x"}).to_string()
}

async fn run_turn(agent: &AgentLoop, stream: bool) -> Result<hermes_core::AgentResult, AgentError> {
    let messages = vec![Message::user("go")];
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

// ---------------------------------------------------------------------------
// The copy of a file before a tool changes it
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_written_file_can_be_rolled_back() {
    use hermes_core::checkpoints::Checkpoints;

    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("note.txt");
    std::fs::write(&file, "before").unwrap();
    let script = Script::new(vec![Reply::calls(&[(
        "c",
        "write_file",
        &write_args(&file),
    )])]);
    let agent = agent_for(&script, tools().registry, home.path());
    agent.checkpoint_turn(Checkpoints::new(home.path(), "s", &[]));

    run_turn(&agent, false).await.unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "written");
    Checkpoints::rollback(home.path(), "s", 1).unwrap();

    assert_eq!(std::fs::read_to_string(&file).unwrap(), "before");
}

// ---------------------------------------------------------------------------
// Only a spelling of the same tool name is run
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_similar_tool_name_is_not_run() {
    for stream in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let script = Script::new(vec![Reply::calls(&[("c_read", "read", "{}")])]);
        let tools = tools();
        let reads = tools.reads.clone();
        let agent = agent_for(&script, tools.registry, home.path());
        let result = run_turn(&agent, stream).await.unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 0, "`read` ran read_file");
        let content = tool_content(&result, "c_read");
        assert!(content.contains("Similar names: read_file"), "{content}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn another_spelling_of_a_tool_name_runs_it() {
    let home = tempfile::tempdir().unwrap();
    let script = Script::new(vec![Reply::calls(&[
        ("c1", "Read_File", r#"{"n":1}"#),
        ("c2", "read-file", r#"{"n":2}"#),
        ("c3", "ReadFile", r#"{"n":3}"#),
        ("c4", "read_file_tool", r#"{"n":4}"#),
    ])]);
    let tools = tools();
    let reads = tools.reads.clone();
    let agent = agent_for(&script, tools.registry, home.path());
    run_turn(&agent, false).await.unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 4);
}

// ---------------------------------------------------------------------------
// A blocked call is not run and the result names the mode
// ---------------------------------------------------------------------------

async fn blocked_write_file_is_refused(stream: bool) {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("plan.txt");
    let script = Script::new(vec![Reply::calls(&[
        ("c_write", "write_file", &write_args(&target)),
        ("c_read", "read_file", "{}"),
    ])]);
    let tools = tools();
    let (writes, reads) = (tools.writes.clone(), tools.reads.clone());
    let agent = agent_for(&script, tools.registry, home.path());

    let _block = agent.block_tools(plan_block());
    let result = run_turn(&agent, stream).await.expect("run");

    assert!(!target.exists(), "a blocked write_file must not write");
    assert_eq!(writes.load(Ordering::SeqCst), 0, "the handler must not run");
    assert_eq!(tool_content(&result, "c_write"), PLAN_REFUSAL);
    assert_eq!(
        reads.load(Ordering::SeqCst),
        1,
        "an allowed tool still runs"
    );
    assert_eq!(tool_content(&result, "c_read"), "read ok");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocked_write_file_is_refused_run() {
    blocked_write_file_is_refused(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocked_write_file_is_refused_run_stream() {
    blocked_write_file_is_refused(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unblocked_turn_still_writes() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("normal.txt");
    let script = Script::new(vec![Reply::calls(&[(
        "c_write",
        "write_file",
        &write_args(&target),
    )])]);
    let tools = tools();
    let agent = agent_for(&script, tools.registry, home.path());

    let result = run_turn(&agent, false).await.expect("run");

    assert!(target.exists());
    assert_eq!(tool_content(&result, "c_write"), "written");
}

#[test]
fn planning_list_names_the_write_and_delegate_tools() {
    for tool in [
        "write_file",
        "patch",
        "skill_manage",
        "delegate_task",
        "send_message",
        "cronjob",
        "ha_call_service",
        "memory",
    ] {
        assert!(PLANNING_BLOCKED_TOOLS.contains(&tool), "{tool}");
    }
    assert_eq!(PLANNING_BLOCKED_TOOLS.len(), 8);
    assert!(
        !PLANNING_BLOCKED_TOOLS.contains(&"terminal"),
        "the prompt forbids changes through the terminal, the tool stays"
    );
}

// ---------------------------------------------------------------------------
// The request is the same as in a normal turn: the cached prefix stays valid
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_schemas_in_the_request_do_not_change() {
    let home = tempfile::tempdir().unwrap();
    let mut seen = Vec::new();
    for blocked in [false, true] {
        let script = Script::new(Vec::new());
        let agent = agent_for(&script, tools().registry, home.path());
        let _block = blocked.then(|| agent.block_tools(plan_block()));
        run_turn(&agent, false).await.expect("run");
        seen.push(script.seen.lock().unwrap()[0].tools.clone());
    }
    assert!(seen[0].contains("write_file"), "the schemas are sent");
    assert_eq!(seen[0], seen[1], "tool schemas must be byte-equal");
}

// ---------------------------------------------------------------------------
// The block ends with the turn: normal end, error, interrupt
// ---------------------------------------------------------------------------

/// A turn after the guard is gone that asks for `write_file` must write.
async fn assert_writes_again(agent: &AgentLoop, script: &Arc<Script>, home: &Path, name: &str) {
    assert!(
        agent.active_tool_block().is_none(),
        "the slot must be empty"
    );
    let target = home.join(name);
    script.replies.lock().unwrap().push_back(Reply::calls(&[(
        "c_again",
        "write_file",
        &write_args(&target),
    )]));
    let result = run_turn(agent, false).await.expect("second turn");
    assert!(target.exists(), "the block must not outlive its guard");
    assert_eq!(tool_content(&result, "c_again"), "written");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn block_ends_after_a_normal_turn() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("first.txt");
    let script = Script::new(vec![Reply::calls(&[(
        "c_write",
        "write_file",
        &write_args(&target),
    )])]);
    let agent = agent_for(&script, tools().registry, home.path());
    {
        let _block = agent.block_tools(plan_block());
        let result = run_turn(&agent, true).await.expect("run");
        assert_eq!(tool_content(&result, "c_write"), PLAN_REFUSAL);
    }
    assert!(!target.exists());
    assert_writes_again(&agent, &script, home.path(), "second.txt").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn block_ends_after_an_error() {
    let home = tempfile::tempdir().unwrap();
    let script = Script::new(vec![Reply::Fail]);
    let agent = agent_for(&script, tools().registry, home.path());
    {
        let _block = agent.block_tools(plan_block());
        assert!(run_turn(&agent, false).await.is_err(), "the provider fails");
    }
    assert_writes_again(&agent, &script, home.path(), "after_error.txt").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn block_ends_after_an_interrupt() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("interrupted.txt");
    let script = Script::new(vec![Reply::calls(&[
        ("c_write", "write_file", &write_args(&target)),
        ("c_stop", "stopper", "{}"),
    ])]);
    let interrupt = InterruptController::new();
    let mut registry = tools().registry;
    let stopper = interrupt.clone();
    let stop: Handler = Arc::new(move |_| {
        stopper.interrupt(None);
        Ok("stopped".to_string())
    });
    registry.register("stopper", schema("stopper"), stop);
    let agent = AgentLoop::with_interrupt(
        config(home.path()),
        Arc::new(registry),
        script.clone(),
        interrupt,
    );
    {
        let _block = agent.block_tools(plan_block());
        // Ok(interrupted) or Err(Interrupted): the block must end either way.
        let _ = run_turn(&agent, false).await;
    }
    assert!(!target.exists(), "the blocked call did not run");
    let _ = agent.interrupt.take_interrupt_graceful();
    assert_writes_again(&agent, &script, home.path(), "after_interrupt.txt").await;
}

#[test]
fn guard_is_owned_and_send() {
    fn assert_send<T: Send + 'static>() {}
    assert_send::<ToolBlockGuard>();
}

// ---------------------------------------------------------------------------
// Children
// ---------------------------------------------------------------------------

fn orchestrator(
    script: &Arc<Script>,
    registry: ToolRegistry,
    home: &Path,
) -> Arc<SubAgentOrchestrator> {
    Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
        parent_config: config(home),
        tool_registry: Arc::new(registry),
        llm_provider: script.clone(),
        parent_interrupt: InterruptController::new(),
        hermes_home: home.to_path_buf(),
        parent_session_id: None,
        timeout: Duration::from_secs(10),
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_request_with_a_block_refuses_the_tool() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("child.txt");
    let script = Script::new(vec![Reply::calls(&[(
        "c_write",
        "write_file",
        &write_args(&target),
    )])]);
    let tools = tools();
    let writes = tools.writes.clone();
    let orch = orchestrator(&script, tools.registry, home.path());

    let out = orch
        .execute(SubAgentRequest {
            task: "write it".into(),
            child_depth: 1,
            max_depth: 4,
            tool_block: Some(plan_block()),
            ..Default::default()
        })
        .await;

    let parsed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["status"], "completed", "{out}");
    assert!(!target.exists(), "a blocked child must not write");
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    // Request 0 asked for the write, request 1 carries the refusal.
    assert_eq!(
        script.tool_content(1, "c_write").as_deref(),
        Some(PLAN_REFUSAL)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_request_without_a_block_still_writes() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("child_free.txt");
    let script = Script::new(vec![Reply::calls(&[(
        "c_write",
        "write_file",
        &write_args(&target),
    )])]);
    let orch = orchestrator(&script, tools().registry, home.path());

    orch.execute(SubAgentRequest {
        task: "write it".into(),
        child_depth: 1,
        max_depth: 4,
        ..Default::default()
    })
    .await;

    assert!(target.exists());
}

/// `/plan` comes while a child runs: the child reads the block of its parent at
/// every tool batch. A block without the write ban (`/sync`) does not reach it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_write_ban_of_the_parent_reaches_a_child_without_a_block() {
    for (block, written) in [(read_only_block(), false), (plan_block(), true)] {
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("child.txt");
        let script = Script::new(vec![Reply::calls(&[(
            "c_write",
            "write_file",
            &write_args(&target),
        )])]);
        let agent = agent_for(&script, tools().registry, home.path());
        let orch = Arc::new(SubAgentOrchestrator::from_parent(
            &agent,
            home.path().to_path_buf(),
        ));

        let _block = agent.block_tools(block);
        orch.execute(SubAgentRequest {
            task: "write it".into(),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        })
        .await;

        assert_eq!(target.exists(), written);
    }
}

/// The parent has an orchestrator: `delegate_task` takes the orchestrated path,
/// which must refuse a blocked call too, without starting a child.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocked_delegate_task_starts_no_child() {
    let home = tempfile::tempdir().unwrap();
    let script = Script::new(vec![Reply::calls(&[(
        "c_delegate",
        "delegate_task",
        r#"{"task":"write a file"}"#,
    )])]);
    let agent = agent_for(&script, tools().registry, home.path());
    let orch = Arc::new(SubAgentOrchestrator::from_parent(
        &agent,
        home.path().to_path_buf(),
    ));
    let agent = agent.with_sub_agent_orchestrator(orch);

    let _block = agent.block_tools(plan_block());
    let result = run_turn(&agent, false).await.expect("run");

    assert_eq!(
        tool_content(&result, "c_delegate"),
        "delegate_task is not available in plan mode"
    );
    assert_eq!(script.requests(), 2, "only the parent asked the model");
}

/// A block that lets `delegate_task` through must still hold for the child it
/// starts: the child has every tool of its parent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_of_a_blocked_turn_inherits_the_block() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("grandchild.txt");
    // Requests: 0 parent delegates, 1 child writes, 2 child ends, 3 parent ends.
    let script = Script::new(vec![
        Reply::calls(&[("c_delegate", "delegate_task", r#"{"task":"write a file"}"#)]),
        Reply::calls(&[("c_write", "write_file", &write_args(&target))]),
    ]);
    let tools = tools();
    let writes = tools.writes.clone();
    let agent = agent_for(&script, tools.registry, home.path());
    let orch = Arc::new(SubAgentOrchestrator::from_parent(
        &agent,
        home.path().to_path_buf(),
    ));
    let agent = agent.with_sub_agent_orchestrator(orch);

    let _block = agent.block_tools(ToolBlock {
        mode: "plan".into(),
        tools: vec!["write_file".into()],
        read_only_commands: false,
        only: None,
    });
    run_turn(&agent, false).await.expect("run");

    assert_eq!(script.requests(), 4, "the child ran");
    assert!(!target.exists(), "the child must not write under a block");
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    assert_eq!(
        script.tool_content(2, "c_write").as_deref(),
        Some(PLAN_REFUSAL)
    );
}

// ---------------------------------------------------------------------------
// Read-only commands: a tool of the turn runs inside the scope of its block
// ---------------------------------------------------------------------------

/// Registers `probe`: it records whether the commands of its call must be read-only.
fn with_probe(registry: &mut ToolRegistry) -> Arc<Mutex<Vec<bool>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorder = seen.clone();
    let probe: Handler = Arc::new(move |_| {
        recorder
            .lock()
            .unwrap()
            .push(hermes_core::read_only::commands_are_read_only());
        Ok("probed".to_string())
    });
    registry.register("probe", schema("probe"), probe);
    seen
}

fn read_only_block() -> ToolBlock {
    ToolBlock {
        read_only_commands: true,
        ..plan_block()
    }
}

fn probe_call(id: &str) -> Reply {
    Reply::calls(&[(id, "probe", "{}")])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_runs_in_the_read_only_scope_under_a_flagged_block() {
    let home = tempfile::tempdir().unwrap();
    let script = Script::new(vec![probe_call("c_probe")]);
    let mut tools = tools();
    let seen = with_probe(&mut tools.registry);
    let agent = agent_for(&script, tools.registry, home.path());

    let _block = agent.block_tools(read_only_block());
    let result = run_turn(&agent, false).await.expect("run");

    assert_eq!(tool_content(&result, "c_probe"), "probed");
    assert_eq!(*seen.lock().unwrap(), vec![true]);
    assert!(
        !hermes_core::read_only::commands_are_read_only(),
        "the scope must not leak into the caller"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_runs_outside_the_scope_without_the_flag_or_the_block() {
    for (name, block) in [("plain block", Some(plan_block())), ("no block", None)] {
        let home = tempfile::tempdir().unwrap();
        let script = Script::new(vec![probe_call("c_probe")]);
        let mut tools = tools();
        let seen = with_probe(&mut tools.registry);
        let agent = agent_for(&script, tools.registry, home.path());

        let _block = block.map(|b| agent.block_tools(b));
        run_turn(&agent, true).await.expect("run");

        assert_eq!(*seen.lock().unwrap(), vec![false], "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn next_turn_after_the_guard_is_dropped_is_not_read_only() {
    let home = tempfile::tempdir().unwrap();
    let script = Script::new(vec![probe_call("c_first")]);
    let mut tools = tools();
    let seen = with_probe(&mut tools.registry);
    let agent = agent_for(&script, tools.registry, home.path());
    {
        let _block = agent.block_tools(read_only_block());
        run_turn(&agent, false).await.expect("first turn");
    }
    script
        .replies
        .lock()
        .unwrap()
        .push_back(probe_call("c_second"));
    run_turn(&agent, false).await.expect("second turn");

    assert_eq!(*seen.lock().unwrap(), vec![true, false]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_of_a_flagged_turn_runs_its_tools_in_the_read_only_scope() {
    let home = tempfile::tempdir().unwrap();
    // Requests: 0 parent delegates, 1 child probes, 2 child ends, 3 parent ends.
    let script = Script::new(vec![
        Reply::calls(&[("c_delegate", "delegate_task", r#"{"task":"look"}"#)]),
        probe_call("c_probe"),
    ]);
    let mut tools = tools();
    let seen = with_probe(&mut tools.registry);
    let agent = agent_for(&script, tools.registry, home.path());
    let orch = Arc::new(SubAgentOrchestrator::from_parent(
        &agent,
        home.path().to_path_buf(),
    ));
    let agent = agent.with_sub_agent_orchestrator(orch);

    let _block = agent.block_tools(ToolBlock {
        mode: "plan".into(),
        tools: vec!["write_file".into()],
        read_only_commands: true,
        only: None,
    });
    run_turn(&agent, false).await.expect("run");

    assert_eq!(script.requests(), 4, "the child ran");
    assert_eq!(*seen.lock().unwrap(), vec![true]);
}

// ---------------------------------------------------------------------------
// A refused call is a rule of the mode, not a tool failure: no auto-rollback
// ---------------------------------------------------------------------------

/// `count` calls of `tool` with the ids `{prefix}1` .. `{prefix}{count}`. The
/// arguments differ per call: the loop drops a repeat of the same name and
/// arguments before it runs the batch.
fn numbered_calls(tool: &str, prefix: &str, count: usize) -> Vec<(String, String, String)> {
    (1..=count)
        .map(|i| {
            let args = serde_json::json!({ "n": i }).to_string();
            (format!("{prefix}{i}"), tool.to_string(), args)
        })
        .collect()
}

fn has_rollback_notice(messages: &[Message]) -> bool {
    messages.iter().any(|m| {
        m.content
            .as_deref()
            .is_some_and(|c| c.contains("Auto-rollback"))
    })
}

/// The planning tools plus `flaky`, an allowed tool that always fails.
fn tools_with_flaky() -> ToolRegistry {
    let mut registry = tools().registry;
    let fail: Handler = Arc::new(|_| Err(ToolError::ExecutionFailed("boom".into())));
    registry.register("flaky", schema("flaky"), fail);
    registry
}

/// Runs one answer with `calls` under the plan block, with the default
/// rollback threshold. Returns the script and the result of the turn.
async fn run_calls_under_block(
    calls: Vec<(String, String, String)>,
    stream: bool,
) -> (Arc<Script>, hermes_core::AgentResult) {
    let home = tempfile::tempdir().unwrap();
    let script = Script::new(vec![Reply::Calls(calls)]);
    let agent = agent_for(&script, tools_with_flaky(), home.path());
    assert_eq!(agent.config.rollback_on_tool_error_threshold, 3);

    let _block = agent.block_tools(plan_block());
    let result = run_turn(&agent, stream).await.expect("run");
    (script, result)
}

async fn refused_calls_do_not_roll_back(stream: bool) {
    let calls = numbered_calls("write_file", "w", 3);
    let (script, result) = run_calls_under_block(calls, stream).await;

    assert_eq!(script.requests(), 2, "the model answers after the refusals");
    let second = script.seen.lock().unwrap()[1].messages.clone();
    assert!(
        !has_rollback_notice(&second) && !has_rollback_notice(&result.messages),
        "a refused call is not a tool failure: {second:?}"
    );
    for id in ["w1", "w2", "w3"] {
        assert_eq!(
            script.tool_content(1, id).as_deref(),
            Some(PLAN_REFUSAL),
            "the model must read the refusal of {id}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_calls_do_not_roll_back_run() {
    refused_calls_do_not_roll_back(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_calls_do_not_roll_back_run_stream() {
    refused_calls_do_not_roll_back(true).await;
}

/// Three refusals and one real failure are one failure: below the threshold.
async fn refusals_plus_one_failure_do_not_roll_back(stream: bool) {
    let mut calls = numbered_calls("write_file", "w", 3);
    calls.extend(numbered_calls("flaky", "f", 1));
    let (script, result) = run_calls_under_block(calls, stream).await;

    assert_eq!(script.requests(), 2);
    let second = script.seen.lock().unwrap()[1].messages.clone();
    assert!(
        !has_rollback_notice(&second) && !has_rollback_notice(&result.messages),
        "1 failure is below the threshold: {second:?}"
    );
    assert_eq!(script.tool_content(1, "w1").as_deref(), Some(PLAN_REFUSAL));
    assert!(
        script.tool_content(1, "f1").is_some(),
        "the real failure stays in the history"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refusals_plus_one_failure_do_not_roll_back_run() {
    refusals_plus_one_failure_do_not_roll_back(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refusals_plus_one_failure_do_not_roll_back_run_stream() {
    refusals_plus_one_failure_do_not_roll_back(true).await;
}

/// The block does not hide real failures of an allowed tool from the count.
async fn real_failures_under_a_block_still_roll_back(stream: bool) {
    let calls = numbered_calls("flaky", "f", 3);
    let (script, _result) = run_calls_under_block(calls, stream).await;

    assert_eq!(script.requests(), 2);
    let second = script.seen.lock().unwrap()[1].messages.clone();
    assert!(
        has_rollback_notice(&second),
        "three real failures must roll back: {second:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_failures_under_a_block_still_roll_back_run() {
    real_failures_under_a_block_still_roll_back(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_failures_under_a_block_still_roll_back_run_stream() {
    real_failures_under_a_block_still_roll_back(true).await;
}

// ---------------------------------------------------------------------------
// The background review waits for a normal turn: it starts a fresh agent that
// has no block, so after a planning turn it could write skills or memory.
// ---------------------------------------------------------------------------

/// An agent with the background review on and a skill nudge interval that one
/// model iteration already reaches.
fn reviewing_agent(script: &Arc<Script>, home: &Path) -> AgentLoop {
    let mut tools = tools();
    tools.registry.register(
        "skill_manage",
        schema("skill_manage"),
        counting_handler(&Arc::default(), "skill saved"),
    );
    let cfg = AgentConfig {
        skill_creation_nudge_interval: 1,
        background_review_enabled: true,
        ..config(home)
    };
    AgentLoop::new(cfg, Arc::new(tools.registry), script.clone())
}

fn iters_since_skill(agent: &AgentLoop) -> u32 {
    agent.evolution_counters.lock().unwrap().iters_since_skill
}

async fn planning_turn_starts_no_background_review(stream: bool) {
    let home = tempfile::tempdir().unwrap();
    let script = Script::new(vec![Reply::calls(&[("c_read", "read_file", "{}")])]);
    let agent = reviewing_agent(&script, home.path());

    let _block = agent.block_tools(plan_block());
    run_turn(&agent, stream).await.expect("planning turn");

    assert!(
        iters_since_skill(&agent) >= 1,
        "the nudge counter stays for the next normal turn"
    );
    // The turn made two requests; a review would be a third.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        script.requests(),
        2,
        "no review request after a planning turn"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn planning_turn_starts_no_background_review_run() {
    planning_turn_starts_no_background_review(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn planning_turn_starts_no_background_review_run_stream() {
    planning_turn_starts_no_background_review(true).await;
}

async fn background_review_runs_after_the_next_normal_turn(stream: bool) {
    let home = tempfile::tempdir().unwrap();
    let script = Script::new(vec![Reply::calls(&[("c_read", "read_file", "{}")])]);
    let agent = reviewing_agent(&script, home.path());

    {
        let _block = agent.block_tools(plan_block());
        run_turn(&agent, stream).await.expect("planning turn");
    }
    script
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::calls(&[("c_read2", "read_file", "{}")]));
    run_turn(&agent, stream).await.expect("normal turn");

    // Two requests of the planning turn, two of the normal turn, then the review.
    let deadline = Instant::now() + Duration::from_secs(10);
    while script.requests() < 5 {
        assert!(Instant::now() < deadline, "no review after the normal turn");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let review = script.seen.lock().unwrap()[4].messages.last().cloned();
    assert_eq!(
        review.and_then(|m| m.content).as_deref(),
        Some(SKILL_REVIEW_PROMPT)
    );
    assert_eq!(iters_since_skill(&agent), 0, "the review took the counter");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn background_review_runs_after_the_next_normal_turn_run() {
    background_review_runs_after_the_next_normal_turn(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn background_review_runs_after_the_next_normal_turn_run_stream() {
    background_review_runs_after_the_next_normal_turn(true).await;
}

// A planning turn must not use up the memory interval: the review it could not
// start would be lost for a whole interval.

fn memory_agent(script: &Arc<Script>, home: &Path) -> AgentLoop {
    let mut tools = tools();
    tools.registry.register(
        "memory",
        schema("memory"),
        counting_handler(&Arc::default(), "memory saved"),
    );
    let cfg = AgentConfig {
        // The review is due at the second turn.
        memory_nudge_interval: 2,
        background_review_enabled: true,
        ..config(home)
    };
    AgentLoop::new(cfg, Arc::new(tools.registry), script.clone())
}

fn turns_since_memory(agent: &AgentLoop) -> u32 {
    agent.evolution_counters.lock().unwrap().turns_since_memory
}

async fn planning_turn_leaves_the_memory_interval_alone(stream: bool) {
    let home = tempfile::tempdir().unwrap();
    let script = Script::new(vec![Reply::calls(&[("c_1", "read_file", "{}")])]);
    let agent = memory_agent(&script, home.path());

    run_turn(&agent, stream).await.expect("normal turn");
    assert_eq!(turns_since_memory(&agent), 1);

    // This turn would be the second one: due, but a review cannot start.
    script
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::calls(&[("c_2", "read_file", "{}")]));
    {
        let _block = agent.block_tools(plan_block());
        run_turn(&agent, stream).await.expect("planning turn");
    }
    assert_eq!(
        turns_since_memory(&agent),
        1,
        "the planning turn is not counted"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(script.requests(), 4, "no review after a planning turn");

    script
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::calls(&[("c_3", "read_file", "{}")]));
    run_turn(&agent, stream).await.expect("next normal turn");

    // Two requests per turn, then the review of the third turn.
    let deadline = Instant::now() + Duration::from_secs(5);
    while script.requests() < 7 {
        assert!(
            Instant::now() < deadline,
            "no memory review after the normal turn"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let review = script.seen.lock().unwrap()[6].messages.last().cloned();
    assert_eq!(
        review.and_then(|m| m.content).as_deref(),
        Some(MEMORY_REVIEW_PROMPT)
    );
    assert_eq!(turns_since_memory(&agent), 0, "the review took the counter");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn planning_turn_leaves_the_memory_interval_alone_run() {
    planning_turn_leaves_the_memory_interval_alone(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn planning_turn_leaves_the_memory_interval_alone_run_stream() {
    planning_turn_leaves_the_memory_interval_alone(true).await;
}
