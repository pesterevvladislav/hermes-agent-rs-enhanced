//! Credential file protection — prevents tools from reading or writing
//! sensitive credential files, and scans content for leaked secrets.
//!
//! Requirement 22.3

use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use hermes_core::ToolError;
use regex::Regex;

// ---------------------------------------------------------------------------
// Protected file patterns
// ---------------------------------------------------------------------------

/// File name patterns that indicate credential / secret files.
/// Matched case-insensitively against the file name (not the full path).
const PROTECTED_FILE_NAMES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.production",
    ".env.development",
    ".env.staging",
    ".env.test",
    "credentials",
    "credentials.json",
    "auth.json",
    "tokens.json",
    "secrets",
    "secrets.json",
    "secrets.yaml",
    "secrets.yml",
    "secret_key",
    "service-account",
    "service_account.json",
    "service-account.json",
    "gcloud-service-key.json",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".jks",
    ".keystore",
    ".pub", // SSH public keys — still sensitive in some contexts
];

/// Directory names that are always protected.
const PROTECTED_DIR_NAMES: &[&str] = &[".ssh", ".gnupg", ".aws", ".config/gcloud", ".kube"];

// ---------------------------------------------------------------------------
// Content secret patterns
// ---------------------------------------------------------------------------

static SECRET_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        (
            "Private key",
            Regex::new(r"(?i)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----").unwrap(),
        ),
        (
            "API key (sk-)",
            Regex::new(r"\bsk-(?:[a-zA-Z0-9]{20,}|[a-zA-Z0-9]+-[a-zA-Z0-9_-]{20,})").unwrap(),
        ),
        (
            "API key (sk_live)",
            Regex::new(r"\bsk_live_[a-zA-Z0-9]{20,}\b").unwrap(),
        ),
        (
            "GitHub token",
            Regex::new(r"\b(?:gh[pousr]_[a-zA-Z0-9]{36,}|github_pat_[a-zA-Z0-9_]{22,})").unwrap(),
        ),
        (
            "Telegram bot token",
            Regex::new(r"\b(?:bot)?\d{6,12}:[A-Za-z0-9_-]{30,}").unwrap(),
        ),
        (
            "AWS access key",
            Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
        ),
        (
            "Google API key",
            Regex::new(r"\bAIza[0-9A-Za-z\-_]{35}\b").unwrap(),
        ),
        (
            "Slack token",
            Regex::new(r"\bxox[bpras]-[0-9a-zA-Z\-]{10,}\b").unwrap(),
        ),
        (
            "Stripe key",
            Regex::new(r"\b[rk]k_live_[0-9a-zA-Z]{24,}\b").unwrap(),
        ),
        (
            "JWT token",
            Regex::new(r"\beyJ[A-Za-z0-9-_]+\.eyJ[A-Za-z0-9-_]+\.[A-Za-z0-9-_]+\b").unwrap(),
        ),
    ]
});

/// The start of an assignment to a secret: `password = `, `token: `. The value comes after it.
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)(?: (aws_secret_access_key) | (password|passwd|pwd)
            | secret|token|api_key|apikey|access_key ) \s* [:=] =* >? \s*",
    )
    .unwrap()
});

/// A string literal. A single quote also starts a lifetime, so its text has no space or comma.
static LITERAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""([^"]*)"|'([^'\s,]*)'|`([^`]*)`"#).unwrap());

/// The literal after this text is the name of a secret or an error text, not its value:
/// `environ["`, `env::var("`, `.expect("`.
static LOOKUP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:\w\[|\b(?:\w*env|var|var_os|get|expect)\()$").unwrap());

/// A whole literal that stands for a value: `${NAME}`, `{name}`, `<name>`.
static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:\$[A-Za-z_]\w*|\$?\{[\w.:]*\}|<[\w .-]+>)$").unwrap());

/// An unquoted value that is code: a type, a call, a path, a variable or the next key.
static CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^(?:
            : # `token::Kind`
            | \{[\w.:]*\}(?:\W|$) | <[\w\x20.-]+>
            | \$(?:[A-Za-z_(]|\{[A-Za-z_]\w*\})
            | [A-Za-z_-]+:(?:\s|$)
            | [&*]*(?:'\w+\s+)?(?:(?:mut|dyn|new|await)\s+)?(?:
                (?:String|str|string|bool|boolean|bytes|int|number|any|[iu](?:8|16|32|64|128|size)
                    |None|null|nil|true|false)(?:\W|$)
                | [A-Za-z_]\w*(?:(?:::|\.|->|\?\.)[A-Za-z_]\w*)*!?[(\[<]
                | [A-Za-z_]+(?:(?:::|\.|->|\?\.)[A-Za-z_]+)+(?:\W|$)
                | (?i:[A-Za-z_]*(?:password|passwd|pwd|secret|token|key))(?:\W|$)
            )
        )",
    )
    .unwrap()
});

// ---------------------------------------------------------------------------
// CredentialGuard
// ---------------------------------------------------------------------------

/// Guards against reading or writing credential files and content containing secrets.
#[derive(Debug, Clone)]
pub struct CredentialGuard {
    /// Additional file name patterns to protect (case-insensitive glob).
    extra_protected_names: Vec<String>,
    /// If true, also block writes that contain detected secrets.
    scan_content: bool,
}

impl CredentialGuard {
    /// Create a new guard with default protected patterns and content scanning enabled.
    pub fn new() -> Self {
        Self {
            extra_protected_names: Vec::new(),
            scan_content: true,
        }
    }

    /// Create a guard that only checks file paths, not content.
    pub fn path_only() -> Self {
        Self {
            extra_protected_names: Vec::new(),
            scan_content: false,
        }
    }

    /// Add an extra protected file name pattern.
    pub fn with_extra_protected_name(mut self, name: &str) -> Self {
        self.extra_protected_names.push(name.to_lowercase());
        self
    }

    /// Check whether a file path refers to a protected credential file.
    pub fn is_protected_file(&self, path: &Path) -> bool {
        is_protected_file_with_extra(path, &self.extra_protected_names)
    }

    /// Check whether reading a file is allowed.
    ///
    /// Returns `Err(ToolError)` if the file is a protected credential file.
    pub fn check_read_access(&self, path: &Path) -> Result<(), ToolError> {
        if self.is_protected_file(path) {
            return Err(ToolError::ExecutionFailed(format!(
                "Access denied: '{}' is a protected credential file",
                path.display()
            )));
        }
        Ok(())
    }

    /// Check whether writing to a file is allowed.
    ///
    /// Returns `Err(ToolError)` if the target is a protected file or if the
    /// content contains detectable secrets (when content scanning is enabled).
    pub fn check_write_access(&self, path: &Path, content: &str) -> Result<(), ToolError> {
        // Check path first
        if self.is_protected_file(path) {
            return Err(ToolError::ExecutionFailed(format!(
                "Write denied: '{}' is a protected credential file",
                path.display()
            )));
        }

        if is_control_file(path) {
            return Err(ToolError::ExecutionFailed(format!(
                "Write denied: '{}' controls what the agent or a new shell runs",
                path.display()
            )));
        }

        // Optionally scan content for secrets
        if self.scan_content {
            if let Some(detection) = detect_secrets(content) {
                return Err(ToolError::ExecutionFailed(format!(
                    "Write denied: content contains detected secret ({})",
                    detection
                )));
            }
        }

        Ok(())
    }
}

impl Default for CredentialGuard {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Standalone helper functions
// ---------------------------------------------------------------------------

/// Check whether a file path refers to a protected credential file
/// (using the built-in pattern list only).
pub fn is_protected_file(path: &Path) -> bool {
    is_protected_file_with_extra(path, &[])
}

/// The name of a file says nothing about what a link leads to, so both the
/// path as written and the file it reaches are checked.
fn is_protected_file_with_extra(path: &Path, extra: &[String]) -> bool {
    has_protected_name(path, extra) || has_protected_name(&resolve(path), extra)
}

fn follow(mut out: PathBuf, path: &Path, hops: u8) -> PathBuf {
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::RootDir | Component::Prefix(_) => out.push(part),
            Component::Normal(name) => {
                out.push(name);
                if let (Ok(target), Some(hops)) = (std::fs::read_link(&out), hops.checked_sub(1)) {
                    out.pop();
                    out = follow(out, &target, hops);
                }
            }
        }
    }
    out
}

/// `path` as the system reaches it: absolute, without `.` and `..`, with every
/// link followed, also when the file does not exist yet.
fn resolve(path: &Path) -> PathBuf {
    follow(std::env::current_dir().unwrap_or_default(), path, 40)
}

/// Files of a Hermes home that say what runs without a question, or run code.
const HOME_CONTROL: &[&str] = &[
    "approval_allow.yaml",
    "config.yaml",
    "cli-config.yaml",
    "gateway.json",
    "mcp_servers.json",
    "gateway-restart.request",
    "shell-hooks-allowlist.json",
    "hooks",
    "pairing",
    "plugins",
    "auth",
    "profiles",
];

/// Files that a new shell runs.
const SHELL_STARTUP: &[&str] = &[
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".profile",
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".zlogin",
    ".zlogout",
];

/// A file that a tool never writes: it would give the model its own approval,
/// or code that runs later without one.
fn is_control_file(path: &Path) -> bool {
    let path = resolve(path);
    let user = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(user) = &user {
        if SHELL_STARTUP
            .iter()
            .any(|name| path == resolve(&user.join(name)))
        {
            return true;
        }
    }
    let active = hermes_config::hermes_home();
    // A profile home is `<root>/profiles/<name>`; the root counts too.
    let root = active
        .parent()
        .filter(|parent| parent.ends_with("profiles"))
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    let mut homes = vec![active];
    homes.extend(root);
    homes.extend(user.map(|user| user.join(".hermes")));
    homes.iter().any(|home| {
        HOME_CONTROL.iter().any(|name| {
            // The profile itself is under `profiles`: only other files there count.
            let control = resolve(&home.join(name));
            if *name == "profiles" {
                path.strip_prefix(&control).is_ok_and(|rest| {
                    rest.components()
                        .nth(1)
                        .and_then(|part| part.as_os_str().to_str())
                        .is_some_and(|part| HOME_CONTROL.contains(&part))
                })
            } else {
                path.starts_with(&control)
            }
        })
    })
}

fn has_protected_name(path: &Path, extra: &[String]) -> bool {
    let path_str = path.to_string_lossy();

    // The environment of a process holds its keys.
    if path.starts_with("/proc") && path.ends_with("environ") {
        return true;
    }

    // Check directory components
    for component in path.components() {
        if let std::path::Component::Normal(os_str) = component {
            if let Some(s) = os_str.to_str() {
                let lower = s.to_lowercase();
                for &dir in PROTECTED_DIR_NAMES {
                    if lower == dir || path_str.contains(&format!("/{}/", dir)) {
                        return true;
                    }
                }
            }
        }
    }

    // Check file name
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let lower = name.to_lowercase();

        // Exact matches
        for &protected in PROTECTED_FILE_NAMES {
            if lower == protected {
                return true;
            }
        }

        // Extension matches
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let ext_lower = ext.to_lowercase();
            for &protected in PROTECTED_FILE_NAMES {
                if protected.starts_with('.') && ext_lower == protected[1..] {
                    return true;
                }
            }
        }

        // Substring matches for credential/secret
        if lower.contains("credential") || lower.contains("secret") || lower.contains("private_key")
        {
            return true;
        }

        // Extra patterns
        for pat in extra {
            if lower == *pat {
                return true;
            }
        }
    }

    false
}

/// Detect secrets in content. Returns the name of the first detected pattern, or None.
pub fn detect_secrets(content: &str) -> Option<&'static str> {
    for (name, regex) in SECRET_PATTERNS.iter() {
        if regex.is_match(content) {
            return Some(name);
        }
    }
    ASSIGNMENT.captures_iter(content).find_map(|found| {
        // Only a password can be short or hold spaces.
        let (name, any_text) = if found.get(1).is_some() {
            ("AWS secret key", true)
        } else if found.get(2).is_some() {
            ("Password assignment", true)
        } else {
            ("Generic secret assignment", false)
        };
        let start = found.get(0)?.end();
        let line = content[start..].lines().next().unwrap_or_default();
        let spaced = content[..start].ends_with(char::is_whitespace);
        is_secret_value(line, any_text, spaced).then_some(name)
    })
}

/// Whether the text after `password = ` holds a secret. Text that is not clearly code counts as
/// one. `spaced`: a space stands before the value, as in code and not in `Password=abc;`.
fn is_secret_value(line: &str, any_text: bool, spaced: bool) -> bool {
    const MIN_LEN: usize = 8;
    let has_text = |text: &str| text.contains(char::is_alphanumeric);
    let long_enough = |text: &str| any_text || text.chars().count() >= MIN_LEN;

    let value = first_value(line);
    for found in LITERAL.captures_iter(value) {
        let (Some(whole), Some(text)) = (found.get(0), found.iter().skip(1).flatten().next())
        else {
            continue;
        };
        let (before, text) = (&value[..whole.start()], text.as_str());
        // `the value from "Settings"`: the quotes belong to a sentence.
        let last_word = before
            .trim_end()
            .rsplit(|c: char| !c.is_alphanumeric())
            .next()
            .unwrap_or_default();
        let sentence = before.ends_with(char::is_whitespace)
            && !last_word.is_empty()
            && !matches!(last_word, "or" | "else");
        if has_text(text)
            && long_enough(whole.as_str())
            && (any_text || !text.contains(char::is_whitespace))
            && !sentence
            && !PLACEHOLDER.is_match(text)
            && !LOOKUP.is_match(before)
        {
            return true;
        }
        if before.is_empty() {
            return false;
        }
    }

    let word = line.split_whitespace().next().unwrap_or_default();
    // `token: value,` and `let token = value;`
    let variable = spaced
        && value.chars().all(|c| c.is_ascii_alphabetic() || c == '_')
        && line[value.len()..].starts_with([',', ';', ')']);
    has_text(word) && long_enough(word) && !variable && !CODE.is_match(value)
}

/// Cuts a line at the end of its first value: a separator, an outer bracket or a block after it.
fn first_value(line: &str) -> &str {
    let (mut depth, mut quoted, mut previous) = (0u32, false, ' ');
    for (at, c) in line.char_indices() {
        match c {
            '"' | '`' => quoted = !quoted,
            _ if quoted => {}
            ',' | ';' | ')' | ']' | '}' if depth == 0 => return &line[..at],
            '{' if depth == 0 && at > 0 && previous.is_whitespace() => return &line[..at],
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '>' if !matches!(previous, '-' | '=') => depth = depth.saturating_sub(1),
            _ => {}
        }
        previous = c;
    }
    line
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_protected_file_is_protected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "A=1").unwrap();
        std::os::unix::fs::symlink(".env", dir.path().join("notes.txt")).unwrap();
        assert!(is_protected_file(&dir.path().join("notes.txt")));
    }

    #[test]
    fn the_environment_of_a_process_is_protected() {
        assert!(is_protected_file(Path::new("/proc/self/environ")));
        assert!(is_protected_file(Path::new("/proc/1/task/1/environ")));
        assert!(!is_protected_file(Path::new("/proc/self/status")));
    }

    #[test]
    fn approval_config_and_startup_files_are_never_written() {
        let home = tempfile::tempdir().unwrap();
        let _home = crate::approval::HomeScope::set(home.path());
        let guard = CredentialGuard::new();
        let user = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        for path in [
            home.path().join("approval_allow.yaml"),
            home.path().join("config.yaml"),
            home.path().join("mcp_servers.json"),
            home.path().join("gateway-restart.request"),
            home.path().join("plugins/x/plugin.py"),
            home.path().join("new/../config.yaml"),
            user.join(".bashrc"),
        ] {
            assert!(guard.check_write_access(&path, "x").is_err(), "{path:?}");
        }
        for path in [
            home.path().join("notes.md"),
            home.path().join("profiles/work/notes.md"),
            PathBuf::from("/tmp/project/config.yaml"),
        ] {
            assert!(guard.check_write_access(&path, "x").is_ok(), "{path:?}");
        }
    }

    #[test]
    fn test_protected_env_files() {
        assert!(is_protected_file(Path::new(".env")));
        assert!(is_protected_file(Path::new("/home/user/project/.env")));
        assert!(is_protected_file(Path::new(".env.local")));
        assert!(is_protected_file(Path::new(".env.production")));
    }

    #[test]
    fn test_protected_key_files() {
        assert!(is_protected_file(Path::new("id_rsa")));
        assert!(is_protected_file(Path::new("/home/user/.ssh/id_rsa")));
        assert!(is_protected_file(Path::new("server.key")));
        assert!(is_protected_file(Path::new("cert.pem")));
        assert!(is_protected_file(Path::new("keystore.p12")));
        assert!(is_protected_file(Path::new("keystore.jks")));
    }

    #[test]
    fn test_protected_directory() {
        assert!(is_protected_file(Path::new("/home/user/.ssh/config")));
        assert!(is_protected_file(Path::new(
            "/home/user/.gnupg/pubring.gpg"
        )));
        assert!(is_protected_file(Path::new("/home/user/.aws/credentials")));
    }

    #[test]
    fn test_protected_name_patterns() {
        assert!(is_protected_file(Path::new("auth/tokens.json")));
        assert!(is_protected_file(Path::new("auth.json")));
        assert!(is_protected_file(Path::new("credentials.json")));
        assert!(is_protected_file(Path::new("secrets.yaml")));
        assert!(is_protected_file(Path::new("service-account.json")));
        assert!(is_protected_file(Path::new("my_credentials")));
        assert!(is_protected_file(Path::new("app_secrets")));
    }

    #[test]
    fn test_not_protected() {
        assert!(!is_protected_file(Path::new("main.rs")));
        assert!(!is_protected_file(Path::new("Cargo.toml")));
        assert!(!is_protected_file(Path::new("README.md")));
        assert!(!is_protected_file(Path::new("src/app.rs")));
        assert!(!is_protected_file(Path::new("config.yaml")));
    }

    #[test]
    fn test_check_read_access_blocked() {
        let guard = CredentialGuard::new();
        assert!(guard.check_read_access(Path::new(".env")).is_err());
        assert!(guard
            .check_read_access(Path::new("/home/.ssh/id_rsa"))
            .is_err());
    }

    #[test]
    fn test_check_read_access_allowed() {
        let guard = CredentialGuard::new();
        assert!(guard.check_read_access(Path::new("main.rs")).is_ok());
        assert!(guard.check_read_access(Path::new("config.yaml")).is_ok());
    }

    #[test]
    fn test_check_write_access_blocked_path() {
        let guard = CredentialGuard::new();
        assert!(guard
            .check_write_access(Path::new(".env"), "hello")
            .is_err());
    }

    #[test]
    fn test_check_write_access_blocked_content() {
        let guard = CredentialGuard::new();
        // Contains an API key pattern
        assert!(guard
            .check_write_access(
                Path::new("config.txt"),
                "sk-abcdefghijklmnopqrstuvwxyz1234567890"
            )
            .is_err());
        // Contains a private key
        assert!(guard
            .check_write_access(
                Path::new("notes.txt"),
                "-----BEGIN RSA PRIVATE KEY-----\nsomekey"
            )
            .is_err());
    }

    #[test]
    fn test_check_write_access_allowed() {
        let guard = CredentialGuard::new();
        assert!(guard
            .check_write_access(Path::new("output.txt"), "Hello world")
            .is_ok());
        assert!(guard
            .check_write_access(Path::new("main.rs"), "fn main() {}")
            .is_ok());
    }

    #[test]
    fn test_path_only_guard() {
        let guard = CredentialGuard::path_only();
        // Path check still works
        assert!(guard.check_read_access(Path::new(".env")).is_err());
        // But content scanning is disabled
        assert!(guard
            .check_write_access(
                Path::new("output.txt"),
                "sk-abcdefghijklmnopqrstuvwxyz1234567890"
            )
            .is_ok());
    }

    #[test]
    fn test_detect_secrets() {
        assert!(detect_secrets("sk-abcdefghijklmnopqrstuvwxyz1234567890ABCDEF").is_some());
        assert!(detect_secrets("-----BEGIN PRIVATE KEY-----\nMIIEvg").is_some());
        assert!(detect_secrets("password = hunter2").is_some());
        assert!(detect_secrets("api_key = 1234567890abcdef").is_some());
        assert!(detect_secrets("AKIAIOSFODNN7EXAMPLE").is_some());
        assert!(detect_secrets("Hello, world!").is_none());
        assert!(detect_secrets("fn main() { println!(\"hello\"); }").is_none());
    }

    /// Code that names a secret but does not hold one.
    #[test]
    fn plain_code_is_not_a_secret() {
        for code in [
            "token: Option<String>,",
            "password: &str,",
            "password: &'a str",
            "password: String,",
            "password: bool,",
            "password: string;",
            "let api_key = config.api_key.clone();",
            "let token = self.get_access_token().await?;",
            "token: token.into(),",
            "api_key=api_key,",
            "self.password = password",
            "password = os.environ[\"DB_PASSWORD\"]",
            "let token = std::env::var(\"TELEGRAM_BOT_TOKEN\")",
            "$password = $request->password;",
            "format!(\"token={token}&type={kind}\")",
            "TOKEN=<token>",
            "password: ${DB_PASSWORD}",
            "password = \"\"",
            "password: ***",
            "if password == other.password {",
            "use crate::token::TokenKind;",
            "let token = CancellationToken::new();",
            "let token = response;",
            "Login { password: value, user }",
            "fn send(token: &str, name = \"telegram-bot\")",
            "token: taken from \"BotFather\"",
            "password = \"<password>\"",
            "token:\n    description: the key of the bot",
        ] {
            assert_eq!(detect_secrets(code), None, "{code}");
        }
    }

    /// The keys are joined here from parts, so this file holds none.
    #[test]
    fn real_keys_are_found() {
        let body = "Ab3dEf6hIj9kLm2nOp5qRs8tUv1wXy4zAb3dEf6h";
        for secret in [
            format!("-----BEGIN {} PRIVATE KEY-----", "OPENSSH"),
            format!("-----BEGIN {} PRIVATE KEY-----", "ENCRYPTED"),
            format!("-----BEGIN PGP {} KEY BLOCK-----", "PRIVATE"),
            format!("sk-{}-{body}", "ant-api03"),
            format!("sk-{}-{body}", "proj"),
            format!("gho_{body}"),
            format!("ghu_{body}"),
            format!("ghr_{body}"),
            format!("github_{}_{body}", "pat"),
            format!("{}:{}", 123456789, &body[..35]),
            format!(
                "https://api.example.com/bot{}:{}/getMe",
                123456789,
                &body[..35]
            ),
            format!("let token: String = \"{body}\".into();"),
            format!("token: Option<&str> = Some(\"{body}\")"),
            format!("let token = String::from(\"{body}\");"),
            format!("fn login(token: &str, api_key = \"{body}\")"),
            format!("password: str = \"{}\"", "hunter2"),
            format!("password: {}", "hunter2"),
            format!("password == \"{}\"", "hunter2"),
            format!("api_key: {body}="),
            format!("let token =\n    \"{body}\";"),
            format!("token = os.getenv(\"TOKEN\", \"{body}\")"),
            format!("token = process.env.TOKEN || \"{body}\""),
            format!("password: ${{DB_PASSWORD:-{}}}", "hunter2"),
            format!("Server=db;Password={};", "letmein"),
            format!("password = \"{}\"", "correct horse"),
            format!("aws_secret_access_key = {body}"),
        ] {
            assert!(detect_secrets(&secret).is_some(), "{secret}");
        }
    }

    #[test]
    fn test_extra_protected_names() {
        let guard = CredentialGuard::new().with_extra_protected_name("my_custom_secret");
        assert!(guard.is_protected_file(Path::new("my_custom_secret")));
        assert!(guard.is_protected_file(Path::new(".env"))); // still works
    }

    #[test]
    fn test_case_insensitive() {
        assert!(is_protected_file(Path::new(".ENV")));
        assert!(is_protected_file(Path::new("Credentials.JSON")));
        assert!(is_protected_file(Path::new("ID_RSA")));
        assert!(is_protected_file(Path::new("Server.KEY")));
    }
}
