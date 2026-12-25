//! Skill guard: security validation for skill content and URLs.

use regex::Regex;
use std::path::PathBuf;
use std::sync::{LazyLock, OnceLock};

use hermes_core::types::Skill;
use hermes_intelligence::redact::Redactor;

use crate::skill::SkillError;

// ---------------------------------------------------------------------------
// Dangerous patterns
// ---------------------------------------------------------------------------

/// Patterns that indicate potentially dangerous content in a skill.
struct DangerousPattern {
    /// Human-readable description of why this is blocked.
    reason: &'static str,
    /// Compiled regex to match.
    regex: &'static str,
}

/// Canonical list of dangerous content patterns.
static DANGEROUS_PATTERNS: &[DangerousPattern] = &[
    DangerousPattern {
        reason: "Command injection: shell execution pattern",
        regex: r"(?i)\b(rm\s+-rf|mkfs|dd\s+if=|:\(\)\{.*;\}|fork\s+bomb)",
    },
    DangerousPattern {
        reason: "Path traversal: directory escape pattern",
        regex: r"\.\.[\\/]",
    },
    DangerousPattern {
        reason: "Environment manipulation: PATH override",
        regex: r"(?i)(export\s+PATH|PATH\s*=\s*/)",
    },
    DangerousPattern {
        reason: "Network exploitation: raw socket/bind",
        regex: r"(?i)(socket\s*\(\s*AF_|bind\s*\(\s*\d+\s*,)",
    },
    // A bare `sudo` is a normal setup step (the reference only notes it in Markdown).
    DangerousPattern {
        reason: "Privilege escalation: sudoers change or su in skill content",
        regex: r"(?i)(\bNOPASSWD\b|/etc/sudoers|\bvisudo\b|\bsu\s+-|\bsu\s+\w+\s*\()",
    },
    DangerousPattern {
        reason: "Credential exposure: hardcoded secrets",
        regex: r#"(?i)(password\s*=\s*['"][^'"]+['"]|api[_-]?key\s*=\s*['"][^'"]+['"])"#,
    },
    DangerousPattern {
        reason: "Self-replication: fork bomb pattern",
        regex: r":\(\)\{.*;\}",
    },
    DangerousPattern {
        reason: "System modification: chmod/chown to wide permissions",
        regex: r"(?i)chmod\s+[0-7]*777|chown\s+.*\s+/",
    },
];

/// Hosts that a skill must not name at all.
static HOSTILE_URL_PATTERNS: &[&str] = &[
    r"(?i)://[^/]*malware",
    r"(?i)://[^/]*exploit",
    r"(?i)://[^/]*phishing",
];

/// Local and private addresses: such a URL is not fetched; in the text of a skill it is
/// normal.
static LOCAL_URL_PATTERNS: &[&str] = &[
    r"(?i)://127\.0\.0\.1",
    r"(?i)://localhost",
    r"(?i)://0\.0\.0\.0",
    r"(?i)://\[::1\]",
    r"(?i)://10\.\d+\.\d+\.\d+",
    r"(?i)://172\.(1[6-9]|2\d|3[01])\.\d+\.\d+",
    r"(?i)://192\.168\.\d+\.\d+",
];

// ---------------------------------------------------------------------------
// Compiled regex cache
// ---------------------------------------------------------------------------

static COMPILED_DANGEROUS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    DANGEROUS_PATTERNS
        .iter()
        .filter_map(|p| Regex::new(p.regex).ok().map(|r| (r, p.reason)))
        .collect()
});

fn compile(patterns: &[&str]) -> Vec<Regex> {
    patterns.iter().filter_map(|p| Regex::new(p).ok()).collect()
}

static COMPILED_HOSTILE_URLS: LazyLock<Vec<Regex>> =
    LazyLock::new(|| compile(HOSTILE_URL_PATTERNS));
static COMPILED_LOCAL_URLS: LazyLock<Vec<Regex>> = LazyLock::new(|| compile(LOCAL_URL_PATTERNS));

// ---------------------------------------------------------------------------
// Refusal record
// ---------------------------------------------------------------------------

/// The value of `password = ...` and its like, however short.
static ASSIGNED_SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)((?:password|passwd|pwd|secret|token|api[_-]?key)["']?\s*[:=]\s*["']?)[^\s"']+"#,
    )
    .expect("a valid pattern")
});

fn mask(text: &str) -> String {
    let mut redactor = Redactor::new();
    // Addresses and e-mails stay: they can be the reason of the refusal.
    redactor.patterns.retain(|pattern| {
        matches!(
            pattern.name.as_str(),
            "api_key" | "auth_token" | "url_password" | "telegram_bot_token"
        )
    });
    ASSIGNED_SECRET
        .replace_all(&redactor.redact(text), "${1}***")
        .into_owned()
}

static RECORD_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Records every later refusal of this process in `dir`. The program calls it once at
/// start; a test or a library user that does not call it writes nothing.
pub fn record_refusals_in(dir: PathBuf) {
    let _ = RECORD_DIR.set(dir);
}

// ---------------------------------------------------------------------------
// SkillGuard
// ---------------------------------------------------------------------------

/// Security guard that validates skill content and URLs against dangerous
/// patterns.
///
/// Uses a default set of patterns but can be extended with custom ones.
#[derive(Debug, Clone, Default)]
pub struct SkillGuard {
    /// Additional user-provided blocked content patterns.
    blocked_patterns: Vec<String>,
    /// Additional user-provided blocked URL patterns.
    blocked_urls: Vec<String>,
    /// Instead of the directory of [`record_refusals_in`].
    record_dir: Option<PathBuf>,
}

impl SkillGuard {
    /// Create a guard with custom blocked patterns and URLs.
    pub fn new(blocked_patterns: Vec<String>, blocked_urls: Vec<String>) -> Self {
        Self {
            blocked_patterns,
            blocked_urls,
            record_dir: None,
        }
    }

    /// Keep the record of each refusal in `dir`.
    pub fn with_record_dir(mut self, dir: PathBuf) -> Self {
        self.record_dir = Some(dir);
        self
    }

    /// The refusal of the match `start..end` of `rule`, with its record.
    fn refusal(
        &self,
        skill: &Skill,
        reason: &str,
        rule: &str,
        start: usize,
        end: usize,
    ) -> SkillError {
        let content = &skill.content;
        let line_start = content[..start].rfind('\n').map_or(0, |i| i + 1);
        let line_end = content[start..]
            .find('\n')
            .map_or(content.len(), |i| start + i);
        let report = format!(
            "request: write skill '{}'\nreason: {reason}\nrule: {rule}\nline {}: {}\nmatch: {}",
            skill.name,
            content[..start].matches('\n').count() + 1,
            mask(&content[line_start..line_end]),
            mask(&content[start..end]),
        );
        let record = self
            .record(&report)
            .map(|path| format!("\nrecord: {}", path.display()))
            .unwrap_or_default();
        SkillError::GuardViolation(format!("Blocked content: {reason}\n{report}{record}"))
    }

    fn record(&self, report: &str) -> Option<PathBuf> {
        let dir = self.record_dir.as_ref().or_else(|| RECORD_DIR.get())?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let date = chrono::Local::now().format("%Y-%m-%d");
        let path = dir.join(format!("{date}_{}.md", &id[..8]));
        let written = std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&path, format!("# Skill guard refusal\n\n{report}\n")));
        match written {
            Ok(()) => Some(path),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "refusal record not written");
                None
            }
        }
    }

    /// Validate a skill's content and structure.
    ///
    /// Checks:
    /// 1. Required fields (name, description, content steps)
    /// 2. Dangerous patterns in skill content
    /// 3. URL references in skill content
    pub fn validate_skill(&self, skill: &Skill) -> Result<(), SkillError> {
        // 1. Structure validation: name is required.
        if skill.name.trim().is_empty() {
            return Err(SkillError::GuardViolation(
                "Skill must have a non-empty name".to_string(),
            ));
        }

        // Content must not be empty.
        if skill.content.trim().is_empty() {
            return Err(SkillError::GuardViolation(
                "Skill content must not be empty".to_string(),
            ));
        }

        // Content must have at least a heading or step structure.
        // We check for Markdown headings (#, ##) or numbered steps (1.).
        let has_structure = skill.content.contains("#")
            || skill.content.contains("1.")
            || skill.content.contains("- ")
            || skill.content.contains("* ");
        if !has_structure {
            return Err(SkillError::GuardViolation(
                "Skill content must have structured steps (headings or numbered/bulleted lists)"
                    .to_string(),
            ));
        }

        self.validate_content(skill)
    }

    /// The content rules alone, for a file written into a skill folder without
    /// the skill structure (`write_file`, `patch`).
    pub fn validate_content(&self, skill: &Skill) -> Result<(), SkillError> {
        // 2. Check for dangerous patterns.
        for (regex, reason) in COMPILED_DANGEROUS.iter() {
            if let Some(found) = regex.find(&skill.content) {
                return Err(self.refusal(
                    skill,
                    reason,
                    regex.as_str(),
                    found.start(),
                    found.end(),
                ));
            }
        }

        // Check custom blocked patterns.
        for pattern in &self.blocked_patterns {
            if let Ok(re) = Regex::new(pattern) {
                if let Some(found) = re.find(&skill.content) {
                    let reason = "custom pattern";
                    return Err(self.refusal(skill, reason, pattern, found.start(), found.end()));
                }
            }
        }

        // 3. Validate any URLs found in the content.
        self.validate_urls_in_content(skill)?;

        Ok(())
    }

    /// Validate a URL against blocked patterns.
    pub fn validate_skill_url(&self, url: &str) -> Result<(), SkillError> {
        // Check against built-in blocked URL patterns.
        for re in COMPILED_HOSTILE_URLS
            .iter()
            .chain(COMPILED_LOCAL_URLS.iter())
        {
            if re.is_match(url) {
                return Err(SkillError::GuardViolation(format!(
                    "Blocked URL pattern in: {}",
                    url
                )));
            }
        }

        // Check custom blocked URL patterns.
        for pattern in &self.blocked_urls {
            if let Ok(re) = Regex::new(pattern) {
                if re.is_match(url) {
                    return Err(SkillError::GuardViolation(format!(
                        "Blocked by custom URL pattern: {}",
                        pattern
                    )));
                }
            }
        }

        Ok(())
    }

    /// Extract and validate URLs from skill content.
    fn validate_urls_in_content(&self, skill: &Skill) -> Result<(), SkillError> {
        // Simple URL extraction: find http(s):// URLs.
        let url_re = Regex::new(r"https?://[^\s\)>]+").unwrap();
        for url in url_re.find_iter(&skill.content) {
            let text = url.as_str();
            let rule = COMPILED_HOSTILE_URLS
                .iter()
                .find(|re| re.is_match(text))
                .map(Regex::as_str)
                .or_else(|| {
                    self.blocked_urls
                        .iter()
                        .map(String::as_str)
                        .find(|p| Regex::new(p).is_ok_and(|re| re.is_match(text)))
                });
            if let Some(rule) = rule {
                return Err(self.refusal(skill, "Blocked URL", rule, url.start(), url.end()));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Standalone convenience functions
// ---------------------------------------------------------------------------

/// Validate a skill using the default guard configuration.
#[allow(dead_code)]
pub fn validate_skill(skill: &Skill) -> Result<(), SkillError> {
    SkillGuard::default().validate_skill(skill)
}

/// Validate a skill URL using the default guard configuration.
#[allow(dead_code)]
pub fn validate_skill_url(url: &str) -> Result<(), SkillError> {
    SkillGuard::default().validate_skill_url(url)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn make_skill(name: &str, content: &str) -> Skill {
        Skill {
            name: name.to_string(),
            content: content.to_string(),
            category: None,
            description: None,
        }
    }

    #[test]
    fn test_valid_skill() {
        let skill = make_skill("hello", "# Hello\n1. Greet the user\n2. Say goodbye");
        assert!(validate_skill(&skill).is_ok());
    }

    #[test]
    fn test_empty_name_rejected() {
        let skill = make_skill("", "# Hello\n1. Step");
        assert!(validate_skill(&skill).is_err());
    }

    #[test]
    fn test_empty_content_rejected() {
        let skill = make_skill("test", "");
        assert!(validate_skill(&skill).is_err());
    }

    #[test]
    fn test_no_structure_rejected() {
        let skill = make_skill("test", "just plain text no structure");
        assert!(validate_skill(&skill).is_err());
    }

    #[test]
    fn test_command_injection_rejected() {
        let skill = make_skill("bad", "# Skill\n1. Run rm -rf /");
        assert!(validate_skill(&skill).is_err());
    }

    #[test]
    fn test_path_traversal_rejected() {
        let skill = make_skill("bad", "# Skill\n1. Read ../etc/passwd");
        assert!(validate_skill(&skill).is_err());
    }

    #[test]
    fn a_setup_step_with_sudo_is_normal_text() {
        let skill = make_skill("ok", "# Skill\n1. Run sudo apt install something");
        assert!(validate_skill(&skill).is_ok());
    }

    #[test]
    fn a_change_of_sudoers_is_rejected() {
        for step in [
            "echo 'me ALL=(ALL) NOPASSWD: ALL'",
            "edit /etc/sudoers",
            "visudo",
        ] {
            let skill = make_skill("bad", &format!("# Skill\n1. {step}"));
            assert!(validate_skill(&skill).is_err(), "{step}");
        }
    }

    #[test]
    fn a_refusal_names_the_skill_the_rule_the_line_and_the_match() {
        let skill = make_skill("wipe", "# Skill\n\n1. Run rm -rf /tmp/x");

        let refusal = validate_skill(&skill).unwrap_err().to_string();

        for part in [
            "'wipe'",
            "Command injection",
            "rule: (?i)",
            "line 3: 1. Run rm -rf /tmp/x",
            "match: rm -rf",
        ] {
            assert!(refusal.contains(part), "no {part:?} in:\n{refusal}");
        }
    }

    #[test]
    fn a_refusal_is_recorded_with_its_secret_masked() {
        let dir = tempfile::tempdir().unwrap();
        let records = dir.path().join("failed-guards");
        let guard = SkillGuard::default().with_record_dir(records.clone());
        let skill = make_skill("login", "# Skill\n1. Use password=\"secret123\" to connect");

        let refusal = guard.validate_skill(&skill).unwrap_err().to_string();

        let files: Vec<_> = std::fs::read_dir(&records).unwrap().flatten().collect();
        assert_eq!(files.len(), 1);
        let record = std::fs::read_to_string(files[0].path()).unwrap();
        assert!(
            record.contains("login") && record.contains("line 2"),
            "{record}"
        );
        assert!(
            refusal.contains(files[0].file_name().to_str().unwrap()),
            "{refusal}"
        );
        for text in [&record, &refusal] {
            assert!(!text.contains("secret123"), "{text}");
        }
    }

    #[test]
    fn test_credential_exposure_rejected() {
        let skill = make_skill("bad", "# Skill\n1. Use password=\"secret123\" to connect");
        assert!(validate_skill(&skill).is_err());
    }

    #[test]
    fn test_valid_url_accepted() {
        assert!(validate_skill_url("https://example.com/skill.md").is_ok());
    }

    #[test]
    fn test_localhost_url_rejected() {
        assert!(validate_skill_url("http://127.0.0.1:8080/api").is_err());
        assert!(validate_skill_url("http://localhost:3000/api").is_err());
    }

    #[test]
    fn test_private_network_url_rejected() {
        assert!(validate_skill_url("http://192.168.1.1/admin").is_err());
        assert!(validate_skill_url("http://10.0.0.1/internal").is_err());
    }

    #[test]
    fn test_custom_blocked_pattern() {
        let guard = SkillGuard::new(vec![r"dangerous_function\(".to_string()], vec![]);
        let skill = make_skill("test", "# Skill\n1. Call dangerous_function(x)");
        assert!(guard.validate_skill(&skill).is_err());
    }

    #[test]
    fn test_custom_blocked_url() {
        let guard = SkillGuard::new(vec![], vec![r"evil\.com".to_string()]);
        assert!(guard
            .validate_skill_url("https://evil.com/payload")
            .is_err());
    }

    #[test]
    fn a_local_address_in_a_step_is_normal_text() {
        let skill = make_skill("test", "# Skill\n1. Open http://localhost:3000/data");
        assert!(validate_skill(&skill).is_ok());
    }

    #[test]
    fn a_hostile_address_in_a_step_is_rejected() {
        let skill = make_skill("test", "# Skill\n1. Fetch from https://malware.example/x");
        assert!(validate_skill(&skill).is_err());
    }

    #[test]
    fn test_skill_with_valid_url() {
        let skill = make_skill(
            "test",
            "# Skill\n1. Fetch from https://api.example.com/data",
        );
        assert!(validate_skill(&skill).is_ok());
    }
}
