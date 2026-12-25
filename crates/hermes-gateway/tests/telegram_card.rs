#![cfg(feature = "telegram")]

//! The card with buttons of `ask_choice`: it ends in every case with the buttons gone and
//! a line that tells how it ended. A fake Bot API on 127.0.0.1 records every call and hands
//! out the button presses through `getUpdates`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_core::tool_cancel::CancellationToken;
use hermes_core::traits::{ChoiceAnswer, ChoiceOption, ChoiceQuestion, PlatformAdapter};
use hermes_gateway::platforms::telegram::{TelegramAdapter, TelegramConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type BotCalls = Arc<Mutex<Vec<(String, String)>>>;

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

/// Fake Bot API. `sendMessage` answers with the ids 100, 101, ... in order, `getUpdates`
/// hands out the queued presses, everything else answers `true`. `script(method, n)` may
/// answer the `n`-th (from 0) call of a method with `(status, json body)` instead.
struct FakeBot {
    api: String,
    calls: BotCalls,
    presses: Arc<Mutex<VecDeque<String>>>,
}

type Script = Arc<dyn Fn(&str, usize) -> Option<(u16, String)> + Send + Sync>;

async fn spawn_bot(
    script: impl Fn(&str, usize) -> Option<(u16, String)> + Send + Sync + 'static,
) -> FakeBot {
    let script: Script = Arc::new(script);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let calls: BotCalls = Arc::new(Mutex::new(Vec::new()));
    let presses: Arc<Mutex<VecDeque<String>>> = Arc::default();
    let (seen, queue) = (calls.clone(), presses.clone());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (script, seen, queue) = (script.clone(), seen.clone(), queue.clone());
            // One task per connection: a long poll must not hold the other calls back.
            tokio::spawn(async move {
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
                let (status, body) = match script(&method, nth) {
                    Some(scripted) => scripted,
                    None => match method.as_str() {
                        "sendMessage" => (
                            200,
                            format!(
                                r#"{{"ok":true,"result":{{"message_id":{},"date":1,"chat":{{"id":42,"type":"private"}}}}}}"#,
                                100 + nth
                            ),
                        ),
                        "getUpdates" => {
                            let due: Vec<String> = queue.lock().unwrap().drain(..).collect();
                            if due.is_empty() {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                            (
                                200,
                                format!(r#"{{"ok":true,"result":[{}]}}"#, due.join(",")),
                            )
                        }
                        _ => (200, r#"{"ok":true,"result":true}"#.to_string()),
                    },
                };
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    FakeBot {
        api: format!("http://{addr}/bottest"),
        calls,
        presses,
    }
}

impl FakeBot {
    /// JSON bodies of the calls of one Bot API method, in order.
    fn bodies(&self, method: &str) -> Vec<serde_json::Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, body)| serde_json::from_str(body).expect("json body"))
            .collect()
    }

    /// Wait until `method` was called `n` times.
    async fn wait_for(&self, method: &str, n: usize) {
        for _ in 0..500 {
            if self.bodies(method).len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "{method} was called {} times, wanted {n}",
            self.bodies(method).len()
        );
    }

    /// The id of the card that was sent last: the middle part of `ch:<id>:<value>`.
    fn card_id(&self) -> String {
        let sent = self.bodies("sendMessage");
        let data = sent.last().expect("a card was sent")["reply_markup"]["inline_keyboard"][0][0]
            ["callback_data"]
            .as_str()
            .expect("callback data")
            .to_string();
        data.split(':').nth(1).expect("card id").to_string()
    }

    /// Queue the press of a button by the user `user`.
    fn press(&self, user: i64, card: &str, value: &str, query: &str) {
        static NEXT_UPDATE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);
        let update = format!(
            r#"{{"update_id":{},"callback_query":{{"id":"{query}","from":{{"id":{user},"is_bot":false,"first_name":"A"}},"data":"ch:{card}:{value}","message":{{"message_id":100,"date":1,"chat":{{"id":42,"type":"private"}}}}}}}}"#,
            NEXT_UPDATE.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        );
        self.presses.lock().unwrap().push_back(update);
    }

    /// The text that the callback query `query` was answered with.
    fn answer_of(&self, query: &str) -> Option<String> {
        self.bodies("answerCallbackQuery")
            .into_iter()
            .find(|body| body["callback_query_id"] == query)
            .map(|body| body["text"].as_str().unwrap_or_default().to_string())
    }
}

fn adapter(bot: &FakeBot, listed: Option<&str>) -> Arc<TelegramAdapter> {
    let adapter = TelegramAdapter::new(TelegramConfig {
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
    .with_api_base(bot.api.clone());
    Arc::new(match listed {
        Some(user) => adapter.with_choice_users([user.to_string()]),
        None => adapter,
    })
}

/// Polling gets the presses to the adapter. The receiver must stay empty: a press is not a
/// message for the agent.
fn start_polling(
    adapter: &Arc<TelegramAdapter>,
) -> tokio::sync::mpsc::Receiver<hermes_gateway::gateway::IncomingMessage> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(adapter.clone().run_polling(tx));
    rx
}

fn option(label: &str, value: &str, done: &str) -> ChoiceOption {
    ChoiceOption {
        label: label.into(),
        value: value.into(),
        done: done.into(),
    }
}

fn question(text: &str, timeout: Duration) -> ChoiceQuestion {
    ChoiceQuestion {
        text: text.into(),
        options: vec![
            option("Allow Once", "once", "Run it? — ✅ Allowed once"),
            option("Deny", "deny", "Run it? — ❌ Denied"),
        ],
        timeout,
        timed_out: "Run it? — ⌛ Timed out".into(),
        cancelled: "Run it? — ⚡ Interrupted".into(),
        closed_as: Default::default(),
    }
}

const LONG: Duration = Duration::from_secs(30);

fn ask(
    adapter: &Arc<TelegramAdapter>,
    question: ChoiceQuestion,
    cancel: &CancellationToken,
) -> tokio::task::JoinHandle<ChoiceAnswer> {
    let (adapter, cancel) = (adapter.clone(), cancel.clone());
    tokio::spawn(async move { adapter.ask_choice("42", &question, &cancel).await })
}

async fn finished(handle: tokio::task::JoinHandle<ChoiceAnswer>) -> ChoiceAnswer {
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("the question did not end")
        .unwrap()
}

#[tokio::test]
async fn the_card_has_one_row_of_buttons_and_a_press_ends_it_without_buttons() {
    let bot = spawn_bot(|_, _| None).await;
    let adapter = adapter(&bot, None);
    let mut rx = start_polling(&adapter);

    let handle = ask(
        &adapter,
        question("**Run it?**", LONG),
        &CancellationToken::new(),
    );
    bot.wait_for("sendMessage", 1).await;
    let card = &bot.bodies("sendMessage")[0];
    // The card is Markdown source whatever the config says (parse_markdown is off here).
    assert_eq!(card["text"], "<b>Run it?</b>");
    assert_eq!(card["parse_mode"], "HTML");
    let buttons = card["reply_markup"]["inline_keyboard"].as_array().unwrap();
    assert_eq!(buttons.len(), 1);
    let labels: Vec<_> = buttons[0]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["text"].clone())
        .collect();
    assert_eq!(labels, ["Allow Once", "Deny"]);

    bot.press(5, &bot.card_id(), "once", "cq1");
    assert_eq!(finished(handle).await, ChoiceAnswer::Chosen("once".into()));

    let edits = bot.bodies("editMessageText");
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["message_id"], 100);
    assert_eq!(edits[0]["text"], "Run it? — ✅ Allowed once");
    assert!(
        edits[0].get("reply_markup").is_none(),
        "an edit with reply_markup keeps the buttons: {}",
        edits[0]
    );
    assert_eq!(bot.answer_of("cq1").as_deref(), Some(""));
    assert!(rx.try_recv().is_err(), "the press leaked to the agent");
    adapter.stop().await.unwrap();
}

#[tokio::test]
async fn the_time_over_ends_the_card_with_the_line_about_the_time() {
    let bot = spawn_bot(|_, _| None).await;
    let adapter = adapter(&bot, None);

    let answer = finished(ask(
        &adapter,
        question("Run it?", Duration::from_millis(100)),
        &CancellationToken::new(),
    ))
    .await;

    assert_eq!(answer, ChoiceAnswer::TimedOut);
    let edits = bot.bodies("editMessageText");
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["text"], "Run it? — ⌛ Timed out");
    assert!(edits[0].get("reply_markup").is_none());
    assert_eq!(
        bot.bodies("sendMessage").len(),
        1,
        "no second message when the edit works"
    );
}

#[tokio::test]
async fn the_time_over_with_a_failed_edit_sends_the_line_as_a_new_message() {
    let bot = spawn_bot(|method, _| {
        (method == "editMessageText").then(|| {
            (
                400,
                r#"{"ok":false,"error_code":400,"description":"Bad Request: message to edit not found"}"#.to_string(),
            )
        })
    })
    .await;
    let adapter = adapter(&bot, None);

    let answer = finished(ask(
        &adapter,
        question("Run it?", Duration::from_millis(100)),
        &CancellationToken::new(),
    ))
    .await;

    assert_eq!(answer, ChoiceAnswer::TimedOut);
    let sent = bot.bodies("sendMessage");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1]["text"], "Run it? — ⌛ Timed out");
    assert!(sent[1].get("reply_markup").is_none());
}

#[tokio::test]
async fn a_cancel_ends_the_card_as_interrupted() {
    let bot = spawn_bot(|_, _| None).await;
    let adapter = adapter(&bot, None);
    let cancel = CancellationToken::new();

    let handle = ask(&adapter, question("Run it?", LONG), &cancel);
    bot.wait_for("sendMessage", 1).await;
    cancel.cancel();

    assert_eq!(finished(handle).await, ChoiceAnswer::Cancelled);
    let edits = bot.bodies("editMessageText");
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["text"], "Run it? — ⚡ Interrupted");
    assert!(edits[0].get("reply_markup").is_none());
}

#[tokio::test]
async fn a_press_on_a_closed_card_is_answered_and_changes_nothing() {
    let bot = spawn_bot(|_, _| None).await;
    let adapter = adapter(&bot, None);
    let mut rx = start_polling(&adapter);

    let handle = ask(
        &adapter,
        question("Run it?", LONG),
        &CancellationToken::new(),
    );
    bot.wait_for("sendMessage", 1).await;
    let card = bot.card_id();
    bot.press(5, &card, "deny", "first");
    assert_eq!(finished(handle).await, ChoiceAnswer::Chosen("deny".into()));

    // The same button once more: the old card, as the user still sees it in the chat.
    bot.press(5, &card, "once", "late");
    bot.wait_for("answerCallbackQuery", 2).await;

    assert_eq!(
        bot.answer_of("late").as_deref(),
        Some("This question is closed.")
    );
    assert_eq!(bot.bodies("editMessageText").len(), 1);
    assert!(rx.try_recv().is_err(), "the press leaked to the agent");
    adapter.stop().await.unwrap();
}

#[tokio::test]
async fn a_stranger_cannot_press_and_the_card_stays_open() {
    let bot = spawn_bot(|_, _| None).await;
    let adapter = adapter(&bot, Some("5"));
    let _rx = start_polling(&adapter);

    let handle = ask(
        &adapter,
        question("Run it?", LONG),
        &CancellationToken::new(),
    );
    bot.wait_for("sendMessage", 1).await;
    let card = bot.card_id();
    bot.press(99, &card, "once", "stranger");
    bot.wait_for("answerCallbackQuery", 1).await;
    assert_eq!(bot.answer_of("stranger").as_deref(), Some("Not allowed"));
    assert!(!handle.is_finished(), "a stranger answered the question");
    assert!(bot.bodies("editMessageText").is_empty());

    bot.press(5, &card, "deny", "listed");
    assert_eq!(finished(handle).await, ChoiceAnswer::Chosen("deny".into()));
    adapter.stop().await.unwrap();
}

#[tokio::test]
async fn typing_is_paused_while_a_card_is_open_and_comes_back() {
    let bot = spawn_bot(|_, _| None).await;
    let adapter = adapter(&bot, None);
    let _rx = start_polling(&adapter);

    let handle = ask(
        &adapter,
        question("Run it?", LONG),
        &CancellationToken::new(),
    );
    bot.wait_for("sendMessage", 1).await;
    adapter.send_typing("42").await.unwrap();
    assert!(
        bot.bodies("sendChatAction").is_empty(),
        "typing while the bot waits for the user"
    );
    // Another chat is not affected.
    adapter.send_typing("7").await.unwrap();
    assert_eq!(bot.bodies("sendChatAction").len(), 1);

    bot.press(5, &bot.card_id(), "once", "cq");
    finished(handle).await;
    adapter.send_typing("42").await.unwrap();
    assert_eq!(
        bot.bodies("sendChatAction").len(),
        2,
        "typing did not come back"
    );
    adapter.stop().await.unwrap();
}

#[tokio::test]
async fn a_dropped_question_closes_the_press_and_frees_typing() {
    let bot = spawn_bot(|_, _| None).await;
    let adapter = adapter(&bot, None);
    let _rx = start_polling(&adapter);

    let handle = ask(
        &adapter,
        question("Run it?", LONG),
        &CancellationToken::new(),
    );
    bot.wait_for("sendMessage", 1).await;
    let card = bot.card_id();
    handle.abort();
    let _ = handle.await;

    adapter.send_typing("42").await.unwrap();
    assert_eq!(
        bot.bodies("sendChatAction").len(),
        1,
        "typing stayed paused after the drop"
    );
    bot.press(5, &card, "once", "late");
    bot.wait_for("answerCallbackQuery", 1).await;
    assert_eq!(
        bot.answer_of("late").as_deref(),
        Some("This question is closed.")
    );
    adapter.stop().await.unwrap();
}

#[tokio::test]
async fn a_card_that_cannot_be_sent_is_unavailable_and_edits_nothing() {
    let bot = spawn_bot(|method, _| {
        (method == "sendMessage").then(|| {
            (
                403,
                r#"{"ok":false,"error_code":403,"description":"Forbidden: bot was blocked by the user"}"#.to_string(),
            )
        })
    })
    .await;
    let adapter = adapter(&bot, None);

    let answer = finished(ask(
        &adapter,
        question("Run it?", LONG),
        &CancellationToken::new(),
    ))
    .await;

    assert_eq!(answer, ChoiceAnswer::Unavailable);
    assert!(bot.bodies("editMessageText").is_empty());
    adapter.send_typing("42").await.unwrap();
    assert_eq!(
        bot.bodies("sendChatAction").len(),
        1,
        "typing stayed paused"
    );
}

#[tokio::test]
async fn a_long_card_has_the_buttons_on_the_last_part_and_that_part_is_edited() {
    let bot = spawn_bot(|_, _| None).await;
    let adapter = adapter(&bot, None);
    let _rx = start_polling(&adapter);
    let text = "a line of the command\n".repeat(400);

    let handle = ask(&adapter, question(&text, LONG), &CancellationToken::new());
    bot.wait_for("sendMessage", 3).await;
    let sent = bot.bodies("sendMessage");
    assert_eq!(sent.len(), 3);
    assert!(sent[0].get("reply_markup").is_none());
    assert!(sent[1].get("reply_markup").is_none());
    assert!(sent[2].get("reply_markup").is_some());

    bot.press(5, &bot.card_id(), "once", "cq");
    assert_eq!(finished(handle).await, ChoiceAnswer::Chosen("once".into()));
    let edits = bot.bodies("editMessageText");
    assert_eq!(edits.len(), 1);
    assert_eq!(
        edits[0]["message_id"], 102,
        "the part with the buttons is the one that ends"
    );
    adapter.stop().await.unwrap();
}
