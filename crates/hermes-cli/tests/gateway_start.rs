//! What `hermes gateway` starts. A process of its own: the approval backend it
//! installs is global.

use std::sync::Arc;

use hermes_cli::gateway_runtime::start_messaging;
use hermes_config::{GatewayConfig, PlatformConfig};

/// A started bot reads and writes its sessions: it gets a home folder of its own.
fn api_server(token: Option<&str>) -> GatewayConfig {
    static HOME: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
    let mut platform = PlatformConfig {
        enabled: true,
        ..PlatformConfig::default()
    };
    platform.extra.insert("port".into(), 0.into());
    if let Some(token) = token {
        platform.extra.insert("auth_token".into(), token.into());
    }
    let mut config = GatewayConfig {
        home_dir: Some(home.path().display().to_string()),
        ..GatewayConfig::default()
    };
    config.platforms.insert("api_server".into(), platform);
    config
}

#[tokio::test]
async fn the_api_server_starts_with_the_bot() {
    let messaging = start_messaging(Arc::new(api_server(Some("k3y"))))
        .await
        .unwrap();
    let adapter = messaging.gateway.get_adapter("api_server").await.unwrap();
    assert!(adapter.is_running(), "errors: {:?}", messaging.errors);
}

#[tokio::test]
async fn an_api_server_without_a_token_is_reported() {
    let messaging = start_messaging(Arc::new(api_server(None))).await.unwrap();
    assert!(
        messaging
            .errors
            .iter()
            .any(|(platform, error)| platform == "api_server" && error.contains("auth_token")),
        "errors: {:?}",
        messaging.errors
    );
    assert!(!messaging.registered.contains(&"api_server".to_string()));
}
