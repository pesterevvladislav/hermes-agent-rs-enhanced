#![cfg(feature = "telegram")]
//! What the agent gets from the updates of the Telegram Bot API.

use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use hermes_core::PlatformAdapter;
use hermes_gateway::gateway::{GatewayConfig as RuntimeConfig, IncomingMessage};
use hermes_gateway::platforms::telegram::{TelegramAdapter, TelegramConfig};
use hermes_gateway::{DmManager, Gateway, SessionManager};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc::Receiver;

/// The bot of the fake Bot API is `@my_bot` with the id 777. The token must reach no text.
const TOKEN: &str = "777:SECRET";

/// The home of all tests of this file: the downloads go there and never to `~/.hermes`.
static HOME: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    std::env::set_var("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1");
    std::env::set_var("TOOL_GATEWAY_USER_TOKEN", "test");
    std::env::set_var("OPENAI_AUDIO_GATEWAY_URL", spawn_whisper());
    home
});

/// Fake transcription server. The content of the audio file decides the answer.
fn spawn_whisper() -> String {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            while !request_is_whole(&data) {
                match socket.read(&mut buf) {
                    Ok(n) if n > 0 => data.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            let request = String::from_utf8_lossy(&data).to_string();
            let (status, body) = if request.contains("BROKEN") {
                (500, "{}")
            } else if request.contains("SILENCE") {
                (200, r#"{"text":"  "}"#)
            } else {
                (200, r#"{"text":"купи молоко"}"#)
            };
            let _ = socket.write_all(&reply(status, body.as_bytes()));
        }
    });
    format!("http://{addr}")
}

fn request_is_whole(data: &[u8]) -> bool {
    let Some(head_end) = data.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&data[..head_end]).to_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    data.len() >= head_end + 4 + length
}

fn reply(status: u16, body: &[u8]) -> Vec<u8> {
    let mut reply = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    reply.extend_from_slice(body);
    reply
}

type Calls = Arc<Mutex<Vec<(String, String)>>>;

/// Fake Bot API: the first `getUpdates` gives `updates`, later ones nothing. A file id is also
/// the path of the file and its content, except: `big` is over the limit of the Bot API, `gone`
/// has a path that cannot be downloaded.
async fn spawn_bot_api(updates: Vec<Value>) -> (String, Calls) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let calls = Calls::default();
    let seen = calls.clone();
    let updates = Arc::new(Mutex::new(Some(updates)));
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (seen, updates) = (seen.clone(), updates.clone());
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut buf = vec![0u8; 16384];
                while !request_is_whole(&data) {
                    match socket.read(&mut buf).await {
                        Ok(n) if n > 0 => data.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
                let request = String::from_utf8_lossy(&data).to_string();
                let path = request.split_whitespace().nth(1).unwrap_or_default();
                let body = request.split("\r\n\r\n").nth(1).unwrap_or_default();
                let answer = if let Some(file) = path.strip_prefix(&format!("/file/bot{TOKEN}/")) {
                    seen.lock().unwrap().push(("file".into(), file.into()));
                    match file {
                        "gone" => reply(404, b"{}"),
                        _ => reply(200, file.as_bytes()),
                    }
                } else {
                    let method = path.rsplit('/').next().unwrap_or_default().to_string();
                    seen.lock().unwrap().push((method.clone(), body.into()));
                    let result = match method.as_str() {
                        "getUpdates" => {
                            let first = updates.lock().unwrap().take();
                            if first.is_none() {
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                            json!(first.unwrap_or_default())
                        }
                        "getMe" => json!({"id": 777, "is_bot": true, "username": "my_bot"}),
                        "getFile" => {
                            let asked: Value = serde_json::from_str(body).unwrap();
                            let id = asked["file_id"].as_str().unwrap();
                            json!({"file_id": id, "file_path": id})
                        }
                        "sendMessage" => {
                            json!({"message_id": 99, "chat": {"id": 42, "type": "private"}})
                        }
                        _ => json!(true),
                    };
                    if result["file_id"] == "big" {
                        reply(
                            400,
                            br#"{"ok":false,"description":"Bad Request: file is too big"}"#,
                        )
                    } else {
                        reply(
                            200,
                            json!({"ok": true, "result": result}).to_string().as_bytes(),
                        )
                    }
                };
                let _ = socket.write_all(&answer).await;
            });
        }
    });
    (format!("http://{addr}/bot{TOKEN}"), calls)
}

fn adapter_on(api: String) -> TelegramAdapter {
    LazyLock::force(&HOME);
    TelegramAdapter::new(TelegramConfig {
        token: TOKEN.into(),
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
}

/// A message of user 5 in the private chat 42 with the fields of `extra` on top.
fn message(id: i64, extra: Value) -> Value {
    let mut message = json!({
        "message_id": id,
        "date": 1,
        "chat": {"id": 42, "type": "private"},
        "from": {"id": 5, "is_bot": false, "first_name": "A"},
    });
    for (key, value) in extra.as_object().unwrap() {
        message[key] = value.clone();
    }
    json!({"update_id": id, "message": message})
}

/// The same in the group -100.
fn in_group(id: i64, extra: Value) -> Value {
    let mut update = message(id, extra);
    update["message"]["chat"] = json!({"id": -100, "type": "supergroup"});
    update
}

/// The next message for the agent; every one is checked for the bot token.
async fn next(rx: &mut Receiver<IncomingMessage>) -> IncomingMessage {
    let message = tokio::time::timeout(Duration::from_secs(8), rx.recv())
        .await
        .expect("no message reached the agent")
        .unwrap();
    assert!(!message.text.contains("SECRET"), "{}", message.text);
    message
}

async fn assert_no_more(rx: &mut Receiver<IncomingMessage>) {
    if let Ok(Some(more)) = tokio::time::timeout(Duration::from_millis(400), rx.recv()).await {
        panic!("unexpected message: {}", more.text);
    }
}

/// Poll `updates` with `adapter` and give the first `count` texts for the agent. There must be
/// no other one.
async fn texts_from(adapter: TelegramAdapter, count: usize) -> Vec<String> {
    let adapter = Arc::new(adapter);
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let task = tokio::spawn(adapter.clone().run_polling(tx));
    let mut texts = Vec::new();
    for _ in 0..count {
        texts.push(next(&mut rx).await.text);
    }
    assert_no_more(&mut rx).await;
    adapter.stop().await.unwrap();
    task.await.unwrap();
    texts
}

async fn texts_of(updates: Vec<Value>, count: usize) -> (Vec<String>, Calls) {
    let (api, calls) = spawn_bot_api(updates).await;
    (texts_from(adapter_on(api), count).await, calls)
}

/// The path that a note names: `... saved at: PATH.` or `... saved at: PATH]`.
fn saved_path(text: &str) -> std::path::PathBuf {
    let path = text.split("saved at: ").nth(1).expect(text);
    let end = path.find([']', '\n', ' ']).unwrap();
    path[..end].trim_end_matches('.').into()
}

fn bodies(calls: &Calls, method: &str) -> Vec<String> {
    let calls = calls.lock().unwrap();
    let of_method = calls.iter().filter(|(name, _)| name == method);
    of_method.map(|(_, body)| body.clone()).collect()
}

#[tokio::test]
async fn a_photo_is_saved_in_the_hermes_home_and_named_with_its_caption() {
    let photo = json!([
        {"file_id": "photos/small.jpg", "file_unique_id": "s", "width": 9, "height": 9},
        {"file_id": "photos/large.jpg", "file_unique_id": "l", "width": 90, "height": 90},
    ]);
    let updates = vec![message(1, json!({"photo": photo, "caption": "что это?"}))];
    let (texts, _) = texts_of(updates, 1).await;

    let path = saved_path(&texts[0]);
    assert!(path.starts_with(HOME.path().join("cache/telegram")));
    assert_eq!(std::fs::read(&path).unwrap(), b"photos/large.jpg");
    assert!(texts[0].contains("vision_analyze"), "{}", texts[0]);
    assert!(texts[0].ends_with("\nчто это?"), "{}", texts[0]);
}

#[tokio::test]
async fn a_file_name_of_a_sender_leaves_no_folder_and_overwrites_no_file() {
    let document = |id: i64, file: &str| {
        let name = "../../../.ssh/отчёт 1.pdf";
        message(
            id,
            json!({"document": {"file_id": file, "file_name": name}}),
        )
    };
    let (texts, _) = texts_of(vec![document(1, "one"), document(2, "two")], 2).await;

    let paths = [saved_path(&texts[0]), saved_path(&texts[1])];
    for (path, content) in paths.iter().zip(["one", "two"]) {
        assert_eq!(path.parent().unwrap(), HOME.path().join("cache/telegram"));
        assert!(path.to_str().unwrap().ends_with("отчёт_1.pdf"), "{path:?}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), content);
    }
    assert_ne!(paths[0], paths[1]);
}

#[tokio::test]
async fn a_small_text_document_is_read_into_the_message() {
    let document = |id: i64, file: &str, name: &str| {
        message(
            id,
            json!({"document": {"file_id": file, "file_name": name}}),
        )
    };
    let big = "x".repeat(100 * 1024 + 1);
    let updates = vec![
        document(1, "the-words", "notes.txt"),
        document(2, "%PDF-1.7", "scan.pdf"),
        document(3, &big, "big.log"),
    ];
    let (texts, _) = texts_of(updates, 3).await;

    assert!(
        texts[0].contains("[Content of notes.txt]:\nthe-words"),
        "{}",
        texts[0]
    );
    for text in &texts[1..] {
        assert!(
            !text.contains("[Content of"),
            "{}",
            &text[..200.min(text.len())]
        );
    }
}

#[tokio::test]
async fn a_lost_file_is_told_to_the_user_and_to_the_agent() {
    let video = |id: i64, file: &str| message(id, json!({"video": {"file_id": file}}));
    let (texts, calls) = texts_of(vec![video(1, "big"), video(2, "gone")], 2).await;

    assert!(texts[0].contains("larger than 20 MB"), "{}", texts[0]);
    assert!(texts[1].contains("the download failed"), "{}", texts[1]);
    let told = bodies(&calls, "sendMessage");
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[0].contains("larger than 20 MB"), "{told:?}");
    assert!(
        told[0].contains("\"reply_to_message_id\":1") || told[0].contains("\"message_id\":1"),
        "{told:?}"
    );
    assert!(!told.concat().contains("SECRET"), "{told:?}");
}

#[tokio::test]
async fn no_file_of_a_stranger_is_downloaded() {
    let voice = json!({"file_id": "v.oga", "file_unique_id": "v", "duration": 1});
    let mut of_stranger = message(1, json!({"voice": voice}));
    of_stranger["message"]["from"]["id"] = json!(6);
    let of_user = message(2, json!({"document": {"file_id": "mine"}}));
    let (api, calls) = spawn_bot_api(vec![of_stranger, of_user]).await;

    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("5");
    let sessions = Arc::new(SessionManager::new(Default::default()));
    let gateway = Arc::new(Gateway::new(sessions, dm, RuntimeConfig::default()));
    let adapter = adapter_on(api).with_gateway(Arc::downgrade(&gateway));
    let texts = texts_from(adapter, 2).await;

    assert!(
        texts.iter().any(|text| text.contains("not downloaded")),
        "{texts:?}"
    );
    assert_eq!(bodies(&calls, "file"), ["mine"]);
}

#[tokio::test]
async fn a_voice_message_reaches_the_agent_as_words() {
    let voice = |id: i64, file: &str| {
        message(
            id,
            json!({"voice": {"file_id": file, "file_unique_id": file, "duration": 2}}),
        )
    };
    let updates = vec![
        voice(1, "a.oga"),
        voice(2, "SILENCE.oga"),
        voice(3, "BROKEN.oga"),
    ];
    let (texts, _) = texts_of(updates, 3).await;

    assert!(texts[0].starts_with("\"купи молоко\"\n["), "{}", texts[0]);
    assert!(texts[1].contains("no speech was heard"), "{}", texts[1]);
    assert!(
        texts[2].contains("could not be transcribed"),
        "{}",
        texts[2]
    );
    assert_eq!(std::fs::read(saved_path(&texts[2])).unwrap(), b"BROKEN.oga");
}

#[tokio::test]
async fn stickers_and_places_are_described() {
    let sticker = |file: &str, moving: bool| json!({"file_id": file, "file_unique_id": "s", "is_animated": moving, "emoji": "👍"});
    let updates = vec![
        message(1, json!({"sticker": sticker("still.webp", false)})),
        message(2, json!({"sticker": sticker("moving.tgs", true)})),
        message(
            3,
            json!({
                "location": {"latitude": 44.5, "longitude": 20.25},
                "venue": {"title": "Кафе", "address": "Улица 1", "location": {"latitude": 44.5, "longitude": 20.25}},
            }),
        ),
    ];
    let (texts, calls) = texts_of(updates, 3).await;

    assert!(texts[0].contains("vision_analyze"), "{}", texts[0]);
    assert!(texts[1].contains("animated sticker 👍"), "{}", texts[1]);
    assert_eq!(bodies(&calls, "file"), ["still.webp"]);
    for part in ["Кафе, Улица 1", "latitude 44.5", "query=44.5,20.25"] {
        assert!(texts[2].contains(part), "{}", texts[2]);
    }
}

#[tokio::test]
async fn a_reply_shows_what_it_answers_and_a_command_stays_a_command() {
    let replied = |from: i64, extra: Value| {
        let mut replied = message(50, extra)["message"].clone();
        replied["from"]["id"] = json!(from);
        replied
    };
    let old = replied(6, json!({"text": "старый текст"}));
    let updates = vec![
        message(1, json!({"text": "да", "reply_to_message": old})),
        message(
            2,
            json!({"text": "нет", "reply_to_message": replied(777, json!({"text": "вопрос бота"}))}),
        ),
        message(
            3,
            json!({"text": "это", "reply_to_message": old, "quote": {"text": "старый", "position": 0}}),
        ),
        message(4, json!({"text": "/status", "reply_to_message": old})),
        message(
            5,
            json!({"text": "прочти", "reply_to_message": replied(6, json!({"document": {"file_id": "doc", "file_name": "a.txt"}}))}),
        ),
    ];
    let (texts, _) = texts_of(updates, 5).await;

    assert_eq!(texts[0], "[Replying to: \"старый текст\"]\nда");
    assert_eq!(
        texts[1],
        "[Replying to your previous message: \"вопрос бота\"]\nнет"
    );
    assert_eq!(texts[2], "[Replying to: \"старый\"]\nэто");
    assert_eq!(texts[3], "/status");
    assert_eq!(std::fs::read(saved_path(&texts[4])).unwrap(), b"doc");
    assert!(texts[4].ends_with("\nпрочти"), "{}", texts[4]);
}

#[tokio::test]
async fn a_text_that_telegram_cut_is_one_message_again() {
    let long = "я".repeat(4096);
    let mut of_other_user = message(3, json!({"text": "чужой"}));
    of_other_user["message"]["from"]["id"] = json!(6);
    let updates = vec![
        message(1, json!({"text": long})),
        of_other_user,
        message(4, json!({"text": "конец"})),
        message(5, json!({"text": "новый"})),
        message(6, json!({"text": long})),
        message(7, json!({"text": "/stop"})),
    ];
    let (mut texts, _) = texts_of(updates, 5).await;

    // The other user does not wait for the parts of this one.
    let other = texts.iter().position(|text| text == "чужой").unwrap();
    texts.remove(other);
    assert_eq!(
        texts,
        [
            format!("{long}\nконец"),
            "новый".into(),
            long,
            "/stop".into()
        ]
    );
}

#[tokio::test]
async fn an_album_is_one_message() {
    let photo = |id: i64, file: &str, extra: Value| {
        let mut update = in_group(id, extra);
        update["message"]["media_group_id"] = json!("album");
        update["message"]["photo"] =
            json!([{"file_id": file, "file_unique_id": file, "width": 9, "height": 9}]);
        update
    };
    let updates = vec![
        photo(1, "1.jpg", json!({"caption": "@my_bot сравни"})),
        photo(2, "2.jpg", json!({})),
        in_group(3, json!({"text": "не боту"})),
    ];
    let (api, calls) = spawn_bot_api(updates).await;
    let texts = texts_from(adapter_on(api).with_require_mention(true), 1).await;

    assert_eq!(texts[0].matches("saved at: ").count(), 2, "{}", texts[0]);
    assert!(texts[0].contains("\nсравни\n"), "{}", texts[0]);
    assert_eq!(bodies(&calls, "file"), ["1.jpg", "2.jpg"]);
}

/// Each part of an album that answers a message carries the reply: the quote comes once.
#[tokio::test]
async fn an_album_that_replies_quotes_once() {
    let photo = |id: i64, file: &str| {
        let replied = message(9, json!({"text": "старое"}))["message"].clone();
        let mut update = message(id, json!({"reply_to_message": replied}));
        update["message"]["media_group_id"] = json!("album");
        update["message"]["photo"] =
            json!([{"file_id": file, "file_unique_id": file, "width": 9, "height": 9}]);
        update
    };
    let (texts, _) = texts_of(vec![photo(1, "1.jpg"), photo(2, "2.jpg")], 1).await;

    assert_eq!(texts[0].matches("[Replying to").count(), 1, "{}", texts[0]);
}

#[tokio::test]
async fn a_corrected_message_is_read_and_an_unchanged_one_is_not() {
    let edited = |update_id: i64, id: i64, extra: Value| {
        let message = message(id, extra)["message"].clone();
        json!({"update_id": update_id, "edited_message": message})
    };
    let updates = vec![
        message(1, json!({"text": "первый"})),
        // Telegram sends an edit also when only the link preview or a reaction changed.
        edited(2, 1, json!({"text": "первый"})),
        edited(3, 1, json!({"text": "исправлено"})),
        edited(
            4,
            9,
            json!({"location": {"latitude": 1.0, "longitude": 2.0}}),
        ),
    ];
    let (texts, calls) = texts_of(updates, 2).await;

    assert_eq!(texts, ["первый", "исправлено"]);
    assert!(bodies(&calls, "getUpdates")[0].contains("\"edited_message\""));
}

#[tokio::test]
async fn the_address_of_a_hidden_link_is_visible() {
    // 😀 is two UTF-16 units and four bytes.
    let link = |offset: i64, length: i64, url: &str| json!({"type": "text_link", "offset": offset, "length": length, "url": url});
    let updates = vec![
        message(
            1,
            json!({
                "text": "😀 тут и там",
                "entities": [
                    link(3, 3, "https://a.example/"),
                    {"type": "bold", "offset": 0, "length": 2},
                    link(9, 3, "https://b.example/"),
                    link(400, 3, "https://outside.example/"),
                    link(-1, 3, "https://outside.example/"),
                ],
            }),
        ),
        message(
            2,
            json!({
                "document": {"file_id": "x"},
                "caption": "вот",
                "caption_entities": [link(0, 3, "https://c.example/")],
            }),
        ),
    ];
    let (texts, _) = texts_of(updates, 2).await;

    assert_eq!(
        texts[0],
        "😀 тут (https://a.example/) и там (https://b.example/)"
    );
    assert!(
        texts[1].ends_with("\nвот (https://c.example/)"),
        "{}",
        texts[1]
    );
}

fn group_talk() -> Vec<Value> {
    let of_bot = json!({"message_id": 50, "chat": {"id": -100, "type": "supergroup"}, "from": {"id": 777}, "text": "я бот"});
    let mut in_topic = in_group(
        7,
        json!({"text": "в теме", "message_thread_id": 50, "is_topic_message": true, "reply_to_message": of_bot}),
    );
    in_topic["message"]["chat"]["is_forum"] = json!(true);
    vec![
        in_group(1, json!({"text": "болтовня"})),
        in_group(2, json!({"text": "/stop@other_bot"})),
        in_group(3, json!({"text": "/status@My_Bot now"})),
        in_group(4, json!({"text": "@MY_BOT привет"})),
        in_group(5, json!({"text": "пиши на me@my_bot.org"})),
        in_group(6, json!({"text": "ответ", "reply_to_message": of_bot})),
        // The message that made the topic is no reply to the bot.
        in_topic,
        message(8, json!({"text": "в личке"})),
    ]
}

#[tokio::test]
async fn with_require_mention_the_bot_answers_only_when_it_is_meant() {
    let (api, _) = spawn_bot_api(group_talk()).await;
    let mut texts = texts_from(adapter_on(api).with_require_mention(true), 4).await;

    texts.sort();
    let mut wanted = [
        "/status now",
        "привет",
        "[Replying to your previous message: \"я бот\"]\nответ",
        "в личке",
    ];
    wanted.sort();
    assert_eq!(texts, wanted);
}

#[tokio::test]
async fn without_require_mention_only_a_command_for_another_bot_is_skipped() {
    let (api, calls) = spawn_bot_api(group_talk()).await;
    let texts = texts_from(adapter_on(api), 7).await;

    assert!(texts.contains(&"болтовня".to_string()), "{texts:?}");
    assert!(!texts.concat().contains("other_bot"), "{texts:?}");
    assert_eq!(bodies(&calls, "getMe").len(), 1);
}

/// Old files go away, new ones stay.
#[tokio::test]
async fn files_older_than_a_day_are_deleted() {
    let (api, _) = spawn_bot_api(Vec::new()).await;
    let adapter = adapter_on(api);
    let dir = HOME.path().join("cache/telegram");
    std::fs::create_dir_all(&dir).unwrap();
    let (old, new) = (dir.join("old.txt"), dir.join("new.txt"));
    for path in [&old, &new] {
        std::fs::write(path, "x").unwrap();
    }
    let two_days_ago = std::time::SystemTime::now() - Duration::from_secs(48 * 3600);
    let file = std::fs::File::options().write(true).open(&old).unwrap();
    file.set_modified(two_days_ago).unwrap();

    adapter.maintenance_prune().await;

    assert!(!old.exists());
    assert!(new.exists());
}

/// The text of the user goes to the model as it is, without a mark before it.
#[tokio::test]
async fn the_model_gets_the_text_without_marks() {
    LazyLock::force(&HOME);
    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("5");
    let sessions = Arc::new(SessionManager::new(Default::default()));
    let gateway = Arc::new(Gateway::new(sessions, dm, RuntimeConfig::default()));
    let (api, _) = spawn_bot_api(Vec::new()).await;
    gateway
        .register_adapter("telegram", Arc::new(adapter_on(api)))
        .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    gateway
        .set_message_handler(Arc::new(move |messages| {
            let last = messages.last().and_then(|m| m.content.clone());
            sink.lock().unwrap().push(last.unwrap_or_default());
            Box::pin(async { Ok("ok".to_string()) })
        }))
        .await;

    let text = "https://example.org/song.mp3";
    gateway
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

    assert_eq!(*seen.lock().unwrap(), [text]);
}
