//! Keys and tokens of the agent itself do not reach the commands it runs.
//! The names follow the reference `terminal_backends/local_env_policy.py`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::sync::{Mutex, OnceLock};

use tokio::process::Command;

const SUFFIXES: [&str; 8] = [
    "_API_KEY",
    "_API_TOKEN",
    "_APP_TOKEN",
    "_ACCESS_TOKEN",
    "_AUTH_TOKEN",
    "_BOT_TOKEN",
    "_CLIENT_SECRET",
    "_SIGNING_SECRET",
];

const PREFIXES: [&str; 2] = ["GATEWAY_RELAY_", "HERMES_DASHBOARD_"];

const NAMES: [&str; 11] = [
    "EMAIL_PASSWORD",
    "FAL_KEY",
    "GH_TOKEN",
    "GITHUB_COPILOT_TOKEN",
    "GITHUB_TOKEN",
    "HASS_TOKEN",
    "MODAL_TOKEN_ID",
    "MODAL_TOKEN_SECRET",
    "TOOL_GATEWAY_USER_TOKEN",
    "VOICE_TOOLS_OPENAI_KEY",
    "WEIXIN_TOKEN",
];

/// Whether an environment variable of this name holds a secret of the agent.
pub fn is_secret_env(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    SUFFIXES.iter().any(|s| name.ends_with(s))
        || PREFIXES.iter().any(|p| name.starts_with(p))
        || NAMES.contains(&name.as_str())
        || (name.starts_with("HERMES_") && (name.ends_with("_TOKEN") || name.ends_with("_KEY")))
}

/// Names of secrets of the user. They are removed too, unless the
/// `env_passthrough` tool named them.
const USER_SUFFIXES: [&str; 4] = ["_SECRET", "_PASSWORD", "_TOKEN", "_ACCESS_KEY"];

static PASSTHROUGH: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Let the commands inherit `name`. `false`: it is a secret of the agent
/// itself, which nothing passes through (as `register_env_passthrough` of the
/// reference).
// One list for the whole process, per session when chats must not share it.
pub fn allow_env_passthrough(name: &str) -> bool {
    if is_secret_env(name) {
        return false;
    }
    let mut names = PASSTHROUGH.lock().unwrap_or_else(|e| e.into_inner());
    names.insert(name.to_owned());
    true
}

/// Whether the commands of the agent do not inherit `name`.
pub fn is_removed(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    is_secret_env(name)
        || ((upper == "DATABASE_URL" || USER_SUFFIXES.iter().any(|s| upper.ends_with(s)))
            && !PASSTHROUGH
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(name))
}

static START_ENV: OnceLock<Vec<(OsString, OsString)>> = OnceLock::new();

/// The environment as this process got it, before it changed a variable. Empty when
/// [`hide_process_memory`] did not run.
pub fn start_env() -> &'static [(OsString, OsString)] {
    START_ENV.get().map_or(&[], Vec::as_slice)
}

/// Keep the other processes of the user, the commands of the agent among them,
/// out of the environment and the memory of this process (`/proc/<pid>/environ`,
/// ptrace). It also turns off core dumps.
pub fn hide_process_memory() {
    START_ENV.get_or_init(|| std::env::vars_os().collect());
    #[cfg(target_os = "linux")]
    // SAFETY: `PR_SET_DUMPABLE` takes integers only and touches no memory.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }
}

/// Remove the inherited secrets from the environment of `cmd`. A variable that
/// the caller set on `cmd` itself stays. Every command of an agent passes here, so it also gets
/// the Telegram topic and the chat of its session.
pub fn scrub_secret_env(cmd: &mut Command) {
    use crate::session_topic::{
        current_session_topic, SessionChat, SESSION_CHAT_ENV, SESSION_TOPIC_ENV,
    };
    if let Some(topic) = current_session_topic() {
        cmd.env(SESSION_TOPIC_ENV, topic);
    }
    if let Some(chat) = SessionChat::current().and_then(|c| serde_json::to_string(&c).ok()) {
        cmd.env(SESSION_CHAT_ENV, chat);
    }
    let explicit: Vec<_> = cmd
        .as_std()
        .get_envs()
        .filter(|(_, value)| value.is_some())
        .map(|(name, _)| name.to_owned())
        .collect();
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_removed) && !explicit.contains(&name) {
            cmd.env_remove(&name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_hidden_process_is_not_dumpable() {
        hide_process_memory();
        assert_eq!(unsafe { libc::prctl(libc::PR_GET_DUMPABLE) }, 0);
    }

    #[test]
    fn secrets_of_the_user_are_removed_until_passed_through() {
        for name in [
            "QA_DB_PASSWORD",
            "QA_APP_SECRET",
            "QA_NPM_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "DATABASE_URL",
        ] {
            assert!(is_removed(name), "{name}");
        }
        assert!(!is_removed("PATH"));
        assert!(allow_env_passthrough("QA_PASSED_TOKEN"));
        assert!(!is_removed("QA_PASSED_TOKEN"));
        assert!(!allow_env_passthrough("OPENAI_API_KEY"));
        assert!(is_removed("OPENAI_API_KEY"));
    }

    #[test]
    fn secret_names_are_recognized() {
        for name in [
            "OPENAI_API_KEY",
            "TELEGRAM_BOT_TOKEN",
            "SLACK_APP_TOKEN",
            "GH_TOKEN",
            "HERMES_POLICY_ADMIN_TOKEN",
            "QQ_CLIENT_SECRET",
        ] {
            assert!(is_secret_env(name), "{name}");
        }
        for name in [
            "PATH",
            "HOME",
            "HERMES_HOME",
            "HERMES_SESSION_CHAT_ID",
            "SSH_AUTH_SOCK",
            "KITTY_PUBLIC_KEY",
        ] {
            assert!(!is_secret_env(name), "{name}");
        }
    }
}
