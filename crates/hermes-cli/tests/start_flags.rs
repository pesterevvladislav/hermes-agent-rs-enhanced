//! The binary without a screen: the start flags (`-p`, `--provider`, `-t`, `-s`,
//! `-z`, `-w`) and `acp start`.

mod common;

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output};

use common::{fake_model, write_home};

fn hermes(home: &Path, cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hermes"))
        .args(args)
        .env("HERMES_HOME", home)
        .current_dir(cwd)
        .output()
        .unwrap()
}

#[test]
fn one_shot_prints_the_answer_alone_with_the_profile_skill_and_toolsets() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let (root_url, root_requests) = fake_model("ROOT-ANSWER");
    let (url, requests) = fake_model("PROFILE-ANSWER");
    write_home(&home, &root_url);
    let profile = home.join("profiles/work");
    write_home(&profile, &url);
    let skill = profile.join("skills/house-style");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: house-style\ndescription: d\n---\nSKILL-TEXT-93\n",
    )
    .unwrap();

    let out = hermes(
        &home,
        dir.path(),
        &["-p", "work", "-s", "house-style", "-t", "web", "-z", "hi"],
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "PROFILE-ANSWER\n");
    let sent = requests.lock().unwrap().join("\n");
    assert!(sent.contains("SKILL-TEXT-93"), "the skill is in the prompt");
    assert!(sent.contains("\"web_search\""), "the web tools are offered");
    assert!(!sent.contains("\"write_file\""), "other tools are not");
    assert!(root_requests.lock().unwrap().is_empty());

    let unknown = hermes(&home, dir.path(), &["-p", "absent", "-z", "hi"]);
    assert!(!unknown.status.success());
    let stderr = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        stderr.contains("profile 'absent' does not exist"),
        "{stderr}"
    );
}

#[test]
fn an_acp_session_prompt_returns_the_answer_of_the_agent() {
    use std::io::BufRead as _;

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let (url, requests) = fake_model("ACP-ANSWER");
    write_home(&home, &url);
    let mut child = Command::new(env!("CARGO_BIN_EXE_hermes"))
        .args(["acp", "start"])
        .env("HERMES_HOME", &home)
        .current_dir(dir.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    // Every line of stdout is JSON: the banner must not land there.
    let mut read_until = |id: u64| {
        let mut before = String::new();
        loop {
            let line = lines.next().expect("the server closed").unwrap();
            let message: serde_json::Value = serde_json::from_str(&line).expect(&line);
            if message["id"] == id {
                return (message, before);
            }
            before.push_str(&line);
        }
    };
    let mut send = |id: u64, method: &str, params: serde_json::Value| {
        let request = serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(stdin, "{request}").unwrap();
    };

    send(1, "session/new", serde_json::json!({"cwd": dir.path()}));
    let session = read_until(1).0["result"]["sessionId"].clone();
    send(
        2,
        "session/prompt",
        serde_json::json!({"sessionId": session, "prompt": [{"type":"text","text":"PROMPT-93"}]}),
    );
    let (reply, updates) = read_until(2);

    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    assert!(updates.contains("ACP-ANSWER"), "{updates}");
    assert!(requests.lock().unwrap().join("\n").contains("PROMPT-93"));
}

#[test]
fn worktree_runs_in_a_new_tree_and_removes_it_when_nothing_changed() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let (url, _requests) = fake_model("DONE");
    write_home(&home, &url);
    // A hook writes down the folder that the run works in.
    let folder = dir.path().join("folder.txt");
    let config = std::fs::read_to_string(home.join("config.yaml")).unwrap();
    std::fs::write(
        home.join("config.yaml"),
        format!(
            "{config}hooks:\n  on_user_message:\n    - command: \"sh -c 'pwd > {}'\"\n",
            folder.display()
        ),
    )
    .unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "start"]);

    let out = hermes(&home, &repo, &["-w", "-z", "hi"]);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let folder = std::fs::read_to_string(folder).unwrap();
    assert!(folder.contains("/repo/.worktrees/hermes-"), "{folder}");
    assert_eq!(git(&["worktree", "list"]).lines().count(), 1, "{stderr}");
    assert_eq!(git(&["branch", "--list", "hermes/*"]), "");
    assert_eq!(git(&["status", "--porcelain"]), "");
}
