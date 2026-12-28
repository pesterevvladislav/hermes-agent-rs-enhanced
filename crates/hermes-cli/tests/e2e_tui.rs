#![cfg(unix)]

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::FromRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct TerminalProcess(Child);

impl Drop for TerminalProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn open_terminal() -> io::Result<(File, File)> {
    open_terminal_with(100)
}

fn open_terminal_with(cols: u16) -> io::Result<(File, File)> {
    open_terminal_sized(24, cols)
}

fn open_terminal_sized(rows: u16, cols: u16) -> io::Result<(File, File)> {
    let mut master = -1;
    let mut slave = -1;
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // openpty returns two owned descriptors on success.
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &size,
        )
    } == -1
    {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) })
}

fn wait_for_output(
    receiver: &mpsc::Receiver<Vec<u8>>,
    output: &mut Vec<u8>,
    expected: impl Fn(&[u8]) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !expected(output) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let chunk = receiver.recv_timeout(remaining).unwrap_or_else(|error| {
            panic!(
                "PTY output did not reach the expected state: {error}. Output: {}",
                String::from_utf8_lossy(output)
            )
        });
        output.extend(chunk);
    }
}

#[test]
fn native_tui_renders_branding_accepts_goal_and_restores_terminal() {
    let home = tempfile::tempdir().unwrap();
    let (mut writer, slave) = open_terminal().unwrap();
    let mut reader = writer.try_clone().unwrap();
    let mut child = TerminalProcess(
        Command::new(env!("CARGO_BIN_EXE_hermes"))
            .env_clear()
            .env("HERMES_TUI_INLINE", "0")
            .env("HOME", home.path())
            .env("HERMES_HOME", home.path())
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave))
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(size @ 1..) = reader.read(&mut buffer) {
            if sender.send(buffer[..size].to_vec()).is_err() {
                break;
            }
        }
    });

    let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let mut output = Vec::new();
    wait_for_output(&receiver, &mut output, |raw| {
        let clean = csi.replace_all(raw, b"".as_slice());
        let text = String::from_utf8_lossy(&clean);
        text.contains("Hermes Agent (Rust)") && text.contains('❯')
    });
    writer.write_all(b"/go").unwrap();
    wait_for_output(&receiver, &mut output, |raw| {
        let clean = csi.replace_all(raw, b"".as_slice());
        String::from_utf8_lossy(&clean).contains("/goal")
    });
    writer.write_all(b"\t\r").unwrap();
    wait_for_output(&receiver, &mut output, |raw| {
        let clean = csi.replace_all(raw, b"".as_slice());
        String::from_utf8_lossy(&clean).contains("No goal set")
    });

    writer.write_all(b"/quit\r").unwrap();
    wait_for_output(&receiver, &mut output, |raw| {
        raw.windows(8).any(|bytes| bytes == b"\x1b[?1049l")
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "TUI did not exit after /quit");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "TUI exit status: {status}");
}

#[test]
fn yolo_command_toggles_auto_approve_and_reports_in_the_tui() {
    let home = tempfile::tempdir().unwrap();
    let (mut writer, slave) = open_terminal().unwrap();
    let mut reader = writer.try_clone().unwrap();
    let mut child = TerminalProcess(
        Command::new(env!("CARGO_BIN_EXE_hermes"))
            .env_clear()
            .env("HERMES_TUI_INLINE", "0")
            .env("HOME", home.path())
            .env("HERMES_HOME", home.path())
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave))
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(size @ 1..) = reader.read(&mut buffer) {
            if sender.send(buffer[..size].to_vec()).is_err() {
                break;
            }
        }
    });

    let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let mut output = Vec::new();
    wait_for_output(&receiver, &mut output, |raw| {
        let clean = csi.replace_all(raw, b"".as_slice());
        String::from_utf8_lossy(&clean).contains('❯')
    });
    // A new user is asked before a dangerous command, so the first toggle turns YOLO on.
    writer.write_all(b"/yolo\t\r").unwrap();
    wait_for_output(&receiver, &mut output, |raw| {
        let clean = csi.replace_all(raw, b"".as_slice());
        // The status row also shows the effort segment, so the line is clipped at 100 columns.
        String::from_utf8_lossy(&clean).contains("Be careful! The agent")
    });
    writer.write_all(b"/yolo\t\r").unwrap();
    wait_for_output(&receiver, &mut output, |raw| {
        let clean = csi.replace_all(raw, b"".as_slice());
        String::from_utf8_lossy(&clean).contains("YOLO mode: OFF")
    });

    writer.write_all(b"/quit\r").unwrap();
    wait_for_output(&receiver, &mut output, |raw| {
        raw.windows(8).any(|bytes| bytes == b"\x1b[?1049l")
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "TUI did not exit after /quit");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "TUI exit status: {status}");
}

#[test]
fn pty_frames_cover_cyrillic_paste_and_color_modes() {
    // One TUI process per case: the color mode comes from the environment.
    struct Session {
        _home: tempfile::TempDir,
        writer: File,
        receiver: mpsc::Receiver<Vec<u8>>,
        output: Vec<u8>,
        child: TerminalProcess,
    }

    impl Session {
        fn spawn(env: &[(&str, &str)]) -> Self {
            Self::spawn_sized(env, 24)
        }

        fn spawn_sized(env: &[(&str, &str)], rows: u16) -> Self {
            Self::spawn_in(tempfile::tempdir().unwrap(), env, rows)
        }

        fn spawn_in(home: tempfile::TempDir, env: &[(&str, &str)], rows: u16) -> Self {
            let (writer, slave) = open_terminal_sized(rows, 100).unwrap();
            let mut reader = writer.try_clone().unwrap();
            let mut command = Command::new(env!("CARGO_BIN_EXE_hermes"));
            command
                .env_clear()
                .env("HERMES_TUI_INLINE", "0")
                .env("HOME", home.path())
                .env("HERMES_HOME", home.path())
                .env("TERM", "xterm-256color")
                .stdin(Stdio::from(slave.try_clone().unwrap()))
                .stdout(Stdio::from(slave))
                .stderr(Stdio::null());
            for (key, value) in env {
                command.env(key, value);
            }
            let child = TerminalProcess(command.spawn().unwrap());
            let (sender, receiver) = mpsc::channel();
            std::thread::spawn(move || {
                let mut buffer = [0; 4096];
                while let Ok(size @ 1..) = reader.read(&mut buffer) {
                    if sender.send(buffer[..size].to_vec()).is_err() {
                        break;
                    }
                }
            });
            let mut session = Self {
                _home: home,
                writer,
                receiver,
                output: Vec::new(),
                child,
            };
            session.wait(|text| text.contains('❯'));
            session
        }

        fn text(&self) -> String {
            let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
            String::from_utf8_lossy(&csi.replace_all(&self.output, b"".as_slice())).into_owned()
        }

        fn wait_raw(&mut self, expected: impl Fn(&[u8]) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !expected(&self.output) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let chunk = self
                    .receiver
                    .recv_timeout(remaining)
                    .unwrap_or_else(|error| {
                        panic!(
                            "PTY output did not reach the expected state: {error}. Raw: {:?}",
                            String::from_utf8_lossy(&self.output)
                        )
                    });
                self.output.extend(chunk);
            }
        }

        fn wait(&mut self, expected: impl Fn(&str) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !expected(&self.text()) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let chunk = self
                    .receiver
                    .recv_timeout(remaining)
                    .unwrap_or_else(|error| {
                        panic!(
                            "PTY output did not reach the expected state: {error}. Output: {}",
                            self.text()
                        )
                    });
                self.output.extend(chunk);
            }
        }

        fn send(&mut self, bytes: &[u8]) {
            self.writer.write_all(bytes).unwrap();
        }

        fn quit(mut self) {
            // Clear the composer first: leftover text would turn /quit into a message.
            self.send(b"\x01\x7f");
            self.send(b"/quit\r");
            self.wait_raw(|raw| raw.windows(8).any(|bytes| bytes == b"\x1b[?1049l"));
            let deadline = Instant::now() + Duration::from_secs(10);
            let status = loop {
                if let Some(status) = self.child.0.try_wait().unwrap() {
                    break status;
                }
                assert!(Instant::now() < deadline, "TUI did not exit after /quit");
                std::thread::sleep(Duration::from_millis(10));
            };
            assert!(status.success(), "TUI exit status: {status}");
        }
    }

    // The TUI repaints each grapheme on its own with cursor moves between them,
    // so the cleaned output does not hold the expected words contiguously.
    fn contains_in_order(text: &str, expected: &str) -> bool {
        let mut chars = text.chars();
        expected
            .chars()
            .all(|wanted| chars.any(|candidate| candidate == wanted))
    }

    // An export needs a chat with a message: an empty chat is refused.
    let home = home_with_provider(&spawn_provider("answer-to-export"));
    let mut session = Session::spawn_in(home, &[], 24);
    session.send(b"hello\r");
    session.wait(|text| contains_in_order(text, "answer-to-export"));
    session.output.clear();
    session.send(b"/ex");
    session.wait(|text| contains_in_order(text, "/export"));
    session.output.clear();
    session.send(b"\r");
    let exports = session._home.path().join("exports");
    session.wait(|text| exports.is_dir() && contains_in_order(text, "Chat exported to"));
    assert_eq!(std::fs::read_dir(exports).unwrap().count(), 1);
    session.output.clear();
    let second = session._home.path().join("another chat.md");
    session.send(format!("/export {}\r", second.display()).as_bytes());
    session.wait(|_| second.is_file());
    session.quit();

    // Cyrillic input and a bracketed paste reach the composer.
    let mut session = Session::spawn(&[("COLORTERM", "truecolor")]);
    session.send("привет".as_bytes());
    session.wait(|text| contains_in_order(text, "привет"));
    session.send(b"\x1b[200~line one\nline two\x1b[201~");
    session.wait(|text| contains_in_order(text, "line one") && contains_in_order(text, "line two"));
    session.quit();

    // Light theme switches the palette to the light literals. On a tall window the startup
    // banner, up to the "Available Tools" header at its end, is drawn with the light colors.
    let mut session =
        Session::spawn_sized(&[("COLORTERM", "truecolor"), ("HERMES_TUI_LIGHT", "1")], 40);
    session.wait(|text| text.contains("Available Tools"));
    session.wait_raw(|raw| String::from_utf8_lossy(raw).contains("38;2;61;47;19"));
    session.quit();

    // The same on 24 rows: the bottom rows take one row more there, so the end of the banner
    // is cut off and the typed text carries the foreground color.
    let mut session = Session::spawn(&[("COLORTERM", "truecolor"), ("HERMES_TUI_LIGHT", "1")]);
    session.send(b"a");
    session.wait_raw(|raw| String::from_utf8_lossy(raw).contains("38;2;61;47;19"));
    session.quit();

    // Apple_Terminal without truecolor gets ANSI-256 indexes in the light theme.
    // Only the foreground roles are normalized (theme.ts:209-225, 782-793), so
    // some authored colors stay truecolor; the exact indexes are unit-tested.
    let mut session = Session::spawn(&[
        ("HERMES_TUI_LIGHT", "1"),
        ("TERM_PROGRAM", "Apple_Terminal"),
    ]);
    session.wait_raw(|raw| String::from_utf8_lossy(raw).contains("38;5;"));
    session.quit();
}

#[test]
fn pty_startup_and_keystroke_metrics() {
    // Numbers go to stderr; run with --nocapture to read them.
    let home = tempfile::tempdir().unwrap();
    let (mut writer, slave) = open_terminal().unwrap();
    let mut reader = writer.try_clone().unwrap();
    let started = Instant::now();
    let mut child = TerminalProcess(
        Command::new(env!("CARGO_BIN_EXE_hermes"))
            .env_clear()
            .env("HERMES_TUI_INLINE", "0")
            .env("HOME", home.path())
            .env("HERMES_HOME", home.path())
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave))
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(size @ 1..) = reader.read(&mut buffer) {
            if sender.send(buffer[..size].to_vec()).is_err() {
                break;
            }
        }
    });
    let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let mut output = Vec::new();
    let text = |output: &[u8]| {
        let clean = csi.replace_all(output, b"".as_slice());
        String::from_utf8_lossy(&clean).into_owned()
    };
    wait_for_output(&receiver, &mut output, |raw| text(raw).contains('❯'));
    let first_frame = started.elapsed();

    let mut latencies = Vec::new();
    for _ in 0..10 {
        let before = text(&output).matches('z').count();
        let sent = Instant::now();
        writer.write_all(b"z").unwrap();
        wait_for_output(&receiver, &mut output, |raw| {
            text(raw).matches('z').count() > before
        });
        latencies.push(sent.elapsed());
    }
    let pty_bytes = output.len();
    let status_text = std::fs::read_to_string(format!("/proc/{}/status", child.0.id())).unwrap();
    let peak_rss = status_text
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .map(|value| value.trim().to_owned())
        .unwrap_or_else(|| "?".into());
    latencies.sort();
    let millis = |duration: &Duration| duration.as_secs_f64() * 1000.0;
    let p50 = millis(&latencies[latencies.len() / 2]);
    let p95 = millis(&latencies[latencies.len() * 95 / 100]);
    eprintln!(
        "PTY METRICS first_frame_ms={:.1} key_p50_ms={:.1} key_p95_ms={:.1} pty_bytes={pty_bytes} peak_rss={peak_rss}",
        millis(&first_frame),
        p50,
        p95
    );
    assert!(p95 < 5000.0, "p95 key-to-frame latency {p95} ms");

    // Clear the typed z's so /quit is a command, not a message.
    writer.write_all(b"\x01\x7f").unwrap();
    writer.write_all(b"/quit\r").unwrap();
    wait_for_output(&receiver, &mut output, |raw| {
        raw.windows(8).any(|bytes| bytes == b"\x1b[?1049l")
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "TUI did not exit after /quit");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "TUI exit status: {status}");
}

#[test]
fn banner_tiers_follow_terminal_width() {
    let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    // (columns, strings that must appear, strings that must not appear)
    let cases: [(u16, &[&str], &[&str]); 3] = [
        (
            33,
            &["❯"],
            &[
                "Hermes Agent (Rust)",
                "Hermes (Rust)",
                "Messenger of the Digital Gods",
            ],
        ),
        (
            36,
            &["❯", "Hermes (Rust)", "Messenger of the Digital Gods"],
            &["Hermes Agent (Rust)"],
        ),
        (
            80,
            &["❯", "Hermes Agent (Rust)", "Messenger of the Digital Gods"],
            &[],
        ),
    ];
    for (cols, expected, absent) in cases {
        let home = tempfile::tempdir().unwrap();
        let (mut writer, slave) = open_terminal_with(cols).unwrap();
        let mut reader = writer.try_clone().unwrap();
        let mut child = TerminalProcess(
            Command::new(env!("CARGO_BIN_EXE_hermes"))
                .env_clear()
                .env("HERMES_TUI_INLINE", "0")
                .env("HOME", home.path())
                .env("HERMES_HOME", home.path())
                .env("TERM", "xterm-256color")
                .env("COLORTERM", "truecolor")
                .stdin(Stdio::from(slave.try_clone().unwrap()))
                .stdout(Stdio::from(slave))
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(size @ 1..) = reader.read(&mut buffer) {
                if sender.send(buffer[..size].to_vec()).is_err() {
                    break;
                }
            }
        });

        let mut output = Vec::new();
        wait_for_output(&receiver, &mut output, |raw| {
            let clean = csi.replace_all(raw, b"".as_slice());
            String::from_utf8_lossy(&clean).contains('❯')
        });
        // The first paint can arrive in several writes; drain until the screen
        // is quiet so the checks below see the whole frame.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            match receiver.recv_timeout(Duration::from_millis(400)) {
                Ok(chunk) => output.extend(chunk),
                Err(_) => break,
            }
        }
        let clean = csi.replace_all(&output, b"".as_slice());
        let text = String::from_utf8_lossy(&clean).into_owned();
        for needle in expected {
            assert!(
                text.contains(needle),
                "width {cols}: missing {needle:?} in {text:?}"
            );
        }
        for needle in absent {
            assert!(
                !text.contains(needle),
                "width {cols}: unexpected {needle:?} in {text:?}"
            );
        }

        writer.write_all(b"/quit\r").unwrap();
        wait_for_output(&receiver, &mut output, |raw| {
            raw.windows(8).any(|bytes| bytes == b"\x1b[?1049l")
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "width {cols}: TUI did not exit");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success(), "width {cols}: TUI exit status: {status}");
    }
}

/// Tracing output must never reach the terminal the TUI draws on: it goes to
/// `<HERMES_HOME>/logs/hermes.log`, which `hermes logs` reads.
#[test]
fn tracing_lines_go_to_the_log_file_not_over_the_tui() {
    let home = tempfile::tempdir().unwrap();
    let (mut writer, slave) = open_terminal().unwrap();
    let reader = writer.try_clone().unwrap();
    let mut child = TerminalProcess(
        Command::new(env!("CARGO_BIN_EXE_hermes"))
            .env_clear()
            .env("HOME", home.path())
            .env("HERMES_HOME", home.path())
            .env("TERM", "xterm-256color")
            .env("RUST_LOG", "trace")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave))
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let receiver = pump_answering_cursor_queries(reader, writer.try_clone().unwrap());

    let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let mut output = Vec::new();
    wait_for_output(&receiver, &mut output, |raw| {
        String::from_utf8_lossy(&csi.replace_all(raw, b"".as_slice())).contains('❯')
    });
    writer.write_all(b"/quit\r").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "TUI did not exit after /quit");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "TUI exit status: {status}");
    while let Ok(chunk) = receiver.recv_timeout(Duration::from_millis(200)) {
        output.extend(chunk);
    }

    let text = String::from_utf8_lossy(&csi.replace_all(&output, b"".as_slice())).into_owned();
    for level in [" TRACE ", " DEBUG ", " INFO ", " WARN ", " ERROR "] {
        assert!(
            !text.contains(level),
            "tracing {level:?} reached the TUI: {text:?}"
        );
    }
    let log = std::fs::read_to_string(home.path().join("logs").join("hermes.log"))
        .expect("logs/hermes.log is written in interactive mode");
    assert!(!log.is_empty(), "logs/hermes.log is empty");
}

fn run_and_quit(env: &[(&str, &str)]) -> Vec<u8> {
    let home = tempfile::tempdir().unwrap();
    let (mut writer, slave) = open_terminal().unwrap();
    let reader = writer.try_clone().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_hermes"));
    command
        .env_clear()
        .env("HOME", home.path())
        .env("HERMES_HOME", home.path())
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave))
        .stderr(Stdio::null());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = TerminalProcess(command.spawn().unwrap());
    let receiver = pump_answering_cursor_queries(reader, writer.try_clone().unwrap());
    let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let mut output = Vec::new();
    wait_for_output(&receiver, &mut output, |raw| {
        String::from_utf8_lossy(&csi.replace_all(raw, b"".as_slice())).contains('❯')
    });
    writer.write_all(b"/quit\r").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "TUI did not exit after /quit");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "TUI exit status: {status}");
    while let Ok(chunk) = receiver.recv_timeout(Duration::from_millis(200)) {
        output.extend(chunk);
    }
    output
}

/// Reads the PTY master in a thread and answers every cursor position query
/// (ESC[6n) like a real terminal does. Inline mode sends one at start and no more:
/// later the key reader could take the answer.
fn pump_answering_cursor_queries(mut reader: File, mut answers: File) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(size @ 1..) = reader.read(&mut buffer) {
            for _ in 0..buffer[..size]
                .windows(4)
                .filter(|w| *w == b"\x1b[6n")
                .count()
            {
                let _ = answers.write_all(b"\x1b[1;1R");
            }
            if sender.send(buffer[..size].to_vec()).is_err() {
                break;
            }
        }
    });
    receiver
}

/// Inline mode recreates its terminal on resize (ratatui keeps the viewport
/// height fixed). It must not ask the terminal for the cursor again: the key
/// reader takes the answer, and the TUI exits with an I/O error.
#[test]
fn inline_mode_redraws_on_resize_and_still_exits_cleanly() {
    let home = tempfile::tempdir().unwrap();
    let (mut writer, slave) = open_terminal().unwrap();
    let reader = writer.try_clone().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_hermes"));
    command
        .env_clear()
        .env("HOME", home.path())
        .env("HERMES_HOME", home.path())
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave))
        .stderr(Stdio::null());
    let mut child = TerminalProcess(command.spawn().unwrap());
    let receiver = pump_answering_cursor_queries(reader, writer.try_clone().unwrap());
    let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let mut output = Vec::new();
    wait_for_output(&receiver, &mut output, |raw| {
        String::from_utf8_lossy(&csi.replace_all(raw, b"".as_slice())).contains('❯')
    });
    let queries = |raw: &[u8]| raw.windows(4).filter(|w| *w == b"\x1b[6n").count();
    // A full redraw prints the prompt sign again.
    let prompts = |raw: &[u8]| String::from_utf8_lossy(raw).matches('❯').count();
    for (cols, rows) in [(80u16, 24u16), (120, 40)] {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // The master is the PTY end: TIOCSWINSZ sets the size the child reads.
        use std::os::fd::AsRawFd;
        assert_eq!(
            unsafe { libc::ioctl(writer.as_raw_fd(), libc::TIOCSWINSZ, &size) },
            0
        );
        let seen = prompts(&output);
        unsafe { libc::kill(child.0.id() as i32, libc::SIGWINCH) };
        wait_for_output(&receiver, &mut output, |raw| prompts(raw) > seen);
    }
    writer.write_all(b"/quit\r").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "TUI did not exit after /quit");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "TUI exit status: {status}");
    while let Ok(chunk) = receiver.recv_timeout(Duration::from_millis(200)) {
        output.extend(chunk);
    }
    assert!(!has(&output, b"\x1b[?1049l"));
    assert_eq!(queries(&output), 1, "only the start asks for the cursor");
}

/// Feeds the whole PTY output into a terminal emulator with scrollback and
/// returns every line (scrollback first, then the screen).
fn emulate(raw: &[u8], rows: u16, cols: u16) -> Vec<String> {
    let mut parser = vt100::Parser::new(
        std::num::NonZeroU16::new(rows).unwrap(),
        std::num::NonZeroU16::new(cols).unwrap(),
        5000,
    );
    parser.process(raw);
    all_lines(&mut parser, rows, cols)
}

/// The scrollback and the screen of a terminal of `rows` by `cols`.
fn all_lines(parser: &mut vt100::Parser, rows: u16, cols: u16) -> Vec<String> {
    // Window the whole scrollback: offset `o` shows combined lines [len-o, len-o+rows).
    parser.screen_mut().set_scrollback(usize::MAX);
    let len = parser.screen().scrollback();
    let mut lines = Vec::new();
    let mut start = 0;
    while start < len {
        parser.screen_mut().set_scrollback(len - start);
        let take = usize::from(rows).min(len - start);
        lines.extend(parser.screen().rows(0, cols).take(take));
        start += take;
    }
    parser.screen_mut().set_scrollback(0);
    lines.extend(parser.screen().rows(0, cols));
    lines
}

/// Inline mode prints history into the terminal scrollback, so a plain
/// terminal (here: vt100) keeps every line, in order, without repeats.
#[test]
fn inline_history_reaches_the_scrollback_in_order_without_repeats() {
    let home = tempfile::tempdir().unwrap();
    let (mut writer, slave) = open_terminal().unwrap();
    let reader = writer.try_clone().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_hermes"));
    command
        .env_clear()
        .env("HOME", home.path())
        .env("HERMES_HOME", home.path())
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave))
        .stderr(Stdio::null());
    let mut child = TerminalProcess(command.spawn().unwrap());
    let receiver = pump_answering_cursor_queries(reader, writer.try_clone().unwrap());
    let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let mut output = Vec::new();
    wait_for_output(&receiver, &mut output, |raw| {
        String::from_utf8_lossy(&csi.replace_all(raw, b"".as_slice())).contains('❯')
    });
    for command in ["/help", "/status", "/help"] {
        writer.write_all(command.as_bytes()).unwrap();
        writer.write_all(b"\t\r").unwrap();
        std::thread::sleep(Duration::from_millis(500));
        while let Ok(chunk) = receiver.try_recv() {
            output.extend(chunk);
        }
    }
    writer.write_all(b"/quit\r").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.0.try_wait().unwrap().is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "TUI did not exit after /quit");
        std::thread::sleep(Duration::from_millis(10));
    }
    while let Ok(chunk) = receiver.recv_timeout(Duration::from_millis(200)) {
        output.extend(chunk);
    }
    assert!(!has(&output, b"\x1b]52;"), "OSC 52 was written");
    let lines = emulate(&output, 24, 100);
    let text = lines.join("\n");
    assert!(text.contains("Hermes"), "banner missing:\n{text}");
    // Slash command output goes to the status line, so the history holds only
    // the banner: it must appear once, not once per redraw.
    let banners = lines
        .iter()
        .filter(|l| l.contains("Messenger of the Digital Gods"))
        .count();
    assert_eq!(banners, 1, "banner repeated:\n{text}");
}

fn has(raw: &[u8], needle: &[u8]) -> bool {
    raw.windows(needle.len()).any(|bytes| bytes == needle)
}

/// `@tui_pro` finds a nested file through the background index and shows it in the menu.
#[test]
fn at_search_menu_lists_a_nested_file() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(work.path().join("sub/dir")).unwrap();
    std::fs::File::create(work.path().join("sub/dir/tui_probe.rs")).unwrap();
    let (mut writer, slave) = open_terminal().unwrap();
    let reader = writer.try_clone().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_hermes"));
    command
        .env_clear()
        .env("HOME", home.path())
        .env("HERMES_HOME", home.path())
        .env("TERM", "xterm-256color")
        .current_dir(work.path())
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave))
        .stderr(Stdio::null());
    let _child = TerminalProcess(command.spawn().unwrap());
    let receiver = pump_answering_cursor_queries(reader, writer.try_clone().unwrap());
    let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let mut output = Vec::new();
    wait_for_output(&receiver, &mut output, |raw| {
        String::from_utf8_lossy(&csi.replace_all(raw, b"".as_slice())).contains('❯')
    });
    writer.write_all(b"@tui_pro").unwrap();
    wait_for_output(&receiver, &mut output, |raw| {
        emulate(raw, 24, 100)
            .join("\n")
            .contains("@file:sub/dir/tui_probe.rs")
    });
}

#[test]
fn default_mode_keeps_terminal_selection_and_fullscreen_mode_takes_it() {
    let mouse: [&[u8]; 4] = [
        b"\x1b[?1000h",
        b"\x1b[?1002h",
        b"\x1b[?1003h",
        b"\x1b[?1006h",
    ];
    let inline = run_and_quit(&[]);
    assert!(
        !has(&inline, b"\x1b[?1049h"),
        "default mode entered the alternate screen"
    );
    assert!(!has(&inline, b"\x1b[?1049l"));
    for code in mouse {
        assert!(
            !has(&inline, code),
            "default mode captured the mouse: {code:?}"
        );
    }
    assert!(!has(&inline, b"\x1b]52;"), "OSC 52 was written");

    let full = run_and_quit(&[("HERMES_TUI_INLINE", "0")]);
    assert!(has(&full, b"\x1b[?1049h"));
    assert!(
        mouse.iter().any(|code| has(&full, code)),
        "fullscreen did not capture the mouse"
    );
}

/// Minimal OpenAI-compatible server: every request gets one streamed answer.
/// Returns the base URL; the thread ends with the test process.
fn spawn_provider(answer: &'static str) -> String {
    spawn_provider_with(answer, 200)
}

/// Same server; a status other than 200 answers every request with that error.
fn spawn_provider_with(answer: &'static str, status: u16) -> String {
    spawn_provider_by(move |_| match status {
        200 => Reply::Text(answer),
        status => Reply::Error(status),
    })
}

/// What the fake provider says to one request.
enum Reply {
    Text(&'static str),
    /// The model asks for a tool: its name and its JSON arguments.
    Tool(&'static str, String),
    Error(u16),
}

/// The fake provider with its reply chosen from the text of each request.
fn spawn_provider_by(reply: impl Fn(&str) -> Reply + Send + Sync + 'static) -> String {
    let reply = std::sync::Arc::new(reply);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let reply = reply.clone();
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 65536];
                let mut len = 0;
                // read until the JSON body is complete (Content-Length)
                loop {
                    let n = stream.read(&mut buf[len..]).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    len += n;
                    let text = String::from_utf8_lossy(&buf[..len]).to_string();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let want = text[..head_end]
                            .to_lowercase()
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: ")?.trim().parse().ok())
                            .unwrap_or(0usize);
                        if len >= head_end + 4 + want {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&buf[..len]).to_string();
                let (message, finish) = match reply(&request) {
                    Reply::Error(status) => {
                        let body =
                            r#"{"error":{"message":"PROVIDER-BROKEN-77","type":"server_error"}}"#;
                        let _ = write!(
                            stream,
                            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        return;
                    }
                    Reply::Text(answer) => (
                        serde_json::json!({"role":"assistant","content":answer}),
                        "stop",
                    ),
                    Reply::Tool(name, arguments) => (
                        serde_json::json!({"role":"assistant","content":null,"tool_calls":[{"index":0,"id":"call-1","type":"function","function":{"name":name,"arguments":arguments}}]}),
                        "tool_calls",
                    ),
                };
                if !request.contains("\"stream\":true") {
                    let body = serde_json::json!({"id":"x","object":"chat.completion","created":0,"model":"test-model","choices":[{"index":0,"message":message,"finish_reason":finish}],"usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}}).to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    return;
                }
                let chunk = serde_json::json!({"choices":[{"index":0,"delta":message,"finish_reason":null}]});
                let done = serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}],"usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}});
                let body = format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n");
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    url
}

/// The model calls a tool, the program runs it, and the answer of the model
/// reaches the window after the model has read the result.
#[test]
fn a_tool_call_of_the_model_runs_and_its_result_goes_back() {
    let home = home_with_provider(&spawn_provider_by(|request| {
        if request.contains("\"tool_call_id\"") {
            assert!(request.contains("TOOL-RAN-"), "no result: {request}");
            Reply::Text("TOOL-ANSWER")
        } else {
            let arguments = r#"{"command":"echo TOOL-RAN-$((6*7))"}"#;
            Reply::Tool("terminal", arguments.to_string())
        }
    }));
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("run it\r");
    hermes.wait_for("TOOL-ANSWER");
    hermes.exit_with(CTRL_C);
}

/// A rate limit and a server error are answered by a new try, and the user gets
/// the answer.
#[test]
fn a_429_and_a_500_are_tried_again() {
    for status in [429, 500] {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let home = home_with_provider(&spawn_provider_by(move |_| {
            match calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => Reply::Error(status),
                _ => Reply::Text("AFTER-THE-RETRY"),
            }
        }));
        let mut hermes = Hermes::start(home.path(), &[], &[]);
        hermes.send("hi\r");
        hermes.wait_for("AFTER-THE-RETRY");
        hermes.exit_with(CTRL_C);
    }
}

/// A real request reaches the provider and the answer lands in the history once.
#[test]
fn inline_answer_from_the_provider_lands_in_history_once() {
    let text = chat_once(spawn_provider("PONG-ANSWER-42"), "PONG-ANSWER-42");
    assert_eq!(
        text.matches("PONG-ANSWER-42").count(),
        1,
        "answer count:\n{text}"
    );
    assert_eq!(
        text.matches("ping").count(),
        1,
        "request echo count:\n{text}"
    );
}

/// The answer of a turn stands between two bars as wide as the window (100 columns here),
/// under the header, once, with the text from the first column.
#[test]
fn inline_answer_stands_between_two_full_width_bars_under_the_header() {
    let text = chat_once(spawn_provider("BLOCK-ANSWER-7"), "☤ Hermes");
    let rows: Vec<&str> = text.lines().collect();
    let bars = rows.iter().filter(|row| **row == "─".repeat(100)).count();
    assert_eq!(bars, 2, "bar rows:\n{text}");
    assert_eq!(text.matches("☤ Hermes").count(), 1, "header count:\n{text}");
    assert_eq!(
        text.matches("BLOCK-ANSWER-7").count(),
        1,
        "answer count:\n{text}"
    );
    let header = rows
        .iter()
        .position(|row| row.contains("☤ Hermes"))
        .unwrap();
    assert_eq!(rows[header + 1].trim(), "BLOCK-ANSWER-7", "{text}");
    assert_eq!(rows[header - 1], "─".repeat(100), "{text}");
    assert_eq!(rows[header + 2], "─".repeat(100), "{text}");
}

/// An answer taller than two screens scrolls into the terminal history:
/// the lines that can be read stay in order and none repeats.
#[test]
fn inline_long_answer_scrolls_into_history_in_order() {
    let answer = (1..=60)
        .map(|n| format!("LINE-{n:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let text = chat_once(spawn_provider(answer.leak()), "LINE-60");
    let seen: Vec<u32> = text
        .lines()
        .filter_map(|l| {
            l.trim()
                .trim_start_matches('┊')
                .trim()
                .strip_prefix("LINE-")?
                .get(..2)?
                .parse()
                .ok()
        })
        .collect();
    assert_eq!(seen.first(), Some(&1), "first line missing:\n{text}");
    assert_eq!(seen.last(), Some(&60), "last line missing:\n{text}");
    assert_eq!(seen.len(), 60, "lines lost or repeated: {seen:?}");
    assert!(
        seen.windows(2).all(|w| w[1] == w[0] + 1),
        "lines out of order or repeated: {seen:?}"
    );
}

/// A provider error is shown once and the session still quits cleanly.
#[test]
fn inline_provider_error_is_shown_once() {
    let text = chat_once(spawn_provider_with("", 400), "PROVIDER-BROKEN-77");
    assert_eq!(
        text.matches("PROVIDER-BROKEN-77").count(),
        1,
        "error count:\n{text}"
    );
    assert_eq!(
        text.matches("ping").count(),
        1,
        "request echo count:\n{text}"
    );
}

/// Sends "ping", waits for `marker` on screen, quits, returns the emulated screen text.
fn chat_once(url: String, marker: &str) -> String {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.yaml"),
        format!(
            "model: openai:test-model\nllm_providers:\n  openai:\n    api_key: test-key\n    base_url: {url}\n"
        ),
    )
    .unwrap();
    let (mut writer, slave) = open_terminal().unwrap();
    let reader = writer.try_clone().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_hermes"));
    command
        .env_clear()
        .env("HOME", home.path())
        .env("HERMES_HOME", home.path())
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave))
        .stderr(Stdio::null());
    let mut child = TerminalProcess(command.spawn().unwrap());
    let receiver = pump_answering_cursor_queries(reader, writer.try_clone().unwrap());
    let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let mut output = Vec::new();
    wait_for_output(&receiver, &mut output, |raw| {
        String::from_utf8_lossy(&csi.replace_all(raw, b"".as_slice())).contains('❯')
    });
    writer.write_all(b"ping\r").unwrap();
    wait_for_output(&receiver, &mut output, |raw| has(raw, marker.as_bytes()));
    writer.write_all(b"/quit\r").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "TUI did not exit after /quit");
        std::thread::sleep(Duration::from_millis(10));
    }
    while let Ok(chunk) = receiver.recv_timeout(Duration::from_millis(200)) {
        output.extend(chunk);
    }
    // Exit keeps the main screen and never writes a selection to the clipboard.
    assert!(!has(&output, b"\x1b[?1049"), "alternate screen used");
    assert!(!has(&output, b"\x1b]52;"), "OSC 52 written");
    emulate(&output, 24, 100).join("\n")
}

/// What the recording provider saw.
struct Recorded {
    /// Bodies of the chat requests, in arrival order.
    requests: std::sync::Mutex<Vec<String>>,
    /// The client of the first request went away (the turn was interrupted).
    first_dropped: std::sync::atomic::AtomicBool,
}

/// An OpenAI-compatible server that records every chat request. The first
/// request streams `FIRST-PART` and then stays silent until the client drops
/// the connection (or 60 s pass); later requests answer `ANSWER-<n>` at once.
fn spawn_slow_first_provider() -> (String, std::sync::Arc<Recorded>) {
    let recorded = std::sync::Arc::new(Recorded {
        requests: std::sync::Mutex::new(Vec::new()),
        first_dropped: std::sync::atomic::AtomicBool::new(false),
    });
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let shared = recorded.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let recorded = shared.clone();
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 65536];
                let mut len = 0;
                loop {
                    let n = stream.read(&mut buf[len..]).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    len += n;
                    let text = String::from_utf8_lossy(&buf[..len]).to_string();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let want = text[..head_end]
                            .to_lowercase()
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: ")?.trim().parse().ok())
                            .unwrap_or(0usize);
                        if len >= head_end + 4 + want {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&buf[..len]).to_string();
                if !request.contains("\"messages\"") {
                    // Not a chat request (a model list, a probe): an empty answer.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 404 X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    return;
                }
                let index = {
                    let mut requests = recorded.requests.lock().unwrap();
                    requests.push(request.clone());
                    requests.len() - 1
                };
                let delta = |content: &str, finish: serde_json::Value| serde_json::json!({"choices":[{"index":0,"delta":{"role":"assistant","content":content},"finish_reason":finish}]});
                if index == 0 {
                    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                    let first =
                        format!("data: {}\n\n", delta("FIRST-PART", serde_json::Value::Null));
                    if stream.write_all(head.as_bytes()).is_err()
                        || stream.write_all(first.as_bytes()).is_err()
                    {
                        return;
                    }
                    // The client does not send anything more: a read that returns 0
                    // bytes means it closed the connection.
                    stream
                        .set_read_timeout(Some(Duration::from_millis(100)))
                        .unwrap();
                    let deadline = Instant::now() + Duration::from_secs(60);
                    let mut scratch = [0u8; 64];
                    while Instant::now() < deadline {
                        match stream.read(&mut scratch) {
                            Ok(0) => {
                                recorded
                                    .first_dropped
                                    .store(true, std::sync::atomic::Ordering::SeqCst);
                                return;
                            }
                            Ok(_) => {}
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                                ) => {}
                            Err(_) => {
                                recorded
                                    .first_dropped
                                    .store(true, std::sync::atomic::Ordering::SeqCst);
                                return;
                            }
                        }
                    }
                    return;
                }
                let answer = format!("ANSWER-{index}");
                if !request.contains("\"stream\":true") {
                    let body = serde_json::json!({"id":"x","object":"chat.completion","created":0,"model":"test-model","choices":[{"index":0,"message":{"role":"assistant","content":answer},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}}).to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    return;
                }
                let chunk = delta(&answer, serde_json::Value::Null);
                let done = serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}});
                let body = format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n");
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    (url, recorded)
}

/// The text of the last user message of a recorded chat request.
fn last_user_text(request: &str) -> String {
    let body = &request[request.find("\r\n\r\n").map_or(0, |at| at + 4)..];
    let json: serde_json::Value = serde_json::from_str(body).expect("chat request is JSON");
    json["messages"]
        .as_array()
        .and_then(|messages| messages.iter().rev().find(|m| m["role"] == "user"))
        .and_then(|message| message["content"].as_str())
        // The request carries the send time in front: `[Wed 2026-12-23 ...] text`.
        .and_then(|content| content.split_once("] "))
        .map(|(_, text)| text)
        .expect("a user message with its send time")
        .to_owned()
}

/// Enter during a turn queues the text and the turn goes on. Ctrl+Enter (the
/// kitty sequence `ESC [ 13 ; 5 u`) puts the text behind the queued one, stops the
/// turn, and the next turn takes both as one message. On exit the kitty flags are
/// popped.
#[test]
fn ctrl_enter_interrupts_the_turn_and_sends_the_queue_with_the_text() {
    let (url, recorded) = spawn_slow_first_provider();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.yaml"),
        format!(
            "model: openai:test-model\nllm_providers:\n  openai:\n    api_key: test-key\n    base_url: {url}\n"
        ),
    )
    .unwrap();
    let (mut writer, slave) = open_terminal().unwrap();
    let reader = writer.try_clone().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_hermes"));
    command
        .env_clear()
        .env("HOME", home.path())
        .env("HERMES_HOME", home.path())
        .env("TERM", "xterm-kitty")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave))
        .stderr(Stdio::null());
    let mut child = TerminalProcess(command.spawn().unwrap());
    let receiver = pump_answering_cursor_queries(reader, writer.try_clone().unwrap());
    let csi = regex::bytes::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap();
    let mut output = Vec::new();
    wait_for_output(&receiver, &mut output, |raw| {
        String::from_utf8_lossy(&csi.replace_all(raw, b"".as_slice())).contains('❯')
    });
    assert!(
        has(&output, b"\x1b[>1u"),
        "the kitty flags were not pushed at start"
    );
    let on_screen = |raw: &[u8], text: &str| emulate(raw, 24, 100).join("\n").contains(text);
    let chat_requests = || recorded.requests.lock().unwrap().len();

    writer.write_all(b"first question\r").unwrap();
    wait_for_output(&receiver, &mut output, |raw| on_screen(raw, "FIRST-PART"));
    assert_eq!(chat_requests(), 1);

    // Enter during the turn: the text waits in the queue, the turn goes on.
    writer.write_all(b"older text\r").unwrap();
    wait_for_output(&receiver, &mut output, |raw| {
        on_screen(raw, "queued (1)") && on_screen(raw, "older text")
    });
    std::thread::sleep(Duration::from_millis(700));
    while let Ok(chunk) = receiver.try_recv() {
        output.extend(chunk);
    }
    assert_eq!(chat_requests(), 1, "Enter must not start another request");
    assert!(
        !recorded
            .first_dropped
            .load(std::sync::atomic::Ordering::SeqCst),
        "Enter must not interrupt the turn"
    );
    assert!(on_screen(&output, "FIRST-PART"), "the turn went on");

    // Ctrl+Enter: the turn stops and the queue goes out with the new text at its end.
    writer.write_all(b"urgent text\x1b[13;5u").unwrap();
    wait_for_output(&receiver, &mut output, |raw| on_screen(raw, "ANSWER-1"));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !recorded
        .first_dropped
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        assert!(
            Instant::now() < deadline,
            "the first request stayed open after Ctrl+Enter"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let texts: Vec<String> = recorded
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| last_user_text(request))
        .collect();
    assert_eq!(
        texts,
        ["first question", "older text\nurgent text"],
        "the next turn takes the queued text and the Ctrl+Enter text together"
    );
    let screen = emulate(&output, 24, 100).join("\n");
    assert!(
        !screen.contains("queued ("),
        "the queue is empty at the end:\n{screen}"
    );

    writer.write_all(b"/quit\r").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "TUI did not exit after /quit");
        std::thread::sleep(Duration::from_millis(10));
    }
    while let Ok(chunk) = receiver.recv_timeout(Duration::from_millis(200)) {
        output.extend(chunk);
    }
    assert!(
        has(&output, b"\x1b[<1u"),
        "the kitty flags were not popped at exit"
    );
}

/// A terminal that is not on the list never gets the kitty flags.
#[test]
fn unknown_terminal_gets_no_keyboard_protocol() {
    let output = run_and_quit(&[]);
    assert!(
        !has(&output, b"\x1b[>1u"),
        "flags pushed for xterm-256color"
    );
    assert!(
        !has(&output, b"\x1b[<1u"),
        "flags popped for xterm-256color"
    );
}

/// One running `hermes` on a 24x100 terminal with the home `home`.
struct Hermes {
    child: TerminalProcess,
    keys: File,
    receiver: mpsc::Receiver<Vec<u8>>,
    output: Vec<u8>,
}

impl Hermes {
    fn start(home: &std::path::Path, args: &[&str], env: &[(&str, &str)]) -> Self {
        let (keys, slave) = open_terminal().unwrap();
        let reader = keys.try_clone().unwrap();
        let answers = keys.try_clone().unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_hermes"));
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", home)
            .env("HERMES_HOME", home)
            .env("TERM", "xterm-256color")
            .envs(env.iter().copied())
            .args(args)
            .current_dir(home)
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave))
            .stderr(Stdio::null());
        let child = TerminalProcess(command.spawn().unwrap());
        let mut hermes = Self {
            child,
            keys,
            receiver: pump_answering_cursor_queries(reader, answers),
            output: Vec::new(),
        };
        hermes.wait_for("❯");
        hermes
    }

    fn send(&mut self, bytes: &str) {
        self.keys.write_all(bytes.as_bytes()).unwrap();
    }

    fn screen(&self) -> String {
        emulate(&self.output, 24, 100).join("\n")
    }

    fn wait_for(&mut self, needle: &str) {
        self.wait_screen(needle, true);
    }

    fn wait_gone(&mut self, needle: &str) {
        self.wait_screen(needle, false);
    }

    /// Like `wait_for_output`, but a failure shows the rendered screen.
    fn wait_screen(&mut self, needle: &str, shown: bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.screen().contains(needle) != shown {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.receiver.recv_timeout(remaining) {
                Ok(chunk) => self.output.extend(chunk),
                Err(error) => panic!(
                    "waited for {needle:?} shown={shown}: {error}. Screen:\n{}",
                    self.screen()
                ),
            }
        }
    }

    /// Ctrl+C on an idle, empty composer leaves the program. A turn that still
    /// ends takes the first press, so the keys go again after a second.
    fn exit_with(&mut self, keys: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut again = Instant::now();
        while self.child.0.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "TUI did not exit");
            if Instant::now() >= again {
                again = Instant::now() + Duration::from_secs(1);
                self.send(keys);
            }
            while let Ok(chunk) = self.receiver.recv_timeout(Duration::from_millis(10)) {
                self.output.extend(chunk);
            }
        }
    }
}

/// `kill` leaves the terminal as it was: line mode with echo.
#[test]
fn sigterm_gives_the_terminal_its_mode_back() {
    use std::os::fd::AsRawFd;
    let home = home_with_provider("http://127.0.0.1:9/v1");
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    // The master end reports the mode of the terminal of the child.
    let line_mode = |keys: &File| {
        let mut mode = unsafe { std::mem::zeroed::<libc::termios>() };
        assert_eq!(unsafe { libc::tcgetattr(keys.as_raw_fd(), &mut mode) }, 0);
        mode.c_lflag & (libc::ICANON | libc::ECHO) == libc::ICANON | libc::ECHO
    };
    assert!(!line_mode(&hermes.keys), "the TUI is in raw mode");

    unsafe { libc::kill(hermes.child.0.id() as i32, libc::SIGTERM) };
    hermes.exit_with("");

    assert!(line_mode(&hermes.keys), "the terminal stays in raw mode");
}

/// A smaller and then a larger window: the answer stays one time, no row repeats.
#[test]
fn a_resized_window_keeps_each_answer_row_once() {
    use std::os::fd::AsRawFd;
    let home = home_with_provider(&spawn_provider("RESIZE-ANSWER"));
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    let mut parser = vt100::Parser::new(
        std::num::NonZeroU16::new(24).unwrap(),
        std::num::NonZeroU16::new(100).unwrap(),
        5000,
    );
    let mut fed = 0;
    let mut feed = |hermes: &mut Hermes, parser: &mut vt100::Parser| {
        let quiet = Instant::now() + Duration::from_millis(700);
        while let Ok(chunk) = hermes
            .receiver
            .recv_timeout(quiet.saturating_duration_since(Instant::now()))
        {
            hermes.output.extend(chunk);
        }
        parser.process(&hermes.output[fed..]);
        fed = hermes.output.len();
    };
    hermes.send("hi\r");
    hermes.wait_for("RESIZE-ANSWER");

    for (rows, cols) in [(14u16, 60u16), (24, 100)] {
        feed(&mut hermes, &mut parser);
        parser.screen_mut().set_size(
            std::num::NonZeroU16::new(rows).unwrap(),
            std::num::NonZeroU16::new(cols).unwrap(),
        );
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        assert_eq!(
            unsafe { libc::ioctl(hermes.keys.as_raw_fd(), libc::TIOCSWINSZ, &size) },
            0
        );
        unsafe { libc::kill(hermes.child.0.id() as i32, libc::SIGWINCH) };
    }
    feed(&mut hermes, &mut parser);

    let lines = all_lines(&mut parser, 24, 100);
    let answers = lines
        .iter()
        .filter(|line| line.contains("RESIZE-ANSWER"))
        .count();
    assert_eq!(answers, 1, "{}", lines.join("\n"));
    hermes.exit_with(CTRL_C);
}

/// `/copy` gives the answer to `wl-copy`; OSC 52 alone does not work in every terminal.
#[test]
fn copy_gives_the_answer_to_wl_copy() {
    use std::os::unix::fs::PermissionsExt;
    let home = home_with_provider(&spawn_provider("COPY-ANSWER"));
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let copied = home.path().join("copied.txt");
    let fake = bin.join("wl-copy");
    std::fs::write(&fake, "#!/bin/sh\ncat > \"$COPIED\"\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path = format!("{}:/usr/bin:/bin", bin.display());
    let env = [
        ("PATH", path.as_str()),
        ("COPIED", copied.to_str().unwrap()),
    ];
    let mut hermes = Hermes::start(home.path(), &[], &env);
    hermes.send("hi\r");
    hermes.wait_for("COPY-ANSWER");
    hermes.send("/copy\r");
    hermes.wait_for("is in the clipboard");
    assert_eq!(std::fs::read_to_string(&copied).unwrap(), "COPY-ANSWER");
    hermes.exit_with(CTRL_C);
}

/// Ctrl+D in the session list deletes the selected session after a Yes.
#[test]
fn ctrl_d_in_the_session_list_deletes_the_session() {
    let home = home_with_provider(&spawn_provider("x"));
    let sessions = home.path().join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let old = sessions.join("old-one.json");
    std::fs::write(
        &old,
        r#"{"messages":[{"role":"User","content":"OLD-TOPIC"}]}"#,
    )
    .unwrap();

    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("/sessions\r");
    hermes.wait_for("OLD-TOPIC");
    hermes.send("\x04");
    hermes.wait_for("cannot be undone");
    // "No" is first: Enter alone must not delete.
    hermes.send("\r");
    hermes.wait_for("OLD-TOPIC");
    assert!(old.exists(), "a No answer deleted the session");
    hermes.send("\x04");
    hermes.wait_for("cannot be undone");
    hermes.send(DOWN);
    hermes.send("\r");
    // The list opens again, and it is empty now.
    hermes.wait_for("No saved sessions found");
    assert!(!old.exists());
    hermes.exit_with(CTRL_C);
}

const UP: &str = "\x1b[A";
const DOWN: &str = "\x1b[B";
const CTRL_C: &str = "\x03";
/// Esc as a CSI u sequence: two raw `ESC` bytes in a row read as one key.
const ESC: &str = "\x1b[27u";

/// A temporary home whose model is the fake provider at `url`.
fn home_with_provider(url: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.yaml"),
        format!(
            "model: openai:test-model\nllm_providers:\n  openai:\n    api_key: test-key\n    base_url: {url}\n"
        ),
    )
    .unwrap();
    home
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn request_count(recorded: &Recorded) -> usize {
    recorded.requests.lock().unwrap().len()
}

/// Item 12: Esc opens no hidden mode. Esc Esc keeps the draft in the history;
/// on an empty composer it opens /rewind.
#[test]
fn double_esc_keeps_the_program_and_the_draft() {
    let home = tempfile::tempdir().unwrap();
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("draft-words");
    hermes.wait_for("draft-words");
    hermes.send(ESC);
    hermes.send(ESC);
    hermes.wait_gone("draft-words");
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        hermes.child.0.try_wait().unwrap().is_none(),
        "Esc Esc closed the program"
    );
    hermes.send(UP);
    hermes.send("-back");
    hermes.wait_for("draft-words-back");

    hermes.send(CTRL_C);
    hermes.wait_gone("draft-words-back");
    hermes.send(ESC);
    hermes.wait_for("Esc again");
    hermes.send(ESC);
    hermes.wait_for("Nothing to rewind");
    hermes.exit_with("/quit\r");
}

/// Item 12: Esc Esc during a turn with an empty composer interrupts it.
#[test]
fn double_esc_interrupts_the_running_turn() {
    let (url, recorded) = spawn_slow_first_provider();
    let home = home_with_provider(&url);
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("first-words\r");
    hermes.wait_for("FIRST-PART");
    hermes.send(ESC);
    hermes.send(ESC);
    wait_until("the turn was not interrupted", || {
        recorded
            .first_dropped
            .load(std::sync::atomic::Ordering::SeqCst)
    });
}

/// `/undo` puts the removed prompt back into the input field.
#[test]
fn undo_gives_the_prompt_back_to_the_input_field() {
    let url = spawn_provider("FINE-ANSWER");
    let home = home_with_provider(&url);
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("/undo\r");
    hermes.wait_for("Nothing to undo");
    hermes.send("first-words\r");
    hermes.wait_for("FINE-ANSWER");
    hermes.send("/undo\r");
    hermes.wait_for("Last exchange undone");
    hermes.send("-again");
    hermes.wait_for("first-words-again");
    hermes.send(CTRL_C);
    hermes.wait_gone("first-words-again");
    hermes.exit_with("/quit\r");
}

#[test]
fn cd_moves_the_working_folder() {
    let url = spawn_provider("FINE-ANSWER");
    let home = home_with_provider(&url);
    let target = tempfile::tempdir().unwrap();
    std::fs::create_dir(target.path().join("sub-folder-41")).unwrap();
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send(&format!("/cd {}\r", target.path().display()));
    hermes.wait_for("[Working folder: ");
    // A relative path starts in the new folder.
    hermes.send("/cd sub-folder-41\r");
    hermes.wait_for("sub-folder-41]");
    hermes.send("/cd no-such-folder\r");
    hermes.wait_for("Cannot change the folder");
    hermes.exit_with("/quit\r");
}

/// Item 13: Ctrl+L redraws the screen; the chat goes on.
#[test]
fn ctrl_l_keeps_the_conversation() {
    let (url, recorded) = spawn_slow_first_provider();
    let home = home_with_provider(&url);
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("one-words\r");
    hermes.wait_for("FIRST-PART");
    hermes.send(CTRL_C);
    hermes.wait_for("Interrupted");
    hermes.send("\x0c");
    hermes.send("two-words\r");
    wait_until("no second request", || request_count(&recorded) == 2);
    let requests = recorded.requests.lock().unwrap();
    assert!(
        requests[1].contains("one-words"),
        "Ctrl+L dropped the conversation: {}",
        requests[1]
    );
}

/// Item 15: the input history is in `<home>/.hermes_history` and returns
/// after a restart.
#[test]
fn input_history_survives_a_restart() {
    let home = home_with_provider(&spawn_provider("fine"));
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("remember-me\r");
    hermes.wait_for("fine");
    hermes.exit_with(CTRL_C);

    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send(UP);
    hermes.send("-again");
    hermes.wait_for("remember-me-again");
    let file = std::fs::read_to_string(home.path().join(".hermes_history")).unwrap();
    assert!(file.contains("\n+remember-me\n"), "history file: {file:?}");
}

/// Item 15: `--continue` and `/resume` of a session without a history file
/// fill the history with the user messages of that session.
#[test]
fn resumed_session_fills_the_input_history() {
    let home = home_with_provider(&spawn_provider("fine"));
    let history = home.path().join(".hermes_history");
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("from-the-session\r");
    hermes.wait_for("fine");
    hermes.exit_with(CTRL_C);
    let session = std::fs::read_dir(home.path().join("sessions"))
        .unwrap()
        .filter_map(|entry| entry.ok()?.path().file_stem()?.to_str().map(str::to_owned))
        .next()
        .expect("a saved session");

    let _ = std::fs::remove_file(&history);
    let mut hermes = Hermes::start(home.path(), &["--continue"], &[]);
    hermes.send(UP);
    hermes.send("-continued");
    hermes.wait_for("from-the-session-continued");
    hermes.send(CTRL_C);
    hermes.wait_gone("from-the-session-continued");
    hermes.exit_with(CTRL_C);

    let _ = std::fs::remove_file(&history);
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send(&format!("/resume {session}\r"));
    hermes.wait_for("fine");
    hermes.send(UP);
    hermes.send("-resumed");
    hermes.wait_for("from-the-session-resumed");
}

/// Item 16: the arrow up recalls the history while a turn runs.
#[test]
fn history_is_there_during_a_turn() {
    let (url, _recorded) = spawn_slow_first_provider();
    let home = home_with_provider(&url);
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("long-turn\r");
    hermes.wait_for("FIRST-PART");
    hermes.send(UP);
    hermes.send("-again");
    hermes.wait_for("long-turn-again");
}

/// Item 17: `/new` keeps the input history.
#[test]
fn new_session_keeps_the_input_history() {
    let home = home_with_provider(&spawn_provider("fine"));
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("kept-words\r");
    hermes.wait_for("fine");
    // In inline mode the old rows stay in the scrollback, so wait for the note.
    hermes.send("/new\r");
    hermes.wait_for("Start a new session?");
    hermes.send("\r");
    hermes.wait_for("New session started");
    hermes.send(UP);
    hermes.send(UP);
    hermes.send("-again");
    hermes.wait_for("kept-words-again");
}

/// Item 57: `/steer` and `/stop` typed during a turn are in the history.
#[test]
fn steer_and_stop_are_in_the_history() {
    let (url, recorded) = spawn_slow_first_provider();
    let home = home_with_provider(&url);
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("long-turn\r");
    hermes.wait_for("FIRST-PART");
    hermes.send("/steer look-left\r");
    hermes.send("/stop\r");
    wait_until("the turn was not stopped", || {
        recorded
            .first_dropped
            .load(std::sync::atomic::Ordering::SeqCst)
    });
    hermes.wait_for("Interrupted");
    hermes.send(UP);
    hermes.send(UP);
    hermes.send("-again");
    hermes.wait_for("/steer look-left-again");
}

/// Item 59: the text of `/background <task>` reaches the agent.
#[test]
fn background_task_text_reaches_the_model() {
    let (url, recorded) = spawn_slow_first_provider();
    let home = home_with_provider(&url);
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("/background count the files\r");
    wait_until("no request for the task", || request_count(&recorded) == 1);
    let requests = recorded.requests.lock().unwrap();
    // The text can start with the send time in brackets.
    let text = last_user_text(&requests[0]);
    assert!(
        text == "count the files" || text.ends_with("] count the files"),
        "got {text:?}"
    );
}

/// Item 60: Ctrl+C during a turn clears a draft first and the turn goes on.
#[test]
fn ctrl_c_clears_the_draft_before_it_interrupts_the_turn() {
    let (url, recorded) = spawn_slow_first_provider();
    let home = home_with_provider(&url);
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    let dropped = || {
        recorded
            .first_dropped
            .load(std::sync::atomic::Ordering::SeqCst)
    };
    hermes.send("long-turn\r");
    hermes.wait_for("FIRST-PART");
    hermes.send("draft-words");
    hermes.wait_for("draft-words");
    hermes.send(CTRL_C);
    hermes.wait_gone("draft-words");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!dropped(), "the first Ctrl+C interrupted the turn");
    hermes.send(CTRL_C);
    wait_until("the second Ctrl+C did not interrupt", dropped);
}

/// Item 62: Ctrl+G edits the draft in `$EDITOR`.
#[test]
fn ctrl_g_edits_the_draft_in_the_editor() {
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("editor.sh");
    std::fs::write(&script, "printf '%s' \"$(cat \"$1\")-edited\" > \"$1\"\n").unwrap();
    let editor = format!("/bin/sh {}", script.display());
    let mut hermes = Hermes::start(home.path(), &[], &[("EDITOR", &editor)]);
    hermes.send("draft-words");
    hermes.wait_for("draft-words");
    hermes.send("\x07");
    hermes.wait_for("draft-words-edited");
    // The terminal is back: keys still reach the composer, then leave it.
    hermes.send("-more");
    hermes.wait_for("draft-words-edited-more");
    hermes.send(CTRL_C);
    hermes.wait_gone("draft-words-edited-more");
    hermes.exit_with(CTRL_C);
}

/// Item 63: `!cmd` runs in the terminal tool and never reaches the model.
#[test]
fn bang_line_runs_a_shell_command() {
    let (url, recorded) = spawn_slow_first_provider();
    let home = home_with_provider(&url);
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("!echo $((40+2))-mark\r");
    hermes.wait_for("42-mark");
    assert_eq!(request_count(&recorded), 0, "the model was asked");
}

/// Item 64: keys that are waiting are taken before the next frame.
#[test]
fn waiting_keys_share_one_frame() {
    let home = tempfile::tempdir().unwrap();
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    let frames = |raw: &[u8]| raw.windows(6).filter(|w| *w == b"\x1b[?25h").count();
    let before = frames(&hermes.output);
    // A composer row holds 96 cells: the end mark starts the third row.
    let text = "abcdefghij".repeat(19) + "ab-pasted-end";
    hermes.send(&text);
    hermes.wait_for("-pasted-end");
    let drawn = frames(&hermes.output) - before;
    assert!(drawn < 50, "{} keys drew {drawn} frames", text.len());
    let typed: String = hermes
        .screen()
        .lines()
        .skip_while(|line| !line.contains('❯'))
        .flat_map(|line| line.chars().filter(|c| c.is_ascii_lowercase() || *c == '-'))
        .collect();
    assert!(typed.contains(&text), "text lost: {typed}");
}

/// The numbers of the `LINE-nn` rows of an answer, in the order they are on screen.
fn answer_lines(text: &str) -> Vec<u32> {
    text.lines()
        .filter_map(|line| {
            line.trim()
                .trim_start_matches('┊')
                .trim()
                .strip_prefix("LINE-")?
                .get(..2)?
                .parse()
                .ok()
        })
        .collect()
}

/// A provider whose answer streams `first`, waits for `release`, then streams
/// `rest` and ends the turn.
fn spawn_gated_provider(first: String, rest: &'static str) -> (String, mpsc::Sender<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (release, gate) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = vec![0u8; 65536];
            let mut len = 0;
            loop {
                let n = stream.read(&mut buf[len..]).unwrap_or(0);
                if n == 0 {
                    break;
                }
                len += n;
                let text = String::from_utf8_lossy(&buf[..len]).to_string();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let want = text[..head_end]
                        .to_lowercase()
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: ")?.trim().parse().ok())
                        .unwrap_or(0usize);
                    if len >= head_end + 4 + want {
                        break;
                    }
                }
            }
            if !String::from_utf8_lossy(&buf[..len]).contains("\"stream\":true") {
                let _ = write!(
                    stream,
                    "HTTP/1.1 404 X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                continue;
            }
            let chunk = |content: &str| serde_json::json!({"choices":[{"index":0,"delta":{"role":"assistant","content":content},"finish_reason":null}]});
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {}\n\n",
                chunk(&first)
            );
            let _ = gate.recv_timeout(Duration::from_secs(30));
            let done = serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}});
            let _ = write!(
                stream,
                "data: {}\n\ndata: {done}\n\ndata: [DONE]\n\n",
                chunk(rest)
            );
        }
    });
    (url, release)
}

/// Item 53: printing an answer into the scrollback never erases the window, and
/// the terminal gets each frame as one synchronized update.
#[test]
fn inline_history_insert_does_not_erase_the_window() {
    let answer = (1..=60)
        .map(|n| format!("LINE-{n:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let home = home_with_provider(&spawn_provider(answer.leak()));
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    let start = hermes.output.len();
    hermes.send("ping\r");
    hermes.wait_for("LINE-60");
    let turn = &hermes.output[start..];
    for erase in [&b"\x1b[J"[..], b"\x1b[0J", b"\x1b[2J"] {
        assert!(!has(turn, erase), "the window was erased: {erase:?}");
    }
    assert!(
        has(turn, b"\x1b[?2026h") && has(turn, b"\x1b[?2026l"),
        "no synchronized update"
    );
    hermes.exit_with("/quit\r");
}

/// Item 54: the rows of a long answer go to the scrollback while it streams, and
/// the finished turn does not print them again.
#[test]
fn inline_streaming_answer_keeps_every_line_before_the_turn_ends() {
    let first = (1..=60).map(|n| format!("LINE-{n:02}\n")).collect();
    let (url, release) = spawn_gated_provider(first, "TAIL-99");
    let home = home_with_provider(&url);
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("ping\r");
    let all: Vec<u32> = (1..=60).collect();
    // The provider holds the turn open: every line must reach the terminal before it ends.
    wait_for_output(&hermes.receiver, &mut hermes.output, |raw| {
        answer_lines(&emulate(raw, 24, 100).join("\n")) == all
    });
    release.send(()).unwrap();
    hermes.wait_for("TAIL-99");
    hermes.exit_with("/quit\r");
    let text = hermes.screen();
    assert_eq!(answer_lines(&text), all, "after the turn:\n{text}");
    assert_eq!(text.matches("TAIL-99").count(), 1, "{text}");
    assert_eq!(text.matches("☤ Hermes").count(), 1, "{text}");
}

/// A stand-in for a system tool, first in `PATH`.
fn fake_tool(home: &std::path::Path, name: &str, script: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join(name), format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    format!("{}:/usr/bin:/bin", bin.display())
}

/// Item 55: `/paste` and an empty bracketed paste attach the clipboard picture, and `/image`
/// attaches a file.
#[test]
fn clipboard_and_file_pictures_are_attached_to_the_draft() {
    // A real 1x1 PNG: the content check refuses bytes that only look like a picture by name.
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8,
        0xFF, 0xFF, 0x3F, 0x00, 0x05, 0xFE, 0x02, 0xFE, 0xA7, 0x35, 0x81, 0x84, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let home = home_with_provider("http://127.0.0.1:9/v1");
    let clip = home.path().join("clip.png");
    std::fs::write(&clip, TINY_PNG).unwrap();
    let path = fake_tool(
        home.path(),
        "wl-paste",
        &format!(
            "[ \"$1\" = --list-types ] && {{ echo image/png; exit; }}\ncat '{}'",
            clip.display()
        ),
    );
    std::fs::write(home.path().join("dot.png"), TINY_PNG).unwrap();
    let mut hermes = Hermes::start(home.path(), &[], &[("PATH", &path)]);
    hermes.send("/paste\r");
    hermes.wait_for("[Image #1]");
    hermes.send("\x1b[200~\x1b[201~");
    hermes.wait_for("[Image #2]");
    hermes.send("\x15/image dot.png\r");
    hermes.wait_for("❯ [Image #1]");
    // The stored copy is named by the hash of its bytes, and the
    // two clipboard pictures and dot.png are the same bytes, so images/ holds one file.
    let saved = std::fs::read_dir(home.path().join("images")).unwrap();
    assert_eq!(saved.count(), 1);
    hermes.send("\x15");
    hermes.exit_with("/quit\r");
}

/// Item 90: the end of a turn runs `display.notify_command` once.
#[test]
fn a_finished_turn_runs_the_notify_command_once() {
    let home = home_with_provider(&spawn_provider("done-90"));
    let config = home.path().join("config.yaml");
    let mut yaml = std::fs::read_to_string(&config).unwrap();
    yaml.push_str("display:\n  notify_command: 'echo \"$1\" >> notified'\n");
    std::fs::write(&config, yaml).unwrap();
    let notified = home.path().join("notified");
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("ping\r");
    hermes.wait_for("done-90");
    wait_until("the notify command", || notified.exists());
    // A shell line has no model turn and rings nothing.
    hermes.send("!echo shell-$((45+45))\r");
    hermes.wait_for("shell-90");
    hermes.exit_with("/quit\r");
    let calls = std::fs::read_to_string(&notified).unwrap();
    assert_eq!(calls, "Hermes: turn finished\n");
}

/// `/restart` replaces the process with the same binary: the same terminal shows the same chat
/// again and the note of the new process.
#[test]
fn restart_opens_the_same_chat_in_the_same_terminal() {
    fn in_order(text: &str, expected: &str) -> bool {
        let mut chars = text.chars();
        expected
            .chars()
            .all(|wanted| chars.any(|candidate| candidate == wanted))
    }

    let home = home_with_provider(&spawn_provider("RESTART-ANSWER-7"));
    let mut hermes = Hermes::start(home.path(), &[], &[]);
    hermes.send("marker-before-restart\r");
    hermes.wait_for("RESTART-ANSWER-7");
    hermes.send("/restart\r");
    // Only the new process draws this note.
    hermes.wait_for("was restarted");
    let screen = hermes.screen();
    assert!(
        in_order(&screen, "marker-before-restart")
            && in_order(&screen, "hermes-rs was restarted. Go on with the work."),
        "screen after restart:\n{screen}"
    );
    assert!(
        hermes.child.0.try_wait().unwrap().is_none(),
        "the process ended instead of replacing itself"
    );
    // The start state of a chat is taken once by the new process.
    let dir = home.path().join("restart");
    let left = std::fs::read_dir(&dir)
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(left, 0, "restart files left in {dir:?}");
    hermes.exit_with(CTRL_C);
}
