//! Opt-in smoke check. Sends only a fixed greeting, without tools or project context.
use futures::StreamExt;
use hermes_agent::agent_builder::build_provider;
use hermes_agent::ollama::{OllamaProvider, DEFAULT_ROOT};
use hermes_core::{LlmProvider, Message, StreamChunk, ToolSchema, UsageStats};
use serde_json::{json, Value};

#[tokio::test]
#[ignore = "requires a real provider login and may consume quota"]
async fn greeting() {
    let config = hermes_config::load_config(None).unwrap();
    let model = std::env::var("HERMES_SMOKE_MODEL").unwrap();
    let provider = build_provider(&config, &model);
    let messages = [Message::user("Привет. Ответь одним словом Привет.")];
    let mut stream = provider.chat_completion_stream(&messages, &[], None, None, None, None);
    let mut text = String::new();
    while let Some(chunk) = stream.next().await {
        if let Some(piece) = chunk.unwrap().delta.and_then(|d| d.content) {
            text.push_str(&piece);
        }
    }
    assert!(!text.trim().is_empty(), "Missing reply from {model}");
}

// ---------------------------------------------------------------------------
// Local ollama server. Run by hand, never against a paid model:
//   cargo test -p hermes-agent --test live_provider ollama -- --ignored --nocapture
// ---------------------------------------------------------------------------

const OLLAMA_MODEL: &str = "qwen:latest";

/// The default local address on purpose: `OLLAMA_HOST` of the developer's
/// shell must not send this test to a remote server. A small window keeps the
/// cold start short; every request below uses the same one, as the server's
/// prompt cache needs.
fn local_ollama() -> OllamaProvider {
    OllamaProvider::new(DEFAULT_ROOT, OLLAMA_MODEL).with_num_ctx(8_192)
}

struct Streamed {
    text: String,
    /// `(name, arguments)` per tool call index.
    calls: Vec<(String, String)>,
    usage: Option<UsageStats>,
}

async fn stream_once(messages: &[Message], tools: &[ToolSchema]) -> Streamed {
    let provider = local_ollama();
    // The model thinks by default; its budget would go into the thought.
    let extra = json!({"reasoning_effort": "none"});
    let mut stream =
        provider.chat_completion_stream(messages, tools, Some(256), Some(0.0), None, Some(&extra));
    let mut out = Streamed {
        text: String::new(),
        calls: Vec::new(),
        usage: None,
    };
    while let Some(chunk) = stream.next().await {
        let StreamChunk { delta, usage, .. } = chunk.expect("ollama stream chunk");
        if let Some(delta) = delta {
            out.text
                .push_str(delta.content.as_deref().unwrap_or_default());
            for call in delta.tool_calls.unwrap_or_default() {
                let index = call.index as usize;
                while out.calls.len() <= index {
                    out.calls.push((String::new(), String::new()));
                }
                let Some(function) = call.function else {
                    continue;
                };
                out.calls[index]
                    .0
                    .push_str(function.name.as_deref().unwrap_or_default());
                out.calls[index]
                    .1
                    .push_str(function.arguments.as_deref().unwrap_or_default());
            }
        }
        if usage.is_some() {
            out.usage = usage;
        }
    }
    out
}

fn weather_tool() -> ToolSchema {
    serde_json::from_value(json!({
        "name": "get_weather",
        "description": "Current weather of a city.",
        "parameters": {
            "type": "object",
            "properties": {"city": {"type": "string", "description": "City name"}},
            "required": ["city"]
        }
    }))
    .expect("tool schema")
}

#[tokio::test]
#[ignore = "needs the local ollama server with qwen:latest"]
async fn ollama_streams_a_non_empty_answer() {
    let reply = stream_once(&[Message::user("Say hello in one word.")], &[]).await;

    assert!(!reply.text.trim().is_empty(), "empty answer");
    assert!(reply.usage.is_some_and(|u| u.prompt_tokens > 0));
}

#[tokio::test]
#[ignore = "needs a local Ollama model with tool support"]
async fn ollama_selects_telegram_topic() {
    use hermes_core::ToolHandler;
    struct Capture;
    #[async_trait::async_trait]
    impl hermes_tools::tools::messaging::MessagingBackend for Capture {
        async fn send(
            &self,
            platform: &str,
            recipient: &str,
            message: &str,
        ) -> Result<String, hermes_core::ToolError> {
            assert_eq!(
                (platform, recipient, message),
                ("telegram", "42:7", "Ready")
            );
            Ok(json!({"status":"sent","message_ids":[1]}).to_string())
        }
    }
    let handler =
        hermes_tools::tools::messaging::SendMessageHandler::new(std::sync::Arc::new(Capture));
    let reply = stream_once(
        &[Message::user("Send the exact message Ready to Telegram chat 42, existing topic 7. Call send_message with platform telegram, recipient string 42, thread_id integer 7, and message.")],
        &[handler.schema()],
    ).await;
    let (name, args) = reply.calls.first().expect("missing tool call");
    assert_eq!(name, "send_message");
    let params: Value = serde_json::from_str(args).unwrap();
    assert_eq!(params["thread_id"], 7);
    let answer = handler.execute(params).await.unwrap();
    let result: Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(result["channel"], "telegram:42:7");
    assert_eq!(result["message_ids"], json!([1]));
}

#[tokio::test]
#[ignore = "needs the local ollama server with qwen:latest"]
async fn ollama_calls_the_tool_with_object_arguments() {
    let reply = stream_once(
        &[Message::user(
            "What is the weather in Paris right now? Use the get_weather tool.",
        )],
        &[weather_tool()],
    )
    .await;

    let (name, arguments) = reply.calls.first().expect("the model called no tool");
    assert_eq!(name, "get_weather");
    let arguments: Value = serde_json::from_str(arguments).expect("arguments are JSON");
    assert!(
        arguments.is_object(),
        "arguments are not an object: {arguments}"
    );
}

#[tokio::test]
#[ignore = "needs the local ollama server with qwen:latest"]
async fn ollama_second_request_with_the_same_start_reports_cache_reads() {
    // A start long enough for the server to keep and reuse.
    let start = "You are a careful assistant. ".repeat(60);
    let first = stream_once(
        &[Message::system(&start), Message::user("Say one word.")],
        &[],
    )
    .await;
    let second = stream_once(
        &[Message::system(&start), Message::user("Say another word.")],
        &[],
    )
    .await;

    let first = first.usage.expect("usage of the first request");
    let second = second.usage.expect("usage of the second request");
    println!("first: {first:?}\nsecond: {second:?}");
    assert!(second.cache_read_tokens > 0, "no cache reads: {second:?}");
}
