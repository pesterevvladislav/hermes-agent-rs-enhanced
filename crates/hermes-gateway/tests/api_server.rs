//! The OpenAI-compatible endpoint: who may call it and who answers.
#![cfg(feature = "api-server")]

use std::sync::Arc;
use std::time::Duration;

use hermes_core::traits::PlatformAdapter;
use hermes_gateway::dm::DmManager;
use hermes_gateway::gateway::{Gateway, GatewayConfig};
use hermes_gateway::platforms::api_server::{ApiServerAdapter, ApiServerConfig};
use hermes_gateway::session::SessionManager;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "t0ken";
const ANSWER: &str = "Ответ агента: всё готово, файлы лежат в папке проекта 🚀";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn config(port: u16, auth_token: Option<&str>) -> ApiServerConfig {
    ApiServerConfig {
        host: "127.0.0.1".into(),
        port,
        auth_token: auth_token.map(str::to_string),
    }
}

/// A gateway whose agent answers `ANSWER` and names the last message it got.
async fn gateway() -> Arc<Gateway> {
    let gateway = Arc::new(Gateway::new(
        Arc::new(SessionManager::new(Default::default())),
        DmManager::with_ignore_behavior(),
        GatewayConfig::default(),
    ));
    gateway
        .set_message_handler(Arc::new(|messages| {
            Box::pin(async move {
                let asked = messages.last().and_then(|m| m.content.clone());
                Ok(format!("{ANSWER} ({})", asked.unwrap_or_default()))
            })
        }))
        .await;
    gateway
}

async fn request(port: u16, headers: &str, body: &str) -> String {
    let mut stream = 'connect: {
        for _ in 0..200 {
            if let Ok(stream) = TcpStream::connect(("127.0.0.1", port)).await {
                break 'connect stream;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("nothing listens on port {port}");
    };
    let request = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut reply)).await;
    String::from_utf8_lossy(&reply).into_owned()
}

fn body(stream: bool) -> String {
    format!(r#"{{"messages":[{{"role":"user","content":"привет"}}],"stream":{stream}}}"#)
}

fn bearer() -> String {
    format!("Authorization: Bearer {TOKEN}\r\n")
}

async fn serve(gateway: &Arc<Gateway>) -> (ApiServerAdapter, u16) {
    let port = free_port();
    let adapter =
        ApiServerAdapter::new(config(port, Some(TOKEN))).with_gateway(Arc::downgrade(gateway));
    adapter.start().await.unwrap();
    (adapter, port)
}

#[test]
fn it_listens_on_loopback_by_default() {
    assert_eq!(ApiServerConfig::default().host, "127.0.0.1");
}

#[tokio::test]
async fn it_does_not_start_without_a_token() {
    for token in [None, Some("  ")] {
        let adapter = ApiServerAdapter::new(config(free_port(), token));
        assert!(adapter.start().await.is_err(), "started with {token:?}");
    }
}

#[tokio::test]
async fn a_request_without_the_token_is_401() {
    let gateway = gateway().await;
    let (_adapter, port) = serve(&gateway).await;
    for headers in ["", "Authorization: Bearer wrong\r\n"] {
        let reply = request(port, headers, &body(false)).await;
        assert!(reply.starts_with("HTTP/1.1 401 "), "{reply}");
    }
}

#[tokio::test]
async fn the_agent_answers_a_completion() {
    let gateway = gateway().await;
    let (_adapter, port) = serve(&gateway).await;
    let reply = request(port, &bearer(), &body(false)).await;
    let json: serde_json::Value =
        serde_json::from_str(reply.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(
        json["choices"][0]["message"]["content"],
        format!("{ANSWER} (привет)")
    );
}

#[tokio::test]
async fn a_stream_keeps_every_letter_whole() {
    let gateway = gateway().await;
    let (_adapter, port) = serve(&gateway).await;
    let reply = request(port, &bearer(), &body(true)).await;
    let text: String = reply
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<serde_json::Value>(data).ok())
        .filter_map(|chunk| {
            chunk["choices"][0]["delta"]["content"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    assert!(!text.contains('\u{FFFD}'), "{text}");
    assert!(text.contains("всё готово"), "{text}");
}
