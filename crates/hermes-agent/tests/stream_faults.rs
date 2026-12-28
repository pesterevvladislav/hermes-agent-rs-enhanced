//! Faults of a model server, played by a local fake: split letters, in-band
//! errors, dropped and stalled connections, error statuses.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use hermes_agent::agent_builder::build_provider;
use hermes_agent::agent_loop::ToolRegistry;
use hermes_agent::ollama::OllamaProvider;
use hermes_agent::{
    AgentConfig, AgentLoop, AnthropicProvider, GenericProvider, InterruptController, RetryConfig,
    SubAgentOrchestrator, SubAgentOrchestratorConfig, SubAgentRequest,
};
use hermes_config::{GatewayConfig, LlmProviderConfig};
use hermes_core::{AgentError, LlmProvider, Message, StreamChunk};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// What the server does after the parts of a reply.
#[derive(Clone, Copy)]
enum End {
    Done,
    Cut,
    Stall,
}

#[derive(Clone)]
struct Reply {
    status: &'static str,
    headers: &'static str,
    parts: Vec<Vec<u8>>,
    end: End,
}

fn reply(parts: &[&str], end: End) -> Reply {
    Reply {
        status: "200 OK",
        headers: "",
        parts: parts.iter().map(|p| p.as_bytes().to_vec()).collect(),
        end,
    }
}

fn failure(status: &'static str, headers: &'static str) -> Reply {
    Reply {
        status,
        headers,
        ..reply(&[r#"{"error":{"message":"busy"}}"#], End::Done)
    }
}

/// Serve `replies` in order, the last one repeats. Returns the base URL and the
/// JSON bodies of the model requests.
async fn serve(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let replies = replies.clone();
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let (path, body) = loop {
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&raw[..end]).to_lowercase();
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0usize);
                    if raw.len() >= end + 4 + length {
                        let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                        break (path, raw[end + 4..].to_vec());
                    }
                };
                let answer = if path.ends_with("/api/show") {
                    reply(&[r#"{"capabilities":["completion","tools"]}"#], End::Done)
                } else {
                    let index = {
                        let mut seen = seen.lock().unwrap();
                        seen.push(serde_json::from_slice(&body).unwrap_or(Value::Null));
                        seen.len() - 1
                    };
                    replies[index.min(replies.len() - 1)].clone()
                };
                let head = format!(
                    "HTTP/1.1 {}\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n{}\r\n",
                    answer.status, answer.headers
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.flush().await;
                for part in &answer.parts {
                    let _ = socket
                        .write_all(format!("{:x}\r\n", part.len()).as_bytes())
                        .await;
                    let _ = socket.write_all(part).await;
                    let _ = socket.write_all(b"\r\n").await;
                    let _ = socket.flush().await;
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                match answer.end {
                    End::Done => {
                        let _ = socket.write_all(b"0\r\n\r\n").await;
                        let _ = socket.shutdown().await;
                    }
                    End::Cut => {}
                    End::Stall => tokio::time::sleep(Duration::from_secs(120)).await,
                }
            });
        }
    });
    (url, requests)
}

async fn collect(provider: &dyn LlmProvider) -> Vec<Result<StreamChunk, AgentError>> {
    let messages = [Message::user("hi")];
    let stream = provider.chat_completion_stream(&messages, &[], None, None, None, None);
    tokio::time::timeout(Duration::from_secs(15), stream.collect())
        .await
        .expect("the stream never ended")
}

fn text(chunks: &[Result<StreamChunk, AgentError>]) -> String {
    chunks
        .iter()
        .flatten()
        .filter_map(|c| c.delta.as_ref()?.content.clone())
        .collect()
}

fn error(chunks: &[Result<StreamChunk, AgentError>]) -> String {
    chunks
        .iter()
        .find_map(|c| c.as_ref().err())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("no error, text: {:?}", text(chunks)))
}

fn generic(url: &str) -> GenericProvider {
    GenericProvider::new(url, "fixture", "fixture-model")
}

fn anthropic(url: &str) -> AnthropicProvider {
    AnthropicProvider::new("fixture")
        .with_base_url(url)
        .with_model("claude-opus-5-5")
}

fn agent(provider: GenericProvider) -> AgentLoop {
    let config = AgentConfig {
        max_turns: 1,
        retry: RetryConfig {
            base_delay_ms: 1,
            max_delay_ms: 1,
            ..RetryConfig::default()
        },
        ..AgentConfig::default()
    };
    AgentLoop::new(config, Arc::new(ToolRegistry::new()), Arc::new(provider))
}

const WHOLE: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"whole\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
const HALF: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ha\"}}]}\n\n";
const JSON_OK: &str = r#"{"model":"fixture-model","choices":[{"message":{"role":"assistant","content":"whole"},"finish_reason":"stop"}]}"#;

fn split_inside(text: &str, letter: char) -> (Vec<u8>, Vec<u8>) {
    let at = text.find(letter).unwrap() + 1;
    (
        text.as_bytes()[..at].to_vec(),
        text.as_bytes()[at..].to_vec(),
    )
}

#[tokio::test]
async fn compatible_stream_keeps_a_letter_split_between_chunks() {
    let (head, tail) = split_inside(
        "data: {\"choices\":[{\"delta\":{\"content\":\"моя\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        'я',
    );
    let (url, _) = serve(vec![Reply {
        parts: vec![head, tail],
        ..reply(&[], End::Done)
    }])
    .await;
    assert_eq!(text(&collect(&generic(&url)).await), "моя");
}

#[tokio::test]
async fn anthropic_stream_keeps_a_letter_split_between_chunks() {
    let (head, tail) = split_inside(
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"моя\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        'я',
    );
    let (url, _) = serve(vec![Reply {
        parts: vec![head, tail],
        ..reply(&[], End::Done)
    }])
    .await;
    assert_eq!(text(&collect(&anthropic(&url)).await), "моя");
}

#[tokio::test]
async fn anthropic_error_event_fails_the_request() {
    let (url, _) = serve(vec![reply(
        &[
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"par\"}}\n\n",
            "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n",
        ],
        End::Done,
    )])
    .await;
    let failure = error(&collect(&anthropic(&url)).await);
    assert!(failure.contains("API error 529"), "{failure}");
    assert!(failure.contains("Overloaded"), "{failure}");
}

#[tokio::test]
async fn compatible_stream_error_object_fails_the_request() {
    let (url, _) = serve(vec![reply(
        &[
            HALF,
            "data: {\"error\":{\"code\":502,\"message\":\"Provider disconnected\"},\"choices\":[{\"delta\":{\"content\":\"\"},\"finish_reason\":\"error\"}]}\n\n",
            "data: [DONE]\n\n",
        ],
        End::Done,
    )])
    .await;
    let failure = error(&collect(&generic(&url)).await);
    assert!(failure.contains("API error 502"), "{failure}");
    assert!(failure.contains("Provider disconnected"), "{failure}");
}

async fn streamed_answer(replies: Vec<Reply>) -> (Result<String, String>, usize) {
    let (url, requests) = serve(replies).await;
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        agent(generic(&url)).run_stream(vec![Message::user("hi")], None, Some(Box::new(|_| {}))),
    )
    .await
    .expect("the turn never ended");
    let answer = result
        .map(|r| {
            r.messages
                .last()
                .and_then(|m| m.content.clone())
                .unwrap_or_default()
        })
        .map_err(|e| e.to_string());
    let count = requests.lock().unwrap().len();
    (answer, count)
}

#[tokio::test]
async fn cut_stream_is_requested_again() {
    let (answer, requests) =
        streamed_answer(vec![reply(&[HALF], End::Cut), reply(&[WHOLE], End::Done)]).await;
    assert_eq!(requests, 2, "{answer:?}");
    assert_eq!(answer, Ok("whole".to_string()));
}

#[tokio::test]
async fn stream_without_an_end_marker_is_requested_again() {
    let (answer, requests) =
        streamed_answer(vec![reply(&[HALF], End::Done), reply(&[WHOLE], End::Done)]).await;
    assert_eq!(requests, 2, "{answer:?}");
    assert_eq!(answer, Ok("whole".to_string()));
}

#[tokio::test]
async fn cloudflare_statuses_are_retried() {
    for status in ["520 Unknown", "522 Unknown", "524 Unknown", "529 Unknown"] {
        let (answer, requests) =
            streamed_answer(vec![failure(status, ""), reply(&[WHOLE], End::Done)]).await;
        assert_eq!(requests, 2, "{status}: {answer:?}");
    }
}

#[tokio::test]
async fn streamed_turn_waits_for_retry_after() {
    let started = Instant::now();
    let (answer, requests) = streamed_answer(vec![
        failure("429 Too Many Requests", "retry-after: 2\r\n"),
        reply(&[WHOLE], End::Done),
    ])
    .await;
    assert_eq!(requests, 2, "{answer:?}");
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "retried after {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn plain_turn_waits_for_retry_after() {
    let (url, requests) = serve(vec![
        failure("503 Service Unavailable", "retry-after: 2\r\n"),
        reply(&[JSON_OK], End::Done),
    ])
    .await;
    let started = Instant::now();
    let result = agent(generic(&url))
        .run(vec![Message::user("hi")], None)
        .await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(requests.lock().unwrap().len(), 2);
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "retried after {:?}",
        started.elapsed()
    );
}

const IDLE: Duration = Duration::from_millis(500);

#[tokio::test]
async fn stalled_compatible_stream_fails_within_the_limit() {
    let (url, _) = serve(vec![reply(&[HALF], End::Stall)]).await;
    let failure = error(&collect(&generic(&url).with_stream_idle(IDLE)).await);
    assert!(failure.contains("Timeout"), "{failure}");
}

#[tokio::test]
async fn stalled_anthropic_stream_fails_within_the_limit() {
    let (url, _) = serve(vec![reply(&[": ping\n\n"], End::Stall)]).await;
    let failure = error(&collect(&anthropic(&url).with_stream_idle(IDLE)).await);
    assert!(failure.contains("Timeout"), "{failure}");
}

#[tokio::test]
async fn stalled_ollama_stream_fails_within_the_limit() {
    let line = "{\"message\":{\"role\":\"assistant\",\"content\":\"ha\"},\"done\":false}\n";
    let (url, _) = serve(vec![reply(&[line], End::Stall)]).await;
    let provider = OllamaProvider::new(url, "fixture-model").with_stream_idle(IDLE);
    let failure = error(&collect(&provider).await);
    assert!(failure.contains("Timeout"), "{failure}");
}

/// The provider that the user's config describes, with `url` as its server.
fn configured(url: &str, settings: LlmProviderConfig) -> Arc<dyn LlmProvider> {
    let mut config = GatewayConfig::default();
    config.llm_providers.insert(
        "local-box".into(),
        LlmProviderConfig {
            api_key: Some("fixture".into()),
            base_url: Some(url.into()),
            ..settings
        },
    );
    build_provider(&config, "local-box:fixture-model")
}

async fn ask(provider: &dyn LlmProvider) -> Result<(), AgentError> {
    provider
        .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
        .await
        .map(|_| ())
}

#[tokio::test]
async fn provider_settings_reach_the_request() {
    let (url, requests) = serve(vec![reply(&[JSON_OK], End::Done)]).await;
    let provider = configured(
        &url,
        LlmProviderConfig {
            max_tokens: Some(1000),
            temperature: Some(0.25),
            extra_body: Some(serde_json::json!({"top_k": 5})),
            ..Default::default()
        },
    );
    ask(provider.as_ref()).await.unwrap();
    let body = requests.lock().unwrap()[0].clone();
    assert_eq!(body["max_tokens"], 1000, "{body}");
    assert_eq!(body["temperature"], 0.25, "{body}");
    assert_eq!(body["top_k"], 5, "{body}");
}

#[tokio::test]
async fn provider_rate_limit_spaces_the_requests() {
    let (url, _) = serve(vec![reply(&[JSON_OK], End::Done)]).await;
    // 200 requests a minute: one every 300 ms.
    let provider = configured(
        &url,
        LlmProviderConfig {
            rate_limit: Some(200),
            ..Default::default()
        },
    );
    let started = Instant::now();
    ask(provider.as_ref()).await.unwrap();
    ask(provider.as_ref()).await.unwrap();
    assert!(
        started.elapsed() >= Duration::from_millis(290),
        "two requests in {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn provider_stale_timeout_limits_a_stalled_stream() {
    let (url, _) = serve(vec![reply(&[HALF], End::Stall)]).await;
    let provider = configured(
        &url,
        LlmProviderConfig {
            stale_timeout_seconds: Some(1),
            ..Default::default()
        },
    );
    let failure = error(&collect(provider.as_ref()).await);
    assert!(failure.contains("Timeout"), "{failure}");
}

#[tokio::test]
async fn new_claude_on_a_compatible_server_gets_no_temperature() {
    let (url, requests) = serve(vec![reply(&[JSON_OK], End::Done)]).await;
    generic(&url)
        .chat_completion(
            &[Message::user("hi")],
            &[],
            None,
            Some(0.3),
            Some("anthropic/claude-opus-5-5"),
            None,
        )
        .await
        .unwrap();
    let body = requests.lock().unwrap()[0].clone();
    assert!(body.get("temperature").is_none(), "{body}");
}

#[tokio::test]
async fn stalled_plain_answer_fails_within_the_limit() {
    let (url, _) = serve(vec![reply(&[], End::Stall)]).await;
    let providers: [Box<dyn LlmProvider>; 3] = [
        Box::new(generic(&url).with_stream_idle(IDLE)),
        Box::new(anthropic(&url).with_stream_idle(IDLE)),
        Box::new(OllamaProvider::new(url.clone(), "fixture-model").with_stream_idle(IDLE)),
    ];
    for provider in providers {
        let messages = [Message::user("hi")];
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            provider.chat_completion(&messages, &[], None, None, None, None),
        )
        .await
        .expect("the request never ended");
        assert!(result.is_err(), "{result:?}");
    }
}

/// The answer "done" of an OpenAI-compatible server.
const DONE: &str =
    r#"{"choices":[{"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}]}"#;

/// Make the profile `name` below `home` and return its folder. The server at
/// `url` serves its model `box:profile-model`.
fn make_profile(home: &std::path::Path, name: &str, url: &str) -> std::path::PathBuf {
    let profile = home.join("profiles").join(name);
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(
        profile.join("config.yaml"),
        format!(
            "model: \"box:profile-model\"\nllm_providers:\n  box:\n    base_url: {url}\n    api_key: fixture\n"
        ),
    )
    .unwrap();
    profile
}

#[tokio::test]
async fn a_child_with_a_profile_asks_the_model_of_that_profile() {
    let (url, requests) = serve(vec![reply(&[DONE], End::Done)]).await;
    let home = tempfile::tempdir().unwrap();
    make_profile(home.path(), "reviewer", &url);
    let orchestrator = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
        parent_config: AgentConfig::default(),
        tool_registry: Arc::new(ToolRegistry::new()),
        // The parent's own server does not answer.
        llm_provider: Arc::new(generic("http://127.0.0.1:1")),
        parent_interrupt: InterruptController::new(),
        hermes_home: home.path().to_path_buf(),
        parent_session_id: None,
        timeout: Duration::from_secs(30),
    }));
    let child = |profile: &str| SubAgentRequest {
        task: "look".into(),
        profile: Some(profile.into()),
        child_depth: 1,
        max_depth: 4,
        ..Default::default()
    };

    let answer: Value =
        serde_json::from_str(&orchestrator.execute(child("reviewer")).await).unwrap();
    assert_eq!(answer["status"], "completed", "{answer}");
    assert_eq!(requests.lock().unwrap()[0]["model"], "profile-model");

    let answer: Value = serde_json::from_str(&orchestrator.execute(child("nobody")).await).unwrap();
    assert_eq!(answer["status"], "failed", "{answer}");
    assert!(answer["error"].as_str().unwrap().contains("does not exist"));
}

/// Sets `HERMES_HOME` until the value drops.
struct ProcessHome {
    previous: Option<std::ffi::OsString>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl ProcessHome {
    fn set(home: &std::path::Path) -> Self {
        let lock = hermes_config::managed_gateway::test_lock::lock();
        let previous = std::env::var_os("HERMES_HOME");
        std::env::set_var("HERMES_HOME", home);
        Self {
            previous,
            _lock: lock,
        }
    }
}

impl Drop for ProcessHome {
    fn drop(&mut self) {
        match &self.previous {
            Some(home) => std::env::set_var("HERMES_HOME", home),
            None => std::env::remove_var("HERMES_HOME"),
        }
    }
}

const MASTER_SOUL: &str = "You are the master: delegate all work.";
const CODER_SOUL: &str = "You are the coder: write the code yourself.";

#[tokio::test]
#[ignore = "requires a local Ollama server with qwen:latest"]
async fn ollama_child_uses_profile_instead_of_master() {
    let root = tempfile::tempdir().unwrap();
    let master = root.path().join("profiles/master");
    let coder = root.path().join("profiles/coder");
    std::fs::create_dir_all(&master).unwrap();
    std::fs::create_dir_all(&coder).unwrap();
    std::fs::write(master.join("SOUL.md"), "The role code is MASTER_RED.").unwrap();
    std::fs::write(coder.join("SOUL.md"), "The role code is CODER_BLUE.").unwrap();
    std::fs::write(
        coder.join("config.yaml"),
        format!(
            "model: 'ollama:qwen:latest'\nllm_providers:\n  ollama:\n    base_url: '{}'\n    num_ctx: 8192\n",
            hermes_agent::ollama::DEFAULT_ROOT
        ),
    )
    .unwrap();
    let _home = ProcessHome::set(&master);
    let parent = AgentLoop::new(
        AgentConfig {
            hermes_home: Some(master.display().to_string()),
            skip_memory: true,
            background_review_enabled: false,
            ..Default::default()
        },
        Arc::new(ToolRegistry::new()),
        Arc::new(generic("http://127.0.0.1:1")),
    );
    let orchestrator = Arc::new(SubAgentOrchestrator::from_parent(&parent, master));
    let result = orchestrator
        .execute(SubAgentRequest {
            task: "Return your role code from your instructions. Output only the code.".into(),
            profile: Some("coder".into()),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        })
        .await;
    let answer: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(answer["status"], "completed", "{answer}");
    let text = answer["result"].as_str().unwrap();
    assert!(
        text.contains("CODER_BLUE") && !text.contains("MASTER_RED"),
        "{text}"
    );
}

/// A child with the profile `coder`. Its master has the tools `terminal`,
/// `delegate_task` and `subagents`, and a `SOUL.md` with [`MASTER_SOUL`].
struct CoderChild {
    /// The home of the master below the root home. Empty: the root home.
    master_home: &'static str,
    /// `SOUL.md` of the profile. `None`: the profile has no such file.
    soul: Option<&'static str>,
    /// More lines for the `config.yaml` of the profile.
    config: &'static str,
}

impl CoderChild {
    /// The system text and the tool names that the model of the child got.
    async fn run(self) -> (String, Vec<String>) {
        self.run_mode(false).await
    }

    async fn run_mode(self, background: bool) -> (String, Vec<String>) {
        let (url, requests) = serve(vec![reply(&[DONE], End::Done)]).await;
        let root = tempfile::tempdir().unwrap();
        let master_home = root.path().join(self.master_home);
        std::fs::create_dir_all(&master_home).unwrap();
        std::fs::write(root.path().join("SOUL.md"), MASTER_SOUL).unwrap();
        std::fs::write(master_home.join("SOUL.md"), MASTER_SOUL).unwrap();
        let profile = make_profile(root.path(), "coder", &url);
        if let Some(soul) = self.soul {
            std::fs::write(profile.join("SOUL.md"), soul).unwrap();
        }
        let config = std::fs::read_to_string(profile.join("config.yaml")).unwrap();
        std::fs::write(profile.join("config.yaml"), config + self.config).unwrap();
        let _home = ProcessHome::set(&master_home);

        let mut tools = ToolRegistry::new();
        for name in ["terminal", "patch", "delegate_task", "subagents"] {
            tools.register(
                name,
                hermes_core::ToolSchema::new(name, name, hermes_core::JsonSchema::new("object")),
                Arc::new(|_| Ok(String::new())),
            );
        }
        let master = AgentLoop::new(
            AgentConfig {
                hermes_home: Some(master_home.to_string_lossy().into_owned()),
                skip_memory: true,
                quiet_mode: true,
                memory_nudge_interval: 0,
                skill_creation_nudge_interval: 0,
                background_review_enabled: false,
                ..AgentConfig::default()
            },
            Arc::new(tools),
            // The master's own server does not answer.
            Arc::new(generic("http://127.0.0.1:1")),
        );
        let orchestrator = Arc::new(SubAgentOrchestrator::from_parent(&master, master_home));

        let request = SubAgentRequest {
            task: "look".into(),
            profile: Some("coder".into()),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        };
        let answer = if background {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            orchestrator.set_finished_handler(Arc::new(move |child| {
                tx.send(child.result).unwrap();
            }));
            orchestrator.spawn(request);
            tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
                .await
                .unwrap()
                .unwrap()
        } else {
            orchestrator.execute(request).await
        };
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["status"], "completed", "{answer}");

        let request = requests.lock().unwrap()[0].clone();
        let system = request["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|message| message["role"] == "system")
            .filter_map(|message| message["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !system.is_empty(),
            "the child sent no system text: {request}"
        );
        let tools = request["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| tool["function"]["name"].as_str())
            .map(str::to_owned)
            .collect();
        (system, tools)
    }
}

#[tokio::test]
async fn a_child_with_a_profile_gets_the_soul_of_that_profile() {
    let (system, tools) = CoderChild {
        master_home: "",
        soul: Some(CODER_SOUL),
        config: "",
    }
    .run()
    .await;

    assert!(system.contains(CODER_SOUL), "{system}");
    assert!(!system.contains(MASTER_SOUL), "{system}");
    assert!(tools.contains(&"patch".to_string()));
    assert!(tools.contains(&"terminal".to_string()));
    assert_eq!(tools.len(), 2);
}

#[tokio::test]
async fn a_child_with_a_profile_soul_also_gets_the_sub_agent_rules() {
    let (system, _) = CoderChild {
        master_home: "",
        soul: Some(CODER_SOUL),
        config: "",
    }
    .run()
    .await;

    assert!(system.starts_with(CODER_SOUL), "{system}");
    assert_eq!(system.matches("## Sub-agent\n").count(), 1, "{system}");
    assert!(
        system.contains("Do this task yourself with your own tools"),
        "{system}"
    );
}

#[tokio::test]
async fn the_tool_list_of_a_profile_cannot_give_the_delegation_tools_back() {
    let (_, tools) = CoderChild {
        master_home: "",
        soul: Some(CODER_SOUL),
        config: "tools:\n  - terminal\n  - delegate_task\n  - subagents\n",
    }
    .run()
    .await;

    assert_eq!(tools, ["terminal"]);
}

#[tokio::test]
async fn a_profile_without_a_soul_gives_the_child_the_built_in_text() {
    for soul in [None, Some(" \n\t\n")] {
        let (system, _) = CoderChild {
            master_home: "",
            soul,
            config: "",
        }
        .run()
        .await;

        assert!(!system.contains(MASTER_SOUL), "{soul:?}: {system}");
    }
}

#[tokio::test]
async fn a_master_inside_a_profile_gives_the_child_the_soul_of_the_named_profile() {
    let (system, tools) = CoderChild {
        master_home: "profiles/master",
        soul: Some(CODER_SOUL),
        config: "",
    }
    .run()
    .await;

    assert!(system.contains(CODER_SOUL), "{system}");
    assert!(!system.contains(MASTER_SOUL), "{system}");
    assert!(tools.iter().any(|name| name == "patch"));
}

#[tokio::test]
async fn background_profile_keeps_its_identity_and_patch() {
    let (system, tools) = CoderChild {
        master_home: "profiles/master",
        soul: Some(CODER_SOUL),
        config: "",
    }
    .run_mode(true)
    .await;
    assert!(system.contains(CODER_SOUL));
    assert!(!system.contains(MASTER_SOUL));
    assert!(tools.iter().any(|name| name == "patch"));
    assert!(!tools.iter().any(|name| name == "delegate_task"));
}
