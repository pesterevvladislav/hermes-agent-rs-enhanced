//! What the owner sees when the mode `urgent_finalization` ends a turn: the text with the
//! absolute path of the plan file, and its copy in the Telegram topic of the chat.

use hermes_agent::urgent::Report;
use hermes_core::session_topic::SessionChat;
use hermes_core::AgentError;
use hermes_gateway::platforms::telegram::TelegramAdapter;
use hermes_tools::topic_store::{self, TopicStore};

use crate::i18n::active_text;

/// The line for the terminal, the topic and the answer of the bot.
pub(crate) fn report_text(report: &Report) -> String {
    match report {
        Report::Finished(path) => active_text("urgent.finished", &[&path.display().to_string()]),
        Report::Unfinished(path) => {
            active_text("urgent.unfinished", &[&path.display().to_string()])
        }
        Report::Reset => active_text("urgent.reset", &[]),
    }
}

/// Whether the work of the goal stops with this report.
pub(crate) fn pauses_goal(report: &Report) -> bool {
    matches!(report, Report::Finished(_) | Report::Unfinished(_))
}

/// Send `text` into the topic of `chat`. A chat without a topic gets nothing, and then no
/// bot token is needed. The call runs apart from the terminal loop; a failure is a line for
/// the screen and a warning in the log.
pub(crate) fn report_to_topic(
    config: std::sync::Arc<hermes_config::GatewayConfig>,
    chat: SessionChat,
    text: String,
    events: tokio::sync::mpsc::UnboundedSender<crate::Event>,
) {
    tokio::spawn(async move {
        if let Err(line) = send_report(&config, chat, &text).await {
            tracing::warn!("{line}");
            let _ = events.send(crate::Event::Message(line));
        }
    });
}

/// The work of [`report_to_topic`]. The error is the line `urgent.sendFailed`.
pub(crate) async fn send_report(
    config: &hermes_config::GatewayConfig,
    chat: SessionChat,
    text: &str,
) -> Result<(), String> {
    send_report_with(
        || crate::live_messaging::telegram_adapter_for_send(config),
        chat,
        text,
    )
    .await
}

/// Same as [`send_report`] with the adapter built by `adapter` once the topic is known.
async fn send_report_with(
    adapter: impl FnOnce() -> Result<TelegramAdapter, AgentError>,
    chat: SessionChat,
    text: &str,
) -> Result<(), String> {
    let home = chat.home.clone().unwrap_or_else(hermes_config::hermes_home);
    let session = chat.session.clone();
    let topic = tokio::task::spawn_blocking(move || {
        Ok::<_, AgentError>(TopicStore::open(&home)?.topics_of(&session)?.pop())
    })
    .await;
    // Only a store that answers "no topic" means that this chat has none. A failed store or a
    // failed task loses the report, so the user hears of it.
    let lost = |error: &dyn std::fmt::Display| {
        active_text("urgent.sendFailed", &["Telegram", &error.to_string()])
    };
    let topic = match topic {
        Ok(Ok(Some(topic))) => topic,
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(error)) => return Err(lost(&error)),
        Err(error) => return Err(lost(&error)),
    };
    let to = format!("telegram:{topic}");
    let failed = |error: &dyn std::fmt::Display| {
        active_text("urgent.sendFailed", &[&to, &error.to_string()])
    };
    let adapter = adapter().map_err(|e| failed(&e))?;
    let label = hermes_tools::agent_label::agent_label(&chat);
    let text = hermes_tools::agent_label::with_label(&label, text);
    let message_ids = crate::live_messaging::send_telegram_text(&adapter, &to, &text)
        .await
        .map_err(|e| failed(&e))?;
    let sent = topic_store::Sent {
        address: topic,
        author: label,
        message_ids,
        text,
    };
    let saved = tokio::task::spawn_blocking(move || topic_store::record(&chat, &sent)).await;
    if !matches!(saved, Ok(Ok(true))) {
        tracing::warn!("the urgent report is in the topic, its id is not saved");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn the_report_names_the_whole_path() {
        let path = PathBuf::from("/work/app/docs/plans/some-plan.md");
        for report in [
            Report::Finished(path.clone()),
            Report::Unfinished(path.clone()),
        ] {
            let text = report_text(&report);
            assert!(text.contains("/work/app/docs/plans/some-plan.md"), "{text}");
            assert!(pauses_goal(&report));
        }
        let reset = report_text(&Report::Reset);
        assert!(!reset.is_empty() && !reset.contains('{'), "{reset}");
        assert!(!pauses_goal(&Report::Reset));
    }

    fn adapter_on(server: &wiremock::MockServer) -> TelegramAdapter {
        use hermes_gateway::platforms::telegram::TelegramConfig;
        let fixture = ["123456", "fixture"].join(":");
        TelegramAdapter::new(TelegramConfig {
            token: fixture,
            webhook_url: None,
            polling: false,
            proxy: Default::default(),
            parse_markdown: false,
            parse_html: false,
            poll_timeout: 30,
            bot_username: None,
        })
        .expect("adapter")
        .with_api_base(server.uri())
    }

    #[tokio::test]
    async fn the_path_goes_to_the_topic_of_the_chat() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sendMessage"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"ok": true, "result": {"message_id": 77}})),
            )
            .mount(&server)
            .await;
        let home = tempfile::tempdir().unwrap();
        let store = TopicStore::open(home.path()).unwrap();
        store
            .claim("1234567890:42", "a", home.path(), Path::new("/work"))
            .unwrap();
        let chat = |session: &str| SessionChat {
            session: session.into(),
            home: Some(home.path().to_path_buf()),
            cwd: "/work".into(),
            telegram: false,
            note_key: None,
        };
        let text = report_text(&Report::Finished(PathBuf::from(
            "/work/app/docs/plans/p.md",
        )));

        // A chat with a topic gets the whole path.
        send_report_with(|| Ok(adapter_on(&server)), chat("a"), &text)
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["chat_id"], "1234567890");
        assert_eq!(body["message_thread_id"], 42);
        assert!(body["text"]
            .as_str()
            .unwrap()
            .contains("/work/app/docs/plans/p.md"));

        // A chat without a topic sends nothing, and asks for no adapter.
        send_report_with(|| panic!("no topic, no adapter"), chat("b"), &text)
            .await
            .unwrap();
        assert_eq!(server.received_requests().await.unwrap().len(), 1);

        // A failed send is the line `urgent.sendFailed` with the topic.
        let line = send_report_with(
            || Err(AgentError::Config("no bot".into())),
            chat("a"),
            &text,
        )
        .await
        .unwrap_err();
        assert!(
            line.contains("telegram:1234567890:42") && line.contains("no bot"),
            "{line}"
        );
    }

    /// A store that cannot be opened is not "this chat has no topic": the user hears of it.
    #[tokio::test]
    async fn a_broken_topic_store_is_told_to_the_user() {
        let folder = tempfile::tempdir().unwrap();
        // The home is a file, so the store cannot create its folder under it.
        let not_a_folder = folder.path().join("file");
        std::fs::write(&not_a_folder, "x").unwrap();
        let chat = SessionChat {
            session: "a".into(),
            home: Some(not_a_folder),
            cwd: "/work".into(),
            telegram: false,
            note_key: None,
        };
        let text = report_text(&Report::Reset);
        let line = send_report_with(|| panic!("no topic, no adapter"), chat, &text)
            .await
            .unwrap_err();
        assert!(line.contains("Telegram"), "{line}");
    }
}
