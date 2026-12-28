//! Local terminal backend – executes commands on the same host.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::process::Command as TokioCommand;

use hermes_core::output::{create_output_file, OutputCapture};
use hermes_core::tool_cancel::{run_command_streaming, CommandOutcome};
use hermes_core::{AgentError, BackgroundJob, CommandOutput, TerminalBackend};

/// A [`TerminalBackend`] that runs commands on the local machine.
pub struct LocalBackend {
    /// Default timeout in seconds for command execution.
    default_timeout: u64,
    /// Maximum output size in bytes before truncation.
    max_output_size: usize,
    /// Background commands that nobody has taken over yet.
    background_jobs: Arc<Mutex<Vec<BackgroundJob>>>,
}

/// Holds full outputs of long commands and the logs of background commands.
fn output_dir() -> PathBuf {
    hermes_config::hermes_home().join("cache/terminal")
}

impl LocalBackend {
    /// Create a new local backend with the given defaults.
    pub fn new(default_timeout: u64, max_output_size: usize) -> Self {
        Self {
            default_timeout,
            max_output_size,
            background_jobs: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Run a foreground command. A stopped command keeps what it has printed.
    async fn run_foreground(
        &self,
        cmd: TokioCommand,
        timeout_secs: u64,
        what: &str,
    ) -> Result<CommandOutput, AgentError> {
        let mut stdout = OutputCapture::new(self.max_output_size, Some(output_dir()));
        let mut stderr = OutputCapture::new(self.max_output_size, Some(output_dir()));
        let outcome = run_command_streaming(
            cmd,
            Duration::from_secs(timeout_secs),
            &mut |bytes| stdout.push(bytes),
            &mut |bytes| stderr.push(bytes),
        )
        .await;
        let (stdout, stderr) = (stdout.finish(), stderr.finish());
        let stopped = |mut message: String| {
            if !stdout.is_empty() {
                message.push_str(&format!("\nPartial output:\n{stdout}"));
            }
            if !stderr.is_empty() {
                message.push_str(&format!("\n--- STDERR ---\n{stderr}"));
            }
            message
        };

        match outcome {
            CommandOutcome::Finished(output) => Ok(CommandOutput {
                exit_code: output.status.code().unwrap_or(-1),
                stdout,
                stderr,
            }),
            CommandOutcome::TimedOut => Err(AgentError::Timeout(stopped(format!(
                "{what} timed out after {timeout_secs} seconds"
            )))),
            CommandOutcome::Cancelled => Err(AgentError::Interrupted {
                message: Some(stopped(format!("{what} cancelled by interrupt"))),
            }),
            CommandOutcome::SpawnFailed(e) => {
                Err(AgentError::Io(format!("Failed to spawn command: {e}")))
            }
            CommandOutcome::WaitFailed(e) => {
                Err(AgentError::Io(format!("Failed to wait for command: {e}")))
            }
        }
    }

    /// Start a command that outlives the call. Its output goes to a log file.
    fn start_background(
        &self,
        mut cmd: TokioCommand,
        command: &str,
        workdir: Option<&str>,
    ) -> Result<CommandOutput, AgentError> {
        let spawn_error = |e| AgentError::Io(format!("Failed to spawn command: {e}"));
        let (log, file) = create_output_file(&output_dir(), "bg").map_err(spawn_error)?;
        // It is not tied to the cancel signal, the timeout or kill_on_drop; it
        // only gets a session of its own so it does not depend on our terminal.
        cmd.stdin(Stdio::null())
            .stdout(file.try_clone().map_err(spawn_error)?)
            .stderr(file);
        #[cfg(unix)]
        hermes_core::tool_cancel::new_session(&mut cmd);
        hermes_core::secret_env::scrub_secret_env(&mut cmd);
        hermes_core::agent_mark::mark_agent_process(&mut cmd);
        // `run_command` restricts the other paths; this one spawns by itself.
        hermes_core::read_only::restrict(&mut cmd).map_err(spawn_error)?;

        let child = cmd.spawn().map_err(spawn_error)?;
        let stdout = format!(
            "Output goes to {}\nProcess started in background (pid: {})",
            log.display(),
            child.id().unwrap_or(0)
        );
        self.background_jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(BackgroundJob {
                command: command.to_string(),
                workdir: workdir.map(str::to_string),
                log,
                child,
            });
        Ok(CommandOutput {
            exit_code: 0,
            stdout,
            stderr: String::new(),
        })
    }
}

impl Default for LocalBackend {
    fn default() -> Self {
        Self::new(120, 1_048_576)
    }
}

#[async_trait]
impl TerminalBackend for LocalBackend {
    async fn execute_command(
        &self,
        command: &str,
        timeout: Option<u64>,
        workdir: Option<&str>,
        background: bool,
        pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        let timeout_secs = timeout.unwrap_or(self.default_timeout);

        if pty {
            // PTY mode: allocate a pseudo-terminal for interactive commands.
            // Uses `script` command (available on macOS/Linux) to wrap the
            // command in a PTY, which makes programs behave as if connected
            // to a real terminal (enables colors, line editing, etc.).
            #[cfg(unix)]
            {
                let mut pty_cmd = TokioCommand::new("script");
                pty_cmd
                    .arg("-q") // quiet mode
                    .arg("-e") // return the exit code of the command (util-linux), else always 0
                    .arg("/dev/null") // discard typescript file
                    .arg("-c") // command to execute
                    .arg(command);

                if let Some(dir) = workdir {
                    pty_cmd.current_dir(dir);
                }

                return self
                    .run_foreground(pty_cmd, timeout_secs, "PTY command")
                    .await;
            }

            #[cfg(not(unix))]
            {
                tracing::warn!("PTY mode is not supported on this platform; falling back to standard execution");
            }
        }

        let mut cmd = TokioCommand::new("sh");
        cmd.arg("-c").arg(command);

        if let Some(dir) = workdir {
            cmd.current_dir(dir);
        }

        if background {
            return self.start_background(cmd, command, workdir);
        }

        self.run_foreground(cmd, timeout_secs, "Command").await
    }

    fn take_background_jobs(&self) -> Vec<BackgroundJob> {
        std::mem::take(
            &mut *self
                .background_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }

    async fn read_file(
        &self,
        path: &str,
        offset: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, AgentError> {
        let content = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| AgentError::Io(format!("Failed to read file '{}': {}", path, e)))?;

        // No range asked: the file as it is, with its line endings.
        if offset.is_none() && limit.is_none() {
            return Ok(content);
        }

        let lines: Vec<&str> = content.lines().collect();

        // Apply offset (0-indexed line number to start from)
        let start = offset.unwrap_or(0) as usize;
        let start = start.min(lines.len());

        // Apply limit (max number of lines to return)
        let end = if let Some(lim) = limit {
            (start + lim as usize).min(lines.len())
        } else {
            lines.len()
        };

        let selected_lines = &lines[start..end];
        Ok(selected_lines.join("\n"))
    }

    async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError> {
        // Ensure parent directory exists
        if let Some(parent) = std::path::Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await.map_err(|e| {
                    AgentError::Io(format!(
                        "Failed to create parent directory for '{}': {}",
                        path, e
                    ))
                })?;
            }
        }

        tokio::fs::write(path, content)
            .await
            .map_err(|e| AgentError::Io(format!("Failed to write file '{}': {}", path, e)))?;

        Ok(())
    }

    async fn file_exists(&self, path: &str) -> Result<bool, AgentError> {
        match tokio::fs::metadata(path).await {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(AgentError::Io(format!(
                "Failed to check file existence '{}': {}",
                path, e
            ))),
        }
    }

    /// Commands start on this machine, so `read_only::restrict` reaches them.
    fn can_restrict_writes(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use hermes_core::tool_cancel::{CancellationToken, TOOL_CANCEL};

    #[cfg(unix)]
    #[tokio::test]
    async fn commands_do_not_see_the_secrets_of_the_agent() {
        std::env::set_var("HERMES_SCRUB_PROBE_API_KEY", "leak-one");
        std::env::set_var("QA_PROBE_BOT_TOKEN", "leak-two");
        std::env::set_var("QA_PROBE_PLAIN", "kept");
        let backend = LocalBackend::default();
        for (background, pty) in [(false, false), (false, true)] {
            let output = backend
                .execute_command("env", None, None, background, pty)
                .await
                .unwrap();
            assert!(output.stdout.contains("QA_PROBE_PLAIN=kept"));
            assert!(!output.stdout.contains("leak-one"), "pty={pty}");
            assert!(!output.stdout.contains("leak-two"), "pty={pty}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commands_know_the_telegram_topic_of_their_session() {
        use hermes_core::session_topic::scope_session_topic;

        let backend = LocalBackend::default();
        for pty in [false, true] {
            let command = "echo \"[$HERMES_RS_SESSION_TOPIC]\"";
            let run = backend.execute_command(command, None, None, false, pty);
            let topic = Some("telegram:42:7".to_string());
            let output = scope_session_topic(topic, run).await.unwrap();
            assert!(output.stdout.contains("[telegram:42:7]"), "pty={pty}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_keeps_the_partial_output() {
        let backend = LocalBackend::default();
        let err = backend
            .execute_command(
                "echo before-the-hang; sleep 30",
                Some(1),
                None,
                false,
                false,
            )
            .await
            .unwrap_err();
        let AgentError::Timeout(msg) = err else {
            panic!("expected a timeout, got {err:?}");
        };
        assert!(msg.contains("timed out after 1 seconds"), "{msg}");
        assert!(msg.contains("before-the-hang"), "{msg}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn long_output_keeps_the_head_and_the_tail() {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HERMES_HOME", dir.path());
        let backend = LocalBackend::new(30, 1000);
        let output = backend
            .execute_command(
                "echo FIRST; seq 1 3000; echo LAST",
                None,
                None,
                false,
                false,
            )
            .await
            .unwrap();
        assert!(output.stdout.len() <= 1000);
        assert!(output.stdout.starts_with("FIRST"), "{}", output.stdout);
        assert!(output.stdout.contains("LAST"), "{}", output.stdout);
    }

    #[tokio::test]
    async fn test_execute_command_echo() {
        let backend = LocalBackend::default();
        let output = backend
            .execute_command("echo hello", None, None, false, false)
            .await
            .unwrap();
        assert_eq!(output.exit_code, 0);
        assert!(output.stdout.trim().contains("hello"));
    }

    #[tokio::test]
    async fn test_execute_command_with_workdir() {
        let backend = LocalBackend::default();
        let output = backend
            .execute_command("pwd", None, Some("/tmp"), false, false)
            .await
            .unwrap();
        assert_eq!(output.exit_code, 0);
        assert!(output.stdout.trim().contains("/tmp"));
    }

    #[tokio::test]
    async fn test_execute_command_timeout() {
        let backend = LocalBackend::new(1, 1_048_576);
        let result = backend
            .execute_command("sleep 30", None, None, false, false)
            .await;
        assert!(result.is_err());
        match result {
            Err(AgentError::Timeout(_)) => {}
            _ => panic!("Expected timeout error"),
        }
    }

    #[tokio::test]
    async fn test_execute_command_failure() {
        let backend = LocalBackend::default();
        let output = backend
            .execute_command("exit 42", None, None, false, false)
            .await
            .unwrap();
        assert_eq!(output.exit_code, 42);
    }

    #[tokio::test]
    async fn test_write_and_read_file() {
        let dir = std::env::temp_dir().join("hermes_test_write_read");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("test_file.txt");
        let path_str = path.to_string_lossy().to_string();

        let backend = LocalBackend::default();

        backend
            .write_file(&path_str, "hello\nworld\nfoo\nbar")
            .await
            .unwrap();
        let content = backend.read_file(&path_str, None, None).await.unwrap();
        assert_eq!(content, "hello\nworld\nfoo\nbar");

        // Test with offset
        let content = backend.read_file(&path_str, Some(1), None).await.unwrap();
        assert_eq!(content, "world\nfoo\nbar");

        // Test with offset and limit
        let content = backend
            .read_file(&path_str, Some(1), Some(2))
            .await
            .unwrap();
        assert_eq!(content, "world\nfoo");

        // Cleanup
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[tokio::test]
    async fn test_file_exists() {
        let backend = LocalBackend::default();

        // A path that should exist
        assert!(backend.file_exists("/tmp").await.unwrap());

        // A path that should not exist
        assert!(!backend
            .file_exists("/tmp/hermes_nonexistent_test_file_xyz")
            .await
            .unwrap());
    }

    /// `script` answers 0 for a failed command unless it gets `-e`: the PTY run
    /// must return the exit code of the command itself.
    #[cfg(unix)]
    #[tokio::test]
    async fn pty_command_returns_its_own_exit_code() {
        let backend = LocalBackend::new(30, 1_048_576);

        let failed = backend
            .execute_command("exit 7", None, None, false, true)
            .await
            .unwrap();
        assert_eq!(failed.exit_code, 7);

        let ok = backend
            .execute_command("echo from-pty", None, None, false, true)
            .await
            .unwrap();
        assert_eq!(ok.exit_code, 0);
        assert!(ok.stdout.contains("from-pty"), "{:?}", ok.stdout);
    }

    /// Helpers for the process-stop tests. Pids come from files written by the
    /// command itself; tests never search processes by name.
    #[cfg(unix)]
    mod proc_helpers {
        use std::path::Path;
        use std::time::{Duration, Instant};

        /// Kills the pid it holds when dropped, so a failed test leaves no `sleep` behind.
        pub struct KillOnDrop(pub i32);

        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                unsafe {
                    libc::kill(self.0, libc::SIGKILL);
                    // Also the group, for a command that led a session of its own.
                    libc::killpg(self.0, libc::SIGKILL);
                }
            }
        }

        pub fn alive(pid: i32) -> bool {
            if unsafe { libc::kill(pid, 0) } != 0 {
                return false;
            }
            // A zombie that nobody reaped yet is dead for our purpose.
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Ok(stat) => stat
                    .rsplit(')')
                    .next()
                    .map(str::trim_start)
                    .map(|s| !s.starts_with('Z'))
                    .unwrap_or(true),
                Err(_) => true,
            }
        }

        pub async fn read_pid(path: &Path) -> i32 {
            let start = Instant::now();
            loop {
                if let Ok(text) = std::fs::read_to_string(path) {
                    if let Ok(pid) = text.trim().parse::<i32>() {
                        return pid;
                    }
                }
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "pid file {} was not written",
                    path.display()
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        /// Poll up to 10 s: the process may need a moment to be reaped after the kill.
        /// Every caller runs `sleep 30`, so the bound stays below the life of the process.
        pub async fn assert_gone(pid: i32) {
            let start = Instant::now();
            while alive(pid) {
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "process {pid} is still alive"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_grandchild() {
        use proc_helpers::*;
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("sleep.pid");
        let backend = LocalBackend::new(1, 1_048_576);
        let cmd = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());

        let result = backend
            .execute_command(&cmd, None, None, false, false)
            .await;
        let pid = read_pid(&pid_file).await;
        let _guard = KillOnDrop(pid);

        match result {
            Err(AgentError::Timeout(msg)) => assert_eq!(msg, "Command timed out after 1 seconds"),
            other => panic!("expected timeout, got {other:?}"),
        }
        assert_gone(pid).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_reading_stdin_ends_at_once() {
        // `cat` would block on the inherited terminal; stdin must be /dev/null.
        // The outer timeout is the only proof: a hang ends it, a loaded machine has room.
        let backend = LocalBackend::new(60, 1_048_576);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            backend.execute_command("cat", None, None, false, false),
        )
        .await;
        let output = result
            .expect("cat hung instead of reading EOF from /dev/null")
            .unwrap();
        assert_eq!(output.exit_code, 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn normal_finish_keeps_redirected_background_child() {
        use proc_helpers::*;
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("server.pid");
        let backend = LocalBackend::default();
        let cmd = format!(
            "sleep 30 >/dev/null 2>&1 & echo $! > '{}'",
            pid_file.display()
        );

        let output = backend
            .execute_command(&cmd, None, None, false, false)
            .await
            .unwrap();
        assert_eq!(output.exit_code, 0);

        let pid = read_pid(&pid_file).await;
        let _guard = KillOnDrop(pid);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(alive(pid), "a normal finish must not kill the group");
    }

    /// Cancel `token` once the command has written the pid of its `sleep`.
    #[cfg(unix)]
    fn cancel_when_pid_file_exists(
        token: &CancellationToken,
        pid_file: &std::path::Path,
    ) -> tokio::task::JoinHandle<()> {
        let token = token.clone();
        let pid_file = pid_file.to_path_buf();
        tokio::spawn(async move {
            proc_helpers::read_pid(&pid_file).await;
            token.cancel();
        })
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_kills_process_group() {
        use proc_helpers::*;
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("sleep.pid");
        let backend = LocalBackend::default();
        let cmd = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
        let token = CancellationToken::new();
        let canceller = cancel_when_pid_file_exists(&token, &pid_file);

        let started = std::time::Instant::now();
        let result = TOOL_CANCEL
            .scope(
                token,
                backend.execute_command(&cmd, None, None, false, false),
            )
            .await;
        let elapsed = started.elapsed();
        canceller.await.unwrap();
        let pid = read_pid(&pid_file).await;
        let _guard = KillOnDrop(pid);

        // Below the `sleep 30` of the command: a cancel that did not work would run to 30 s.
        assert!(
            elapsed < std::time::Duration::from_secs(20),
            "took {elapsed:?}"
        );
        match result {
            Err(AgentError::Interrupted { message }) => {
                assert!(message.unwrap().contains("cancelled"));
            }
            other => panic!("expected a cancelled error, got {other:?}"),
        }
        assert_gone(pid).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_kills_command_that_ignores_sigterm_after_grace() {
        use proc_helpers::*;
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("stubborn.pid");
        let backend = LocalBackend::default();
        // The shell ignores SIGTERM and so does its `sleep` (ignored signals are inherited).
        let cmd = format!(
            "trap '' TERM; sleep 30 & echo $! > '{}'; wait",
            pid_file.display()
        );
        let token = CancellationToken::new();
        let canceller = cancel_when_pid_file_exists(&token, &pid_file);

        let started = std::time::Instant::now();
        let result = TOOL_CANCEL
            .scope(
                token,
                backend.execute_command(&cmd, None, None, false, false),
            )
            .await;
        let elapsed = started.elapsed();
        canceller.await.unwrap();
        let pid = read_pid(&pid_file).await;
        let _guard = KillOnDrop(pid);

        assert!(matches!(result, Err(AgentError::Interrupted { .. })));
        assert!(
            elapsed >= hermes_core::tool_cancel::KILL_GRACE,
            "SIGKILL came before the grace time: {elapsed:?}"
        );
        // Below the `sleep 30` of the command: only the SIGKILL after the grace ends it sooner.
        assert!(
            elapsed < std::time::Duration::from_secs(20),
            "took {elapsed:?}"
        );
        assert_gone(pid).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pty_cancel_kills_command_and_inner_sleep() {
        use proc_helpers::*;
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pty-sleep.pid");
        let backend = LocalBackend::default();
        let cmd = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
        let token = CancellationToken::new();
        let canceller = cancel_when_pid_file_exists(&token, &pid_file);

        let started = std::time::Instant::now();
        let result = TOOL_CANCEL
            .scope(
                token,
                backend.execute_command(&cmd, None, None, false, true),
            )
            .await;
        let elapsed = started.elapsed();
        canceller.await.unwrap();
        let pid = read_pid(&pid_file).await;
        let _guard = KillOnDrop(pid);

        // Below the `sleep 30` of the command: a cancel that did not work would run to 30 s.
        assert!(
            elapsed < std::time::Duration::from_secs(20),
            "took {elapsed:?}"
        );
        match result {
            Err(AgentError::Interrupted { message }) => {
                assert!(message.unwrap().contains("cancelled"));
            }
            other => panic!("expected a cancelled error, got {other:?}"),
        }
        assert_gone(pid).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn background_command_is_not_tied_to_the_cancel_signal() {
        use proc_helpers::*;
        let backend = LocalBackend::default();
        let token = CancellationToken::new();
        token.cancel();

        let output = TOOL_CANCEL
            .scope(
                token,
                backend.execute_command("sleep 30", None, None, true, false),
            )
            .await
            .expect("background mode ignores the cancel signal");
        let pid: i32 = output
            .stdout
            .rsplit("pid: ")
            .next()
            .and_then(|s| s.trim_end_matches(')').parse().ok())
            .expect("pid in the background message");
        let _guard = KillOnDrop(pid);

        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(alive(pid), "background process must outlive the call");
        assert_eq!(
            unsafe { libc::getsid(pid) },
            pid,
            "background process must lead a session of its own"
        );
    }

    /// Run `command` in a read-only scope in a fresh folder that holds a file `old`.
    #[cfg(target_os = "linux")]
    async fn run_read_only(
        dir: &std::path::Path,
        command: &str,
        pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        let backend = LocalBackend::default();
        let workdir = dir.to_str().unwrap();
        hermes_core::read_only::READ_ONLY_COMMANDS
            .scope(
                true,
                backend.execute_command(command, None, Some(workdir), false, pty),
            )
            .await
    }

    #[cfg(target_os = "linux")]
    fn landlock_missing() -> bool {
        let missing = !hermes_core::read_only::is_supported();
        if missing {
            eprintln!("skipped: the kernel of this machine has no Landlock");
        }
        missing
    }

    #[test]
    fn local_backend_can_restrict_writes() {
        assert!(LocalBackend::default().can_restrict_writes());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn read_only_normal_command_writes_nothing() {
        if landlock_missing() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("old"), "keep\n").unwrap();
        let out = run_read_only(
            dir.path(),
            "echo x > new; echo x >> old; rm old; mkdir d; cat old; echo done",
            false,
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, 0, "{out:?}");
        assert!(
            out.stdout.contains("keep") && out.stdout.contains("done"),
            "{out:?}"
        );
        assert!(out.stderr.contains("Permission denied"), "{out:?}");
        assert!(!dir.path().join("new").exists());
        assert!(!dir.path().join("d").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("old")).unwrap(),
            "keep\n"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn read_only_pty_command_writes_nothing() {
        if landlock_missing() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("old"), "keep\n").unwrap();
        let out = run_read_only(dir.path(), "echo x > new; rm old; cat old; echo done", true)
            .await
            .unwrap();
        // A pty merges stderr into stdout.
        assert!(
            out.stdout.contains("keep") && out.stdout.contains("done"),
            "{out:?}"
        );
        assert!(out.stdout.contains("Permission denied"), "{out:?}");
        assert!(!dir.path().join("new").exists());
        assert!(dir.path().join("old").exists());
    }

    /// Start `sh -c 'WRITE; exec sleep 30'` in the background and wait until the
    /// shell has reached `sleep`: then the write was tried and is over. Returns
    /// the pid; the caller kills it through `KillOnDrop`.
    #[cfg(target_os = "linux")]
    async fn start_background_writer(dir: &std::path::Path, read_only: bool) -> i32 {
        let backend = LocalBackend::default();
        let workdir = dir.to_str().unwrap();
        let run = backend.execute_command(
            // stderr goes to /dev/null first: a refused redirection writes its error to the
            // closed pipe of a background command, and SIGPIPE would end the shell.
            "{ echo x > new; } 2>/dev/null; exec sleep 30",
            None,
            Some(workdir),
            true,
            false,
        );
        let output = if read_only {
            hermes_core::read_only::READ_ONLY_COMMANDS
                .scope(true, run)
                .await
        } else {
            run.await
        }
        .unwrap();
        let pid: i32 = output
            .stdout
            .rsplit("pid: ")
            .next()
            .and_then(|s| s.trim_end_matches(')').parse().ok())
            .expect("pid in the background message");
        let comm = format!("/proc/{pid}/comm");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            if std::fs::read_to_string(&comm).is_ok_and(|c| c.trim() == "sleep") {
                return pid;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the background shell never reached `sleep`: comm={:?} stat={:?} new={}",
                std::fs::read_to_string(&comm),
                std::fs::read_to_string(format!("/proc/{pid}/stat")),
                dir.join("new").exists()
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn read_only_background_command_writes_nothing() {
        use proc_helpers::KillOnDrop;
        if landlock_missing() {
            return;
        }
        // The control run shows that the sign (`sleep` reached) means "the write was tried".
        let free = tempfile::tempdir().unwrap();
        let _free_guard = KillOnDrop(start_background_writer(free.path(), false).await);
        assert!(free.path().join("new").exists());

        let dir = tempfile::tempdir().unwrap();
        let _guard = KillOnDrop(start_background_writer(dir.path(), true).await);
        assert!(!dir.path().join("new").exists());
    }
}
