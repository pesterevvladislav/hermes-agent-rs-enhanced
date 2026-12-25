#![cfg(feature = "telegram")]

//! The Markdown of the model reaches Telegram as HTML, and a text that Telegram refuses
//! still arrives as plain text. A fake Bot API on 127.0.0.1 records every call.

use std::sync::Arc;

use hermes_core::{ParseMode, PlatformAdapter};
use hermes_gateway::platforms::telegram::{TelegramAdapter, TelegramConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type BotCalls = Arc<std::sync::Mutex<Vec<(String, String)>>>;

/// Read one whole HTTP request: a big body arrives in several reads.
async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut data = Vec::new();
    let mut buf = vec![0u8; 16384];
    loop {
        let n = socket.read(&mut buf).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        let Some(head_end) = data.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&data[..head_end]).to_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if data.len() >= head_end + 4 + length {
            break;
        }
    }
    String::from_utf8_lossy(&data).to_string()
}

/// Fake Bot API that records `(method, body)` of every call. `script(method, n)` may
/// answer the `n`-th (from 0) call of a method with `(status, json body)`; `None` is the
/// usual `ok` answer for a message with id 99.
async fn spawn_scripted_bot_api(
    script: impl Fn(&str, usize) -> Option<(u16, String)> + Send + 'static,
) -> (String, BotCalls) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let calls: BotCalls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = calls.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let req = read_request(&mut socket).await;
            let method = req
                .split_whitespace()
                .nth(1)
                .and_then(|p| p.rsplit('/').next())
                .unwrap_or_default()
                .to_string();
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default().to_string();
            let nth = {
                let mut seen = seen.lock().unwrap();
                let nth = seen.iter().filter(|(m, _)| *m == method).count();
                seen.push((method.clone(), body));
                nth
            };
            let (status, body) = script(&method, nth).unwrap_or_else(|| {
                (
                    200,
                    r#"{"ok":true,"result":{"message_id":99,"date":1,"chat":{"id":42,"type":"private"}}}"#
                        .to_string(),
                )
            });
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    (format!("http://{addr}/bottest"), calls)
}

fn adapter(api: String, parse_markdown: bool, parse_html: bool) -> TelegramAdapter {
    TelegramAdapter::new(TelegramConfig {
        token: "test".into(),
        webhook_url: None,
        polling: true,
        proxy: Default::default(),
        parse_markdown,
        parse_html,
        poll_timeout: 1,
        bot_username: None,
    })
    .unwrap()
    .with_api_base(api)
}

/// JSON bodies of the calls of one Bot API method, in order.
fn bodies(calls: &BotCalls, method: &str) -> Vec<serde_json::Value> {
    calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == method)
        .map(|(_, body)| serde_json::from_str(body).expect("json body"))
        .collect()
}

fn refusal(description: &str) -> Option<(u16, String)> {
    Some((
        400,
        format!(r#"{{"ok":false,"error_code":400,"description":"Bad Request: {description}"}}"#),
    ))
}

#[tokio::test]
async fn markdown_goes_out_as_html_with_the_html_parse_mode() {
    let (api, calls) = spawn_scripted_bot_api(|_, _| None).await;
    let adapter = adapter(api, true, false);
    assert!(adapter.renders_markdown());

    adapter
        .send_message("42", "**bold** and `code` <tag>", None)
        .await
        .unwrap();

    let sent = bodies(&calls, "sendMessage");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0]["text"],
        "<b>bold</b> and <code>code</code> &lt;tag&gt;"
    );
    assert_eq!(sent[0]["parse_mode"], "HTML");
}

#[tokio::test]
async fn markdown_off_in_the_config_sends_the_source_as_plain_text() {
    let (api, calls) = spawn_scripted_bot_api(|_, _| None).await;
    let adapter = adapter(api, false, false);
    assert!(!adapter.renders_markdown());

    adapter.send_message("42", "**bold**", None).await.unwrap();

    let sent = bodies(&calls, "sendMessage");
    assert_eq!(sent[0]["text"], "**bold**");
    assert!(sent[0].get("parse_mode").is_none(), "{}", sent[0]);
}

#[tokio::test]
async fn html_alone_in_the_config_keeps_the_text_as_html() {
    let (api, calls) = spawn_scripted_bot_api(|_, _| None).await;
    let adapter = adapter(api, false, true);

    adapter
        .send_message("42", "<b>x</b> **y**", None)
        .await
        .unwrap();

    let sent = bodies(&calls, "sendMessage");
    assert_eq!(sent[0]["text"], "<b>x</b> **y**");
    assert_eq!(sent[0]["parse_mode"], "HTML");
}

#[tokio::test]
async fn an_explicit_parse_mode_wins_over_the_config() {
    let (api, calls) = spawn_scripted_bot_api(|_, _| None).await;
    let adapter = adapter(api, true, false);

    adapter
        .send_message("42", "**a**", Some(ParseMode::Plain))
        .await
        .unwrap();
    adapter
        .send_message("42", "<i>b</i>", Some(ParseMode::Html))
        .await
        .unwrap();
    adapter
        .send_message("42", "**c**", Some(ParseMode::Markdown))
        .await
        .unwrap();

    let sent = bodies(&calls, "sendMessage");
    assert_eq!(sent[0]["text"], "**a**");
    assert!(sent[0].get("parse_mode").is_none());
    assert_eq!(sent[1]["text"], "<i>b</i>");
    assert_eq!(sent[1]["parse_mode"], "HTML");
    assert_eq!(sent[2]["text"], "<b>c</b>");
    assert_eq!(sent[2]["parse_mode"], "HTML");
}

#[tokio::test]
async fn a_refused_text_is_sent_again_as_the_source_without_a_parse_mode() {
    let (api, calls) = spawn_scripted_bot_api(|method, nth| match (method, nth) {
        ("sendMessage", 0) => {
            refusal("can't parse entities: Can't find end of the entity starting at byte offset 5")
        }
        _ => None,
    })
    .await;
    let adapter = adapter(api, true, false);

    adapter
        .send_message("42", "a **bold** word", None)
        .await
        .expect("the plain retry delivers the text");

    let sent = bodies(&calls, "sendMessage");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["text"], "a <b>bold</b> word");
    assert_eq!(sent[0]["parse_mode"], "HTML");
    assert_eq!(sent[1]["text"], "a **bold** word");
    assert!(sent[1].get("parse_mode").is_none(), "{}", sent[1]);
}

#[tokio::test]
async fn a_too_long_or_empty_rendering_is_sent_again_as_plain_text() {
    for description in ["message is too long", "message text is empty"] {
        let (api, calls) = spawn_scripted_bot_api(move |method, nth| match (method, nth) {
            ("sendMessage", 0) => refusal(description),
            _ => None,
        })
        .await;
        let adapter = adapter(api, true, false);

        adapter.send_message("42", "# title", None).await.unwrap();

        let sent = bodies(&calls, "sendMessage");
        assert_eq!(sent.len(), 2, "{description}");
        assert_eq!(sent[1]["text"], "# title", "{description}");
        assert!(sent[1].get("parse_mode").is_none(), "{description}");
    }
}

#[tokio::test]
async fn another_refusal_is_not_retried_and_is_an_error() {
    let (api, calls) = spawn_scripted_bot_api(|method, _| match method {
        "sendMessage" => refusal("chat not found"),
        _ => None,
    })
    .await;
    let adapter = adapter(api, true, false);

    let err = adapter.send_message("42", "**x**", None).await.unwrap_err();

    assert!(err.to_string().contains("chat not found"), "{err}");
    assert_eq!(bodies(&calls, "sendMessage").len(), 1);
}

#[tokio::test]
async fn a_plain_refusal_is_not_retried_when_there_is_no_parse_mode() {
    let (api, calls) = spawn_scripted_bot_api(|method, _| match method {
        "sendMessage" => refusal("can't parse entities: odd"),
        _ => None,
    })
    .await;
    let adapter = adapter(api, false, false);

    assert!(adapter.send_message("42", "text", None).await.is_err());
    assert_eq!(bodies(&calls, "sendMessage").len(), 1);
}

#[tokio::test]
async fn a_long_fenced_code_block_arrives_as_closed_blocks() {
    let (api, calls) = spawn_scripted_bot_api(|_, _| None).await;
    let adapter = adapter(api, true, false);
    let line = "let a = 1 < 2 && 3;\n";
    let source = format!("```rust\n{}```\n", line.repeat(600));

    adapter.send_message("42", &source, None).await.unwrap();

    let sent = bodies(&calls, "sendMessage");
    assert!(sent.len() >= 3, "{} parts", sent.len());
    let mut lines = 0;
    for body in &sent {
        let text = body["text"].as_str().unwrap();
        assert_eq!(body["parse_mode"], "HTML");
        assert!(
            text.starts_with(r#"<pre><code class="language-rust">"#),
            "{text:.60}"
        );
        assert!(text.trim_end().ends_with("</code></pre>"), "{text:.60}");
        lines += text.matches("let a = 1 &lt; 2 &amp;&amp; 3;").count();
    }
    assert_eq!(lines, 600, "no line of the code is lost");
}

#[tokio::test]
async fn a_text_in_cyrillic_is_cut_on_a_letter_and_loses_nothing() {
    let (api, calls) = spawn_scripted_bot_api(|_, _| None).await;
    let adapter = adapter(api, true, false);
    let source = "я".repeat(9000);

    adapter.send_message("42", &source, None).await.unwrap();

    let sent = bodies(&calls, "sendMessage");
    assert_eq!(sent.len(), 3);
    let total: usize = sent
        .iter()
        .map(|b| b["text"].as_str().unwrap().chars().count())
        .sum();
    assert_eq!(total, 9000);
}

#[tokio::test]
async fn an_edit_renders_the_markdown_and_falls_back_to_the_source() {
    let (api, calls) = spawn_scripted_bot_api(|method, nth| match (method, nth) {
        ("editMessageText", 1) => refusal("can't parse entities: odd"),
        _ => None,
    })
    .await;
    let adapter = adapter(api, true, false);

    adapter.edit_message("42", "7", "**ok**").await.unwrap();
    adapter.edit_message("42", "7", "*odd*").await.unwrap();

    let edits = bodies(&calls, "editMessageText");
    assert_eq!(edits.len(), 3);
    assert_eq!(edits[0]["text"], "<b>ok</b>");
    assert_eq!(edits[0]["parse_mode"], "HTML");
    assert_eq!(edits[0]["message_id"], 7);
    assert_eq!(edits[1]["text"], "<i>odd</i>");
    assert_eq!(edits[2]["text"], "*odd*");
    assert!(edits[2].get("parse_mode").is_none());
}

#[tokio::test]
async fn an_edit_of_a_long_text_is_cut_to_one_message_before_the_rendering() {
    let (api, calls) = spawn_scripted_bot_api(|_, _| None).await;
    let adapter = adapter(api, true, false);
    // An ampersand grows to five characters in HTML: a cut of the HTML would keep fewer.
    let source = "&".repeat(6000);

    adapter.edit_message("42", "7", &source).await.unwrap();

    let edits = bodies(&calls, "editMessageText");
    assert_eq!(edits[0]["text"], "&amp;".repeat(4096));
}

#[tokio::test]
async fn send_message_with_id_returns_the_id_of_the_first_part() {
    let (api, calls) = spawn_scripted_bot_api(|_, _| None).await;
    let adapter = adapter(api, true, false);

    let id = adapter
        .send_message_with_id("42", "**x**", None)
        .await
        .unwrap();

    assert_eq!(id.as_deref(), Some("99"));
    assert_eq!(bodies(&calls, "sendMessage")[0]["text"], "<b>x</b>");
}
