//! Process registry — spawn, manage, and monitor background processes.
//!
//! This module provides the `process_registry` tool that the LLM invokes to:
//! - **spawn**: Start a background process with stdout/stderr capture
//! - **list**: List all tracked processes with status
//! - **status**: Get detailed status of a specific process
//! - **wait**: Block until a process ends, the given time is over, or the user interrupts
//! - **output**: Retrieve captured stdout/stderr (ring buffer, default 10MB)
//! - **stop**: Gracefully terminate a process (SIGTERM → timeout → SIGKILL)
//! - **restart**: Stop then re-spawn a process
//!
//! Architecture:
//! ```text
//!   LLM → process_registry tool → ProcessManager
//!                                    ↓
//!                              tokio::process::Command
//!                              ↓              ↓
//!                          stdout ring    stderr ring
//! ```
//!
//! Processes are tracked in-memory with optional persistence to
//! `~/.hermes/processes.json` for recovery after restart.

use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::task::AbortHandle;

use hermes_core::tool_cancel::DRAIN;
use hermes_core::{tool_schema, BackgroundJob, JsonSchema, ToolError, ToolHandler, ToolSchema};

// ---------------------------------------------------------------------------
// Ring buffer for captured output
// ---------------------------------------------------------------------------

/// Fixed-capacity ring buffer for process output capture.
#[derive(Debug, Clone)]
struct RingBuffer {
    data: Vec<u8>,
    capacity: usize,
    /// Write position (wraps around).
    write_pos: usize,
    /// Total bytes written (may exceed capacity).
    total_written: usize,
}

impl RingBuffer {
    fn new(capacity: usize) -> Self {
        Self {
            data: vec![0u8; capacity],
            capacity,
            write_pos: 0,
            total_written: 0,
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.data[self.write_pos] = b;
            self.write_pos = (self.write_pos + 1) % self.capacity;
            self.total_written += 1;
        }
    }

    /// Read the buffer contents in order (oldest to newest).
    fn read_all(&self) -> Vec<u8> {
        if self.total_written <= self.capacity {
            self.data[..self.total_written].to_vec()
        } else {
            // Buffer has wrapped: read from write_pos to end, then start to write_pos
            let mut result = Vec::with_capacity(self.capacity);
            result.extend_from_slice(&self.data[self.write_pos..]);
            result.extend_from_slice(&self.data[..self.write_pos]);
            result
        }
    }

    /// Read as UTF-8 string, replacing invalid sequences.
    fn read_string(&self) -> String {
        String::from_utf8_lossy(&self.read_all()).to_string()
    }

    /// Read the last N bytes.
    fn tail(&self, n: usize) -> String {
        let all = self.read_all();
        let start = all.len().saturating_sub(n);
        String::from_utf8_lossy(&all[start..]).to_string()
    }

    fn total_bytes(&self) -> usize {
        self.total_written
    }
}

// ---------------------------------------------------------------------------
// Process entry
// ---------------------------------------------------------------------------

/// Status of a managed process.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProcessStatus {
    Running,
    Stopped,
    Failed,
    /// Process exited normally.
    Exited,
}

/// Metadata for a managed process.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub name: String,
    pub pid: u32,
    pub command: String,
    pub args: Vec<String>,
    pub working_dir: Option<String>,
    pub status: ProcessStatus,
    pub exit_code: Option<i32>,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub stopped_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Where the output of a process is.
enum Captured {
    /// Spawned by the registry: both streams are read into memory.
    Rings {
        stdout: Arc<Mutex<RingBuffer>>,
        stderr: Arc<Mutex<RingBuffer>>,
        /// The tasks that fill the rings: each one ends when its stream closes.
        readers: Vec<AbortHandle>,
    },
    /// Adopted from a terminal backend: both streams go to this file.
    Log(PathBuf),
}

impl Captured {
    /// The rings still get output.
    fn is_read(&self) -> bool {
        match self {
            Captured::Rings { readers, .. } => readers.iter().any(|r| !r.is_finished()),
            Captured::Log(_) => false,
        }
    }
}

/// How [`ProcessManager::wait`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitEnd {
    /// The process is over.
    Ended,
    /// The time to wait is over, the process runs on.
    WindowOver,
    /// The user interrupted the turn, the process runs on.
    Interrupted,
}

/// Internal state for a running process.
struct ManagedProcess {
    info: ProcessInfo,
    child: Option<tokio::process::Child>,
    output: Captured,
}

impl Drop for ManagedProcess {
    /// A process that the registry spawned ends with it, together with all that
    /// the process started. An adopted background command lives on.
    fn drop(&mut self) {
        #[cfg(unix)]
        if matches!(self.output, Captured::Rings { .. })
            && self.child.is_some()
            && self.info.status == ProcessStatus::Running
        {
            hermes_core::tool_cancel::kill_group(Some(self.info.pid));
        }
    }
}

// ---------------------------------------------------------------------------
// ProcessManager
// ---------------------------------------------------------------------------

/// Default ring buffer capacity: 10 MB.
const DEFAULT_BUFFER_CAPACITY: usize = 10 * 1024 * 1024;

/// The action `wait` without a `timeout`, as in the Python original.
const DEFAULT_WAIT_SECS: u64 = 180;

/// Pause between two looks at a process during a wait.
const WAIT_STEP: Duration = Duration::from_millis(100);

/// Bytes at the end of each stream that the action `wait` returns.
const WAIT_TAIL: usize = 2000;

/// Manages background processes with output capture.
pub struct ProcessManager {
    processes: Arc<Mutex<HashMap<String, ManagedProcess>>>,
    buffer_capacity: usize,
}

impl ProcessManager {
    pub fn new() -> Self {
        Self {
            processes: Arc::new(Mutex::new(HashMap::new())),
            buffer_capacity: DEFAULT_BUFFER_CAPACITY,
        }
    }

    pub fn with_buffer_capacity(mut self, capacity: usize) -> Self {
        self.buffer_capacity = capacity;
        self
    }

    /// Spawn a new background process.
    pub async fn spawn(
        &self,
        name: &str,
        command: &str,
        args: &[&str],
        working_dir: Option<&str>,
        env_vars: Option<&HashMap<String, String>>,
    ) -> Result<ProcessInfo, ToolError> {
        let mut procs = self.processes.lock().await;

        // Check if a process with this name is already running
        if let Some(existing) = procs.get(name) {
            if existing.info.status == ProcessStatus::Running {
                return Err(ToolError::ExecutionFailed(format!(
                    "Process '{}' is already running (PID {})",
                    name, existing.info.pid
                )));
            }
        }

        let mut cmd = Command::new(command);
        // No stdin of ours (it is the terminal of the TUI), and a group of its own
        // so that `stop` reaches everything it starts.
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        hermes_core::tool_cancel::new_session(&mut cmd);

        if let Some(dir) = working_dir {
            cmd.current_dir(dir);
        }

        if let Some(env) = env_vars {
            for (k, v) in env {
                cmd.env(k, v);
            }
        }

        // After `env_vars`: what the caller passes on purpose stays.
        hermes_core::secret_env::scrub_secret_env(&mut cmd);
        hermes_core::agent_mark::mark_agent_process(&mut cmd);

        // In a read-only scope (`/plan`) the process gets the kernel write ban, or
        // it does not start.
        hermes_core::read_only::restrict(&mut cmd).map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to spawn '{}': {}", command, e))
        })?;

        let mut child = cmd.spawn().map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to spawn '{}': {}", command, e))
        })?;

        let pid = child.id().unwrap_or(0);

        let stdout_buf = Arc::new(Mutex::new(RingBuffer::new(self.buffer_capacity)));
        let stderr_buf = Arc::new(Mutex::new(RingBuffer::new(self.buffer_capacity)));

        // Spawn tasks to capture stdout and stderr
        let mut readers = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            let buf = stdout_buf.clone();
            readers.push(tokio::spawn(capture_output(stdout, buf)).abort_handle());
        }

        if let Some(stderr) = child.stderr.take() {
            let buf = stderr_buf.clone();
            readers.push(tokio::spawn(capture_output(stderr, buf)).abort_handle());
        }

        let info = ProcessInfo {
            name: name.to_string(),
            pid,
            command: command.to_string(),
            args: args.iter().map(|s| s.to_string()).collect(),
            working_dir: working_dir.map(|s| s.to_string()),
            status: ProcessStatus::Running,
            exit_code: None,
            started_at: chrono::Utc::now(),
            stopped_at: None,
        };

        let managed = ManagedProcess {
            info: info.clone(),
            child: Some(child),
            output: Captured::Rings {
                stdout: stdout_buf,
                stderr: stderr_buf,
                readers,
            },
        };

        procs.insert(name.to_string(), managed);
        tracing::info!(name = name, pid = pid, command = command, "Process spawned");

        Ok(info)
    }

    /// Take over a background command of a terminal backend, as `bg-<pid>`.
    pub async fn adopt(&self, job: BackgroundJob) -> ProcessInfo {
        let pid = job.child.id().unwrap_or(0);
        let info = ProcessInfo {
            name: format!("bg-{pid}"),
            pid,
            command: "sh".to_string(),
            args: vec!["-c".to_string(), job.command],
            working_dir: job.workdir,
            status: ProcessStatus::Running,
            exit_code: None,
            started_at: chrono::Utc::now(),
            stopped_at: None,
        };
        let managed = ManagedProcess {
            info: info.clone(),
            child: Some(job.child),
            output: Captured::Log(job.log),
        };
        self.processes
            .lock()
            .await
            .insert(info.name.clone(), managed);
        info
    }

    /// List all tracked processes (refreshes status).
    pub async fn list(&self) -> Vec<ProcessInfo> {
        let mut procs = self.processes.lock().await;
        let mut infos = Vec::new();

        for proc in procs.values_mut() {
            refresh_status(proc).await;
            infos.push(proc.info.clone());
        }

        infos
    }

    /// Get status of a specific process.
    pub async fn status(&self, name: &str) -> Option<ProcessInfo> {
        let mut procs = self.processes.lock().await;
        if let Some(proc) = procs.get_mut(name) {
            refresh_status(proc).await;
            Some(proc.info.clone())
        } else {
            None
        }
    }

    /// Wait until the process ends, for `window` at most. The end of the window and an
    /// interrupt of the turn end the wait only: the process runs on. The registry is
    /// free between two looks, so other calls reach it during the wait.
    pub async fn wait(
        &self,
        name: &str,
        window: Duration,
    ) -> Result<(WaitEnd, ProcessInfo), ToolError> {
        let cancel = hermes_core::tool_cancel::current_tool_cancel();
        let started = tokio::time::Instant::now();
        let mut ended_at = None;
        loop {
            let (info, is_read) = {
                let mut procs = self.processes.lock().await;
                let proc = procs.get_mut(name).ok_or_else(|| {
                    ToolError::ExecutionFailed(format!("No process named '{name}'"))
                })?;
                refresh_status(proc).await;
                (proc.info.clone(), proc.output.is_read())
            };
            let running = info.status == ProcessStatus::Running;
            if !running {
                // The last output can come after the exit. A child that the process left
                // behind keeps the streams open, so this time is limited.
                let ended = *ended_at.get_or_insert_with(tokio::time::Instant::now);
                if !is_read || ended.elapsed() >= DRAIN {
                    return Ok((WaitEnd::Ended, info));
                }
            } else if cancel.is_cancelled() {
                return Ok((WaitEnd::Interrupted, info));
            } else if started.elapsed() >= window {
                return Ok((WaitEnd::WindowOver, info));
            }
            tokio::select! {
                _ = cancel.cancelled(), if running => {}
                _ = tokio::time::sleep(WAIT_STEP) => {}
            }
        }
    }

    /// The last `max` bytes of stdout and of stderr. The log of an adopted command
    /// holds both streams, so its stderr is empty here.
    async fn tails(&self, name: &str, max: usize) -> Result<(String, String), ToolError> {
        let one_log = matches!(
            self.processes.lock().await.get(name).map(|p| &p.output),
            Some(Captured::Log(_))
        );
        let stdout = self.output(name, "stdout", Some(max)).await?;
        let stderr = if one_log {
            String::new()
        } else {
            self.output(name, "stderr", Some(max)).await?
        };
        Ok((stdout, stderr))
    }

    /// Get captured output for a process.
    pub async fn output(
        &self,
        name: &str,
        stream: &str,
        tail_bytes: Option<usize>,
    ) -> Result<String, ToolError> {
        let procs = self.processes.lock().await;
        let proc = procs
            .get(name)
            .ok_or_else(|| ToolError::ExecutionFailed(format!("No process named '{name}'")))?;

        let buf = match &proc.output {
            Captured::Log(path) => {
                return read_log(path, tail_bytes.unwrap_or(self.buffer_capacity)).await;
            }
            Captured::Rings { stderr, .. } if stream == "stderr" => stderr,
            Captured::Rings { stdout, .. } => stdout,
        };

        let buf = buf.lock().await;
        Ok(match tail_bytes {
            Some(n) => buf.tail(n),
            None => buf.read_string(),
        })
    }

    /// Gracefully stop a process: SIGTERM → wait → SIGKILL.
    pub async fn stop(&self, name: &str, timeout: Duration) -> Result<ProcessInfo, ToolError> {
        let mut procs = self.processes.lock().await;
        let proc = procs
            .get_mut(name)
            .ok_or_else(|| ToolError::ExecutionFailed(format!("No process named '{name}'")))?;

        if proc.info.status != ProcessStatus::Running {
            return Ok(proc.info.clone());
        }

        if let Some(ref mut child) = proc.child {
            // Try graceful shutdown first, for the whole group.
            #[cfg(unix)]
            hermes_core::tool_cancel::terminate_group(Some(proc.info.pid));
            #[cfg(not(unix))]
            {
                let _ = child.start_kill();
            }

            // Wait for graceful shutdown
            match tokio::time::timeout(timeout, child.wait()).await {
                Ok(Ok(status)) => {
                    proc.info.exit_code = status.code();
                    proc.info.status = ProcessStatus::Stopped;
                }
                Ok(Err(e)) => {
                    tracing::warn!(name = name, error = %e, "Error waiting for process");
                    proc.info.status = ProcessStatus::Failed;
                }
                Err(_) => {
                    // Timeout: force kill
                    tracing::warn!(
                        name = name,
                        "Process did not stop gracefully, sending SIGKILL"
                    );
                    let _ = child.kill().await;
                    if let Ok(status) = child.wait().await {
                        proc.info.exit_code = status.code();
                    }
                    proc.info.status = ProcessStatus::Stopped;
                }
            }
            // Members that ignored SIGTERM or outlived the leader.
            #[cfg(unix)]
            hermes_core::tool_cancel::kill_group(Some(proc.info.pid));
        }

        proc.info.stopped_at = Some(chrono::Utc::now());
        proc.child = None;

        tracing::info!(name = name, "Process stopped");
        Ok(proc.info.clone())
    }

    /// Remove a stopped process from the registry.
    pub async fn remove(&self, name: &str) -> bool {
        let mut procs = self.processes.lock().await;
        if let Some(proc) = procs.get(name) {
            if proc.info.status == ProcessStatus::Running {
                return false; // Don't remove running processes
            }
        }
        procs.remove(name).is_some()
    }

    /// Prepare the processes for an `exec` of this process. A background command of
    /// the terminal writes to a log file and lives on: it is listed in `kept`. A
    /// process whose output this process reads would lose its pipes, and `Drop`
    /// does not run at `exec`: it is stopped here, with a short grace time.
    pub async fn hand_over(&self) -> HandOver {
        let mut kept = Vec::new();
        let mut to_stop = Vec::new();
        {
            let mut procs = self.processes.lock().await;
            for (name, proc) in procs.iter_mut() {
                refresh_status(proc).await;
                if proc.info.status != ProcessStatus::Running {
                    continue;
                }
                match &proc.output {
                    Captured::Log(log) => kept.push(KeptCommand {
                        name: name.clone(),
                        pid: proc.info.pid,
                        command: proc
                            .info
                            .args
                            .last()
                            .cloned()
                            .unwrap_or_else(|| proc.info.command.clone()),
                        log: log.clone(),
                    }),
                    Captured::Rings { .. } => to_stop.push(name.clone()),
                }
            }
        }
        kept.sort_by(|a, b| a.name.cmp(&b.name));
        to_stop.sort();
        // The lock is free again: `stop` takes it for each process.
        let mut stopped = Vec::new();
        for name in to_stop {
            match self.stop(&name, Duration::from_secs(1)).await {
                Ok(_) => stopped.push(name),
                Err(e) => tracing::warn!(name = %name, error = %e, "A process did not stop"),
            }
        }
        HandOver { kept, stopped }
    }
}

/// A background command of the terminal that goes on after the `exec`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptCommand {
    pub name: String,
    pub pid: u32,
    pub command: String,
    pub log: PathBuf,
}

/// What [`ProcessManager::hand_over`] did, both lists sorted by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HandOver {
    /// Commands that run on.
    pub kept: Vec<KeptCommand>,
    /// Names of the processes that were stopped.
    pub stopped: Vec<String>,
}

impl Default for ProcessManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Refresh the status of a managed process by checking if it's still alive.
async fn refresh_status(proc: &mut ManagedProcess) {
    if proc.info.status != ProcessStatus::Running {
        return;
    }
    if let Some(ref mut child) = proc.child {
        match child.try_wait() {
            Ok(Some(status)) => {
                proc.info.exit_code = status.code();
                proc.info.status = if status.success() {
                    ProcessStatus::Exited
                } else {
                    ProcessStatus::Failed
                };
                proc.info.stopped_at = Some(chrono::Utc::now());
            }
            Ok(None) => {
                // Still running
            }
            Err(_) => {
                proc.info.status = ProcessStatus::Failed;
            }
        }
    } else {
        proc.info.status = ProcessStatus::Stopped;
    }
}

/// The last `max` bytes of a log file.
async fn read_log(path: &Path, max: usize) -> Result<String, ToolError> {
    let max = max as u64;
    let read = async {
        let mut file = tokio::fs::File::open(path).await?;
        let len = file.metadata().await?.len();
        file.seek(SeekFrom::Start(len.saturating_sub(max))).await?;
        let mut bytes = Vec::new();
        file.take(max).read_to_end(&mut bytes).await?;
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&bytes).into_owned())
    };
    read.await
        .map_err(|e| ToolError::ExecutionFailed(format!("Cannot read {}: {e}", path.display())))
}

/// Background task to capture output from a reader into a ring buffer.
async fn capture_output<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    buf: Arc<Mutex<RingBuffer>>,
) {
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break, // EOF
            Ok(n) => {
                let mut buf = buf.lock().await;
                buf.write(&chunk[..n]);
            }
            Err(_) => break,
        }
    }
}

// ---------------------------------------------------------------------------
// ProcessRegistryHandler — tool the LLM invokes
// ---------------------------------------------------------------------------

/// Tool handler for the process registry.
#[derive(Clone)]
pub struct ProcessRegistryHandler {
    manager: Arc<ProcessManager>,
}

impl ProcessRegistryHandler {
    pub fn new(manager: Arc<ProcessManager>) -> Self {
        Self { manager }
    }
}

impl Default for ProcessRegistryHandler {
    fn default() -> Self {
        Self::new(Arc::new(ProcessManager::new()))
    }
}

/// `K=v K2=v2 program args`, the variables in the order of their names, so that
/// the same call reads the same.
fn command_line(env: Option<&HashMap<String, String>>, program: &str, args: &[&str]) -> String {
    let mut words: Vec<String> = env
        .into_iter()
        .flatten()
        .map(|(name, value)| {
            if value.contains(char::is_whitespace) {
                format!("{name}='{value}'")
            } else {
                format!("{name}={value}")
            }
        })
        .collect();
    words.sort();
    words.push(program.to_owned());
    words.extend(args.iter().map(|arg| (*arg).to_owned()));
    words.join(" ")
}

#[async_trait]
impl ToolHandler for ProcessRegistryHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("list");

        match action {
            "spawn" | "start" => {
                let command = params
                    .get("command")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'command'".into()))?;

                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(command);

                let args: Vec<&str> = params
                    .get("args")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                    .unwrap_or_default();

                let working_dir = params.get("working_dir").and_then(|v| v.as_str());

                let env_vars: Option<HashMap<String, String>> =
                    params.get("env").and_then(|v| v.as_object()).map(|obj| {
                        obj.iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                            .collect()
                    });

                // The same question as `terminal`, over the whole command line,
                // with `env` as a shell writes it: it changes what runs.
                let line = command_line(env_vars.as_ref(), command, &args);
                crate::approval::guard_in(&line, working_dir).await?;

                let info = self
                    .manager
                    .spawn(name, command, &args, working_dir, env_vars.as_ref())
                    .await?;

                Ok(json!({
                    "status": "spawned",
                    "name": info.name,
                    "pid": info.pid,
                    "command": info.command,
                    "args": info.args,
                })
                .to_string())
            }

            "list" => {
                let processes = self.manager.list().await;
                let entries: Vec<Value> = processes
                    .iter()
                    .map(|p| {
                        json!({
                            "name": p.name,
                            "pid": p.pid,
                            "command": p.command,
                            "status": format!("{:?}", p.status).to_lowercase(),
                            "exit_code": p.exit_code,
                            "started_at": p.started_at.to_rfc3339(),
                        })
                    })
                    .collect();
                Ok(json!({"processes": entries, "count": entries.len()}).to_string())
            }

            "status" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name'".into()))?;

                match self.manager.status(name).await {
                    Some(info) => Ok(json!({
                        "name": info.name,
                        "pid": info.pid,
                        "command": info.command,
                        "status": format!("{:?}", info.status).to_lowercase(),
                        "exit_code": info.exit_code,
                        "started_at": info.started_at.to_rfc3339(),
                        "stopped_at": info.stopped_at.map(|t| t.to_rfc3339()),
                    })
                    .to_string()),
                    None => Err(ToolError::ExecutionFailed(format!(
                        "No process named '{name}'"
                    ))),
                }
            }

            "wait" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name'".into()))?;
                let secs = match params.get("timeout") {
                    None | Some(Value::Null) => DEFAULT_WAIT_SECS,
                    Some(v) => v.as_u64().filter(|secs| *secs > 0).ok_or_else(|| {
                        ToolError::InvalidParams(format!("timeout must be positive (got {v})"))
                    })?,
                };
                let tail = params
                    .get("tail")
                    .and_then(|v| v.as_u64())
                    .map_or(WAIT_TAIL, |n| n as usize);

                let (end, info) = self.manager.wait(name, Duration::from_secs(secs)).await?;
                let (output, stderr) = self.manager.tails(name, tail).await?;
                let (status, note) = match end {
                    WaitEnd::Ended => (format!("{:?}", info.status).to_lowercase(), None),
                    WaitEnd::WindowOver => (
                        "timeout".to_string(),
                        Some(format!(
                            "Wait window of {secs}s elapsed: the process is still running. \
                             This is not an error. Do other work, or wait again."
                        )),
                    ),
                    WaitEnd::Interrupted => (
                        "interrupted".to_string(),
                        Some("The user interrupted the wait. The process is still running.".into()),
                    ),
                };
                let mut result = json!({
                    "status": status,
                    "name": info.name,
                    "pid": info.pid,
                    "process_running": end != WaitEnd::Ended,
                    "exit_code": info.exit_code,
                    "output": output,
                });
                if !stderr.is_empty() {
                    result["stderr"] = stderr.into();
                }
                if let Some(note) = note {
                    result["note"] = note.into();
                }
                Ok(result.to_string())
            }

            "output" | "logs" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name'".into()))?;

                let stream = params
                    .get("stream")
                    .and_then(|v| v.as_str())
                    .unwrap_or("stdout");

                let tail = params
                    .get("tail")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize);

                let output = self.manager.output(name, stream, tail).await?;

                Ok(json!({
                    "name": name,
                    "stream": stream,
                    "output": output,
                    "length": output.len(),
                })
                .to_string())
            }

            "stop" | "kill" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name'".into()))?;

                let timeout_secs = params.get("timeout").and_then(|v| v.as_u64()).unwrap_or(5);

                let info = self
                    .manager
                    .stop(name, Duration::from_secs(timeout_secs))
                    .await?;

                Ok(json!({
                    "status": "stopped",
                    "name": info.name,
                    "pid": info.pid,
                    "exit_code": info.exit_code,
                })
                .to_string())
            }

            "restart" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name'".into()))?;

                // Get the original command info before stopping
                let original = self.manager.status(name).await.ok_or_else(|| {
                    ToolError::ExecutionFailed(format!("No process named '{name}'"))
                })?;

                // Stop the process
                self.manager.stop(name, Duration::from_secs(5)).await?;

                // Remove the old entry
                self.manager.remove(name).await;

                // Re-spawn with the same command
                let args_refs: Vec<&str> = original.args.iter().map(|s| s.as_str()).collect();
                let info = self
                    .manager
                    .spawn(
                        name,
                        &original.command,
                        &args_refs,
                        original.working_dir.as_deref(),
                        None,
                    )
                    .await?;

                Ok(json!({
                    "status": "restarted",
                    "name": info.name,
                    "pid": info.pid,
                    "command": info.command,
                })
                .to_string())
            }

            "remove" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name'".into()))?;

                if self.manager.remove(name).await {
                    Ok(json!({"status": "removed", "name": name}).to_string())
                } else {
                    Err(ToolError::ExecutionFailed(format!(
                        "Cannot remove '{}': still running or not found",
                        name
                    )))
                }
            }

            other => Err(ToolError::InvalidParams(format!(
                "Unknown action: '{other}'. Use: spawn, list, status, wait, output, stop, restart, remove"
            ))),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "action".into(),
            json!({
                "type": "string",
                "description": "Action to perform. 'wait' blocks until the process ends and returns its exit code and output: use it instead of repeated 'status' or 'output' calls",
                "enum": ["spawn", "list", "status", "wait", "output", "stop", "restart", "remove"],
                "default": "list"
            }),
        );
        props.insert(
            "name".into(),
            json!({
                "type": "string",
                "description": "Process name (identifier for tracking)"
            }),
        );
        props.insert(
            "command".into(),
            json!({
                "type": "string",
                "description": "Command to execute (required for 'spawn')"
            }),
        );
        props.insert(
            "args".into(),
            json!({
                "type": "array",
                "items": {"type": "string"},
                "description": "Command arguments"
            }),
        );
        props.insert(
            "working_dir".into(),
            json!({
                "type": "string",
                "description": "Working directory for the process"
            }),
        );
        props.insert(
            "env".into(),
            json!({
                "type": "object",
                "description": "Environment variables to set"
            }),
        );
        props.insert(
            "stream".into(),
            json!({
                "type": "string",
                "description": "Output stream to read: 'stdout' or 'stderr'",
                "enum": ["stdout", "stderr"],
                "default": "stdout"
            }),
        );
        props.insert(
            "tail".into(),
            json!({
                "type": "integer",
                "description": "Number of bytes to read from the end of the output buffer ('wait' returns 2000 by default)"
            }),
        );
        props.insert(
            "timeout".into(),
            json!({
                "type": "integer",
                "description": "Seconds. 'stop': time for a graceful stop (default: 5). 'wait': longest time to block (default: 180); the process runs on after it"
            }),
        );
        tool_schema(
            "process_registry",
            "Manage background processes: spawn with stdout/stderr capture, list running processes, \
             wait until a process ends, read output logs, gracefully stop (SIGTERM→SIGKILL), and restart. \
             Output is captured in a 10MB ring buffer per stream.",
            JsonSchema::object(props, vec![]),
        )
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- Ring buffer tests ---------------------------------------------------

    #[test]
    fn ring_buffer_basic_write_read() {
        let mut buf = RingBuffer::new(16);
        buf.write(b"hello");
        assert_eq!(buf.read_string(), "hello");
        assert_eq!(buf.total_bytes(), 5);
    }

    #[test]
    fn ring_buffer_wrap_around() {
        let mut buf = RingBuffer::new(8);
        buf.write(b"12345678"); // fills exactly
        buf.write(b"AB"); // wraps: overwrites positions 0,1
        let s = buf.read_string();
        assert_eq!(s, "345678AB");
    }

    #[test]
    fn ring_buffer_tail() {
        let mut buf = RingBuffer::new(32);
        buf.write(b"hello world this is a test");
        let tail = buf.tail(4);
        assert_eq!(tail, "test");
    }

    #[test]
    fn ring_buffer_empty() {
        let buf = RingBuffer::new(16);
        assert_eq!(buf.read_string(), "");
        assert_eq!(buf.total_bytes(), 0);
    }

    // -- ProcessManager tests ------------------------------------------------

    #[tokio::test]
    async fn spawn_and_list() {
        let mgr = ProcessManager::new().with_buffer_capacity(1024);
        let info = mgr
            .spawn("test-echo", "echo", &["hello"], None, None)
            .await
            .unwrap();
        assert_eq!(info.name, "test-echo");
        assert_eq!(info.command, "echo");
        assert!(info.pid > 0);

        // Give it a moment to finish
        tokio::time::sleep(Duration::from_millis(100)).await;

        let list = mgr.list().await;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "test-echo");
    }

    #[tokio::test]
    async fn spawn_captures_stdout() {
        let mgr = ProcessManager::new().with_buffer_capacity(1024);
        mgr.spawn("echo-test", "echo", &["captured output"], None, None)
            .await
            .unwrap();

        // Wait for process to finish and output to be captured
        tokio::time::sleep(Duration::from_millis(200)).await;

        let output = mgr.output("echo-test", "stdout", None).await.unwrap();
        assert!(output.contains("captured output"));
    }

    #[tokio::test]
    async fn spawn_duplicate_name_fails() {
        let mgr = ProcessManager::new().with_buffer_capacity(1024);
        // Use sleep to keep the process running
        mgr.spawn("dup", "sleep", &["10"], None, None)
            .await
            .unwrap();

        let err = mgr
            .spawn("dup", "echo", &["hi"], None, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already running"));

        // Cleanup
        mgr.stop("dup", Duration::from_millis(100)).await.ok();
    }

    #[tokio::test]
    async fn stop_process() {
        let mgr = ProcessManager::new().with_buffer_capacity(1024);
        mgr.spawn("sleeper", "sleep", &["60"], None, None)
            .await
            .unwrap();

        let info = mgr.stop("sleeper", Duration::from_secs(2)).await.unwrap();
        assert_eq!(info.status, ProcessStatus::Stopped);
        assert!(info.stopped_at.is_some());
    }

    /// Still running: present in `/proc` and not a zombie.
    #[cfg(target_os = "linux")]
    fn alive(pid: &str) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|stat| !stat.rsplit(") ").next().unwrap_or("").starts_with('Z'))
    }

    async fn output_line(mgr: &ProcessManager, name: &str) -> String {
        for _ in 0..100 {
            let output = mgr.output(name, "stdout", None).await.unwrap();
            if let Some((line, _)) = output.split_once('\n') {
                return line.to_string();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("process '{name}' printed no line");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn stop_and_drop_kill_the_children_of_the_process() {
        let mgr = ProcessManager::new().with_buffer_capacity(1024);
        let script = ["-c", "sleep 99 & echo $!; wait"];
        for name in ["stopped", "dropped"] {
            mgr.spawn(name, "sh", &script, None, None).await.unwrap();
        }
        let stopped = output_line(&mgr, "stopped").await;
        let dropped = output_line(&mgr, "dropped").await;

        mgr.stop("stopped", Duration::from_secs(2)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let survived_stop = alive(&stopped);
        drop(mgr);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let survived_drop = alive(&dropped);

        for pid in [&stopped, &dropped] {
            let _ = std::process::Command::new("kill").arg(pid).output();
        }
        assert!(!survived_stop, "a child of the stopped process lives");
        assert!(!survived_drop, "a child of the dropped process lives");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn spawned_process_does_not_read_our_stdin() {
        let mgr = ProcessManager::new().with_buffer_capacity(1024);
        mgr.spawn("probe", "readlink", &["/proc/self/fd/0"], None, None)
            .await
            .unwrap();

        assert_eq!(output_line(&mgr, "probe").await, "/dev/null");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawned_process_does_not_see_the_secrets_of_the_agent() {
        std::env::set_var("QA_PROBE_SPAWN_API_KEY", "leak-spawn");
        let mgr = ProcessManager::new().with_buffer_capacity(1024);
        let script = ["-c", "echo \"[$QA_PROBE_SPAWN_API_KEY]\""];
        mgr.spawn("probe", "sh", &script, None, None).await.unwrap();

        assert_eq!(output_line(&mgr, "probe").await, "[]");
    }

    #[tokio::test]
    async fn status_nonexistent() {
        let mgr = ProcessManager::new();
        assert!(mgr.status("nope").await.is_none());
    }

    #[tokio::test]
    async fn output_nonexistent() {
        let mgr = ProcessManager::new();
        let err = mgr.output("nope", "stdout", None).await.unwrap_err();
        assert!(err.to_string().contains("No process"));
    }

    #[tokio::test]
    async fn remove_stopped_process() {
        let mgr = ProcessManager::new().with_buffer_capacity(1024);
        mgr.spawn("rm-test", "echo", &["bye"], None, None)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Process should have exited
        let list = mgr.list().await;
        assert!(
            list[0].status == ProcessStatus::Exited || list[0].status == ProcessStatus::Running
        );

        // If still running, stop it first
        if list[0].status == ProcessStatus::Running {
            mgr.stop("rm-test", Duration::from_secs(1)).await.ok();
        }

        assert!(mgr.remove("rm-test").await);
        assert!(mgr.list().await.is_empty());
    }

    // -- Handler tests -------------------------------------------------------

    #[tokio::test]
    async fn a_dangerous_spawn_asks_and_does_not_start_after_a_deny() {
        use crate::approval::{set_approval_backend, DenyAll, HomeScope, TEST_TURN};

        let _turn = TEST_TURN.lock().await;
        // The question looks for a rule of the folder in the Hermes home: a temp one.
        let home = tempfile::tempdir().unwrap();
        let _env = HomeScope::set(home.path());
        let asked = Arc::new(DenyAll::default());
        set_approval_backend(Some(asked.clone()));
        let handler = ProcessRegistryHandler::default();
        // `echo` is harmless; the word `sudo` makes the command ask.
        let result = handler
            .execute(json!({"action": "spawn", "command": "echo", "args": ["sudo"]}))
            .await;
        set_approval_backend(None);
        assert!(result.is_err(), "the process started: {result:?}");
        assert_eq!(*asked.0.lock().unwrap(), ["echo sudo"]);
        assert!(handler.manager.list().await.is_empty());
    }

    #[tokio::test]
    async fn the_question_shows_and_checks_the_env_of_a_spawn() {
        use crate::approval::{set_approval_backend, DenyAll, HomeScope, TEST_TURN};

        let _turn = TEST_TURN.lock().await;
        let home = tempfile::tempdir().unwrap();
        let _env = HomeScope::set(home.path());
        let asked = Arc::new(DenyAll::default());
        set_approval_backend(Some(asked.clone()));
        let handler = ProcessRegistryHandler::default();
        let result = handler
            .execute(json!({
                "action": "spawn",
                "command": "true",
                "env": {"LD_PRELOAD": "/tmp/x.so"}
            }))
            .await;
        set_approval_backend(None);
        assert!(result.is_err(), "the process started: {result:?}");
        assert_eq!(*asked.0.lock().unwrap(), ["LD_PRELOAD=/tmp/x.so true"]);
        assert!(handler.manager.list().await.is_empty());
    }

    #[tokio::test]
    async fn handler_spawn_and_list() {
        let handler = ProcessRegistryHandler::default();

        let result = handler
            .execute(json!({
                "action": "spawn",
                "name": "h-echo",
                "command": "echo",
                "args": ["handler test"]
            }))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(v["status"], "spawned");
        assert_eq!(v["name"], "h-echo");

        tokio::time::sleep(Duration::from_millis(100)).await;

        let result = handler.execute(json!({"action": "list"})).await.unwrap();
        let v: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(v["count"], 1);
    }

    #[tokio::test]
    async fn handler_output() {
        let handler = ProcessRegistryHandler::default();

        handler
            .execute(json!({
                "action": "spawn",
                "name": "h-out",
                "command": "echo",
                "args": ["output test"]
            }))
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(200)).await;

        let result = handler
            .execute(json!({
                "action": "output",
                "name": "h-out"
            }))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&result).unwrap();
        assert!(v["output"].as_str().unwrap().contains("output test"));
    }

    /// Start `sh -c script` as process `name` through the handler.
    async fn start_script(handler: &ProcessRegistryHandler, name: &str, script: &str) {
        handler
            .execute(json!({
                "action": "spawn", "name": name, "command": "sh", "args": ["-c", script]
            }))
            .await
            .unwrap();
    }

    async fn wait_for(handler: &ProcessRegistryHandler, params: Value) -> Value {
        let result = handler.execute(params).await.unwrap();
        serde_json::from_str(&result).unwrap()
    }

    #[tokio::test]
    async fn wait_returns_the_exit_code_and_the_output_when_the_process_ends() {
        let handler = ProcessRegistryHandler::default();
        let script = "sleep 0.3; echo first; echo problem >&2; exit 3";
        start_script(&handler, "job", script).await;

        let v = wait_for(
            &handler,
            json!({"action": "wait", "name": "job", "timeout": 30}),
        )
        .await;

        assert_eq!(v["status"], "failed", "{v}");
        assert_eq!(v["exit_code"], 3);
        assert_eq!(v["process_running"], false);
        assert_eq!(v["output"], "first\n");
        assert_eq!(v["stderr"], "problem\n");
    }

    #[tokio::test]
    async fn wait_window_ends_and_the_process_goes_on() {
        let handler = ProcessRegistryHandler::default();
        start_script(&handler, "long", "echo started; exec sleep 60").await;
        output_line(&handler.manager, "long").await;

        let v = wait_for(
            &handler,
            json!({"action": "wait", "name": "long", "timeout": 1}),
        )
        .await;

        assert_eq!(v["status"], "timeout", "{v}");
        assert_eq!(v["process_running"], true);
        assert_eq!(v["output"], "started\n");
        let info = handler.manager.status("long").await.unwrap();
        assert_eq!(info.status, ProcessStatus::Running);
    }

    #[tokio::test]
    async fn an_interrupt_ends_the_wait_and_not_the_process() {
        use hermes_core::tool_cancel::{CancellationToken, TOOL_CANCEL};

        let handler = ProcessRegistryHandler::default();
        start_script(&handler, "long", "exec sleep 60").await;
        let cancel = CancellationToken::new();
        cancel.cancel();

        let params = json!({"action": "wait", "name": "long", "timeout": 30});
        let v = TOOL_CANCEL.scope(cancel, wait_for(&handler, params)).await;

        assert_eq!(v["status"], "interrupted", "{v}");
        let info = handler.manager.status("long").await.unwrap();
        assert_eq!(info.status, ProcessStatus::Running);
    }

    #[tokio::test]
    async fn wait_refuses_a_zero_timeout_and_an_unknown_name() {
        let handler = ProcessRegistryHandler::default();
        for (params, expected) in [
            (json!({"action": "wait"}), "Missing 'name'"),
            (json!({"action": "wait", "name": "nope"}), "No process"),
            (
                json!({"action": "wait", "name": "nope", "timeout": 0}),
                "timeout must be positive",
            ),
        ] {
            let err = handler.execute(params).await.unwrap_err().to_string();
            assert!(err.contains(expected), "{err}");
        }
    }

    #[tokio::test]
    async fn handler_invalid_action() {
        let handler = ProcessRegistryHandler::default();
        let err = handler
            .execute(json!({"action": "bogus"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Unknown action"));
    }

    #[tokio::test]
    async fn handler_spawn_missing_command() {
        let handler = ProcessRegistryHandler::default();
        let err = handler
            .execute(json!({"action": "spawn"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Missing 'command'"));
    }

    #[tokio::test]
    async fn handler_schema() {
        let handler = ProcessRegistryHandler::default();
        let schema = handler.schema();
        assert_eq!(schema.name, "process_registry");
        assert!(schema.description.contains("background processes"));
    }

    /// Spawn `sh -c script` as process `name`, wait until its stdout holds `after`
    /// (the write was tried and is over), and return the stderr text.
    #[cfg(target_os = "linux")]
    async fn run_writer(mgr: &ProcessManager, name: &str, script: &str, read_only: bool) -> String {
        let args = ["-c", script];
        let spawn = mgr.spawn(name, "sh", &args, None, None);
        if read_only {
            hermes_core::read_only::READ_ONLY_COMMANDS
                .scope(true, spawn)
                .await
        } else {
            spawn.await
        }
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let out = mgr.output(name, "stdout", None).await.unwrap();
            if out.contains("after") {
                return mgr.output(name, "stderr", None).await.unwrap();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "`{name}` never printed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_background_command_lives_on_and_a_read_process_stops() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("job.log");
        let mut command = Command::new("sleep");
        command.arg("60");
        let child = command.spawn().unwrap();
        let mgr = ProcessManager::new().with_buffer_capacity(1024);
        let adopted = mgr
            .adopt(BackgroundJob {
                command: "sleep 60".to_string(),
                workdir: None,
                log: log.clone(),
                child,
            })
            .await;
        let read = mgr
            .spawn("reader", "sleep", &["60"], None, None)
            .await
            .unwrap();

        let handed = mgr.hand_over().await;

        assert_eq!(
            handed.kept,
            vec![KeptCommand {
                name: adopted.name.clone(),
                pid: adopted.pid,
                command: "sleep 60".to_string(),
                log,
            }]
        );
        assert_eq!(handed.stopped, vec!["reader".to_string()]);
        let adopted_lives = alive(&adopted.pid.to_string());
        let read_lives = alive(&read.pid.to_string());
        // The test ends the adopted command itself.
        mgr.stop(&adopted.name, Duration::from_secs(2))
            .await
            .unwrap();
        assert!(adopted_lives, "the background command was stopped");
        assert!(!read_lives, "the read process still runs");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn read_only_spawn_writes_nothing() {
        if !hermes_core::read_only::is_supported() {
            eprintln!("skipped: the kernel of this machine has no Landlock");
            return;
        }
        let mgr = ProcessManager::new().with_buffer_capacity(4096);
        let free = tempfile::tempdir().unwrap();
        let script = |d: &std::path::Path| format!("echo x > '{}/new'; echo after", d.display());

        // Control: outside the scope the same process writes, so "after" means "tried".
        run_writer(&mgr, "free", &script(free.path()), false).await;
        assert!(free.path().join("new").exists());

        let dir = tempfile::tempdir().unwrap();
        let stderr = run_writer(&mgr, "locked", &script(dir.path()), true).await;
        assert!(stderr.contains("Permission denied"), "{stderr}");
        assert!(!dir.path().join("new").exists());
    }
}
