use assert_cmd::Command;
use std::fs;

#[test]
fn e2e_cli_model_command_prints_current_model() {
    let mut cmd = Command::cargo_bin("hermes").expect("binary exists");
    cmd.arg("model");
    cmd.assert().success();
}

#[test]
fn e2e_cli_gateway_status_command_runs() {
    let mut cmd = Command::cargo_bin("hermes").expect("binary exists");
    cmd.args(["gateway", "status"]);
    cmd.assert().success();
}

#[test]
fn e2e_cli_setup_reads_the_masked_key_from_stdin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = Command::cargo_bin("hermes").expect("binary exists");
    cmd.env("HERMES_HOME", dir.path());
    cmd.env("HOME", dir.path());
    cmd.arg("setup");
    cmd.write_stdin("sk-secret-42\n1\ndefault\n");
    let output = cmd.output().expect("run setup");
    assert!(output.status.success(), "setup failed: {output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("sk-secret-42"),
        "the masked key must not be echoed: {stdout}"
    );
    let raw = fs::read_to_string(dir.path().join("config.yaml")).expect("read config");
    assert!(
        raw.contains("api_key: sk-secret-42"),
        "expected the key in yaml: {raw}"
    );
}

#[test]
fn e2e_cli_config_set_persists_model_to_yaml() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = Command::cargo_bin("hermes").expect("binary exists");
    cmd.env("HERMES_HOME", dir.path());
    cmd.args(["config", "set", "model", "openai:gpt-4o-mini"]);
    cmd.assert().success();
    let cfg = dir.path().join("config.yaml");
    assert!(cfg.exists(), "config.yaml should be created");
    let raw = fs::read_to_string(&cfg).expect("read config");
    assert!(
        raw.contains("gpt-4o-mini"),
        "expected model in yaml: {}",
        raw
    );
}

#[test]
fn e2e_cli_config_set_dotted_llm_and_get_masks_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path();
    let mut set = Command::cargo_bin("hermes").expect("binary exists");
    set.env("HERMES_HOME", home);
    set.args(["config", "set", "llm.openai.api_key", "sk-testkey123456"]);
    set.assert().success();

    let mut get = Command::cargo_bin("hermes").expect("binary exists");
    get.env("HERMES_HOME", home);
    get.args(["config", "get", "llm.openai.api_key"]);
    let out = get.assert().success().get_output().stdout.clone();
    let text = std::str::from_utf8(&out).expect("utf8");
    assert!(
        text.contains("***"),
        "expected masked api key, got: {text:?}"
    );
}

/// `hermes <flags>` in an empty home: exit code 1 and the message on stderr.
fn failing_start(args: &[&str]) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = Command::cargo_bin("hermes").expect("binary exists");
    cmd.env("HERMES_HOME", dir.path());
    cmd.env("HOME", dir.path());
    cmd.args(args);
    let output = cmd.output().expect("run hermes");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn e2e_cli_resume_without_a_saved_session_fails_with_code_1() {
    for args in [
        &["--resume"][..],
        &["--resume", "nope"],
        &["-c"],
        &["--continue"],
    ] {
        let stderr = failing_start(args);
        assert!(stderr.contains("No saved session"), "{args:?}: {stderr}");
    }
}

#[test]
fn e2e_cli_resume_flags_are_refused_for_other_commands() {
    let stderr = failing_start(&["--resume", "serve"]);
    assert!(stderr.contains("interactive chat"), "{stderr}");
}
