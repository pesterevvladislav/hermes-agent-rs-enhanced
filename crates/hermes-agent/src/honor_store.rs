//! Owner-scoped storage of honor facts: facts and the publish queue of a profile in
//! `sessions.db`, the shared index of the owner in `honor.db`, and four journal files.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, SecondsFormat, Utc};
use hermes_core::AgentError;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::honor::{
    calculate, Effort, EpochStarts, History, HonorEvent, HonorQuery, HonorRule, HonorScores,
};
use crate::session_persistence::SessionPersistence;

/// The folder of the journals on a production host. The folder is a parameter of
/// [`HonorStore::new`]; tests pass a temporary one.
pub const JOURNAL_DIR: &str = "/var/log/hermes-rs";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Project,
    Agent,
    Effort,
    Session,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Project => "project",
            Scope::Agent => "agent",
            Scope::Effort => "effort",
            Scope::Session => "session",
        }
    }

    fn file(self) -> String {
        format!("honor-{}.jsonl", self.as_str())
    }
}

#[derive(Clone, Debug)]
pub struct HonorFact {
    pub event_id: String,
    pub action_id: String,
    pub result_id: String,
    pub session_id: String,
    pub agent_id: String,
    pub project_id: Option<String>,
    pub effort: Effort,
    pub rule_id: String,
    pub rule_version: u32,
    pub rule_group: String,
    pub rule_specificity: u32,
    pub rule_weight: i32,
    pub timestamp: DateTime<Utc>,
    pub related_result_id: Option<String>,
    pub corrects: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordOutcome {
    Disabled,
    Recorded,
    Duplicate,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JournalFlush {
    pub written: usize,
    pub pending: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PublishReport {
    pub published: usize,
    pub already_known: usize,
    pub journal: JournalFlush,
}

#[derive(Clone, Copy, Debug)]
pub struct ScoreRequest<'a> {
    pub session_id: &'a str,
    pub agent_id: &'a str,
    pub project_id: Option<&'a str>,
    pub effort: Effort,
}

/// The data of one score query. [`ScoreSnapshot::scores`] borrows from it.
pub struct ScoreSnapshot {
    owner_id: String,
    epochs: EpochStarts,
    rows: Vec<Row>,
    session_key: String,
    agent_id: String,
    project_id: Option<String>,
    effort: Effort,
    /// Facts of this profile that wait for the shared index.
    pub pending_facts: usize,
}

impl ScoreSnapshot {
    pub fn scores(&self) -> HonorScores<'_> {
        let events = to_events(&self.rows, &self.owner_id);
        calculate(
            &events,
            HonorQuery {
                owner_id: &self.owner_id,
                session_id: &self.session_key,
                agent_id: &self.agent_id,
                project_id: self.project_id.as_deref(),
                effort: self.effort,
                epochs: self.epochs,
            },
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HonorKey {
    Project(String),
    Agent(String),
    Effort { agent_id: String, effort: Effort },
}

impl HonorKey {
    fn parts(&self) -> (Scope, String) {
        match self {
            HonorKey::Project(id) => (Scope::Project, id.clone()),
            HonorKey::Agent(id) => (Scope::Agent, id.clone()),
            HonorKey::Effort { agent_id, effort } => (Scope::Effort, effort_key(agent_id, *effort)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetReason {
    OwnerRequest,
    WrongAttribution,
    RuleChange,
    Unknown,
}

impl ResetReason {
    fn as_str(self) -> &'static str {
        match self {
            ResetReason::OwnerRequest => "owner_request",
            ResetReason::WrongAttribution => "wrong_attribution",
            ResetReason::RuleChange => "rule_change",
            ResetReason::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffortChangeReason {
    OwnerChoice,
    ProfileSetting,
    ModelLimit,
    AcceptedRecommendation,
    Unknown,
}

impl EffortChangeReason {
    fn as_str(self) -> &'static str {
        match self {
            EffortChangeReason::OwnerChoice => "owner_choice",
            EffortChangeReason::ProfileSetting => "profile_setting",
            EffortChangeReason::ModelLimit => "model_limit",
            EffortChangeReason::AcceptedRecommendation => "accepted_recommendation",
            EffortChangeReason::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug)]
pub struct EffortChange {
    pub event_id: String,
    pub agent_id: String,
    pub from: Effort,
    pub to: Effort,
    pub reason: EffortChangeReason,
    pub timestamp: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChangeRecord {
    pub timestamp: String,
    pub event_id: String,
    pub scope: String,
    pub key: String,
    pub epoch: u32,
    pub kind: String,
    pub rule: Option<String>,
    pub weight: i32,
    pub reason: String,
    pub written: bool,
}

pub struct HonorStore {
    enabled: bool,
    home: PathBuf,
    journals: PathBuf,
    /// The shared index has its folder, mode, tables and indexes; later calls only open it.
    index_ready: AtomicBool,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn io<E: std::fmt::Display>(what: &'static str) -> impl FnOnce(E) -> AgentError {
    move |e| AgentError::Io(format!("honor {what}: {e}"))
}

fn effort_key(agent_id: &str, effort: Effort) -> String {
    format!("{agent_id}:{}", effort.as_str())
}

/// A stable id that reveals nothing about the input.
fn opaque(salt: &str, text: &str) -> String {
    let mut input = Vec::with_capacity(salt.len() + text.len() + 1);
    input.extend_from_slice(salt.as_bytes());
    input.push(0);
    input.extend_from_slice(text.as_bytes());
    let digest = ring::digest::digest(&ring::digest::SHA256, &input);
    digest
        .as_ref()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn number(value: f64) -> Value {
    if value.fract() == 0.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn opt_number(value: Option<f64>) -> Value {
    value.map_or(Value::Null, number)
}

/// An owned fact, as stored in either database.
#[derive(Clone)]
struct Row {
    seq: u64,
    event_id: String,
    session_id: String,
    action_id: String,
    result_id: String,
    agent_id: String,
    project_id: Option<String>,
    effort: String,
    rule_id: String,
    rule_version: u32,
    rule_group: String,
    rule_specificity: u32,
    rule_weight: i32,
    related_result_id: Option<String>,
    corrects: bool,
    occurred_at: String,
    published: bool,
}

const COLUMNS: &str = "seq, event_id, session_id, action_id, result_id, agent_id, project_id, \
    effort, rule_id, rule_version, rule_group, rule_specificity, rule_weight, \
    related_result_id, corrects, occurred_at";

impl Row {
    fn from_sql(r: &rusqlite::Row<'_>, published: bool) -> rusqlite::Result<Self> {
        Ok(Self {
            seq: r.get::<_, i64>(0)? as u64,
            event_id: r.get(1)?,
            session_id: r.get(2)?,
            action_id: r.get(3)?,
            result_id: r.get(4)?,
            agent_id: r.get(5)?,
            project_id: r.get(6)?,
            effort: r.get(7)?,
            rule_id: r.get(8)?,
            rule_version: r.get::<_, i64>(9)? as u32,
            rule_group: r.get(10)?,
            rule_specificity: r.get::<_, i64>(11)? as u32,
            rule_weight: r.get::<_, i64>(12)? as i32,
            related_result_id: r.get(13)?,
            corrects: r.get::<_, i64>(14)? != 0,
            occurred_at: r.get(15)?,
            published,
        })
    }

    fn effort(&self) -> Effort {
        Effort::from_sent(Some(&self.effort))
    }
}

fn to_events<'a>(rows: &'a [Row], owner: &'a str) -> Vec<HonorEvent<'a>> {
    let by_result: BTreeMap<&str, u64> =
        rows.iter().map(|r| (r.result_id.as_str(), r.seq)).collect();
    rows.iter()
        .map(|r| HonorEvent {
            owner_id: owner,
            action_id: &r.action_id,
            result_id: &r.result_id,
            session_id: &r.session_id,
            agent_id: &r.agent_id,
            project_id: r.project_id.as_deref(),
            effort: r.effort(),
            rule: HonorRule {
                id: &r.rule_id,
                version: r.rule_version,
                group: &r.rule_group,
                specificity: r.rule_specificity,
                weight: r.rule_weight,
            },
            timestamp: DateTime::parse_from_rfc3339(&r.occurred_at)
                .map(|t| t.with_timezone(&Utc))
                .unwrap_or_default(),
            sequence: r.seq,
            related_result_id: r.related_result_id.as_deref(),
            corrected_sequence: if r.corrects {
                r.related_result_id
                    .as_deref()
                    .and_then(|id| by_result.get(id).copied())
            } else {
                None
            },
            published: r.published,
        })
        .collect()
}

/// History numbers of one moment: median and sample size per view, and the session score.
struct Values {
    project: Option<(f64, usize)>,
    agent: Option<(f64, usize)>,
    effort: Option<(f64, usize)>,
    session: Option<(f64, usize)>,
}

fn values(
    rows: &[Row],
    owner: &str,
    session: &str,
    agent: &str,
    project: Option<&str>,
    effort: Effort,
    epochs: EpochStarts,
) -> Values {
    let events = to_events(rows, owner);
    let scores = calculate(
        &events,
        HonorQuery {
            owner_id: owner,
            session_id: session,
            agent_id: agent,
            project_id: project,
            effort,
            epochs,
        },
    );
    let view = |h: &Option<History<'_>>| h.as_ref().map(|h| (h.median, h.contributions.len()));
    let facts = rows
        .iter()
        .filter(|r| r.session_id == session && r.agent_id == agent)
        .count();
    Values {
        project: view(&scores.project),
        agent: view(&scores.agent),
        effort: view(&scores.effort),
        session: (facts > 0).then(|| (f64::from(scores.session.score()), facts)),
    }
}

/// One line of a journal, as queued in the index.
struct Line<'a> {
    event: &'a str,
    ts: String,
    scope: Scope,
    key: String,
    epoch: u32,
    kind: &'a str,
    rule: Option<&'a str>,
    weight: i32,
    before: Value,
    after: Value,
    n: Option<usize>,
    effort_from: Option<&'a str>,
    effort_to: Option<&'a str>,
    reason: &'a str,
}

impl Line<'_> {
    fn queue(&self, conn: &Connection) -> Result<(), AgentError> {
        let body = json!({
            "v": 1,
            "ts": self.ts,
            "event": self.event,
            "scope": self.scope.as_str(),
            "key": self.key,
            "epoch": self.epoch,
            "kind": self.kind,
            "rule": self.rule,
            "weight": self.weight,
            "before": self.before,
            "after": self.after,
            "n": self.n,
            "effort_from": self.effort_from,
            "effort_to": self.effort_to,
            "reason": self.reason,
        });
        let dedup = format!(
            "{}|{}|{}|{}|{}",
            self.event,
            self.scope.as_str(),
            self.key,
            self.epoch,
            self.kind
        );
        conn.execute(
            "INSERT OR IGNORE INTO journal \
             (dedup, file, line, ts, event_id, scope, key, epoch, kind, rule, weight, reason) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                dedup,
                self.scope.file(),
                body.to_string(),
                self.ts,
                self.event,
                self.scope.as_str(),
                self.key,
                self.epoch,
                self.kind,
                self.rule,
                self.weight,
                self.reason,
            ],
        )
        .map_err(io("queue a journal line"))?;
        Ok(())
    }
}

fn meta(conn: &Connection, name: &str) -> Result<String, AgentError> {
    conn.execute(
        "INSERT OR IGNORE INTO meta (name, value) VALUES (?1, ?2)",
        params![name, uuid::Uuid::new_v4().simple().to_string()],
    )
    .map_err(io("write the index meta"))?;
    conn.query_row("SELECT value FROM meta WHERE name = ?1", [name], |r| {
        r.get(0)
    })
    .map_err(io("read the index meta"))
}

/// The current epoch number and its first eligible sequence.
fn epoch_of(conn: &Connection, scope: Scope, key: &str) -> Result<(u32, u64), AgentError> {
    let found = conn
        .query_row(
            "SELECT epoch, start_seq FROM epochs WHERE scope = ?1 AND key = ?2 \
             ORDER BY epoch DESC LIMIT 1",
            params![scope.as_str(), key],
            |r| Ok((r.get::<_, i64>(0)? as u32, r.get::<_, i64>(1)? as u64)),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
        .map_err(io("read epochs"))?;
    Ok(found.unwrap_or((1, 0)))
}

struct Epochs {
    starts: EpochStarts,
    project: u32,
    agent: u32,
    effort: u32,
}

fn epochs_for(
    conn: &Connection,
    agent: &str,
    project: Option<&str>,
    effort: Effort,
) -> Result<Epochs, AgentError> {
    let (project_epoch, project_start) = match project {
        Some(id) => epoch_of(conn, Scope::Project, id)?,
        None => (1, 0),
    };
    let (agent_epoch, agent_start) = epoch_of(conn, Scope::Agent, agent)?;
    let (effort_epoch, effort_start) = epoch_of(conn, Scope::Effort, &effort_key(agent, effort))?;
    Ok(Epochs {
        starts: EpochStarts {
            project: project_start,
            agent: agent_start,
            effort: effort_start,
        },
        project: project_epoch,
        agent: agent_epoch,
        effort: effort_epoch,
    })
}

/// The published facts that can change the scores of an agent: its own and those of its
/// project. Equal to all rows for `calculate`, which looks at nothing else.
fn load_relevant(
    conn: &Connection,
    agent: &str,
    project: Option<&str>,
) -> Result<Vec<Row>, AgentError> {
    let read = |sql: String, args: &[&dyn rusqlite::ToSql]| -> Result<Vec<Row>, AgentError> {
        let mut stmt = conn.prepare(&sql).map_err(io("read facts"))?;
        let rows = stmt
            .query_map(args, |r| Row::from_sql(r, true))
            .map_err(io("read facts"))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(io("read facts"))?;
        Ok(rows)
    };
    match project {
        Some(project) => read(
            format!(
                "SELECT {COLUMNS} FROM events WHERE agent_id = ?1 OR project_id = ?2 ORDER BY seq"
            ),
            &[&agent, &project],
        ),
        None => read(
            format!("SELECT {COLUMNS} FROM events WHERE agent_id = ?1 ORDER BY seq"),
            &[&agent],
        ),
    }
}

fn load_rows(conn: &Connection, table: &str, published: bool) -> Result<Vec<Row>, AgentError> {
    let sql = format!("SELECT {COLUMNS} FROM {table} ORDER BY seq");
    let mut stmt = conn.prepare(&sql).map_err(io("read facts"))?;
    let rows = stmt
        .query_map([], |r| Row::from_sql(r, published))
        .map_err(io("read facts"))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(io("read facts"))?;
    Ok(rows)
}

/// Appends a line to a journal. The path is never followed through a link and the
/// folder is never created.
fn append_line(dir: &Path, file: &str, line: &str) -> std::io::Result<()> {
    let path = dir.join(file);
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if !meta.file_type().is_file() {
            return Err(std::io::Error::other("the journal is not a regular file"));
        }
    }
    let mut handle = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)?;
    if !handle.metadata()?.is_file() {
        return Err(std::io::Error::other("the journal is not a regular file"));
    }
    handle.write_all(format!("{line}\n").as_bytes())
}

/// The git directory shared by all worktrees of the repository, links resolved.
fn git_common_dir(workspace: &Path) -> Option<PathBuf> {
    let start = workspace.canonicalize().ok()?;
    for dir in start.ancestors() {
        let git = dir.join(".git");
        if git.is_dir() {
            return git.canonicalize().ok();
        }
        if git.is_file() {
            let text = std::fs::read_to_string(&git).ok()?;
            let target = text.trim().strip_prefix("gitdir:")?.trim();
            let gitdir = dir.join(target).canonicalize().ok()?;
            return match std::fs::read_to_string(gitdir.join("commondir")) {
                Ok(common) => gitdir.join(common.trim()).canonicalize().ok(),
                Err(_) => Some(gitdir),
            };
        }
    }
    None
}

impl HonorStore {
    pub fn new(home: impl Into<PathBuf>, journals: impl Into<PathBuf>, enabled: bool) -> Self {
        Self {
            enabled,
            home: home.into(),
            journals: journals.into(),
            index_ready: AtomicBool::new(false),
        }
    }

    /// The shared index of the owner, created with mode 0600. The folder, the mode and the
    /// tables are made once per store; later calls only open the file.
    fn index(&self) -> Result<Connection, AgentError> {
        let path = hermes_config::root_home(&self.home).join("honor.db");
        if self.index_ready.load(Ordering::Acquire) && path.exists() {
            return Connection::open(&path).map_err(io("open the index"));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io("create the index folder"))?;
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io("create the index")(e)),
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(io("protect the index"))?;
        let conn = Connection::open(&path).map_err(io("open the index"))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS events (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                event_id TEXT NOT NULL UNIQUE,
                session_id TEXT NOT NULL,
                action_id TEXT NOT NULL,
                result_id TEXT NOT NULL,
                agent_id TEXT NOT NULL,
                project_id TEXT,
                effort TEXT NOT NULL,
                rule_id TEXT NOT NULL,
                rule_version INTEGER NOT NULL,
                rule_group TEXT NOT NULL,
                rule_specificity INTEGER NOT NULL,
                rule_weight INTEGER NOT NULL,
                related_result_id TEXT,
                corrects INTEGER NOT NULL DEFAULT 0,
                occurred_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS epochs (
                scope TEXT NOT NULL,
                key TEXT NOT NULL,
                epoch INTEGER NOT NULL,
                start_seq INTEGER NOT NULL,
                reason TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (scope, key, epoch)
             );
             CREATE TABLE IF NOT EXISTS journal (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                dedup TEXT NOT NULL UNIQUE,
                file TEXT NOT NULL,
                line TEXT NOT NULL,
                ts TEXT NOT NULL,
                event_id TEXT NOT NULL,
                scope TEXT NOT NULL,
                key TEXT NOT NULL,
                epoch INTEGER NOT NULL,
                kind TEXT NOT NULL,
                rule TEXT,
                weight INTEGER NOT NULL,
                reason TEXT NOT NULL,
                written INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS idx_events_agent ON events(agent_id);
             CREATE INDEX IF NOT EXISTS idx_events_project ON events(project_id);",
        )
        .map_err(io("create the index tables"))?;
        self.index_ready.store(true, Ordering::Release);
        Ok(conn)
    }

    /// The permanent random id of this profile, `None` while the feature is off.
    pub fn agent_id(&self) -> Result<Option<String>, AgentError> {
        if !self.enabled {
            return Ok(None);
        }
        std::fs::create_dir_all(&self.home).map_err(io("create the profile home"))?;
        let path = self.home.join("honor_agent_id");
        let read = |path: &Path| std::fs::read_to_string(path).map(|t| t.trim().to_string());
        if let Ok(id) = read(&path) {
            if !id.is_empty() {
                return Ok(Some(id));
            }
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(id.as_bytes())
                    .map_err(io("write the agent id"))?;
                Ok(Some(id))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                read(&path).map(Some).map_err(io("read the agent id"))
            }
            Err(e) => Err(io("create the agent id")(e)),
        }
    }

    /// The opaque id of the repository of the workspace; `None` outside git.
    pub fn project_id(&self, workspace: &Path) -> Result<Option<String>, AgentError> {
        if !self.enabled {
            return Ok(None);
        }
        let Some(common) = git_common_dir(workspace) else {
            return Ok(None);
        };
        let salt = meta(&self.index()?, "salt")?;
        Ok(Some(opaque(&salt, &common.to_string_lossy())))
    }

    /// Stores an automatic fact. Automatic facts only take honor: a positive weight is refused.
    pub fn record_fact(&self, fact: &HonorFact) -> Result<RecordOutcome, AgentError> {
        if !self.enabled {
            return Ok(RecordOutcome::Disabled);
        }
        if fact.rule_weight > 0 {
            return Err(AgentError::Io(
                "honor record: a positive weight needs the proof of the owner".to_string(),
            ));
        }
        self.insert_fact(fact)
    }

    /// Stores a fact of an explicit owner command, positive or not.
    pub fn record_owner_fact(
        &self,
        _proof: &crate::honor_rules::OwnerProof,
        fact: &HonorFact,
    ) -> Result<RecordOutcome, AgentError> {
        if !self.enabled {
            return Ok(RecordOutcome::Disabled);
        }
        self.insert_fact(fact)
    }

    fn insert_fact(&self, fact: &HonorFact) -> Result<RecordOutcome, AgentError> {
        let mut conn = SessionPersistence::new(&self.home).open_honor()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(io("lock sessions db"))?;
        let inserted = tx
            .execute(
                "INSERT OR IGNORE INTO honor_facts (event_id, session_id, action_id, result_id, \
                 agent_id, project_id, effort, rule_id, rule_version, rule_group, \
                 rule_specificity, rule_weight, related_result_id, corrects, occurred_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![
                    fact.event_id,
                    fact.session_id,
                    fact.action_id,
                    fact.result_id,
                    fact.agent_id,
                    fact.project_id,
                    fact.effort.as_str(),
                    fact.rule_id,
                    fact.rule_version,
                    fact.rule_group,
                    fact.rule_specificity,
                    fact.rule_weight,
                    fact.related_result_id,
                    fact.corrects,
                    fact.timestamp.to_rfc3339_opts(SecondsFormat::Secs, true),
                ],
            )
            .map_err(io("store a fact"))?;
        if inserted == 0 {
            return Ok(RecordOutcome::Duplicate);
        }
        let seq = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO honor_queue (fact_seq, queued_at) VALUES (?1, ?2)",
            params![seq, Utc::now().to_rfc3339()],
        )
        .map_err(io("queue a fact"))?;
        tx.commit().map_err(io("commit a fact"))?;
        Ok(RecordOutcome::Recorded)
    }

    /// Moves the queued facts into the shared index and writes their journal lines.
    pub fn publish_pending(&self) -> Result<PublishReport, AgentError> {
        if !self.enabled {
            return Ok(PublishReport::default());
        }
        let local = SessionPersistence::new(&self.home).open_honor()?;
        let queued = {
            let sql = format!(
                "SELECT {COLUMNS} FROM honor_facts WHERE seq IN (SELECT fact_seq FROM honor_queue) \
                 ORDER BY seq"
            );
            let mut stmt = local.prepare(&sql).map_err(io("read the queue"))?;
            let rows = stmt
                .query_map([], |r| Row::from_sql(r, false))
                .map_err(io("read the queue"))?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(io("read the queue"))?;
            rows
        };
        let mut report = PublishReport::default();
        if !queued.is_empty() {
            let mut index = self.index()?;
            for item in queued {
                let tx = index
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(io("lock the index"))?;
                let published = Self::publish_one(&tx, &item)?;
                tx.commit().map_err(io("commit to the index"))?;
                // The queue row goes only after the index has the fact.
                local
                    .execute(
                        "DELETE FROM honor_queue WHERE fact_seq = ?1",
                        [item.seq as i64],
                    )
                    .map_err(io("confirm the queue"))?;
                if published {
                    report.published += 1;
                } else {
                    report.already_known += 1;
                }
            }
        }
        report.journal = self.flush_journals()?;
        Ok(report)
    }

    fn publish_one(tx: &rusqlite::Transaction<'_>, local: &Row) -> Result<bool, AgentError> {
        let salt = meta(tx, "salt")?;
        let owner = meta(tx, "owner")?;
        let mut rows = load_relevant(tx, &local.agent_id, local.project_id.as_deref())?;
        let mut row = local.clone();
        row.session_id = opaque(&salt, &local.session_id);
        row.action_id = opaque(&salt, &local.action_id);
        row.result_id = opaque(&salt, &local.result_id);
        row.related_result_id = local
            .related_result_id
            .as_deref()
            .map(|id| opaque(&salt, id));
        row.published = true;
        let inserted = tx
            .execute(
                "INSERT OR IGNORE INTO events (event_id, session_id, action_id, result_id, \
                 agent_id, project_id, effort, rule_id, rule_version, rule_group, \
                 rule_specificity, rule_weight, related_result_id, corrects, occurred_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![
                    row.event_id,
                    row.session_id,
                    row.action_id,
                    row.result_id,
                    row.agent_id,
                    row.project_id,
                    row.effort,
                    row.rule_id,
                    row.rule_version,
                    row.rule_group,
                    row.rule_specificity,
                    row.rule_weight,
                    row.related_result_id,
                    row.corrects,
                    row.occurred_at,
                ],
            )
            .map_err(io("publish a fact"))?;
        if inserted == 0 {
            return Ok(false);
        }
        row.seq = tx.last_insert_rowid() as u64;
        let effort = row.effort();
        let epochs = epochs_for(tx, &row.agent_id, row.project_id.as_deref(), effort)?;
        let calc = |rows: &[Row]| {
            values(
                rows,
                &owner,
                &row.session_id,
                &row.agent_id,
                row.project_id.as_deref(),
                effort,
                epochs.starts,
            )
        };
        let before = calc(&rows);
        rows.push(row.clone());
        let after = calc(&rows);
        let mut scopes = vec![
            (
                Scope::Agent,
                row.agent_id.clone(),
                epochs.agent,
                before.agent,
                after.agent,
            ),
            (
                Scope::Effort,
                effort_key(&row.agent_id, effort),
                epochs.effort,
                before.effort,
                after.effort,
            ),
            (
                Scope::Session,
                format!("{}:{}", row.session_id, row.agent_id),
                1,
                before.session,
                after.session,
            ),
        ];
        if let Some(project) = &row.project_id {
            scopes.insert(
                0,
                (
                    Scope::Project,
                    project.clone(),
                    epochs.project,
                    before.project,
                    after.project,
                ),
            );
        }
        for (scope, key, epoch, before, after) in scopes {
            Line {
                event: &row.event_id,
                ts: row.occurred_at.clone(),
                scope,
                key,
                epoch,
                kind: "score",
                rule: Some(&row.rule_id),
                weight: row.rule_weight,
                before: opt_number(before.map(|v| v.0)),
                after: opt_number(after.map(|v| v.0)),
                n: after.map(|v| v.1),
                effort_from: Some(effort.as_str()),
                effort_to: Some(effort.as_str()),
                reason: crate::honor_rules::reason_of(&row.rule_id),
            }
            .queue(tx)?;
        }
        Ok(true)
    }

    /// The scores for a query, or `None` while the feature is off.
    pub fn scores(&self, request: &ScoreRequest<'_>) -> Result<Option<ScoreSnapshot>, AgentError> {
        if !self.enabled {
            return Ok(None);
        }
        let index = self.index()?;
        let salt = meta(&index, "salt")?;
        let owner_id = meta(&index, "owner")?;
        let mut rows = load_relevant(&index, request.agent_id, request.project_id)?;
        let epochs = epochs_for(&index, request.agent_id, request.project_id, request.effort)?;
        let local = SessionPersistence::new(&self.home).open_honor()?;
        let session_key = opaque(&salt, request.session_id);
        let pending_facts: i64 = local
            .query_row("SELECT COUNT(*) FROM honor_queue", [], |r| r.get(0))
            .map_err(io("count the queue"))?;
        let known: BTreeSet<String> = rows.iter().map(|r| r.event_id.clone()).collect();
        // Local facts come after every published one, also those that this query skips.
        let base: u64 = index
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| {
                r.get::<_, i64>(0)
            })
            .map_err(io("read the last fact"))? as u64
            + 1;
        let sql = format!("SELECT {COLUMNS} FROM honor_facts WHERE session_id = ?1 ORDER BY seq");
        let mut stmt = local.prepare(&sql).map_err(io("read session facts"))?;
        let own = stmt
            .query_map([request.session_id], |r| Row::from_sql(r, false))
            .map_err(io("read session facts"))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(io("read session facts"))?;
        for mut fact in own.into_iter().filter(|f| !known.contains(&f.event_id)) {
            fact.session_id = session_key.clone();
            fact.action_id = opaque(&salt, &fact.action_id);
            fact.result_id = opaque(&salt, &fact.result_id);
            fact.related_result_id = fact
                .related_result_id
                .as_deref()
                .map(|id| opaque(&salt, id));
            fact.seq += base;
            rows.push(fact);
        }
        Ok(Some(ScoreSnapshot {
            owner_id,
            epochs: epochs.starts,
            rows,
            session_key,
            agent_id: request.agent_id.to_string(),
            project_id: request.project_id.map(str::to_string),
            effort: request.effort,
            pending_facts: pending_facts as usize,
        }))
    }

    /// Starts a new epoch for one key. Returns its number, `None` while the feature is off.
    pub fn reset_key(
        &self,
        key: &HonorKey,
        reason: ResetReason,
    ) -> Result<Option<u32>, AgentError> {
        if !self.enabled {
            return Ok(None);
        }
        // Queued facts belong to the epoch that is closing, not to the new one.
        self.publish_pending()?;
        let mut index = self.index()?;
        let tx = index
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(io("lock the index"))?;
        let owner = meta(&tx, "owner")?;
        let (scope, name) = key.parts();
        let (old, _) = epoch_of(&tx, scope, &name)?;
        let epoch = old + 1;
        let rows = load_rows(&tx, "events", true)?;
        let start = rows.iter().map(|r| r.seq).max().unwrap_or(0) + 1;
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        tx.execute(
            "INSERT INTO epochs (scope, key, epoch, start_seq, reason, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                scope.as_str(),
                name,
                epoch,
                start as i64,
                reason.as_str(),
                now
            ],
        )
        .map_err(io("start an epoch"))?;
        let (agent, project, effort) = match key {
            HonorKey::Project(id) => ("", Some(id.as_str()), Effort::from_sent(None)),
            HonorKey::Agent(id) => (id.as_str(), None, Effort::from_sent(None)),
            HonorKey::Effort { agent_id, effort } => (agent_id.as_str(), None, *effort),
        };
        let seen = values(
            &rows,
            &owner,
            "",
            agent,
            project,
            effort,
            EpochStarts::default(),
        );
        let previous = match scope {
            Scope::Project => seen.project,
            Scope::Agent => seen.agent,
            _ => seen.effort,
        };
        let event = uuid::Uuid::new_v4().simple().to_string();
        Line {
            event: &event,
            ts: now,
            scope,
            key: name,
            epoch,
            kind: "reset",
            rule: None,
            weight: 0,
            before: opt_number(previous.map(|v| v.0)),
            after: Value::Null,
            n: Some(0),
            effort_from: (scope == Scope::Effort).then(|| effort.as_str()),
            effort_to: (scope == Scope::Effort).then(|| effort.as_str()),
            reason: reason.as_str(),
        }
        .queue(&tx)?;
        tx.commit().map_err(io("commit an epoch"))?;
        let _ = self.flush_journals();
        Ok(Some(epoch))
    }

    /// Writes an `effort_change` line to the effort journal only. `false` for a repeat or
    /// while the feature is off.
    pub fn record_effort_change(&self, change: &EffortChange) -> Result<bool, AgentError> {
        if !self.enabled {
            return Ok(false);
        }
        let mut index = self.index()?;
        let tx = index
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(io("lock the index"))?;
        let owner = meta(&tx, "owner")?;
        let rows = load_rows(&tx, "events", true)?;
        let epochs = epochs_for(&tx, &change.agent_id, None, change.to)?;
        let now = values(
            &rows,
            &owner,
            "",
            &change.agent_id,
            None,
            change.to,
            epochs.starts,
        );
        let level = opt_number(now.effort.map(|v| v.0));
        let before = tx
            .query_row("SELECT COUNT(*) FROM journal", [], |r| r.get::<_, i64>(0))
            .map_err(io("count the journal"))?;
        Line {
            event: &change.event_id,
            ts: change.timestamp.to_rfc3339_opts(SecondsFormat::Secs, true),
            scope: Scope::Effort,
            key: effort_key(&change.agent_id, change.to),
            epoch: epochs.effort,
            kind: "effort_change",
            rule: None,
            weight: 0,
            before: level.clone(),
            after: level,
            n: now.effort.map(|v| v.1),
            effort_from: Some(change.from.as_str()),
            effort_to: Some(change.to.as_str()),
            reason: change.reason.as_str(),
        }
        .queue(&tx)?;
        let after = tx
            .query_row("SELECT COUNT(*) FROM journal", [], |r| r.get::<_, i64>(0))
            .map_err(io("count the journal"))?;
        tx.commit().map_err(io("commit a change"))?;
        let _ = self.flush_journals();
        Ok(after > before)
    }

    /// The last changes of scores, newest first.
    pub fn recent_changes(&self, limit: usize) -> Result<Vec<ChangeRecord>, AgentError> {
        if !self.enabled {
            return Ok(Vec::new());
        }
        let index = self.index()?;
        let mut stmt = index
            .prepare(
                "SELECT ts, event_id, scope, key, epoch, kind, rule, weight, reason, written \
                 FROM journal ORDER BY id DESC LIMIT ?1",
            )
            .map_err(io("read changes"))?;
        let records = stmt
            .query_map([limit as i64], |r| {
                Ok(ChangeRecord {
                    timestamp: r.get(0)?,
                    event_id: r.get(1)?,
                    scope: r.get(2)?,
                    key: r.get(3)?,
                    epoch: r.get::<_, i64>(4)? as u32,
                    kind: r.get(5)?,
                    rule: r.get(6)?,
                    weight: r.get::<_, i64>(7)? as i32,
                    reason: r.get(8)?,
                    written: r.get::<_, i64>(9)? != 0,
                })
            })
            .map_err(io("read changes"))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(io("read changes"))?;
        Ok(records)
    }

    /// Writes the queued journal lines. A file that cannot be written keeps its lines in the
    /// queue, in order, for the next call.
    pub fn flush_journals(&self) -> Result<JournalFlush, AgentError> {
        if !self.enabled {
            return Ok(JournalFlush::default());
        }
        let index = self.index()?;
        let pending: Vec<(i64, String, String)> = {
            let mut stmt = index
                .prepare("SELECT id, file, line FROM journal WHERE written = 0 ORDER BY id")
                .map_err(io("read the journal queue"))?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(io("read the journal queue"))?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(io("read the journal queue"))?;
            rows
        };
        let mut flush = JournalFlush::default();
        let mut blocked = BTreeSet::new();
        for (id, file, line) in pending {
            if blocked.contains(&file) {
                flush.pending += 1;
                continue;
            }
            match append_line(&self.journals, &file, &line) {
                Ok(()) => {
                    index
                        .execute("UPDATE journal SET written = 1 WHERE id = ?1", [id])
                        .map_err(io("confirm a journal line"))?;
                    flush.written += 1;
                }
                Err(e) => {
                    tracing::warn!(
                        "honor journal {file} is not writable, the line stays queued: {e}"
                    );
                    blocked.insert(file);
                    flush.pending += 1;
                }
            }
        }
        Ok(flush)
    }
}

#[cfg(test)]
mod tests;
