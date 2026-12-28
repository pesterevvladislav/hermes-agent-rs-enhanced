//! The bot continues a chat whose terminal is closed: a message waits in the topic of the chat,
//! and the bot starts `hermes --resume=ID chat --from-topic` in the folder of the chat.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_config::GatewayConfig;
use hermes_core::AgentError;
use hermes_tools::topic_store::{self, TopicOwner, TopicStore};
use tokio::process::Command;

/// The file of this program. After a new build replaced it, the system adds ` (deleted)` to the
/// name of the old file; the new build has the name without it.
pub(crate) fn binary_path(exe: PathBuf) -> PathBuf {
    match exe
        .to_str()
        .and_then(|name| name.strip_suffix(" (deleted)"))
    {
        Some(name) => PathBuf::from(name),
        None => exe,
    }
}

/// The chats that need a process now. `running` have one already.
// Each bot sees the chats of all profiles. The lock of the chat lets one process run
// the turn; compare `owner.home` with the home of the bot if two bots start too many processes.
fn due(home: &Path, running: &HashSet<String>) -> Result<Vec<TopicOwner>, AgentError> {
    let mut owners = TopicStore::open(home)?.waiting()?;
    owners.retain(|owner| {
        !running.contains(&owner.session_id)
            && !topic_store::chat_is_open(&owner.home, &owner.session_id)
    });
    Ok(owners)
}

/// The process that runs one turn of the chat of `owner`. No argument holds the text.
fn chat_command(exe: &Path, owner: &TopicOwner) -> Command {
    let mut command = Command::new(exe);
    command
        .arg(format!("--resume={}", owner.session_id))
        .args(["chat", "--from-topic"])
        .current_dir(&owner.cwd)
        .env("HERMES_HOME", &owner.home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

/// Run the chat of `owner` for its waiting messages. An error says why the chat did not run.
async fn run_chat(exe: &Path, owner: &TopicOwner) -> Result<(), String> {
    if !owner.cwd.is_dir() {
        return Err(format!(
            "the folder {} of the chat does not exist",
            owner.cwd.display()
        ));
    }
    let output = chat_command(exe, owner)
        .output()
        .await
        .map_err(|error| format!("{}: {error}", exe.display()))?;
    if output.status.success() {
        return Ok(());
    }
    Err(reason(&String::from_utf8_lossy(&output.stderr))
        .unwrap_or_else(|| output.status.to_string()))
}

/// The last line that a failed chat wrote: the text that goes to the topic.
fn reason(said: &str) -> Option<String> {
    let last = said.lines().rev().find(|line| !line.trim().is_empty())?;
    let last = hermes_intelligence::redact::Redactor::new().redact(last);
    Some(last.chars().take(500).collect())
}

/// The messages of the chat of `owner` wait no more: a chat that cannot run is not started
/// again for them.
fn give_up(home: &Path, owner: &TopicOwner) -> Result<(), AgentError> {
    let store = TopicStore::open(home)?;
    let mut messages = store.unsaved(&owner.session_id)?;
    messages.extend(store.take(&owner.session_id)?);
    store.confirm(&messages)
}

/// Tell the topic of `owner` that its chat did not run, and end the wait of its messages.
async fn report_failure(config: &GatewayConfig, home: PathBuf, owner: TopicOwner, why: &str) {
    let chat = owner.clone();
    let dropped = tokio::task::spawn_blocking(move || give_up(&home, &chat)).await;
    if !matches!(dropped, Ok(Ok(()))) {
        tracing::warn!(chat = %owner.session_id, "the messages of a chat that did not run still wait");
    }
    let to = format!("telegram:{}", owner.address);
    let text = format!("The chat {} did not run: {why}", owner.session_id);
    let sent = match crate::live_messaging::telegram_adapter_for_send(config) {
        Ok(adapter) => crate::live_messaging::send_telegram_text(&adapter, &to, &text).await,
        Err(error) => Err(error),
    };
    if let Err(error) = sent {
        tracing::warn!(%error, chat = %owner.session_id, why, "the failure of a closed chat did not reach its topic");
    }
}

/// The task of the bot: each second, start a process for each closed chat with messages.
pub async fn continue_closed_chats(config: GatewayConfig) {
    let home = hermes_config::hermes_home();
    let exe = match std::env::current_exe() {
        Ok(exe) => binary_path(exe),
        Err(error) => {
            tracing::warn!(%error, "closed chats are not continued: this program has no file");
            return;
        }
    };
    let running = Arc::new(Mutex::new(HashSet::new()));
    let mut last_error = String::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let (store_home, busy) = (home.clone(), running.lock().unwrap().clone());
        let owners = tokio::task::spawn_blocking(move || due(&store_home, &busy)).await;
        let owners = match owners {
            Ok(Ok(owners)) => owners,
            Ok(Err(error)) => {
                // One line for one cause, not one line each second.
                let error = error.to_string();
                if error != last_error {
                    tracing::warn!(%error, "the topic store cannot be read");
                    last_error = error;
                }
                continue;
            }
            Err(_) => continue,
        };
        last_error.clear();
        for owner in owners {
            running.lock().unwrap().insert(owner.session_id.clone());
            let (config, home, exe, running) =
                (config.clone(), home.clone(), exe.clone(), running.clone());
            tokio::spawn(async move {
                let id = owner.session_id.clone();
                if let Err(why) = run_chat(&exe, &owner).await {
                    report_failure(&config, home, owner, &why).await;
                }
                running.lock().unwrap().remove(&id);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_tools::topic_store::TopicMessage;

    #[test]
    fn the_reason_of_a_failed_chat_is_its_last_line_without_a_secret() {
        let key = format!("sk-{}", "a1B2".repeat(10));
        let said = format!("warning: first\nError: the provider refused api_key={key}\n\n");
        let why = reason(&said).unwrap();
        assert!(why.starts_with("Error: the provider refused"), "{why}");
        assert!(!why.contains(&key), "{why}");
        assert_eq!(reason(" \n"), None);
    }

    fn incoming(store: &TopicStore, address: &str, id: i64) {
        let message = TopicMessage {
            address: address.into(),
            incoming: true,
            author: "1".into(),
            message_id: Some(id),
            text: "do it".into(),
            ..Default::default()
        };
        assert!(store.add(&message).unwrap());
    }

    fn sessions(home: &Path, running: &[&str]) -> Vec<String> {
        let running = running.iter().map(|id| id.to_string()).collect();
        let owners = due(home, &running).unwrap();
        owners.into_iter().map(|owner| owner.session_id).collect()
    }

    #[tokio::test]
    async fn a_closed_chat_with_messages_gets_one_process_in_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let work = home.join("work");
        std::fs::create_dir(&work).unwrap();
        let store = TopicStore::open(home).unwrap();
        store.claim("42:7", "a", home, &work).unwrap();
        store.claim("42:8", "b", home, &home.join("gone")).unwrap();
        store.claim("42:6", "idle", home, &work).unwrap();
        store.claim_for_gateway("42:9").unwrap();
        // Twenty messages of one chat make one process.
        for id in 1..=20 {
            incoming(&store, "42:7", id);
        }
        incoming(&store, "42:8", 21);
        incoming(&store, "42:9", 22);

        assert_eq!(sessions(home, &[]), ["a", "b"]);
        assert_eq!(sessions(home, &["a"]), ["b"]);
        // A terminal has the chat open: it reads the topic itself.
        let open = topic_store::lock_chat(home, "a").unwrap().unwrap();
        assert_eq!(sessions(home, &[]), ["b"]);
        drop(open);

        let owners = due(home, &HashSet::new()).unwrap();
        let command = chat_command(Path::new("/opt/hermes"), &owners[0]);
        let command = command.as_std();
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["--resume=a", "chat", "--from-topic"]);
        assert_eq!(command.get_current_dir(), Some(work.as_path()));
        let home_of_chat = command
            .get_envs()
            .find(|(name, _)| *name == "HERMES_HOME")
            .and_then(|(_, value)| value);
        assert_eq!(home_of_chat, Some(home.as_os_str()));

        // A process that fails gives its last error line, or its exit status.
        let error = run_chat(Path::new("/bin/false"), &owners[0]).await;
        assert!(error.unwrap_err().contains("exit status"));
        let error = run_chat(Path::new("/no/such/hermes"), &owners[0]).await;
        assert!(error.unwrap_err().contains("/no/such/hermes"));
        // A chat without its folder starts no process.
        let error = run_chat(Path::new("/bin/true"), &owners[1]).await;
        assert!(error.unwrap_err().contains("gone"));

        // After a failure the same messages start no process again.
        give_up(home, &owners[1]).unwrap();
        assert_eq!(sessions(home, &[]), ["a"]);
    }

    #[test]
    fn a_replaced_build_is_started_by_its_new_file() {
        let old = PathBuf::from("/opt/hermes (deleted)");
        assert_eq!(binary_path(old), PathBuf::from("/opt/hermes"));
        let same = PathBuf::from("/opt/hermes");
        assert_eq!(binary_path(same.clone()), same);
    }
}
