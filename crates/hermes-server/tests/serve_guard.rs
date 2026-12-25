//! What the API server refuses without `HERMES_HTTP_API_KEY`: a network bind,
//! a foreign browser origin and an unconfirmed dangerous command.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

async fn state(home: &tempfile::TempDir) -> hermes_server::HttpServerState {
    let home = home.path().to_path_buf();
    hermes_server::HttpServerState::build_with_hermes_home(Default::default(), home)
        .await
        .unwrap()
}

#[tokio::test]
async fn network_bind_without_a_key_is_refused() {
    let addr = "0.0.0.0:0".parse().unwrap();
    let home = tempfile::tempdir().unwrap();
    let started = tokio::time::timeout(
        Duration::from_secs(2),
        hermes_server::run_server_with_state(addr, state(&home).await),
    )
    .await;
    assert!(
        matches!(&started, Ok(Err(e)) if e.to_string().contains("HERMES_HTTP_API_KEY")),
        "the server must not listen on 0.0.0.0 without a key: {started:?}"
    );
}

#[tokio::test]
async fn foreign_browser_origin_and_host_are_rejected() {
    let home = tempfile::tempdir().unwrap();
    let app = hermes_server::router(state(&home).await);
    let status = |name: &'static str, value: &'static str| {
        let request = Request::builder()
            .uri("/v1/sessions")
            .header(name, value)
            .body(Body::empty())
            .unwrap();
        let app = app.clone();
        async move { app.oneshot(request).await.unwrap().status() }
    };
    let foreign = status("origin", "http://evil.example").await;
    assert_eq!(foreign, StatusCode::FORBIDDEN, "foreign origin");
    // DNS rebinding: a same-origin GET carries no Origin, only the foreign Host.
    let rebound = status("host", "evil.example:3000").await;
    assert_eq!(rebound, StatusCode::FORBIDDEN, "foreign host");
    for (name, value) in [
        ("origin", "http://localhost:5173"),
        ("origin", "http://127.0.0.1:3000"),
        ("origin", "http://[::1]:3000"),
        ("host", "localhost:3000"),
        ("host", "[::1]:3000"),
    ] {
        assert_eq!(status(name, value).await, StatusCode::OK, "{name}: {value}");
    }
}

#[tokio::test]
async fn served_agent_does_not_approve_dangerous_commands_itself() {
    let addr = "127.0.0.1:0".parse().unwrap();
    let home = tempfile::tempdir().unwrap();
    let _ = tokio::time::timeout(
        Duration::from_millis(500),
        hermes_server::run_server_with_state(addr, state(&home).await),
    )
    .await;
    // The manager has its own temp home: a rule of "Always allow" in the Hermes
    // home of the user (`approval_allow.yaml`) must not decide what this test sees.
    let rules = tempfile::tempdir().unwrap();
    let answer = hermes_tools::approval::ApprovalManager::with_home(rules.path())
        .approve("sudo true", "runs with elevated privileges (sudo)")
        .await;
    assert!(
        matches!(&answer, Err(text) if text.contains("NOT run")),
        "a server has nobody to ask, so the command must not run: {answer:?}"
    );
}
