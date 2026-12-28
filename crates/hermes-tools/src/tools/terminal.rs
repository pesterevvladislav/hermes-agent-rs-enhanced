//! Terminal tools: terminal command execution and process management

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::output::OutputCapture;
use hermes_core::{
    tool_schema, CommandOutput, JsonSchema, TerminalBackend, ToolError, ToolHandler, ToolSchema,
};

use crate::approval::{call_folder, ApprovalDecision, ApprovalManager};
use crate::registry::DEFAULT_MAX_RESULT_SIZE;
use crate::tools::process_registry::ProcessManager;

// ---------------------------------------------------------------------------
// TerminalHandler
// ---------------------------------------------------------------------------

/// Tool for executing terminal commands via an injected backend.
pub struct TerminalHandler {
    backend: std::sync::Arc<dyn TerminalBackend>,
    approval: ApprovalManager,
    processes: Option<std::sync::Arc<ProcessManager>>,
}

impl TerminalHandler {
    pub fn new(backend: std::sync::Arc<dyn TerminalBackend>) -> Self {
        Self {
            backend,
            approval: ApprovalManager::new(),
            processes: None,
        }
    }

    /// Background commands of this terminal become processes of `manager`.
    pub fn with_processes(mut self, manager: std::sync::Arc<ProcessManager>) -> Self {
        self.processes = Some(manager);
        self
    }

    /// A terminal whose "Always allow" rules live in `home`, not in the Hermes
    /// home of the process: a test must not touch the home of the user.
    #[cfg(test)]
    fn with_approval_home(mut self, home: &std::path::Path) -> Self {
        self.approval = ApprovalManager::with_home(home);
        self
    }
}

/// Keep head and tail of a long text and save the whole of it to a file. The
/// registry truncates results only, not errors, and saves nothing.
fn bounded(text: String) -> String {
    if text.len() <= DEFAULT_MAX_RESULT_SIZE {
        return text;
    }
    let mut capture = OutputCapture::new(
        DEFAULT_MAX_RESULT_SIZE,
        Some(hermes_config::hermes_home().join("cache/terminal")),
    );
    capture.push(text.as_bytes());
    capture.finish()
}

#[async_trait]
impl ToolHandler for TerminalHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let command = params
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'command' parameter".into()))?;

        // A backend that runs the command elsewhere (Docker, SSH, ...) cannot get the
        // kernel write ban, so in a read-only turn the command must not start at all.
        if hermes_core::read_only::commands_are_read_only() && !self.backend.can_restrict_writes() {
            return Err(ToolError::ExecutionFailed(
                "terminal is not available in plan mode with this terminal backend".into(),
            ));
        }

        // Local models fill optional parameters with "": treat empty or blank as not given
        // (the Python reference does the same with `if workdir:`).
        let workdir = params
            .get("workdir")
            .and_then(|v| v.as_str())
            .filter(|w| !w.trim().is_empty());

        match self.approval.check_approval(command) {
            ApprovalDecision::Denied => {
                return Err(ToolError::ExecutionFailed(format!(
                    "Command denied by security policy: {}",
                    command
                )));
            }
            ApprovalDecision::RequiresConfirmation => {
                let reason = self
                    .approval
                    .confirmation_reason(command)
                    .unwrap_or("run shell command");
                // "Always allow" is a rule of the folder where the command runs.
                self.approval
                    .approve_in_folder(command, reason, &call_folder(workdir))
                    .await
                    .map_err(ToolError::ExecutionFailed)?;
            }
            ApprovalDecision::Approved => {}
        }

        let timeout = params.get("timeout").and_then(|v| v.as_u64());

        let background = params
            .get("background")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let pty = params.get("pty").and_then(|v| v.as_bool()).unwrap_or(false);

        let result = self
            .backend
            .execute_command(command, timeout, workdir, background, pty)
            .await;
        let mut hint = String::new();
        if let Some(processes) = &self.processes {
            for job in self.backend.take_background_jobs() {
                // The job of a parallel call can be in the list too.
                let is_ours = job.command == command;
                let name = processes.adopt(job).await.name;
                if is_ours {
                    hint = format!(
                        "\nIt is process {name}. To wait for its end, call process_registry \
                         {{\"action\":\"wait\",\"name\":\"{name}\"}} one time instead of repeated checks."
                    );
                }
            }
        }
        match result {
            Ok(output) => Ok(bounded(format_command_output(&output)) + &hint),
            Err(e) => Err(ToolError::ExecutionFailed(bounded(e.to_string()))),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "command".into(),
            json!({
                "type": "string",
                "description": "The command to execute"
            }),
        );
        props.insert(
            "timeout".into(),
            json!({
                "type": "integer",
                "description": "Timeout in seconds. Without it the configured limit applies (terminal.timeout, 120 by default)"
            }),
        );
        props.insert(
            "workdir".into(),
            json!({
                "type": "string",
                "description": "Working directory for the command"
            }),
        );
        props.insert(
            "background".into(),
            json!({
                "type": "boolean",
                "description": "Run command in background (default: false). It becomes process bg-<pid> of process_registry: wait for its end with action wait, read it with action output, stop it with action stop",
                "default": false
            }),
        );
        props.insert(
            "pty".into(),
            json!({
                "type": "boolean",
                "description": "Run command in PTY mode for interactive programs (default: false)",
                "default": false
            }),
        );

        tool_schema(
            "terminal",
            "Execute a terminal command. Returns stdout, stderr, and exit code.",
            JsonSchema::object(props, vec!["command".into()]),
        )
    }
}

/// Format command output for display.
fn format_command_output(output: &CommandOutput) -> String {
    let mut result = String::new();
    if !output.stdout.is_empty() {
        result.push_str(&output.stdout);
    }
    if !output.stderr.is_empty() {
        if !result.is_empty() {
            result.push_str("\n--- STDERR ---\n");
        }
        result.push_str(&output.stderr);
    }
    if output.exit_code != 0 {
        result.push_str(&format!("\n[exit code: {}]", output.exit_code));
    }
    if result.is_empty() {
        result = format!("[exit code: {}]", output.exit_code);
    }
    result
}

// ---------------------------------------------------------------------------
// ProcessHandler
// ---------------------------------------------------------------------------

/// Backend trait for process management operations.
#[async_trait]
pub trait ProcessBackend: Send + Sync {
    /// List all background processes.
    async fn list_processes(&self) -> Result<String, ToolError>;
    /// Poll a process for output (non-blocking).
    async fn poll_process(&self, pid: &str) -> Result<String, ToolError>;
    /// Wait for a process to complete and return its full output.
    async fn wait_process(&self, pid: &str, timeout: Option<u64>) -> Result<String, ToolError>;
    /// Kill a background process.
    async fn kill_process(&self, pid: &str) -> Result<String, ToolError>;
    /// Write stdin to a running process.
    async fn write_stdin(&self, pid: &str, data: &str) -> Result<String, ToolError>;
    /// Submit input to a process and get output.
    async fn submit_process(&self, pid: &str, input: &str) -> Result<String, ToolError>;
    /// Close stdin of a process.
    async fn close_process(&self, pid: &str) -> Result<String, ToolError>;
}

/// Tool for managing background processes.
pub struct ProcessHandler {
    backend: std::sync::Arc<dyn ProcessBackend>,
}

impl ProcessHandler {
    pub fn new(backend: std::sync::Arc<dyn ProcessBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for ProcessHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'action' parameter".into()))?;

        match action {
            "list" => self.backend.list_processes().await,
            "poll" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                self.backend.poll_process(pid).await
            }
            "wait" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                let timeout = params.get("timeout").and_then(|v| v.as_u64());
                self.backend.wait_process(pid, timeout).await
            }
            "kill" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                self.backend.kill_process(pid).await
            }
            "write" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                let data = params
                    .get("data")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'data' parameter".into()))?;
                self.backend.write_stdin(pid, data).await
            }
            "submit" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                let input = params
                    .get("input")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'input' parameter".into()))?;
                self.backend.submit_process(pid, input).await
            }
            "close" => {
                let pid = params
                    .get("pid")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'pid' parameter".into()))?;
                self.backend.close_process(pid).await
            }
            other => Err(ToolError::InvalidParams(format!(
                "Unknown action: {}",
                other
            ))),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "action".into(),
            json!({
                "type": "string",
                "description": "Action to perform: list, poll, wait, kill, write, submit, close",
                "enum": ["list", "poll", "wait", "kill", "write", "submit", "close"]
            }),
        );
        props.insert(
            "pid".into(),
            json!({
                "type": "string",
                "description": "Process ID (required for all actions except 'list')"
            }),
        );
        props.insert(
            "timeout".into(),
            json!({
                "type": "integer",
                "description": "Timeout in milliseconds for 'wait' action"
            }),
        );
        props.insert(
            "data".into(),
            json!({
                "type": "string",
                "description": "Data to write to process stdin (for 'write' action)"
            }),
        );
        props.insert(
            "input".into(),
            json!({
                "type": "string",
                "description": "Input to submit to the process (for 'submit' action)"
            }),
        );

        tool_schema(
            "process",
            "Manage background processes: list, poll output, wait for completion, kill, write to stdin, or close.",
            JsonSchema::object(props, vec!["action".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::{set_approval_backend, ApprovalBackend, ApprovalChoice, ApprovalRequest};
    use hermes_core::AgentError;

    struct MockBackend;
    #[async_trait]
    impl TerminalBackend for MockBackend {
        async fn execute_command(
            &self,
            cmd: &str,
            _timeout: Option<u64>,
            _workdir: Option<&str>,
            _bg: bool,
            _pty: bool,
        ) -> Result<CommandOutput, AgentError> {
            Ok(CommandOutput {
                exit_code: 0,
                stdout: format!("output of: {}", cmd),
                stderr: String::new(),
            })
        }
        async fn read_file(
            &self,
            _path: &str,
            _offset: Option<u64>,
            _limit: Option<u64>,
        ) -> Result<String, AgentError> {
            Ok(String::new())
        }
        async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
            Ok(())
        }
        async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
            Ok(true)
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the lock keeps HERMES_HOME for this test until it ends
    async fn a_background_command_is_managed_by_the_process_tool() {
        use crate::tools::process_registry::{ProcessManager, ProcessRegistryHandler};

        /// The next test of this binary must not get the folder of this one, which is gone.
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(home) => std::env::set_var("HERMES_HOME", home),
                    None => std::env::remove_var("HERMES_HOME"),
                }
            }
        }

        let _env = hermes_config::managed_gateway::test_lock::lock();
        let home = tempfile::tempdir().unwrap();
        let _restore = Restore(std::env::var_os("HERMES_HOME"));
        std::env::set_var("HERMES_HOME", home.path());
        let manager = std::sync::Arc::new(ProcessManager::new());
        let terminal = TerminalHandler::new(std::sync::Arc::new(
            hermes_environments::LocalBackend::default(),
        ))
        .with_processes(manager.clone());
        let processes = ProcessRegistryHandler::new(manager);

        let started = terminal
            .execute(serde_json::json!({"command": "echo alive; sleep 30", "background": true}))
            .await
            .unwrap();
        let pid = started
            .rsplit("pid: ")
            .next()
            .and_then(|s| s.split(')').next())
            .unwrap_or_default();
        let name = format!("bg-{pid}");

        let mut output = String::new();
        for _ in 0..100 {
            output = processes
                .execute(serde_json::json!({"action": "output", "name": name}))
                .await
                .unwrap_or_else(|e| e.to_string());
            if output.contains("alive") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(output.contains("alive"), "{output}");
        // The model learns the way to wait from the result itself.
        let hint = format!(r#"{{"action":"wait","name":"{name}"}}"#);
        assert!(started.contains(&hint), "{started}");

        let stopped = processes
            .execute(serde_json::json!({"action": "stop", "name": name, "timeout": 1}))
            .await
            .unwrap();
        assert!(stopped.contains("topped"), "{stopped}");
    }

    /// Records the `workdir` argument of every `execute_command` call.
    struct WorkdirRecorder {
        seen: std::sync::Mutex<Vec<Option<String>>>,
    }
    #[async_trait]
    impl TerminalBackend for WorkdirRecorder {
        async fn execute_command(
            &self,
            _cmd: &str,
            _timeout: Option<u64>,
            workdir: Option<&str>,
            _bg: bool,
            _pty: bool,
        ) -> Result<CommandOutput, AgentError> {
            self.seen.lock().unwrap().push(workdir.map(str::to_string));
            Ok(CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        async fn read_file(
            &self,
            _path: &str,
            _offset: Option<u64>,
            _limit: Option<u64>,
        ) -> Result<String, AgentError> {
            Ok(String::new())
        }
        async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
            Ok(())
        }
        async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
            Ok(true)
        }
    }

    #[tokio::test]
    async fn test_terminal_empty_workdir_is_not_given() {
        let backend = std::sync::Arc::new(WorkdirRecorder {
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let handler = TerminalHandler::new(backend.clone());
        for workdir in ["", "  ", "/tmp"] {
            handler
                .execute(json!({"command": "echo hi", "workdir": workdir}))
                .await
                .unwrap();
        }
        handler
            .execute(json!({"command": "echo hi"}))
            .await
            .unwrap();
        assert_eq!(
            *backend.seen.lock().unwrap(),
            vec![None, None, Some("/tmp".to_string()), None]
        );
    }

    #[tokio::test]
    async fn test_terminal_handler_schema() {
        let handler = TerminalHandler::new(std::sync::Arc::new(MockBackend));
        let schema = handler.schema();
        assert_eq!(schema.name, "terminal");
    }

    /// Every backend counts `timeout` in seconds; without it the configured limit applies.
    #[test]
    fn test_terminal_schema_timeout_is_in_seconds() {
        let handler = TerminalHandler::new(std::sync::Arc::new(MockBackend));
        let schema = handler.schema();
        let properties = schema.parameters.properties.expect("properties");
        assert_eq!(
            properties["timeout"]["description"],
            "Timeout in seconds. Without it the configured limit applies (terminal.timeout, 120 by default)"
        );
    }

    #[tokio::test]
    async fn test_terminal_handler_execute() {
        let handler = TerminalHandler::new(std::sync::Arc::new(MockBackend));
        let result = handler
            .execute(json!({"command": "echo hello"}))
            .await
            .unwrap();
        assert!(result.contains("echo hello"));
    }

    #[test]
    fn test_format_command_output() {
        let output = CommandOutput {
            exit_code: 0,
            stdout: "hello".to_string(),
            stderr: String::new(),
        };
        assert_eq!(format_command_output(&output), "hello");

        let output_with_stderr = CommandOutput {
            exit_code: 1,
            stdout: "out".to_string(),
            stderr: "err".to_string(),
        };
        let formatted = format_command_output(&output_with_stderr);
        assert!(formatted.contains("out"));
        assert!(formatted.contains("err"));
        assert!(formatted.contains("exit code: 1"));
    }

    /// A PTY command that failed with 7 reaches the model with that code at the end.
    #[test]
    fn test_format_command_output_ends_with_the_exit_code() {
        let output = CommandOutput {
            exit_code: 7,
            stdout: "partial".to_string(),
            stderr: String::new(),
        };
        assert!(format_command_output(&output).ends_with("[exit code: 7]"));
        let silent = CommandOutput {
            exit_code: 7,
            stdout: String::new(),
            stderr: String::new(),
        };
        assert!(format_command_output(&silent).ends_with("[exit code: 7]"));
    }

    /// Counts `execute_command` calls; `restrict` is what it says about itself.
    struct CountingBackend {
        calls: std::sync::atomic::AtomicUsize,
        restrict: bool,
    }
    #[async_trait]
    impl TerminalBackend for CountingBackend {
        async fn execute_command(
            &self,
            _cmd: &str,
            _timeout: Option<u64>,
            _workdir: Option<&str>,
            _bg: bool,
            _pty: bool,
        ) -> Result<CommandOutput, AgentError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(CommandOutput {
                exit_code: 0,
                stdout: "ran".into(),
                stderr: String::new(),
            })
        }
        async fn read_file(
            &self,
            _path: &str,
            _offset: Option<u64>,
            _limit: Option<u64>,
        ) -> Result<String, AgentError> {
            Ok(String::new())
        }
        async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
            Ok(())
        }
        async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
            Ok(true)
        }
        fn can_restrict_writes(&self) -> bool {
            self.restrict
        }
    }

    fn counting(restrict: bool) -> std::sync::Arc<CountingBackend> {
        std::sync::Arc::new(CountingBackend {
            calls: std::sync::atomic::AtomicUsize::new(0),
            restrict,
        })
    }

    #[tokio::test]
    async fn read_only_turn_refuses_a_backend_that_cannot_restrict_writes() {
        let backend = counting(false);
        let handler = TerminalHandler::new(backend.clone());
        let err = hermes_core::read_only::READ_ONLY_COMMANDS
            .scope(true, handler.execute(json!({"command": "echo hi > f"})))
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("terminal is not available in plan mode with this terminal backend"),
            "{err}"
        );
        assert_eq!(backend.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn read_only_turn_runs_a_backend_that_can_restrict_writes() {
        let backend = counting(true);
        let handler = TerminalHandler::new(backend.clone());
        let out = hermes_core::read_only::READ_ONLY_COMMANDS
            .scope(true, handler.execute(json!({"command": "ls"})))
            .await
            .unwrap();
        assert_eq!(out, "ran");
        assert_eq!(backend.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_ordinary_turn_runs_any_backend() {
        let backend = counting(false);
        let handler = TerminalHandler::new(backend.clone());
        handler.execute(json!({"command": "ls"})).await.unwrap();
        hermes_core::read_only::READ_ONLY_COMMANDS
            .scope(false, handler.execute(json!({"command": "ls"})))
            .await
            .unwrap();
        assert_eq!(backend.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// The approval backend is process-wide: tests that install one take turns.
    use crate::approval::TEST_TURN as APPROVAL_LOCK;

    /// Answers every question with `answer`, or never when it is `None`, and
    /// records the reason it was shown and the folder of the command.
    struct ScriptedApproval {
        answer: Option<ApprovalChoice>,
        asked: tokio::sync::Notify,
        descriptions: std::sync::Mutex<Vec<String>>,
        folders: std::sync::Mutex<Vec<std::path::PathBuf>>,
    }

    #[async_trait]
    impl ApprovalBackend for ScriptedApproval {
        async fn confirm(&self, request: &ApprovalRequest) -> ApprovalChoice {
            self.descriptions
                .lock()
                .unwrap()
                .push(request.description.clone());
            self.folders.lock().unwrap().push(request.folder.clone());
            self.asked.notify_one();
            match &self.answer {
                Some(answer) => answer.clone(),
                None => std::future::pending().await,
            }
        }
    }

    /// Holds the installed backend; removes it again when the test ends.
    struct InstalledApproval {
        approval: std::sync::Arc<ScriptedApproval>,
        _turn: tokio::sync::MutexGuard<'static, ()>,
    }

    impl Drop for InstalledApproval {
        fn drop(&mut self) {
            set_approval_backend(None);
        }
    }

    async fn install_approval(answer: Option<ApprovalChoice>) -> InstalledApproval {
        let turn = APPROVAL_LOCK.lock().await;
        let approval = std::sync::Arc::new(ScriptedApproval {
            answer,
            asked: tokio::sync::Notify::new(),
            descriptions: std::sync::Mutex::new(Vec::new()),
            folders: std::sync::Mutex::new(Vec::new()),
        });
        set_approval_backend(Some(approval.clone()));
        InstalledApproval {
            approval,
            _turn: turn,
        }
    }

    /// A terminal over `backend` whose rules live in a temp home, kept alive by
    /// the returned folder. A terminal made by `TerminalHandler::new` reads the
    /// Hermes home of the user when the question has a rule to look for.
    fn asking_handler(
        backend: std::sync::Arc<CountingBackend>,
    ) -> (tempfile::TempDir, TerminalHandler) {
        let home = tempfile::tempdir().unwrap();
        let handler = TerminalHandler::new(backend).with_approval_home(home.path());
        (home, handler)
    }

    #[tokio::test]
    async fn the_question_names_the_workdir_of_the_call_as_the_folder() {
        let installed = install_approval(Some(ApprovalChoice::Once)).await;
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().canonicalize().unwrap();
        let (_home, handler) = asking_handler(counting(true));
        handler
            .execute(json!({"command": "rm -r build", "workdir": work}))
            .await
            .unwrap();
        // Without a workdir the command runs where the process is.
        handler
            .execute(json!({"command": "rm -r build", "workdir": "  "}))
            .await
            .unwrap();
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(*installed.approval.folders.lock().unwrap(), [work, here]);
    }

    #[tokio::test]
    async fn a_confirmed_command_runs_and_the_dialog_shows_the_pattern_reason() {
        let installed = install_approval(Some(ApprovalChoice::Once)).await;
        let backend = counting(true);
        let (_home, handler) = asking_handler(backend.clone());
        let out = handler
            .execute(json!({"command": "rm -r build"}))
            .await
            .unwrap();
        assert_eq!(out, "ran");
        assert_eq!(backend.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            *installed.approval.descriptions.lock().unwrap(),
            ["recursive delete"]
        );
    }

    #[tokio::test]
    async fn a_timed_out_question_never_runs_the_command() {
        let _installed = install_approval(Some(ApprovalChoice::TimedOut)).await;
        let backend = counting(true);
        let (_home, handler) = asking_handler(backend.clone());
        let err = handler
            .execute(json!({"command": "sudo ls"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("NOT run"), "{err}");
        assert!(err.contains("nobody answered"), "{err}");
        assert!(!err.contains("denied by user"), "{err}");
        assert_eq!(backend.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_refused_question_says_denied_by_user_and_never_runs_the_command() {
        let _installed = install_approval(Some(ApprovalChoice::Deny)).await;
        let backend = counting(true);
        let (_home, handler) = asking_handler(backend.clone());
        let err = handler
            .execute(json!({"command": "sudo ls"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("denied by user"), "{err}");
        assert_eq!(backend.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_unavailable_question_never_runs_the_command_and_is_no_refusal() {
        let _installed = install_approval(Some(ApprovalChoice::Unavailable)).await;
        let backend = counting(true);
        let (_home, handler) = asking_handler(backend.clone());
        let err = handler
            .execute(json!({"command": "sudo ls"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("NOT run"), "{err}");
        assert!(err.contains("not a refusal by the user"), "{err}");
        assert!(!err.contains("denied by user"), "{err}");
        assert_eq!(backend.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_interrupt_during_the_question_never_runs_the_command() {
        let installed = install_approval(None).await;
        let backend = counting(true);
        let (_home, handler) = asking_handler(backend.clone());
        let cancel = hermes_core::tool_cancel::CancellationToken::new();
        let run = hermes_core::tool_cancel::TOOL_CANCEL.scope(
            cancel.clone(),
            handler.execute(json!({"command": "sudo ls"})),
        );
        let interrupt = async {
            installed.approval.asked.notified().await;
            cancel.cancel();
        };
        // The timeout only stops a hang when the question ignores the interrupt.
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(run, interrupt)
        })
        .await
        .expect("the interrupt must end the question");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("interrupted"), "{err}");
        assert!(err.contains("NOT run"), "{err}");
        assert_eq!(backend.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
}
