//! Kernel-enforced "no file writes" scope for the commands of a tool batch.
//!
//! The planning turn (`/plan`) refuses `write_file`, but a shell line such as
//! `printf HI > hello.txt` would still change the disk. In a read-only scope
//! every command that the agent starts gets a Landlock ruleset (Linux) that
//! refuses creating, changing, removing and renaming files. Reading and
//! running programs stay allowed. The restriction is inherited by every child
//! and grandchild of the command, and it cannot be lifted from inside.
//!
//! Tool handlers run inside `block_in_place(|| Handle::current().block_on(..))`;
//! a task-local is visible there on the same thread (see `tool_cancel`).

use std::io;

tokio::task_local! {
    /// `true` while the commands of the current batch must not write files.
    pub static READ_ONLY_COMMANDS: bool;
}

/// Text of the refusal when the machine cannot restrict a command. A command
/// must never start without the restriction, so this is an error, not a warning.
const UNSUPPORTED: &str = "read-only commands need Linux with Landlock ABI 3 (kernel 6.2 or newer); use read_file and search_files";

/// Lowest Landlock ABI that can refuse `truncate(2)` by path. ABI 1 and 2
/// have no truncate right, so `os.truncate(path, 0)` would empty a file.
const MIN_ABI: i32 = 3;

// Landlock filesystem access rights that change the disk (linux/landlock.h).
const ACCESS_FS_WRITE_FILE: u64 = 1 << 1;
const ACCESS_FS_REMOVE_DIR: u64 = 1 << 4;
const ACCESS_FS_REMOVE_FILE: u64 = 1 << 5;
const ACCESS_FS_MAKE_CHAR: u64 = 1 << 6;
const ACCESS_FS_MAKE_DIR: u64 = 1 << 7;
const ACCESS_FS_MAKE_REG: u64 = 1 << 8;
const ACCESS_FS_MAKE_SOCK: u64 = 1 << 9;
const ACCESS_FS_MAKE_FIFO: u64 = 1 << 10;
const ACCESS_FS_MAKE_BLOCK: u64 = 1 << 11;
const ACCESS_FS_MAKE_SYM: u64 = 1 << 12;
/// ABI 2: link or rename a file across directories.
const ACCESS_FS_REFER: u64 = 1 << 13;
/// ABI 3: truncate a file.
const ACCESS_FS_TRUNCATE: u64 = 1 << 14;

/// True while the commands of the current tool batch must not write files.
pub fn commands_are_read_only() -> bool {
    READ_ONLY_COMMANDS.try_with(|v| *v).unwrap_or(false)
}

/// Every write right that this module knows (Landlock ABI 3). Reading and
/// executing are not handled, so they stay allowed. A kernel below ABI 3 is
/// refused before a ruleset is built, so the set never needs a lower variant.
pub const WRITE_RIGHTS: u64 = ACCESS_FS_WRITE_FILE
    | ACCESS_FS_REMOVE_DIR
    | ACCESS_FS_REMOVE_FILE
    | ACCESS_FS_MAKE_CHAR
    | ACCESS_FS_MAKE_DIR
    | ACCESS_FS_MAKE_REG
    | ACCESS_FS_MAKE_SOCK
    | ACCESS_FS_MAKE_FIFO
    | ACCESS_FS_MAKE_BLOCK
    | ACCESS_FS_MAKE_SYM
    | ACCESS_FS_REFER
    | ACCESS_FS_TRUNCATE;

/// Whether this machine can restrict commands: Landlock ABI 3 or newer. Tests
/// that need the kernel feature call it and return early when it is missing.
pub fn is_supported() -> bool {
    imp::abi().is_ok_and(|abi| abi >= MIN_ABI)
}

/// Inside a read-only scope: make `cmd` start with a Landlock ruleset that
/// refuses every file write. Outside a scope: do nothing.
///
/// The ruleset is built here, in the parent. The `pre_exec` hook of the child
/// only calls two plain syscalls. Any failure is an error: a command must
/// never run without the restriction.
pub fn restrict(cmd: &mut tokio::process::Command) -> io::Result<()> {
    if !commands_are_read_only() {
        return Ok(());
    }
    imp::restrict(cmd)
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::CString;
    use std::io;
    use std::mem::size_of;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    use libc::c_long;

    use super::{ACCESS_FS_TRUNCATE, ACCESS_FS_WRITE_FILE, MIN_ABI, UNSUPPORTED, WRITE_RIGHTS};

    const CREATE_RULESET_VERSION: c_long = 1;
    const RULE_PATH_BENEATH: c_long = 1;

    /// Devices that an ordinary shell line writes to. NOT `/dev` as a whole
    /// (it holds `/dev/shm`) and NOT `/tmp`. `script` needs the pty pair.
    const DEV_WRITABLE: [&str; 6] = [
        "/dev/null",
        "/dev/zero",
        "/dev/full",
        "/dev/tty",
        "/dev/ptmx",
        "/dev/pts",
    ];

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    fn unsupported(cause: io::Error) -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{UNSUPPORTED} ({cause})"),
        )
    }

    /// Highest Landlock ABI of the running kernel; the raw kernel error when it
    /// has none (`restrict_with_abi` wraps it into the clear refusal).
    pub fn abi() -> io::Result<i32> {
        // SAFETY: plain syscall; a null attribute with size 0 only asks for the version.
        let abi = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<RulesetAttr>(),
                0 as c_long,
                CREATE_RULESET_VERSION,
            )
        };
        if abi <= 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(i32::try_from(abi).unwrap_or(i32::MAX))
    }

    fn create_ruleset(handled_access_fs: u64) -> io::Result<OwnedFd> {
        let attr = RulesetAttr { handled_access_fs };
        // SAFETY: `attr` is a valid `landlock_ruleset_attr` of the size we pass.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr as *const RulesetAttr,
                size_of::<RulesetAttr>() as c_long,
                0 as c_long,
            )
        };
        if fd < 0 {
            return Err(unsupported(io::Error::last_os_error()));
        }
        // SAFETY: the kernel returned a new descriptor that nobody else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
    }

    /// Allow `access` beneath `path`. A path that cannot be opened is skipped:
    /// a missing rule only makes the ruleset stricter.
    fn allow_beneath(ruleset: &OwnedFd, path: &str, access: u64) -> io::Result<()> {
        let Ok(c_path) = CString::new(path) else {
            return Ok(());
        };
        // SAFETY: `c_path` is a valid NUL-terminated string.
        let raw = unsafe { libc::open(c_path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if raw < 0 {
            return Ok(());
        }
        // SAFETY: `open` returned a new descriptor that nobody else owns.
        let parent = unsafe { OwnedFd::from_raw_fd(raw) };
        let attr = PathBeneathAttr {
            allowed_access: access,
            parent_fd: parent.as_raw_fd(),
        };
        // SAFETY: `attr` is a valid `landlock_path_beneath_attr`; both fds are open.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset.as_raw_fd() as c_long,
                RULE_PATH_BENEATH,
                &attr as *const PathBeneathAttr,
                0 as c_long,
            )
        };
        if rc != 0 {
            return Err(unsupported(io::Error::last_os_error()));
        }
        Ok(())
    }

    pub fn restrict(cmd: &mut tokio::process::Command) -> io::Result<()> {
        restrict_with_abi(cmd, abi())
    }

    /// `abi` is the answer of the kernel; an error means no Landlock (old kernel,
    /// `landlock=` off in the boot line, a seccomp filter on the syscalls).
    pub(super) fn restrict_with_abi(
        cmd: &mut tokio::process::Command,
        abi: io::Result<i32>,
    ) -> io::Result<()> {
        let abi = abi.map_err(unsupported)?;
        if abi < MIN_ABI {
            return Err(unsupported(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("Landlock ABI {abi}, need {MIN_ABI}"),
            )));
        }
        let ruleset = create_ruleset(WRITE_RIGHTS)?;
        // Devices may be written and truncated (`: > /dev/null`).
        let device_access = ACCESS_FS_WRITE_FILE | ACCESS_FS_TRUNCATE;
        for path in DEV_WRITABLE {
            allow_beneath(&ruleset, path, device_access)?;
        }
        // SAFETY: the closure runs between fork and exec and calls only
        // `prctl` and `landlock_restrict_self`: plain syscalls, no allocation
        // (`last_os_error` only wraps the errno). The ruleset descriptor lives
        // in the closure; the kernel opened it with CLOEXEC.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let rc = libc::syscall(
                    libc::SYS_landlock_restrict_self,
                    ruleset.as_raw_fd() as c_long,
                    0 as c_long,
                );
                if rc != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::io;

    use super::UNSUPPORTED;

    pub fn abi() -> io::Result<i32> {
        Err(io::Error::new(io::ErrorKind::Unsupported, UNSUPPORTED))
    }

    pub fn restrict(_cmd: &mut tokio::process::Command) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, UNSUPPORTED))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Output;

    /// Run `script` with `sh -c` in `dir`, through `restrict`.
    async fn run(dir: &Path, script: &str) -> io::Result<Output> {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c").arg(script).current_dir(dir);
        restrict(&mut cmd)?;
        cmd.output().await
    }

    /// Run `script` in a read-only scope.
    async fn run_read_only(dir: &Path, script: &str) -> io::Result<Output> {
        READ_ONLY_COMMANDS.scope(true, run(dir, script)).await
    }

    fn stderr(out: &Output) -> String {
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    /// Names and contents of the files of `dir`, sorted.
    fn snapshot(dir: &Path) -> Vec<(String, String)> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let name = e.file_name().to_string_lossy().into_owned();
                let body = std::fs::read_to_string(e.path()).unwrap_or_else(|_| "<dir>".into());
                (name, body)
            })
            .collect();
        files.sort();
        files
    }

    fn skip_without_landlock() -> bool {
        if is_supported() {
            return false;
        }
        eprintln!("skipped: the kernel of this machine has no Landlock");
        true
    }

    #[test]
    fn write_rights_hold_every_write_right_and_no_read_right() {
        for right in [
            ACCESS_FS_WRITE_FILE,
            ACCESS_FS_REMOVE_DIR,
            ACCESS_FS_REMOVE_FILE,
            ACCESS_FS_MAKE_CHAR,
            ACCESS_FS_MAKE_DIR,
            ACCESS_FS_MAKE_REG,
            ACCESS_FS_MAKE_SOCK,
            ACCESS_FS_MAKE_FIFO,
            ACCESS_FS_MAKE_BLOCK,
            ACCESS_FS_MAKE_SYM,
            ACCESS_FS_REFER,
            ACCESS_FS_TRUNCATE,
        ] {
            assert_eq!(WRITE_RIGHTS & right, right, "right {right:#b} is missing");
        }
        // Reading (bit 2, 3) and executing (bit 0) are never handled.
        assert_eq!(WRITE_RIGHTS & 0b1101, 0);
    }

    #[test]
    fn write_rights_match_the_kernel_header_numbers() {
        assert_eq!(ACCESS_FS_WRITE_FILE, 2);
        assert_eq!(ACCESS_FS_REMOVE_DIR, 16);
        assert_eq!(ACCESS_FS_REMOVE_FILE, 32);
        assert_eq!(ACCESS_FS_MAKE_SYM, 4096);
        assert_eq!(ACCESS_FS_REFER, 8192);
        assert_eq!(ACCESS_FS_TRUNCATE, 16384);
        assert_eq!(WRITE_RIGHTS, 0b0111_1111_1111_0010);
    }

    #[test]
    fn scope_is_off_by_default() {
        assert!(!commands_are_read_only());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn scope_is_visible_in_nested_block_on() {
        let seen = READ_ONLY_COMMANDS
            .scope(true, async {
                // The shape of the tool registry: sync handler, nested block_on.
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async { commands_are_read_only() })
                })
            })
            .await;
        assert!(seen, "block_on must see the scope of the batch");
        assert!(
            !commands_are_read_only(),
            "the scope must end with its future"
        );
    }

    #[tokio::test]
    async fn scope_can_be_switched_off_for_a_nested_block() {
        let inner = READ_ONLY_COMMANDS
            .scope(true, async {
                READ_ONLY_COMMANDS
                    .scope(false, async { commands_are_read_only() })
                    .await
            })
            .await;
        assert!(!inner);
    }

    #[tokio::test]
    async fn restrict_outside_a_scope_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let out = run(
            dir.path(),
            "echo x > new && mkdir d && ln -s new link && mv new moved",
        )
        .await
        .unwrap();
        assert!(out.status.success(), "stderr: {}", stderr(&out));
        assert!(dir.path().join("moved").exists());
        assert!(dir.path().join("d").is_dir());
    }

    #[tokio::test]
    async fn every_write_of_a_command_is_refused_in_the_scope() {
        if skip_without_landlock() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("old"), "keep\n").unwrap();
        let before = snapshot(dir.path());

        for script in [
            "echo x > new",
            "echo x >> old",
            ": > old",
            "rm old",
            "mkdir d",
            "mv old new",
            "ln -s a b",
            "ln old hard",
            "mkfifo pipe",
            "touch fresh",
        ] {
            let out = run_read_only(dir.path(), script).await.unwrap();
            assert!(!out.status.success(), "`{script}` must fail");
            assert!(
                stderr(&out).contains("Permission denied")
                    || stderr(&out).contains("Operation not permitted"),
                "`{script}` stderr: {}",
                stderr(&out)
            );
            assert_eq!(
                snapshot(dir.path()),
                before,
                "`{script}` changed the folder"
            );
        }
    }

    #[tokio::test]
    async fn reading_devices_and_pipelines_work_in_the_scope() {
        if skip_without_landlock() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("old"), "keep\n").unwrap();
        for (script, expect) in [
            ("cat old", "keep\n"),
            ("echo x > /dev/null; echo done", "done\n"),
            ("printf 'b\\na\\n' | sort", "a\nb\n"),
            ("echo x >> /dev/null; ls | wc -l", "1\n"),
            ("head -c 3 /dev/zero > /dev/null; echo ok", "ok\n"),
            ("echo x > /dev/stderr 2>/dev/null; echo ok", "ok\n"),
            ("echo x > /dev/stdout", "x\n"),
        ] {
            let out = run_read_only(dir.path(), script).await.unwrap();
            assert!(out.status.success(), "`{script}` stderr: {}", stderr(&out));
            assert_eq!(String::from_utf8_lossy(&out.stdout), expect, "`{script}`");
        }
    }

    #[tokio::test]
    async fn a_grandchild_is_restricted_too() {
        if skip_without_landlock() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let out = run_read_only(dir.path(), "sh -c \"sh -c 'echo x > new'\"")
            .await
            .unwrap();
        assert!(!out.status.success());
        assert!(!dir.path().join("new").exists());
    }

    #[tokio::test]
    async fn the_test_process_itself_stays_unrestricted() {
        if skip_without_landlock() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let out = run_read_only(dir.path(), "echo x > new").await.unwrap();
        assert!(!out.status.success());
        // The ruleset belongs to the child; this process and the next command may write.
        std::fs::write(dir.path().join("from-parent"), "ok").unwrap();
        let out = run(dir.path(), "echo x > new").await.unwrap();
        assert!(out.status.success(), "stderr: {}", stderr(&out));
        assert!(dir.path().join("new").exists());
    }

    /// Known limits, pinned so that nobody takes them for a bug: Landlock handles
    /// only the rights of `WRITE_RIGHTS`. Changing permissions and times of an
    /// existing file, network and connecting to a Unix socket stay possible.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn what_a_restricted_command_can_still_do() {
        use std::os::unix::fs::PermissionsExt;
        if skip_without_landlock() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("old");
        std::fs::write(&file, "keep\n").unwrap();

        // chmod and touch of the times of an existing file are not write rights.
        let out = run_read_only(
            dir.path(),
            "chmod 600 old && touch -d '2001-01-01 00:00:00' old",
        )
        .await
        .unwrap();
        assert!(out.status.success(), "stderr: {}", stderr(&out));
        let meta = std::fs::metadata(&file).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert!(
            meta.modified().unwrap()
                < std::time::SystemTime::now() - std::time::Duration::from_secs(86_400)
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep\n");

        // A TCP connection (network is not handled) and a Unix socket both open.
        // Both go through python3 because `/dev/tcp` is a bash feature and `sh`
        // is dash on many machines.
        if std::process::Command::new("python3")
            .arg("-V")
            .output()
            .is_err()
        {
            eprintln!("skipped: the socket part needs python3, which this machine does not have");
            return;
        }
        let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = tcp.local_addr().unwrap().port();
        let sock_path = dir.path().join("s.sock");
        let unix = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let script = format!(
            "python3 -c \"import socket; \
             socket.create_connection(('127.0.0.1', {port})); print('tcp-ok'); \
             s = socket.socket(socket.AF_UNIX); \
             s.connect('{}'); print('unix-ok')\"",
            sock_path.display()
        );
        let out = run_read_only(dir.path(), &script).await.unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(stdout.contains("tcp-ok"), "{stdout} / {}", stderr(&out));
        assert!(stdout.contains("unix-ok"), "{stdout} / {}", stderr(&out));
        drop((tcp, unix));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_kernel_without_landlock_gives_a_clear_refusal_and_no_command() {
        let marker = tempfile::tempdir().unwrap();
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c").arg("echo x > new").current_dir(marker.path());
        let no_landlock = Err(io::Error::from_raw_os_error(libc::ENOSYS));

        let err = imp::restrict_with_abi(&mut cmd, no_landlock).unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        let text = err.to_string();
        assert!(
            text.contains("read-only commands need Linux with Landlock")
                && text.contains("use read_file and search_files"),
            "{text}"
        );
        // The refusal comes before any spawn: nothing was started.
        assert!(!marker.path().join("new").exists());
    }

    /// ABI 1 and 2 cannot refuse `truncate(2)` by path, so such a kernel is
    /// refused like a kernel without Landlock, before any spawn.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_kernel_below_landlock_abi_3_is_refused_and_no_command() {
        for abi in [1, 2] {
            let marker = tempfile::tempdir().unwrap();
            let mut cmd = tokio::process::Command::new("sh");
            cmd.arg("-c").arg("echo x > new").current_dir(marker.path());

            let err = imp::restrict_with_abi(&mut cmd, Ok(abi)).unwrap_err();

            assert_eq!(err.kind(), io::ErrorKind::Unsupported, "ABI {abi}");
            let text = err.to_string();
            assert!(
                text.contains("read-only commands need Linux with Landlock ABI 3")
                    && text.contains("use read_file and search_files")
                    && text.contains(&format!("Landlock ABI {abi}, need 3")),
                "ABI {abi}: {text}"
            );
            assert!(!marker.path().join("new").exists(), "ABI {abi}");
        }
    }

    /// The proof of the reviewer: `os.truncate` by path empties a file on a
    /// ruleset without the truncate right. The control run (no scope) shows
    /// that the script does empty the file.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_restricted_command_cannot_empty_a_file_with_os_truncate() {
        if skip_without_landlock() {
            return;
        }
        if std::process::Command::new("python3")
            .arg("-V")
            .output()
            .is_err()
        {
            eprintln!(
                "skipped: the truncate probe needs python3, which this machine does not have"
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        let script = "python3 -c 'import os; os.truncate(\"f\", 0)'";

        std::fs::write(&file, "keep\n").unwrap();
        let out = run(dir.path(), script).await.unwrap();
        assert!(out.status.success(), "control stderr: {}", stderr(&out));
        assert_eq!(
            std::fs::metadata(&file).unwrap().len(),
            0,
            "the control run must empty the file"
        );

        std::fs::write(&file, "keep\n").unwrap();
        let out = run_read_only(dir.path(), script).await.unwrap();
        assert!(!out.status.success(), "os.truncate must fail in the scope");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep\n");
    }

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn restrict_refuses_when_the_os_cannot_do_it() {
        let dir = tempfile::tempdir().unwrap();
        let err = run_read_only(dir.path(), "echo x > new").await.unwrap_err();
        assert!(err.to_string().contains("read_file and search_files"));
        assert!(!dir.path().join("new").exists());
    }
}
