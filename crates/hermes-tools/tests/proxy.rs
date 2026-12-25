//! HTTP and WebSocket requests go through the proxy of the environment and of
//! the configuration. A fake SOCKS5 server plays the proxy and the target.

use std::time::Duration;

use futures::{SinkExt, StreamExt};
use hermes_config::ProxyConfig;
use hermes_tools::net::{connect_websocket, export_proxy_env};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

/// The proxy variables belong to the whole process, so the tests take turns.
static ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A target nobody can reach without the proxy (TEST-NET-1).
const TARGET: &str = "192.0.2.1:9";

fn clear_proxy_env() {
    for var in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] {
        std::env::remove_var(var);
        std::env::remove_var(var.to_lowercase());
    }
}

/// SOCKS5 greeting and CONNECT, then the HTTP request of the client.
async fn accept_socks(listener: &TcpListener) -> (TcpStream, String) {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut greeting = [0u8; 2];
    stream.read_exact(&mut greeting).await.unwrap();
    let mut methods = vec![0u8; greeting[1] as usize];
    stream.read_exact(&mut methods).await.unwrap();
    stream.write_all(&[5, 0]).await.unwrap();

    // VER CMD RSV ATYP=IPv4, 4 address bytes, 2 port bytes.
    let mut connect = [0u8; 10];
    stream.read_exact(&mut connect).await.unwrap();
    assert_eq!(connect[..4], [5, 1, 0, 1], "CONNECT to an IPv4 address");
    stream
        .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
        .await
        .unwrap();

    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await.unwrap());
    }
    (stream, String::from_utf8(request).unwrap())
}

async fn socks_http_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = accept_socks(&listener).await;
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nvia proxy")
            .await
            .unwrap();
    });
    format!("socks5://{addr}")
}

async fn get_target() -> Result<String, reqwest::Error> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()?
        .get(format!("http://{TARGET}/v1/chat/completions"))
        .send()
        .await?
        .text()
        .await
}

#[tokio::test]
async fn all_proxy_with_socks_carries_a_request() {
    let _env = ENV.lock().await;
    clear_proxy_env();
    std::env::set_var("ALL_PROXY", socks_http_server().await);

    let body = get_target().await;

    assert_eq!(body.map_err(|e| format!("{e:?}")), Ok("via proxy".into()));
}

#[tokio::test]
async fn the_proxy_of_the_configuration_carries_every_request() {
    let _env = ENV.lock().await;
    clear_proxy_env();
    export_proxy_env(&ProxyConfig {
        http_proxy: None,
        socks_proxy: Some(socks_http_server().await),
    });

    let body = get_target().await;

    assert_eq!(body.map_err(|e| format!("{e:?}")), Ok("via proxy".into()));
}

#[tokio::test]
async fn a_local_server_is_not_sent_to_the_proxy_of_the_configuration() {
    let _env = ENV.lock().await;
    clear_proxy_env();
    export_proxy_env(&ProxyConfig {
        http_proxy: Some("http://127.0.0.1:9".into()),
        socks_proxy: None,
    });

    assert_eq!(
        std::env::var("NO_PROXY").as_deref(),
        Ok("localhost,127.0.0.1,::1")
    );
}

#[tokio::test]
async fn a_local_websocket_is_reached_directly() {
    let _env = ENV.lock().await;
    clear_proxy_env();
    std::env::set_var("ALL_PROXY", "socks5://127.0.0.1:9");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        ws.next().await;
    });

    let connected = connect_websocket(&format!("ws://{addr}/devtools")).await;

    assert_eq!(connected.map(|_| ()), Ok(()));
}

#[tokio::test]
async fn a_websocket_goes_through_the_proxy() {
    let _env = ENV.lock().await;
    clear_proxy_env();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    std::env::set_var(
        "ALL_PROXY",
        format!("socks5://{}", listener.local_addr().unwrap()),
    );
    tokio::spawn(async move {
        let (mut stream, request) = accept_socks(&listener).await;
        let key = request
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("sec-websocket-key")
                    .then(|| value.trim().to_string())
            })
            .expect("an upgrade request");
        let reply = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            derive_accept_key(key.as_bytes())
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
        let mut ws = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
        ws.send(Message::text("via proxy")).await.unwrap();
        ws.next().await;
    });

    let received = tokio::time::timeout(Duration::from_secs(3), async {
        let mut ws = connect_websocket(&format!("ws://{TARGET}/devtools")).await?;
        match ws.next().await {
            Some(Ok(message)) => message
                .to_text()
                .map(str::to_string)
                .map_err(|e| e.to_string()),
            other => Err(format!("{other:?}")),
        }
    })
    .await
    .unwrap_or_else(|_| Err("no answer in 3 s".into()));

    assert_eq!(received, Ok("via proxy".into()));
}
