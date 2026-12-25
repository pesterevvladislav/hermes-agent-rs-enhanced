//! One proxy for every outgoing connection.
//!
//! Every `reqwest` client reads the proxy variables of the process, so the proxy
//! of the configuration is handed over through them. A WebSocket is opened as an
//! upgraded `reqwest` request and follows the same rules.

use hermes_config::ProxyConfig;
use reqwest::header::{
    CONNECTION, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use tokio_tungstenite::tungstenite::handshake::{client::generate_key, derive_accept_key};
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::WebSocketStream;

/// Hands the proxy of the configuration to every HTTP client of the process.
/// Call it at startup. Local servers stay direct unless `NO_PROXY` says otherwise.
pub fn export_proxy_env(proxy: &ProxyConfig) {
    let Some(url) = [&proxy.http_proxy, &proxy.socks_proxy]
        .into_iter()
        .flatten()
        .map(|url| url.trim())
        .find(|url| !url.is_empty())
    else {
        return;
    };
    for var in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        std::env::set_var(var, url);
    }
    if std::env::var_os("NO_PROXY").is_none() && std::env::var_os("no_proxy").is_none() {
        std::env::set_var("NO_PROXY", "localhost,127.0.0.1,::1");
    }
}

/// One value of `<hermes_home>/config.yaml`, under the names of the reference.
pub fn config_value(section: &str, key: &str) -> Option<serde_yaml::Value> {
    let path = hermes_config::hermes_home().join("config.yaml");
    let yaml: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    yaml.get(section)?.get(key).cloned()
}

/// A switch of the config.
pub fn config_flag(section: &str, key: &str) -> Option<bool> {
    config_value(section, key)?.as_bool()
}

fn is_loopback(url: &str) -> bool {
    match url::Url::parse(url).ok().as_ref().and_then(url::Url::host) {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Opens a `ws://` or `wss://` connection through the proxy, if one is set.
/// A loopback address (a local browser) is always reached directly.
pub async fn connect_websocket(url: &str) -> Result<WebSocketStream<reqwest::Upgraded>, String> {
    let http_url = url.replacen("ws", "http", 1);
    let key = generate_key();
    let mut builder = reqwest::Client::builder().http1_only();
    if is_loopback(url) {
        builder = builder.no_proxy();
    }
    let response = builder
        .build()
        .map_err(|e| e.to_string())?
        .get(http_url)
        .header(CONNECTION, "Upgrade")
        .header(UPGRADE, "websocket")
        .header(SEC_WEBSOCKET_VERSION, "13")
        .header(SEC_WEBSOCKET_KEY, &key)
        .send()
        .await
        .map_err(|e| format!("{:?}", e.without_url()))?;
    let accept = response.headers().get(SEC_WEBSOCKET_ACCEPT);
    if response.status() != reqwest::StatusCode::SWITCHING_PROTOCOLS
        || accept.map(|v| v.as_bytes()) != Some(derive_accept_key(key.as_bytes()).as_bytes())
    {
        return Err(format!(
            "the server refused the WebSocket upgrade: {}",
            response.status()
        ));
    }
    let io = response.upgrade().await.map_err(|e| e.to_string())?;
    Ok(WebSocketStream::from_raw_socket(io, Role::Client, None).await)
}
