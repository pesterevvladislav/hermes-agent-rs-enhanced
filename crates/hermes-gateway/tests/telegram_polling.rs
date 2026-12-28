#![cfg(feature = "telegram")]

use std::sync::Arc;
use std::time::Duration;

use hermes_gateway::platforms::telegram::{TelegramAdapter, TelegramConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Fake Bot API: the first getUpdates carries one text and one sticker update,
/// later calls return an empty list.
async fn spawn_bot_api() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut first = true;
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let _ = socket.read(&mut buf).await;
            let body = if std::mem::take(&mut first) {
                r#"{"ok":true,"result":[
                    {"update_id":1,"message":{"message_id":7,"date":1,"chat":{"id":42,"type":"private"},"from":{"id":5,"is_bot":false,"first_name":"A"},"text":"hello bot"}},
                    {"update_id":2,"message":{"message_id":8,"date":1,"chat":{"id":42,"type":"private"},"from":{"id":5,"is_bot":false,"first_name":"A"}}}
                ]}"#
            } else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                r#"{"ok":true,"result":[]}"#
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    format!("http://{addr}/bottest")
}

#[tokio::test]
async fn polling_forwards_text_updates_and_stops() {
    let adapter = Arc::new(
        TelegramAdapter::new(TelegramConfig {
            token: "test".into(),
            webhook_url: None,
            polling: true,
            proxy: Default::default(),
            parse_markdown: false,
            parse_html: false,
            poll_timeout: 1,
            bot_username: None,
        })
        .unwrap()
        .with_api_base(spawn_bot_api().await),
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let task = tokio::spawn(adapter.clone().run_polling(tx));

    let msg = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("no message forwarded")
        .unwrap();
    assert_eq!(msg.platform, "telegram");
    assert_eq!(msg.chat_id, "42");
    assert_eq!(msg.user_id, "5");
    assert_eq!(msg.text, "hello bot");
    assert!(msg.is_dm);
    // the update without text must not reach the agent
    assert!(tokio::time::timeout(Duration::from_millis(300), rx.recv())
        .await
        .is_err());

    hermes_core::PlatformAdapter::stop(adapter.as_ref())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("polling did not stop")
        .unwrap();
}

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
            // The whole body: a multipart body has empty lines of its own.
            let body = req
                .split_once("\r\n\r\n")
                .map_or("", |(_, b)| b)
                .to_string();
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

/// Fake Bot API that records `(method, body)` of every call and accepts all of them.
async fn spawn_recording_bot_api() -> (String, BotCalls) {
    spawn_scripted_bot_api(|_, _| None).await
}

/// Streaming shows the draft as the first Telegram message, edits that one message and ends
/// with the full reply in it.
#[tokio::test]
async fn streaming_edits_one_message_and_ends_with_full_reply() {
    use hermes_gateway::gateway::GatewayConfig as RuntimeConfig;
    use hermes_gateway::{DmManager, Gateway, SessionManager};

    let (api, calls) = spawn_recording_bot_api().await;
    let adapter = Arc::new(
        TelegramAdapter::new(TelegramConfig {
            token: "test".into(),
            webhook_url: None,
            polling: false,
            proxy: Default::default(),
            parse_markdown: false,
            parse_html: false,
            poll_timeout: 1,
            bot_username: None,
        })
        .unwrap()
        .with_api_base(api),
    );
    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("5");
    let gateway = Arc::new(Gateway::new(
        Arc::new(SessionManager::new(Default::default())),
        dm,
        RuntimeConfig {
            streaming_enabled: true,
            streaming: hermes_gateway::stream::StreamConfig {
                edit_interval_ms: 100,
                ..Default::default()
            },
            ..RuntimeConfig::default()
        },
    ));
    gateway.register_adapter("telegram", adapter).await;
    gateway
        .set_streaming_handler(Arc::new(|_messages, on_chunk| {
            Box::pin(async move {
                on_chunk("Привет, ".into());
                // Longer than one edit interval: the draft is a message before the rest.
                tokio::time::sleep(Duration::from_millis(300)).await;
                on_chunk("мир".into());
                tokio::time::sleep(Duration::from_millis(300)).await;
                Ok("Привет, мир".to_string())
            })
        }))
        .await;

    gateway
        .route_message(&hermes_gateway::gateway::IncomingMessage {
            platform: "telegram".into(),
            chat_id: "42".into(),
            user_id: "5".into(),
            text: "hi".into(),
            message_id: None,
            is_dm: true,
            reply_to_message_id: None,
        })
        .await
        .unwrap();

    let calls = calls.lock().unwrap();
    let sends = calls.iter().filter(|(m, _)| m == "sendMessage").count();
    assert_eq!(sends, 1, "one message only: {calls:?}");
    let (method, body) = calls.last().unwrap();
    assert_eq!(method, "editMessageText", "{calls:?}");
    assert!(
        body.contains("Привет, мир") && body.contains("99"),
        "{body}"
    );
}

/// A button press answers `ask_choice` and is not forwarded to the agent.
#[tokio::test]
async fn button_press_answers_ask_choice_and_is_not_forwarded() {
    use hermes_core::tool_cancel::CancellationToken;
    use hermes_core::traits::{ChoiceAnswer, ChoiceOption, ChoiceQuestion};
    use hermes_core::PlatformAdapter;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let sent = Arc::new(std::sync::Mutex::new(String::new()));
    let sent_seen = sent.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 16384];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = if req.contains("/sendMessage") {
                *sent_seen.lock().unwrap() = req.clone();
                r#"{"ok":true,"result":{"message_id":5,"date":1,"chat":{"id":42,"type":"private"}}}"#.to_string()
            } else if req.contains("/getUpdates") {
                // answer the press only after the question went out
                let data = {
                    let sent = sent_seen.lock().unwrap();
                    sent.split("ch:")
                        .nth(1)
                        .and_then(|s| s.split('"').next())
                        .map(str::to_string)
                };
                match data {
                    Some(data) => format!(
                        r#"{{"ok":true,"result":[{{"update_id":1,"callback_query":{{"id":"cq","from":{{"id":5,"is_bot":false,"first_name":"A"}},"data":"ch:{data}","message":{{"message_id":5,"date":1,"chat":{{"id":42,"type":"private"}}}}}}}}]}}"#
                    ),
                    None => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        r#"{"ok":true,"result":[]}"#.to_string()
                    }
                }
            } else {
                r#"{"ok":true,"result":true}"#.to_string()
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    let adapter = Arc::new(
        TelegramAdapter::new(TelegramConfig {
            token: "test".into(),
            webhook_url: None,
            polling: true,
            proxy: Default::default(),
            parse_markdown: false,
            parse_html: false,
            poll_timeout: 1,
            bot_username: None,
        })
        .unwrap()
        .with_api_base(format!("http://{addr}/bottest")),
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(adapter.clone().run_polling(tx));

    let question = ChoiceQuestion {
        text: "Run it?".to_string(),
        options: vec![ChoiceOption {
            label: "Once".to_string(),
            value: "once".to_string(),
            done: "Run it? — done".to_string(),
        }],
        timeout: Duration::from_secs(30),
        timed_out: "Run it? — timed out".to_string(),
        cancelled: "Run it? — interrupted".to_string(),
        closed_as: Default::default(),
    };
    let answer = tokio::time::timeout(
        Duration::from_secs(5),
        adapter.ask_choice("42", &question, &CancellationToken::new()),
    )
    .await
    .expect("no answer");
    assert_eq!(answer, ChoiceAnswer::Chosen("once".to_string()));
    assert!(rx.try_recv().is_err(), "press leaked to the agent");
    adapter.stop().await.unwrap();
}

/// Only a listed user can press the buttons: the press of a stranger is answered and ignored.
#[tokio::test]
async fn button_press_of_a_stranger_is_ignored_and_a_listed_user_answers() {
    use hermes_core::tool_cancel::CancellationToken;
    use hermes_core::traits::{ChoiceAnswer, ChoiceOption, ChoiceQuestion};
    use hermes_core::PlatformAdapter;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let sent = Arc::new(std::sync::Mutex::new(String::new()));
    let sent_seen = sent.clone();
    let answers = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let answers_seen = answers.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 16384];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = if req.contains("/sendMessage") {
                *sent_seen.lock().unwrap() = req.clone();
                r#"{"ok":true,"result":{"message_id":5,"date":1,"chat":{"id":-42,"type":"supergroup"}}}"#.to_string()
            } else if req.contains("/getUpdates") {
                // both presses arrive after the question went out; the stranger is first
                let question = {
                    let sent = sent_seen.lock().unwrap();
                    sent.split("ch:")
                        .nth(1)
                        .and_then(|s| s.split('"').next())
                        .and_then(|s| s.split(':').next())
                        .map(str::to_string)
                };
                match question {
                    Some(id) => format!(
                        r#"{{"ok":true,"result":[
                            {{"update_id":1,"callback_query":{{"id":"stranger","from":{{"id":99,"is_bot":false,"first_name":"S"}},"data":"ch:{id}:once","message":{{"message_id":5,"date":1,"chat":{{"id":-42,"type":"supergroup"}}}}}}}},
                            {{"update_id":2,"callback_query":{{"id":"listed","from":{{"id":5,"is_bot":false,"first_name":"A"}},"data":"ch:{id}:deny","message":{{"message_id":5,"date":1,"chat":{{"id":-42,"type":"supergroup"}}}}}}}}
                        ]}}"#
                    ),
                    None => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        r#"{"ok":true,"result":[]}"#.to_string()
                    }
                }
            } else {
                if req.contains("/answerCallbackQuery") {
                    answers_seen.lock().unwrap().push(req.clone());
                }
                r#"{"ok":true,"result":true}"#.to_string()
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    let adapter = Arc::new(
        TelegramAdapter::new(TelegramConfig {
            token: "test".into(),
            webhook_url: None,
            polling: true,
            proxy: Default::default(),
            parse_markdown: false,
            parse_html: false,
            poll_timeout: 1,
            bot_username: None,
        })
        .unwrap()
        .with_api_base(format!("http://{addr}/bottest"))
        .with_choice_users(["5".to_string()]),
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(adapter.clone().run_polling(tx));

    let question = ChoiceQuestion {
        text: "Run it?".to_string(),
        options: vec![
            ChoiceOption {
                label: "Once".to_string(),
                value: "once".to_string(),
                done: "Run it? — once".to_string(),
            },
            ChoiceOption {
                label: "Deny".to_string(),
                value: "deny".to_string(),
                done: "Run it? — denied".to_string(),
            },
        ],
        timeout: Duration::from_secs(30),
        timed_out: "Run it? — timed out".to_string(),
        cancelled: "Run it? — interrupted".to_string(),
        closed_as: Default::default(),
    };
    let answer = tokio::time::timeout(
        Duration::from_secs(5),
        adapter.ask_choice("-42", &question, &CancellationToken::new()),
    )
    .await
    .expect("no answer");
    // the stranger pressed "once" first: only the listed user's "deny" counts
    assert_eq!(answer, ChoiceAnswer::Chosen("deny".to_string()));
    assert!(rx.try_recv().is_err(), "press leaked to the agent");
    {
        let answers = answers.lock().unwrap();
        assert!(
            answers
                .iter()
                .any(|a| a.contains("stranger") && a.contains("Not allowed")),
            "the stranger got no answer: {answers:?}"
        );
    }
    adapter.stop().await.unwrap();
}

/// A message from a forum topic keeps its topic: the reply carries `message_thread_id`.
#[tokio::test]
async fn reply_goes_to_the_forum_topic_of_the_message() {
    use hermes_core::PlatformAdapter;

    let (api, calls) = spawn_recording_bot_api().await;
    let adapter = TelegramAdapter::new(TelegramConfig {
        token: "test".into(),
        webhook_url: None,
        polling: false,
        proxy: Default::default(),
        parse_markdown: false,
        parse_html: false,
        poll_timeout: 1,
        bot_username: None,
    })
    .unwrap()
    .with_api_base(api);
    adapter.send_message("-100:777", "hi", None).await.unwrap();
    let calls = calls.lock().unwrap();
    let (_, body) = &calls[0];
    assert!(body.contains("\"message_thread_id\":777"), "{body}");
    assert!(body.contains("\"chat_id\":\"-100\""), "{body}");
}

use hermes_gateway::gateway::{GatewayConfig as RuntimeConfig, IncomingMessage};
use hermes_gateway::{DmManager, Gateway, GatewayError, SessionManager};

fn telegram_on(api: String) -> Arc<TelegramAdapter> {
    Arc::new(
        TelegramAdapter::new(TelegramConfig {
            token: "test".into(),
            webhook_url: None,
            polling: false,
            proxy: Default::default(),
            parse_markdown: false,
            parse_html: false,
            poll_timeout: 1,
            bot_username: None,
        })
        .unwrap()
        .with_api_base(api),
    )
}

/// A gateway that streams into the Telegram chat on `api`; user 5 may talk to it.
/// `edit_interval_ms` is the least time between two edits of the progress message.
async fn streaming_gateway(api: String, edit_interval_ms: u64) -> Arc<Gateway> {
    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("5");
    let gateway = Arc::new(Gateway::new(
        Arc::new(SessionManager::new(Default::default())),
        dm,
        RuntimeConfig {
            streaming_enabled: true,
            streaming: hermes_gateway::stream::StreamConfig {
                edit_interval_ms,
                ..Default::default()
            },
            ..RuntimeConfig::default()
        },
    ));
    gateway.register_adapter("telegram", telegram_on(api)).await;
    gateway
}

fn hello() -> IncomingMessage {
    IncomingMessage {
        platform: "telegram".into(),
        chat_id: "42".into(),
        user_id: "5".into(),
        text: "hi".into(),
        message_id: None,
        is_dm: true,
        reply_to_message_id: None,
    }
}

/// `(method, text)` of every send and edit the fake Bot API got, in order.
fn texts(calls: &BotCalls) -> Vec<(String, String)> {
    calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(method, _)| method == "sendMessage" || method == "editMessageText")
        .map(|(method, body)| {
            let body: serde_json::Value = serde_json::from_str(body).expect("json body");
            (method.clone(), body["text"].as_str().unwrap().to_string())
        })
        .collect()
}

/// Telegram counts the 4096 limit in UTF-16 units: an emoji is 2.
fn utf16(text: &str) -> usize {
    text.encode_utf16().count()
}

/// A reply of more than 10 000 characters, Russian text and emoji, arrives whole and in
/// order: the first part by edit, the rest as next messages, each within the limit.
#[tokio::test]
async fn long_answer_arrives_whole_and_in_order() {
    let (api, calls) = spawn_recording_bot_api().await;
    let gateway = streaming_gateway(api, 100).await;
    let mut answer = String::new();
    let mut line = 0;
    while answer.chars().count() < 10_000 {
        answer.push_str(&format!("Строка номер {line} 🙂🚀 привет, мир\n"));
        line += 1;
    }
    let reply = answer.clone();
    gateway
        .set_streaming_handler(Arc::new(move |_messages, on_chunk| {
            let reply = reply.clone();
            Box::pin(async move {
                let chars: Vec<char> = reply.chars().collect();
                for part in chars.chunks(500) {
                    on_chunk(part.iter().collect());
                }
                // Longer than one edit interval: the draft is a message when the answer comes.
                tokio::time::sleep(Duration::from_millis(600)).await;
                Ok(reply)
            })
        }))
        .await;

    gateway.route_message(&hello()).await.unwrap();

    let sent = texts(&calls);
    assert_eq!(sent[0].0, "sendMessage", "{sent:?}");
    assert_ne!(sent[0].1, "...", "no placeholder");
    for (method, text) in &sent {
        assert!(utf16(text) <= 4096, "{method} is {} units", utf16(text));
    }
    let last_edit = sent
        .iter()
        .rposition(|(method, _)| method == "editMessageText")
        .expect("the draft message is edited");
    let mut delivered = sent[last_edit].1.clone();
    for (method, text) in &sent[last_edit + 1..] {
        assert_eq!(
            method, "sendMessage",
            "the rest follows the edit as new messages"
        );
        delivered.push_str(text);
    }
    assert!(
        sent.len() - last_edit >= 3,
        "at least three parts: {sent:?}"
    );
    assert_eq!(delivered, answer);
}

/// A turn that fails before any text leaves exactly one message: the short error, without
/// a bot token, a URL or a home path. No `...` is in the chat; the error still goes to
/// the caller.
#[tokio::test]
async fn failed_turn_before_any_text_sends_one_short_error_message() {
    let (api, calls) = spawn_recording_bot_api().await;
    let gateway = streaming_gateway(api, 800).await;
    gateway
        .set_streaming_handler(Arc::new(|_messages, _on_chunk| {
            Box::pin(async move {
                Err(GatewayError::Platform(
                    "provider failed: https://api.telegram.org/bot123456:ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789/getMe \
                     while reading /home/user/.hermes/config.yaml"
                        .into(),
                ))
            })
        }))
        .await;

    assert!(gateway.route_message(&hello()).await.is_err());

    let sent = texts(&calls);
    assert_eq!(sent.len(), 1, "exactly one message: {sent:?}");
    let (method, text) = &sent[0];
    assert_eq!(method, "sendMessage", "{sent:?}");
    assert!(text.starts_with("⚠️ Error: "), "{text}");
    assert!(text.contains("provider failed"), "{text}");
    for secret in ["123456:", "ABCDEFGH", "api.telegram.org", "/home/user"] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
}

/// After a tool call the first message keeps the finished row (an edit gives no
/// notification) and the answer arrives as a new message; no `...` is sent.
#[tokio::test]
async fn tool_row_stays_in_the_edited_message_and_the_answer_is_a_new_one() {
    let (api, calls) = spawn_recording_bot_api().await;
    let gateway = streaming_gateway(api, 100).await;
    gateway
        .set_streaming_handler_with_context(Arc::new(|_messages, ctx, _on_chunk| {
            Box::pin(async move {
                let reporter = ctx.reporter.expect("a streaming turn gets the reporter");
                reporter.tool("call-1", "💻 $ ls".to_string());
                // Longer than one edit interval: the row is a message before it finishes.
                tokio::time::sleep(Duration::from_millis(400)).await;
                reporter.tool("call-1", "💻 $ ls  0.4s".to_string());
                tokio::time::sleep(Duration::from_millis(400)).await;
                Ok("Готово".to_string())
            })
        }))
        .await;

    gateway.route_message(&hello()).await.unwrap();

    let sent = texts(&calls);
    assert_eq!(
        sent,
        vec![
            ("sendMessage".to_string(), "💻 $ ls".to_string()),
            ("editMessageText".to_string(), "💻 $ ls  0.4s".to_string()),
            ("sendMessage".to_string(), "Готово".to_string()),
        ]
    );
}

/// The whole course of a turn stays in the chat: the text before a tool call, the row of
/// the call, a note, and the reasoning. The first message keeps all of it with the
/// reasoning where it was seen (an edit gives no notification); the answer arrives as a new
/// message without it.
#[tokio::test]
async fn course_of_the_turn_stays_in_the_chat_and_the_answer_is_a_new_message() {
    let (api, calls) = spawn_recording_bot_api().await;
    let gateway = streaming_gateway(api, 100).await;
    gateway
        .set_streaming_handler_with_context(Arc::new(|_messages, ctx, on_chunk| {
            Box::pin(async move {
                let reporter = ctx.reporter.expect("a streaming turn gets the reporter");
                let pause = || tokio::time::sleep(Duration::from_millis(300));
                on_chunk("Сначала посмотрю.".to_string());
                pause().await;
                reporter.tool("call-1", "💻 $ ls".to_string());
                pause().await;
                reporter.tool("call-1", "💻 $ ls  0.4s".to_string());
                pause().await;
                reporter.note("Context compacted: 80 → 20 messages");
                reporter.thinking("думаю");
                pause().await;
                Ok("Готово".to_string())
            })
        }))
        .await;

    gateway.route_message(&hello()).await.unwrap();

    let course = "Сначала посмотрю.\n\n💻 $ ls  0.4s\nℹ️ Context compacted: 80 → 20 messages";
    let sent = texts(&calls);
    assert_eq!(
        sent,
        vec![
            ("sendMessage".to_string(), "Сначала посмотрю.".to_string()),
            (
                "editMessageText".to_string(),
                "Сначала посмотрю.\n\n💻 $ ls".to_string()
            ),
            (
                "editMessageText".to_string(),
                "Сначала посмотрю.\n\n💻 $ ls  0.4s".to_string()
            ),
            (
                "editMessageText".to_string(),
                format!("{course}\n\n💭 Reasoning:\nдумаю")
            ),
            ("sendMessage".to_string(), "Готово".to_string()),
        ]
    );
}

/// Several pictures go out as one album and other files on their own. A refused album is
/// sent photo by photo.
#[tokio::test]
async fn several_pictures_go_out_as_one_album() {
    use hermes_core::PlatformAdapter;

    let dir = tempfile::tempdir().unwrap();
    let files: Vec<String> = ["a.png", "b.jpg", "c.txt"]
        .iter()
        .map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, name).unwrap();
            path.to_string_lossy().into_owned()
        })
        .collect();

    let (api, calls) = spawn_scripted_bot_api(|method, _| {
        let album = r#"{"ok":true,"result":[{"message_id":7},{"message_id":8}]}"#;
        (method == "sendMediaGroup").then(|| (200, album.to_string()))
    })
    .await;
    let ids = telegram_on(api)
        .send_files("42", &files, Some("look"))
        .await
        .unwrap();
    // A reply to a picture or to the file must find its sender.
    assert_eq!(ids.len(), 3, "{ids:?}");
    assert_eq!(ids[..2], ["7", "8"]);
    let albums = bodies_of(&calls, "sendMediaGroup");
    assert_eq!(albums.len(), 1, "one album for two pictures");
    assert!(albums[0].contains("look") && albums[0].contains("b.jpg"));
    assert_eq!(bodies_of(&calls, "sendDocument").len(), 1);
    assert!(bodies_of(&calls, "sendPhoto").is_empty());

    let (api, calls) = spawn_scripted_bot_api(|method, _| {
        (method == "sendMediaGroup").then(|| {
            (
                400,
                r#"{"ok":false,"description":"Bad Request: IMAGE_PROCESS_FAILED"}"#.to_string(),
            )
        })
    })
    .await;
    telegram_on(api)
        .send_files("42", &files[..2], None)
        .await
        .unwrap();
    assert_eq!(bodies_of(&calls, "sendPhoto").len(), 2);
}

/// `(method, body)` of every call the fake Bot API got for `method`, in order.
fn bodies_of(calls: &BotCalls, method: &str) -> Vec<String> {
    calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == method)
        .map(|(_, body)| body.clone())
        .collect()
}

/// A text-only turn shows `typing` before the first message, never a `...`, and stops
/// asking for `typing` when the turn is over.
#[tokio::test]
async fn typing_comes_before_the_first_message_and_stops_with_the_turn() {
    let (api, calls) = spawn_recording_bot_api().await;
    let gateway = streaming_gateway(api, 100).await;
    gateway
        .set_streaming_handler(Arc::new(|_messages, on_chunk| {
            Box::pin(async move {
                on_chunk("Привет".into());
                // Longer than one edit interval: the draft is a message before the answer.
                tokio::time::sleep(Duration::from_millis(500)).await;
                Ok("Привет, мир".to_string())
            })
        }))
        .await;

    gateway.route_message(&hello()).await.unwrap();

    let all = calls.lock().unwrap().clone();
    let first_typing = all
        .iter()
        .position(|(method, _)| method == "sendChatAction")
        .expect("a typing action is sent");
    let first_message = all
        .iter()
        .position(|(method, _)| method == "sendMessage")
        .expect("a message is sent");
    assert!(first_typing < first_message, "{all:?}");
    let body: serde_json::Value = serde_json::from_str(&all[first_typing].1).unwrap();
    assert_eq!(body["action"], "typing", "{body}");
    assert_eq!(body["chat_id"], "42", "{body}");
    assert!(body.get("message_thread_id").is_none(), "{body}");
    for (method, text) in texts(&calls) {
        assert_ne!(text, "...", "{method} is a placeholder");
    }

    // The loop repeats every 2 s: wait longer than that and see no new request.
    let typing_at_end = bodies_of(&calls, "sendChatAction").len();
    tokio::time::sleep(Duration::from_millis(2300)).await;
    assert_eq!(
        bodies_of(&calls, "sendChatAction").len(),
        typing_at_end,
        "typing went on after the turn"
    );
}

/// In a forum topic `sendChatAction` carries the thread of the topic.
#[tokio::test]
async fn typing_in_a_forum_topic_carries_the_thread_id() {
    use hermes_core::PlatformAdapter;

    let (api, calls) = spawn_recording_bot_api().await;
    let adapter = telegram_on(api);
    assert!(adapter.can_edit_sent());
    adapter.send_typing("-100:777").await.unwrap();
    adapter.send_typing("42").await.unwrap();
    let bodies = bodies_of(&calls, "sendChatAction");
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    let topic: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(topic["chat_id"], "-100", "{topic}");
    assert_eq!(topic["message_thread_id"], 777, "{topic}");
    assert_eq!(topic["action"], "typing", "{topic}");
    let plain: serde_json::Value = serde_json::from_str(&bodies[1]).unwrap();
    assert_eq!(plain["chat_id"], "42", "{plain}");
    assert!(plain.get("message_thread_id").is_none(), "{plain}");
}

/// A turn in a forum topic asks for `typing` in that topic.
#[tokio::test]
async fn typing_of_a_turn_in_a_forum_topic_carries_the_thread_id() {
    let (api, calls) = spawn_recording_bot_api().await;
    let gateway = streaming_gateway(api, 100).await;
    gateway
        .set_streaming_handler(Arc::new(|_messages, _on_chunk| {
            Box::pin(async move { Ok("Привет".to_string()) })
        }))
        .await;
    let mut incoming = hello();
    incoming.chat_id = "-100:777".into();

    gateway.route_message(&incoming).await.unwrap();

    let bodies = bodies_of(&calls, "sendChatAction");
    assert!(!bodies.is_empty(), "no typing action");
    assert!(
        bodies[0].contains("\"message_thread_id\":777"),
        "{bodies:?}"
    );
    assert!(bodies[0].contains("\"chat_id\":\"-100\""), "{bodies:?}");
}

/// A transient Telegram error pauses typing for the chat (as the Python adapter does), so
/// the 2 s loop does not hammer a failing API; an error of the request itself does not.
#[tokio::test]
async fn typing_pauses_for_a_chat_after_a_transient_error_only() {
    use hermes_core::PlatformAdapter;

    let (api, calls) = spawn_scripted_bot_api(|method, n| match (method, n) {
        // The first request of chat 42 is rate limited, the first of chat 43 is a bad one.
        ("sendChatAction", 0) => Some((
            429,
            r#"{"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":30}}"#
                .to_string(),
        )),
        ("sendChatAction", 1) => Some((
            400,
            r#"{"ok":false,"error_code":400,"description":"Bad Request: chat not found"}"#
                .to_string(),
        )),
        _ => None,
    })
    .await;
    let adapter = telegram_on(api);

    assert!(adapter.send_typing("42").await.is_err());
    // Paused: no request, no error.
    adapter.send_typing("42").await.unwrap();
    assert_eq!(bodies_of(&calls, "sendChatAction").len(), 1);
    // Another chat is not paused; its 400 does not pause it.
    assert!(adapter.send_typing("43").await.is_err());
    adapter.send_typing("43").await.unwrap();
    assert_eq!(bodies_of(&calls, "sendChatAction").len(), 3);
}

/// The connection was refused, so Telegram never got the text: it goes again.
#[tokio::test]
async fn a_send_that_never_left_is_tried_again() {
    use hermes_core::PlatformAdapter;

    // The listener is dropped at once: the port is closed.
    let addr = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let adapter = telegram_on(format!("http://{addr}/bottest"));
    let send = tokio::spawn(async move { adapter.send_message("42", "hi", None).await });
    tokio::time::sleep(Duration::from_millis(300)).await;

    let listener = TcpListener::bind(addr).await.unwrap();
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .expect("no second try")
        .unwrap();
    assert!(read_request(&mut socket).await.contains("\"text\":\"hi\""));
    let body =
        r#"{"ok":true,"result":{"message_id":99,"date":1,"chat":{"id":42,"type":"private"}}}"#;
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(reply.as_bytes()).await.unwrap();
    send.await.unwrap().unwrap();
}

/// The request arrived and its answer was lost: the chat may show the text, so it never goes
/// again.
#[tokio::test]
async fn a_send_with_a_lost_response_is_not_tried_again() {
    use hermes_core::PlatformAdapter;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let adapter = telegram_on(format!("http://{addr}/bottest"));
    let send = tokio::spawn(async move { adapter.send_message("42", "hi", None).await });
    let (mut socket, _) = listener.accept().await.unwrap();
    read_request(&mut socket).await;
    drop(socket);

    let result = send.await.unwrap();
    assert!(
        matches!(result, Err(GatewayError::ConnectionFailed(_))),
        "{result:?}"
    );
    let second = tokio::time::timeout(Duration::from_millis(1500), listener.accept()).await;
    assert!(second.is_err(), "the text was sent again");
}

/// A live edit inside a rate limit gives the control back: the turn goes on without it.
#[tokio::test]
async fn an_edit_does_not_wait_out_a_long_rate_limit() {
    use hermes_core::PlatformAdapter;

    let (api, calls) = spawn_scripted_bot_api(|_, _| {
        Some((
            429,
            r#"{"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":30}}"#
                .to_string(),
        ))
    })
    .await;
    let adapter = telegram_on(api);
    let edit = adapter.edit_message("42", "99", "text");
    let result = tokio::time::timeout(Duration::from_secs(5), edit)
        .await
        .expect("the edit waits out the rate limit");
    assert!(result.unwrap_err().to_string().contains("retry_after=30s"));
    assert_eq!(bodies_of(&calls, "editMessageText").len(), 1);
}

/// A Bot API that refuses the first `sendMessage` with this description.
async fn refusing_bot_api(description: &'static str) -> (String, BotCalls) {
    spawn_scripted_bot_api(move |method, n| {
        (method == "sendMessage" && n == 0).then(|| {
            (
                400,
                format!(r#"{{"ok":false,"error_code":400,"description":"{description}"}}"#),
            )
        })
    })
    .await
}

/// The user deleted the question: the answer comes without the link to it.
#[tokio::test]
async fn an_answer_to_a_deleted_message_is_sent_without_the_reply() {
    let (api, calls) = refusing_bot_api("Bad Request: message to be replied not found").await;
    let sent = telegram_on(api).send_text("42", "hi", None, Some(7)).await;
    assert_eq!(sent.unwrap(), vec![99]);
    let bodies = bodies_of(&calls, "sendMessage");
    assert!(
        bodies[0].contains("\"reply_to_message_id\":7"),
        "{bodies:?}"
    );
    assert!(!bodies[1].contains("reply_to_message_id"), "{bodies:?}");
}

/// A deleted topic: a group gets the text in its root, a private chat never does.
#[tokio::test]
async fn a_deleted_topic_falls_back_to_the_root_of_a_group_only() {
    use hermes_core::PlatformAdapter;

    let (api, calls) = refusing_bot_api("Bad Request: message thread not found").await;
    let group = telegram_on(api);
    group.send_message("-100:777", "hi", None).await.unwrap();
    let bodies = bodies_of(&calls, "sendMessage");
    assert!(
        bodies[0].contains("\"message_thread_id\":777"),
        "{bodies:?}"
    );
    assert!(!bodies[1].contains("message_thread_id"), "{bodies:?}");

    let (api, calls) = refusing_bot_api("Bad Request: message thread not found").await;
    let private = telegram_on(api);
    let error = private.send_message("42:777", "hi", None).await;
    let error = error.unwrap_err().to_string();
    assert!(error.contains("topic 777"), "{error}");
    assert_eq!(bodies_of(&calls, "sendMessage").len(), 1);
}

/// The wait that the next failed poll asks for.
async fn poll_delay(adapter: &TelegramAdapter) -> u64 {
    use hermes_gateway::platforms::telegram::PollResult;

    match adapter.poll_with_backoff().await {
        PollResult::Backoff { delay_ms, .. } => delay_ms,
        PollResult::Updates(updates) => panic!("expected a conflict, got {updates:?}"),
    }
}

/// A rival process that reads the same bot: the bot backs off for longer and longer, never
/// gives up, and starts from the short wait again after a good poll. The rival is no webhook,
/// so none is deleted.
#[tokio::test]
async fn a_poll_conflict_backs_off_to_ten_minutes_and_a_good_poll_resets_it() {
    use hermes_gateway::platforms::telegram::PollResult;

    let (api, calls) = spawn_scripted_bot_api(|method, n| match (method, n) {
        ("getUpdates", 9) => Some((200, r#"{"ok":true,"result":[]}"#.to_string())),
        ("getUpdates", _) => Some((
            409,
            r#"{"ok":false,"error_code":409,"description":"Conflict: terminated by other getUpdates request; make sure that only one bot instance is running"}"#
                .to_string(),
        )),
        _ => None,
    })
    .await;
    let adapter = telegram_on(api);

    let mut delays = Vec::new();
    for _ in 0..9 {
        delays.push(poll_delay(&adapter).await / 1000);
    }
    assert_eq!(delays, [15, 25, 35, 45, 55, 120, 300, 600, 600]);

    assert!(matches!(
        adapter.poll_with_backoff().await,
        PollResult::Updates(_)
    ));
    assert_eq!(poll_delay(&adapter).await, 15_000);
    assert!(bodies_of(&calls, "deleteWebhook").is_empty());
}

/// A webhook of an earlier setup blocks `getUpdates` for ever: the bot removes it and keeps the
/// messages that wait on the server.
#[tokio::test]
async fn a_stale_webhook_is_removed_without_dropping_the_waiting_messages() {
    let (api, calls) = spawn_scripted_bot_api(|method, n| match (method, n) {
        ("getUpdates", 0) => Some((
            409,
            r#"{"ok":false,"error_code":409,"description":"Conflict: can't use getUpdates method while webhook is active; use deleteWebhook to delete the webhook first"}"#
                .to_string(),
        )),
        ("deleteWebhook", _) => Some((200, r#"{"ok":true,"result":true}"#.to_string())),
        _ => None,
    })
    .await;

    poll_delay(&telegram_on(api)).await;

    let bodies = bodies_of(&calls, "deleteWebhook");
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(
        bodies[0].contains("\"drop_pending_updates\":false"),
        "{bodies:?}"
    );
}

/// The text of `chat_id`, sent by the user of `hello()`.
fn said_in(chat_id: &str, text: &str) -> IncomingMessage {
    IncomingMessage {
        chat_id: chat_id.into(),
        text: text.into(),
        ..hello()
    }
}

/// `(message_thread_id, text)` of every `sendMessage` that the fake Bot API got.
fn sent_to_topics(calls: &BotCalls) -> Vec<(Option<i64>, String)> {
    let bodies = bodies_of(calls, "sendMessage");
    let sent = bodies.iter().map(|body| {
        let body: serde_json::Value = serde_json::from_str(body).expect("json body");
        let text = body["text"].as_str().unwrap().to_string();
        (body["message_thread_id"].as_i64(), text)
    });
    sent.collect()
}

/// A gateway on `api` whose agent notes how many messages each turn gets.
async fn counting_gateway(api: String) -> (Arc<Gateway>, Arc<std::sync::Mutex<Vec<usize>>>) {
    let gateway = streaming_gateway(api, 100).await;
    let histories = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = histories.clone();
    gateway
        .set_streaming_handler(Arc::new(move |messages, _on_chunk| {
            seen.lock().unwrap().push(messages.len());
            Box::pin(async move { Ok("answer".to_string()) })
        }))
        .await;
    (gateway, histories)
}

/// `/new NAME` in a private chat opens a topic with a session of its own. The old place gets
/// one line and keeps its session.
#[tokio::test]
async fn new_in_a_private_chat_opens_a_topic_with_its_own_session() {
    let (api, calls) = spawn_scripted_bot_api(|method, _| {
        (method == "createForumTopic").then(|| {
            let topic =
                r#"{"ok":true,"result":{"message_thread_id":77,"name":"Plans","icon_color":1}}"#;
            (200, topic.to_string())
        })
    })
    .await;
    let (gateway, histories) = counting_gateway(api).await;
    gateway.route_message(&hello()).await.unwrap();
    let before = sent_to_topics(&calls).len();

    gateway
        .route_message(&said_in("42", "/new Plans"))
        .await
        .unwrap();

    let topics = bodies_of(&calls, "createForumTopic");
    assert_eq!(topics.len(), 1, "{topics:?}");
    let topic: serde_json::Value = serde_json::from_str(&topics[0]).unwrap();
    assert_eq!(topic["name"], "Plans");
    let sent = sent_to_topics(&calls).split_off(before);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent.iter().filter(|(to, _)| *to == Some(77)).count(), 1);
    assert!(
        sent.iter()
            .any(|(to, text)| to.is_none() && text.contains("Plans")),
        "{sent:?}"
    );

    gateway
        .route_message(&said_in("42:77", "hi"))
        .await
        .unwrap();
    gateway.route_message(&hello()).await.unwrap();
    // The topic starts empty; the old place still has its question and its answer.
    assert_eq!(*histories.lock().unwrap(), [1, 1, 3]);
}

/// With Threaded Mode off the Bot API refuses the topic: the session starts anew in place, and
/// the one answer says why there is no topic.
#[tokio::test]
async fn a_refused_topic_resets_the_session_in_place_and_says_why() {
    let (api, calls) = spawn_scripted_bot_api(|method, _| {
        (method == "createForumTopic").then(|| {
            let refusal =
                r#"{"ok":false,"error_code":400,"description":"Bad Request: the chat is not a forum"}"#;
            (400, refusal.to_string())
        })
    })
    .await;
    let (gateway, histories) = counting_gateway(api).await;
    gateway.route_message(&hello()).await.unwrap();
    let before = sent_to_topics(&calls).len();

    gateway.route_message(&said_in("42", "/new")).await.unwrap();

    let sent = sent_to_topics(&calls).split_off(before);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].1.contains("not a forum"), "{sent:?}");
    gateway.route_message(&hello()).await.unwrap();
    assert_eq!(*histories.lock().unwrap(), [1, 1]);
}

/// A plain message in the root of a private chat opens a topic when the bot has Threaded Mode.
/// An edit goes to the topic of its message. A command and a stranger stay in the root, and so
/// does a message whose topic Telegram refuses.
#[tokio::test]
async fn a_root_message_of_a_private_chat_opens_a_topic() {
    use hermes_core::PlatformAdapter;

    let message = |id: i64, user: i64, text: &str| {
        serde_json::json!({
            "message_id": id, "date": 1, "text": text,
            "chat": {"id": user, "type": "private"},
            "from": {"id": user, "is_bot": false, "first_name": "A"},
        })
    };
    let updates = serde_json::json!({"ok": true, "result": [
        {"update_id": 1, "message": message(1, 5, "weather?")},
        {"update_id": 2, "message": message(2, 5, "/help")},
        {"update_id": 3, "message": message(3, 5, "and now?")},
        {"update_id": 4, "edited_message": message(1, 5, "weather today?")},
        {"update_id": 5, "message": message(5, 6, "let me in")},
    ]})
    .to_string();
    let (api, calls) = spawn_scripted_bot_api(move |method, n| match (method, n) {
        ("getUpdates", 0) => Some((200, updates.clone())),
        ("getUpdates", _) => Some((200, r#"{"ok":true,"result":[]}"#.to_string())),
        ("getMe", _) => Some((
            200,
            r#"{"ok":true,"result":{"id":777,"is_bot":true,"first_name":"B","username":"my_bot","has_topics_enabled":true}}"#
                .to_string(),
        )),
        ("createForumTopic", 0) => Some((
            200,
            r#"{"ok":true,"result":{"message_thread_id":77,"name":"weather?","icon_color":1}}"#
                .to_string(),
        )),
        ("createForumTopic", _) => Some((
            400,
            r#"{"ok":false,"error_code":400,"description":"Bad Request: the chat is not a forum"}"#
                .to_string(),
        )),
        _ => None,
    })
    .await;
    let gateway = streaming_gateway(api.clone(), 100).await;
    let adapter = Arc::new(
        TelegramAdapter::new(TelegramConfig {
            token: "test".into(),
            webhook_url: None,
            polling: true,
            proxy: Default::default(),
            parse_markdown: false,
            parse_html: false,
            poll_timeout: 1,
            bot_username: None,
        })
        .unwrap()
        .with_api_base(api)
        .with_gateway(Arc::downgrade(&gateway)),
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let task = tokio::spawn(adapter.clone().run_polling(tx));

    let mut places = Vec::new();
    for _ in 0..5 {
        let got = tokio::time::timeout(std::time::Duration::from_secs(8), rx.recv())
            .await
            .expect("no message reached the agent")
            .unwrap();
        places.push((got.text, got.chat_id));
    }
    adapter.stop().await.unwrap();
    task.await.unwrap();

    places.sort();
    // The id of a private chat is the id of its user.
    let expected = [
        ("/help", "5"),
        ("and now?", "5"),
        ("let me in", "6"),
        ("weather today?", "5:77"),
        ("weather?", "5:77"),
    ];
    assert_eq!(
        places,
        expected.map(|(text, place)| (text.to_string(), place.to_string()))
    );
    let topics = bodies_of(&calls, "createForumTopic");
    assert_eq!(topics.len(), 2, "{topics:?}");
    assert!(topics[0].contains("\"name\":\"weather?\""), "{topics:?}");
}

/// `/reset` is the way to clear a place without a new topic.
#[tokio::test]
async fn reset_opens_no_topic() {
    let (api, calls) = spawn_recording_bot_api().await;
    let (gateway, _) = counting_gateway(api).await;

    gateway
        .route_message(&said_in("42", "/reset"))
        .await
        .unwrap();

    assert!(bodies_of(&calls, "createForumTopic").is_empty());
    assert_eq!(sent_to_topics(&calls).len(), 1);
}
