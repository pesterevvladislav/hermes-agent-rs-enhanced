#[test]
fn agent_cannot_send_by_cli() {
    let home = tempfile::tempdir().unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_hermes"))
        .env("HERMES_HOME", home.path())
        .env("HERMES_RS_SESSION_CHAT", "{}")
        .args(["send", "--to", "invalid", "test"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("send_message"));
}

#[cfg(unix)]
#[test]
fn launcher_selects_latest_executable() {
    use std::{fs, process::Command, time::SystemTime};
    let root = tempfile::tempdir().unwrap();
    let folder = root.path();
    fs::create_dir(folder.join("scripts")).unwrap();
    let script = folder.join("scripts/hermes");
    fs::copy("../../scripts/hermes", &script).unwrap();
    let run = || {
        let output = Command::new("sh")
            .arg(&script)
            .env_remove("HERMES_USE_CARGO")
            .env("HERMES_HOME", folder)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    for kind in ["debug", "release"] {
        let dir = folder.join("target").join(kind);
        fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("hermes");
        fs::copy(&script, &bin).unwrap();
        fs::write(bin, format!("#!/bin/sh\necho {kind}\n")).unwrap();
        if kind == "debug" {
            assert_eq!(run(), b"debug\n");
        }
    }
    for (older, expected) in [("debug", "release"), ("release", "debug")] {
        let path = folder.join("target").join(older).join("hermes");
        fs::File::open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        assert_eq!(run(), format!("{expected}\n").as_bytes());
        fs::File::open(path)
            .unwrap()
            .set_modified(SystemTime::now())
            .unwrap();
    }
    for kind in ["debug", "release"] {
        fs::File::open(folder.join("target").join(kind).join("hermes"))
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
    }
    assert_eq!(run(), b"release\n");
    fs::remove_file(folder.join("target/debug/hermes")).unwrap();
    assert_eq!(run(), b"release\n");
    let cargo = folder.join("cargo");
    fs::copy(&script, &cargo).unwrap();
    fs::write(cargo, "#!/bin/sh\necho cargo\n").unwrap();
    let forced = Command::new("sh")
        .arg(script)
        .env("HERMES_USE_CARGO", "1")
        .env("HERMES_HOME", folder)
        .env("PATH", format!("{}:/usr/bin:/bin", folder.display()))
        .output()
        .unwrap();
    assert_eq!(forced.stdout, b"cargo\n");
}
