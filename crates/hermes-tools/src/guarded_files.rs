//! The file guard of the tools: the credential guard, applied to the path as written and to
//! the path after its links are resolved, plus the files of honor, which the agent must never
//! read or write.

use std::path::{Path, PathBuf};

use hermes_core::ToolError;

use crate::credential_guard::CredentialGuard;

/// File names (lower case) that belong to honor: the shared index with its sqlite side files
/// and the identity of the agent.
const HONOR_FILES: &[&str] = &[
    "honor.db",
    "honor.db-wal",
    "honor.db-shm",
    "honor.db-journal",
    "honor_agent_id",
];

/// The path with its links resolved. A file that does not exist yet is resolved through its
/// parent folder.
fn resolved(path: &Path) -> Option<PathBuf> {
    if let Ok(real) = std::fs::canonicalize(path) {
        return Some(real);
    }
    let name = path.file_name()?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty())?;
    std::fs::canonicalize(parent).ok().map(|dir| dir.join(name))
}

fn is_honor_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| HONOR_FILES.contains(&name.to_lowercase().as_str()))
}

/// Whether a file name belongs to honor. Honor files are guarded only while honor is enabled
/// in this process, and only under its root home.
pub fn is_honor_file(path: &Path) -> bool {
    if !crate::honor_switch::covers(path) {
        return false;
    }
    is_honor_name(path) || resolved(path).is_some_and(|real| is_honor_name(&real))
}

/// The path as written, then the path that its links lead to.
fn candidates(path: &Path) -> Vec<PathBuf> {
    let mut all = vec![path.to_path_buf()];
    if let Some(real) = resolved(path).filter(|real| real != path) {
        all.push(real);
    }
    all
}

/// Whether the tools must treat the file as protected.
pub fn is_protected_file(path: &Path) -> bool {
    is_honor_file(path)
        || candidates(path)
            .iter()
            .any(|p| crate::credential_guard::is_protected_file(p))
}

/// Refuses a read of a protected file, also through a link.
pub fn check_read_access(path: &Path) -> Result<(), ToolError> {
    if is_honor_file(path) {
        return Err(ToolError::ExecutionFailed(format!(
            "Access denied: '{}' is a protected credential file",
            path.display()
        )));
    }
    let guard = CredentialGuard::new();
    candidates(path)
        .iter()
        .try_for_each(|p| guard.check_read_access(p))
}

/// Refuses a write to a protected file, also through a link; the content is scanned for secrets.
pub fn check_write_access(path: &Path, content: &str) -> Result<(), ToolError> {
    if is_honor_file(path) {
        return Err(ToolError::ExecutionFailed(format!(
            "Write denied: '{}' is a protected credential file",
            path.display()
        )));
    }
    let guard = CredentialGuard::new();
    candidates(path)
        .iter()
        .try_for_each(|p| guard.check_write_access(p, content))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn honor_files_are_closed_for_file_tools() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        // Honor off guards nothing.
        assert!(check_read_access(&dir.path().join("honor.db")).is_ok());
        crate::honor_switch::enable(dir.path());
        // Only files under the root home are guarded.
        assert!(check_read_access(&outside.path().join("honor.db")).is_ok());
        for name in [
            "honor.db",
            "honor.db-wal",
            "honor.db-shm",
            "honor.db-journal",
            "honor_agent_id",
        ] {
            let path = dir.path().join(name);
            assert!(check_read_access(&path).is_err(), "{name}");
            assert!(check_write_access(&path, "x").is_err(), "{name}");
            assert!(is_protected_file(&path), "{name}");
            std::fs::write(&path, "x").unwrap();
            assert!(check_read_access(&path).is_err(), "{name}");
        }
        // A link with an innocent name leads to the same file.
        let link = dir.path().join("notes.txt");
        std::os::unix::fs::symlink(dir.path().join("honor.db"), &link).unwrap();
        assert!(check_read_access(&link).is_err());
        assert!(check_write_access(&link, "x").is_err());
        assert!(is_protected_file(&link));
        // A link to a credential file is refused too.
        std::fs::write(dir.path().join("tokens.json"), "{}").unwrap();
        let other = dir.path().join("plain.txt");
        std::os::unix::fs::symlink(dir.path().join("tokens.json"), &other).unwrap();
        assert!(check_read_access(&other).is_err());
        // sessions.db stays readable and ordinary files are open.
        std::fs::write(dir.path().join("sessions.db"), "x").unwrap();
        assert!(check_read_access(&dir.path().join("sessions.db")).is_ok());
        assert!(check_read_access(&dir.path().join("main.rs")).is_ok());
        crate::honor_switch::disable(dir.path());
        assert!(check_read_access(&dir.path().join("honor.db")).is_ok());
    }
}
