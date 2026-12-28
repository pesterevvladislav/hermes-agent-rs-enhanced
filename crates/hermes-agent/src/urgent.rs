//! The watch of the 5-hour subscription window.
//!
//! The program reads how much of the window is left from each model response. At `warn_at` %
//! it starts no new sub-agent and tells the master once. At `stop_at` % it stops the work: the
//! agent loop stops the sub-agents, [`append_section`] writes the state into the plan file
//! without the model, and the chat enters the mode [`MODE`]. Only the plan file stays writable.
//! The master ends the mode with the tool [`TOOL`], and the front end then shows the plan path.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hermes_core::SubscriptionWindow;

use crate::agent_loop::{OpenTools, ToolBlock};

/// The name of the mode and of the tool that ends it.
pub const MODE: &str = "urgent_finalization";
pub const TOOL: &str = "urgent_finalization";
pub const DEFAULT_STOP_AT: u32 = 6;
pub const DEFAULT_WARN_AT: u32 = 10;

/// Whether the left share, rounded to the whole percent that the text shows, is at or below
/// `limit`. A `limit` of 0 is off.
fn at_or_below(left: f64, limit: u32) -> bool {
    limit > 0 && left.round() <= f64::from(limit)
}
/// The fallback asks the account for its limits at most this often.
pub const PROBE_EVERY: Duration = Duration::from_secs(60);
/// The longest window that counts: 5 hours and 5 minutes of slack.
const MAX_WINDOW_SECS: i64 = 5 * 3600 + 5 * 60;

/// The tools that the mode leaves open. `write_file` and `patch` only for the plan file.
const OPEN_TOOLS: &[&str] = &[
    "subagents",
    "read_file",
    "todo",
    "write_file",
    "patch",
    TOOL,
];

/// What the loop does next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    /// The first step: no new sub-agent, one note to the master.
    Warn { left: f64 },
    /// The stop.
    Stop { left: f64, reset_at: i64 },
}

/// What a front end shows after a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    /// The master called the tool: the notes are written.
    Finished(PathBuf),
    /// The turn ended without the call.
    Unfinished(PathBuf),
    /// The window is over: the work can go on.
    Reset,
}

/// Two readings of one window: the reset times of one window differ by some seconds.
fn same_window(a: i64, b: i64) -> bool {
    (a - b).abs() < 60
}

/// A fingerprint of the plan file right after the program wrote its section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    len: u64,
    hash: u64,
}

fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let bytes = std::fs::read(path).ok()?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    Some(Fingerprint {
        len: bytes.len() as u64,
        hash: hasher.finish(),
    })
}

struct Stopped {
    plan_file: PathBuf,
    reset_at: i64,
    after_section: Option<Fingerprint>,
    finished: bool,
    /// The turn end already left the report of an unfinished stop: one report per stop.
    reported: bool,
}

/// A file that the chat changed, and whether it was a plan file when it was changed.
struct Write {
    path: PathBuf,
    plan: bool,
}

#[derive(Default)]
struct Inner {
    window: Option<SubscriptionWindow>,
    warned_for: Option<i64>,
    stopped_for: Option<i64>,
    last_probe: Option<Instant>,
    /// Files that this chat changed with `write_file` or `patch`, the last one last.
    writes: Vec<Write>,
    stopped: Option<Stopped>,
    pending: Option<Report>,
    /// The stored login of the master: a sub-agent of the same account may read the window.
    master_account: Option<(PathBuf, String)>,
}

/// The state of the watch of one chat.
pub struct UrgentGuard {
    stop_at: u32,
    warn_at: u32,
    inner: Mutex<Inner>,
}

impl Default for UrgentGuard {
    fn default() -> Self {
        Self::new(DEFAULT_STOP_AT, DEFAULT_WARN_AT)
    }
}

impl UrgentGuard {
    /// `0` turns a step off.
    pub fn new(stop_at: u32, warn_at: u32) -> Self {
        Self {
            stop_at,
            warn_at,
            inner: Mutex::new(Inner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take a reading. A window that is over (its reset time has passed) does not count, and a
    /// window that ends later than the longest window does not count either: the mode would not
    /// end before a restart.
    ///
    /// The use of one window only grows. A reading of the same window (the reset times differ by
    /// less than a minute) never raises the stored share: the older number of one request must
    /// not replace the newer number of another. The reset time of the first reading stays: the
    /// steps compare it exactly, and a shift of some seconds is not a new window.
    pub fn observe(&self, mut window: SubscriptionWindow, now: i64) {
        if window.reset_at > now && window.reset_at <= now + MAX_WINDOW_SECS {
            let mut inner = self.lock();
            if let Some(old) = inner
                .window
                .filter(|old| old.reset_at > now && same_window(old.reset_at, window.reset_at))
            {
                window.left_percent = window.left_percent.min(old.left_percent);
                window.reset_at = old.reset_at;
            }
            inner.window = Some(window);
        }
    }

    /// The master tells which stored login it uses. `None`: no sub-agent reads the window.
    pub fn set_master_account(&self, account: Option<(PathBuf, String)>) {
        self.lock().master_account = account;
    }

    /// Whether `account` is the login of the master.
    pub fn is_master_account(&self, account: &(PathBuf, String)) -> bool {
        self.lock().master_account.as_ref() == Some(account)
    }

    /// The left share when it is at the stop level now. It changes no state: the step of the
    /// master still comes.
    pub fn stop_due(&self, now: i64) -> Option<f64> {
        let w = self.lock().window.filter(|w| w.reset_at > now)?;
        at_or_below(w.left_percent, self.stop_at).then_some(w.left_percent)
    }

    /// The window that counts now.
    pub fn current(&self, now: i64) -> Option<SubscriptionWindow> {
        self.lock().window.filter(|w| w.reset_at > now)
    }

    /// Whether the fallback may ask the account now; it marks the ask.
    pub fn probe_due(&self, now: Instant) -> bool {
        let mut inner = self.lock();
        if inner
            .last_probe
            .is_some_and(|at| now.duration_since(at) < PROBE_EVERY)
        {
            return false;
        }
        inner.last_probe = Some(now);
        true
    }

    /// The reason that no new sub-agent starts, while the first step holds.
    pub fn spawn_refusal(&self, now: i64) -> Option<String> {
        let w = self.current(now)?;
        at_or_below(w.left_percent, self.warn_at).then(|| {
            format!(
                "No new sub-agent starts: {:.0} % of the 5-hour window is left. Finish the current \
                 step yourself.",
                w.left_percent
            )
        })
    }

    /// The step to take now. Each step comes once per window.
    pub fn step(&self, now: i64) -> Option<Step> {
        let mut inner = self.lock();
        if inner.stopped.is_some() {
            return None;
        }
        let w = inner.window.filter(|w| w.reset_at > now)?;
        if at_or_below(w.left_percent, self.stop_at)
            && !inner
                .stopped_for
                .is_some_and(|seen| same_window(seen, w.reset_at))
        {
            inner.stopped_for = Some(w.reset_at);
            inner.warned_for = Some(w.reset_at);
            return Some(Step::Stop {
                left: w.left_percent,
                reset_at: w.reset_at,
            });
        }
        if at_or_below(w.left_percent, self.warn_at)
            && !inner
                .warned_for
                .is_some_and(|seen| same_window(seen, w.reset_at))
        {
            inner.warned_for = Some(w.reset_at);
            return Some(Step::Warn {
                left: w.left_percent,
            });
        }
        None
    }

    /// Remember a file that `write_file` or `patch` changed. `path` is already resolved. Whether
    /// it is a plan file is decided now, with the working folder of the process now.
    pub fn note_write(&self, path: PathBuf) {
        let project = std::env::current_dir()
            .ok()
            .and_then(|dir| dir.canonicalize().ok())
            .unwrap_or_default();
        self.note_write_in(path, &project);
    }

    /// Like [`UrgentGuard::note_write`] with the project folder given. Only a plan inside that
    /// folder is a plan file.
    pub fn note_write_in(&self, path: PathBuf, project: &Path) {
        let plan = is_plan_path(&path, project);
        let mut inner = self.lock();
        inner.writes.retain(|w| w.path != path);
        inner.writes.push(Write { path, plan });
    }

    /// Remember a file that a sub-agent changed. It is never a plan file. A file that is already
    /// recorded stays as it is: its plan mark and its place in the order do not change.
    pub fn note_child_write(&self, path: PathBuf) {
        let mut inner = self.lock();
        if inner.writes.iter().all(|w| w.path != path) {
            inner.writes.push(Write { path, plan: false });
        }
    }

    /// The files that this chat changed, the last one last.
    pub fn changed_files(&self) -> Vec<PathBuf> {
        self.lock().writes.iter().map(|w| w.path.clone()).collect()
    }

    /// The recorded files with their plan mark, the last one last. A restarted process
    /// takes them back with [`UrgentGuard::restore_writes`].
    pub fn writes(&self) -> Vec<(PathBuf, bool)> {
        self.lock()
            .writes
            .iter()
            .map(|w| (w.path.clone(), w.plan))
            .collect()
    }

    /// Put files of an earlier process before the recorded ones. A path that is recorded
    /// already keeps its place and its mark, and no path is recorded twice.
    pub fn restore_writes(&self, writes: Vec<(PathBuf, bool)>) {
        let mut inner = self.lock();
        let mut restored: Vec<Write> = Vec::new();
        for (path, plan) in writes {
            let known = inner.writes.iter().any(|w| w.path == path)
                || restored.iter().any(|w| w.path == path);
            if !known {
                restored.push(Write { path, plan });
            }
        }
        restored.append(&mut inner.writes);
        inner.writes = restored;
    }

    /// The plan file of this chat: the last file under `docs/tasks` or `docs/plans` that the
    /// chat changed, else `<home>/plans/<chat>.md`.
    pub fn plan_file(&self, home: &Path, chat: &str) -> PathBuf {
        self.lock()
            .writes
            .iter()
            .rev()
            .find(|w| w.plan)
            .map(|w| w.path.clone())
            .unwrap_or_else(|| fallback_plan_file(home, chat))
    }

    /// The chat enters the mode. `plan_file` already holds the section.
    pub fn enter(&self, plan_file: PathBuf, reset_at: i64) {
        let after_section = fingerprint(&plan_file);
        self.lock().stopped = Some(Stopped {
            plan_file,
            reset_at,
            after_section,
            finished: false,
            reported: false,
        });
    }

    /// The plan file while the chat is in the mode.
    pub fn stopped_plan(&self) -> Option<PathBuf> {
        self.lock().stopped.as_ref().map(|s| s.plan_file.clone())
    }

    pub fn is_stopped(&self) -> bool {
        self.lock().stopped.is_some()
    }

    /// A stop is active and `now` is before its reset time. A stop that is over but not yet
    /// ended by `end_if_reset` does not hold.
    pub fn holds(&self, now: i64) -> bool {
        self.lock()
            .stopped
            .as_ref()
            .is_some_and(|s| now < s.reset_at)
    }

    /// When the window of the stopped chat resets, `None` outside of the mode.
    pub fn stopped_until(&self) -> Option<i64> {
        self.lock().stopped.as_ref().map(|s| s.reset_at)
    }

    /// The block of the mode, `None` outside of it.
    pub fn block(&self) -> Option<ToolBlock> {
        let plan = self.stopped_plan()?;
        Some(ToolBlock {
            mode: MODE.to_string(),
            tools: Vec::new(),
            read_only_commands: false,
            only: Some(OpenTools {
                tools: OPEN_TOOLS.iter().map(|t| (*t).to_string()).collect(),
                writable_file: plan,
            }),
        })
    }

    /// The call of the tool. It succeeds only in the mode, with a changed plan file and without
    /// a running sub-agent. The error text names the reason.
    pub fn finalize(&self, running_children: usize) -> Result<String, String> {
        let mut inner = self.lock();
        let Some(stopped) = inner.stopped.as_mut() else {
            return Err(format!(
                "{TOOL} works only in the mode {MODE}, and this chat is not in it."
            ));
        };
        if running_children > 0 {
            return Err(format!(
                "{running_children} sub-agent(s) still run. Stop them with the `subagents` tool, \
                 then call {TOOL} again."
            ));
        }
        if fingerprint(&stopped.plan_file) == stopped.after_section {
            return Err(format!(
                "The plan file {} did not change after the stop. Write done / in work / open into \
                 it, then call {TOOL} again.",
                stopped.plan_file.display()
            ));
        }
        let plan = stopped.plan_file.clone();
        let first = !stopped.finished;
        stopped.finished = true;
        if first {
            inner.pending = Some(Report::Finished(plan.clone()));
        }
        Ok(format!(
            "The notes are saved in {}. The work is stopped until the window resets.",
            plan.display()
        ))
    }

    /// A turn ended. In the mode without the call the front end must still show the path, once
    /// per stop: the next turns of the same stop add no second report.
    pub fn end_turn(&self) {
        let mut inner = self.lock();
        let unfinished = inner
            .stopped
            .as_mut()
            .filter(|s| !s.finished && !s.reported)
            .map(|s| {
                s.reported = true;
                s.plan_file.clone()
            });
        if let Some(plan) = unfinished {
            inner.pending = Some(Report::Unfinished(plan));
        }
    }

    /// The window is over: the mode ends. Returns whether it did.
    pub fn end_if_reset(&self, now: i64) -> bool {
        let mut inner = self.lock();
        if inner.stopped.as_ref().is_some_and(|s| now >= s.reset_at) {
            inner.stopped = None;
            inner.window = None;
            inner.pending = Some(Report::Reset);
            return true;
        }
        false
    }

    /// What a front end shows next; each report comes once.
    pub fn take_report(&self) -> Option<Report> {
        self.lock().pending.take()
    }

    /// Hands a report that nobody has shown to this guard: the old guard of a chat that
    /// began again held it.
    pub fn leave_report(&self, report: Report) {
        self.lock().pending = Some(report);
    }

    /// The terminal starts another chat (`/new`, `/resume`): the mode and the steps of the old
    /// chat do not carry over. The window, the last probe and the account of the master stay:
    /// they belong to the account and to the terminal, not to the chat.
    pub fn start_chat(&self) {
        let mut inner = self.lock();
        inner.writes.clear();
        inner.stopped = None;
        inner.pending = None;
        inner.warned_for = None;
        inner.stopped_for = None;
    }
}

/// A `.md` file that lies directly in `docs/tasks` or `docs/plans` of `project`.
fn is_plan_path(path: &Path, project: &Path) -> bool {
    if path.extension().and_then(|e| e.to_str()) != Some("md") {
        return false;
    }
    let Some(dir) = path.parent() else {
        return false;
    };
    ["tasks", "plans"]
        .iter()
        .any(|name| dir == project.join("docs").join(name))
}

/// A window from the usage answer of the account, for the fallback probe.
pub fn window_from_limits(limits: &crate::account_usage::Limits) -> Option<SubscriptionWindow> {
    let session = limits.session.as_ref()?;
    let reset = session.reset?;
    Some(SubscriptionWindow {
        left_percent: session.remaining.clamp(0.0, 100.0),
        reset_at: reset.timestamp(),
    })
}

/// The fallback probe of a stored login: it asks the account for the limits of `provider`. A
/// provider without a subscription window gets no probe.
pub fn account_probe(home: PathBuf, provider: &str) -> Option<crate::agent_loop::WindowProbe> {
    if !matches!(provider, "anthropic" | "openai-codex") {
        return None;
    }
    let provider = provider.to_string();
    Some(std::sync::Arc::new(move || {
        let home = home.clone();
        let provider = provider.clone();
        Box::pin(async move {
            let payload = crate::account_usage::subscription_payload(&home, &provider)
                .await
                .ok()?;
            window_from_limits(&crate::account_usage::Limits::from_payload(
                &provider, &payload,
            ))
        })
    }))
}

/// The plan file of a chat that changed no plan file: `<home>/plans/<chat>.md`.
pub fn fallback_plan_file(home: &Path, chat: &str) -> PathBuf {
    home.join("plans").join(format!("{}.md", safe_name(chat)))
}

/// A chat id as a file name.
fn safe_name(chat: &str) -> String {
    let name: String = chat
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() {
        "chat".to_string()
    } else {
        name
    }
}

/// The path with symlinks resolved. A file that does not exist yet is resolved by its folder.
pub fn resolve(path: &Path) -> PathBuf {
    let path = &std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) if !dir.as_os_str().is_empty() => dir
            .canonicalize()
            .map(|real| real.join(name))
            .unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

impl ToolBlock {
    /// The refusal of a call with its arguments: the name check of [`ToolBlock::refusal`], then
    /// the file check of a mode that opens the write tools for one file.
    pub fn refusal_for_call(&self, tool: &str, args: &str) -> Option<String> {
        if let Some(text) = self.refusal(tool) {
            return Some(text);
        }
        let open = self.only.as_ref()?;
        if !matches!(tool, "write_file" | "patch") {
            return None;
        }
        let target = serde_json::from_str::<serde_json::Value>(args)
            .ok()
            .and_then(|v| v.get("path").and_then(|p| p.as_str().map(PathBuf::from)));
        let allowed = target.is_some_and(|t| resolve(&t) == resolve(&open.writable_file));
        (!allowed).then(|| {
            format!(
                "{tool} is not available in {} mode for this file: only the plan file {} may be \
                 changed",
                self.mode,
                open.writable_file.display()
            )
        })
    }
}

/// One sub-agent for the section.
#[derive(Debug, Clone)]
pub struct ChildLine {
    pub id: String,
    pub task: String,
    pub status: String,
}

/// One todo item for the section.
#[derive(Debug, Clone)]
pub struct TodoLine {
    pub status: String,
    pub text: String,
}

/// Everything that the section of the plan file tells.
pub struct SectionFacts<'a> {
    pub time: String,
    pub left: f64,
    pub reset: String,
    pub todos: &'a [TodoLine],
    pub children: &'a [ChildLine],
    pub changed: &'a [PathBuf],
    pub processes: &'a [String],
}

fn cut(text: &str, chars: usize) -> String {
    let mut out: String = text.chars().take(chars).collect();
    if text.chars().count() > chars {
        out.push('…');
    }
    out.replace('\n', " ")
}

/// The text of the section. It holds no credential: the facts are ids, paths and short texts.
pub fn render_section(facts: &SectionFacts) -> String {
    let mut out = String::from("\n## Stop at the limit\n\n");
    out.push_str(&format!("- Time: {}\n", facts.time));
    out.push_str(&format!(
        "- Left in the 5-hour window: {:.1} %\n- The window resets: {}\n",
        facts.left, facts.reset
    ));
    for (title, status) in [
        ("Done", "completed"),
        ("In work", "in_progress"),
        ("Open", "pending"),
    ] {
        let lines: Vec<String> = facts
            .todos
            .iter()
            .filter(|t| t.status == status)
            .map(|t| format!("  - {}", cut(&t.text, 160)))
            .collect();
        out.push_str(&format!(
            "- {title}:{}\n",
            if lines.is_empty() { " none" } else { "" }
        ));
        for line in lines {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out.push_str("- Sub-agents:\n");
    if facts.children.is_empty() {
        out.push_str("  - none\n");
    }
    for child in facts.children {
        out.push_str(&format!(
            "  - {} [{}]: {}. Output: the `subagents` tool, action `result`, id `{}`\n",
            child.id,
            child.status,
            cut(&child.task, 100),
            child.id
        ));
    }
    out.push_str("- Changed files of this chat:\n");
    if facts.changed.is_empty() {
        out.push_str("  - none\n");
    }
    for path in facts.changed {
        out.push_str(&format!("  - {}\n", path.display()));
    }
    out.push_str("- Background processes (still running, not killed):\n");
    if facts.processes.is_empty() {
        out.push_str("  - none known\n");
    }
    for process in facts.processes {
        out.push_str(&format!("  - {}\n", cut(process, 160)));
    }
    out
}

/// Add the section to the plan file. The write passes the guard of files first. A file that does
/// not exist gets its folder and mode for the owner only.
pub fn append_section(plan_file: &Path, section: &str) -> Result<(), String> {
    hermes_tools::guarded_files::check_write_access(plan_file, section)
        .map_err(|e| e.to_string())?;
    hermes_core::private_file::append_private(plan_file, section.as_bytes())
        .map_err(|e| format!("{}: {e}", plan_file.display()))
}

/// The message that the master gets at the stop.
pub fn stop_message(left: f64, reset: &str, plan_file: &Path, stopped_children: usize) -> String {
    format!(
        "[System note: the 5-hour window has {left:.0} % left and resets at {reset}. The program \
         stopped the work: {stopped_children} sub-agent(s) were stopped and their output is kept, \
         and the state was appended to {plan} (time, left share, todo items, sub-agents, changed \
         files, background processes). The mode is {MODE}: only `subagents`, `read_file`, `todo`, \
         `write_file` and `patch` for that plan file, and `{TOOL}` work. Do this now: 1. read the \
         output of each sub-agent with the `subagents` tool, action `result`; 2. write done / in \
         work / open into {plan}; 3. call `{TOOL}`. Start no other work.]",
        plan = plan_file.display()
    )
}

/// The one note of the first step.
pub fn warn_message(left: f64) -> String {
    format!(
        "[System note: {left:.0} % of the 5-hour window is left. Finish the current step and \
         start no large one. No new sub-agent starts.]"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_writes_keep_the_plan_file() {
        let project = Path::new("/work/app");
        let home = Path::new("/home/user/.state");
        let old = UrgentGuard::default();
        old.note_write_in(PathBuf::from("/work/app/docs/plans/topic.md"), project);
        old.note_write_in(PathBuf::from("/work/app/src/main.rs"), project);
        let saved = old.writes();
        assert_eq!(
            saved,
            vec![
                (PathBuf::from("/work/app/docs/plans/topic.md"), true),
                (PathBuf::from("/work/app/src/main.rs"), false),
            ]
        );

        let new = UrgentGuard::default();
        new.note_write_in(PathBuf::from("/work/app/src/lib.rs"), project);
        new.note_write_in(PathBuf::from("/work/app/src/main.rs"), project);
        new.restore_writes(saved);
        assert_eq!(
            new.changed_files(),
            vec![
                PathBuf::from("/work/app/docs/plans/topic.md"),
                PathBuf::from("/work/app/src/lib.rs"),
                PathBuf::from("/work/app/src/main.rs"),
            ],
            "saved files go first, a path is not recorded twice"
        );
        assert_eq!(
            new.plan_file(home, "c"),
            PathBuf::from("/work/app/docs/plans/topic.md")
        );
    }

    fn window(left: f64, reset_at: i64) -> SubscriptionWindow {
        SubscriptionWindow {
            left_percent: left,
            reset_at,
        }
    }

    #[test]
    fn urgent_finalization_step_comes_once_per_window_and_stop_wins() {
        let guard = UrgentGuard::new(5, 7);
        guard.observe(window(6.0, 1000), 10);
        assert_eq!(guard.step(10), Some(Step::Warn { left: 6.0 }));
        assert_eq!(guard.step(10), None, "the warning comes once");
        guard.observe(window(4.0, 1000), 10);
        assert_eq!(
            guard.step(10),
            Some(Step::Stop {
                left: 4.0,
                reset_at: 1000
            })
        );
        assert_eq!(guard.step(10), None, "the stop comes once per window");
    }

    #[test]
    fn a_fraction_above_the_limit_still_stops() {
        let guard = UrgentGuard::new(5, 7);
        guard.observe(window(5.000000000000004, 1000), 10);
        assert!(matches!(guard.step(10), Some(Step::Stop { .. })));
    }

    #[test]
    fn a_fraction_above_the_warning_still_warns() {
        let guard = UrgentGuard::new(5, 7);
        guard.observe(window(7.000000000000004, 1000), 10);
        assert!(matches!(guard.step(10), Some(Step::Warn { .. })));
    }

    #[test]
    fn a_stop_holds_only_until_the_reset() {
        let guard = UrgentGuard::new(5, 7);
        assert!(!guard.holds(10), "no stop, nothing holds");
        guard.enter(PathBuf::from("/work/plan.md"), 1000);
        assert!(guard.holds(999));
        assert!(!guard.holds(1000), "the reset time ends the hold");
        assert!(guard.is_stopped(), "the mode stays until it is ended");
    }

    #[test]
    fn urgent_finalization_window_in_the_past_does_not_count() {
        let guard = UrgentGuard::new(5, 7);
        guard.observe(window(1.0, 100), 200);
        assert_eq!(guard.current(200), None);
        assert_eq!(guard.step(200), None);
    }

    #[test]
    fn urgent_finalization_zero_turns_a_step_off() {
        let guard = UrgentGuard::new(0, 0);
        guard.observe(window(1.0, 1000), 10);
        assert_eq!(guard.step(10), None);
        assert_eq!(guard.spawn_refusal(10), None);
    }

    #[test]
    fn urgent_finalization_plan_file_is_the_last_changed_doc_or_a_private_default() {
        let guard = UrgentGuard::default();
        let home = Path::new("/home/user/.state");
        assert_eq!(
            guard.plan_file(home, "chat 1"),
            home.join("plans").join("chat_1.md")
        );
        guard.note_write_in(
            PathBuf::from("/work/app/docs/tasks/7.md"),
            Path::new("/work/app"),
        );
        guard.note_write_in(
            PathBuf::from("/work/app/src/main.rs"),
            Path::new("/work/app"),
        );
        guard.note_write_in(
            PathBuf::from("/work/app/docs/plans/topic.md"),
            Path::new("/work/app"),
        );
        guard.note_write_in(
            PathBuf::from("/work/app/src/lib.rs"),
            Path::new("/work/app"),
        );
        assert_eq!(
            guard.plan_file(home, "chat 1"),
            PathBuf::from("/work/app/docs/plans/topic.md")
        );
    }

    #[test]
    fn a_new_chat_starts_without_the_mode() {
        let guard = UrgentGuard::new(5, 7);
        let project = Path::new("/work/app");
        guard.observe(window(4.0, 1000), 10);
        assert!(matches!(guard.step(10), Some(Step::Stop { .. })));
        guard.note_write_in(PathBuf::from("/work/app/docs/plans/topic.md"), project);
        guard.enter(PathBuf::from("/work/app/docs/plans/topic.md"), 1000);
        guard.end_turn();
        assert!(guard.is_stopped());

        guard.start_chat();
        assert!(!guard.is_stopped());
        assert!(guard.changed_files().is_empty());
        assert_eq!(guard.take_report(), None);
        // The window of the account stays; the new chat is stopped again at the same window.
        assert!(guard.current(10).is_some());
        assert!(matches!(guard.step(10), Some(Step::Stop { .. })));
        guard.note_write_in(PathBuf::from("/work/app/docs/plans/next.md"), project);
        assert_eq!(
            guard.plan_file(Path::new("/home/user/.state"), "c"),
            PathBuf::from("/work/app/docs/plans/next.md")
        );
    }

    #[test]
    fn an_older_number_does_not_raise_the_window() {
        let guard = UrgentGuard::new(5, 7);
        guard.observe(window(4.0, 1000), 10);
        // The same window, a few seconds apart in the reset time: the share cannot go up.
        guard.observe(window(6.0, 1003), 10);
        assert_eq!(guard.current(10).map(|w| w.left_percent), Some(4.0));
        guard.observe(window(2.0, 1000), 10);
        assert_eq!(guard.current(10).map(|w| w.left_percent), Some(2.0));
        // Another window (the reset differs by an hour or more) replaces the number.
        guard.observe(window(90.0, 1000 + 3600), 10);
        assert_eq!(guard.current(10).map(|w| w.left_percent), Some(90.0));
    }

    #[test]
    fn a_late_reading_of_the_old_window_starts_no_second_stop() {
        let guard = UrgentGuard::new(5, 7);
        let reset = 1000;
        guard.observe(window(4.0, reset), 10);
        assert!(matches!(guard.step(10), Some(Step::Stop { .. })));
        guard.enter(PathBuf::from("/work/plan.md"), reset);
        assert!(guard.end_if_reset(reset));
        // A reading of the old window that comes late, its reset time shifted by seconds.
        guard.observe(window(3.0, reset + 30), reset);
        assert_eq!(
            guard.step(reset),
            None,
            "the old window stops no second time"
        );
        // A window of another period still stops.
        guard.observe(window(3.0, reset + 18000), reset);
        assert!(matches!(guard.step(reset), Some(Step::Stop { .. })));
    }

    #[test]
    fn a_shifted_reset_of_one_window_warns_once() {
        let guard = UrgentGuard::new(5, 7);
        guard.observe(window(6.0, 1000), 10);
        assert!(matches!(guard.step(10), Some(Step::Warn { .. })));
        // The same window, a few seconds later in the reset time: no second warning.
        guard.observe(window(6.0, 1003), 10);
        assert_eq!(guard.current(10).map(|w| w.reset_at), Some(1000));
        assert!(guard.step(10).is_none());
    }

    #[test]
    fn a_write_of_a_child_never_changes_a_recorded_file() {
        let project = Path::new("/project");
        let guard = UrgentGuard::new(5, 7);
        let plan = PathBuf::from("/project/docs/plans/plan.md");
        let other = PathBuf::from("/project/other.rs");
        guard.note_write_in(plan.clone(), project);
        guard.note_child_write(other.clone());
        guard.note_child_write(plan.clone());
        assert_eq!(guard.changed_files(), vec![plan.clone(), other]);
        assert!(guard.lock().writes[0].plan, "the plan mark stays");
        assert!(!guard.lock().writes[1].plan, "a file of a child is no plan");
    }

    #[test]
    fn a_stop_is_due_without_a_step_taken() {
        let guard = UrgentGuard::new(5, 7);
        guard.observe(window(6.0, 1000), 10);
        assert_eq!(guard.stop_due(10), None);
        guard.observe(window(4.0, 1000), 10);
        assert_eq!(guard.stop_due(10), Some(4.0));
        assert_eq!(
            guard.stop_due(1000),
            None,
            "a window that is over does not count"
        );
        assert!(!guard.is_stopped());
        assert!(
            matches!(guard.step(10), Some(Step::Stop { .. })),
            "the step of the master still comes"
        );
        assert_eq!(UrgentGuard::new(0, 7).stop_due(10), None);
    }

    #[test]
    fn a_plan_stays_a_plan_after_a_change_of_the_folder() {
        let guard = UrgentGuard::default();
        let home = Path::new("/home/user/.state");
        guard.note_write_in(
            PathBuf::from("/work/app/docs/plans/old.md"),
            Path::new("/work/app"),
        );
        // The process moves to another folder; the next writes are judged there.
        guard.note_write_in(
            PathBuf::from("/work/other/src/main.rs"),
            Path::new("/work/other"),
        );
        assert_eq!(
            guard.plan_file(home, "chat 1"),
            PathBuf::from("/work/app/docs/plans/old.md")
        );
    }

    #[test]
    fn a_reset_beyond_the_window_does_not_count() {
        let guard = UrgentGuard::new(5, 7);
        let now = 1_000;
        guard.observe(window(1.0, now + MAX_WINDOW_SECS + 1), now);
        assert_eq!(guard.current(now), None);
        assert_eq!(guard.step(now), None);
        guard.observe(window(1.0, now + MAX_WINDOW_SECS), now);
        assert!(guard.current(now).is_some());
    }

    #[test]
    fn only_a_plan_of_the_project_is_a_plan_file() {
        let guard = UrgentGuard::default();
        let home = Path::new("/home/user/.state");
        let project = Path::new("/work/app");
        for other in [
            "/work/app/docs/tasks/7.txt",
            "/work/app/docs/tasks/deep/7.md",
            "/work/other/docs/plans/7.md",
            "/work/app/docs/notes/7.md",
            "/tmp/docs/tasks/7.md",
        ] {
            guard.note_write_in(PathBuf::from(other), project);
        }
        assert_eq!(
            guard.plan_file(home, "chat 1"),
            home.join("plans").join("chat_1.md")
        );
        guard.note_write_in(PathBuf::from("/work/app/docs/plans/7.md"), project);
        assert_eq!(
            guard.plan_file(home, "chat 1"),
            PathBuf::from("/work/app/docs/plans/7.md")
        );
    }

    #[test]
    fn urgent_finalization_refuses_outside_the_mode_and_without_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let plan = dir.path().join("plan.md");
        std::fs::write(&plan, "start\n").unwrap();
        let guard = UrgentGuard::default();
        let outside = guard.finalize(0).unwrap_err();
        assert!(outside.contains(MODE), "{outside}");
        guard.enter(plan.clone(), 1000);
        let unchanged = guard.finalize(0).unwrap_err();
        assert!(unchanged.contains("did not change"), "{unchanged}");
        std::fs::write(&plan, "start\ndone / in work / open\n").unwrap();
        let running = guard.finalize(2).unwrap_err();
        assert!(running.contains("still run"), "{running}");
        assert!(guard.finalize(0).is_ok());
        assert_eq!(guard.take_report(), Some(Report::Finished(plan)));
        assert_eq!(guard.take_report(), None);
    }

    #[test]
    fn urgent_finalization_turn_end_without_the_call_reports_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let plan = dir.path().join("plan.md");
        std::fs::write(&plan, "x").unwrap();
        let guard = UrgentGuard::default();
        guard.end_turn();
        assert_eq!(
            guard.take_report(),
            None,
            "outside the mode nothing is shown"
        );
        guard.enter(plan.clone(), 1000);
        guard.end_turn();
        assert_eq!(guard.take_report(), Some(Report::Unfinished(plan)));
    }

    #[test]
    fn urgent_finalization_mode_ends_when_the_window_resets() {
        let dir = tempfile::tempdir().unwrap();
        let plan = dir.path().join("plan.md");
        std::fs::write(&plan, "x").unwrap();
        let guard = UrgentGuard::default();
        guard.enter(plan, 1000);
        assert!(!guard.end_if_reset(999));
        assert!(guard.block().is_some());
        assert!(guard.end_if_reset(1000));
        assert!(guard.block().is_none());
        assert_eq!(guard.take_report(), Some(Report::Reset));
    }

    #[test]
    fn urgent_finalization_block_opens_the_listed_tools_and_only_the_plan_file() {
        let dir = tempfile::tempdir().unwrap();
        let plan = dir.path().join("plan.md");
        let other = dir.path().join("other.md");
        std::fs::write(&plan, "x").unwrap();
        let guard = UrgentGuard::default();
        guard.enter(plan.clone(), 1000);
        let block = guard.block().unwrap();
        for open in ["subagents", "read_file", "todo", TOOL] {
            assert_eq!(block.refusal_for_call(open, "{}"), None, "{open}");
        }
        for closed in ["terminal", "delegate_task", "send_message", "execute_code"] {
            let text = block.refusal_for_call(closed, "{}").unwrap();
            assert!(text.contains(MODE), "{text}");
        }
        let write = |path: &Path| serde_json::json!({"path": path, "content": "x"}).to_string();
        assert_eq!(block.refusal_for_call("write_file", &write(&plan)), None);
        assert_eq!(block.refusal_for_call("patch", &write(&plan)), None);
        let refusal = block
            .refusal_for_call("write_file", &write(&other))
            .unwrap();
        assert!(refusal.contains(MODE), "{refusal}");
    }

    #[cfg(unix)]
    #[test]
    fn urgent_finalization_symlink_to_another_file_is_not_the_plan_file() {
        let dir = tempfile::tempdir().unwrap();
        let plan = dir.path().join("plan.md");
        let other_file = dir.path().join("other.md");
        std::fs::write(&plan, "x").unwrap();
        std::fs::write(&other_file, "o").unwrap();
        let link = dir.path().join("link.md");
        std::os::unix::fs::symlink(&other_file, &link).unwrap();
        let guard = UrgentGuard::default();
        guard.enter(plan, 1000);
        let args = serde_json::json!({"path": link, "content": "x"}).to_string();
        assert!(guard
            .block()
            .unwrap()
            .refusal_for_call("write_file", &args)
            .is_some());
    }

    #[test]
    fn urgent_finalization_section_lists_the_state_and_goes_to_a_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let plan = dir.path().join("plans").join("chat.md");
        let facts = SectionFacts {
            time: "2026-12-27T00:00:00Z".into(),
            left: 4.0,
            reset: "2026-12-27T01:00:00Z".into(),
            todos: &[
                TodoLine {
                    status: "completed".into(),
                    text: "step one".into(),
                },
                TodoLine {
                    status: "in_progress".into(),
                    text: "step two".into(),
                },
                TodoLine {
                    status: "pending".into(),
                    text: "step three".into(),
                },
            ],
            children: &[ChildLine {
                id: "subagent-1".into(),
                task: "build it".into(),
                status: "stopped".into(),
            }],
            changed: &[PathBuf::from("/work/app/src/main.rs")],
            processes: &[],
        };
        let text = render_section(&facts);
        for needle in [
            "Stop at the limit",
            "4.0 %",
            "2026-12-27T01:00:00Z",
            "step one",
            "step two",
            "step three",
            "subagent-1",
            "/work/app/src/main.rs",
        ] {
            assert!(text.contains(needle), "{needle} is missing in {text}");
        }
        append_section(&plan, &text).unwrap();
        assert!(std::fs::read_to_string(&plan).unwrap().contains("step two"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = std::fs::metadata(&plan).unwrap().permissions().mode() & 0o777;
            let folder = std::fs::metadata(plan.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!((file, folder), (0o600, 0o700));
        }
    }
}
