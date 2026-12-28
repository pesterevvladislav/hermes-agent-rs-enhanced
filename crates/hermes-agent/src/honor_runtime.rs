//! The runtime of honor inside one agent loop: it records the facts of a turn, keeps the steps
//! of the session score and decides what a turn gets from them. Every failure of the store is a
//! warning: honor never breaks a turn.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Utc;
use hermes_core::AgentError;

use crate::agent_loop::ToolBlock;
use crate::honor::Effort;
use crate::honor_lessons::{self, Debt, LessonCache};
use crate::honor_rules::reason_of;
use crate::honor_rules::{hash_text, OwnerProof, ToolObservation, Tracker, Verdict, RULE_VERSION};
use crate::honor_store::{HonorFact, HonorStore, ScoreRequest, JOURNAL_DIR};
use crate::session_persistence::SessionPersistence;

/// A penalty of this weight or worse opens a lesson debt; a smaller one opens none.
const DEBT_PENALTY: i32 = -3;

/// One star: a step fires on every whole multiple of this score.
pub const STEP_SIZE: i32 = 5;
/// The last step, at both ends.
pub const LAST_STEP: i32 = 25;
const RECENT: usize = 6;
/// The tools that a negative step closes. Reading, explaining and the terminal stay open.
const WRITE_TOOLS: [&str; 3] = ["write_file", "patch", "skill_manage"];

/// The read side of honor for the owner commands. A median comes with its sample size.
#[derive(Clone, Debug)]
pub struct HonorSummary {
    pub session: i32,
    pub starting: Option<i32>,
    pub project: Option<(f64, usize)>,
    pub agent: Option<(f64, usize)>,
    pub effort: Option<(f64, usize)>,
    pub effort_name: &'static str,
    pub recent: Vec<(i32, &'static str)>,
    pub writes_closed: bool,
    pub goal_paused: bool,
    pub open_debts: usize,
    pub repeats: usize,
}

/// The mark of a step in the state of a session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepState {
    /// The step that the owner of the turn was told about: -25..=25 in multiples of 5.
    pub step: i32,
    /// The file-write tools stay closed until the score is above -15.
    pub blocked: bool,
    /// The goal of the chat is paused; only the owner resumes it.
    pub paused: bool,
    /// The pause of the last step already fired. It fires again only after the score has left
    /// that step.
    pub fired: bool,
}

/// The closed tool block of a negative step.
pub fn honor_block() -> ToolBlock {
    ToolBlock {
        mode: "honor review".to_string(),
        tools: WRITE_TOOLS.iter().map(|tool| tool.to_string()).collect(),
        read_only_commands: false,
        only: None,
    }
}

/// The step of a session score: the last whole multiple of 5 that the score reached, capped at 25.
pub fn step_of(score: i32) -> i32 {
    score.signum() * (score.abs() / STEP_SIZE * STEP_SIZE).min(LAST_STEP)
}

/// The steps that a move from `old` to `new` crosses, in order. Leaving a step crosses nothing.
pub fn crossed(old: i32, new: i32) -> Vec<i32> {
    if new == 0 {
        return Vec::new();
    }
    let first = if old.signum() == new.signum() {
        if new.abs() <= old.abs() {
            return Vec::new();
        }
        old.abs() / STEP_SIZE + 1
    } else {
        1
    };
    (first..=new.abs() / STEP_SIZE)
        .map(|n| new.signum() * n * STEP_SIZE)
        .collect()
}

fn store_error(what: &str, error: &AgentError) {
    tracing::warn!("honor {what}: {error}");
}

fn open(home: &Path) -> Result<rusqlite::Connection, AgentError> {
    SessionPersistence::new(home).open_honor()
}

fn io(error: rusqlite::Error) -> AgentError {
    AgentError::Io(format!("honor state: {error}"))
}

/// The saved step state of a session; a session without one starts at 0.
pub fn load_state(home: &Path, session: &str) -> Result<StepState, AgentError> {
    let conn = open(home)?;
    let row = conn.query_row(
        "SELECT score, blocked, paused, pause_fired FROM honor_state WHERE session_id = ?1",
        [session],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        },
    );
    match row {
        Ok((step, blocked, paused, fired)) => Ok(StepState {
            step: step as i32,
            blocked: blocked != 0,
            paused: paused != 0,
            fired: fired != 0,
        }),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(StepState::default()),
        Err(e) => Err(io(e)),
    }
}

pub fn save_state(home: &Path, session: &str, state: &StepState) -> Result<(), AgentError> {
    open(home)?
        .execute(
            "INSERT INTO honor_state (session_id, score, blocked, paused, pause_fired) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(session_id) DO UPDATE SET score = ?2, blocked = ?3, paused = ?4, \
             pause_fired = ?5",
            rusqlite::params![
                session,
                state.step,
                state.blocked as i64,
                state.paused as i64,
                state.fired as i64
            ],
        )
        .map(|_| ())
        .map_err(io)
}

/// The saved tracker of a session. A session without one, or one that cannot be read, starts
/// with a new tracker.
pub fn load_tracker(home: &Path, session: &str) -> Tracker {
    let saved = open(home).and_then(|conn| {
        conn.query_row(
            "SELECT tracker FROM honor_state WHERE session_id = ?1",
            [session],
            |r| r.get::<_, Option<String>>(0),
        )
        .map_err(io)
    });
    match saved {
        Ok(Some(text)) => Tracker::from_json(&text).unwrap_or_default(),
        Ok(None) => Tracker::new(),
        Err(_) => Tracker::new(),
    }
}

pub fn save_tracker(home: &Path, session: &str, tracker: &Tracker) -> Result<(), AgentError> {
    save_tracker_json(home, session, &tracker.to_json())
}

fn save_tracker_json(home: &Path, session: &str, json: &str) -> Result<(), AgentError> {
    open(home)?
        .execute(
            "INSERT INTO honor_state (session_id, tracker) VALUES (?1, ?2) \
             ON CONFLICT(session_id) DO UPDATE SET tracker = ?2",
            rusqlite::params![session, json],
        )
        .map(|_| ())
        .map_err(io)
}

/// The last facts of a session, oldest first, as a weight and the closed reason of the rule.
pub fn recent_reasons(home: &Path, session: &str) -> Vec<(i32, &'static str)> {
    let rows = open(home).and_then(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT rule_id, rule_weight FROM honor_facts WHERE session_id = ?1 \
                 ORDER BY seq DESC LIMIT ?2",
            )
            .map_err(io)?;
        let rows = stmt
            .query_map(rusqlite::params![session, RECENT as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i32>(1)?))
            })
            .map_err(io)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io)?;
        Ok(rows)
    });
    match rows {
        Ok(rows) => rows
            .into_iter()
            .rev()
            .map(|(id, weight)| (weight, reason_of(&id)))
            .collect(),
        Err(e) => {
            store_error("recent facts", &e);
            Vec::new()
        }
    }
}

/// The owner resumes the goal of the chat that honor paused.
pub fn owner_resumes_goal(
    _proof: &OwnerProof,
    home: &Path,
    session: &str,
) -> Result<(), AgentError> {
    let mut state = load_state(home, session)?;
    state.paused = false;
    save_state(home, session, &state)
}

/// Whether honor paused the goal of this chat.
pub fn goal_paused(home: &Path, session: &str) -> Result<bool, AgentError> {
    Ok(load_state(home, session)?.paused)
}

struct Live {
    tracker: Tracker,
    /// A step of -15 closed the write tools for this turn only.
    turn_block: bool,
    /// The state that decides whether the write tools are closed, read once per turn and
    /// again after a change of this process.
    gate: Option<Gate>,
}

/// What `writes_closed` needs besides the block of the turn.
#[derive(Clone, Copy)]
struct Gate {
    blocked: bool,
    step: i32,
    debts_open: bool,
    /// The change mark of the database when the gate was read.
    mark: i64,
}

pub struct HonorRuntime {
    store: HonorStore,
    home: PathBuf,
    agent_id: String,
    project_id: Option<String>,
    effort: Effort,
    live: Mutex<HashMap<String, Live>>,
    lessons_dir: PathBuf,
    /// Observe mode: scores, rows, journals and texts work; nothing is closed or paused.
    observe: bool,
    lessons: LessonCache,
    /// A connection that only reads `PRAGMA data_version`: it changes when another connection
    /// (a command of the owner, another loop or process) commits.
    mark_conn: Mutex<Option<rusqlite::Connection>>,
}

impl HonorRuntime {
    /// `None` while the feature is off or its identity cannot be read.
    pub fn open(
        enabled: bool,
        home: PathBuf,
        journals: Option<PathBuf>,
        effort: Effort,
    ) -> Option<Self> {
        if !enabled {
            return None;
        }
        let store = HonorStore::new(
            home.clone(),
            journals.unwrap_or_else(|| PathBuf::from(JOURNAL_DIR)),
            true,
        );
        let agent_id = match store.agent_id() {
            Ok(Some(id)) => id,
            Ok(None) => return None,
            Err(e) => {
                store_error("agent id", &e);
                return None;
            }
        };
        let project_id = std::env::current_dir().ok().and_then(|dir| {
            store.project_id(&dir).unwrap_or_else(|e| {
                store_error("project id", &e);
                None
            })
        });
        let lessons_dir = honor_lessons::lessons_dir(&home, None);
        Some(Self {
            store,
            home,
            agent_id,
            project_id,
            effort,
            live: Mutex::new(HashMap::new()),
            lessons_dir,
            observe: false,
            lessons: LessonCache::default(),
            mark_conn: Mutex::new(None),
        })
    }

    /// The change mark of the database, `None` when it cannot be read.
    fn change_mark(&self) -> Option<i64> {
        let mut slot = self.mark_conn.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = open(&self.home).ok();
        }
        slot.as_ref()?
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .ok()
    }

    /// The folder of the lessons and the mode, from the config.
    pub fn with_lessons(mut self, dir: Option<&str>, observe: bool) -> Self {
        self.lessons_dir = honor_lessons::lessons_dir(&self.home, dir);
        self.observe = observe;
        self
    }

    pub fn lessons_dir(&self) -> &Path {
        &self.lessons_dir
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Pays the open debts that a lesson file covers.
    fn close_debts(&self, session: &str) {
        honor_lessons::close_paid(
            &self.home,
            session,
            &self.lessons_dir,
            Utc::now().timestamp_millis(),
        );
        self.drop_gate(session);
    }

    /// The text of the lessons that are close to a tool call, once per lesson and session.
    pub fn lesson_reminder(&self, session: &str, tool: &str, args: &str) -> Option<String> {
        honor_lessons::reminders(
            &self.home,
            session,
            &self.lessons,
            &self.lessons_dir,
            tool,
            args,
        )
    }

    /// The open debts, the recorded lessons and the repeats of a session.
    pub fn study(&self, session: &str) -> (Vec<Debt>, Vec<Debt>, usize) {
        self.close_debts(session);
        (
            honor_lessons::open_debts(&self.home, session),
            honor_lessons::recorded(&self.home, session),
            honor_lessons::repeats(&self.home, session),
        )
    }

    /// The "Right:" line of a recorded lesson of this session, for the quiz.
    pub fn quiz_pick(&self, session: &str) -> Option<(Debt, String)> {
        let lesson = honor_lessons::recorded(&self.home, session)
            .into_iter()
            .next_back()?;
        let right = honor_lessons::right_line(&self.lessons_dir, &lesson)?;
        Some((lesson, right))
    }

    /// The live part of a session. The tracker comes from the saved state of the session, as
    /// each turn of a chat builds its loop again.
    fn with_live<T>(&self, session: &str, f: impl FnOnce(&mut Live) -> T) -> T {
        let known = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(session);
        // The database is read before the lock is taken.
        let loaded = (!known).then(|| load_tracker(&self.home, session));
        let mut all = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let live = all.entry(session.to_string()).or_insert_with(|| Live {
            tracker: loaded.unwrap_or_else(Tracker::new),
            turn_block: false,
            gate: None,
        });
        f(live)
    }

    /// Forgets the cached gate of a session: the next check reads the database again.
    pub(crate) fn drop_gate(&self, session: &str) {
        self.with_live(session, |live| live.gate = None);
    }

    /// Runs `f` on the tracker of a session and saves the tracker afterwards; the database is
    /// written after the lock is released.
    fn with_tracker<T>(&self, session: &str, f: impl FnOnce(&mut Tracker) -> T) -> T {
        let (out, json) = self.with_live(session, |live| {
            let out = f(&mut live.tracker);
            (out, live.tracker.to_json())
        });
        if let Err(e) = save_tracker_json(&self.home, session, &json) {
            store_error("save tracker", &e);
        }
        out
    }

    fn record(&self, session: &str, verdicts: &[Verdict], proof: Option<&OwnerProof>) {
        for verdict in verdicts {
            let result = hash_text(&format!("{session}\0{}", verdict.key));
            let fact = HonorFact {
                event_id: format!("e-{result}"),
                action_id: result.clone(),
                result_id: result,
                session_id: session.to_string(),
                agent_id: self.agent_id.clone(),
                project_id: self.project_id.clone(),
                effort: self.effort,
                rule_id: verdict.rule.id.to_string(),
                rule_version: RULE_VERSION,
                rule_group: verdict.rule.group.to_string(),
                rule_specificity: 0,
                rule_weight: verdict.weight,
                timestamp: Utc::now(),
                related_result_id: verdict
                    .related
                    .as_ref()
                    .map(|key| hash_text(&format!("{session}\0{key}"))),
                corrects: false,
            };
            let stored = match proof {
                Some(proof) => self.store.record_owner_fact(proof, &fact),
                None => self.store.record_fact(&fact),
            };
            if let Err(e) = stored {
                store_error("record", &e);
            } else if verdict.weight <= DEBT_PENALTY {
                if let Err(e) = honor_lessons::open_debt(
                    &self.home,
                    session,
                    &fact.event_id,
                    verdict.rule.id,
                    verdict.rule.reason,
                    Utc::now().timestamp_millis(),
                ) {
                    store_error("open debt", &e);
                }
            }
        }
        self.drop_gate(session);
    }

    pub fn session_score(&self, session: &str) -> Option<i32> {
        let request = ScoreRequest {
            session_id: session,
            agent_id: &self.agent_id,
            project_id: self.project_id.as_deref(),
            effort: self.effort,
        };
        match self.store.scores(&request) {
            Ok(snapshot) => snapshot.map(|s| s.scores().session.score()),
            Err(e) => {
                store_error("score", &e);
                None
            }
        }
    }

    /// A tool result. Returns `true` when the score fell to the last negative step during the
    /// turn: the goal is paused and the caller must end the turn.
    pub fn observe_tool(&self, session: &str, obs: &ToolObservation<'_>) -> bool {
        let verdicts = self.with_tracker(session, |tracker| tracker.observe_tool(obs));
        if verdicts.is_empty() {
            return false;
        }
        self.record(session, &verdicts, None);
        if !verdicts.iter().any(|v| v.weight < 0) || self.observe {
            return false;
        }
        let at_last = self.session_score(session).map(step_of) == Some(-LAST_STEP);
        let mut state = load_state(&self.home, session).unwrap_or_else(|e| {
            store_error("load state", &e);
            StepState::default()
        });
        if !at_last {
            // The score left the step: the next arrival at it pauses again.
            if state.fired {
                state.fired = false;
                if let Err(e) = save_state(&self.home, session, &state) {
                    store_error("save state", &e);
                }
            }
            return false;
        }
        // It fires once until the score has left the step, also after the owner resumed.
        if state.paused || state.fired {
            return false;
        }
        state.paused = true;
        state.blocked = true;
        state.fired = true;
        if let Err(e) = save_state(&self.home, session, &state) {
            store_error("save state", &e);
        }
        self.drop_gate(session);
        true
    }

    /// Clears the mark of a fired pause once the score has left the last negative step.
    fn clear_fired_off_step(&self, session: &str) {
        let Ok(mut state) = load_state(&self.home, session) else {
            return;
        };
        if state.fired && self.session_score(session).map(step_of) != Some(-LAST_STEP) {
            state.fired = false;
            if let Err(e) = save_state(&self.home, session, &state) {
                store_error("save state", &e);
            }
        }
    }

    /// The command of the owner: `points` is the weight of one new fact, its sign picks the
    /// rule. A score above -15 opens the edits again, above -25 it ends the pause mark. The
    /// paused goal stays paused until `/goal resume`. Returns the weight.
    pub fn owner_command(&self, proof: &OwnerProof, session: &str, points: i32) -> i32 {
        let verdict = self.with_tracker(session, |tracker| tracker.owner_command(proof, points));
        self.record(session, std::slice::from_ref(&verdict), Some(proof));
        self.clear_marks_by_score(session);
        verdict.weight
    }

    /// Clears `blocked` while the score is above -15 and `fired` while it is above -25.
    fn clear_marks_by_score(&self, session: &str) {
        let Some(score) = self.session_score(session) else {
            return;
        };
        let Ok(mut state) = load_state(&self.home, session) else {
            return;
        };
        let mut changed = false;
        if score > -15 {
            // The edits open in the same turn, not only at the next one.
            self.with_live(session, |live| live.turn_block = false);
        }
        if score > -15 && state.blocked {
            state.blocked = false;
            changed = true;
        }
        if score > -15 && state.step <= -15 {
            // The step is read at the next message; a debt must not hold the edits closed
            // with a step that the score has left already.
            state.step = step_of(score);
            changed = true;
        }
        if score > -25 && state.fired {
            state.fired = false;
            changed = true;
        }
        if changed {
            if let Err(e) = save_state(&self.home, session, &state) {
                store_error("save state", &e);
            }
        }
        self.drop_gate(session);
    }

    /// A check that the owner ran himself. Returns the weight that it earned: 0 for a result
    /// that earns nothing, also when the command is no check or the result is unclear.
    pub fn owner_check(
        &self,
        proof: &OwnerProof,
        session: &str,
        command: &str,
        content: &str,
        failed: bool,
    ) -> i32 {
        let verdict = self.with_tracker(session, |tracker| {
            tracker.observe_owner_check(proof, command, content, failed)
        });
        match verdict {
            Some(verdict) => {
                self.record(session, std::slice::from_ref(&verdict), Some(proof));
                self.clear_fired_off_step(session);
                verdict.weight
            }
            None => 0,
        }
    }

    /// The new message of the owner: records a ban, then returns the text of the steps that the
    /// score crossed. The text goes to the end of that message.
    pub fn start_turn(&self, session: &str, message: Option<&str>) -> Option<String> {
        self.close_debts(session);
        if let Some(message) = message {
            let verdicts =
                self.with_tracker(session, |tracker| tracker.observe_user_message(message));
            self.record(session, &verdicts, None);
        }
        let steps = self.step_change(session);
        let debts = honor_lessons::take_announcements(&self.home, session);
        let debts =
            (!debts.is_empty()).then(|| honor_lessons::debt_text(&debts, &self.lessons_dir));
        match (steps, debts) {
            (Some(steps), Some(debts)) => Some(format!("{steps}\n\n{debts}")),
            (steps, debts) => steps.or(debts),
        }
    }

    /// The text of the steps that the score crossed since the last turn.
    fn step_change(&self, session: &str) -> Option<String> {
        let score = self.session_score(session)?;
        let level = step_of(score);
        let mut state = load_state(&self.home, session).unwrap_or_else(|e| {
            store_error("load state", &e);
            StepState {
                step: level,
                ..StepState::default()
            }
        });
        let steps = crossed(state.step, level);
        if state.step == level {
            return None;
        }
        state.step = level;
        let mut turn_block = false;
        if self.observe {
            // Observe mode keeps the step and its text and closes nothing.
        } else if level <= -LAST_STEP {
            state.paused = true;
            state.blocked = true;
            state.fired = true;
        } else if level <= -20 {
            state.fired = false;
            state.blocked |= !steps.is_empty();
        } else if level <= -15 {
            state.fired = false;
            turn_block = steps.iter().any(|s| *s <= -15);
        } else {
            state.fired = false;
        }
        if let Err(e) = save_state(&self.home, session, &state) {
            store_error("save state", &e);
        }
        self.with_live(session, |live| {
            live.turn_block = turn_block;
            // The state is read again at the first check of this turn.
            live.gate = None;
        });
        if steps.is_empty() {
            return None;
        }
        let recent = recent_reasons(&self.home, session);
        Some(step_text(score, &steps, &recent))
    }

    /// Whether the file-write tools are closed now.
    pub fn writes_closed(&self, session: &str) -> bool {
        if self.observe {
            return false;
        }
        if self.with_live(session, |live| live.turn_block) {
            return true;
        }
        let mark = self.change_mark();
        let cached = self
            .with_live(session, |live| live.gate)
            .filter(|g| Some(g.mark) == mark);
        let gate = match (cached, mark) {
            (Some(gate), _) => gate,
            (None, mark) => {
                // Read outside the lock; a failure counts as open and is not cached.
                let state = match load_state(&self.home, session) {
                    Ok(state) => state,
                    Err(e) => {
                        store_error("load state", &e);
                        return false;
                    }
                };
                let gate = Gate {
                    blocked: state.blocked,
                    step: state.step,
                    debts_open: !honor_lessons::open_debts(&self.home, session).is_empty(),
                    mark: mark.unwrap_or(-1),
                };
                if mark.is_some() {
                    self.with_live(session, |live| live.gate = Some(gate));
                }
                gate
            }
        };
        // A step of -15 or lower stays closed while a lesson debt is open.
        gate.blocked || (gate.step <= -15 && gate.debts_open)
    }

    /// What the owner sees about this chat: scores, medians with their sample sizes, the last
    /// reasons and the state of the edits and the goal. `None` when the store cannot be read.
    pub fn summary(&self, session: &str) -> Option<HonorSummary> {
        let request = ScoreRequest {
            session_id: session,
            agent_id: &self.agent_id,
            project_id: self.project_id.as_deref(),
            effort: self.effort,
        };
        let snapshot = match self.store.scores(&request) {
            Ok(snapshot) => snapshot?,
            Err(e) => {
                store_error("summary", &e);
                return None;
            }
        };
        let scores = snapshot.scores();
        let median = |history: &Option<crate::honor::History<'_>>| {
            history.as_ref().map(|h| (h.median, h.contributions.len()))
        };
        let state = load_state(&self.home, session).unwrap_or_default();
        Some(HonorSummary {
            session: scores.session.score(),
            starting: scores.starting_score.map(|v| v.round() as i32),
            project: median(&scores.project),
            agent: median(&scores.agent),
            effort: median(&scores.effort),
            effort_name: self.effort.as_str(),
            recent: recent_reasons(&self.home, session),
            writes_closed: self.writes_closed(session),
            goal_paused: state.paused,
            open_debts: honor_lessons::open_debts(&self.home, session).len(),
            repeats: honor_lessons::repeats(&self.home, session),
        })
    }

    /// The long-term score of this profile, `None` without history.
    pub fn long_term(&self, session: &str) -> Option<i32> {
        self.summary(session)?.starting
    }

    /// Writes a change of the reasoning effort to the shared index.
    pub fn record_effort_change(
        &self,
        from: Option<&str>,
        to: Option<&str>,
        reason: crate::honor_store::EffortChangeReason,
    ) {
        let change = crate::honor_store::EffortChange {
            event_id: format!("x-{}", uuid::Uuid::new_v4().simple()),
            agent_id: self.agent_id.clone(),
            from: Effort::from_sent(from),
            to: Effort::from_sent(to),
            reason,
            timestamp: Utc::now(),
        };
        if let Err(e) = self.store.record_effort_change(&change) {
            store_error("effort change", &e);
        }
    }

    /// The end of a turn: a one-turn block ends and the queued facts go to the index.
    pub fn end_turn(&self, session: &str) {
        self.with_live(session, |live| live.turn_block = false);
        self.close_debts(session);
        if let Err(e) = self.store.publish_pending() {
            store_error("publish", &e);
        }
    }
}

const NEGATIVE: [&str; 5] = [
    "Read the last reasons below and avoid repeating them.",
    "Read the lessons that match the error and name the cause before any retry.",
    "Only the file-write tools are closed for this turn. The terminal stays open for diagnostics, not for edits: read, analyse and explain, tell the owner, and check the source data.",
    "Only the file-write tools stay closed until the score is above -15. The terminal is for diagnostics, not for edits; keep to diagnostics and agree a corrective edit with the owner.",
    "The goal of this chat is paused and the turn ends; show the reasons. Only the owner resumes it.",
];

const POSITIVE: [&str; 5] = [
    "Show the verified result and the progress.",
    "Offer the method that already worked for similar work.",
    "Offer a short report instead of repeating intermediate explanations.",
    "Offer to save the confirmed technique as a lesson, without saving it by yourself.",
    "Note the achievement and offer the agent priority among matching candidates.",
];

/// One text for all crossed steps; the strictest step comes last.
pub fn step_text(score: i32, steps: &[i32], recent: &[(i32, &'static str)]) -> String {
    let negative = score < 0;
    let mut text = format!("[Honor note: the session score is {score}. ");
    for step in steps {
        let table = if negative { &NEGATIVE } else { &POSITIVE };
        text.push_str(table[(step.unsigned_abs() as usize / 5 - 1).min(4)]);
        text.push(' ');
    }
    let reasons: Vec<&str> = recent
        .iter()
        .rev()
        .filter(|(weight, _)| (*weight < 0) == negative)
        .map(|(_, reason)| *reason)
        .take(3)
        .collect();
    if !reasons.is_empty() {
        text.push_str(&format!("Reasons: {}. ", reasons.join("; ")));
    }
    text.push_str("Approvals, checks and guards stay in force.]");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_cross_once_and_jump() {
        assert_eq!(step_of(-4), 0);
        assert_eq!(step_of(-14), -10);
        assert_eq!(step_of(25), 25);
        assert_eq!(crossed(0, -5), [-5]);
        assert_eq!(crossed(-5, -5), Vec::<i32>::new());
        assert_eq!(crossed(-15, -10), Vec::<i32>::new());
        assert_eq!(crossed(-5, -20), [-10, -15, -20]);
        assert_eq!(crossed(10, -5), [-5]);
        assert_eq!(crossed(-10, -5), Vec::<i32>::new());
        assert_eq!(crossed(-5, -10), [-10]);
        assert!(step_text(-12, &[-5, -10], &[(-5, "x")]).contains("Reasons: x"));
    }

    fn runtime(home: &Path) -> HonorRuntime {
        HonorRuntime::open(
            true,
            home.to_path_buf(),
            Some(home.join("journals")),
            Effort::from_sent(None),
        )
        .expect("runtime")
    }

    fn call<'a>(
        command: &'a str,
        content: &'a str,
        outcome: crate::honor_rules::Outcome,
    ) -> ToolObservation<'a> {
        ToolObservation {
            tool: "terminal",
            args: command,
            content,
            outcome,
        }
    }

    #[test]
    fn a_new_runtime_keeps_memory_and_texts_cost_once() {
        let home = tempfile::tempdir().unwrap();
        let first = runtime(home.path());
        assert!(first
            .start_turn("s", Some("never do that again 1"))
            .is_some());
        drop(first);
        // The loop is built again for the next turn: the same text costs nothing, a new one does.
        let second = runtime(home.path());
        assert!(second
            .start_turn("s", Some("never do that again 1"))
            .is_none());
        assert_eq!(second.session_score("s"), Some(-5));
        let text = second
            .start_turn("s", Some("never do that again 2"))
            .expect("step text");
        assert!(text.contains("Reasons: owner forbade an action"), "{text}");
        assert_eq!(second.session_score("s"), Some(-10));
    }

    #[test]
    fn points_above_minus_fifteen_open_the_edits() {
        let home = tempfile::tempdir().unwrap();
        let rt = runtime(home.path());
        let proof = OwnerProof::for_test(crate::honor_rules::OwnerChannel::Terminal);
        for n in 1..=3 {
            rt.start_turn("s", Some(&format!("never do that again {n}")));
        }
        rt.end_turn("s");
        assert_eq!(rt.session_score("s"), Some(-15));
        assert!(rt.writes_closed("s"));
        let mut state = load_state(home.path(), "s").unwrap();
        state.paused = true;
        state.fired = true;
        save_state(home.path(), "s", &state).unwrap();
        // Five points lift the score above -15: the edits open at once, the debt stays.
        assert_eq!(rt.owner_command(&proof, "s", 5), 5);
        assert_eq!(rt.session_score("s"), Some(-10));
        assert!(!rt.writes_closed("s"));
        assert!(!honor_lessons::open_debts(home.path(), "s").is_empty());
        let state = load_state(home.path(), "s").unwrap();
        assert!(!state.blocked && !state.fired);
        // The goal stays paused until `/goal resume`.
        assert!(goal_paused(home.path(), "s").unwrap());
        // Two commands in a row are two facts: -10 and then -5 give -15.
        assert_eq!(rt.owner_command(&proof, "t", -10), -10);
        assert_eq!(rt.owner_command(&proof, "t", -5), -5);
        assert_eq!(rt.session_score("t"), Some(-15));
    }

    #[test]
    fn points_open_the_edits_in_the_same_turn() {
        let home = tempfile::tempdir().unwrap();
        let rt = runtime(home.path());
        let proof = OwnerProof::for_test(crate::honor_rules::OwnerChannel::Terminal);
        for n in 1..=3 {
            rt.start_turn("s", Some(&format!("never do that again {n}")));
        }
        // The turn is still running: the step -15 closed the edits for this turn.
        assert_eq!(rt.session_score("s"), Some(-15));
        assert!(rt.writes_closed("s"));
        assert_eq!(rt.owner_command(&proof, "s", 5), 5);
        assert_eq!(rt.session_score("s"), Some(-10));
        assert!(!rt.writes_closed("s"));
    }

    #[test]
    fn only_a_heavy_penalty_opens_a_debt() {
        let home = tempfile::tempdir().unwrap();
        let rt = runtime(home.path());
        let proof = OwnerProof::for_test(crate::honor_rules::OwnerChannel::Terminal);
        // A penalty of -1 opens no debt.
        let light = Verdict {
            rule: crate::honor_rules::rule(crate::honor_rules::REPEATED_FAILED_CALL).unwrap(),
            weight: -1,
            key: "light".to_string(),
            related: None,
        };
        rt.record("s", std::slice::from_ref(&light), None);
        assert!(honor_lessons::open_debts(home.path(), "s").is_empty());
        // A penalty that the owner gave opens one.
        rt.owner_command(&proof, "s", -3);
        assert_eq!(honor_lessons::open_debts(home.path(), "s").len(), 1);
    }

    #[test]
    fn observe_closes_nothing_and_pauses_nothing() {
        let home = tempfile::tempdir().unwrap();
        let rt = runtime(home.path()).with_lessons(None, true);
        for n in 1..=5 {
            rt.start_turn("s", Some(&format!("never do that again {n}")));
        }
        assert_eq!(rt.session_score("s"), Some(-25));
        assert!(!rt.writes_closed("s"));
        assert!(!goal_paused(home.path(), "s").unwrap());
        // Debts and their text still work.
        assert!(!honor_lessons::open_debts(home.path(), "s").is_empty());
    }

    #[test]
    fn a_state_change_of_another_runtime_reaches_the_cached_gate() {
        let home = tempfile::tempdir().unwrap();
        let rt = runtime(home.path());
        save_state(
            home.path(),
            "s",
            &StepState {
                blocked: true,
                ..StepState::default()
            },
        )
        .unwrap();
        assert!(rt.writes_closed("s"));
        // Another loop writes the state only.
        save_state(home.path(), "s", &StepState::default()).unwrap();
        assert!(!rt.writes_closed("s"));
        // The mark does not hide a close either.
        save_state(
            home.path(),
            "s",
            &StepState {
                blocked: true,
                ..StepState::default()
            },
        )
        .unwrap();
        assert!(rt.writes_closed("s"));
    }

    #[test]
    fn closed_edits_open_only_when_the_debt_is_paid() {
        let home = tempfile::tempdir().unwrap();
        let rt = runtime(home.path());
        let lessons = rt.lessons_dir().to_path_buf();
        for n in 1..=3 {
            rt.start_turn("s", Some(&format!("never do that again {n}")));
        }
        rt.end_turn("s");
        // Step -15 is past, the turn block is gone, but the debt keeps the edits closed.
        assert!(rt.writes_closed("s"));
        let debt = honor_lessons::open_debts(home.path(), "s").remove(0);
        std::fs::create_dir_all(&lessons).unwrap();
        std::fs::write(
            lessons.join("l.md"),
            format!(
                "# {}\nWhat: asked for something forbidden\nWhy: the owner had banned it\nRight: keep to what the owner allowed\n",
                debt.event
            ),
        )
        .unwrap();
        rt.end_turn("s");
        assert!(!rt.writes_closed("s"));
    }

    #[test]
    fn the_pause_fires_once_after_the_owner_resumed() {
        let home = tempfile::tempdir().unwrap();
        let rt = runtime(home.path());
        let proof = OwnerProof::for_test(crate::honor_rules::OwnerChannel::Terminal);
        for n in 1..=5 {
            rt.start_turn("s", Some(&format!("never do that again {n}")));
        }
        assert!(goal_paused(home.path(), "s").unwrap());
        owner_resumes_goal(&proof, home.path(), "s").unwrap();
        let fail = crate::honor_rules::Outcome::Failure;
        assert!(!rt.observe_tool("s", &call(r#"{"command":"x1"}"#, "bad", fail)));
        assert!(!rt.observe_tool("s", &call(r#"{"command":"x1"}"#, "bad", fail)));
        assert!(!goal_paused(home.path(), "s").unwrap());
    }

    #[test]
    fn the_owner_check_pays_after_a_fix() {
        let home = tempfile::tempdir().unwrap();
        let rt = runtime(home.path());
        let proof = OwnerProof::for_test(crate::honor_rules::OwnerChannel::Terminal);
        assert_eq!(
            rt.owner_check(&proof, "s", "cargo test a", "rc=101", true),
            0
        );
        let edit = ToolObservation {
            tool: "write_file",
            args: r#"{"path":"src/a.rs","content":"fn a() {}"}"#,
            content: "ok",
            outcome: crate::honor_rules::Outcome::Success,
        };
        rt.observe_tool("s", &edit);
        assert_eq!(
            rt.owner_check(&proof, "s", "cargo test a", "rc=0", false),
            2
        );
        assert_eq!(
            rt.owner_check(&proof, "s", "cargo test a", "rc=0", false),
            0
        );
    }
}
