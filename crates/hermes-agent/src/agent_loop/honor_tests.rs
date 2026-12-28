//! Honor steps in a real turn: the text of a crossed step goes to the end of the new message of
//! the owner, the write tools close and open again, the state survives a new loop, and a loop
//! with honor off sends the same request as before.
//!
//! Tool handlers block their worker thread, so the test runs on a multi-thread runtime.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::stream::BoxStream;
use hermes_core::{FunctionCall, FunctionCallDelta, JsonSchema, StreamDelta, ToolCallDelta};

use super::*;

#[derive(Clone)]
struct Seen {
    messages: Vec<Message>,
    tools: Vec<ToolSchema>,
}

#[derive(Default)]
struct Fake {
    script: Mutex<VecDeque<Message>>,
    seen: Mutex<Vec<Seen>>,
}

impl Fake {
    fn take(&self, messages: &[Message], tools: &[ToolSchema]) -> LlmResponse {
        self.seen.lock().unwrap().push(Seen {
            messages: messages.to_vec(),
            tools: tools.to_vec(),
        });
        let message = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Message::assistant("done"));
        let finish = if message.tool_calls.is_some() {
            "tool_calls"
        } else {
            "stop"
        };
        LlmResponse {
            message,
            usage: None,
            model: "test-model".into(),
            finish_reason: Some(finish.into()),
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn write_next(&self) {
        let call = ToolCall {
            id: "w1".into(),
            function: FunctionCall {
                name: "write_file".into(),
                arguments: serde_json::json!({"path": "a"}).to_string(),
            },
        };
        self.script
            .lock()
            .unwrap()
            .push_back(Message::assistant_with_tool_calls(None, vec![call]));
    }
}

#[async_trait::async_trait]
impl LlmProvider for Fake {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        Ok(self.take(messages, tools))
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
        let response = self.take(messages, tools);
        let mut chunks = Vec::new();
        let mut delta = |content: Option<String>, tool_calls: Option<Vec<ToolCallDelta>>| {
            chunks.push(Ok(StreamChunk {
                delta: Some(StreamDelta {
                    content,
                    tool_calls,
                    extra: None,
                }),
                finish_reason: None,
                usage: None,
            }));
        };
        if let Some(text) = response.message.content.clone().filter(|t| !t.is_empty()) {
            delta(Some(text), None);
        }
        if let Some(calls) = response.message.tool_calls.clone() {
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
            delta(None, Some(deltas));
        }
        chunks.push(Ok(StreamChunk {
            delta: None,
            finish_reason: response.finish_reason,
            usage: None,
        }));
        futures::stream::iter(chunks).boxed()
    }
}

fn build(
    home: &std::path::Path,
    honor: bool,
    session: &str,
    writes: &Arc<AtomicUsize>,
) -> (AgentLoop, Arc<Fake>) {
    let mut registry = ToolRegistry::new();
    registry.register(
        "read_file",
        ToolSchema::new("read_file", "Read a file", JsonSchema::new("object")),
        Arc::new(|_args| Ok("file body".to_string())),
    );
    let counter = writes.clone();
    registry.register(
        "write_file",
        ToolSchema::new("write_file", "Write a file", JsonSchema::new("object")),
        Arc::new(move |_args| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok("written".to_string())
        }),
    );
    let config = AgentConfig {
        model: "test-model".to_string(),
        hermes_home: Some(home.to_string_lossy().into_owned()),
        skip_memory: true,
        honor_enabled: honor,
        honor_journals: Some(home.join("journals").to_string_lossy().into_owned()),
        retry: RetryConfig {
            base_delay_ms: 1,
            max_delay_ms: 1,
            ..RetryConfig::default()
        },
        ..AgentConfig::default()
    };
    let provider = Arc::new(Fake::default());
    let agent = AgentLoop::new(config, Arc::new(registry), provider.clone());
    agent.set_session(session);
    (agent, provider)
}

async fn turn(agent: &AgentLoop, stream: bool, text: &str) {
    agent.set_owner_typed(true);
    untyped_turn(agent, stream, text).await;
}

async fn untyped_turn(agent: &AgentLoop, stream: bool, text: &str) {
    let history = vec![Message::user(text)];
    let done = if stream {
        agent
            .run_stream(history, None, Some(Box::new(|_| {})))
            .await
    } else {
        agent.run(history, None).await
    };
    done.expect("turn");
}

fn last_user(seen: &Seen) -> String {
    let text = seen
        .messages
        .iter()
        .rev()
        .find(|m| m.role == MessageRole::User)
        .and_then(|m| m.content.clone())
        .unwrap_or_default();
    // The request carries a time stamp in front of the message.
    match text
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
    {
        Some((_, body)) => body.to_string(),
        None => text,
    }
}

/// The text of the tool result that the last request of the provider carried.
fn last_tool_result(provider: &Fake) -> String {
    provider
        .seen()
        .last()
        .and_then(|seen| seen.messages.last().and_then(|m| m.content.clone()))
        .unwrap_or_default()
}

const BAN: &str = "never do that again";

/// Writes a valid lesson for every open debt of a session, as the model should.
fn pay(home: &std::path::Path, session: &str) {
    let dir = home.join("lessons");
    std::fs::create_dir_all(&dir).unwrap();
    for debt in crate::honor_lessons::open_debts(home, session) {
        std::fs::write(
            dir.join(format!("{}.md", debt.event)),
            format!(
                "# {}\nWhat: did what the owner had forbidden\nWhy: the owner had banned it before\nRight: ask the owner before such an action\n",
                debt.event
            ),
        )
        .unwrap();
    }
}

/// With writes closed by a step, a lesson file inside the lessons folder can still be written
/// and any other path stays refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closed_edits_still_allow_the_lessons_folder_only() {
    let writes = Arc::new(AtomicUsize::new(0));
    let home = tempfile::tempdir().unwrap();
    let (agent, provider) = build(home.path(), true, "chat", &writes);
    for n in 1..=4 {
        turn(&agent, false, &format!("{BAN} {n}")).await;
    }
    let lessons = home.path().join("lessons");
    std::fs::create_dir_all(&lessons).unwrap();
    let call = |path: &str| ToolCall {
        id: "w1".into(),
        function: FunctionCall {
            name: "write_file".into(),
            arguments: serde_json::json!({ "path": path }).to_string(),
        },
    };
    let link = home.path().join("link");
    std::os::unix::fs::symlink(home.path(), &link).unwrap();
    let outside = [
        "elsewhere.md".to_string(),
        home.path()
            .join("lessons/../x.md")
            .to_string_lossy()
            .into_owned(),
        link.join("x.md").to_string_lossy().into_owned(),
    ];
    for path in outside {
        provider
            .script
            .lock()
            .unwrap()
            .push_back(Message::assistant_with_tool_calls(None, vec![call(&path)]));
        turn(&agent, false, "go").await;
        assert!(
            last_tool_result(&provider).contains("not available in honor review mode"),
            "{path}"
        );
    }
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    let inside = lessons.join("new.md").to_string_lossy().into_owned();
    provider
        .script
        .lock()
        .unwrap()
        .push_back(Message::assistant_with_tool_calls(
            None,
            vec![call(&inside)],
        ));
    turn(&agent, false, "go").await;
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steps_change_the_turn() {
    for stream in [false, true] {
        let proof =
            crate::honor_rules::OwnerProof::for_test(crate::honor_rules::OwnerChannel::Terminal);
        let writes = Arc::new(AtomicUsize::new(0));

        // Honor off: the request is the message of the owner, nothing is read or written.
        let off_home = tempfile::tempdir().unwrap();
        let (off, off_provider) = build(off_home.path(), false, "chat", &writes);
        turn(&off, stream, BAN).await;
        let off_seen = off_provider.seen();
        assert_eq!(last_user(&off_seen[0]), BAN, "stream={stream}");
        assert!(!off_home.path().join("honor_agent_id").exists());
        assert!(!off_home.path().join("honor.db").exists());
        assert!(!off.honor_goal_paused());
        assert_eq!(off.honor_owner_verdict(&proof, 5), None);

        let home = tempfile::tempdir().unwrap();
        let (agent, provider) = build(home.path(), true, "chat", &writes);

        // -5: the last reason. The prefix and the tool list of the request do not change.
        turn(&agent, stream, &format!("{BAN} 1")).await;
        let first = provider.seen()[0].clone();
        let text = last_user(&first);
        assert!(text.starts_with(BAN), "{text}");
        assert!(text.contains("session score is -5"), "{text}");
        assert!(text.contains("Reasons: owner forbade an action"), "{text}");
        assert_eq!(first.tools, off_seen[0].tools, "stream={stream}");
        assert_eq!(first.messages.len(), off_seen[0].messages.len());

        // -10: lessons and the cause before a retry.
        turn(&agent, stream, &format!("{BAN} 2")).await;
        let text = last_user(provider.seen().last().unwrap());
        assert!(text.contains("name the cause"), "{text}");
        assert!(!text.contains("avoid repeating"), "{text}");

        // -15: the write tools are closed for this turn only.
        provider.write_next();
        turn(&agent, stream, &format!("{BAN} 3")).await;
        let text = last_user(&provider.seen()[provider.seen().len() - 2]);
        assert!(text.contains("closed for this turn"), "{text}");
        assert!(
            last_tool_result(&provider).contains("not available in honor review mode"),
            "stream={stream}"
        );
        assert_eq!(writes.load(Ordering::SeqCst), 0);
        // The open lesson debt keeps the write tools closed at -15 and
        // lower, so the second turn still writes nothing until a lesson file pays the debt.
        provider.write_next();
        turn(&agent, stream, "go").await;
        let seen = provider.seen();
        assert_eq!(last_user(&seen[seen.len() - 2]), "go");
        assert_eq!(writes.load(Ordering::SeqCst), 0, "stream={stream}");
        pay(home.path(), "chat");
        provider.write_next();
        turn(&agent, stream, "go").await;
        assert_eq!(writes.load(Ordering::SeqCst), 1, "stream={stream}");

        // -20: closed until the score is above -15.
        turn(&agent, stream, &format!("{BAN} 4")).await;
        let text = last_user(provider.seen().last().unwrap());
        assert!(text.contains("until the score is above -15"), "{text}");
        provider.write_next();
        turn(&agent, stream, "go").await;
        assert_eq!(writes.load(Ordering::SeqCst), 1, "stream={stream}");
        // Ten points lift the score from -20 to -10: the edits open at once, the debt stays.
        assert_eq!(agent.honor_owner_verdict(&proof, 10), Some(10));
        provider.write_next();
        turn(&agent, stream, "go").await;
        assert_eq!(writes.load(Ordering::SeqCst), 2, "stream={stream}");
        pay(home.path(), "chat");
        // -25: the goal is paused, and the state outlives the loop.
        assert!(!agent.honor_goal_paused());
        for n in 5..=7 {
            turn(&agent, stream, &format!("{BAN} {n}")).await;
        }
        let text = last_user(provider.seen().last().unwrap());
        assert!(text.contains("paused"), "{text}");
        assert!(agent.honor_goal_paused());
        let (again, again_provider) = build(home.path(), true, "chat", &writes);
        assert!(again.honor_goal_paused());
        again_provider.write_next();
        turn(&again, stream, "go").await;
        assert_eq!(
            last_user(&again_provider.seen()[0]),
            "go",
            "a step fires once"
        );
        assert_eq!(writes.load(Ordering::SeqCst), 2, "stream={stream}");

        // A new session starts at 0 and does not resume the stopped goal.
        again.set_session("fresh");
        assert!(!again.honor_goal_paused());
        again_provider.write_next();
        turn(&again, stream, "go").await;
        assert_eq!(writes.load(Ordering::SeqCst), 3, "stream={stream}");

        // Positive: an owner command gives +5 and the next turn gets the short text.
        assert_eq!(again.honor_owner_verdict(&proof, 5), Some(5));
        turn(&again, stream, "hi").await;
        let text = last_user(again_provider.seen().last().unwrap());
        assert!(text.contains("verified result"), "{text}");
        assert!(
            text.contains("Approvals, checks and guards stay in force"),
            "{text}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_keeps_the_honor_block_of_its_root_session() {
    let writes = Arc::new(AtomicUsize::new(0));
    let home = tempfile::tempdir().unwrap();
    let (agent, _provider) = build(home.path(), true, "chat", &writes);
    for n in 1..=4 {
        turn(&agent, false, &format!("{BAN} {n}")).await;
    }
    // -20: the root session is closed for writes; a child of it is closed too.
    let (child, child_provider) = build(home.path(), true, "chat::subagent-x", &writes);
    child_provider.write_next();
    turn(&child, false, "go").await;
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    assert!(last_tool_result(&child_provider).contains("not available in honor review mode"));
}

/// A ban in a turn that the caller did not mark as typed by the owner costs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ban_in_an_unmarked_turn_costs_nothing_and_the_mark_is_used_once() {
    let writes = Arc::new(AtomicUsize::new(0));
    let home = tempfile::tempdir().unwrap();
    let (agent, _provider) = build(home.path(), true, "chat", &writes);
    untyped_turn(&agent, false, &format!("{BAN} 1")).await;
    assert_eq!(agent.honor_summary().unwrap().session, 0);
    agent.set_owner_typed(true);
    untyped_turn(&agent, false, &format!("{BAN} 2")).await;
    assert_eq!(agent.honor_summary().unwrap().session, -5);
    untyped_turn(&agent, false, &format!("{BAN} 3")).await;
    assert_eq!(
        agent.honor_summary().unwrap().session,
        -5,
        "the mark does not stay"
    );
}
