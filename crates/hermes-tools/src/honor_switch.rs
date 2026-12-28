//! One process-wide switch for the honor guards. The deny patterns of the terminal and the
//! file names of the file guard act only after the CLI or the gateway has enabled honor for
//! this process; with honor off nothing changes. A process can serve several profiles: each
//! enabled root home is guarded until that same root is disabled.

use std::path::{Path, PathBuf};
use std::sync::RwLock;

static ROOTS: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

fn real(root_home: &Path) -> PathBuf {
    std::fs::canonicalize(root_home).unwrap_or_else(|_| root_home.to_path_buf())
}

/// Turns the guards on. Files of honor are protected under `root_home`, and under every root
/// that was enabled before.
pub fn enable(root_home: &Path) {
    let root = real(root_home);
    if let Ok(mut roots) = ROOTS.write() {
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
}

/// Turns the guards of one root off. The guards of other roots stay.
pub fn disable(root_home: &Path) {
    let root = real(root_home);
    if let Ok(mut roots) = ROOTS.write() {
        roots.retain(|known| *known != root);
    }
}

/// Whether honor is enabled for any root in this process.
pub fn enabled() -> bool {
    ROOTS.read().is_ok_and(|roots| !roots.is_empty())
}

/// Whether a path lies under any enabled root home.
pub fn covers(path: &Path) -> bool {
    let Ok(roots) = ROOTS.read() else {
        return false;
    };
    if roots.is_empty() {
        return false;
    }
    let real = std::fs::canonicalize(path).ok().or_else(|| {
        let name = path.file_name()?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty())?;
        std::fs::canonicalize(parent).ok().map(|dir| dir.join(name))
    });
    let checked = real.as_deref().unwrap_or(path);
    roots.iter().any(|root| checked.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_roots_are_guarded_and_one_disable_keeps_the_other() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        enable(first.path());
        enable(second.path());
        assert!(covers(&first.path().join("honor.db")));
        assert!(covers(&second.path().join("honor.db")));
        assert!(!covers(&outside.path().join("honor.db")));
        // A later config with honor off for the first root keeps the guard of the second.
        disable(first.path());
        assert!(!covers(&first.path().join("honor.db")));
        assert!(covers(&second.path().join("honor.db")));
        disable(second.path());
        assert!(!covers(&second.path().join("honor.db")));
    }
}
