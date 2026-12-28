//! Restart of the gateway that cuts no work: `hermes-rs gateway restart --detach`.
//!
//! The agent of a chat runs inside the gateway, so it cannot replace the gateway itself: the
//! stop would end the turn that asks for it. A separate process, the deployer, does it. It keeps
//! a copy of the running binary, asks the gateway to leave (SIGUSR1), waits until the gateway
//! has no work and exits, starts the new binary and checks it. A new gateway that does not come
//! up is replaced by the copy.
//!
//! A gateway that hides its environment (`hide_process_memory`) cannot be read from outside.
//! `--detach` then leaves a request next to the pid file and signals it: the gateway keeps the
//! copy of its binary and starts the deployer itself, with its start environment on stdin.
//! That deployer is the gateway's own binary: the request names no program.

use std::path::Path;
use std::time::Duration;

/// How often a gateway that waits for its work to end logs what it waits for (the Python
/// `restart_after_turn_timeout`).
pub const WAIT_WARNING: Duration = Duration::from_secs(1800);

/// How long a new gateway is watched before it counts as started (the Python
/// `SUPERVISED_REPLACEMENT_VERIFY_TIMEOUT`).
pub const VERIFY_TIMEOUT: Duration = Duration::from_secs(15);

pub use hermes_core::session_topic::{SESSION_CHAT_ENV, SESSION_TOPIC_ENV};

/// Pause between two looks at a process or at the running work.
const POLL: Duration = Duration::from_millis(100);

pub fn read_gateway_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[cfg(unix)]
pub fn gateway_pid_is_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(not(unix))]
pub fn gateway_pid_is_alive(_pid: u32) -> bool {
    false
}

/// Remove the pid file when it still belongs to the gateway `pid`. The file of another gateway
/// stays: without it `gateway status` and `gateway stop` do not find a live process.
pub fn remove_pid_file(path: &Path, pid: u32) {
    if read_gateway_pid(path) == Some(pid) {
        let _ = std::fs::remove_file(path);
    }
}

/// Wait until `active` names no work. Every `warn_every` the log tells what still runs; the
/// wait has no limit, because a limit would cut the work.
pub async fn wait_idle(active: impl Fn() -> Vec<String>, warn_every: Duration) {
    let mut told = tokio::time::Instant::now();
    loop {
        let work = active();
        if work.is_empty() {
            return;
        }
        if told.elapsed() >= warn_every {
            tracing::warn!(work = %work.join(", "), "the restart still waits for running work");
            told = tokio::time::Instant::now();
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Where the result of a restart is told: only the topic of the session that asked. A chat
/// without a topic is the root of a private chat and hears nothing.
pub fn report_target(topic: Option<&str>) -> Option<&str> {
    let topic = topic?.trim();
    let chat = crate::live_messaging::parse_send_target(topic).ok()?;
    chat.contains(':').then_some(topic)
}

/// The size limit of a log file from the `logging:` keys of the config.
pub fn log_limit_of(config: &hermes_config::GatewayConfig) -> hermes_telemetry::LogLimit {
    hermes_telemetry::LogLimit::from_mb(config.logging.max_size_mb, config.logging.backup_count)
}

#[cfg(unix)]
pub use deployer::{
    forget_request, hand_over, replace_gateway, request_restart, start_gateway_if_absent, Replaced,
};

/// A terminal starts the bot of its home when Telegram is set up, `platforms.telegram.autostart`
/// is not off and no bot runs. The terminal does not wait for the bot.
#[cfg(unix)]
pub fn autostart_gateway(config: &hermes_config::GatewayConfig) {
    let wanted = config.platforms.get("telegram").is_some_and(|telegram| {
        telegram.enabled
            && telegram.switch("autostart", true)
            && crate::live_messaging::telegram_adapter_for_send(config).is_ok()
    });
    if !wanted {
        return;
    }
    let home = crate::app::config_home(config);
    let limit = log_limit_of(config);
    std::thread::spawn(move || {
        let started = std::env::current_exe().and_then(|exe| {
            let exe = crate::topic_runner::binary_path(exe);
            start_gateway_if_absent(&exe, &["gateway", "start"], &home, limit)
        });
        match started {
            Ok(Some(pid)) => tracing::info!(pid, "the terminal started the gateway"),
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "the terminal did not start the gateway"),
        }
    });
}

#[cfg(not(unix))]
pub fn autostart_gateway(_config: &hermes_config::GatewayConfig) {}

#[cfg(unix)]
mod deployer {
    use std::ffi::{OsStr, OsString};
    use std::io::{self, Read, Write};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;

    use hermes_core::AgentError;

    use super::{
        gateway_pid_is_alive, read_gateway_pid, remove_pid_file, POLL, SESSION_CHAT_ENV,
        SESSION_TOPIC_ENV,
    };

    /// How a restart ended with a running gateway.
    #[derive(Debug)]
    pub enum Replaced {
        /// The new binary runs.
        New { pid: u32 },
        /// The new binary did not come up; the copy of the old one runs again.
        RolledBack { pid: u32, reason: String },
    }

    /// How the running gateway was started: its successor starts the same way.
    struct Started {
        args: Vec<OsString>,
        folder: PathBuf,
        env: Vec<(OsString, OsString)>,
    }

    impl Started {
        /// Read it from `/proc`. A gateway with a hidden environment refuses.
        fn of(pid: u32) -> io::Result<Self> {
            let proc = PathBuf::from(format!("/proc/{pid}"));
            let env = nul_list(std::fs::read(proc.join("environ"))?);
            Self::new(pid, std::fs::read_link(proc.join("cwd"))?, env)
        }

        /// Read what [`hand_over`] wrote: the folder, then the environment.
        fn handed_over(pid: u32, data: Vec<u8>) -> io::Result<Self> {
            let mut items = nul_list(data).into_iter();
            let folder = items.next().filter(|folder| !folder.is_empty());
            // Refused before the gateway is asked to leave: it has no successor without this.
            let folder = folder.ok_or_else(|| io::Error::other("it gave no start data"))?;
            Self::new(pid, folder.into(), items.collect())
        }

        fn new(pid: u32, folder: PathBuf, env: Vec<OsString>) -> io::Result<Self> {
            let args = nul_list(std::fs::read(format!("/proc/{pid}/cmdline"))?);
            let env = env
                .into_iter()
                .filter_map(|entry| {
                    let entry = entry.into_vec();
                    let at = entry.iter().position(|byte| *byte == b'=')?;
                    let value = OsString::from_vec(entry[at + 1..].to_vec());
                    Some((OsString::from_vec(entry[..at].to_vec()), value))
                })
                // They belong to one session, not to the gateway of all chats.
                .filter(|(name, _)| {
                    name != SESSION_TOPIC_ENV
                        && name != SESSION_CHAT_ENV
                        && name != hermes_core::agent_mark::AGENT_MARK_ENV
                })
                .collect();
            Ok(Self {
                args: start_args(args.into_iter().skip(1).collect()),
                folder,
                env,
            })
        }

        fn spawn(&self, binary: &Path) -> io::Result<Child> {
            let mut command = Command::new(binary);
            command
                .args(&self.args)
                .env_clear()
                .envs(self.env.iter().cloned())
                // The new gateway is no process of an agent, even when an agent asked for it.
                .env_remove(hermes_core::agent_mark::AGENT_MARK_ENV)
                // The successor answers the messages that came during the restart.
                .env(hermes_gateway::platforms::telegram::KEEP_WAITING_ENV, "1")
                .current_dir(&self.folder)
                .stdin(Stdio::null());
            new_session(&mut command);
            command.spawn()
        }

        /// Start `binary` and watch it for `verify`: it must stay alive and own the pid file.
        /// Returns its pid, or why it does not count as started; then it is gone again.
        async fn start(
            &self,
            binary: &Path,
            pid_path: &Path,
            verify: Duration,
        ) -> Result<u32, String> {
            let mut child = self
                .spawn(binary)
                .map_err(|e| format!("cannot start {}: {e}", binary.display()))?;
            let pid = child.id();
            let checked = watch(&mut child, pid_path, verify).await;
            if checked.is_err() {
                let _ = child.kill();
                let _ = child.wait();
                remove_pid_file(pid_path, pid);
            }
            checked.map(|()| pid)
        }
    }

    async fn watch(child: &mut Child, pid_path: &Path, verify: Duration) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + verify;
        while tokio::time::Instant::now() < deadline {
            match child.try_wait() {
                Ok(None) => tokio::time::sleep(POLL).await,
                Ok(Some(status)) => return Err(format!("the new process ended: {status}")),
                Err(e) => return Err(format!("the new process cannot be watched: {e}")),
            }
        }
        if read_gateway_pid(pid_path) == Some(child.id()) {
            Ok(())
        } else {
            Err("the new process did not write its pid file".to_string())
        }
    }

    /// The items of a `/proc` file whose items end with a zero byte.
    fn nul_list(bytes: Vec<u8>) -> Vec<OsString> {
        let bytes = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
        bytes
            .split(|byte| *byte == 0)
            .map(|item| OsString::from_vec(item.to_vec()))
            .collect()
    }

    /// The arguments of the running gateway for its successor. One that was started with
    /// `gateway restart` has nothing to stop any more.
    fn start_args(mut args: Vec<OsString>) -> Vec<OsString> {
        let action = args
            .iter()
            .position(|arg| arg == "gateway")
            .map(|at| at + 1);
        if let Some(action) = action.and_then(|at| args.get_mut(at)) {
            if action == "restart" {
                *action = "start".into();
            }
        }
        args
    }

    /// Give the process its own session: it outlives the one that starts it.
    fn new_session(command: &mut Command) {
        // SAFETY: setsid is async-signal-safe and touches no memory of this process.
        unsafe {
            command.pre_exec(|| match libc::setsid() {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
    }

    fn backup_path(home: &Path) -> PathBuf {
        home.join("backup/hermes-gateway-prev")
    }

    /// Copy the binary of the process `pid` to [`backup_path`]. The link in `/proc` still works
    /// when a build has replaced the file.
    fn keep_binary(pid: u32, home: &Path) -> io::Result<PathBuf> {
        let folder = home.join("backup");
        std::fs::create_dir_all(&folder)?;
        let copy = backup_path(home);
        // A running file cannot be written, but it can be replaced: after a rollback the
        // gateway runs from this copy.
        let fresh = folder.join("hermes-gateway-prev.new");
        std::fs::copy(format!("/proc/{pid}/exe"), &fresh)?;
        std::fs::rename(&fresh, &copy)?;
        Ok(copy)
    }

    /// The deployer: replace the gateway of `pid_path` with `binary`.
    pub async fn replace_gateway(
        pid_path: &Path,
        home: &Path,
        binary: &Path,
        verify: Duration,
    ) -> Result<Replaced, AgentError> {
        // Held until this function ends: two deployers would start two gateways.
        let lock_path = home.join("gateway-restart.lock");
        let lock = std::fs::File::create(&lock_path)
            .map_err(|e| AgentError::Io(format!("open {}: {e}", lock_path.display())))?;
        lock.try_lock()
            .map_err(|e| AgentError::Io(format!("another restart is under way: {e}")))?;

        let pid = read_gateway_pid(pid_path)
            .filter(|pid| gateway_pid_is_alive(*pid))
            .ok_or_else(|| AgentError::Io("no gateway runs: use `gateway start`".into()))?;
        // A hidden gateway started this process: it wrote the data to stdin and kept its binary.
        let (started, handed) = match Started::of(pid) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                let mut data = Vec::new();
                let read = io::stdin().read_to_end(&mut data);
                (read.and_then(|_| Started::handed_over(pid, data)), true)
            }
            other => (other, false),
        };
        let started = started
            .map_err(|e| AgentError::Io(format!("read how gateway PID {pid} was started: {e}")))?;
        let backup = if handed {
            backup_path(home)
        } else {
            keep_binary(pid, home)
                .map_err(|e| AgentError::Io(format!("copy the binary of gateway PID {pid}: {e}")))?
        };

        signal_usr1(pid).map_err(|e| AgentError::Io(format!("signal gateway PID {pid}: {e}")))?;
        println!("Gateway PID {pid} leaves when its work is done.");
        while gateway_pid_is_alive(pid) {
            tokio::time::sleep(POLL).await;
        }
        remove_pid_file(pid_path, pid);

        let reason = match started.start(binary, pid_path, verify).await {
            Ok(pid) => return Ok(Replaced::New { pid }),
            Err(reason) => reason,
        };
        println!("The new gateway did not start: {reason}. Starting the previous binary.");
        match started.start(&backup, pid_path, verify).await {
            Ok(pid) => Ok(Replaced::RolledBack { pid, reason }),
            Err(again) => Err(AgentError::Io(format!(
                "no gateway runs now. New binary: {reason}. Previous binary {}: {again}",
                backup.display()
            ))),
        }
    }

    fn signal_usr1(pid: u32) -> io::Result<()> {
        // SAFETY: `kill` takes integers only.
        match unsafe { libc::kill(pid as libc::pid_t, libc::SIGUSR1) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// The arguments of this command for the deployer: `--deploy` in place of `--detach`.
    fn deployer_args() -> impl Iterator<Item = OsString> {
        std::env::args_os().skip(1).map(|arg| match arg.to_str() {
            Some("--detach") => "--deploy".into(),
            _ => arg,
        })
    }

    /// `args` with `--binary`: the gateway runs its own binary as the deployer, so without
    /// this flag the deployer would start the old build again.
    fn naming_the_binary(args: impl Iterator<Item = OsString>, own: OsString) -> Vec<OsString> {
        let mut args: Vec<_> = args.collect();
        let named = args.iter().any(|arg| {
            arg.to_str()
                .is_some_and(|arg| arg == "--binary" || arg.starts_with("--binary="))
        });
        if !named {
            args.extend(["--binary".into(), own]);
        }
        args
    }

    /// Start a deployer as its own process. It writes to `<home>/logs/gateway-restart.log`.
    fn spawn_deployer(home: &Path, mut command: Command) -> io::Result<Child> {
        let logs = home.join("logs");
        std::fs::create_dir_all(&logs)?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(logs.join("gateway-restart.log"))?;
        command
            .env_remove(hermes_core::agent_mark::AGENT_MARK_ENV)
            .stdout(log.try_clone()?)
            .stderr(log);
        new_session(&mut command);
        command.spawn()
    }

    fn request_path(pid_path: &Path) -> PathBuf {
        pid_path.with_file_name("gateway-restart.request")
    }

    /// Each item ends with a zero byte, as in `/proc`.
    fn nul_bytes(items: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Vec<u8> {
        let mut bytes = Vec::new();
        for item in items {
            bytes.extend_from_slice(item.as_ref().as_bytes());
            bytes.push(0);
        }
        bytes
    }

    /// `--detach`: start the deployer of the gateway `pid` and return its pid. A gateway with a
    /// hidden environment starts it itself: this leaves a request for it and returns `None`.
    pub fn request_restart(pid_path: &Path, home: &Path, pid: u32) -> io::Result<Option<u32>> {
        match std::fs::read(format!("/proc/{pid}/environ")) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                let head = [
                    std::env::current_dir()?.into_os_string(),
                    std::env::var_os(SESSION_TOPIC_ENV).unwrap_or_default(),
                ];
                let own = std::env::current_exe()?.into_os_string();
                let args = naming_the_binary(deployer_args(), own);
                let request = nul_bytes(head.into_iter().chain(args));
                std::fs::write(request_path(pid_path), request)?;
                signal_usr1(pid)?;
                Ok(None)
            }
            // A gateway of an older binary: the deployer reads it from outside.
            _ => {
                let mut command = Command::new(std::env::current_exe()?);
                command.args(deployer_args()).stdin(Stdio::null());
                Ok(Some(spawn_deployer(home, command)?.id()))
            }
        }
    }

    /// The deployer that a request asks for: always the binary of this gateway. The request
    /// names no program, because that program gets the keys of the gateway.
    fn deployer_command(request: Vec<u8>) -> io::Result<Command> {
        let mut items = nul_list(request).into_iter();
        let (Some(folder), Some(topic)) = (items.next(), items.next()) else {
            return Err(io::Error::other("the restart request is cut short"));
        };
        let mut command = Command::new("/proc/self/exe");
        command
            .args(items)
            .current_dir(folder)
            .stdin(Stdio::piped());
        if topic.is_empty() {
            command.env_remove(SESSION_TOPIC_ENV);
        } else {
            command.env(SESSION_TOPIC_ENV, topic);
        }
        Ok(command)
    }

    /// Drop a request that a gateway before this one never read.
    pub fn forget_request(pid_path: &Path) {
        let _ = std::fs::remove_file(request_path(pid_path));
    }

    /// The gateway got SIGUSR1. With a request of [`request_restart`] it keeps a copy of its
    /// binary and starts the deployer. `false` without one: the deployer asks it to leave.
    pub fn hand_over(pid_path: &Path, home: &Path) -> io::Result<bool> {
        let path = request_path(pid_path);
        let request = match std::fs::read(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            other => other?,
        };
        std::fs::remove_file(&path)?;
        let command = deployer_command(request)?;
        keep_binary(std::process::id(), home)?;
        let mut child = spawn_deployer(home, command)?;
        let stdin = child.stdin.take();
        // Reaped when it ends: it can end before this gateway does.
        std::thread::spawn(move || child.wait());

        let here = std::env::current_dir()?.into_os_string();
        let env = hermes_core::secret_env::start_env()
            .iter()
            .map(|(name, value)| {
                let mut entry = name.clone();
                entry.push("=");
                entry.push(value);
                entry
            });
        if let Some(mut stdin) = stdin {
            stdin.write_all(&nul_bytes(std::iter::once(here).chain(env)))?;
        }
        Ok(true)
    }

    /// Start the bot of `home` as its own process when none runs there. `None`: a bot runs.
    /// Terminals that start at once take turns at a lock file, and the turn ends when the pid
    /// file of the new bot exists: the next terminal finds that bot.
    // The check is per home. Two profiles with one bot token still start two bots;
    // key the lock by the token if that happens.
    pub fn start_gateway_if_absent(
        exe: &Path,
        args: &[&str],
        home: &Path,
        log_limit: hermes_telemetry::LogLimit,
    ) -> io::Result<Option<u32>> {
        let logs = home.join("logs");
        std::fs::create_dir_all(&logs)?;
        let append = |path: PathBuf| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
        };
        let turn = append(home.join("gateway-start.lock"))?;
        turn.lock()?;
        let pid_path = home.join("gateway.pid");
        let runs = || read_gateway_pid(&pid_path).is_some_and(gateway_pid_is_alive);
        if runs() {
            return Ok(None);
        }
        let log_path = logs.join("gateway-autostart.log");
        // The bot writes this file through its stdout, so the size is checked here,
        // before the bot starts.
        hermes_telemetry::rotate_log_if_full(&log_path, log_limit)?;
        let log = hermes_telemetry::open_log(&log_path)?;
        let mut command = Command::new(exe);
        command
            .args(args)
            .env("HERMES_HOME", home)
            .env_remove(hermes_core::agent_mark::AGENT_MARK_ENV)
            // A terminal that runs inside a restarted bot starts a new bot, not a successor.
            .env_remove(hermes_gateway::platforms::telegram::KEEP_WAITING_ENV)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        new_session(&mut command);
        let mut child = command.spawn()?;
        let pid = child.id();
        while !runs() {
            if let Some(status) = child.try_wait()? {
                return Err(io::Error::other(format!(
                    "the gateway ended at once ({status}): see {}",
                    log_path.display()
                )));
            }
            std::thread::sleep(POLL);
        }
        // Reaped when it ends: a zombie still looks alive.
        std::thread::spawn(move || child.wait());
        Ok(Some(pid))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use hermes_telemetry::LogLimit;
        use std::os::unix::fs::PermissionsExt;

        #[test]
        fn a_request_never_names_the_program_that_gets_the_keys() {
            let request = ["/", "", "/tmp/foreign", "gateway"];
            let command = deployer_command(nul_bytes(request.into_iter().map(OsString::from)));
            assert_eq!(command.unwrap().get_program(), "/proc/self/exe");
        }

        #[test]
        fn a_request_names_the_new_binary_once() {
            let args = |items: &[&str]| {
                naming_the_binary(items.iter().map(OsString::from), "/own".into())
                    .join(" ".as_ref())
            };
            assert_eq!(args(&["--deploy"]), "--deploy --binary /own");
            assert_eq!(args(&["--binary", "/new"]), "--binary /new");
            assert_eq!(args(&["--binary=/new"]), "--binary=/new");
        }

        #[test]
        fn two_terminals_that_start_at_once_get_one_bot() {
            let home = tempfile::tempdir().unwrap();
            let script = home.path().join("gateway.sh");
            // The stand-in takes a moment to write its pid file, as the real bot does.
            let fake =
                "sleep 0.2\necho $$ > \"$HERMES_HOME/gateway.pid\"\nwhile :; do sleep 0.05; done\n";
            std::fs::write(&script, fake).unwrap();
            let start = || {
                let args = [script.to_str().unwrap()];
                start_gateway_if_absent(
                    Path::new("/bin/sh"),
                    &args,
                    home.path(),
                    LogLimit::default(),
                )
                .unwrap()
            };
            let (first, second) = std::thread::scope(|scope| {
                let first = scope.spawn(start);
                let second = scope.spawn(start);
                (first.join().unwrap(), second.join().unwrap())
            });
            let pid = first
                .xor(second)
                .expect("exactly one terminal started the bot");
            assert_eq!(
                read_gateway_pid(&home.path().join("gateway.pid")),
                Some(pid)
            );
            assert_eq!(start(), None, "a bot that runs is not started again");
            // The bot has its own session: the hang-up of the terminal does not reach it.
            assert_eq!(
                unsafe { libc::getsid(pid as libc::pid_t) },
                pid as libc::pid_t
            );
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };

            // A bot that ends at once is an error, not a wait without end.
            let empty = tempfile::tempdir().unwrap();
            let error = start_gateway_if_absent(
                Path::new("/bin/false"),
                &[],
                empty.path(),
                LogLimit::default(),
            );
            assert!(error
                .unwrap_err()
                .to_string()
                .contains("gateway-autostart.log"));
        }

        #[test]
        fn a_full_autostart_log_becomes_a_copy_before_the_bot_starts() {
            let home = tempfile::tempdir().unwrap();
            let logs = home.path().join("logs");
            std::fs::create_dir_all(&logs).unwrap();
            let log = logs.join("gateway-autostart.log");
            let limit = LogLimit {
                max_bytes: 10,
                copies: 1,
            };
            let script = home.path().join("gateway.sh");
            std::fs::write(&script, "echo new run\n").unwrap();
            let start = || {
                let args = [script.to_str().unwrap()];
                // The stand-in ends at once: the start is an error, the log is written.
                start_gateway_if_absent(Path::new("/bin/sh"), &args, home.path(), limit)
                    .unwrap_err();
            };

            // Below the limit: the new run is added to the old text.
            std::fs::write(&log, "old\n").unwrap();
            start();
            assert_eq!(std::fs::read_to_string(&log).unwrap(), "old\nnew run\n");

            // Above the limit: the old text is the copy, the log holds only the new run.
            start();
            assert_eq!(std::fs::read_to_string(&log).unwrap(), "new run\n");
            assert_eq!(
                std::fs::read_to_string(logs.join("gateway-autostart.log.1")).unwrap(),
                "old\nnew run\n"
            );
            // A new log file is readable only by its owner.
            let mode = std::fs::metadata(&log).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        /// A stand-in for a gateway: it writes its pid file and leaves on SIGUSR1.
        const FAKE_GATEWAY: &str =
            "trap 'exit 0' USR1\necho $$ > \"$PID_FILE\"\nwhile :; do sleep 0.05; done\n";

        struct Fake {
            home: tempfile::TempDir,
            pid_path: PathBuf,
            old: u32,
        }

        impl Fake {
            /// Run the stand-in with `/bin/sh` and wait until it is ready.
            async fn run() -> Self {
                let home = tempfile::tempdir().unwrap();
                let pid_path = home.path().join("gateway.pid");
                let script = home.path().join("gateway.sh");
                std::fs::write(&script, FAKE_GATEWAY).unwrap();
                let mut child = Command::new("/bin/sh")
                    .arg(&script)
                    .env("PID_FILE", &pid_path)
                    .spawn()
                    .unwrap();
                let old = child.id();
                // Reaped at once: a zombie still looks alive.
                std::thread::spawn(move || child.wait());
                while read_gateway_pid(&pid_path) != Some(old) {
                    tokio::time::sleep(POLL).await;
                }
                Self {
                    home,
                    pid_path,
                    old,
                }
            }

            /// A "new binary" with this shell text.
            fn binary(&self, text: &str) -> PathBuf {
                let path = self.home.path().join("new-gateway");
                std::fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
                path
            }

            async fn replace(&self, text: &str) -> Replaced {
                let binary = self.binary(text);
                let limit = Duration::from_secs(1);
                replace_gateway(&self.pid_path, self.home.path(), &binary, limit)
                    .await
                    .unwrap()
            }
        }

        fn kill(pid: u32) {
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }

        #[tokio::test]
        async fn a_new_gateway_starts_as_the_old_one_after_it_has_left() {
            let fake = Fake::run().await;

            // It gets the arguments and the environment of the old process.
            let replaced = fake.replace("exec /bin/sh \"$@\"").await;

            let Replaced::New { pid } = replaced else {
                panic!("{replaced:?}");
            };
            assert!(!gateway_pid_is_alive(fake.old));
            assert_eq!(read_gateway_pid(&fake.pid_path), Some(pid));
            kill(pid);
        }

        #[tokio::test]
        async fn a_new_gateway_that_exits_is_replaced_by_the_copy_of_the_old_one() {
            let fake = Fake::run().await;

            let replaced = fake.replace("exit 3").await;

            let Replaced::RolledBack { pid, reason } = replaced else {
                panic!("{replaced:?}");
            };
            assert!(reason.contains("exit status: 3"), "{reason}");
            assert_eq!(read_gateway_pid(&fake.pid_path), Some(pid));
            let runs = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap();
            assert!(runs.ends_with("backup/hermes-gateway-prev"), "{runs:?}");
            kill(pid);
        }

        #[test]
        fn start_data_without_a_folder_is_refused() {
            let refused = Started::handed_over(std::process::id(), Vec::new());
            assert!(refused.is_err());
        }

        #[test]
        fn a_restart_tells_its_successor_to_keep_the_waiting_messages() {
            let folder = tempfile::tempdir().unwrap();
            let started = Started {
                args: ["-c", "printenv HERMES_RS_KEEP_WAITING > kept"]
                    .iter()
                    .map(OsString::from)
                    .collect(),
                folder: folder.path().to_path_buf(),
                env: vec![("PATH".into(), std::env::var_os("PATH").unwrap())],
            };

            let status = started.spawn(Path::new("/bin/sh")).unwrap().wait().unwrap();

            assert!(status.success(), "{status}");
            let kept = std::fs::read_to_string(folder.path().join("kept")).unwrap();
            assert_eq!(kept.trim(), "1");
        }

        #[test]
        fn a_restart_drops_the_agent_mark_of_its_successor() {
            let folder = tempfile::tempdir().unwrap();
            let mark = hermes_core::agent_mark::AGENT_MARK_ENV;
            let started = Started {
                args: [
                    "-c",
                    "printenv HERMES_AGENT_PROCESS > seen; echo done > ran",
                ]
                .iter()
                .map(OsString::from)
                .collect(),
                folder: folder.path().to_path_buf(),
                env: vec![
                    ("PATH".into(), std::env::var_os("PATH").unwrap()),
                    (mark.into(), "1".into()),
                ],
            };

            started.spawn(Path::new("/bin/sh")).unwrap().wait().unwrap();

            assert!(folder.path().join("ran").exists());
            let seen = std::fs::read_to_string(folder.path().join("seen")).unwrap_or_default();
            assert_eq!(seen.trim(), "", "the successor kept the mark");
        }

        #[test]
        fn a_gateway_started_by_a_restart_is_started_again_with_start() {
            let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
            assert_eq!(
                start_args(args(&["-m", "openai:gpt", "gateway", "restart"])),
                args(&["-m", "openai:gpt", "gateway", "start"])
            );
            assert_eq!(start_args(args(&["gateway"])), args(&["gateway"]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn only_the_owner_removes_the_pid_file() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("gateway.pid");
        std::fs::write(&path, "200\n").unwrap();

        remove_pid_file(&path, 100);
        assert_eq!(read_gateway_pid(&path), Some(200));

        remove_pid_file(&path, 200);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn the_restart_waits_for_the_last_piece_of_work() {
        let looks = AtomicUsize::new(0);
        let active = || match looks.fetch_add(1, Ordering::SeqCst) {
            0 => vec!["turn of a".to_string(), "1 cron job(s)".to_string()],
            1 | 2 => vec!["1 cron job(s)".to_string()],
            _ => Vec::new(),
        };

        wait_idle(active, WAIT_WARNING).await;

        assert_eq!(looks.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn the_result_goes_to_a_topic_and_never_to_the_root_of_a_chat() {
        assert_eq!(
            report_target(Some("telegram:123:45")),
            Some("telegram:123:45")
        );
        assert_eq!(report_target(Some("telegram:123")), None);
        assert_eq!(report_target(Some("")), None);
        assert_eq!(report_target(None), None);
    }
}
