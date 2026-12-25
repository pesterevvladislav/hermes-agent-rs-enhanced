//! The servers of the config: connected once per process, offered to every tool registry.
//!
//! They come from `mcp_servers:` in config.yaml and from `<home>/mcp_servers.json`
//! (written by `hermes mcp add`). The entry of config.yaml wins for the same name.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::Mutex;
use tracing::warn;

use hermes_config::{GatewayConfig, McpServerEntry};
use hermes_tools::ToolRegistry;

use crate::{McpManager, McpServerConfig};

/// What `/mcp` and `/reload-mcp` show.
#[derive(Debug, Clone, Default)]
pub struct McpReport {
    /// Server name and the names the model sees for its tools.
    pub connected: Vec<(String, Vec<String>)>,
    /// Server name and why it gave no tools.
    pub failed: Vec<(String, String)>,
}

struct Connected {
    manager: McpManager,
    failed: Vec<(String, String)>,
}

// One set of connections per process, and a server that failed or died stays so
// until `/reload-mcp`; add a reconnect task if servers drop often.
static SERVERS: Mutex<Option<Connected>> = Mutex::const_new(None);
static RELOAD: AtomicBool = AtomicBool::new(false);

/// `/reload-mcp`: the next [`register_configured_tools`] reads the config again and
/// opens new connections.
pub fn reload_configured_tools() {
    RELOAD.store(true, Ordering::SeqCst);
}

/// Connect the configured servers, if not done yet, and put their tools into `registry`.
pub async fn register_configured_tools(
    config: &GatewayConfig,
    registry: &ToolRegistry,
) -> McpReport {
    let mut servers = SERVERS.lock().await;
    let reload = RELOAD.swap(false, Ordering::SeqCst);
    if reload || servers.is_none() {
        if let Some(mut old) = servers.take() {
            for name in old.manager.tool_names().into_iter().flat_map(|(_, n)| n) {
                registry.deregister(&name);
            }
            if let Err(error) = old.manager.disconnect_all().await {
                warn!("MCP disconnect: {error}");
            }
        }
        let from_disk = reload
            .then(|| hermes_config::load_config(config.home_dir.as_deref()))
            .and_then(|loaded| {
                loaded
                    .inspect_err(|error| warn!("MCP reload keeps the old config: {error}"))
                    .ok()
            });
        *servers = Some(connect(from_disk.as_ref().unwrap_or(config)).await);
    }
    let Some(connected) = servers.as_ref() else {
        return McpReport::default();
    };
    connected.manager.register_into(registry);
    McpReport {
        connected: connected.manager.tool_names(),
        failed: connected.failed.clone(),
    }
}

async fn connect(config: &GatewayConfig) -> Connected {
    let (wanted, mut failed) = configured_servers(config);
    // The manager keeps its own registry; callers get the tools through `register_into`.
    let mut manager = McpManager::new(Arc::new(ToolRegistry::new()));
    let errors = manager.connect_all(wanted).await;
    failed.extend(errors.into_iter().map(|(name, e)| (name, e.to_string())));
    for (name, error) in &failed {
        warn!("MCP server '{name}' gives no tools: {error}");
    }
    for (name, tools) in manager.tool_names() {
        tracing::info!("MCP server '{name}' gives {} tools", tools.len());
    }
    Connected { manager, failed }
}

/// Servers to start (name, settings) and rejected entries (name, reason).
pub type ConfiguredServers = (Vec<(String, McpServerConfig)>, Vec<(String, String)>);

/// The enabled servers of the config, and the entries that cannot be used.
pub fn configured_servers(config: &GatewayConfig) -> ConfiguredServers {
    let mut entries: BTreeMap<String, McpServerEntry> = config
        .home_dir
        .as_deref()
        .map(|home| added_servers(Path::new(home)))
        .unwrap_or_default();
    for entry in &config.mcp_servers {
        entries.insert(entry.name.clone(), entry.clone());
    }
    let mut servers = Vec::new();
    let mut invalid = Vec::new();
    for (name, entry) in entries {
        if entry.enabled == Some(false) {
            continue;
        }
        match server_config(&entry) {
            Ok(server) => servers.push((name, server)),
            Err(error) => invalid.push((name, error)),
        }
    }
    (servers, invalid)
}

/// The servers of `<home>/mcp_servers.json`.
fn added_servers(home: &Path) -> BTreeMap<String, McpServerEntry> {
    let path = home.join("mcp_servers.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    match serde_json::from_str(&text) {
        Ok(servers) => servers,
        Err(error) => {
            warn!("{} is not valid: {error}", path.display());
            BTreeMap::new()
        }
    }
}

fn server_config(entry: &McpServerEntry) -> Result<McpServerConfig, String> {
    let mut command = entry.command.as_deref().map(expand);
    let mut args: Vec<String> = entry.args.iter().map(|arg| expand(arg)).collect();
    let mut url = entry.url.as_deref().map(expand);
    // `hermes mcp add` stored a command line in `url`.
    if command.is_none() {
        if let Some(line) = url.take_if(|url| !url.starts_with("http") && !url.contains("${")) {
            let mut words = line.split_whitespace().map(str::to_string);
            command = words.next();
            args = words.chain(args).collect();
        }
    }
    let mut server = match (command, url) {
        (Some(command), _) if !command.is_empty() => McpServerConfig::stdio(command, args),
        (_, Some(url)) if !url.is_empty() => McpServerConfig::http(url),
        _ => return Err("neither `command` nor `url` is set".to_string()),
    };
    server.env = entry
        .env
        .iter()
        .map(|(key, value)| (key.clone(), expand(value)))
        .collect();
    server.headers = entry
        .headers
        .iter()
        .map(|(key, value)| (key.clone(), expand(value)))
        .collect();
    let mut remote = server.url.iter().chain(server.headers.values());
    if let Some(value) = remote.find(|value| value.contains("${")) {
        let name = value.split("${").nth(1).and_then(|v| v.split('}').next());
        return Err(format!(
            "${{{}}} in url/headers is not set; add it to the .env file of the profile",
            name.unwrap_or_default()
        ));
    }
    server.timeout = entry.timeout.map(|seconds| seconds.ceil() as u64);
    server.connect_timeout = entry.connect_timeout.map(|seconds| seconds.ceil() as u64);
    server.include = entry.tools.include.clone();
    server.exclude = entry.tools.exclude.clone();
    Ok(server)
}

/// Replace `${VAR}` and `${env:VAR}`. A variable that is not set stays as written.
fn expand(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let Some(len) = rest[start..].find('}') else {
            break;
        };
        let name = &rest[start + 2..start + len];
        let name = name.strip_prefix("env:").unwrap_or(name);
        out.push_str(&rest[..start]);
        match std::env::var(name) {
            Ok(value) => out.push_str(&value),
            Err(_) => out.push_str(&rest[start..=start + len]),
        }
        rest = &rest[start + len + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(json: serde_json::Value) -> McpServerEntry {
        serde_json::from_value(json).expect("entry")
    }

    #[test]
    fn placeholders_and_old_command_lines() {
        let server = server_config(&entry(serde_json::json!({"url": "npx -y server"})))
            .expect("a command line stored as url");
        assert_eq!(server.command.as_deref(), Some("npx"));
        assert_eq!(server.args, ["-y", "server"]);

        let error = server_config(&entry(serde_json::json!({
            "url": "http://localhost/mcp",
            "headers": {"Authorization": "Bearer ${HERMES_TEST_NOT_SET_B}"},
        })))
        .expect_err("an unset variable must not be sent");
        assert!(error.contains("${HERMES_TEST_NOT_SET_B}"), "{error}");
    }
}
