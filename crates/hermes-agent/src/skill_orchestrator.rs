//! Skill orchestrator and slash command system.
//!
//! Scans `<hermes home>/skills/` for SKILL.md files, builds a `/command` → skill
//! mapping, and provides helpers for invoking skills via slash commands and
//! preloading skills for session-wide use.
//!
//! Corresponds to Python `agent/skill_commands.py`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use regex::Regex;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// Information about a registered skill command.
#[derive(Debug, Clone)]
pub struct SkillCommandInfo {
    /// Original skill name from frontmatter.
    pub name: String,
    /// Short description.
    pub description: String,
    /// Path to the SKILL.md file.
    pub skill_md_path: PathBuf,
    /// Directory containing the skill.
    pub skill_dir: PathBuf,
}

/// Parsed SKILL.md frontmatter.
#[derive(Debug, Clone, Default)]
pub struct SkillFrontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
    pub platform: Option<Vec<String>>,
}

// ---------------------------------------------------------------------------
// Frontmatter parsing
// ---------------------------------------------------------------------------

/// Parse YAML frontmatter from a SKILL.md file.
///
/// Expects the file to start with `---\n...\n---\n` followed by the body.
/// Returns (frontmatter, body).
pub fn parse_frontmatter(content: &str) -> (SkillFrontmatter, &str) {
    let trimmed = content.trim_start();
    if !trimmed.starts_with("---") {
        return (SkillFrontmatter::default(), content);
    }

    // Find the closing ---
    let after_first = &trimmed[3..];
    let after_first = after_first.trim_start_matches(['\r', '\n']);

    if let Some(end_idx) = after_first.find("\n---") {
        let yaml_block = &after_first[..end_idx];
        let body_start = end_idx + 4; // skip \n---
        let body = after_first[body_start..].trim_start_matches(['\r', '\n']);

        let fm = parse_yaml_frontmatter(yaml_block);
        (fm, body)
    } else {
        (SkillFrontmatter::default(), content)
    }
}

/// Minimal YAML frontmatter parser (no full YAML dependency needed).
fn parse_yaml_frontmatter(yaml: &str) -> SkillFrontmatter {
    let mut fm = SkillFrontmatter::default();

    for line in yaml.lines() {
        let line = line.trim();
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim();
            let value = value.trim().trim_matches('"').trim_matches('\'');
            match key {
                "name" => fm.name = Some(value.to_string()),
                "description" => fm.description = Some(value.to_string()),
                _ => {}
            }
        }
    }

    fm
}

// ---------------------------------------------------------------------------
// Slug normalization
// ---------------------------------------------------------------------------

lazy_static::lazy_static! {
    static ref SKILL_INVALID_CHARS: Regex = Regex::new(r"[^a-z0-9-]").unwrap();
    static ref SKILL_MULTI_HYPHEN: Regex = Regex::new(r"-{2,}").unwrap();
}

/// Normalize a skill name into a clean hyphen-separated slug.
fn slugify_skill_name(name: &str) -> String {
    let lower = name.to_lowercase().replace([' ', '_'], "-");
    let cleaned = SKILL_INVALID_CHARS.replace_all(&lower, "");
    let deduped = SKILL_MULTI_HYPHEN.replace_all(&cleaned, "-");
    deduped.trim_matches('-').to_string()
}

// ---------------------------------------------------------------------------
// SkillOrchestrator
// ---------------------------------------------------------------------------

/// Manages skill discovery, slash command resolution, and skill invocation.
pub struct SkillOrchestrator {
    /// Mapping from `/command-name` to skill info.
    commands: HashMap<String, SkillCommandInfo>,
    /// Base skills directory (typically `~/.hermes/skills/`).
    skills_dir: PathBuf,
}

impl SkillOrchestrator {
    /// Create a new orchestrator with the given skills directory.
    pub fn new(skills_dir: impl Into<PathBuf>) -> Self {
        Self {
            commands: HashMap::new(),
            skills_dir: skills_dir.into(),
        }
    }

    /// Create an orchestrator using the default `<hermes home>/skills/` directory.
    pub fn default_dir() -> Self {
        Self::new(hermes_config::hermes_home().join("skills"))
    }

    /// Scan the skills directory and build the command mapping.
    ///
    /// Returns a reference to the updated commands map.
    pub fn scan_skill_commands(&mut self) -> &HashMap<String, SkillCommandInfo> {
        self.commands.clear();

        if !self.skills_dir.exists() {
            return &self.commands;
        }

        let mut seen_names = std::collections::HashSet::new();

        self.scan_directory(&self.skills_dir.clone(), &mut seen_names);

        &self.commands
    }

    /// Recursively scan a directory for SKILL.md files.
    fn scan_directory(&mut self, dir: &Path, seen_names: &mut std::collections::HashSet<String>) {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };

        for entry in entries.flatten() {
            let path = entry.path();

            // Skip hidden directories
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.starts_with('.') {
                    continue;
                }
            }

            if path.is_dir() {
                // Check for SKILL.md in this directory
                let skill_md = path.join("SKILL.md");
                if skill_md.exists() {
                    self.register_skill(&skill_md, seen_names);
                }
                // Also recurse into subdirectories
                self.scan_directory(&path, seen_names);
            }
        }
    }

    /// Register a single SKILL.md file.
    fn register_skill(
        &mut self,
        skill_md_path: &Path,
        seen_names: &mut std::collections::HashSet<String>,
    ) {
        let content = match std::fs::read_to_string(skill_md_path) {
            Ok(c) => c,
            Err(_) => return,
        };

        let (frontmatter, body) = parse_frontmatter(&content);

        let name = frontmatter.name.unwrap_or_else(|| {
            skill_md_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string()
        });

        if seen_names.contains(&name) {
            return;
        }
        seen_names.insert(name.clone());

        let description = frontmatter.description.unwrap_or_else(|| {
            // Use first non-heading, non-empty line from body
            body.lines()
                .map(|l| l.trim())
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|l| l.chars().take(80).collect())
                .unwrap_or_else(|| format!("Invoke the {} skill", name))
        });

        let cmd_name = slugify_skill_name(&name);
        if cmd_name.is_empty() {
            return;
        }

        let skill_dir = skill_md_path
            .parent()
            .unwrap_or(skill_md_path)
            .to_path_buf();

        self.commands.insert(
            format!("/{cmd_name}"),
            SkillCommandInfo {
                name,
                description,
                skill_md_path: skill_md_path.to_path_buf(),
                skill_dir,
            },
        );
    }

    /// Get the current commands mapping.
    pub fn get_commands(&self) -> &HashMap<String, SkillCommandInfo> {
        &self.commands
    }

    /// Resolve a user-typed `/command` to its canonical key.
    ///
    /// Hyphens and underscores are treated interchangeably.
    pub fn resolve_skill_command_key(&self, command: &str) -> Option<String> {
        if command.is_empty() {
            return None;
        }
        let normalized = format!("/{}", command.trim_start_matches('/').replace('_', "-"));
        if self.commands.contains_key(&normalized) {
            Some(normalized)
        } else {
            None
        }
    }

    /// Build the user message content for a skill slash command invocation.
    pub fn build_skill_invocation_message(
        &self,
        cmd_key: &str,
        user_instruction: &str,
    ) -> Option<String> {
        let info = self.commands.get(cmd_key)?;

        let content = match std::fs::read_to_string(&info.skill_md_path) {
            Ok(c) => c,
            Err(_) => return Some(format!("[Failed to load skill: {}]", info.name)),
        };

        let (_, body) = parse_frontmatter(&content);

        let mut parts = vec![
            format!(
                "[SYSTEM: The user has invoked the \"{}\" skill, indicating they want \
                 you to follow its instructions. The full skill content is loaded below.]",
                info.name
            ),
            String::new(),
            body.trim().to_string(),
        ];

        if !user_instruction.is_empty() {
            parts.push(String::new());
            parts.push(format!(
                "The user has provided the following instruction alongside the skill invocation: {}",
                user_instruction
            ));
        }

        Some(parts.join("\n"))
    }

    /// Load multiple skills for session-wide preloading.
    ///
    /// Returns (prompt_text, loaded_skill_names, missing_identifiers).
    pub fn build_preloaded_skills_prompt(
        &self,
        identifiers: &[String],
    ) -> (String, Vec<String>, Vec<String>) {
        let mut prompt_parts = Vec::new();
        let mut loaded_names = Vec::new();
        let mut missing = Vec::new();
        let mut seen = std::collections::HashSet::new();

        for identifier in identifiers {
            let identifier = identifier.trim();
            if identifier.is_empty() || seen.contains(identifier) {
                continue;
            }
            seen.insert(identifier.to_string());

            // Try to resolve as a command key
            let cmd_key = self.resolve_skill_command_key(identifier);
            let info = cmd_key.as_ref().and_then(|k| self.commands.get(k));

            match info {
                Some(info) => {
                    let content = match std::fs::read_to_string(&info.skill_md_path) {
                        Ok(c) => c,
                        Err(_) => {
                            missing.push(identifier.to_string());
                            continue;
                        }
                    };
                    let (_, body) = parse_frontmatter(&content);

                    let activation = format!(
                        "[SYSTEM: The user launched this CLI session with the \"{}\" skill \
                         preloaded. Treat its instructions as active guidance for the duration \
                         of this session unless the user overrides them.]",
                        info.name
                    );
                    prompt_parts.push(format!("{}\n\n{}", activation, body.trim()));
                    loaded_names.push(info.name.clone());
                }
                None => {
                    missing.push(identifier.to_string());
                }
            }
        }

        (prompt_parts.join("\n\n"), loaded_names, missing)
    }
}

// ---------------------------------------------------------------------------
// Built-in skill
// ---------------------------------------------------------------------------

/// The built-in `hermes-agent` skill: what hermes-rs is, its commands, files and
/// Telegram send. One file, compiled into the binary.
pub const BUILTIN_HERMES_AGENT_SKILL: &str = include_str!("../assets/skills/hermes-agent/SKILL.md");

/// Location of the built-in skill under `<hermes home>/skills/`. The Python
/// Hermes keeps a skill of the same name there when `HERMES_HOME` points to its
/// home; such a file is not ours and is never replaced.
const BUILTIN_HERMES_AGENT_SKILL_PATH: [&str; 3] =
    ["autonomous-ai-agents", "hermes-agent", "SKILL.md"];

/// Name of the copy of the built-in text that lies next to `SKILL.md`, as hermes-rs wrote
/// it. A `SKILL.md` that still equals this copy was never edited, so a newer built-in text
/// may replace it. The leading dot keeps it out of skill listings.
const BUILTIN_SKILL_ORIG_NAME: &str = ".SKILL.md.orig";

/// What lies at a path that hermes-rs may overwrite.
enum Slot {
    Missing,
    Text(Vec<u8>),
    /// Not a regular file, or not readable: never touched.
    Foreign,
}

/// Read a file, but only after its metadata says it is a regular file: opening a FIFO
/// for reading blocks the start of the program.
fn read_slot(path: &Path) -> Slot {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Slot::Missing,
        Err(e) => {
            tracing::warn!(
                "built-in skill left alone, cannot read {}: {e}",
                path.display()
            );
            return Slot::Foreign;
        }
    };
    if !meta.file_type().is_file() {
        tracing::warn!(
            "built-in skill left alone, {} is not a regular file",
            path.display()
        );
        return Slot::Foreign;
    }
    match std::fs::read(path) {
        Ok(bytes) => Slot::Text(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Slot::Missing,
        Err(e) => {
            tracing::warn!(
                "built-in skill left alone, cannot read {}: {e}",
                path.display()
            );
            Slot::Foreign
        }
    }
}

/// Write `bytes` through a temp file in the same folder and a rename, so a parallel
/// start never reads half a file.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("skill");
    let tmp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Make the `.orig` copy equal to the built-in text. An `.orig` that is not a regular
/// file stays as it is.
fn refresh_orig(orig_path: &Path) -> std::io::Result<()> {
    match read_slot(orig_path) {
        Slot::Text(orig) if orig == BUILTIN_HERMES_AGENT_SKILL.as_bytes() => Ok(()),
        Slot::Foreign => Ok(()),
        Slot::Missing | Slot::Text(_) => {
            write_atomically(orig_path, BUILTIN_HERMES_AGENT_SKILL.as_bytes())
        }
    }
}

/// Write the built-in skills into `<hermes_home>/skills/`. Next to `SKILL.md` lies
/// `.SKILL.md.orig`, the built-in text as hermes-rs wrote it:
/// - `SKILL.md` missing: write it, then the `.orig` file.
/// - `SKILL.md` equals the built-in text: write the `.orig` file when it is missing or
///   different.
/// - `SKILL.md` equals the `.orig` file (nobody edited it): replace it, then the `.orig`
///   file.
/// - Anything else is somebody's own text and stays byte for byte, as does a path that is
///   not a regular file or cannot be read.
///
/// Returns `true` when `SKILL.md` was written.
pub fn ensure_builtin_skills(hermes_home: &Path) -> std::io::Result<bool> {
    let path = BUILTIN_HERMES_AGENT_SKILL_PATH
        .iter()
        .fold(hermes_home.join("skills"), |path, part| path.join(part));
    let orig_path = path.with_file_name(BUILTIN_SKILL_ORIG_NAME);
    let built_in = BUILTIN_HERMES_AGENT_SKILL.as_bytes();
    match read_slot(&path) {
        Slot::Foreign => Ok(false),
        Slot::Missing => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            write_atomically(&path, built_in)?;
            refresh_orig(&orig_path)?;
            Ok(true)
        }
        Slot::Text(existing) if existing == built_in => {
            refresh_orig(&orig_path)?;
            Ok(false)
        }
        Slot::Text(existing) => match read_slot(&orig_path) {
            Slot::Text(orig) if orig == existing => {
                write_atomically(&path, built_in)?;
                refresh_orig(&orig_path)?;
                Ok(true)
            }
            _ => Ok(false),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_parse_frontmatter_with_yaml() {
        let content = "---\nname: my-skill\ndescription: A test skill\n---\n# Body\nHello world";
        let (fm, body) = parse_frontmatter(content);
        assert_eq!(fm.name.as_deref(), Some("my-skill"));
        assert_eq!(fm.description.as_deref(), Some("A test skill"));
        assert!(body.contains("Hello world"));
    }

    #[test]
    fn test_parse_frontmatter_without_yaml() {
        let content = "# Just a body\nNo frontmatter here.";
        let (fm, body) = parse_frontmatter(content);
        assert!(fm.name.is_none());
        assert!(body.contains("Just a body"));
    }

    #[test]
    fn test_slugify_skill_name() {
        assert_eq!(slugify_skill_name("My Cool Skill"), "my-cool-skill");
        assert_eq!(slugify_skill_name("claude_code"), "claude-code");
        assert_eq!(slugify_skill_name("gif+search"), "gifsearch");
        assert_eq!(slugify_skill_name("---test---"), "test");
    }

    #[test]
    fn test_resolve_skill_command_key() {
        let mut orch = SkillOrchestrator::new("/tmp/nonexistent");
        orch.commands.insert(
            "/my-skill".to_string(),
            SkillCommandInfo {
                name: "my-skill".to_string(),
                description: "test".to_string(),
                skill_md_path: PathBuf::from("/tmp/skill/SKILL.md"),
                skill_dir: PathBuf::from("/tmp/skill"),
            },
        );

        // Exact match
        assert_eq!(
            orch.resolve_skill_command_key("my-skill"),
            Some("/my-skill".to_string())
        );
        // Underscore → hyphen normalization
        assert_eq!(
            orch.resolve_skill_command_key("my_skill"),
            Some("/my-skill".to_string())
        );
        // With leading slash
        assert_eq!(
            orch.resolve_skill_command_key("/my-skill"),
            Some("/my-skill".to_string())
        );
        // Non-existent
        assert!(orch.resolve_skill_command_key("nonexistent").is_none());
        // Empty
        assert!(orch.resolve_skill_command_key("").is_none());
    }

    #[test]
    fn test_scan_skill_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let skill_dir = tmp.path().join("test-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: test-skill\ndescription: A test\n---\n# Test\nDo the thing.",
        )
        .unwrap();

        let mut orch = SkillOrchestrator::new(tmp.path());
        orch.scan_skill_commands();

        assert!(orch.commands.contains_key("/test-skill"));
        let info = &orch.commands["/test-skill"];
        assert_eq!(info.name, "test-skill");
        assert_eq!(info.description, "A test");
    }

    #[test]
    fn test_build_skill_invocation_message() {
        let tmp = tempfile::tempdir().unwrap();
        let skill_dir = tmp.path().join("greet");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: greet\ndescription: Greeting skill\n---\nSay hello to the user.",
        )
        .unwrap();

        let mut orch = SkillOrchestrator::new(tmp.path());
        orch.scan_skill_commands();

        let msg = orch
            .build_skill_invocation_message("/greet", "in French")
            .unwrap();
        assert!(msg.contains("greet"));
        assert!(msg.contains("Say hello to the user."));
        assert!(msg.contains("in French"));
    }

    #[test]
    fn test_build_preloaded_skills_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let skill_dir = tmp.path().join("coder");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: coder\ndescription: Coding assistant\n---\nWrite clean code.",
        )
        .unwrap();

        let mut orch = SkillOrchestrator::new(tmp.path());
        orch.scan_skill_commands();

        let (prompt, loaded, missing) =
            orch.build_preloaded_skills_prompt(&["coder".to_string(), "nonexistent".to_string()]);

        assert_eq!(loaded, vec!["coder"]);
        assert_eq!(missing, vec!["nonexistent"]);
        assert!(prompt.contains("Write clean code."));
        assert!(prompt.contains("preloaded"));
    }

    #[test]
    fn test_default_dir_uses_hermes_home_env() {
        // The skill index must follow HERMES_HOME (hermes-rs home), not ~/.hermes.
        let tmp = tempfile::tempdir().unwrap();
        let skill_dir = tmp.path().join("skills").join("demo-home-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-home-skill\ndescription: Lives in the hermes-rs home\n---\nBody.",
        )
        .unwrap();
        let _guard = crate::context::hermes_home_test_support::HermesHomeGuard::set(tmp.path());

        let mut orch = SkillOrchestrator::default_dir();
        let commands = orch.scan_skill_commands();

        assert!(commands.contains_key("/demo-home-skill"));
    }

    fn builtin_skill_path(home: &Path) -> PathBuf {
        home.join("skills")
            .join("autonomous-ai-agents")
            .join("hermes-agent")
            .join("SKILL.md")
    }

    /// The copy of the built-in text that sits next to `SKILL.md`.
    fn orig_path(home: &Path) -> PathBuf {
        builtin_skill_path(home).with_file_name(".SKILL.md.orig")
    }

    /// One frontmatter key of a SKILL.md, as text.
    fn frontmatter_text(content: &str, key: &str) -> Option<String> {
        let (frontmatter, _) = hermes_tools::tools::skill_utils::parse_frontmatter(content);
        let value = frontmatter.get(key)?;
        Some(
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string),
        )
    }

    fn skill_version(content: &str) -> Option<String> {
        frontmatter_text(content, "version")
    }

    #[test]
    fn test_builtin_skill_frontmatter_names_hermes_agent_and_has_version() {
        let (frontmatter, body) = parse_frontmatter(BUILTIN_HERMES_AGENT_SKILL);
        assert_eq!(frontmatter.name.as_deref(), Some("hermes-agent"));
        assert!(frontmatter
            .description
            .as_deref()
            .is_some_and(|d| d.contains("hermes-rs")));
        assert!(skill_version(BUILTIN_HERMES_AGENT_SKILL).is_some());
        assert!(body.contains("hermes-rs send --to telegram:"));
    }

    #[test]
    fn test_ensure_builtin_skills_writes_missing_skill() {
        let home = tempfile::tempdir().unwrap();

        assert!(ensure_builtin_skills(home.path()).unwrap());

        let written = fs::read_to_string(builtin_skill_path(home.path())).unwrap();
        assert_eq!(written, BUILTIN_HERMES_AGENT_SKILL);
        // A second start with the same version writes nothing.
        assert!(!ensure_builtin_skills(home.path()).unwrap());
    }

    #[test]
    fn test_ensure_builtin_skills_replaces_untouched_older_copy_and_keeps_references() {
        let home = tempfile::tempdir().unwrap();
        let path = builtin_skill_path(home.path());
        let skill_dir = path.parent().unwrap();
        fs::create_dir_all(skill_dir.join("references")).unwrap();
        // The older text, exactly as an earlier start wrote it next to its `.orig` copy.
        let older = "---\nname: hermes-agent\ndescription: Old hermes-rs copy\nversion: 3.3.0\nauthor: hermes-rs\n---\nOld text.";
        fs::write(&path, older).unwrap();
        fs::write(orig_path(home.path()), older).unwrap();
        fs::write(skill_dir.join("references").join("cli.md"), "ref").unwrap();

        assert!(ensure_builtin_skills(home.path()).unwrap());

        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            BUILTIN_HERMES_AGENT_SKILL
        );
        assert_eq!(
            fs::read_to_string(orig_path(home.path())).unwrap(),
            BUILTIN_HERMES_AGENT_SKILL
        );
        assert_eq!(
            fs::read_to_string(skill_dir.join("references").join("cli.md")).unwrap(),
            "ref"
        );
    }

    #[test]
    fn test_ensure_builtin_skills_keeps_file_with_same_version() {
        let home = tempfile::tempdir().unwrap();
        let path = builtin_skill_path(home.path());
        let version = skill_version(BUILTIN_HERMES_AGENT_SKILL).unwrap();
        let edited = format!(
            "---\nname: hermes-agent\nversion: {version}\nauthor: hermes-rs\n---\nEdited by the user."
        );
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &edited).unwrap();

        assert!(!ensure_builtin_skills(home.path()).unwrap());

        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    }

    /// Terminals of the Python Hermes export `HERMES_HOME=~/.hermes`, so a
    /// hermes-rs started there sees the Python skill of the same name.
    #[test]
    fn test_ensure_builtin_skills_keeps_foreign_file_with_other_version() {
        let home = tempfile::tempdir().unwrap();
        let path = builtin_skill_path(home.path());
        let foreign =
            b"---\nname: hermes-agent\ndescription: Python copy\nversion: 3.3.0\n---\nPython text.";
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, foreign).unwrap();

        assert!(!ensure_builtin_skills(home.path()).unwrap());

        assert_eq!(fs::read(&path).unwrap(), foreign);
    }

    #[test]
    fn test_ensure_builtin_skills_keeps_file_of_another_author() {
        let home = tempfile::tempdir().unwrap();
        let path = builtin_skill_path(home.path());
        let foreign = b"---\nname: hermes-agent\nversion: 3.3.0\nauthor: Nous Research\n---\nText.";
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, foreign).unwrap();

        assert!(!ensure_builtin_skills(home.path()).unwrap());

        assert_eq!(fs::read(&path).unwrap(), foreign);
    }

    #[test]
    fn test_ensure_builtin_skills_keeps_file_without_frontmatter() {
        let home = tempfile::tempdir().unwrap();
        let path = builtin_skill_path(home.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"Just notes of the user.").unwrap();

        assert!(!ensure_builtin_skills(home.path()).unwrap());

        assert_eq!(fs::read(&path).unwrap(), b"Just notes of the user.");
    }

    #[test]
    fn test_ensure_builtin_skills_keeps_file_that_is_not_utf8() {
        let home = tempfile::tempdir().unwrap();
        let path = builtin_skill_path(home.path());
        // Valid hermes-rs frontmatter followed by a byte that is not UTF-8.
        let mut bytes =
            b"---\nname: hermes-agent\nversion: 3.3.0\nauthor: hermes-rs\n---\n".to_vec();
        bytes.extend_from_slice(&[0xff, 0xfe, 0xfd]);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &bytes).unwrap();

        assert!(!ensure_builtin_skills(home.path()).unwrap());

        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn test_ensure_builtin_skills_keeps_unreadable_path() {
        let home = tempfile::tempdir().unwrap();
        let path = builtin_skill_path(home.path());
        // A directory where the file should be: reading fails, but it is not NotFound.
        fs::create_dir_all(&path).unwrap();

        assert!(!ensure_builtin_skills(home.path()).unwrap());

        assert!(path.is_dir());
    }

    #[test]
    fn test_ensure_builtin_skills_writes_orig_copy_and_leaves_no_temp_file() {
        let home = tempfile::tempdir().unwrap();

        assert!(ensure_builtin_skills(home.path()).unwrap());

        assert_eq!(
            fs::read_to_string(orig_path(home.path())).unwrap(),
            BUILTIN_HERMES_AGENT_SKILL
        );
        let mut names: Vec<String> =
            fs::read_dir(builtin_skill_path(home.path()).parent().unwrap())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
        names.sort();
        assert_eq!(names, [".SKILL.md.orig", "SKILL.md"]);
    }

    /// A file of hermes-rs with another version is the user's own once it differs from
    /// the `.orig` copy, or when there is no `.orig` copy at all.
    #[test]
    fn test_ensure_builtin_skills_keeps_user_edit_whatever_author_and_version() {
        for version in ["version: 4.0.1\n", "version: 4.2.0\n", ""] {
            for orig in [
                None,
                Some("---\nname: hermes-agent\nauthor: hermes-rs\n---\nOlder."),
            ] {
                let home = tempfile::tempdir().unwrap();
                let path = builtin_skill_path(home.path());
                let edited = format!(
                    "---\nname: hermes-agent\n{version}author: hermes-rs\n---\nEdited by the user."
                );
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, &edited).unwrap();
                if let Some(orig) = orig {
                    fs::write(orig_path(home.path()), orig).unwrap();
                }

                assert!(!ensure_builtin_skills(home.path()).unwrap());

                assert_eq!(fs::read_to_string(&path).unwrap(), edited);
                assert_eq!(
                    fs::read_to_string(orig_path(home.path())).ok().as_deref(),
                    orig
                );
            }
        }
    }

    #[test]
    fn test_ensure_builtin_skills_restores_missing_or_stale_orig_of_current_skill() {
        for stale in [None, Some("stale text")] {
            let home = tempfile::tempdir().unwrap();
            let path = builtin_skill_path(home.path());
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, BUILTIN_HERMES_AGENT_SKILL).unwrap();
            if let Some(stale) = stale {
                fs::write(orig_path(home.path()), stale).unwrap();
            }

            assert!(!ensure_builtin_skills(home.path()).unwrap());

            assert_eq!(
                fs::read_to_string(orig_path(home.path())).unwrap(),
                BUILTIN_HERMES_AGENT_SKILL
            );
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                BUILTIN_HERMES_AGENT_SKILL
            );
        }
    }

    /// Run `ensure_builtin_skills` on a thread: a read of a FIFO would block it forever.
    #[cfg(unix)]
    fn ensure_within_seconds(home: &Path) -> Option<std::io::Result<bool>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let home = home.to_path_buf();
        std::thread::spawn(move || {
            let _ = tx.send(ensure_builtin_skills(&home));
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).ok()
    }

    #[cfg(unix)]
    fn make_fifo(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(unix)]
    #[test]
    fn test_ensure_builtin_skills_leaves_a_fifo_skill_alone() {
        use std::os::unix::fs::FileTypeExt;
        let home = tempfile::tempdir().unwrap();
        let path = builtin_skill_path(home.path());
        make_fifo(&path);

        let result = ensure_within_seconds(home.path()).expect("start blocked on a FIFO");

        assert!(!result.unwrap());
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_fifo());
    }

    #[cfg(unix)]
    #[test]
    fn test_ensure_builtin_skills_leaves_a_fifo_orig_alone() {
        use std::os::unix::fs::FileTypeExt;
        let home = tempfile::tempdir().unwrap();
        let path = builtin_skill_path(home.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "Edited by the user.").unwrap();
        make_fifo(&orig_path(home.path()));

        let result = ensure_within_seconds(home.path()).expect("start blocked on a FIFO");

        assert!(!result.unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "Edited by the user.");
        assert!(fs::symlink_metadata(orig_path(home.path()))
            .unwrap()
            .file_type()
            .is_fifo());
    }

    #[tokio::test]
    async fn test_orig_copy_is_not_listed_as_a_skill() {
        use hermes_skills::{FileSkillStore, SkillStore};

        let home = tempfile::tempdir().unwrap();
        ensure_builtin_skills(home.path()).unwrap();
        let skills = home.path().join("skills");

        let metas = FileSkillStore::new(skills.clone()).list().await.unwrap();
        assert_eq!(metas.len(), 1, "{metas:?}");
        assert_eq!(metas[0].name, "hermes-agent");

        let mut orch = SkillOrchestrator::new(&skills);
        assert_eq!(orch.scan_skill_commands().len(), 1);

        let category_dir = skills.join("autonomous-ai-agents");
        let found = hermes_tools::tools::skill_utils::discover_skills(&[category_dir]);
        assert_eq!(found.len(), 1);
        assert!(!found[0].content.is_empty());
    }

    #[test]
    fn test_builtin_skill_is_indexed_by_the_orchestrator() {
        let home = tempfile::tempdir().unwrap();
        ensure_builtin_skills(home.path()).unwrap();

        let mut orch = SkillOrchestrator::new(home.path().join("skills"));
        let commands = orch.scan_skill_commands();

        let info = commands.get("/hermes-agent").expect("indexed");
        assert_eq!(info.name, "hermes-agent");
        assert!(info.description.contains("hermes-rs"));
    }

    #[tokio::test]
    async fn test_builtin_skill_is_found_by_skill_store() {
        use hermes_skills::{FileSkillStore, SkillStore};

        let home = tempfile::tempdir().unwrap();
        ensure_builtin_skills(home.path()).unwrap();

        let store = FileSkillStore::new(home.path().join("skills"));
        let skill = store.load("hermes-agent").await.unwrap().expect("found");

        assert_eq!(skill.name, "hermes-agent");
        assert!(skill.content.contains("hermes-rs send"));
    }
}
