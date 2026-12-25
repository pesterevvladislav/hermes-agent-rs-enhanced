//! Command hooks: a program of the user runs on an event of the agent.
//!
//! They come from `hooks:` of config.yaml and from the `hooks:` block of an enabled
//! plugin (`<home>/plugins/<name>/plugin.yaml`). A hook reads one JSON object on
//! stdin and answers on stdout, as in the Python agent (`agent/shell_hooks.py`).
//!
//! No first-use consent list as in Python. The commands of `mcp_servers`
//! run from the same file without one.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use hermes_config::GatewayConfig;
use regex::Regex;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tracing::warn;

use crate::plugins::{HookType, PluginManager};

const DEFAULT_TIMEOUT_SECS: u64 = 60;
const MAX_TIMEOUT_SECS: u64 = 300;
/// This exit code refuses a tool call, with or without JSON on stdout.
const BLOCK_EXIT_CODE: i32 = 2;
const DEFAULT_REFUSAL: &str = "Blocked by shell hook.";
/// The events that run commands.
const EVENTS: [HookType; 4] = [
    HookType::PreToolCall,
    HookType::PostToolCall,
    HookType::OnSessionStart,
    HookType::OnUserMessage,
];

#[derive(Debug)]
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
        let output = match self.run(payload).await {
            Ok(output) => output,
            Err(why) => {
                warn!("hook `{name}` on {}: {why}", self.event.as_str());
                if gate && self.fail_closed {
                    answer.block = Some(format!("hook `{name}` must answer: {why}"));
                }
                return;
            }
        };
        let code = output.status.code();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stdout = stdout.trim();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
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
        if let Some(context) = field("context") {
            answer.context.push(context.to_string());
        }
        if !gate {
            return;
        }
        if field("decision") == Some("block") || field("action") == Some("block") {
            let why = field("reason").or_else(|| field("message"));
            answer.block = Some(why.unwrap_or(DEFAULT_REFUSAL).to_string());
        } else if code == Some(BLOCK_EXIT_CODE) {
            let why = [stderr, stdout].into_iter().find(|s| !s.is_empty());
            answer.block = Some(why.unwrap_or(DEFAULT_REFUSAL).to_string());
        } else if self.fail_closed && json.is_none() && (code != Some(0) || !stdout.is_empty()) {
            answer.block = Some(format!("hook `{name}` must answer, exit code {code:?}"));
        }
    }

    async fn run(&self, payload: &str) -> Result<Output, String> {
        let mut child = tokio::process::Command::new(&self.command[0])
            .args(&self.command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start: {e}"))?;
        let stdin = child.stdin.take();
        // Written while the output is read: a large payload would fill the pipe.
        let write = async move {
            if let Some(mut stdin) = stdin {
                // A hook that reads nothing closes the pipe early; that is fine.
                let _ = stdin.write_all(payload.as_bytes()).await;
            }
        };
        let (_, output) = tokio::time::timeout(self.timeout, async {
            tokio::join!(write, child.wait_with_output())
        })
        .await
        .map_err(|_| format!("no answer in {} s", self.timeout.as_secs()))?;
        output.map_err(|e| e.to_string())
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
