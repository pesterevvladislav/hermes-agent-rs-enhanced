//! Command files of the user and the slash commands of the reference that keep no
//! state of their own: `/context`, `/diff`, `/copy`, `/history`, `/title`,
//! `/mcp`, `/memory` and `/init`.

use std::path::PathBuf;

use hermes_core::{AgentError, Message, MessageRole};

use crate::app::App;
use crate::commands::SLASH_COMMANDS;

/// `/diff` shows at most this many lines, the limit of the reference.
const DIFF_LINES: usize = 400;

/// The folders of the command files: the project first, then the home.
fn command_dirs(app: &App) -> [PathBuf; 2] {
    [
        PathBuf::from(".hermes/commands"),
        crate::app::config_home(&app.config).join("commands"),
    ]
}

/// A name that can be a command file: no path parts, and no built-in command.
fn is_custom_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !SLASH_COMMANDS
            .iter()
            .any(|(command, _)| command[1..].eq_ignore_ascii_case(name))
}

/// The names of the command files, for `/help`.
pub(crate) fn custom_names(app: &App) -> Vec<String> {
    let mut names: Vec<String> = command_dirs(app)
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.file_stem()?.to_str()?;
            (path.extension()? == "md" && is_custom_name(name)).then(|| name.to_string())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The prompt of `/name args` when a command file `name.md` exists. `$ARGUMENTS`
/// in the file takes the arguments; without it they follow the text.
pub(crate) fn custom_prompt(app: &App, input: &str) -> Option<String> {
    let input = input.strip_prefix('/')?;
    let (name, args) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    if !is_custom_name(name) {
        return None;
    }
    let text = command_dirs(app)
        .iter()
        .find_map(|dir| std::fs::read_to_string(dir.join(format!("{name}.md"))).ok())?;
    let args = args.trim();
    Some(if text.contains("$ARGUMENTS") {
        text.replace("$ARGUMENTS", args)
    } else if args.is_empty() {
        text
    } else {
        format!("{}\n\n{args}", text.trim_end())
    })
}

fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// The messages of the user and of the agent, numbered.
pub(crate) fn history(messages: &[Message]) -> String {
    let lines: Vec<String> = messages
        .iter()
        .filter_map(|message| {
            let who = match message.role {
                MessageRole::User => "You",
                MessageRole::Assistant => "Hermes",
                _ => return None,
            };
            let text = message.content.as_deref().unwrap_or_default().trim();
            (!text.is_empty()).then(|| (who, cut(text, 400)))
        })
        .enumerate()
        .map(|(i, (who, text))| format!("{}. {who}: {text}", i + 1))
        .collect();
    if lines.is_empty() {
        "No messages yet.".to_string()
    } else {
        lines.join("\n")
    }
}

/// The answer of the agent that `/copy [number]` names, with its number: the last one without
/// a number. The error is the text for the user.
pub(crate) fn nth_answer<'a>(
    messages: &'a [Message],
    args: &[&str],
) -> Result<(usize, &'a str), String> {
    let answers: Vec<&str> = messages
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .filter_map(|m| m.content.as_deref())
        .filter(|text| !text.trim().is_empty())
        .collect();
    if answers.is_empty() {
        return Err("There is no answer to copy yet.".to_owned());
    }
    let number = match args.first() {
        None => answers.len(),
        Some(arg) => match arg.parse::<usize>() {
            Ok(n) if (1..=answers.len()).contains(&n) => n,
            _ => return Err(format!("Usage: /copy [1..{}]", answers.len())),
        },
    };
    Ok((number, answers[number - 1]))
}

/// `/copy [number]`: an answer of the agent to the clipboard.
pub(crate) fn copy(app: &App, args: &[&str]) {
    let (number, answer) = match nth_answer(&app.messages, args) {
        Ok(found) => found,
        Err(said) => return app.output(&said),
    };
    match crate::tui::clipboard::copy_to_clipboard(answer) {
        Ok(()) => app.output(&format!("Answer {number} is in the clipboard.")),
        Err(e) => app.output(&format!("Could not copy: {e}")),
    }
}

/// `/context`: how full the window of the model is.
pub(crate) async fn context(app: &App) {
    let window = app.agent.main_context_window().await.max(1);
    let tools = app.agent.tool_registry.schemas();
    let tool_tokens = serde_json::to_string(&tools).map_or(0, |json| json.len() / 4);
    let messages = hermes_agent::compression::estimate_messages_tokens(&app.messages);
    let mut lines = vec![format!("Context window: {window} tokens")];
    if let Some(usage) = app.agent.last_request_usage() {
        lines.push(format!(
            "Last request:   {} tokens ({}%), {} from the prompt cache",
            usage.prompt_tokens,
            usage.prompt_tokens * 100 / window,
            usage.cache_read_tokens
        ));
    }
    lines.push(format!(
        "Messages:       {} (about {messages} tokens)",
        app.messages.len()
    ));
    lines.push(format!(
        "Tools:          {} (about {tool_tokens} tokens)",
        tools.len()
    ));
    app.output(&lines.join("\n"));
}

/// The output of a read-only `git` command in the working folder. The programs
/// that a repository can name (external diff, textconv, fsmonitor) do not run.
async fn git(dir: &std::path::Path, args: &[&str]) -> Result<String, String> {
    let output = tokio::process::Command::new("git")
        .current_dir(dir)
        .args(["-c", "core.fsmonitor=false", "-c", "core.quotepath=false"])
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| format!("Could not run git: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `/diff [working|staged|all] [--stat] [path...]`.
pub(crate) async fn diff(dir: &std::path::Path, args: &[&str]) -> String {
    let mut stat_only = false;
    let mut mode: &[&'static str] = &[];
    let mut untracked = true;
    let mut paths = Vec::new();
    for arg in args {
        match arg.to_ascii_lowercase().as_str() {
            "--stat" | "stat" => stat_only = true,
            "working" => {}
            "staged" | "cached" => (mode, untracked) = (&["--cached"], false),
            "all" | "head" => mode = &["HEAD"],
            "session" => {
                return "`/diff session` is not available. `/rollback` puts back the files of the last turns.".to_string()
            }
            _ => paths.push(*arg),
        }
    }
    let run = |extra: &[&'static str]| {
        let mut args: Vec<&str> = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
        args.extend_from_slice(extra);
        args.extend_from_slice(mode);
        args.push("--");
        args.extend(paths.iter().copied());
        args
    };
    let stat = match git(dir, &run(&["--stat"])).await {
        Ok(stat) => stat,
        Err(e) => return e,
    };
    let mut report = stat.trim_end().to_string();
    if untracked {
        let mut list = vec!["ls-files", "--others", "--exclude-standard", "--"];
        list.extend(paths.iter().copied());
        let files = git(dir, &list).await.unwrap_or_default();
        let count = files.lines().count();
        if count > 0 {
            report.push_str("\nUntracked files:");
            for file in files.lines().take(20) {
                report.push_str(&format!("\n  + {file}"));
            }
            if count > 20 {
                report.push_str(&format!("\n  and {} more", count - 20));
            }
        }
    }
    if !stat_only {
        match git(dir, &run(&[])).await {
            Ok(body) if !body.is_empty() => {
                let total = body.lines().count();
                report.push_str("\n\n");
                report.push_str(&body.lines().take(DIFF_LINES).collect::<Vec<_>>().join("\n"));
                if total > DIFF_LINES {
                    report.push_str(&format!(
                        "\n\n{} more lines. `/diff --stat` shows the file list.",
                        total - DIFF_LINES
                    ));
                }
            }
            Ok(_) => {}
            Err(e) => return e,
        }
    }
    match report.trim() {
        "" => "No changes.".to_string(),
        report => report.to_string(),
    }
}

/// `/mcp`: the configured servers and the count of their tools in this session.
pub(crate) fn mcp(app: &App) {
    if app.config.mcp_servers.is_empty() {
        return app.output("No MCP servers are in the config. `hermes mcp add` adds one.");
    }
    let tools = app.tool_registry.list_tools();
    let lines: Vec<String> = app
        .config
        .mcp_servers
        .iter()
        .map(|server| {
            let prefix = hermes_mcp::mcp_tool_name(&server.name, "");
            let names: Vec<&str> = tools
                .iter()
                .filter_map(|tool| tool.name.strip_prefix(&prefix))
                .collect();
            let state = if server.enabled == Some(false) {
                "off".to_string()
            } else if names.is_empty() {
                "no tools: not connected".to_string()
            } else {
                format!("{} tools: {}", names.len(), names.join(", "))
            };
            format!("{} — {state}", server.name)
        })
        .collect();
    app.output(&format!(
        "{}\n`/reload_mcp` reads the servers again.",
        lines.join("\n")
    ));
}

/// `/memory`: what the agent remembers.
pub(crate) fn memory(app: &App) {
    let dir = app.home().join("memories");
    let mut report = String::new();
    for file in ["MEMORY.md", "USER.md"] {
        let text = std::fs::read_to_string(dir.join(file)).unwrap_or_default();
        let text = match text.trim() {
            "" => "(empty)",
            text => text,
        };
        report.push_str(&format!("{file}\n{text}\n\n"));
    }
    report.push_str(&format!(
        "Folder: {}. The agent saves memory without approval.",
        dir.display()
    ));
    app.output(&report);
}

/// The quality rules of the reference `/init` (`hermes_cli/init_command.py`).
const INIT_QUALITY_BAR: &str = "\
Quality bar for the file you write (this is what separates a useful AGENTS.md from noise):
- CONCISE: target under 100 lines. Agents load this file every session, so every line costs context. No essays, no \
marketing prose, no filler.
- Commands must be EXACT invocations you verified from the repo (package scripts, Makefile targets, CI config, \
existing docs). NEVER invent a command you did not see evidence for.
- No generic advice. If a line would be true of any repo, cut it.
- Conventions must be OBSERVED, not assumed: naming, module layout, error handling, commit-message format.
- Include pitfalls that would trip up a newcomer or an agent (required env vars, generated files not to hand-edit, \
slow test suites), if you found any. Skip the section if you found none.
- Markdown structure: a short title and a one-paragraph overview, then focused flat sections.";

/// The prompt of `/init`: write `AGENTS.md`, or merge into the one that exists.
pub(crate) fn init_prompt(cwd: &std::path::Path, notes: &str) -> Result<String, AgentError> {
    let path = cwd.join("AGENTS.md");
    let existing = if path.is_file() {
        // A link that leaves the project is not read into the prompt, and the
        // agent must not write through it.
        let inside = path
            .canonicalize()
            .and_then(|target| Ok(target.starts_with(cwd.canonicalize()?)))
            .unwrap_or(false);
        if !inside {
            return Err(AgentError::Config(
                "AGENTS.md is a link to a file outside the project".to_string(),
            ));
        }
        Some(std::fs::read_to_string(&path).map_err(|e| AgentError::Io(e.to_string()))?)
    } else {
        None
    };
    let (verb, write_note) = match existing {
        Some(_) => (
            "UPDATE the existing",
            " (this is an UPDATE: follow the merge discipline below)",
        ),
        None => ("generate an", ""),
    };
    let mut prompt = format!(
        "[/init] The user wants you to {verb} AGENTS.md project-instructions file for the project at: {cwd}\n\n\
AGENTS.md is the instruction file that coding agents (Hermes included) load as project context every session. It \
teaches an agent how to work in THIS repo: what the project is, how to set it up, the exact build, test and lint \
commands, the conventions the code follows, and the pitfalls that waste time.\n\n\
Do this:\n\
1. Inspect the project with your read-only tools: start with manifests and toolchain files, then the directory \
layout, existing README and docs, and test and lint configuration. Learn the real commands, do not guess them.\n\
2. Write the file to {file} with `write_file`{write_note}.\n\
3. Tell the user the exact path you wrote and summarize in one or two lines what the file covers.\n\n",
        cwd = cwd.display(),
        file = path.display(),
    );
    if let Some(existing) = existing {
        prompt.push_str(&format!(
            "MERGE DISCIPLINE: an AGENTS.md already exists, its content is below. Do NOT overwrite it from scratch. \
Keep the user's wording, sections and rules, and merge in only what is missing or verifiably stale. Prefer minimal \
edits. The result must still meet the quality bar.\n\nCURRENT AGENTS.md CONTENT:\n<<<EXISTING_AGENTS_MD\n{existing}\n\
EXISTING_AGENTS_MD\n\n"
        ));
    }
    prompt.push_str(INIT_QUALITY_BAR);
    if !notes.is_empty() {
        prompt.push_str(&format!(
            "\n\nUSER NOTES, honor them while you write (they override the defaults above):\n{notes}"
        ));
    }
    Ok(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn diff_shows_changed_and_untracked_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let git_init = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(path)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        };
        git_init(&["init", "-q"]);
        std::fs::write(path.join("a.txt"), "one\n").unwrap();
        git_init(&["add", "a.txt"]);
        assert_eq!(diff(path, &[]).await, "No changes.");

        std::fs::write(path.join("a.txt"), "two\n").unwrap();
        std::fs::write(path.join("new.txt"), "x\n").unwrap();
        let report = diff(path, &[]).await;
        assert!(
            report.contains("-one") && report.contains("+two"),
            "{report}"
        );
        assert!(report.contains("+ new.txt"), "{report}");
        let stat = diff(path, &["--stat", "a.txt"]).await;
        assert!(stat.contains("a.txt") && !stat.contains("+two"), "{stat}");
        assert!(!stat.contains("new.txt"), "{stat}");
        assert!(diff(path, &["staged"]).await.contains("+one"));
    }

    /// git compares any two files of the disk when one of the paths leaves the repository. It
    /// then exits with code 1, which `git` here reports as an error without the content.
    #[tokio::test]
    async fn diff_shows_no_file_from_outside_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let secret = dir.path().join(".env");
        std::fs::write(&secret, "OUTSIDE\n").unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(&repo)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let secret = secret.to_str().unwrap();

        for args in [["/dev/null", secret], ["/dev/null", "../.env"]] {
            let report = diff(&repo, &args).await;
            assert!(!report.contains("+OUTSIDE"), "{report}");
        }
        // Outside a repository the same pair of paths is compared too.
        let report = diff(dir.path(), &["/dev/null", secret]).await;
        assert!(!report.contains("+OUTSIDE"), "{report}");
    }

    #[test]
    fn history_numbers_the_user_and_the_agent_only() {
        let messages = [
            Message::system("rules"),
            Message::user("hi"),
            Message::assistant("hello"),
        ];
        assert_eq!(history(&messages), "1. You: hi\n2. Hermes: hello");
        assert_eq!(history(&[]), "No messages yet.");
    }

    #[test]
    fn init_merges_into_an_agents_file_that_exists() {
        let dir = tempfile::tempdir().unwrap();
        let fresh = init_prompt(dir.path(), "").unwrap();
        assert!(fresh.contains("generate an AGENTS.md") && !fresh.contains("MERGE DISCIPLINE"));
        std::fs::write(dir.path().join("AGENTS.md"), "OLD RULE").unwrap();
        let update = init_prompt(dir.path(), "keep it short").unwrap();
        assert!(update.contains("MERGE DISCIPLINE") && update.contains("OLD RULE"));
        assert!(update.ends_with("keep it short"), "{update}");
    }
}
