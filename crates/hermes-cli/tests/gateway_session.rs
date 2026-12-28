//! What a chat sets for its session reaches the turns of that chat. A process of its
//! own: `start_messaging` installs global settings.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use hermes_cli::gateway_runtime::{start_messaging, Messaging};
use hermes_config::{GatewayConfig, LlmProviderConfig, PlatformConfig};
use hermes_core::errors::GatewayError;
use hermes_core::traits::{ParseMode, PlatformAdapter};
use hermes_gateway::gateway::IncomingMessage;
use serde_json::{json, Value};

type Requests = Arc<Mutex<Vec<Value>>>;

/// A model API on a loopback port: it records every request and answers "ok".
fn fake_model() -> (String, Requests) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Requests::default();
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut part = [0u8; 65536];
            let body = loop {
                let n = stream.read(&mut part).unwrap_or(0);
                if n == 0 {
                    break Vec::new();
                }
                buf.extend_from_slice(&part[..n]);
                let Some(head) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let want = String::from_utf8_lossy(&buf[..head])
                    .to_lowercase()
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: ")?.trim().parse().ok())
                    .unwrap_or(0usize);
                if buf.len() >= head + 4 + want {
                    break buf.split_off(head + 4);
                }
            };
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let stream_asked = body["stream"] == true;
            seen.lock().unwrap().push(body);
            let (kind, reply) = if stream_asked {
                let chunk = json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":null}]});
                let done = json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
                (
                    "text/event-stream",
                    format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n"),
                )
            } else {
                let reply = json!({"choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]});
                ("application/json", reply.to_string())
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    (url, requests)
}

struct NullAdapter;

#[async_trait]
impl PlatformAdapter for NullAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        Ok(())
    }
    async fn stop(&self) -> Result<(), GatewayError> {
        Ok(())
    }
    async fn send_message(
        &self,
        _chat_id: &str,
        _text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        Ok(())
    }
    async fn edit_message(
        &self,
        _chat_id: &str,
        _message_id: &str,
        _text: &str,
    ) -> Result<(), GatewayError> {
        Ok(())
    }
    async fn send_file(
        &self,
        _chat_id: &str,
        _file_path: &str,
        _caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        Ok(())
    }
    fn is_running(&self) -> bool {
        true
    }
    fn platform_name(&self) -> &str {
        "telegram"
    }
}

struct Bot {
    messaging: Messaging,
    first: Requests,
    second: Requests,
    _home: tempfile::TempDir,
}

/// A bot with two model providers: the configured one and `second`.
async fn bot() -> Bot {
    let home = tempfile::tempdir().unwrap();
    let mut config = GatewayConfig {
        home_dir: Some(home.path().display().to_string()),
        model: Some("openai:test-model".into()),
        ..GatewayConfig::default()
    };
    let (first_url, first) = fake_model();
    let (second_url, second) = fake_model();
    for (name, url) in [("openai", first_url), ("second", second_url)] {
        config.llm_providers.insert(
            name.into(),
            LlmProviderConfig {
                api_key: Some("test-key".into()),
                base_url: Some(url),
                ..LlmProviderConfig::default()
            },
        );
    }
    config.platforms.insert(
        "telegram".into(),
        PlatformConfig {
            enabled: true,
            allowed_users: vec!["5".into()],
            ..PlatformConfig::default()
        },
    );
    let messaging = start_messaging(Arc::new(config)).await.unwrap();
    messaging
        .gateway
        .register_adapter("telegram", Arc::new(NullAdapter))
        .await;
    Bot {
        messaging,
        first,
        second,
        _home: home,
    }
}

impl Bot {
    async fn say(&self, text: &str) {
        self.messaging
            .gateway
            .route_message(&IncomingMessage {
                platform: "telegram".into(),
                chat_id: "42".into(),
                user_id: "5".into(),
                text: text.into(),
                message_id: None,
                is_dm: true,
                reply_to_message_id: None,
            })
            .await
            .unwrap();
    }
}

fn last_model(requests: &Requests) -> String {
    let requests = requests.lock().unwrap();
    let request = requests.last().expect("a request to this provider");
    request["model"].as_str().unwrap_or_default().to_string()
}

#[tokio::test]
async fn model_and_provider_commands_move_the_next_turn() {
    let bot = bot().await;

    bot.say("analyze this").await;
    assert_eq!(
        last_model(&bot.first),
        "test-model",
        "no command, no switch"
    );

    bot.say("/model other-model").await;
    bot.say("hello").await;
    assert_eq!(last_model(&bot.first), "other-model");

    bot.say("/provider second").await;
    bot.say("hello").await;
    assert_eq!(last_model(&bot.second), "other-model");

    bot.say("/model openai:third-model").await;
    bot.say("hello").await;
    assert_eq!(last_model(&bot.first), "third-model");

    bot.say("/model fourth-model").await;
    bot.say("/retry").await;
    assert_eq!(last_model(&bot.first), "fourth-model", "a retry too");
}

#[tokio::test]
async fn the_personality_command_reaches_the_next_turn() {
    let bot = bot().await;

    bot.say("/personality Answer like a pirate").await;
    bot.say("hello").await;

    let request = bot.first.lock().unwrap().last().cloned().unwrap();
    assert!(
        request.to_string().contains("Answer like a pirate"),
        "{request}"
    );
}
