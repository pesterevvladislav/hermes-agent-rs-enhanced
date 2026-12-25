//! E2E：短生命周期真实 `hermes gateway start` 子进程（无聊天适配器，仅 cron + webhook 侧车）。
//!
//! - 等待 `gateway.pid` 出现即视为就绪；
//! - `hermes gateway status` 应报告 running；
//! - 对子进程发 `SIGINT`，与交互式 Ctrl+C 一致，触发清理并删除 PID 文件。
//!
//! Windows 上信号语义与 `kill` 不同，测试仅在 Unix 注册。

#[cfg(unix)]
mod unix {
    use assert_cmd::cargo::cargo_bin;
    use assert_cmd::Command;
    use std::fs;
    use std::path::Path;
    use std::process::{Command as SysCommand, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    const READY_TIMEOUT: Duration = Duration::from_secs(60);
    const EXIT_TIMEOUT: Duration = Duration::from_secs(30);

    fn wait_gateway_ready(pid_path: &Path, child: &mut std::process::Child) -> u32 {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!(
                    "timeout waiting for {}; child id {:?}",
                    pid_path.display(),
                    child.id()
                );
            }
            if let Ok(Some(status)) = child.try_wait() {
                panic!(
                    "gateway exited before ready (status={status}); expected {}",
                    pid_path.display()
                );
            }
            if let Ok(raw) = fs::read_to_string(pid_path) {
                if let Ok(pid) = raw.trim().parse::<u32>() {
                    return pid;
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn wait_child_exit(
        child: &mut std::process::Child,
        deadline: Instant,
    ) -> std::process::ExitStatus {
        loop {
            if let Ok(Some(s)) = child.try_wait() {
                return s;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timeout waiting for gateway child to exit");
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn e2e_gateway_subprocess_lifecycle_start_status_sigint() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let pid_path = home.join("gateway.pid");

        let mut child = SysCommand::new(cargo_bin("hermes"))
            .env("HERMES_HOME", home)
            .args(["gateway", "start"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn hermes gateway start");

        let file_pid = wait_gateway_ready(&pid_path, &mut child);
        assert!(file_pid > 0, "gateway.pid should contain a positive PID");

        let mut status = Command::cargo_bin("hermes").expect("hermes binary");
        status.env("HERMES_HOME", home).args(["gateway", "status"]);
        let out = status.assert().success().get_output().stdout.clone();
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("running"),
            "expected 'running' in gateway status, got: {text:?}"
        );

        let kill_st = SysCommand::new("kill")
            .args(["-INT", &file_pid.to_string()])
            .status()
            .expect("kill -INT");
        assert!(kill_st.success(), "kill -INT failed: {kill_st:?}");

        let status = wait_child_exit(&mut child, Instant::now() + EXIT_TIMEOUT);
        assert!(
            status.success(),
            "gateway should exit 0 after SIGINT shutdown, got {status:?}"
        );

        assert!(
            !pid_path.exists(),
            "gateway.pid should be removed after graceful shutdown"
        );
    }

    fn read_pid(pid_path: &Path) -> Option<u32> {
        fs::read_to_string(pid_path).ok()?.trim().parse().ok()
    }

    fn signal(signal: &str, pid: u32) -> bool {
        SysCommand::new("kill")
            .args([signal, &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .expect("kill")
            .success()
    }

    /// Ends the gateway of the test home, also when the test fails: nobody waits for it.
    struct StopGateway<'a>(&'a Path);

    impl Drop for StopGateway<'_> {
        fn drop(&mut self) {
            if let Some(pid) = read_pid(self.0) {
                signal("-KILL", pid);
            }
        }
    }

    /// `gateway restart --detach`: an idle gateway leaves by itself, a new process takes its
    /// place, and the pid file names the new one.
    #[test]
    fn e2e_gateway_restart_detach_replaces_the_running_gateway() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let pid_path = home.join("gateway.pid");
        let mut old = SysCommand::new(cargo_bin("hermes"))
            .env("HERMES_HOME", home)
            .args(["gateway", "start"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn hermes gateway start");
        let _stop = StopGateway(&pid_path);
        let old_pid = wait_gateway_ready(&pid_path, &mut old);

        Command::cargo_bin("hermes")
            .expect("hermes binary")
            .env("HERMES_HOME", home)
            .env_remove("HERMES_RS_SESSION_TOPIC")
            .args(["gateway", "restart", "--detach"])
            .assert()
            .success();

        let status = wait_child_exit(&mut old, Instant::now() + EXIT_TIMEOUT);
        assert!(status.success(), "the old gateway ended with {status:?}");

        // The deployer watches the new gateway for 15 s before it reports.
        let log_path = home.join("logs/gateway-restart.log");
        let deadline = Instant::now() + READY_TIMEOUT;
        let log = loop {
            let log = fs::read_to_string(&log_path).unwrap_or_default();
            if log.contains("Gateway restarted") {
                break log;
            }
            assert!(Instant::now() < deadline, "no result in the log: {log}");
            thread::sleep(Duration::from_millis(100));
        };
        let new_pid = read_pid(&pid_path).expect("pid file of the new gateway");
        assert_ne!(new_pid, old_pid);
        assert!(signal("-0", new_pid), "the new gateway is gone: {log}");
        assert!(home.join("backup/hermes-gateway-prev").exists());
    }
}
