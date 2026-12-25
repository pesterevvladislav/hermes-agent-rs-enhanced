//! Real code execution backend: run scripts via tokio::process::Command.

use async_trait::async_trait;
use serde_json::json;
use std::time::Duration;
use tokio::process::Command as TokioCommand;

use crate::tools::code_execution::CodeExecutionBackend;
use hermes_core::tool_cancel::{run_command, CommandOutcome};
use hermes_core::ToolError;

/// Code execution backend using local interpreters.
pub struct LocalCodeExecutionBackend {
    default_timeout_secs: u64,
}

impl LocalCodeExecutionBackend {
    pub fn new(default_timeout_secs: u64) -> Self {
        Self {
            default_timeout_secs,
        }
    }
}

impl Default for LocalCodeExecutionBackend {
    fn default() -> Self {
        Self::new(30)
    }
}

/// `npx` takes a `ts-node` from `node_modules` of the folder where it starts,
/// which would run code of the repository. So it starts in the Hermes home.
fn ts_node_command(script: &std::path::Path) -> Result<TokioCommand, ToolError> {
    let home = hermes_config::hermes_home();
    std::fs::create_dir_all(&home)
        .map_err(|e| ToolError::ExecutionFailed(format!("Failed to open the Hermes home: {e}")))?;
    let mut cmd = TokioCommand::new("npx");
    cmd.arg("ts-node").arg(script).current_dir(home);
    Ok(cmd)
}

#[async_trait]
impl CodeExecutionBackend for LocalCodeExecutionBackend {
    async fn execute(
        &self,
        code: &str,
        language: Option<&str>,
        timeout: Option<u64>,
    ) -> Result<String, ToolError> {
        let lang = language.unwrap_or("python");
        let timeout_secs = timeout.unwrap_or(self.default_timeout_secs);

        let (interpreter, flag) = match lang {
            "python" | "python3" => ("python3", "-c"),
            "javascript" | "js" | "node" => ("node", "-e"),
            "typescript" | "ts" => ("npx", ""),
            "bash" | "sh" => ("bash", "-c"),
            other => {
                return Err(ToolError::InvalidParams(format!(
                    "Unsupported language: {}",
                    other
                )))
            }
        };

        let mut cmd = TokioCommand::new(interpreter);
        // The script of typescript goes to a temp file, and writing it here would be
        // a write of the agent itself in a read-only turn. The command could not
        // clean it up either.
        if hermes_core::read_only::commands_are_read_only() && matches!(lang, "typescript" | "ts") {
            return Err(ToolError::ExecutionFailed(
                "typescript is not available in plan mode; use python, javascript or bash"
                    .to_string(),
            ));
        }
        if lang == "typescript" {
            // For TypeScript, write to temp file and run with ts-node
            let tmp = std::env::temp_dir().join(format!("hermes_exec_{}.ts", uuid::Uuid::new_v4()));
            tokio::fs::write(&tmp, code).await.map_err(|e| {
                ToolError::ExecutionFailed(format!("Failed to write temp file: {}", e))
            })?;
            cmd = ts_node_command(&tmp)?;
        } else {
            cmd.arg(flag).arg(code);
        }

        let outcome = run_command(cmd, Duration::from_secs(timeout_secs)).await;

        match outcome {
            CommandOutcome::Finished(output) => {
                let stdout_str = String::from_utf8_lossy(&output.stdout).to_string();
                let stderr_str = String::from_utf8_lossy(&output.stderr).to_string();
                Ok(json!({
                    "exit_code": output.status.code().unwrap_or(-1),
                    "stdout": stdout_str,
                    "stderr": stderr_str,
                    "language": lang,
                })
                .to_string())
            }
            CommandOutcome::TimedOut => Err(ToolError::Timeout(format!(
                "Code execution timed out after {}s",
                timeout_secs
            ))),
            CommandOutcome::Cancelled => Err(ToolError::ExecutionFailed(
                "Code execution cancelled by interrupt".to_string(),
            )),
            CommandOutcome::SpawnFailed(e) => Err(ToolError::ExecutionFailed(format!(
                "Failed to spawn {}: {}",
                interpreter, e
            ))),
            CommandOutcome::WaitFailed(e) => Err(ToolError::ExecutionFailed(format!(
                "Failed to wait for process: {}",
                e
            ))),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use hermes_core::tool_cancel::{CancellationToken, TOOL_CANCEL};
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// Kills the pid and its group when dropped, so a failed test leaves no `sleep` behind.
    struct KillOnDrop(i32);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            unsafe {
                libc::kill(self.0, libc::SIGKILL);
                libc::killpg(self.0, libc::SIGKILL);
            }
        }
    }

    #[test]
    fn ts_node_does_not_start_in_the_folder_of_the_repository() {
        let home = tempfile::tempdir().unwrap();
        let _home = crate::approval::HomeScope::set(home.path());
        let cmd = ts_node_command(Path::new("x.ts")).unwrap();
        assert_eq!(cmd.as_std().get_current_dir(), Some(home.path()));
    }

    fn alive(pid: i32) -> bool {
        if unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        // A zombie that nobody reaped yet is dead for our purpose.
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat
                .rsplit(')')
                .next()
                .map(|rest| !rest.trim_start().starts_with('Z'))
                .unwrap_or(true),
            Err(_) => true,
        }
    }

    async fn read_pid(path: &Path) -> i32 {
        let start = Instant::now();
        loop {
            if let Some(pid) = std::fs::read_to_string(path)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
            {
                return pid;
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
    async fn assert_gone(pid: i32) {
        let start = Instant::now();
        while alive(pid) {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "process {pid} is still alive"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn timeout_kills_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("sleep.pid");
        let code = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());

        let result = LocalCodeExecutionBackend::default()
            .execute(&code, Some("bash"), Some(1))
            .await;
        let pid = read_pid(&pid_file).await;
        let _guard = KillOnDrop(pid);

        match result {
            Err(ToolError::Timeout(msg)) => assert_eq!(msg, "Code execution timed out after 1s"),
            other => panic!("expected timeout, got {other:?}"),
        }
        assert_gone(pid).await;
    }

    #[tokio::test]
    async fn cancel_ends_bash_snippet_and_its_sleep() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("sleep.pid");
        let code = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
        let token = CancellationToken::new();
        let canceller = {
            let token = token.clone();
            let pid_file = pid_file.clone();
            tokio::spawn(async move {
                read_pid(&pid_file).await;
                token.cancel();
            })
        };

        let started = Instant::now();
        let result = TOOL_CANCEL
            .scope(
                token,
                LocalCodeExecutionBackend::default().execute(&code, Some("bash"), None),
            )
            .await;
        let elapsed = started.elapsed();
        canceller.await.unwrap();
        let pid = read_pid(&pid_file).await;
        let _guard = KillOnDrop(pid);

        // Below the `sleep 30` of the snippet: a cancel that did not work would run to 30 s.
        assert!(elapsed < Duration::from_secs(20), "took {elapsed:?}");
        match result {
            Err(ToolError::ExecutionFailed(msg)) => assert!(msg.contains("cancelled"), "{msg}"),
            other => panic!("expected a cancelled error, got {other:?}"),
        }
        assert_gone(pid).await;
    }

    /// Run a snippet in a read-only scope and parse the JSON result.
    async fn execute_read_only(code: &str, lang: &str) -> Result<serde_json::Value, ToolError> {
        let backend = LocalCodeExecutionBackend::default();
        let run = backend.execute(code, Some(lang), None);
        hermes_core::read_only::READ_ONLY_COMMANDS
            .scope(true, run)
            .await
            .map(|text| serde_json::from_str(&text).unwrap())
    }

    fn landlock_missing() -> bool {
        let missing = !hermes_core::read_only::is_supported();
        if missing {
            eprintln!("skipped: the kernel of this machine has no Landlock");
        }
        missing
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn read_only_python_snippet_writes_nothing() {
        if landlock_missing() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("old"), "keep\n").unwrap();
        let code = format!(
            "import os\n\
             try:\n    open('{d}/new', 'w').write('x')\nexcept PermissionError:\n    print('denied')\n\
             try:\n    os.remove('{d}/old')\nexcept PermissionError:\n    print('kept')\n\
             print(open('{d}/old').read().strip())\n",
            d = dir.path().display()
        );
        let out = execute_read_only(&code, "python").await.unwrap();
        let stdout = out["stdout"].as_str().unwrap();
        assert_eq!(stdout, "denied\nkept\nkeep\n", "{out}");
        assert!(!dir.path().join("new").exists());
        assert!(dir.path().join("old").exists());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn read_only_bash_snippet_writes_nothing() {
        if landlock_missing() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let code = format!(
            "echo x > '{d}/new'; mkdir '{d}/d'; echo after",
            d = dir.path().display()
        );
        let out = execute_read_only(&code, "bash").await.unwrap();
        assert_eq!(out["stdout"].as_str().unwrap(), "after\n", "{out}");
        assert!(
            out["stderr"]
                .as_str()
                .unwrap()
                .contains("Permission denied"),
            "{out}"
        );
        assert!(!dir.path().join("new").exists());
        assert!(!dir.path().join("d").exists());
    }

    /// Temp scripts of the typescript path (`hermes_exec_*`) that hold `marker`.
    /// The temp folder is shared with tests that run in parallel, so the check
    /// looks for the text of one run and never counts files.
    fn typescript_temp_files_holding(marker: &str) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("hermes_exec_"))
            .map(|e| e.path())
            .filter(|path| std::fs::read_to_string(path).is_ok_and(|text| text.contains(marker)))
            .collect()
    }

    #[tokio::test]
    async fn read_only_typescript_is_refused_before_a_temp_file_is_written() {
        // A text that only this run knows: no parallel test can write it.
        let marker = format!("hermes-ts-probe-{}", uuid::Uuid::new_v4());
        let code = format!("console.log('{marker}')");

        // Control: the check does find a script that holds the text.
        let probe = std::env::temp_dir().join(format!("hermes_exec_{marker}.ts"));
        std::fs::write(&probe, &code).unwrap();
        assert_eq!(typescript_temp_files_holding(&marker), vec![probe.clone()]);
        std::fs::remove_file(&probe).unwrap();

        for lang in ["typescript", "ts"] {
            match execute_read_only(&code, lang).await {
                Err(ToolError::ExecutionFailed(msg)) => {
                    assert!(msg.contains("not available in plan mode"), "{msg}")
                }
                other => panic!("expected a refusal, got {other:?}"),
            }
        }
        assert_eq!(
            typescript_temp_files_holding(&marker),
            Vec::<std::path::PathBuf>::new(),
            "a temp script with the code was written"
        );
    }
}
