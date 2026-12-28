//! Building blocks of `/restart`: the start state, the arguments of the new process and the state
//! that crosses the `exec`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use hermes_tools::tools::process_registry::KeptCommand;
use serde::{Deserialize, Serialize};

use crate::cli::Cli;

/// The environment and the folder of the process as it started.
pub struct Start {
    pub env: Vec<(OsString, OsString)>,
    pub dir: PathBuf,
}

static START: OnceLock<Start> = OnceLock::new();

/// Remember the start state. A second call changes nothing.
pub fn remember_start() {
    let Ok(dir) = std::env::current_dir() else {
        return;
    };
    let _ = START.set(Start {
        env: std::env::vars_os().collect(),
        dir,
    });
}

pub fn start() -> Option<&'static Start> {
    START.get()
}

/// The arguments of the new process: the flags of this one plus the open chat and model.
pub fn args(cli: &Cli, start_dir: &Path, chat: &str, model: &str) -> Vec<OsString> {
    // No `..`: a new field of `Cli` must be decided here.
    let Cli {
        command: _,
        tui,
        native,
        fullscreen,
        verbose,
        config_dir,
        model: _,
        personality,
        profile,
        provider_override,
        toolsets,
        skills,
        oneshot: _,
        worktree: _,
        resume: _,
        continue_session: _,
    } = cli;
    let mut out: Vec<OsString> = Vec::new();
    for (on, flag) in [
        (tui, "--tui"),
        (native, "--native"),
        (fullscreen, "--fullscreen"),
        (verbose, "-v"),
    ] {
        if *on {
            out.push(flag.into());
        }
    }
    if let Some(dir) = config_dir {
        out.push("-C".into());
        out.push(start_dir.join(dir).into_os_string());
    }
    for (value, flag) in [
        (personality, "--personality"),
        (profile, "-p"),
        (provider_override, "--provider"),
        (toolsets, "-t"),
    ] {
        if let Some(value) = value {
            out.push(flag.into());
            out.push(value.into());
        }
    }
    if !skills.is_empty() {
        out.push("-s".into());
        out.push(skills.join(",").into());
    }
    out.push(format!("--resume={chat}").into());
    if !model.is_empty() {
        out.push("-m".into());
        out.push(model.into());
    }
    out
}

/// A chat id from a file is untrusted: only a plain file name passes.
fn chat_file(home: &Path, chat: &str) -> Option<PathBuf> {
    let bad = chat.is_empty() || chat.contains(['/', '\\', '\0']) || chat.contains("..");
    (!bad).then(|| home.join("restart").join(format!("{chat}.json")))
}

#[derive(Serialize, Deserialize, Default, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct Saved {
    pub children: Vec<String>,
    pub turn_cut: bool,
    pub goal_active: bool,
    pub queue: Vec<String>,
    pub commands: Vec<KeptCommand>,
    pub stopped: Vec<String>,
    pub writes: Vec<(PathBuf, bool)>,
}

pub fn save(home: &Path, chat: &str, saved: &Saved) -> std::io::Result<()> {
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad chat id");
    let path = chat_file(home, chat).ok_or_else(invalid)?;
    let text = serde_json::to_vec(saved).map_err(std::io::Error::other)?;
    hermes_core::private_file::write_private(&path, &text)
}

pub fn take(home: &Path, chat: &str) -> Option<Saved> {
    let path = chat_file(home, chat)?;
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let text = std::fs::read(&path).ok();
    if let Err(e) = std::fs::remove_file(&path) {
        tracing::warn!("restart state not removed: {e}");
    }
    serde_json::from_slice(&text?).ok()
}

/// `(lines that go back into the queue, lines that are only shown)`.
pub fn split_queue(queue: Vec<String>) -> (Vec<String>, Vec<String>) {
    queue
        .into_iter()
        .partition(|line| !line.trim_start().starts_with(['/', '!']))
}

/// The text for the agent after the restart.
pub fn note(saved: &Saved) -> String {
    let mut text = String::from("hermes-rs was restarted. Go on with the work.");
    if !saved.children.is_empty() {
        text.push_str(&format!(
            "\nSub-agents that run on: {}.",
            saved.children.join(", ")
        ));
    }
    for cmd in &saved.commands {
        text.push_str(&format!(
            "\nBackground command {} (pid {}) runs on: {}. Its output is in {}.",
            cmd.name,
            cmd.pid,
            cmd.command,
            cmd.log.display()
        ));
    }
    if !saved.stopped.is_empty() {
        text.push_str(&format!(
            "\nStopped processes: {}.",
            saved.stopped.join(", ")
        ));
    }
    if saved.turn_cut {
        text.push_str(
            "\nA model request or a tool call was cut by the restart: check its result before you repeat it.",
        );
    }
    text
}

/// What the new process does with the saved state, apart from the children and pids.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// Texts that go to the back of the input queue, not typed.
    pub queue: Vec<String>,
    /// The note that goes to the front of the queue, not typed: a turn starts.
    pub front: Option<String>,
    /// Lines that are only shown in the chat.
    pub shown: Vec<String>,
}

/// Apply the saved state to the app: wake the goal, take back the written files, and keep
/// the state for the TUI loop, which asks [`plan`] what to do. The file is untrusted.
pub fn restore(app: &mut crate::app::App, mut saved: Saved) {
    if saved.goal_active && !app.agent.honor_goal_paused() {
        if let Some(goal) = app.goal.as_mut() {
            goal.wake();
        }
    }
    // The urgent guard only records these paths. A relative path from an untrusted file is
    // dropped; the plan-file entries stay, so that the urgent stop writes to the plan file.
    let writes = restorable_writes(std::mem::take(&mut saved.writes));
    if !writes.is_empty() {
        app.agent.urgent().restore_writes(writes);
    }
    app.restored = Some(saved);
}

/// The entries of the saved written files that the new process takes back.
fn restorable_writes(writes: Vec<(PathBuf, bool)>) -> Vec<(PathBuf, bool)> {
    writes
        .into_iter()
        .filter(|(path, _)| path.is_absolute())
        .collect()
}

/// What the loop does with a saved state. A queued line that is a command is shown,
/// never run. A turn starts when the work was cut or a goal is active.
pub fn plan(saved: &Saved, goal_active: bool) -> Plan {
    let (queue, only_shown) = split_queue(saved.queue.clone());
    let text = note(saved);
    let mut shown: Vec<String> = only_shown
        .iter()
        .map(|line| {
            let line: String = line.chars().take(200).collect();
            format!("restart: not run after the restart: {line}")
        })
        .collect();
    let front = if saved.turn_cut || goal_active {
        Some(text)
    } else {
        shown.insert(0, text);
        None
    };
    Plan {
        queue,
        front,
        shown,
    }
}

/// Reap a command that the old process left as a child of this process. A pid of the
/// file that is no child makes `waitpid` fail; no signal goes to it.
pub fn reap(pids: &[u32]) {
    for &pid in pids {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            continue;
        };
        if pid <= 1 {
            continue;
        }
        let spawned = std::thread::Builder::new()
            .name("restart-reap".into())
            .spawn(move || {
                let mut status = 0;
                // SAFETY: waitpid only reads the pid and writes the local status.
                unsafe { libc::waitpid(pid, &mut status, 0) };
            });
        if let Err(e) = spawned {
            tracing::warn!("reap thread not started: {e}");
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub binary: PathBuf,
    pub args: Vec<OsString>,
}

/// Get the app ready for the `exec` of the new process and set `app.restart`. Nothing is
/// stopped, frozen or written before the binary passes its check.
pub async fn prepare(
    app: &mut crate::app::App,
    turn_cut: bool,
    queue: Vec<String>,
) -> Result<Request, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    prepare_with(app, exe, turn_cut, queue).await
}

/// Longest wait for the children to end after the freeze: a guard against a hang.
const CHILD_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Let the children go on in this process: the restart did not happen.
pub(crate) fn undo(app: &crate::app::App) {
    let registry = app.orchestrator.registry();
    let ids = registry.unfreeze();
    if !ids.is_empty() {
        let resumed = app.orchestrator.resume_children(&ids);
        tracing::debug!("restart undone: {resumed:?}");
    }
}

/// Wait until the children that were frozen have ended, so that a call in flight is on disk.
async fn wait_for_children(app: &crate::app::App) {
    let registry = app.orchestrator.registry();
    let started = std::time::Instant::now();
    while registry.running_count() > 0 && started.elapsed() < CHILD_WAIT {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn prepare_with(
    app: &mut crate::app::App,
    exe: PathBuf,
    turn_cut: bool,
    queue: Vec<String>,
) -> Result<Request, String> {
    let result = prepare_steps(app, exe, turn_cut, queue).await;
    if result.is_err() && app.orchestrator.registry().is_frozen() {
        undo(app);
    }
    result
}

async fn prepare_steps(
    app: &mut crate::app::App,
    exe: PathBuf,
    turn_cut: bool,
    queue: Vec<String>,
) -> Result<Request, String> {
    let binary = binary(exe)?;
    let cli = app
        .cli
        .clone()
        .ok_or_else(|| "the start flags of this chat are unknown".to_string())?;
    if app.goal.as_ref().is_some_and(|goal| !goal.is_active()) {
        app.goal_command("resume");
    }
    let goal_active = app.goal.as_ref().is_some_and(|goal| goal.is_active());
    crate::commands::save_chat(app).map_err(|e| format!("cannot save the chat: {e}"))?;
    let home = hermes_config::hermes_home();
    let mut saved = Saved {
        turn_cut,
        goal_active,
        queue,
        writes: app.agent.urgent().writes(),
        ..Saved::default()
    };
    // Proves that the file can be written before anything is frozen or stopped.
    save(&home, &app.session_id, &saved)
        .map_err(|e| format!("cannot save the restart state: {e}"))?;
    saved.children = app.orchestrator.registry().freeze();
    wait_for_children(app).await;
    let (commands, stopped) = match app.tool_registry.processes() {
        Some(processes) => {
            let handed = processes.hand_over().await;
            (handed.kept, handed.stopped)
        }
        None => (Vec::new(), Vec::new()),
    };
    saved.commands = commands;
    saved.stopped = stopped;
    if let Err(e) = save(&home, &app.session_id, &saved) {
        let _ = take(&home, &app.session_id);
        let mut text = format!("cannot save the restart state: {e}");
        if !saved.stopped.is_empty() {
            text.push_str(&format!(
                "; these processes were stopped and cannot be started again: {}",
                saved.stopped.join(", ")
            ));
        }
        return Err(text);
    }
    let start_dir = start()
        .map(|start| start.dir.clone())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let request = Request {
        binary,
        args: args(&cli, &start_dir, &app.session_id, &app.current_model),
    };
    app.restart = Some(request.clone());
    app.running = false;
    Ok(request)
}

/// The file to run: this program, which must still exist and be executable.
pub fn binary(exe: PathBuf) -> Result<PathBuf, String> {
    let exe = crate::topic_runner::binary_path(exe);
    let meta = std::fs::metadata(&exe).map_err(|e| format!("cannot use {}: {e}", exe.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", exe.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(format!("{} is not executable", exe.display()));
        }
    }
    Ok(exe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[tokio::test]
    async fn a_goal_goes_on_and_an_idle_chat_waits() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let mut app = crate::app::tests::goal_app_with_silent_provider(usize::MAX, home.path());
        let before = app.goal_row().map(|row| (row.objective, row.turns));
        app.pause_goal("restart");
        assert!(!app.goal.as_ref().is_some_and(crate::goal::Goal::is_active));
        let saved = Saved {
            goal_active: true,
            queue: vec!["later".into(), "/quit".into(), "!rm x".into()],
            ..Saved::default()
        };
        restore(&mut app, saved);
        let saved = app.restored.take().unwrap();
        let active = app.goal.as_ref().is_some_and(crate::goal::Goal::is_active);
        assert!(active, "the goal is woken");
        assert_eq!(before, app.goal_row().map(|row| (row.objective, row.turns)));
        let goal = plan(&saved, active);
        assert_eq!(goal.queue, ["later"]);
        assert_eq!(goal.front, Some(note(&saved)), "a turn starts");
        assert_eq!(goal.shown.len(), 2);
        assert!(goal.shown.iter().any(|l| l.contains("/quit")));
        assert!(goal.shown.iter().any(|l| l.contains("!rm x")));

        let cut = Saved {
            turn_cut: true,
            ..Saved::default()
        };
        assert_eq!(plan(&cut, false).front, Some(note(&cut)));

        let idle = Saved::default();
        let idle_plan = plan(&idle, false);
        assert!(idle_plan.queue.is_empty() && idle_plan.front.is_none());
        assert_eq!(idle_plan.shown, [note(&idle)]);
    }

    #[test]
    fn the_new_process_gets_the_same_flags_and_the_open_chat() {
        let cli = Cli::parse_from([
            "hermes",
            "--tui",
            "--native",
            "--fullscreen",
            "-v",
            "-C",
            "conf",
            "--personality",
            "calm",
            "-p",
            "work",
            "--provider",
            "prov",
            "-t",
            "web,file",
            "-s",
            "a,b",
            "--resume=old",
            "-w",
            "-m",
            "old",
        ]);
        let got = args(&cli, Path::new("/start"), "chat1", "new:model");
        assert_eq!(
            got,
            os(&[
                "--tui",
                "--native",
                "--fullscreen",
                "-v",
                "-C",
                "/start/conf",
                "--personality",
                "calm",
                "-p",
                "work",
                "--provider",
                "prov",
                "-t",
                "web,file",
                "-s",
                "a,b",
                "--resume=chat1",
                "-m",
                "new:model",
            ])
        );
        let abs = Cli::parse_from(["hermes", "-C", "/abs"]);
        assert_eq!(
            args(&abs, Path::new("/start"), "c", ""),
            os(&["-C", "/abs", "--resume=c"])
        );
    }

    #[test]
    fn the_saved_state_is_private_used_once_and_runs_no_command() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let saved = Saved {
            children: vec!["c1".into()],
            turn_cut: true,
            goal_active: true,
            queue: vec!["hi".into()],
            commands: vec![KeptCommand {
                name: "n".into(),
                pid: 7,
                command: "sleep 1".into(),
                log: PathBuf::from("/tmp/x.log"),
            }],
            stopped: vec!["s".into()],
            writes: vec![(PathBuf::from("/tmp/f"), true)],
        };
        save(dir.path(), "chat", &saved).unwrap();
        let file = dir.path().join("restart/chat.json");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(take(dir.path(), "chat"), Some(saved));
        assert_eq!(take(dir.path(), "chat"), None);
        assert!(!file.exists());

        let (back, shown) = split_queue(vec!["hi".into(), "/quit".into(), "  !rm x".into()]);
        assert_eq!(back, vec!["hi".to_owned()]);
        assert_eq!(shown, vec!["/quit".to_owned(), "  !rm x".to_owned()]);

        let err = save(dir.path(), "../x", &Saved::default()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(take(dir.path(), "../x"), None);
    }

    #[test]
    fn the_note_names_children_commands_and_the_cut() {
        let saved = Saved {
            children: vec!["child-1".into()],
            turn_cut: true,
            commands: vec![KeptCommand {
                name: "build".into(),
                pid: 42,
                command: "make all".into(),
                log: PathBuf::from("/tmp/build.log"),
            }],
            stopped: vec!["old-proc".into()],
            ..Saved::default()
        };
        let text = note(&saved);
        assert!(text.starts_with("hermes-rs was restarted. Go on with the work."));
        for part in [
            "child-1",
            "build",
            "42",
            "make all",
            "/tmp/build.log",
            "old-proc",
            "cut by the restart",
        ] {
            assert!(text.contains(part), "missing {part}: {text}");
        }
        assert_eq!(
            note(&Saved::default()),
            "hermes-rs was restarted. Go on with the work."
        );
    }

    #[tokio::test]
    async fn a_refused_restart_unfreezes_the_children() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let old = std::env::var_os("HERMES_HOME");
        std::env::set_var("HERMES_HOME", home.path());
        let mut app = crate::app::tests::goal_app_with_silent_provider(usize::MAX, home.path());
        app.orchestrator.registry().freeze();
        assert!(app.orchestrator.registry().is_frozen());
        let missing = PathBuf::from("/nonexistent/dir/hermes");
        let result = prepare_with(&mut app, missing, true, Vec::new()).await;
        match old {
            Some(old) => std::env::set_var("HERMES_HOME", old),
            None => std::env::remove_var("HERMES_HOME"),
        }
        assert!(result.is_err());
        assert!(!app.orchestrator.registry().is_frozen());
        assert!(!home.path().join("restart").exists());
    }

    #[test]
    fn the_plan_file_of_the_chat_survives_the_restart() {
        let kept = restorable_writes(vec![
            (PathBuf::from("/tmp/plain"), false),
            (PathBuf::from("/tmp/plan.md"), true),
            (PathBuf::from("relative/plan.md"), true),
            (PathBuf::from("relative/plain"), false),
        ]);
        assert_eq!(
            kept,
            vec![
                (PathBuf::from("/tmp/plain"), false),
                (PathBuf::from("/tmp/plan.md"), true),
            ]
        );
    }

    #[tokio::test]
    async fn a_missing_binary_stops_nothing() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let old = std::env::var_os("HERMES_HOME");
        std::env::set_var("HERMES_HOME", home.path());
        let mut app = crate::app::tests::goal_app_with_silent_provider(usize::MAX, home.path());
        let missing = PathBuf::from("/nonexistent/dir/hermes");
        let result = prepare_with(&mut app, missing, false, vec!["x".into()]).await;
        match old {
            Some(old) => std::env::set_var("HERMES_HOME", old),
            None => std::env::remove_var("HERMES_HOME"),
        }
        assert!(result.unwrap_err().contains("/nonexistent/dir/hermes"));
        assert!(!app.orchestrator.registry().is_frozen());
        assert!(app.running && app.restart.is_none());
        assert!(!home.path().join("restart").exists());
    }

    #[test]
    fn a_missing_binary_is_refused_with_its_path() {
        let err = binary(PathBuf::from("/nonexistent/dir/hermes (deleted)")).unwrap_err();
        assert!(err.contains("/nonexistent/dir/hermes"), "{err}");
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain");
        std::fs::write(&plain, b"x").unwrap();
        assert!(binary(plain.clone()).unwrap_err().contains("plain"));
    }
}
