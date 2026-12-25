//! One process per bot token on this machine.
//!
//! Two processes that long-poll one bot get the same update, so the user gets two answers. The
//! pid file guards one Hermes home only; this lock guards the token across all homes, as
//! `acquire_scoped_lock` of the Python gateway does.

use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use sha2::{Digest, Sha256};
use tracing::warn;

use hermes_core::errors::GatewayError;

/// The lock is held while this value lives. The kernel drops it with the process, so a crash
/// leaves no stale lock behind.
pub type BotLock = Arc<File>;

/// Locks of this process: a second adapter for the same bot shares the lock, it is no rival.
static HELD: Mutex<BTreeMap<PathBuf, Weak<File>>> = Mutex::new(BTreeMap::new());

/// Take the lock of the bot with `token`. `Err`: another process reads this bot, the text names
/// it. `Ok(None)`: the lock file is not usable; the bot starts without it, because a state
/// folder that cannot be written is no reason for a dead bot.
pub fn acquire(token: &str) -> Result<Option<BotLock>, GatewayError> {
    let Some(dir) = lock_dir() else {
        warn!("no home folder: the Telegram bot starts without its lock");
        return Ok(None);
    };
    acquire_in(&dir, token)
}

/// `$XDG_STATE_HOME/hermes-rs/locks`, else `~/.local/state/hermes-rs/locks`. The XDG rules say
/// that a relative path is invalid; it would also give each working directory its own lock.
fn lock_dir() -> Option<PathBuf> {
    let absolute = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let state = absolute("XDG_STATE_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local/state")))?;
    Some(state.join("hermes-rs/locks"))
}

fn acquire_in(dir: &Path, token: &str) -> Result<Option<BotLock>, GatewayError> {
    // The name holds a part of the hash: a token must not be readable in a folder listing.
    let hash: String = Sha256::digest(token)
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let path = dir.join(format!("telegram-{hash}.lock"));

    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(lock) = held.get(&path).and_then(Weak::upgrade) {
        return Ok(Some(lock));
    }

    let opened = std::fs::create_dir_all(dir).and_then(|()| {
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
    });
    let mut file = match opened {
        Ok(file) => file,
        Err(e) => {
            warn!(path = %path.display(), error = %e, "the Telegram bot starts without its lock");
            return Ok(None);
        }
    };
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            let mut owner = String::new();
            let _ = file.read_to_string(&mut owner);
            let owner = match owner.trim() {
                "" => "unknown",
                pid => pid,
            };
            return Err(GatewayError::Platform(format!(
                "another process already reads this Telegram bot (PID {owner}, lock {}); \
                 stop it first",
                path.display()
            )));
        }
        Err(TryLockError::Error(e)) => {
            warn!(path = %path.display(), error = %e, "the Telegram bot starts without its lock");
            return Ok(None);
        }
    }
    // The pid is only for the error text of the other process; the lock is the file lock.
    let written = file
        .set_len(0)
        .and_then(|()| file.rewind())
        .and_then(|()| write!(file, "{}", std::process::id()));
    if let Err(e) = written {
        warn!(path = %path.display(), error = %e, "cannot write the pid to the Telegram lock");
    }

    let lock = Arc::new(file);
    held.insert(path, Arc::downgrade(&lock));
    Ok(Some(lock))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock_file(dir: &Path) -> PathBuf {
        std::fs::read_dir(dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
    }

    #[test]
    fn a_bot_of_another_process_is_refused_with_its_pid() {
        let dir = tempfile::tempdir().unwrap();
        // Create the file, then let go: a second handle stands for the other process.
        drop(acquire_in(dir.path(), "123:abc").unwrap().unwrap());
        let path = lock_file(dir.path());
        let other = File::options().write(true).open(&path).unwrap();
        other.try_lock().unwrap();
        std::fs::write(&path, "4242").unwrap();

        let error = acquire_in(dir.path(), "123:abc").unwrap_err().to_string();
        assert!(error.contains("PID 4242"), "{error}");
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(!error.contains("123:abc"), "{error}");

        // The other process ends: the bot is free again and the file names the new owner.
        drop(other);
        let _lock = acquire_in(dir.path(), "123:abc").unwrap().unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            std::process::id().to_string()
        );
    }

    #[test]
    fn another_token_and_the_same_process_are_no_rivals() {
        let dir = tempfile::tempdir().unwrap();
        let first = acquire_in(dir.path(), "1:a").unwrap().unwrap();
        let other = acquire_in(dir.path(), "2:b").unwrap().unwrap();
        assert!(!Arc::ptr_eq(&first, &other));
        let again = acquire_in(dir.path(), "1:a").unwrap().unwrap();
        assert!(Arc::ptr_eq(&first, &again));
    }

    #[test]
    fn an_unusable_folder_does_not_stop_the_bot() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(acquire_in(&file, "1:a").unwrap().is_none());
    }
}
