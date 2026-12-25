//! `-w`: a git worktree of its own for one run, as in the reference (`cli.py`,
//! `_setup_worktree` and `_cleanup_worktree`).
//!
//! No `.worktreeinclude` copy and no pruning of old worktrees; add
//! them when a repository needs its ignored files in the new tree.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The worktree of this run. On drop the process returns to the folder it came
/// from, and a tree without changes and without new commits is removed.
pub struct Worktree {
    came_from: PathBuf,
    repo: PathBuf,
    pub path: PathBuf,
    branch: String,
    base: String,
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        let error = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {}: {}", args.join(" "), error.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Keep the worktrees out of `git status` without a change to a tracked file.
fn exclude_worktrees(repo: &Path) -> Result<(), String> {
    let common = git(repo, &["rev-parse", "--git-common-dir"])?;
    let file = repo.join(common).join("info").join("exclude");
    let mut text = std::fs::read_to_string(&file).unwrap_or_default();
    if text.lines().any(|line| line == ".worktrees/") {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(".worktrees/\n");
    let parent = file.parent().ok_or("no git directory")?;
    std::fs::create_dir_all(parent)
        .and_then(|()| std::fs::write(&file, text))
        .map_err(|e| format!("{}: {e}", file.display()))
}

impl Worktree {
    /// Make `<repo>/.worktrees/hermes-<id>` on a new branch of `HEAD` and work there.
    pub fn enter() -> Result<Self, String> {
        let came_from = std::env::current_dir().map_err(|e| e.to_string())?;
        let repo = PathBuf::from(git(&came_from, &["rev-parse", "--show-toplevel"])?);
        let base = git(&repo, &["rev-parse", "HEAD"])?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let name = format!("hermes-{}", &id[..8]);
        let path = repo.join(".worktrees").join(&name);
        let branch = format!("hermes/{name}");
        exclude_worktrees(&repo)?;
        let target = path.to_str().ok_or("the worktree path is not UTF-8")?;
        git(&repo, &["worktree", "add", "-b", &branch, target, "HEAD"])?;
        std::env::set_current_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if std::env::var_os("TERMINAL_CWD").is_some() {
            std::env::set_var("TERMINAL_CWD", &path);
        }
        Ok(Self {
            came_from,
            repo,
            path,
            branch,
            base,
        })
    }

    fn untouched(&self) -> bool {
        git(&self.path, &["status", "--porcelain"]).is_ok_and(|out| out.is_empty())
            && git(&self.path, &["rev-parse", "HEAD"]).is_ok_and(|head| head == self.base)
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.came_from);
        let removed = self.untouched()
            && self.path.to_str().is_some_and(|path| {
                git(&self.repo, &["worktree", "remove", path]).is_ok()
                    && git(&self.repo, &["branch", "-D", &self.branch]).is_ok()
            });
        if !removed && self.path.exists() {
            eprintln!(
                "Worktree kept: {} (branch {})",
                self.path.display(),
                self.branch
            );
        }
    }
}
