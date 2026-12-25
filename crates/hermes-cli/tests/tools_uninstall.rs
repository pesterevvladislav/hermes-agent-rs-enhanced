//! `hermes tools` keeps the choice in config.yaml, and `uninstall --yes` keeps a copy.

use std::path::Path;
use std::process::Command;

fn hermes(home: &Path, args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_hermes"))
        .args(args)
        .env("HERMES_HOME", home)
        .env("HOME", home)
        .output()
        .expect("run hermes");
    let text = [output.stdout, output.stderr].concat();
    (
        output.status.success(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

/// The `on`/`off` mark of one tool in `hermes tools list`.
fn mark(home: &Path, tool: &str) -> String {
    let (ok, list) = hermes(home, &["tools", "list"]);
    assert!(ok, "{list}");
    let row = list
        .lines()
        .find(|line| line.split_whitespace().last() == Some(tool))
        .unwrap_or_else(|| panic!("no row of {tool}: {list}"));
    row.split_whitespace().next().unwrap().to_owned()
}

#[test]
fn a_disabled_tool_stays_disabled() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(mark(home.path(), "terminal"), "on");

    let (ok, said) = hermes(home.path(), &["tools", "disable", "terminal"]);
    assert!(ok, "{said}");
    assert_eq!(mark(home.path(), "terminal"), "off");

    let (ok, said) = hermes(home.path(), &["tools", "enable", "terminal"]);
    assert!(ok, "{said}");
    assert_eq!(mark(home.path(), "terminal"), "on");

    let (ok, said) = hermes(home.path(), &["tools", "disable", "no-such-tool"]);
    assert!(!ok && said.contains("unknown tool or toolset"), "{said}");
}

#[test]
fn uninstall_keeps_a_copy_of_the_chats() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::write(home.join("sessions/chat.json"), "{}").unwrap();

    let (ok, said) = hermes(&home, &["uninstall", "--yes"]);

    assert!(ok, "{said}");
    assert!(!home.exists(), "{said}");
    let copy = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().ends_with(".tar.gz"))
        .unwrap_or_else(|| panic!("no copy beside the home: {said}"));
    let list = Command::new("tar").arg("-tzf").arg(&copy).output().unwrap();
    let list = String::from_utf8_lossy(&list.stdout);
    assert!(list.contains("hermes/sessions/chat.json"), "{list}");
}
