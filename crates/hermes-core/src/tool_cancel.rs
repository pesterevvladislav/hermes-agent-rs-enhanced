//! Cancel signal for one batch of tool calls, and a runner that stops a shell
//! command together with its whole process group.
//!
//! Tool handlers run inside `block_in_place(|| Handle::current().block_on(..))`,
//! so aborting the task that awaits them cannot stop a blocked command. The
//! command stops itself when it sees the signal of its batch.

use std::io;
use std::process::{Output, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
pub use tokio_util::sync::CancellationToken;

tokio::task_local! {
    /// One sticky token per batch of tool calls. A process-wide list of process
    /// groups would not do: sub-agents share the tool registry with their
    /// parent, so interrupting one agent would kill the commands of another.
    /// A task-local is also visible inside a nested `block_on` on the same thread.
    pub static TOOL_CANCEL: CancellationToken;
}

/// How long a command gets between SIGTERM and SIGKILL.
pub const KILL_GRACE: Duration = Duration::from_secs(2);

/// The token of the current batch of tool calls, or a fresh token that is never
/// cancelled when the caller runs outside any batch.
pub fn current_tool_cancel() -> CancellationToken {
    TOOL_CANCEL.try_with(Clone::clone).unwrap_or_default()
}

/// How [`run_command`] ended.
#[derive(Debug)]
pub enum CommandOutcome {
    /// The command ran to its end (any exit code).
    Finished(Output),
    /// The timeout expired; the process group was stopped.
    TimedOut,
    /// The cancel signal of the batch fired; the process group was stopped.
    Cancelled,
    /// The process could not be started.
    SpawnFailed(io::Error),
    /// Waiting for the process or reading its output failed.
    WaitFailed(io::Error),
}

/// Run a prepared command to its end, to the timeout, or to the cancel signal.
///
/// stdin is `/dev/null`, stdout and stderr are piped. On unix the child gets its
/// own session, so its pid is the id of its process group. On timeout or cancel
/// the group gets SIGTERM, then SIGKILL after [`KILL_GRACE`]. A command that
/// ends by itself kills nothing: `sh -c 'server >/dev/null 2>&1 &'` keeps its
/// server. In a read-only scope ([`crate::read_only`]) the command also gets the
/// kernel write ban, or it does not start (`SpawnFailed`).
pub async fn run_command(cmd: Command, timeout: Duration) -> CommandOutcome {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut outcome = run_command_streaming(
        cmd,
        timeout,
        &mut |bytes| stdout.extend_from_slice(bytes),
        &mut |bytes| stderr.extend_from_slice(bytes),
    )
    .await;
    if let CommandOutcome::Finished(output) = &mut outcome {
        output.stdout = stdout;
        output.stderr = stderr;
    }
    outcome
}

/// Receives the bytes of one output stream as they arrive.
pub type OutputSink<'a> = dyn FnMut(&[u8]) + Send + 'a;

/// How long the pipes are read after the end of a process.
pub const DRAIN: Duration = Duration::from_millis(500);

async fn pump(pipe: Option<impl AsyncRead + Unpin>, sink: &mut OutputSink<'_>) -> io::Result<()> {
    let Some(mut pipe) = pipe else {
        return Ok(());
    };
    let mut chunk = vec![0; 8192];
    loop {
        match pipe.read(&mut chunk).await? {
            0 => return Ok(()),
            read => sink(&chunk[..read]),
        }
    }
}

/// Like [`run_command`], but the output goes to the sinks while the command
/// runs, so a stopped command keeps what it has printed. `Finished` carries
/// empty `stdout` and `stderr`.
pub async fn run_command_streaming(
    mut cmd: Command,
    timeout: Duration,
    stdout: &mut OutputSink<'_>,
    stderr: &mut OutputSink<'_>,
) -> CommandOutcome {
    let cancel = current_tool_cancel();
    if cancel.is_cancelled() {
        return CommandOutcome::Cancelled;
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    new_session(&mut cmd);
    crate::secret_env::scrub_secret_env(&mut cmd);
    crate::agent_mark::mark_agent_process(&mut cmd);
    // In a read-only scope (`/plan`) the kernel refuses every file write of the
    // command and of its children. No restriction means no command.
    if let Err(e) = crate::read_only::restrict(&mut cmd) {
        return CommandOutcome::SpawnFailed(e);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return CommandOutcome::SpawnFailed(e),
    };
    #[cfg(unix)]
    let pid = child.id();

    let (out, err) = (child.stdout.take(), child.stderr.take());
    let run = async {
        tokio::try_join!(pump(out, stdout), pump(err, stderr), child.wait())
            .map(|(_, _, status)| status)
    };
    tokio::pin!(run);

    let stopped = tokio::select! {
        result = &mut run => {
            return match result {
                Ok(status) => CommandOutcome::Finished(Output {
                    status,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                }),
                Err(e) => CommandOutcome::WaitFailed(e),
            };
        }
        _ = tokio::time::sleep(timeout) => CommandOutcome::TimedOut,
        _ = cancel.cancelled() => CommandOutcome::Cancelled,
    };

    // Keep the child future alive during the grace time: dropping it kills only
    // the leader (kill_on_drop), not the processes it started.
    #[cfg(unix)]
    {
        signal_group(pid, libc::SIGTERM);
        let done = tokio::time::timeout(KILL_GRACE, &mut run).await.is_ok();
        // Also reaches members that ignored SIGTERM after the leader had left.
        signal_group(pid, libc::SIGKILL);
        if !done {
            let _ = tokio::time::timeout(DRAIN, &mut run).await;
        }
    }
    stopped
}

/// Start the child in a session of its own. A plain process group would make a
/// command that reads the terminal stop on SIGTTIN until the timeout.
#[cfg(unix)]
pub fn new_session(cmd: &mut Command) {
    // SAFETY: the closure runs between fork and exec and calls only `setsid`,
    // which is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Ask the process group led by `pid` to stop.
#[cfg(unix)]
pub fn terminate_group(pid: Option<u32>) {
    signal_group(pid, libc::SIGTERM);
}

/// Stop the process group led by `pid` for good.
#[cfg(unix)]
pub fn kill_group(pid: Option<u32>) {
    signal_group(pid, libc::SIGKILL);
}

/// Signal the process group led by `pid`. A group that is already gone (ESRCH)
/// is fine, so the result is ignored.
#[cfg(unix)]
fn signal_group(pid: Option<u32>, signal: libc::c_int) {
    let Some(pgid) = pid
        .and_then(|pid| libc::pid_t::try_from(pid).ok())
        .filter(|pgid| *pgid > 0)
    else {
        return;
    };
    // SAFETY: plain syscall; pgid is the positive pid of our own child.
    unsafe {
        libc::killpg(pgid, signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(script);
        cmd
    }

    #[test]
    fn current_tool_cancel_outside_a_batch_is_never_cancelled() {
        let token = current_tool_cancel();
        assert!(!token.is_cancelled());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn batch_token_is_visible_in_nested_block_on() {
        let token = CancellationToken::new();
        let seen = TOOL_CANCEL
            .scope(token.clone(), async {
                // The shape of the tool registry: sync handler, nested block_on.
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        let inner = current_tool_cancel();
                        token.cancel();
                        inner.is_cancelled()
                    })
                })
            })
            .await;
        assert!(seen, "block_on must see the token of the batch");
    }

    #[tokio::test]
    async fn run_command_returns_output() {
        match run_command(sh("echo hi; echo err >&2; exit 3"), Duration::from_secs(5)).await {
            CommandOutcome::Finished(output) => {
                assert_eq!(output.status.code(), Some(3));
                assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "hi");
                assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "err");
            }
            other => panic!("expected output, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn run_command_reports_spawn_error() {
        let cmd = Command::new("/nonexistent/hermes-test-binary");
        assert!(matches!(
            run_command(cmd, Duration::from_secs(5)).await,
            CommandOutcome::SpawnFailed(_)
        ));
    }

    #[tokio::test]
    async fn run_command_with_cancelled_token_does_not_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");
        let token = CancellationToken::new();
        token.cancel();

        let outcome = TOOL_CANCEL
            .scope(token, async {
                run_command(
                    sh(&format!("touch '{}'", marker.display())),
                    Duration::from_secs(5),
                )
                .await
            })
            .await;

        assert!(matches!(outcome, CommandOutcome::Cancelled));
        assert!(
            !marker.exists(),
            "a cancelled batch must not start commands"
        );
    }
}
