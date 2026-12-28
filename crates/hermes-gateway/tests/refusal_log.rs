//! A refused message leaves one `info!` line with platform and user id, never the text.
//! The only test of this binary: it installs the process-wide subscriber.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use hermes_config::PlatformConfig;
use hermes_gateway::gateway::{GatewayConfig, IncomingMessage};
use hermes_gateway::{DmManager, Gateway, SessionManager};

/// Collects every event as a `LEVEL field=value ...` line.
struct LogLines(Arc<Mutex<Vec<String>>>);

impl tracing::Subscriber for LogLines {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!("{}={:?} ", field.name(), value));
            }
        }
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        self.0
            .lock()
            .unwrap()
            .push(format!("{} {}", event.metadata().level(), fields.0));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn refused_message_logs_platform_and_user_id_but_not_the_text() {
    let lines = Arc::new(Mutex::new(Vec::new()));
    tracing::subscriber::set_global_default(LogLines(lines.clone())).unwrap();

    let platforms = HashMap::from([(
        "telegram".to_string(),
        PlatformConfig {
            enabled: true,
            allowed_users: vec!["1".to_string()],
            ..Default::default()
        },
    )]);
    let gateway = Gateway::new(
        Arc::new(SessionManager::new(Default::default())),
        DmManager::from_platforms(&platforms),
        GatewayConfig {
            restrict_groups: true,
            ..GatewayConfig::default()
        },
    );
    for is_dm in [true, false] {
        gateway
            .route_message(&IncomingMessage {
                platform: "telegram".into(),
                chat_id: "42".into(),
                user_id: "424242".into(),
                text: "secret words".into(),
                message_id: None,
                is_dm,
                reply_to_message_id: None,
            })
            .await
            .unwrap();
    }

    let lines = lines.lock().unwrap();
    let refused: Vec<_> = lines
        .iter()
        .filter(|l| l.starts_with("INFO") && l.contains("refused"))
        .collect();
    assert_eq!(refused.len(), 2, "one info line per refusal: {lines:?}");
    for line in refused {
        assert!(
            line.contains("platform=telegram") && line.contains("user_id=424242"),
            "{line}"
        );
        assert!(!line.contains("secret"), "{line}");
    }
}
