//! E2E：真实 `hermes serve start` 子进程 + 磁盘上的 cron 任务 + `webhooks.json`，
//! cron 侧车 tick 后向 WireMock 投递 `cron_job_finished`；`--no-cron` 时不投递。
//!
//! 依赖 `HERMES_CRON_TICK_SECS`（由子进程设置）缩短 `hermes-cron` 轮询间隔；仅 Unix。

#[cfg(unix)]
mod unix {
    use assert_cmd::cargo::cargo_bin;
    use chrono::{Duration, Utc};
    use hermes_cron::CronJob;
    use serde_json::json;
    use std::fs;
    use std::path::Path;
    use std::process::{Command as SysCommand, Stdio};
    use std::thread;
    use std::time::{Duration as StdDuration, Instant};
    use tokio::time::{sleep, Duration as TokioDuration};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const WEBHOOK_WAIT_SECS: u64 = 45;
    const READY_TIMEOUT: StdDuration = StdDuration::from_secs(45);
    const EXIT_TIMEOUT: StdDuration = StdDuration::from_secs(30);
    /// With a 1 s cron tick, a job that (wrongly) runs fires well within this.
    const NO_RUN_WINDOW: StdDuration = StdDuration::from_secs(5);

    fn wait_serve_pid(pid_path: &Path, child: &mut std::process::Child) -> u32 {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("timeout waiting for {}", pid_path.display());
            }
            if let Ok(Some(status)) = child.try_wait() {
                panic!("serve exited before ready: {status}");
            }
            if let Ok(raw) = fs::read_to_string(pid_path) {
                if let Ok(pid) = raw.trim().parse::<u32>() {
                    return pid;
                }
            }
            thread::sleep(StdDuration::from_millis(100));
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
                panic!("timeout waiting for serve child to exit");
            }
            thread::sleep(StdDuration::from_millis(100));
        }
    }

    fn stop_child(child: &mut std::process::Child, pid: u32, pid_path: &Path) {
        let kill_st = SysCommand::new("kill")
            .args(["-INT", &pid.to_string()])
            .status()
            .expect("kill -INT");
        assert!(kill_st.success(), "kill -INT failed: {kill_st:?}");
        let status = wait_child_exit(child, Instant::now() + EXIT_TIMEOUT);
        assert!(
            status.success(),
            "serve should exit 0 after SIGINT, got {status:?}"
        );
        assert!(!pid_path.exists(), "serve.pid should be removed");
    }

    /// A free localhost port: bind ephemeral, read it, release it.
    fn free_port() -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let port = l.local_addr().expect("local addr").port();
        drop(l);
        port
    }

    fn prepare_home(home: &Path, job_id: &str, hook_url: &str) {
        let cron_dir = home.join("cron");
        fs::create_dir_all(&cron_dir).expect("cron dir");

        let mut job = CronJob::new("0 * * * *", "e2e serve cron probe");
        job.id = job_id.to_string();
        job.next_run = Some(Utc::now() - Duration::minutes(5));
        job.repeat = Some(1);
        let job_json = serde_json::to_string_pretty(&job).expect("serialize CronJob");
        fs::write(cron_dir.join(format!("{}.json", job.id)), job_json).expect("write job json");

        let webhooks = json!({
            "webhooks": [{
                "id": "w-e2e",
                "url": hook_url,
                "created_at": "2020-01-01T00:00:00Z"
            }]
        });
        fs::write(
            home.join("webhooks.json"),
            serde_json::to_vec_pretty(&webhooks).unwrap(),
        )
        .expect("webhooks.json");
    }

    /// Kill the serve child on drop so a failing assertion never leaks the
    /// process (and the inherited pipe keeps the test runner hanging).
    struct ChildGuard(std::process::Child);

    impl std::ops::Deref for ChildGuard {
        type Target = std::process::Child;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl std::ops::DerefMut for ChildGuard {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn spawn_serve(home: &Path, port: u16, extra_args: &[&str]) -> ChildGuard {
        let mut args: Vec<String> = vec![
            "serve".into(),
            "start".into(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string(),
        ];
        args.extend(extra_args.iter().map(|s| s.to_string()));
        ChildGuard(
            SysCommand::new(cargo_bin("hermes"))
                .env("HERMES_HOME", home)
                .env("HERMES_CRON_TICK_SECS", "1")
                .env_remove("OPENAI_API_KEY")
                .env_remove("ANTHROPIC_API_KEY")
                .env_remove("OPENROUTER_API_KEY")
                .env_remove("DASHSCOPE_API_KEY")
                .env_remove("MOONSHOT_API_KEY")
                .env_remove("MINIMAX_API_KEY")
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn hermes serve"),
        )
    }

    fn mock_server(rt: &tokio::runtime::Runtime) -> MockServer {
        rt.block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/hook"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server)
                .await;
            server
        })
    }

    #[test]
    fn serve_cron_completion_delivers_json_to_wiremock() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .expect("runtime");

        let mock = mock_server(&rt);
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let job_id = "e2e-serve-webhook-job";
        prepare_home(home, job_id, &format!("{}/hook", mock.uri()));

        let pid_path = home.join("serve.pid");
        let mut child = spawn_serve(home, free_port(), &[]);
        let file_pid = wait_serve_pid(&pid_path, &mut child);

        rt.block_on(async {
            let deadline = Instant::now() + StdDuration::from_secs(WEBHOOK_WAIT_SECS);
            loop {
                if Instant::now() > deadline {
                    panic!("timeout waiting for webhook POST to WireMock");
                }
                let n = mock.received_requests().await.map(|v| v.len()).unwrap_or(0);
                if n >= 1 {
                    break;
                }
                sleep(TokioDuration::from_millis(150)).await;
            }
        });

        let reqs = rt
            .block_on(mock.received_requests())
            .expect("received_requests");
        assert_eq!(reqs.len(), 1, "expected exactly one webhook POST");
        let body: serde_json::Value =
            serde_json::from_slice(reqs[0].body.as_slice()).expect("webhook JSON body");
        assert_eq!(body["event"], "cron_job_finished");
        assert_eq!(body["job_id"], job_id);
        assert_eq!(body["trigger"], "schedule");
        assert_eq!(
            body["ok"], false,
            "no API key → StubProvider fails; webhook still fires"
        );

        stop_child(&mut child, file_pid, &pid_path);
    }

    #[test]
    fn serve_no_cron_flag_does_not_run_jobs() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .expect("runtime");

        let mock = mock_server(&rt);
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        // Same due job as the webhook test: without --no-cron it fires in ~1 s.
        prepare_home(
            home,
            "e2e-serve-nocron-job",
            &format!("{}/hook", mock.uri()),
        );

        let pid_path = home.join("serve.pid");
        let mut child = spawn_serve(home, free_port(), &["--no-cron"]);
        let file_pid = wait_serve_pid(&pid_path, &mut child);

        thread::sleep(NO_RUN_WINDOW);

        let reqs = rt
            .block_on(mock.received_requests())
            .expect("received_requests");
        assert!(
            reqs.is_empty(),
            "--no-cron must not run jobs, got {} webhook POST(s)",
            reqs.len()
        );

        stop_child(&mut child, file_pid, &pid_path);
    }

    /// A later `serve start` writes its own pid into the file: the old one leaves it there.
    #[test]
    fn serve_keeps_the_pid_file_of_another_instance() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let pid_path = home.join("serve.pid");
        let mut child = spawn_serve(home, free_port(), &["--no-cron"]);
        let file_pid = wait_serve_pid(&pid_path, &mut child);
        // Let the server install its signal handler before the signal.
        thread::sleep(StdDuration::from_secs(2));
        fs::write(&pid_path, "1\n").unwrap();

        let sent = SysCommand::new("kill")
            .args(["-INT", &file_pid.to_string()])
            .status()
            .expect("kill -INT");
        assert!(sent.success());
        assert!(wait_child_exit(&mut child, Instant::now() + EXIT_TIMEOUT).success());

        assert_eq!(fs::read_to_string(&pid_path).unwrap(), "1\n");
    }
}
