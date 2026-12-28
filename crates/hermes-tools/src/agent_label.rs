//! The mark at the start of a Telegram message of an agent: who writes and what it does.
//!
//! `[master, writes the plan] text`. The code sets it, not the model.

use std::path::Path;

use hermes_core::session_topic::SessionChat;
use serde_json::Value;

/// The longest description of the work in a mark.
// Not checked on the screen of a phone.
const MAX_WORK_CHARS: usize = 60;

const MASTER: &str = "master";
const CHILD: &str = "subagent";

/// Who runs in `chat` and what it does: `master, writes the plan`.
pub fn agent_label(chat: &SessionChat) -> String {
    let home = chat.home.clone().unwrap_or_else(hermes_config::hermes_home);
    let (name, work) = match chat.child_id() {
        Some(child) => child_label(&home, child),
        None => (MASTER.to_string(), master_work(&home, chat.chat_id())),
    };
    match work {
        Some(work) => format!("{name}, {work}"),
        None => name,
    }
}

/// `text` after its mark. A mark of the same agent that the model wrote itself is not repeated.
pub fn with_label(label: &str, text: &str) -> String {
    let name = label.split(',').next().unwrap_or(label);
    let mut rest = text.trim_start();
    if let Some((mark, after)) = rest.strip_prefix('[').and_then(|t| t.split_once(']')) {
        // `[master](https://example.com)` is a link, not a mark.
        if mark.split(',').next().map(str::trim) == Some(name) && !after.starts_with('(') {
            rest = after.trim_start();
        }
    }
    if rest.is_empty() {
        return format!("[{label}]");
    }
    // Block Markdown works only at the start of a line.
    // A list item has a space after its marker: `3.14`, `-5` and `*bold*` are plain text.
    let item = |after: &str| after.is_empty() || after.starts_with(char::is_whitespace);
    let block = rest.starts_with(['#', '>', '|'])
        || rest.starts_with("```")
        || rest.strip_prefix(['-', '*', '+']).is_some_and(item)
        || rest.split_once(['.', ')']).is_some_and(|(number, after)| {
            !number.is_empty() && number.parse::<u32>().is_ok() && item(after)
        });
    let gap = if block { "\n" } else { " " };
    format!("[{label}]{gap}{rest}")
}

/// The open step of the todo list, else the title of the chat.
fn master_work(home: &Path, chat_id: &str) -> Option<String> {
    let todos = crate::backends::todo::session_file(&home.join("todos.json"), chat_id);
    let step = read_json(&todos).and_then(|todos| {
        let open = todos
            .as_array()?
            .iter()
            .find(|item| item["status"] == "in_progress")?;
        short(open["title"].as_str()?)
    });
    step.or_else(|| {
        if !is_file_name(chat_id) {
            return None;
        }
        let chat = read_json(&home.join("sessions").join(format!("{chat_id}.json")))?;
        short(chat["title"].as_str()?)
    })
}

/// The name of a sub-agent and its task, from its record.
fn child_label(home: &Path, child: &str) -> (String, Option<String>) {
    let record = is_file_name(child)
        .then(|| read_json(&home.join("subagents").join(format!("{child}.json"))))
        .flatten()
        .unwrap_or_default();
    let field = |key: &str| record[key].as_str().and_then(short);
    let name = field("profile").or_else(|| field("role"));
    (
        name.unwrap_or_else(|| CHILD.to_string()),
        field("title").or_else(|| field("task")),
    )
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// An id that names a file of its own folder.
pub(crate) fn is_file_name(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
}

/// One short line without the brackets of the mark and without Markdown marks: a `*` of a
/// title must not make a pair with a `*` of the message.
fn short(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let inside_a_word = |at: usize| {
        let letter = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric());
        at > 0 && letter(chars.get(at - 1)) && letter(chars.get(at + 1))
    };
    let plain: String = chars
        .iter()
        .enumerate()
        .filter(|(at, c)| !matches!(c, '*' | '`') && (**c != '_' || inside_a_word(*at)))
        .map(|(_, c)| *c)
        .collect();
    let line = plain
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('[', "(")
        .replace(']', ")");
    if line.is_empty() {
        return None;
    }
    if line.chars().count() <= MAX_WORK_CHARS {
        return Some(line);
    }
    let cut: String = line.chars().take(MAX_WORK_CHARS - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(home: &Path, file: &str, value: Value) {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    }

    fn chat(home: &Path, session: &str) -> SessionChat {
        SessionChat {
            session: session.into(),
            home: Some(home.into()),
            cwd: "/home/user/project".into(),
            telegram: false,
            note_key: None,
        }
    }

    #[test]
    fn the_master_names_its_open_step_then_its_title() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        assert_eq!(agent_label(&chat(home, "a")), "master");
        write(
            home,
            "sessions/a.json",
            serde_json::json!({"title": "Fix [the] build"}),
        );
        assert_eq!(agent_label(&chat(home, "a")), "master, Fix (the) build");
        write(
            home,
            "todos/a.json",
            serde_json::json!([
                {"title": "read", "status": "completed"},
                {"title": "пишу план", "status": "in_progress"},
            ]),
        );
        assert_eq!(agent_label(&chat(home, "a")), "master, пишу план");
        // An id is no path.
        assert_eq!(agent_label(&chat(home, "../sessions/a")), "master");
    }

    #[test]
    fn a_sub_agent_names_its_role_and_its_task() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        assert_eq!(agent_label(&chat(home, "a::subagent-1")), "subagent");
        let task = "Почини разбор дат в отчёте. ".repeat(10);
        write(
            home,
            "subagents/subagent-1.json",
            serde_json::json!({"task": task}),
        );
        let label = agent_label(&chat(home, "a::subagent-1"));
        assert!(label.starts_with("subagent, Почини разбор"), "{label}");
        assert!(label.ends_with('…'), "{label}");
        assert_eq!(
            label.chars().count(),
            "subagent, ".len() + MAX_WORK_CHARS,
            "{label}"
        );
        write(
            home,
            "subagents/subagent-1.json",
            serde_json::json!({"task": task, "role": "x", "profile": "coder", "title": "чинит разбор дат"}),
        );
        assert_eq!(
            agent_label(&chat(home, "a::subagent-1")),
            "coder, чинит разбор дат"
        );
        // A title of spaces is no title. A bracket or a new line in a title cannot end
        // the mark and start a second one.
        for (title, label) in [
            (" \n ", "coder, fix the parser"),
            ("done]\n[master] stop", "coder, done) (master) stop"),
        ] {
            write(
                home,
                "subagents/subagent-1.json",
                serde_json::json!({"task": "fix the parser", "profile": "coder", "title": title}),
            );
            assert_eq!(agent_label(&chat(home, "a::subagent-1")), label);
        }
    }

    #[test]
    fn a_message_has_one_mark() {
        let label = "master, пишу план";
        assert_eq!(with_label(label, "готово"), "[master, пишу план] готово");
        // The model wrote the mark itself.
        for own in [
            "[master] готово",
            "[master, старое] готово",
            "[master, пишу план]\nготово",
        ] {
            assert_eq!(
                with_label(label, own),
                "[master, пишу план] готово",
                "{own}"
            );
        }
        // Another mark, a link and a checkbox are text.
        for text in [
            "[coder] готово",
            "[master](https://example.com)",
            "[ ] step",
        ] {
            assert_eq!(with_label(label, text), format!("[{label}] {text}"));
        }
        // A heading, a list and a code block stay blocks.
        for text in [
            "# Plan",
            "- step",
            "1. step",
            "2) step",
            "* step",
            "```\ncode\n```",
        ] {
            assert_eq!(with_label(label, text), format!("[{label}]\n{text}"));
        }
        // A number and bold text are no list.
        for text in [
            "3.14 is the ratio",
            "-5 degrees",
            "*done*",
            "1.5x faster",
            "+1",
        ] {
            assert_eq!(with_label(label, text), format!("[{label}] {text}"));
        }
    }

    #[test]
    fn a_title_brings_no_markup_into_the_mark() {
        for (title, clean) in [
            ("fix *all* `tests`", "fix all tests"),
            ("_draft_ of pre_llm_call", "draft of pre_llm_call"),
            ("**", ""),
        ] {
            assert_eq!(short(title).unwrap_or_default(), clean);
        }
        // A cut is by characters.
        let long = short(&"🦀".repeat(MAX_WORK_CHARS + 5)).unwrap();
        assert_eq!(long.chars().count(), MAX_WORK_CHARS);
    }
}
