//! An external stdio MCP server: its tools must reach the tool registry and run.

use std::sync::Arc;
use std::time::Duration;

use hermes_mcp::{McpManager, McpServerConfig};
use hermes_tools::ToolRegistry;

const SERVER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/fake_mcp_server.sh"
);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_server_tool_reaches_the_registry_and_runs() {
    let registry = Arc::new(ToolRegistry::new());
    let mut manager = McpManager::new(registry.clone());
    let config = McpServerConfig::stdio("sh", vec![SERVER.to_string()]);

    tokio::time::timeout(Duration::from_secs(10), manager.connect("fake", config))
        .await
        .expect("the handshake with a line-delimited server must finish")
        .expect("connect");

    let names: Vec<String> = registry
        .get_definitions()
        .into_iter()
        .map(|schema| schema.name)
        .collect();
    assert!(
        names.contains(&"mcp__fake__echo".to_string()),
        "server tools must be registered for the model: {names:?}"
    );

    let result = registry.dispatch("mcp__fake__echo", serde_json::json!({"text": "hi"}));
    assert!(result.contains("echo: hi"), "{result}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_that_gets_no_answer_ends_with_a_timeout() {
    let registry = Arc::new(ToolRegistry::new());
    let mut manager = McpManager::new(registry.clone());
    let mut config = McpServerConfig::stdio("sh", vec![SERVER.to_string()]);
    config.timeout = Some(1);
    manager.connect("fake", config).await.expect("connect");

    let call = tokio::task::spawn_blocking(move || {
        registry.dispatch("mcp__fake__never", serde_json::json!({}))
    });
    let result = tokio::time::timeout(Duration::from_secs(10), call)
        .await
        .expect("the call must end by itself")
        .expect("dispatch");
    assert!(result.contains("error"), "{result}");
}
