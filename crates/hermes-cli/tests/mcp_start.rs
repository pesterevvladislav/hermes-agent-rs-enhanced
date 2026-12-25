//! A slow MCP server must not hold the start of the CLI, and its tools must reach
//! the model later. A file of its own: the MCP connections are one set per process.

mod common;

use std::io::Write as _;
use std::time::{Duration, Instant};

use clap::Parser;

const SERVER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../hermes-mcp/tests/fixtures/fake_mcp_server.sh"
);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_mcp_server_does_not_hold_the_start() {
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
        "mcp_servers:\n  slow:\n    command: sh\n    args: ['-c', 'sleep 4; exec sh {SERVER}']\n"
    )
    .unwrap();
    let cli = hermes_cli::Cli::parse_from(["hermes", "-C", home.path().to_str().unwrap()]);

    let start = Instant::now();
    let mut app = hermes_cli::App::new(cli).await.expect("app");
    let waited = start.elapsed();
    assert!(
        waited < Duration::from_secs(1),
        "the start waited {waited:?}"
    );

    // A turn right after the start waits for the servers, but only 1.5 s.
    app.handle_input("hello").await.expect("turn");
    let first = start.elapsed();
    assert!(
        first >= Duration::from_millis(1500) && first < Duration::from_millis(3500),
        "the first turn waited {first:?}"
    );

    tokio::time::sleep(Duration::from_secs(4)).await;
    app.handle_input("again").await.expect("turn");

    let requests = requests.lock().unwrap();
    assert!(
        requests.iter().any(|r| r.contains("mcp__slow__echo")),
        "the model did not get the tool: {requests:?}"
    );
}
