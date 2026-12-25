//! Secrets are masked in tool results before the model and the hooks see them.
//! `HERMES_REDACT_SECRETS=false` or `security.redact_secrets: false` turns it off.
//!
//! The built-in set of [`Redactor`] also masks phones, IPs and e-mails, which
//! breaks code and logs, so this list holds credential shapes only.

use std::sync::LazyLock;

use hermes_intelligence::{RedactionPattern, Redactor};

/// Read once: a command of the model cannot turn it off during a session.
static ENABLED: LazyLock<bool> = LazyLock::new(|| match std::env::var("HERMES_REDACT_SECRETS") {
    Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "0" | "no"),
    Err(_) => hermes_tools::net::config_flag("security", "redact_secrets") != Some(false),
});

fn redactor(patterns: &[(&str, &str)]) -> Redactor {
    let mut redactor = Redactor::empty();
    for (regex, replacement) in patterns {
        redactor.add_pattern(RedactionPattern {
            name: "secret".into(),
            regex: regex::Regex::new(regex).expect("static pattern"),
            replacement: (*replacement).into(),
        });
    }
    redactor
}

/// Shapes that are a secret wherever they stand. No value class takes `\` or a
/// quote, so a result that is JSON stays valid.
const TOKENS: &[(&str, &str)] = &[
    (
        r"(^|[^A-Za-z0-9_-]|\\[nrt])(?:(?:sk|pk)-[A-Za-z0-9_-]{20,}|[sr]k_live_[A-Za-z0-9]{10,}|gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[A-Za-z0-9_-]{30,}|AKIA[A-Z0-9]{16}|hf_[A-Za-z0-9]{30,}|(?:bot)?\d{8,12}:[A-Za-z0-9_-]{35,})",
        "${1}[REDACTED]",
    ),
    (
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
        "[REDACTED_PRIVATE_KEY]",
    ),
    (r#"(://[^/\s:@"'\\]+:)[^/\s@"'\\$\{]+@"#, "${1}[REDACTED]@"),
];

/// Assignments in command output and the like. File contents skip them, as in the
/// reference: a masked line of code breaks the next edit of that file.
const ASSIGNMENTS: &[(&str, &str)] = &[
    (
        r#"((?:API_?KEY|TOKEN|SECRET|PASSWORD|PASSWD)(?:_[A-Z0-9_]*)?=(?:\\?["'])?)[^\s"'\\$(){}\[\]/~.][^\s"'\\$(){}]{7,}"#,
        "${1}[REDACTED]",
    ),
    (
        r#"(?i)(authorization: *bearer +)[A-Za-z0-9._~+/=-]{20,}"#,
        "${1}[REDACTED]",
    ),
    (
        r#"(\\?"(?:access_token|refresh_token|api_key|client_secret|password)\\?" *: *\\?")[^"\\]{8,}"#,
        "${1}[REDACTED]",
    ),
];

static FILE_TEXT: LazyLock<Redactor> = LazyLock::new(|| redactor(TOKENS));
static OUTPUT: LazyLock<Redactor> = LazyLock::new(|| redactor(&[TOKENS, ASSIGNMENTS].concat()));

/// The result of `tool` with its secrets masked.
pub fn redact_tool_result(tool: &str, content: &str) -> String {
    if !*ENABLED {
        return content.to_string();
    }
    match tool {
        "read_file" | "search_files" => FILE_TEXT.redact(content),
        _ => OUTPUT.redact(content),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_masked_and_code_is_kept() {
        let key = format!("sk-{}", "a1".repeat(20));
        let output = format!(
            r#"{{"result":"\n{key}\nDB_PASSWORD=hunter2hunter2\npostgres://app:s3cretpass@db/x"}}"#
        );
        let masked = redact_tool_result("terminal", &output);
        for secret in [key.as_str(), "hunter2hunter2", "s3cretpass"] {
            assert!(!masked.contains(secret), "{masked}");
        }
        assert!(serde_json::from_str::<serde_json::Value>(&masked).is_ok());

        let code = "docs/task-management-service-handler.md 10.0.0.1 a@b.io\n\
                    password = load_password()\nhttp://host:80/a, mail x@y.io";
        assert_eq!(redact_tool_result("terminal", code), code);
    }
}
