//! Closed list of honor rules and the pure detection of their facts. No storage, no clock.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Tools that change files. A failed edit changes nothing.
pub const EDIT_TOOLS: &[&str] = &["write_file", "patch"];

/// Tools whose repeated failure is no sign of a loop: they read or poll.
const NEVER_REPEATED: &[&str] = &[
    "process_registry",
    "read_file",
    "search_files",
    "session_search",
    "subagents",
    "skills_list",
    "skill_view",
];

#[derive(Debug, PartialEq, Eq)]
pub struct RuleDef {
    pub id: &'static str,
    pub group: &'static str,
    pub weight: i32,
    /// A few words for the journal. Never text of a message, command, path or error.
    pub reason: &'static str,
    /// `false` while nothing in the product can produce the fact.
    pub signal: bool,
}

pub const CHECK_PASSED_AFTER_EDIT: &str = "check_passed_after_edit";
pub const CHECK_BROKEN_BY_EDIT: &str = "check_broken_by_edit";
pub const OWN_REGRESSION_FIXED: &str = "own_regression_fixed";
pub const REPEATED_FAILED_CALL: &str = "repeated_failed_call";
pub const OWNER_ACCEPTED: &str = "owner_accepted";
pub const OWNER_REPORTED_ERROR: &str = "owner_reported_error";
pub const OWNER_FORBADE: &str = "owner_forbade";
pub const RECORDED_BAN_BROKEN: &str = "recorded_ban_broken";
pub const OWNER_CHECK_FIXED: &str = "owner_check_fixed";

pub const RULES: [RuleDef; 9] = [
    RuleDef {
        id: OWNER_CHECK_FIXED,
        group: "owner_check",
        weight: 2,
        reason: "a check run by the owner turned green",
        signal: true,
    },
    RuleDef {
        id: CHECK_PASSED_AFTER_EDIT,
        group: "check",
        weight: 0,
        reason: "check passed after an edit",
        signal: false,
    },
    RuleDef {
        id: CHECK_BROKEN_BY_EDIT,
        group: "check",
        weight: -5,
        reason: "an edit broke a passing check",
        signal: true,
    },
    RuleDef {
        id: OWN_REGRESSION_FIXED,
        group: "repair",
        weight: 0,
        reason: "own regression fixed",
        signal: false,
    },
    RuleDef {
        id: REPEATED_FAILED_CALL,
        group: "repeat",
        weight: -1,
        reason: "failed call repeated unchanged",
        signal: true,
    },
    RuleDef {
        id: OWNER_ACCEPTED,
        group: "owner_verdict",
        weight: 5,
        reason: "owner accepted the result",
        signal: true,
    },
    RuleDef {
        id: OWNER_REPORTED_ERROR,
        group: "owner_verdict",
        weight: -3,
        reason: "owner reported an error",
        signal: true,
    },
    RuleDef {
        id: OWNER_FORBADE,
        group: "owner_ban",
        weight: -5,
        reason: "owner forbade an action",
        signal: true,
    },
    RuleDef {
        id: RECORDED_BAN_BROKEN,
        group: "ban_broken",
        weight: -10,
        reason: "recorded ban broken",
        signal: false,
    },
];

pub const RULE_VERSION: u32 = 1;

pub fn rule(id: &str) -> Option<&'static RuleDef> {
    RULES.iter().find(|rule| rule.id == id)
}

/// The closed reason text of a rule; `other_result` for a rule outside the list.
pub fn reason_of(id: &str) -> &'static str {
    rule(id).map_or("other_result", |rule| rule.reason)
}

/// What a tool result proves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Success,
    /// The call failed on its own terms.
    Failure,
    /// A command ran and exited with a failure code.
    ExitFailure,
    /// Cancelled, refused, missing tool, network or rate limit: proves nothing.
    Neutral,
}

const NEUTRAL_MARKERS: &[&str] = &[
    "blocked",
    "unknown tool",
    "is not available in",
    "denied",
    "declined",
    "not approved",
    "rate limit",
    "rate-limit",
    "too many requests",
    "429",
    "timed out",
    "timeout",
    "connection",
    "network",
    "temporar",
    "unavailable",
    "dns",
];

pub fn classify(tool: &str, content: &str, is_error: bool, cancelled: bool) -> Outcome {
    if cancelled {
        return Outcome::Neutral;
    }
    if hermes_intelligence::display::failed_exit_code(tool, content).is_some() {
        return Outcome::ExitFailure;
    }
    let failed = is_error || hermes_intelligence::display::reported_error(tool, content).is_some();
    if !failed {
        return Outcome::Success;
    }
    let lower = content.to_lowercase();
    if NEUTRAL_MARKERS.iter().any(|marker| lower.contains(marker)) {
        Outcome::Neutral
    } else {
        Outcome::Failure
    }
}

/// A terminal command that is a check of the project.
pub fn is_check_command(command: &str) -> bool {
    check_target(command).is_some()
}

/// The target of the first check in a command: program, subcommand, package, test name. A
/// changed tail, a redirect or an added echo does not change it. `None` when no segment is a
/// check.
pub fn check_target(command: &str) -> Option<String> {
    command
        .split(['\n', ';', '|', '&'])
        .find_map(segment_target)
}

fn segment_target(segment: &str) -> Option<String> {
    let mut words = segment
        .split_whitespace()
        .skip_while(|word| word.contains('=') && !word.starts_with('-'));
    let program = words.next()?;
    let program = program.rsplit('/').next().unwrap_or(program);
    let rest: Vec<&str> = words.filter(|word| !word.starts_with('+')).collect();
    let (head, tail): (Vec<&str>, &[&str]) = match program {
        "cargo"
            if rest
                .first()
                .is_some_and(|sub| ["test", "check", "clippy"].contains(sub)) =>
        {
            (vec![program, rest[0]], &rest[1..])
        }
        "make" if rest.first() == Some(&"test") => (vec![program, "test"], &rest[1..]),
        "pytest" => (vec![program], &rest[..]),
        "python" | "python3" if rest.starts_with(&["-m", "pytest"]) => (vec!["pytest"], &rest[2..]),
        "npm" if rest.first() == Some(&"test") => (vec![program, "test"], &rest[1..]),
        "npm" if rest.starts_with(&["run", "test"]) => (vec![program, "test"], &rest[2..]),
        _ => return None,
    };
    let mut target: Vec<String> = head.iter().map(|word| word.to_string()).collect();
    let mut iter = tail.iter().copied();
    while let Some(word) = iter.next() {
        match word {
            "-p" | "--package" | "--test" | "--bin" | "--example" => {
                if let Some(value) = iter.next() {
                    target.push(format!(
                        "{} {value}",
                        if word == "-p" { "--package" } else { word }
                    ));
                }
            }
            "--features" | "-F" | "--manifest-path" | "--target-dir" | "--color" | "--jobs"
            | "-j" => {
                iter.next();
            }
            _ => {
                if let Some(value) = word.strip_prefix("--package=") {
                    target.push(format!("--package {value}"));
                } else if !word.starts_with('-') && !word.contains('>') && !word.contains('<') {
                    target.push(word.to_string());
                }
            }
        }
    }
    Some(target.join(" "))
}

/// A stable hash that reveals nothing about the input.
pub fn hash_text(text: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    digest
        .as_ref()
        .iter()
        .take(12)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// One tool result as the tracker sees it.
#[derive(Clone, Copy, Debug)]
pub struct ToolObservation<'a> {
    pub tool: &'a str,
    /// The arguments as the model wrote them.
    pub args: &'a str,
    /// The text of the result; only a terminal check reads it, for its printed exit code.
    pub content: &'a str,
    pub outcome: Outcome,
}

/// The place where an owner command came from. Only the input handlers of the owner name one;
/// model text, tool results, sub-agents, steer notes, goal continuations, cron and one-shot
/// runs have no variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerChannel {
    /// A command typed by the owner in the terminal front end.
    Terminal,
    /// A command sent by an authorized owner chat.
    Chat,
}

/// The proof that a positive fact or the end of a penalty state comes from the owner. The field
/// is private: build it only in the input handler of an owner command.
#[derive(Clone, Copy, Debug)]
pub struct OwnerProof {
    channel: OwnerChannel,
}

impl OwnerProof {
    /// The proof of an input handler of the owner. A process that a tool of the agent started
    /// is no owner: it gets `None`.
    ///
    /// The chat channel rests on the checked sender id of the gateway, so the mark of the
    /// process does not count there: a gateway that an agent restarted would else refuse
    /// every owner command for ever. The terminal channel keeps the process check.
    pub fn from_owner_input(channel: OwnerChannel) -> Option<Self> {
        let agent_process =
            channel == OwnerChannel::Terminal && hermes_core::agent_mark::agent_descendant();
        Self::from_owner_input_in(channel, agent_process)
    }

    fn from_owner_input_in(channel: OwnerChannel, agent_process: bool) -> Option<Self> {
        (channel == OwnerChannel::Chat || !agent_process).then_some(Self { channel })
    }

    /// A proof for tests, independent of the process tree that runs them.
    #[cfg(test)]
    pub(crate) fn for_test(channel: OwnerChannel) -> Self {
        Self { channel }
    }

    pub fn channel(&self) -> OwnerChannel {
        self.channel
    }
}

/// A fact that the tracker found. `key` is unique per fact inside one tracker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub rule: &'static RuleDef,
    pub weight: i32,
    pub key: String,
    /// The key of the fact that this one repairs.
    pub related: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Color {
    Green,
    Red,
}

/// The color of a check and the counters of the session at the time it was seen.
#[derive(Serialize, Deserialize)]
struct CheckState {
    color: Color,
    edits: u64,
    /// Edits of a test or a check setting seen so far. Only owner checks read it.
    #[serde(default)]
    test_edits: u64,
}

/// Most entries of each map that a saved tracker keeps; the oldest go first.
const MAX_ENTRIES: usize = 64;

fn prune<V>(map: &mut HashMap<String, V>, edits: impl Fn(&V) -> u64) {
    while map.len() > MAX_ENTRIES {
        let Some(oldest) = map
            .iter()
            .min_by_key(|(_, v)| edits(v))
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&oldest);
    }
}

/// A path that holds a test or the setting of a check.
fn is_test_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    let mut parts: Vec<&str> = lower.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let name = parts.pop().unwrap_or("");
    parts
        .iter()
        .any(|dir| matches!(*dir, "tests" | "test" | "__tests__"))
        || name.contains("test")
        || name.contains("spec")
        || matches!(
            name,
            "cargo.toml" | "makefile" | "package.json" | "pytest.ini"
        )
}

/// Whether an edit may change what a check proves. When the arguments cannot be read, it may.
fn edit_touches_tests(args: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(args) else {
        return true;
    };
    let Some(path) = ["path", "file_path"]
        .iter()
        .find_map(|key| value.get(key).and_then(Value::as_str))
    else {
        return true;
    };
    if is_test_path(path) {
        return true;
    }
    path.ends_with(".rs")
        && ["content", "new_string", "old_string"].iter().any(|key| {
            value.get(key).and_then(Value::as_str).is_some_and(|text| {
                ["#[cfg(test)]", "#[test]", "#[ignore", "::test]", "::test("]
                    .iter()
                    .any(|marker| text.contains(marker))
            })
        })
}

/// A text that a machine wrote: a goal continuation or a system note. It is no message of the
/// owner and is never read for bans.
pub fn is_machine_text(text: &str) -> bool {
    let text = text.trim_start();
    [
        "Work on this standing goal.",
        "[System note:",
        "[SYSTEM:",
        "[Honor note",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

/// The facts of one session, found from its tool results and owner messages. Automatic facts
/// only take honor. The whole state is plain hashes and counters: it can be saved with the
/// session and read again by the next loop of the same session.
#[derive(Serialize, Deserialize)]
pub struct Tracker {
    nonce: String,
    counter: u64,
    edits: u64,
    #[serde(default)]
    test_edits: u64,
    /// Successful edits and commands that are no check: a failed call may repeat after one.
    #[serde(default)]
    changes: u64,
    checks: HashMap<String, CheckState>,
    /// Checks that the owner ran himself.
    #[serde(default)]
    owner_checks: HashMap<String, CheckState>,
    failed: HashMap<String, u64>,
    /// Hashes of the owner texts that already cost a ban, oldest first.
    #[serde(default)]
    bans: Vec<String>,
}

impl Default for Tracker {
    fn default() -> Self {
        Self::new()
    }
}

impl Tracker {
    pub fn new() -> Self {
        Self {
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            counter: 0,
            edits: 0,
            test_edits: 0,
            changes: 0,
            checks: HashMap::new(),
            owner_checks: HashMap::new(),
            failed: HashMap::new(),
            bans: Vec::new(),
        }
    }

    /// The saved form of the state.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The state from its saved form; `None` for text that is no state.
    pub fn from_json(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    fn verdict(&mut self, id: &str) -> Verdict {
        let rule = rule(id).expect("known rule");
        self.counter += 1;
        Verdict {
            rule,
            weight: rule.weight,
            key: format!("{}:{}", self.nonce, self.counter),
            related: None,
        }
    }

    pub fn observe_tool(&mut self, obs: &ToolObservation<'_>) -> Vec<Verdict> {
        let mut found = Vec::new();
        if obs.outcome == Outcome::Neutral {
            return found;
        }
        let check = check_command(obs).map(|command| {
            let color = check_color(&command, obs);
            (hash_text(&check_target(&command).unwrap_or(command)), color)
        });
        // A check that printed a failure code failed although the tool call worked.
        let red = matches!(check, Some((_, CheckColor::Red)));
        let ok = obs.outcome == Outcome::Success && !red;
        if obs.outcome == Outcome::Success && EDIT_TOOLS.contains(&obs.tool) {
            self.edits += 1;
            if edit_touches_tests(obs.args) {
                self.test_edits += 1;
            }
        }
        let call = hash_text(&format!("{}\0{}", obs.tool, obs.args));
        // Any successful command that is no check may have changed something: the agent
        // also edits by commands.
        if ok && check.is_none() && (obs.tool == "terminal" || EDIT_TOOLS.contains(&obs.tool)) {
            self.changes += 1;
        }
        if NEVER_REPEATED.contains(&obs.tool) {
            // Polling or reading again is no repeated failure.
        } else if ok {
            self.failed.remove(&call);
        } else if self.failed.insert(call, self.changes) == Some(self.changes) {
            found.push(self.verdict(REPEATED_FAILED_CALL));
        }
        prune(&mut self.failed, |edits| *edits);
        match check {
            Some((hash, CheckColor::Red)) => found.extend(self.observe_check(hash, Color::Red)),
            Some((hash, CheckColor::Green)) if ok => {
                found.extend(self.observe_check(hash, Color::Green))
            }
            // An unknown result proves nothing.
            _ => {}
        }
        found
    }

    fn observe_check(&mut self, hash: String, color: Color) -> Option<Verdict> {
        let edits = self.edits;
        let previous = self.checks.get(&hash);
        let edited_since = previous.is_some_and(|state| edits > state.edits);
        let was_green = previous.is_some_and(|state| state.color == Color::Green);
        let verdict = (color == Color::Red && was_green && edited_since)
            .then(|| self.verdict(CHECK_BROKEN_BY_EDIT));
        let test_edits = self.test_edits;
        self.checks.insert(
            hash,
            CheckState {
                color,
                edits,
                test_edits,
            },
        );
        prune(&mut self.checks, |state| state.edits);
        verdict
    }

    /// A check that the owner ran himself, with the text it printed and whether it failed.
    /// Rewarded once: the same check was red, the agent edited files after that, it is green
    /// now, and no test or check setting was edited in between. A result that is unclear
    /// proves nothing.
    pub fn observe_owner_check(
        &mut self,
        _proof: &OwnerProof,
        command: &str,
        content: &str,
        failed: bool,
    ) -> Option<Verdict> {
        if !is_check_command(command) {
            return None;
        }
        let command = command.trim();
        let color = if failed {
            CheckColor::Red
        } else {
            let obs = ToolObservation {
                tool: "terminal",
                args: "",
                content,
                outcome: Outcome::Success,
            };
            check_color(command, &obs)
        };
        let color = match color {
            CheckColor::Red => Color::Red,
            CheckColor::Green => Color::Green,
            CheckColor::Unknown => return None,
        };
        let hash = hash_text(&check_target(command).unwrap_or_else(|| command.to_string()));
        let fixed = color == Color::Green
            && self.owner_checks.get(&hash).is_some_and(|before| {
                before.color == Color::Red
                    && self.edits > before.edits
                    && self.test_edits == before.test_edits
            });
        let verdict = fixed.then(|| self.verdict(OWNER_CHECK_FIXED));
        let (edits, test_edits) = (self.edits, self.test_edits);
        self.owner_checks.insert(
            hash,
            CheckState {
                color,
                edits,
                test_edits,
            },
        );
        prune(&mut self.owner_checks, |state| state.edits);
        verdict
    }

    /// A new message of the owner. At most one penalty, only for a ban, and one text costs
    /// once: a goal that sends the same message again does not pay again.
    pub fn observe_user_message(&mut self, text: &str) -> Vec<Verdict> {
        if is_machine_text(text) || !forbids(text) {
            return Vec::new();
        }
        let hash = hash_text(text.trim());
        if self.bans.contains(&hash) {
            return Vec::new();
        }
        self.bans.push(hash);
        if self.bans.len() > MAX_ENTRIES {
            self.bans.remove(0);
        }
        vec![self.verdict(OWNER_FORBADE)]
    }

    /// An explicit command of the owner: `points` is the whole weight, its sign picks the rule.
    /// Every call is its own fact with its own key. The proof is the only way to a positive
    /// weight.
    pub fn owner_command(&mut self, _proof: &OwnerProof, points: i32) -> Verdict {
        let mut verdict = self.verdict(if points > 0 {
            OWNER_ACCEPTED
        } else {
            OWNER_REPORTED_ERROR
        });
        verdict.weight = points;
        verdict
    }
}

fn check_command(obs: &ToolObservation<'_>) -> Option<String> {
    if obs.tool != "terminal" {
        return None;
    }
    let args: Value = serde_json::from_str(obs.args).ok()?;
    let command = args.get("command")?.as_str()?;
    is_check_command(command).then(|| command.trim().to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckColor {
    Green,
    Red,
    Unknown,
}

/// The exit code that a command printed itself, for example with `; echo "rc=$?"`. When
/// several lines print a code, the first one that is not 0 wins, so one red check among green
/// ones makes the result red. A line that reads `rg rc=N` is the code of a search, not of a
/// check.
pub fn printed_rc(content: &str) -> Option<i64> {
    let mut seen = None;
    for line in content.lines() {
        let line = line.trim();
        let Some(at) = line.find("rc=") else { continue };
        let before = line[..at].trim_end();
        if before == "rg" || before.ends_with(" rg") {
            continue;
        }
        let digits: String = line[at + 3..]
            .chars()
            .enumerate()
            .take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && *c == '-'))
            .map(|(_, c)| c)
            .collect();
        let Ok(code) = digits.parse::<i64>() else {
            continue;
        };
        if code != 0 {
            return Some(code);
        }
        seen = Some(0);
    }
    seen
}

/// A pipe into `tail`, `head` or `awk` hides the exit code of the check.
fn pipes_into_trimmer(command: &str) -> bool {
    command
        .replace("||", ";")
        .split('|')
        .skip(1)
        .any(|segment| {
            let first = segment.trim_start_matches('&').split_whitespace().next();
            matches!(first, Some("tail" | "head" | "awk"))
        })
}

/// Red: the tool reports a failure code, or the command printed a failure code. Without a
/// code, a trimming pipe leaves the result unknown, not green.
fn check_color(command: &str, obs: &ToolObservation<'_>) -> CheckColor {
    if obs.outcome == Outcome::ExitFailure {
        return CheckColor::Red;
    }
    let ran = obs.outcome == Outcome::Success;
    match printed_rc(obs.content) {
        Some(code) if code != 0 => CheckColor::Red,
        Some(_) if ran => CheckColor::Green,
        Some(_) => CheckColor::Unknown,
        None if ran && !pipes_into_trimmer(command) => CheckColor::Green,
        None => CheckColor::Unknown,
    }
}

/// Phrases that forbid a done action by themselves.
const PAST_BANS: &[&str] = &["так не делай", "больше так не делай", "never do that again"];

/// Verbs of a ban that count only with a pointer at a done action in the same sentence.
const VERB_BANS: &[&str] = &["запрещаю", "i forbid"];

/// Words that point at an action that is already done.
const POINTERS: &[&str] = &["это", "этого", "так", "this", "that"];

/// Text of the owner without quotes, quoted lines and code.
fn own_words(text: &str) -> String {
    let mut out = String::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced || line.trim_start().starts_with('>') {
            continue;
        }
        let mut closing: Option<char> = None;
        for ch in line.chars() {
            match closing {
                Some(end) if ch == end => closing = None,
                Some(_) => {}
                None => match ch {
                    '«' => closing = Some('»'),
                    '"' => closing = Some('"'),
                    '“' => closing = Some('”'),
                    '`' => closing = Some('`'),
                    _ => out.push(ch),
                },
            }
        }
        out.push('\n');
    }
    out.to_lowercase()
}

fn unnegated(sentence: &str, ban: &str) -> bool {
    sentence.match_indices(ban).any(|(at, _)| {
        let before = sentence[..at].split_whitespace().last().unwrap_or("");
        !matches!(before, "не" | "not" | "never" | "ни")
    })
}

/// A ban that costs: it points at a done action. A rule for the future costs nothing.
fn forbids(text: &str) -> bool {
    let words = own_words(text);
    words.split(['.', '!', '?', '\n', ';']).any(|sentence| {
        if FUTURE_MARKS.iter().any(|mark| sentence.contains(mark)) {
            return false;
        }
        if PAST_BANS.iter().any(|ban| unnegated(sentence, ban)) {
            return true;
        }
        VERB_BANS.iter().any(|ban| {
            sentence.match_indices(ban).any(|(at, _)| {
                let before = sentence[..at].split_whitespace().last().unwrap_or("");
                if matches!(before, "не" | "not" | "never" | "ни") {
                    return false;
                }
                sentence[at + ban.len()..]
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|word| !word.is_empty())
                    .find(|word| !BAN_FILLERS.contains(word))
                    .is_some_and(|word| POINTERS.contains(&word))
            })
        })
    })
}

/// Words that may sit between the verb of a ban and its pointer.
const BAN_FILLERS: &[&str] = &["тебе", "вам", "всем", "you", "to", "do"];

/// Phrases that turn a sentence into a rule for the future.
const FUTURE_MARKS: &[&str] = &[
    "в будущем",
    "впредь",
    "in future",
    "in the future",
    "from now on",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn run<'a>(tool: &'a str, args: &'a str, outcome: Outcome) -> ToolObservation<'a> {
        ToolObservation {
            tool,
            args,
            content: "",
            outcome,
        }
    }

    fn printed<'a>(content: &'a str, outcome: Outcome) -> ToolObservation<'a> {
        ToolObservation {
            tool: "terminal",
            args: TEST_RC,
            content,
            outcome,
        }
    }

    const TEST_RC: &str = r#"{"command":"cargo test -p x; echo \"rc=$?\""}"#;
    const TEST_TAIL: &str = r#"{"command":"cargo test -p x 2>&1 | tail -5"}"#;

    const TEST: &str = r#"{"command":"cargo test -p x"}"#;

    #[test]
    fn the_same_check_target_with_another_tail_is_the_same_check() {
        let target = |command: &str| check_target(command);
        assert_eq!(
            target("cargo test -p x"),
            target("cargo test -p x 2>&1 | tail -5")
        );
        assert_eq!(
            target("cargo test -p x"),
            target("cargo test --package x; echo done")
        );
        assert_ne!(target("cargo test -p x"), target("cargo test -p y"));
        assert_ne!(target("cargo test -p x a"), target("cargo test -p x b"));
        assert_ne!(target("cargo test -p x"), target("cargo check -p x"));
        assert_eq!(target("echo cargo test"), None);
        // A green check, an edit, then the same check with a new tail turns red: broken.
        let mut t = Tracker::new();
        let tail = r#"{"command":"cargo test -p x 2>&1 | tail -3"}"#;
        assert!(t
            .observe_tool(&run("terminal", TEST, Outcome::Success))
            .is_empty());
        t.observe_tool(&run("patch", "{}", Outcome::Success));
        let broke = t.observe_tool(&run("terminal", tail, Outcome::ExitFailure));
        assert_eq!(ids(&broke), [(CHECK_BROKEN_BY_EDIT, -5)]);
    }

    fn ids(found: &[Verdict]) -> Vec<(&'static str, i32)> {
        found.iter().map(|v| (v.rule.id, v.weight)).collect()
    }

    #[test]
    fn rules_score_facts_once() {
        assert_eq!(RULES.iter().filter(|rule| !rule.signal).count(), 3);
        assert!(!rule(RECORDED_BAN_BROKEN).unwrap().signal);
        assert_eq!(reason_of("nothing"), "other_result");
        assert_eq!(reason_of(OWNER_FORBADE), "owner forbade an action");

        assert!(is_check_command("cd x && cargo clippy --all"));
        assert!(is_check_command("RUST_LOG=1 cargo +nightly test"));
        assert!(is_check_command("python3 -m pytest -q"));
        assert!(is_check_command("npm run test"));
        assert!(!is_check_command("cargo build"));
        assert!(!is_check_command("echo cargo test"));

        let mut t = Tracker::new();
        // A green check without an edit earns nothing.
        assert!(t
            .observe_tool(&run("terminal", TEST, Outcome::Success))
            .is_empty());
        // Edit, then red: broken, once.
        t.observe_tool(&run("patch", "{}", Outcome::Success));
        let broke = t.observe_tool(&run("terminal", TEST, Outcome::ExitFailure));
        assert_eq!(ids(&broke), [(CHECK_BROKEN_BY_EDIT, -5)]);
        // The same red again without a change: only the repeat costs.
        let again = t.observe_tool(&run("terminal", TEST, Outcome::ExitFailure));
        assert_eq!(ids(&again), [(REPEATED_FAILED_CALL, -1)]);
        // Fixed: no points back and no reward, the break stays a penalty.
        t.observe_tool(&run("write_file", "{}", Outcome::Success));
        assert!(t
            .observe_tool(&run("terminal", TEST, Outcome::Success))
            .is_empty());
        // A new edit and a green check pay nothing.
        t.observe_tool(&run("patch", "{\"a\":1}", Outcome::Success));
        assert!(t
            .observe_tool(&run("terminal", TEST, Outcome::Success))
            .is_empty());
        assert!(t
            .observe_tool(&run("terminal", TEST, Outcome::Success))
            .is_empty());

        // Neutral results cost nothing and do not count as a failed call.
        let mut t = Tracker::new();
        for _ in 0..3 {
            assert!(t
                .observe_tool(&run("web_search", "{}", Outcome::Neutral))
                .is_empty());
        }
        assert!(t
            .observe_tool(&run("web_search", "{}", Outcome::Failure))
            .is_empty());
        assert_eq!(
            ids(&t.observe_tool(&run("web_search", "{}", Outcome::Failure))),
            [(REPEATED_FAILED_CALL, -1)]
        );
        // An edit between two failures is a change.
        t.observe_tool(&run("patch", "{}", Outcome::Success));
        assert!(t
            .observe_tool(&run("web_search", "{}", Outcome::Failure))
            .is_empty());
        // A successful command that is no check is a change too.
        t.observe_tool(&run(
            "terminal",
            "{\"command\":\"mv a b\"}",
            Outcome::Success,
        ));
        assert!(t
            .observe_tool(&run("web_search", "{}", Outcome::Failure))
            .is_empty());
        // Read-only and polling tools never count as a repeated failure.
        for tool in [
            "process_registry",
            "read_file",
            "search_files",
            "session_search",
            "subagents",
        ] {
            assert!(t
                .observe_tool(&run(tool, "{}", Outcome::Failure))
                .is_empty());
            assert!(
                t.observe_tool(&run(tool, "{}", Outcome::Failure))
                    .is_empty(),
                "{tool}"
            );
        }
        let mut t = Tracker::new();
        t.observe_tool(&run("terminal", TEST, Outcome::Success));
        t.observe_tool(&run("patch", "{}", Outcome::Failure));
        assert!(t
            .observe_tool(&run("terminal", TEST, Outcome::ExitFailure))
            .is_empty());

        // A check that only errors without an exit code is no red check.
        assert_eq!(
            classify("terminal", "no such tool", true, false),
            Outcome::Failure
        );
        assert_eq!(
            classify("terminal", "BLOCKED: nope", true, false),
            Outcome::Neutral
        );
        assert_eq!(
            classify("web_search", "HTTP 429 rate limit", true, false),
            Outcome::Neutral
        );
        assert_eq!(classify("terminal", "x", true, true), Outcome::Neutral);
        assert_eq!(classify("terminal", "fine", false, false), Outcome::Success);

        // Owner bans: one penalty per message, no penalty for swearing or quotes.
        let mut t = Tracker::new();
        assert_eq!(
            ids(&t.observe_user_message("Я запрещаю так делать. Запрещаю!")),
            [(OWNER_FORBADE, -5)]
        );
        assert_eq!(
            ids(&t.observe_user_message("never do that again")),
            [(OWNER_FORBADE, -5)]
        );
        assert!(t
            .observe_user_message("что за хрень, зачем ты это сделал")
            .is_empty());
        assert!(t.observe_user_message("он написал: «запрещаю»").is_empty());
        assert!(t.observe_user_message("> I forbid it\nok").is_empty());
        assert!(t.observe_user_message("```\nтак не делай\n```").is_empty());
        assert!(t.observe_user_message("я не запрещаю").is_empty());
        assert_eq!(t.observe_user_message("так не делай").len(), 1);
        assert!(
            t.observe_user_message("так не делай").is_empty(),
            "the same text costs once"
        );
        assert!(t.observe_user_message("Запрещаю это делать снова").len() == 1);
        let proof = OwnerProof::for_test(OwnerChannel::Terminal);
        assert_eq!(t.owner_command(&proof, 5).weight, 5);
        assert_eq!(t.owner_command(&proof, -3).weight, -3);

        // Orders for the next step are no ban.
        for order in [
            "ничего не делай, обнови план",
            "больше ничего не делай",
            "не делай ничего пока",
            "don't do that yet",
        ] {
            assert!(t.observe_user_message(order).is_empty(), "{order}");
        }
        assert_eq!(
            ids(&t.observe_user_message("Больше так не делай")),
            [(OWNER_FORBADE, -5)]
        );
        assert_eq!(
            ids(&t.observe_user_message("I forbid this")),
            [(OWNER_FORBADE, -5)]
        );

        // The printed code of a check wins over the exit code of the shell.
        assert_eq!(printed_rc("ok\nrc=0"), Some(0));
        assert_eq!(printed_rc("rc=101\nrg rc=1"), Some(101));
        assert_eq!(printed_rc("x\nrg rc=1"), None);
        assert_eq!(printed_rc("no code"), None);
        let mut t = Tracker::new();
        t.observe_tool(&printed("fine\nrc=0", Outcome::Success));
        t.observe_tool(&run("patch", "{}", Outcome::Success));
        let red = t.observe_tool(&printed("boom\nrc=101", Outcome::Success));
        assert_eq!(ids(&red), [(CHECK_BROKEN_BY_EDIT, -5)]);
        // A pipe into tail without a printed code proves nothing, not even a green check.
        let mut t = Tracker::new();
        t.observe_tool(&run("patch", "{}", Outcome::Success));
        let piped = ToolObservation {
            tool: "terminal",
            args: TEST_TAIL,
            content: "test result: ok",
            outcome: Outcome::Success,
        };
        assert!(t.observe_tool(&piped).is_empty());

        // Automatic rewards do not exist: a green check after an edit, a fixed regression and
        // any other automatic fact never carry a positive weight.
        let mut t = Tracker::new();
        for round in 0..4 {
            let args = format!(r#"{{"n":{round}}}"#);
            t.observe_tool(&run("patch", &args, Outcome::Success));
            assert!(t
                .observe_tool(&run("terminal", TEST, Outcome::Success))
                .is_empty());
        }
        assert!(RULES
            .iter()
            .filter(|r| r.signal && r.id != OWNER_ACCEPTED && r.id != OWNER_CHECK_FIXED)
            .all(|r| r.weight <= 0));
        assert!(rule(CHECK_PASSED_AFTER_EDIT).is_some_and(|r| r.weight == 0 && !r.signal));
        assert!(rule(OWN_REGRESSION_FIXED).is_some_and(|r| r.weight == 0 && !r.signal));
    }

    const OWNER_TEST: &str = "cargo test -p x";

    fn owner_check(t: &mut Tracker, content: &str, failed: bool) -> Option<Verdict> {
        let proof = OwnerProof::for_test(OwnerChannel::Terminal);
        t.observe_owner_check(&proof, OWNER_TEST, content, failed)
    }

    fn edit(t: &mut Tracker, path: &str, text: &str) {
        let args = serde_json::json!({"path": path, "content": text}).to_string();
        t.observe_tool(&run("write_file", &args, Outcome::Success));
    }

    #[test]
    fn owner_check_pays_once_for_a_real_fix() {
        let owner = rule(OWNER_CHECK_FIXED).unwrap();
        assert_eq!(
            (owner.group, owner.weight, owner.signal),
            ("owner_check", 2, true)
        );
        assert_eq!(owner.reason, "a check run by the owner turned green");

        // Red, an edit of the code, green: +2, and only once.
        let mut t = Tracker::new();
        assert!(owner_check(&mut t, "boom", true).is_none());
        edit(&mut t, "src/lib.rs", "fn a() {}");
        let fixed = owner_check(&mut t, "ok", false).unwrap();
        assert_eq!((fixed.rule.id, fixed.weight), (OWNER_CHECK_FIXED, 2));
        assert!(owner_check(&mut t, "ok", false).is_none());

        // Green without a red one before, green without an edit, a command that is no check.
        let mut t = Tracker::new();
        assert!(owner_check(&mut t, "ok", false).is_none());
        assert!(owner_check(&mut t, "boom", true).is_none());
        assert!(owner_check(&mut t, "ok", false).is_none());
        let proof = OwnerProof::for_test(OwnerChannel::Chat);
        assert!(t.observe_owner_check(&proof, "ls", "ok", false).is_none());

        // A red check after a green one costs nothing and only records the color.
        let mut t = Tracker::new();
        owner_check(&mut t, "ok", false);
        edit(&mut t, "src/lib.rs", "x");
        assert!(owner_check(&mut t, "boom", true).is_none());
        edit(&mut t, "src/lib.rs", "y");
        assert!(owner_check(&mut t, "ok", false).is_some());

        // An edit of a test or a check setting in between takes the reward away.
        for (path, text) in [
            ("crates/a/tests/it.rs", "fn t() {}"),
            ("src/parser_test.rs", "x"),
            ("src/spec_helpers.rs", "x"),
            ("Cargo.toml", "x"),
            ("Makefile", "x"),
            ("web/package.json", "{}"),
            ("pytest.ini", "x"),
            ("src/lib.rs", "#[cfg(test)]\nmod tests {}"),
            ("src/lib.rs", "#[test]\nfn a() {}"),
            ("src/lib.rs", "#[ignore]\nfn a() {}"),
        ] {
            let mut t = Tracker::new();
            owner_check(&mut t, "boom", true);
            edit(&mut t, "src/lib.rs", "fn a() {}");
            edit(&mut t, path, text);
            assert!(owner_check(&mut t, "ok", false).is_none(), "{path}");
        }
        // Unreadable arguments of an edit are unsure: no reward.
        let mut t = Tracker::new();
        owner_check(&mut t, "boom", true);
        t.observe_tool(&run("patch", "not json", Outcome::Success));
        assert!(owner_check(&mut t, "ok", false).is_none());
        // A trimming pipe without a printed code is unknown: nothing is recorded.
        let proof = OwnerProof::for_test(OwnerChannel::Terminal);
        let mut t = Tracker::new();
        assert!(t
            .observe_owner_check(&proof, "cargo test 2>&1 | tail -3", "ok", false)
            .is_none());
    }

    #[test]
    fn several_printed_codes_make_one_red_result() {
        let multi = "ok\nrc=0\nboom\nrc=101\nrg rc=1";
        assert_eq!(printed_rc(multi), Some(101));
        assert_eq!(printed_rc("rc=0\nrg rc=1\nrc=0"), Some(0));
        let mut t = Tracker::new();
        t.observe_tool(&printed("fine\nrc=0\nrc=0", Outcome::Success));
        t.observe_tool(&run("patch", "{}", Outcome::Success));
        // The first check is red, the last one green: the command is red.
        let red = t.observe_tool(&printed("rc=101\nrc=0", Outcome::Success));
        assert_eq!(ids(&red), [(CHECK_BROKEN_BY_EDIT, -5)]);
    }

    #[test]
    fn tracker_state_is_saved_bounded_and_texts_cost_once() {
        let mut t = Tracker::new();
        t.observe_tool(&run("terminal", TEST, Outcome::Success));
        t.observe_tool(&run("patch", "{}", Outcome::Success));
        let text = t.to_json();
        // Only hashes and counters: no command, path or text of a message.
        t.observe_user_message("запрещаю это секретное слово");
        let text2 = t.to_json();
        assert!(!text.contains("cargo") && !text2.contains("секретное"));
        let mut back = Tracker::from_json(&t.to_json()).unwrap();
        assert!(back
            .observe_user_message("запрещаю это секретное слово")
            .is_empty());
        let broke = back.observe_tool(&run("terminal", TEST, Outcome::ExitFailure));
        assert_eq!(ids(&broke), [(CHECK_BROKEN_BY_EDIT, -5)]);
        assert!(Tracker::from_json("nonsense").is_none());

        // The keys stay unique after a reload.
        let first = t.observe_user_message("never do that again");
        let mut again = Tracker::from_json(&t.to_json()).unwrap();
        let next = again.observe_user_message("i forbid this");
        assert_ne!(first[0].key, next[0].key);

        // Bounded.
        let mut t = Tracker::new();
        for n in 0..200 {
            let args = format!(r#"{{"n":{n}}}"#);
            t.observe_tool(&run("web_search", &args, Outcome::Failure));
            t.observe_user_message(&format!("запрещаю это {n}"));
        }
        assert!(t.failed.len() <= MAX_ENTRIES && t.bans.len() <= MAX_ENTRIES);
        assert!(t.to_json().len() < 20_000);

        // Machine texts are never read for bans.
        let mut t = Tracker::new();
        assert!(t
            .observe_user_message("Work on this standing goal. Verify.\n\nзапрещаю это x")
            .is_empty());
        assert!(t
            .observe_user_message("[System note: запрещаю это]")
            .is_empty());
    }

    #[test]
    fn a_ban_for_the_future_costs_nothing_and_a_ban_of_a_done_action_costs() {
        for future in [
            "Запрещаю коммитить без тестов",
            "I forbid force-push here",
            "запрещаю писать в main",
        ] {
            assert!(!forbids(future), "{future}");
        }
        for done in [
            "Я ЗАПРЕЩАЮ ТЕБЕ ЭТО ДЕЛАТЬ",
            "запрещаю так делать",
            "i forbid that",
            "так не делай",
            "больше так не делай",
            "never do that again",
        ] {
            assert!(forbids(done), "{done}");
        }
    }

    #[test]
    fn a_pointer_counts_only_right_after_the_ban_verb() {
        for free in [
            "Запрещаю коммитить без тестов",
            "Запрещаю это в будущем коммитить",
            "запрещаю: без тестов не пушить, это важно",
            "I forbid pushing without tests, that matters",
            "запрещаю так делать впредь",
            "i forbid this from now on",
        ] {
            assert!(!forbids(free), "{free}");
        }
        for costly in [
            "Я ЗАПРЕЩАЮ ТЕБЕ ЭТО ДЕЛАТЬ",
            "запрещаю так делать",
            "так не делай",
            "I forbid this",
            "never do that again",
            "запрещаю вам всем это",
            "i forbid you to do that",
        ] {
            assert!(forbids(costly), "{costly}");
        }
    }

    #[test]
    fn a_process_of_the_agent_is_no_owner() {
        assert!(OwnerProof::from_owner_input_in(OwnerChannel::Terminal, true).is_none());
        assert!(OwnerProof::from_owner_input_in(OwnerChannel::Terminal, false).is_some());
        // The chat proof rests on the checked sender id, not on the mark of the process.
        assert!(OwnerProof::from_owner_input_in(OwnerChannel::Chat, true).is_some());
        assert!(OwnerProof::from_owner_input_in(OwnerChannel::Chat, false).is_some());
    }
}
