//! Command hooks: a program of the user runs on an event of the agent.
//!
//! They come from `hooks:` of config.yaml and from the `hooks:` block of an enabled
//! plugin (`<home>/plugins/<name>/plugin.yaml`). A hook reads one JSON object on
//! stdin and answers on stdout, as in the Python agent (`agent/shell_hooks.py`).
//!
//! No first-use consent list as in Python. The commands of `mcp_servers`
//! run from the same file without one.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use hermes_config::GatewayConfig;
use regex::Regex;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::warn;

use crate::plugins::{HookType, PluginManager};

const DEFAULT_TIMEOUT_SECS: u64 = 60;
const MAX_TIMEOUT_SECS: u64 = 300;
/// This exit code refuses a tool call, with or without JSON on stdout.
const BLOCK_EXIT_CODE: i32 = 2;
const DEFAULT_REFUSAL: &str = "Blocked by shell hook.";
/// One output stream of a hook is kept up to the size of a tool result.
const MAX_OUTPUT: usize = hermes_tools::registry::DEFAULT_MAX_RESULT_SIZE;
/// The events that run commands.
const EVENTS: [HookType; 5] = [
    HookType::PreLlmCall,
    HookType::PreToolCall,
    HookType::PostToolCall,
    HookType::OnSessionStart,
    HookType::OnUserMessage,
];

#[derive(Debug, Clone)]
struct ShellHook {
    event: HookType,
    command: Vec<String>,
    /// Tool names this hook is for; every tool without it.
    matcher: Option<Regex>,
    timeout: Duration,
    /// A hook that does not answer refuses the call.
    fail_closed: bool,
}

/// The command hooks of one program.
#[derive(Debug, Clone, Default)]
pub struct ShellHooks(Arc<Vec<ShellHook>>);

/// What the hooks of one event answered.
#[derive(Debug, Default)]
pub struct HookAnswer {
    /// Why the tool call is refused. Only `pre_tool_call` can refuse.
    pub block: Option<String>,
    /// Text for the model.
    pub context: Vec<String>,
}

impl ShellHooks {
    pub(crate) fn for_review(&self) -> Self {
        let mut hooks = self.clone();
        Arc::make_mut(&mut hooks.0).retain(|hook| hook.event != HookType::PreLlmCall);
        hooks
    }

    /// Read the hooks of the config and of the installed plugins.
    pub fn load(config: &GatewayConfig) -> Self {
        let mut hooks = Vec::new();
        parse_block(&config.hooks, "config.yaml", &mut hooks);
        let home = config
            .home_dir
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(hermes_config::hermes_home);
        for (manifest, dir) in PluginManager::discover_plugins(&home) {
            let before = hooks.len();
            let from = format!("plugin {}", manifest.name);
            let block = plugin_hooks(&dir);
            // A Python plugin manifest names its code hooks in a list: no command there.
            let code_hooks = block
                .as_array()
                .is_some_and(|names| names.iter().all(Value::is_string));
            if !code_hooks {
                parse_block(&block, &from, &mut hooks);
            }
            // A plugin of the Python agent is code, and this program cannot run it.
            tracing::info!(
                "{from} {}: {} command hooks",
                manifest.version,
                hooks.len() - before
            );
        }
        Self(Arc::new(hooks))
    }

    /// Run the hooks of `event`. The first refusal ends the run.
    pub async fn fire(
        &self,
        event: HookType,
        tool: Option<&str>,
        tool_input: &Value,
        session_id: &str,
        extra: Value,
    ) -> HookAnswer {
        let mut answer = HookAnswer::default();
        let fits = |hook: &&ShellHook| {
            hook.event == event
                && hook
                    .matcher
                    .as_ref()
                    .is_none_or(|m| tool.is_some_and(|tool| m.is_match(tool)))
        };
        let mut hooks = self.0.iter().filter(fits).peekable();
        if hooks.peek().is_none() {
            return answer;
        }
        let payload = json!({
            "hook_event_name": event.as_str(),
            "tool_name": tool,
            "tool_input": tool_input,
            "session_id": session_id,
            "cwd": std::env::current_dir().ok(),
            "extra": extra,
        })
        .to_string();
        for hook in hooks {
            hook.answer(&payload, &mut answer).await;
            if answer.block.is_some() {
                break;
            }
        }
        answer
    }
}

impl ShellHook {
    async fn answer(&self, payload: &str, answer: &mut HookAnswer) {
        let gate = self.event == HookType::PreToolCall;
        let name = self.command.join(" ");
        let (code, stdout, stderr) = match self.run(payload).await {
            Ok(output) => output,
            Err(why) => {
                warn!("hook `{name}` on {}: {why}", self.event.as_str());
                if gate && self.fail_closed {
                    answer.block = Some(format!("hook `{name}` must answer: {why}"));
                }
                return;
            }
        };
        let (stdout, stderr) = (stdout.trim(), stderr.trim());
        if code != Some(0) {
            warn!("hook `{name}` exited with {code:?}: {stderr}");
        }
        let json: Option<Value> = serde_json::from_str(stdout).ok().filter(Value::is_object);
        let field = |key: &str| {
            json.as_ref()
                .and_then(|v| v.get(key))
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        };
        // A command that failed gives no text to the model.
        if let Some(context) = field("context").filter(|_| code == Some(0)) {
            answer.context.push(context.to_string());
        }
        if !gate && self.event != HookType::PreLlmCall {
            return;
        }
        if field("decision") == Some("block") || field("action") == Some("block") {
            let why = field("reason").or_else(|| field("message"));
            answer.block = Some(why.unwrap_or(DEFAULT_REFUSAL).to_string());
        } else if gate && code == Some(BLOCK_EXIT_CODE) {
            let why = [stderr, stdout].into_iter().find(|s| !s.is_empty());
            answer.block = Some(why.unwrap_or(DEFAULT_REFUSAL).to_string());
        } else if gate
            && self.fail_closed
            && json.is_none()
            && (code != Some(0) || !stdout.is_empty())
        {
            answer.block = Some(format!("hook `{name}` must answer, exit code {code:?}"));
        }
    }

    /// The exit code, stdout and stderr of the command. Each stream is cut to
    /// [`MAX_OUTPUT`] bytes, so a cut answer is no JSON and is not used.
    async fn run(&self, payload: &str) -> Result<(Option<i32>, String, String), String> {
        let mut command = tokio::process::Command::new(&self.command[0]);
        command
            .args(&self.command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        hermes_core::tool_cancel::new_session(&mut command);
        let mut child = command.spawn().map_err(|e| format!("cannot start: {e}"))?;
        // Dropped before the command has ended (the timeout, a stopped turn): the
        // command and the processes it started are stopped.
        let mut group = StopGroup(child.id());
        let stdin = child.stdin.take();
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        // Written while the output is read: a large payload would fill the pipe.
        let write = async move {
            if let Some(mut stdin) = stdin {
                // A hook that reads nothing closes the pipe early; that is fine.
                let _ = stdin.write_all(payload.as_bytes()).await;
            }
        };
        let (_, stdout, stderr, status) = tokio::time::timeout(self.timeout, async {
            tokio::join!(write, bounded(stdout), bounded(stderr), child.wait())
        })
        .await
        .map_err(|_| format!("no answer in {} s", self.timeout.as_secs()))?;
        group.0 = None;
        let status = status.map_err(|e| e.to_string())?;
        Ok((status.code(), stdout, stderr))
    }
}

/// Read a pipe to its end and keep at most [`MAX_OUTPUT`] bytes of it.
async fn bounded(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> String {
    let mut kept = hermes_core::output::OutputCapture::new(MAX_OUTPUT, None);
    let mut chunk = vec![0; 8192];
    if let Some(mut pipe) = pipe {
        while let Ok(read @ 1..) = pipe.read(&mut chunk).await {
            kept.push(&chunk[..read]);
        }
    }
    kept.finish()
}

/// Stops the process group of a command that is still at work.
struct StopGroup(Option<u32>);

impl Drop for StopGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.0.is_some() {
            hermes_core::tool_cancel::kill_group(self.0);
        }
    }
}

/// The `hooks:` block of a plugin manifest.
fn plugin_hooks(dir: &Path) -> Value {
    std::fs::read_to_string(dir.join("plugin.yaml"))
        .ok()
        .and_then(|text| serde_yaml::from_str::<Value>(&text).ok())
        .and_then(|mut manifest| manifest.get_mut("hooks").map(Value::take))
        .unwrap_or_default()
}

/// `{event: [{command, matcher, timeout, fail_closed}]}`. A wrong entry is left out
/// with a log line; the other hooks still run.
fn parse_block(block: &Value, from: &str, hooks: &mut Vec<ShellHook>) {
    if block.is_null() {
        return;
    }
    let Some(events) = block.as_object() else {
        warn!("{from}: `hooks` must map an event to a list of commands");
        return;
    };
    for (name, entries) in events {
        let Some(event) = EVENTS.into_iter().find(|e| e.as_str() == name) else {
            let known = EVENTS.map(|e| e.as_str()).join(", ");
            warn!("{from}: hooks.{name} is off: commands run only on {known}");
            continue;
        };
        for entry in entries.as_array().into_iter().flatten() {
            match parse_hook(event, entry) {
                Ok(hook) => hooks.push(hook),
                Err(why) => warn!("{from}: hooks.{name}: {why}; this hook is off"),
            }
        }
    }
}

fn parse_hook(event: HookType, entry: &Value) -> Result<ShellHook, String> {
    let command = entry
        .get("command")
        .and_then(Value::as_str)
        .ok_or("no `command`")?;
    let home = std::env::var("HOME").unwrap_or_default();
    let command: Vec<String> = shlex::split(command)
        .filter(|words| !words.is_empty())
        .ok_or("the command does not split into words")?
        .into_iter()
        .map(|word| match word.strip_prefix("~/") {
            Some(rest) => format!("{home}/{rest}"),
            None => word,
        })
        .collect();
    let matcher = entry
        .get("matcher")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .map(|m| Regex::new(&format!("^(?:{m})$")))
        .transpose()
        .map_err(|e| format!("bad `matcher`: {e}"))?;
    let timeout = entry
        .get("timeout")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(1, MAX_TIMEOUT_SECS);
    Ok(ShellHook {
        event,
        command,
        matcher,
        timeout: Duration::from_secs(timeout),
        fail_closed: entry.get("fail_closed").and_then(Value::as_bool) == Some(true),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn hooks(block: Value) -> ShellHooks {
        let home = tempfile::tempdir().unwrap();
        ShellHooks::load(&GatewayConfig {
            home_dir: Some(home.path().to_string_lossy().into_owned()),
            hooks: block,
            ..Default::default()
        })
    }

    /// The answer of the turn hooks `commands`, each with a limit of one second.
    async fn turn_hooks(commands: &[&str], message: &str) -> HookAnswer {
        let entries: Vec<Value> = commands
            .iter()
            .map(|command| json!({"command": command, "timeout": 1}))
            .collect();
        hooks(json!({ "pre_llm_call": entries }))
            .fire(
                HookType::PreLlmCall,
                None,
                &Value::Null,
                "chat",
                json!({ "message": message }),
            )
            .await
    }

    fn alive(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    #[tokio::test]
    async fn a_timeout_stops_the_hook_and_the_processes_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let command = format!("sh -c 'sleep 30 & echo $! > {}; wait'", pid_file.display());

        let answer = turn_hooks(&[&command], "m").await;

        assert!(answer.block.is_none() && answer.context.is_empty());
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let pid = pid.trim();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while alive(pid) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let left = alive(pid);
        let _ = std::process::Command::new("kill")
            .arg(pid)
            .stderr(Stdio::null())
            .status();
        assert!(!left, "the child of the hook outlived the timeout");
    }

    #[tokio::test]
    async fn the_output_of_a_hook_is_bounded() {
        let command = r#"sh -c 'printf "{\"context\":\""; head -c 200000 /dev/zero | tr "\0" x; printf "\"}"'"#;
        let answer = turn_hooks(&[command], "m").await;
        let size: usize = answer.context.iter().map(String::len).sum();
        assert!(size <= MAX_OUTPUT, "{size} bytes went to the model");
        assert!(answer.block.is_none());
    }

    #[tokio::test]
    async fn a_failed_hook_gives_no_text_and_does_not_stop_the_others() {
        let big = "x".repeat(1_000_000);
        let answer = turn_hooks(
            &[
                // Exit code 1 with a text: the text of a failed command is not taken.
                r#"sh -c 'echo "{\"context\":\"broken\"}"; exit 1'"#,
                // Not UTF-8 and not JSON.
                r"printf '\377\376 text'",
                // Reads nothing of a payload that is larger than a pipe.
                "true",
                "/nonexistent/hook-command",
                r#"sh -c 'echo "{\"context\":\"kept\"}"'"#,
            ],
            &big,
        )
        .await;
        assert_eq!(answer.context, ["kept"]);
        assert!(answer.block.is_none());
    }

    #[tokio::test]
    async fn an_unknown_event_leaves_the_other_hooks_on() {
        let hooks = hooks(json!({
            "on_something_new": [{"command": "true"}],
            "pre_llm_call": [{"command": r#"echo '{"context":"kept"}'"#}],
        }));
        let answer = hooks
            .fire(HookType::PreLlmCall, None, &Value::Null, "chat", json!({}))
            .await;
        assert_eq!(answer.context, ["kept"]);
    }

    #[tokio::test]
    async fn a_refusal_of_the_second_hook_is_the_answer() {
        let answer = turn_hooks(
            &[
                r#"echo '{"context":"first"}'"#,
                r#"echo '{"decision":"block","reason":"veto"}'"#,
                r#"echo '{"context":"third"}'"#,
            ],
            "m",
        )
        .await;
        assert_eq!(answer.block.as_deref(), Some("veto"));
        assert_eq!(answer.context, ["first"]);
    }
}
