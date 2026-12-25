//! A scripted model server and a home that points at it.

use std::io::{Read as _, Write as _};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub type Requests = Arc<Mutex<Vec<String>>>;

/// An OpenAI-compatible server that answers every request with `answer`.
pub fn fake_model(answer: &'static str) -> (String, Requests) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests: Requests = Arc::default();
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 65536];
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                let complete = text.find("\r\n\r\n").is_some_and(|head| {
                    let want = text[..head]
                        .to_lowercase()
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: ")?.trim().parse().ok())
                        .unwrap_or(0usize);
                    buf.len() >= head + 4 + want
                });
                if n == 0 || complete {
                    break;
                }
            }
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf).to_string());
            let body = serde_json::json!({"id":"x","object":"chat.completion","created":0,
                "model":"test-model",
                "choices":[{"index":0,"message":{"role":"assistant","content":answer},
                            "finish_reason":"stop"}],
                "usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}})
            .to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, requests)
}

pub fn write_home(home: &Path, url: &str) {
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(
        home.join("config.yaml"),
        format!("model: openai:test-model\nllm_providers:\n  openai:\n    api_key: k\n    base_url: {url}\n"),
    )
    .unwrap();
}
