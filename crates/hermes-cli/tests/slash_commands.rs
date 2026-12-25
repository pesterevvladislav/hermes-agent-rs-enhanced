//! Command files and the slash commands that send a prompt or name a session.
//! One test: `HERMES_HOME` is one value per process, and without it the sessions
//! go to the real home of the user.

mod common;

use clap::Parser;
use common::{fake_model, write_home};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_file_init_queue_title_and_clear() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    let (url, requests) = fake_model("done");
    write_home(home.path(), &url);
    std::fs::create_dir(home.path().join("commands")).unwrap();
    std::fs::write(
        home.path().join("commands/x.md"),
        "COMMAND-TEXT for $ARGUMENTS only",
    )
    .unwrap();
    let cli = hermes_cli::Cli::parse_from(["hermes", "-C", home.path().to_str().unwrap()]);
    let mut app = hermes_cli::App::new(cli).await.expect("app");
    let request = |index: usize| requests.lock().unwrap()[index].clone();

    app.handle_input("/x the-parser").await.expect("/x");
    assert!(
        request(0).contains("COMMAND-TEXT for the-parser only"),
        "{}",
        request(0)
    );

    app.handle_input("/title Parser work")
        .await
        .expect("/title");
    let file = home
        .path()
        .join("sessions")
        .join(format!("{}.json", app.session_id));
    let saved = std::fs::read_to_string(&file).expect("saved session");
    assert!(saved.contains("Parser work"), "{saved}");

    let before = app.session_id.clone();
    app.handle_input("/clear").await.expect("/clear");
    assert!(app.messages.is_empty(), "{:?}", app.messages);
    assert_ne!(app.session_id, before);

    app.handle_input("/init short please").await.expect("/init");
    assert!(request(1).contains("[/init]") && request(1).contains("short please"));
    app.handle_input("/queue say QUEUED-PROMPT")
        .await
        .expect("/queue");
    assert!(request(2).contains("say QUEUED-PROMPT"), "{}", request(2));

    // Commands that only print: they run, and none of them asks the model.
    for command in [
        "/context", "/history", "/mcp", "/memory", "/copy 99", "/help",
    ] {
        app.handle_input(command).await.expect(command);
    }
    assert_eq!(requests.lock().unwrap().len(), 3);
}
