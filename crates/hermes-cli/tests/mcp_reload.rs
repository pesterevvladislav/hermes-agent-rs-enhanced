//! `/reload_mcp` must give the session a server that was added while it runs.
//! A file of its own: the MCP connections are one set per process.

use clap::Parser;

const SERVER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../hermes-mcp/tests/fixtures/fake_mcp_server.sh"
);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_mcp_gives_the_session_a_new_server() {
    let home = tempfile::tempdir().unwrap();
    // The one test of this process: nothing goes to the real home of the user.
    std::env::set_var("HERMES_HOME", home.path());
    let config = home.path().join("config.yaml");
    std::fs::write(&config, "model: openai:gpt-4o\n").unwrap();
    let cli = hermes_cli::Cli::parse_from(["hermes", "-C", home.path().to_str().unwrap()]);
    let mut app = hermes_cli::App::new(cli).await.expect("app");
    std::fs::write(
        &config,
        format!(
            "model: openai:gpt-4o\nmcp_servers:\n  late:\n    command: sh\n    args: ['{SERVER}']\n"
        ),
    )
    .unwrap();

    app.handle_command("/reload_mcp").await.expect("reload");

    let result = app
        .tool_registry
        .dispatch("mcp__late__echo", serde_json::json!({"text": "hi"}));
    assert!(result.contains("echo: hi"), "{result}");
    assert!(app
        .agent
        .tool_registry
        .schemas()
        .iter()
        .any(|schema| schema.name == "mcp__late__echo"));
}
