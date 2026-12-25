//! The system clipboard: OSC 52 writes, and pictures read with `wl-paste` or `xclip`.

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

const ESC: char = '\x1b';
const BEL: char = '\x07';
const ST: &str = "\x1b\\";

/// The OSC 52 sequence that stores `text` in the terminal clipboard.
pub fn osc52_sequence(text: &str) -> String {
    use base64::Engine;
    let payload = base64::engine::general_purpose::STANDARD.encode(text);
    format!("{ESC}]52;c;{payload}{BEL}")
}

/// Wrap a sequence for tmux (`ESC Ptmux;` with every ESC doubled) or screen (`ESC P…ST`).
fn wrap_for_multiplexer(sequence: &str, tmux: bool, screen: bool) -> String {
    if tmux {
        let doubled = sequence.replace(ESC, &format!("{ESC}{ESC}"));
        format!("{ESC}Ptmux;{doubled}{ST}")
    } else if screen {
        format!("{ESC}P{sequence}{ST}")
    } else {
        sequence.to_owned()
    }
}

/// `true` when `wl-copy` took the text. Over SSH it would write the clipboard of
/// the remote machine, so it does not run there.
fn wl_copy(text: &str) -> bool {
    if std::env::var_os("SSH_TTY").is_some() {
        return false;
    }
    let Ok(mut child) = std::process::Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let written = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
    child.wait().is_ok_and(|status| status.success()) && written
}

/// Write `text` to the clipboard: `wl-copy` first, else the OSC 52 sequence of
/// the terminal on stdout.
pub fn copy_to_clipboard(text: &str) -> io::Result<()> {
    if wl_copy(text) {
        return Ok(());
    }
    let sequence = wrap_for_multiplexer(
        &osc52_sequence(text),
        std::env::var_os("TMUX").is_some(),
        std::env::var_os("STY").is_some(),
    );
    let mut stdout = io::stdout();
    stdout.write_all(sequence.as_bytes())?;
    stdout.flush()
}

/// Tell a user who looks elsewhere that the turn ended or a question waits: run
/// `display.notify_command`, else ring the terminal bell with an OSC 9 notification.
pub fn notify(command: Option<&str>, message: &str) {
    let Some(command) = command.filter(|command| !command.trim().is_empty()) else {
        let notification = wrap_for_multiplexer(
            &format!("{ESC}]9;{message}{BEL}"),
            std::env::var_os("TMUX").is_some(),
            std::env::var_os("STY").is_some(),
        );
        let mut stdout = io::stdout();
        let _ = write!(stdout, "{BEL}{notification}");
        let _ = stdout.flush();
        return;
    };
    let child = tokio::process::Command::new("sh")
        .args(["-c", command, "hermes", message])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match child {
        // Waiting reaps the process; the TUI does not wait for it.
        Ok(mut child) => drop(tokio::spawn(async move { child.wait().await })),
        Err(error) => tracing::warn!("display.notify_command did not start: {error}"),
    }
}

/// The picture in the system clipboard, saved under `<home>/images`. Wayland first, then
/// X11; `None` when there is no picture.
pub async fn save_image(home: &std::path::Path) -> Option<PathBuf> {
    let (extension, bytes) = read_image().await?;
    let directory = home.join("images");
    std::fs::create_dir_all(&directory).ok()?;
    let stamp = std::time::UNIX_EPOCH.elapsed().ok()?.as_millis();
    let path = directory.join(format!("clip_{stamp}.{extension}"));
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

async fn read_image() -> Option<(&'static str, Vec<u8>)> {
    // (list the offered types, read one of them)
    let backends: [(&[&str], &[&str]); 2] = [
        (&["wl-paste", "--list-types"], &["wl-paste", "--type"]),
        (
            &["xclip", "-selection", "clipboard", "-t", "TARGETS", "-o"],
            &["xclip", "-selection", "clipboard", "-o", "-t"],
        ),
    ];
    let formats = [
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("image/webp", "webp"),
        ("image/gif", "gif"),
    ];
    for (list, read) in backends {
        // The time limits are those of `hermes_cli/clipboard.py`.
        let Some(types) = output_of(list, 3).await else {
            continue;
        };
        let types = String::from_utf8_lossy(&types);
        for (mime, extension) in formats {
            if types.lines().any(|line| line.trim() == mime) {
                let command: Vec<&str> = read.iter().copied().chain([mime]).collect();
                let bytes = output_of(&command, 5).await?;
                return (!bytes.is_empty()).then_some((extension, bytes));
            }
        }
    }
    None
}

async fn output_of(command: &[&str], seconds: u64) -> Option<Vec<u8>> {
    let output = tokio::process::Command::new(command.first()?)
        .args(&command[1..])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(seconds), output)
        .await
        .ok()?
        .ok()?;
    output.status.success().then_some(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc52_encodes_a_known_vector() {
        // printf 'hi' | base64 = aGk=
        assert_eq!(osc52_sequence("hi"), "\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn osc52_encodes_utf8_text() {
        // printf 'привет' | base64 = 0L/RgNC40LLQtdGC
        assert_eq!(osc52_sequence("привет"), "\x1b]52;c;0L/RgNC40LLQtdGC\x07");
        assert_eq!(osc52_sequence(""), "\x1b]52;c;\x07");
    }

    #[test]
    fn tmux_wrapper_doubles_every_escape() {
        let sequence = osc52_sequence("hi");
        assert_eq!(
            wrap_for_multiplexer(&sequence, true, false),
            "\x1bPtmux;\x1b\x1b]52;c;aGk=\x07\x1b\\"
        );
    }

    #[test]
    fn screen_wrapper_keeps_the_sequence_as_is() {
        let sequence = osc52_sequence("hi");
        assert_eq!(
            wrap_for_multiplexer(&sequence, false, true),
            "\x1bP\x1b]52;c;aGk=\x07\x1b\\"
        );
    }

    #[test]
    fn plain_terminal_gets_the_raw_sequence() {
        let sequence = osc52_sequence("hi");
        assert_eq!(wrap_for_multiplexer(&sequence, false, false), sequence);
    }

    #[test]
    fn tmux_wins_over_screen() {
        let sequence = osc52_sequence("hi");
        assert_eq!(
            wrap_for_multiplexer(&sequence, true, true),
            wrap_for_multiplexer(&sequence, true, false)
        );
    }
}
