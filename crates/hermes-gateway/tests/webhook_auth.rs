//! Who may talk to the webhook adapter.
#![cfg(feature = "webhook")]

use std::time::Duration;

use hermes_core::traits::PlatformAdapter;
use hermes_gateway::platforms::webhook::{WebhookAdapter, WebhookConfig};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SECRET: &str = "s3cret";
const BODY: &str = r#"{"chat_id":"c1","text":"hi"}"#;

fn adapter(secret: &str) -> (WebhookAdapter, u16) {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let adapter = WebhookAdapter::new(WebhookConfig {
        port,
        path: "/webhook".into(),
        secret: secret.into(),
    });
    (adapter, port)
}

fn sign(body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

async fn connect(port: u16) -> TcpStream {
    for _ in 0..200 {
        if let Ok(stream) = TcpStream::connect(("127.0.0.1", port)).await {
            return stream;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("nothing listens on port {port}");
}

/// Sends the parts one after another and returns the status line.
async fn exchange(port: u16, parts: &[String]) -> String {
    let mut stream = connect(port).await;
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        stream.write_all(part.as_bytes()).await.unwrap();
    }
    let mut reply = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut reply)).await;
    String::from_utf8_lossy(&reply)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

fn head(signature_header: &str) -> String {
    format!(
        "POST /webhook HTTP/1.1\r\nHost: x\r\n{signature_header}Content-Length: {}\r\n\r\n",
        BODY.len()
    )
}

async fn post(port: u16, signature_header: &str) -> String {
    exchange(port, &[format!("{}{BODY}", head(signature_header))]).await
}

#[tokio::test]
async fn a_wrong_or_missing_signature_is_401() {
    let (adapter, port) = adapter(SECRET);
    adapter.start().await.unwrap();

    let wrong = post(port, "X-Signature: sha256=00ff\r\n").await;
    let other_secret = post(port, &format!("X-Signature: {}\r\n", sign("other"))).await;
    let missing = post(port, "").await;

    assert_eq!(wrong, "HTTP/1.1 401 Unauthorized");
    assert_eq!(other_secret, "HTTP/1.1 401 Unauthorized");
    assert_eq!(missing, "HTTP/1.1 401 Unauthorized");
}

#[tokio::test]
async fn the_hmac_sha256_of_the_body_is_accepted() {
    let (adapter, port) = adapter(SECRET);
    adapter.start().await.unwrap();

    let plain = post(port, &format!("X-Signature: {}\r\n", sign(BODY))).await;
    let github = post(
        port,
        &format!("X-Hub-Signature-256: sha256={}\r\n", sign(BODY)),
    )
    .await;

    assert_eq!(plain, "HTTP/1.1 200 OK");
    assert_eq!(github, "HTTP/1.1 200 OK");
}

#[tokio::test]
async fn a_body_that_arrives_late_is_read_whole() {
    let (adapter, port) = adapter(SECRET);
    adapter.start().await.unwrap();

    let header = format!("X-Signature: {}\r\n", sign(BODY));
    let status = exchange(port, &[head(&header), BODY.to_string()]).await;

    assert_eq!(status, "HTTP/1.1 200 OK");
}

#[tokio::test]
async fn a_repeated_signature_is_not_delivered_again() {
    let (adapter, port) = adapter(SECRET);
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    adapter.set_inbound_sender(tx).await;
    adapter.start().await.unwrap();

    let header = format!("X-Signature: {}\r\n", sign(BODY));
    post(port, &header).await;
    // The same signature, written another way.
    let again = format!(
        "X-Hub-Signature-256: sha256={}\r\n",
        sign(BODY).to_uppercase()
    );
    post(port, &again).await;

    assert!(rx.try_recv().is_ok());
    assert!(rx.try_recv().is_err(), "a replay was delivered");
}

#[tokio::test]
async fn the_outbound_poll_needs_a_signature() {
    let (adapter, port) = adapter(SECRET);
    adapter.start().await.unwrap();
    adapter.send_message("c1", "private", None).await.unwrap();

    let get = |header: String| format!("GET /webhook/outbound HTTP/1.1\r\n{header}\r\n");
    let anonymous = exchange(port, &[get(String::new())]).await;
    let signed = exchange(port, &[get(format!("X-Signature: {}\r\n", sign("")))]).await;

    assert_eq!(anonymous, "HTTP/1.1 401 Unauthorized");
    assert_eq!(signed, "HTTP/1.1 200 OK");
}

#[tokio::test]
async fn it_does_not_start_without_a_secret() {
    let (adapter, _port) = adapter("  ");

    assert!(adapter.start().await.is_err());
}

#[tokio::test]
async fn it_listens_on_loopback_only_by_default() {
    let (adapter, port) = adapter(SECRET);
    adapter.start().await.unwrap();
    drop(connect(port).await);

    // Taken only when the adapter listens on every address.
    let elsewhere = std::net::TcpListener::bind(("127.0.0.2", port));

    assert!(elsewhere.is_ok(), "{elsewhere:?}");
}
