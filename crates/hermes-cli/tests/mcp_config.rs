//! A server of `mcp_servers:` in config.yaml must reach the model of the session.

mod common;

use std::io::Write as _;

use clap::Parser;

const SERVER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../hermes-mcp/tests/fixtures/fake_mcp_server.sh"
);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configured_mcp_server_reaches_the_session_tools() {
    let home = tempfile::tempdir().unwrap();
    // The one test of this process: nothing goes to the real home of the user.
    std::env::set_var("HERMES_HOME", home.path());
    let (url, requests) = common::fake_model("done");
    common::write_home(home.path(), &url);
    let mut config = std::fs::OpenOptions::new()
        .append(true)
        .open(home.path().join("config.yaml"))
        .unwrap();
    write!(
        config,
        "mcp_servers:\n  fake:\n    command: sh\n    args: ['{SERVER}']\n    env:\n      FAKE_MCP_SUFFIX: 42\n"
    )
    .unwrap();
    let cli = hermes_cli::Cli::parse_from(["hermes", "-C", home.path().to_str().unwrap()]);

    let mut app = hermes_cli::App::new(cli).await.expect("app");
    // The start does not wait for the server: the first turn does.
    app.handle_input("hello").await.expect("turn");

    let requests = requests.lock().unwrap();
    assert!(
        requests.iter().any(|r| r.contains("mcp__fake__echo")),
        "the model did not get the tool: {requests:?}"
    );
    let result = app
        .tool_registry
        .dispatch("mcp__fake__echo", serde_json::json!({"text": "hi"}));
    assert!(result.contains("echo: hi 42"), "{result}");
}
