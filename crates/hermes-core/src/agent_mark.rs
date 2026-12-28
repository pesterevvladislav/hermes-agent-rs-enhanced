//! The mark of a process that a tool of the agent started. Programs that grant authority to
//! the owner (honor) refuse to do it inside such a process or below one.

use std::path::Path;

/// The environment variable that every process started by a tool of the agent carries.
pub const AGENT_MARK_ENV: &str = "HERMES_AGENT_PROCESS";

/// Most parents that the check walks up.
const MAX_DEPTH: usize = 64;

/// Marks a process that is about to start for a tool of the agent.
pub fn mark_agent_process(cmd: &mut tokio::process::Command) {
    cmd.env(AGENT_MARK_ENV, "1");
}

/// The same mark for a standard command.
pub fn mark_agent_std_process(cmd: &mut std::process::Command) {
    cmd.env(AGENT_MARK_ENV, "1");
}

/// Whether this process or one of its parents carries the mark. The parents are read from
/// `/proc`, up to pid 1, so a child that cleared its own environment is still found.
pub fn agent_descendant() -> bool {
    if marked_value(std::env::var_os(AGENT_MARK_ENV).as_deref()) {
        return true;
    }
    descendant_in(Path::new("/proc"), std::process::id())
}

fn marked_value(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| !v.is_empty())
}

fn parent_of(proc_root: &Path, pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    // The name of the program sits in brackets and may hold spaces: read after the last one.
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(1)?.parse().ok()
}

fn environ_marked(proc_root: &Path, pid: u32) -> bool {
    let Ok(raw) = std::fs::read(proc_root.join(pid.to_string()).join("environ")) else {
        return false;
    };
    let wanted = format!("{AGENT_MARK_ENV}=");
    raw.split(|b| *b == 0)
        .any(|entry| entry.starts_with(wanted.as_bytes()) && entry.len() > wanted.len())
}

/// The walk over a process tree rooted at `proc_root`, for the real `/proc` and for tests.
pub fn descendant_in(proc_root: &Path, pid: u32) -> bool {
    let mut current = pid;
    for _ in 0..MAX_DEPTH {
        let Some(parent) = parent_of(proc_root, current) else {
            return false;
        };
        if parent <= 1 {
            return false;
        }
        if environ_marked(proc_root, parent) {
            return true;
        }
        current = parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(root: &Path, pid: u32, ppid: u32, environ: &str) {
        let dir = root.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stat"), format!("{pid} (a b) S {ppid} 1 1 0\n")).unwrap();
        std::fs::write(dir.join("environ"), environ).unwrap();
    }

    #[test]
    fn agent_mark_found_in_parent_chain() {
        let root = tempfile::tempdir().unwrap();
        // 500 -> 400 (marked, env of the child cleared) -> 300 -> 1
        fake(root.path(), 500, 400, "PATH=/bin\0");
        fake(root.path(), 400, 300, &format!("{AGENT_MARK_ENV}=1\0"));
        fake(root.path(), 300, 1, "PATH=/bin\0");
        assert!(descendant_in(root.path(), 500));
        assert!(!descendant_in(root.path(), 300));
        // A chain without a mark ends at pid 1.
        let clean = tempfile::tempdir().unwrap();
        fake(clean.path(), 20, 10, "A=1\0");
        fake(clean.path(), 10, 1, "A=1\0");
        assert!(!descendant_in(clean.path(), 20));
        // A missing process ends the walk.
        assert!(!descendant_in(clean.path(), 999));

        let mut cmd = tokio::process::Command::new("true");
        mark_agent_process(&mut cmd);
        let envs: Vec<_> = cmd.as_std().get_envs().collect();
        assert!(envs
            .iter()
            .any(|(k, v)| *k == AGENT_MARK_ENV && v.is_some()));
        assert!(marked_value(Some(std::ffi::OsStr::new("1"))));
        assert!(!marked_value(Some(std::ffi::OsStr::new(""))));
        assert!(!marked_value(None));
    }
}
