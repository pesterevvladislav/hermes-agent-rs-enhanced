//! Agents dock model: child sub-agent rows read from the lineage records
//! under `$HERMES_HOME/subagents` (reference `lib/subagentGlyph.ts`,
//! `lib/agentRows.ts`, `components/agentsPanel.tsx`).

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, Utc};
use hermes_agent::sub_agent_orchestrator::steps_path;
use hermes_core::Message;

/// Maximum rows of the expanded agents dock (reference `PANEL_MAX_ROWS`).
pub const PANEL_MAX_ROWS: usize = 5;

/// Status vocabulary of the agents dock (reference `subagentGlyph.ts:16-34`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentStatus {
    Running,
    Queued,
    Dispatched,
    Finalizing,
    Completed,
    Interrupted,
    Cancelled,
    Rejected,
    Failed,
    Timeout,
    Error,
    Unknown,
}

impl SubagentStatus {
    /// Map the lineage record status of hermes-agent onto the dock vocabulary.
    pub fn from_lineage(raw: &str) -> Self {
        match raw {
            "started" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "timeout" => Self::Timeout,
            _ => Self::Unknown,
        }
    }

    pub fn glyph(self) -> char {
        match self {
            Self::Running => '●',
            Self::Queued | Self::Dispatched => '○',
            Self::Finalizing => '◐',
            Self::Completed => '✓',
            Self::Interrupted | Self::Cancelled => '■',
            Self::Rejected => '⊘',
            Self::Failed => '✗',
            Self::Timeout => '⌛',
            Self::Error => '⚠',
            Self::Unknown => '·',
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Queued => "queued",
            Self::Dispatched => "dispatched",
            Self::Finalizing => "finalizing",
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
            Self::Rejected => "rejected",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::Error => "error",
            Self::Unknown => "unknown",
        }
    }

    /// Not in a terminal state yet.
    pub fn live(self) -> bool {
        matches!(
            self,
            Self::Running | Self::Queued | Self::Dispatched | Self::Finalizing
        )
    }
}

/// One child agent as the dock shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct SubagentRow {
    pub id: String,
    pub task: String,
    /// «provider:model · effort» as far as the record knows; empty when unknown.
    pub meta: String,
    pub depth: u32,
    pub status: SubagentStatus,
    pub elapsed_secs: u64,
    /// When the child started; absolute time for the Gantt view.
    pub started_at: DateTime<Utc>,
    /// When the child settled; `None` while it runs.
    pub ended_at: Option<DateTime<Utc>>,
    /// Why the child failed.
    pub error: Option<String>,
    /// The session that started the child; a child of a child names the child session here.
    pub parent_session_id: Option<String>,
}

/// The work of one child, read from the file next to its record.
#[derive(Debug, Default)]
pub struct Steps {
    id: String,
    /// Bytes of the file that are in `messages`.
    read: u64,
    messages: Vec<Message>,
}

impl Steps {
    /// Reads what the child `id` wrote since the last call. Returns true for new steps.
    pub fn follow(&mut self, dir: &Path, id: &str) -> bool {
        if self.id != id {
            *self = Self {
                id: id.to_owned(),
                ..Self::default()
            };
        }
        let mut new = Vec::new();
        let read = std::fs::File::open(steps_path(dir, id)).and_then(|mut file| {
            file.seek(SeekFrom::Start(self.read))?;
            file.read_to_end(&mut new)
        });
        // The child can be in the middle of the last line.
        let Some(end) = new.iter().rposition(|byte| *byte == b'\n') else {
            return false;
        };
        if read.is_err() {
            return false;
        }
        self.read += end as u64 + 1;
        self.messages.extend(
            new[..end]
                .split(|byte| *byte == b'\n')
                .filter_map(|line| serde_json::from_slice::<Message>(line).ok()),
        );
        true
    }

    /// The steps of the child `id`; empty before the first `follow` of it.
    pub fn of(&self, id: &str) -> &[Message] {
        if self.id == id {
            &self.messages
        } else {
            &[]
        }
    }
}

/// Position of the text in the window of a child.
#[derive(Debug, Clone, Copy, Default)]
pub struct Scroll {
    /// First row on the screen, counted from the start of the text, so that a new step does
    /// not move the text. `None` follows the newest row.
    top: Option<usize>,
    /// First row of the last page, and the rows of a page, as the last drawing measured them.
    last: usize,
    page: usize,
}

impl Scroll {
    pub fn by(&mut self, rows: isize) {
        let top = self
            .top
            .map_or(self.last, |top| top.min(self.last))
            .saturating_add_signed(rows);
        self.top = (top < self.last).then_some(top);
    }

    /// Rows of one page, as a distance for [`Scroll::by`].
    pub fn page(self) -> isize {
        self.page.max(1) as isize
    }

    /// Takes the sizes of a drawing and returns the first row to draw.
    pub fn measure(&mut self, rows: usize, page: usize) -> usize {
        self.last = rows.saturating_sub(page);
        self.page = page;
        self.top.map_or(self.last, |top| top.min(self.last))
    }
}

impl SubagentRow {
    /// `(offset, length)` of this row's bar in the shared Gantt window, in
    /// columns of `width`. Running rows end at the window end.
    pub fn gantt_span(
        &self,
        window_start: DateTime<Utc>,
        window_end: DateTime<Utc>,
        width: usize,
    ) -> (usize, usize) {
        if width == 0 {
            return (0, 0);
        }
        let total = (window_end - window_start).num_milliseconds().max(1) as f64;
        let start = (self.started_at - window_start).num_milliseconds().max(0) as f64 / total;
        let end = (self.ended_at.unwrap_or(window_end) - window_start)
            .num_milliseconds()
            .max(0) as f64
            / total;
        let offset = ((start * width as f64).floor() as usize).min(width - 1);
        let length = (((end - start) * width as f64).round() as usize)
            .max(1)
            .min(width - offset);
        (offset, length)
    }
}

/// Shared window of the Gantt view: earliest start to latest end (`now`
/// closes the running rows). `None` for an empty list.
pub fn gantt_window(
    rows: &[SubagentRow],
    now: DateTime<Utc>,
) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let start = rows.iter().map(|row| row.started_at).min()?;
    let end = rows
        .iter()
        .map(|row| row.ended_at.unwrap_or(now))
        .max()?
        .max(start);
    Some((start, end))
}

/// Reference `dockRowLimit`: `max(1, min(5, floor((rows - 10) / 6)))`.
pub fn dock_row_limit(rows: u16) -> usize {
    (usize::from(rows).saturating_sub(10) / 6).clamp(1, PANEL_MAX_ROWS)
}

/// Overlay sort modes (reference `SortMode`). `tools-desc` is not ported:
/// the lineage records carry no tool counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortMode {
    #[default]
    DepthFirst,
    DurationDesc,
    Status,
}

impl SortMode {
    pub fn next(self) -> Self {
        match self {
            Self::DepthFirst => Self::DurationDesc,
            Self::DurationDesc => Self::Status,
            Self::Status => Self::DepthFirst,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::DepthFirst => "depth",
            Self::DurationDesc => "duration",
            Self::Status => "status",
        }
    }
}

/// Overlay filter modes (reference `FilterMode`). `leaf` is not ported:
/// the lineage rows keep no parent links.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterMode {
    #[default]
    All,
    Failed,
    Running,
}

impl FilterMode {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Failed,
            Self::Failed => Self::Running,
            Self::Running => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Failed => "failed",
            Self::Running => "running",
        }
    }

    fn matches(self, row: &SubagentRow) -> bool {
        match self {
            Self::All => true,
            Self::Failed => matches!(
                row.status,
                SubagentStatus::Failed
                    | SubagentStatus::Timeout
                    | SubagentStatus::Error
                    | SubagentStatus::Rejected
            ),
            Self::Running => row.status.live(),
        }
    }
}

/// Reference `prepareRows`: keep the filtered rows in the chosen order.
pub fn prepare_rows(rows: &[SubagentRow], sort: SortMode, filter: FilterMode) -> Vec<SubagentRow> {
    let mut rows: Vec<SubagentRow> = rows
        .iter()
        .filter(|row| filter.matches(row))
        .cloned()
        .collect();
    match sort {
        SortMode::DepthFirst => {
            rows.sort_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.id.cmp(&b.id)))
        }
        SortMode::DurationDesc => rows.sort_by_key(|row| std::cmp::Reverse(row.elapsed_secs)),
        SortMode::Status => rows.sort_by(|a, b| {
            (u8::from(!a.status.live()), a.status.label(), &a.id).cmp(&(
                u8::from(!b.status.live()),
                b.status.label(),
                &b.id,
            ))
        }),
    }
    rows
}

/// Read the lineage records written under `dir`.
///
/// A missing directory or an unreadable record is an empty result, never an
/// error: the dock is an inspector, not a dependency of the session.
pub fn read_lineage(dir: &Path) -> Vec<SubagentRow> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let now = Utc::now();
    let mut rows: Vec<SubagentRow> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            // The files with the steps are next to the records and can be large.
            if path.extension().is_none_or(|extension| extension != "json") {
                return None;
            }
            let text = std::fs::read_to_string(path).ok()?;
            let file: LineageFile = serde_json::from_str(&text).ok()?;
            let started = parse_time(&file.started_at)?;
            let ended = file.ended_at.as_deref().and_then(parse_time);
            let meta = lineage_meta(&file);
            Some(SubagentRow {
                id: file.sub_agent_id,
                task: file.title.unwrap_or(file.task),
                meta,
                depth: file.depth,
                status: SubagentStatus::from_lineage(&file.status),
                elapsed_secs: (ended.unwrap_or(now) - started).num_seconds().max(0) as u64,
                started_at: started,
                ended_at: ended,
                error: file.error,
                parent_session_id: file.parent_session_id,
            })
        })
        .collect();
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    rows
}

/// The records of one chat: the children that the chat started, and the children of those.
pub fn read_chat_lineage(dir: &Path, chat_id: &str) -> Vec<SubagentRow> {
    let mut rows = read_lineage(dir);
    rows.retain(|row| belongs_to_chat(row, chat_id));
    rows
}

/// Whether a child belongs to the chat. A child session id is `<parent session id>::<child id>`,
/// so the children of a child carry the id of the chat before `::`. A plain prefix of
/// another chat id does not count, and a record without a parent belongs to no chat.
pub fn belongs_to_chat(row: &SubagentRow, chat_id: &str) -> bool {
    let Some(parent) = row.parent_session_id.as_deref() else {
        return false;
    };
    !chat_id.is_empty()
        && parent
            .strip_prefix(chat_id)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
}

fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// Flat subset of `SubAgentLineage` that the dock reads.
#[derive(serde::Deserialize)]
struct LineageFile {
    sub_agent_id: String,
    task: String,
    #[serde(default)]
    title: Option<String>,
    status: String,
    depth: u32,
    started_at: String,
    ended_at: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    reasoning_effort: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    parent_session_id: Option<String>,
}

/// «provider:model · effort»; parts the record lacks are left out.
fn lineage_meta(file: &LineageFile) -> String {
    let model = match (&file.provider, &file.model) {
        (Some(provider), Some(model)) if !model.starts_with(&format!("{provider}:")) => {
            format!("{provider}:{model}")
        }
        (_, Some(model)) => model.clone(),
        (Some(provider), None) => provider.clone(),
        (None, None) => String::new(),
    };
    match (&file.reasoning_effort, model.is_empty()) {
        (Some(effort), true) => effort.clone(),
        (Some(effort), false) => format!("{model} · {effort}"),
        (None, _) => model,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_status_has_its_reference_glyph() {
        let table = [
            (SubagentStatus::Running, '●'),
            (SubagentStatus::Queued, '○'),
            (SubagentStatus::Dispatched, '○'),
            (SubagentStatus::Finalizing, '◐'),
            (SubagentStatus::Completed, '✓'),
            (SubagentStatus::Interrupted, '■'),
            (SubagentStatus::Cancelled, '■'),
            (SubagentStatus::Rejected, '⊘'),
            (SubagentStatus::Failed, '✗'),
            (SubagentStatus::Timeout, '⌛'),
            (SubagentStatus::Error, '⚠'),
            (SubagentStatus::Unknown, '·'),
        ];
        for (status, glyph) in table {
            assert_eq!(status.glyph(), glyph, "{}", status.label());
        }
        assert_eq!(
            SubagentStatus::from_lineage("started"),
            SubagentStatus::Running
        );
        assert_eq!(
            SubagentStatus::from_lineage("timeout"),
            SubagentStatus::Timeout
        );
        assert_eq!(
            SubagentStatus::from_lineage("mystery"),
            SubagentStatus::Unknown
        );
    }

    #[test]
    fn dock_row_limit_follows_the_reference_formula() {
        assert_eq!(dock_row_limit(10), 1);
        assert_eq!(dock_row_limit(15), 1);
        assert_eq!(dock_row_limit(22), 2);
        assert_eq!(dock_row_limit(40), 5);
        assert_eq!(dock_row_limit(200), 5);
    }

    #[test]
    fn gantt_spans_share_one_timeline() {
        let time = |raw: &str| {
            DateTime::parse_from_rfc3339(raw)
                .unwrap()
                .with_timezone(&Utc)
        };
        let row = |id: &str, start: &str, end: Option<&str>| SubagentRow {
            id: id.to_owned(),
            task: id.to_owned(),
            meta: String::new(),
            depth: 1,
            status: SubagentStatus::Running,
            elapsed_secs: 0,
            started_at: time(start),
            ended_at: end.map(time),
            error: None,
            parent_session_id: None,
        };
        let rows = vec![
            row("a", "2026-12-17T10:00:00Z", Some("2026-12-17T10:00:50Z")),
            row("b", "2026-12-17T10:00:25Z", None),
        ];
        let now = time("2026-12-17T10:01:40Z");
        let (start, end) = gantt_window(&rows, now).unwrap();
        assert_eq!(start, time("2026-12-17T10:00:00Z"));
        assert_eq!(end, now);
        // A 100 s window over 10 columns: a covers the first half, b starts
        // at 25 s and runs to the end.
        assert_eq!(rows[0].gantt_span(start, end, 10), (0, 5));
        assert_eq!(rows[1].gantt_span(start, end, 10), (2, 8));
        assert!(gantt_window(&[], now).is_none());
    }

    #[test]
    fn sort_and_filter_modes_reshape_the_overlay_list() {
        let time = || Utc::now();
        let row = |id: &str, status: SubagentStatus, depth: u32, elapsed_secs: u64| SubagentRow {
            id: id.to_owned(),
            task: format!("task {id}"),
            meta: String::new(),
            depth,
            status,
            elapsed_secs,
            started_at: time(),
            ended_at: None,
            error: None,
            parent_session_id: None,
        };
        let rows = vec![
            row("subagent-a", SubagentStatus::Running, 1, 30),
            row("subagent-b", SubagentStatus::Failed, 2, 90),
            row("subagent-c", SubagentStatus::Completed, 1, 5),
        ];

        let ids = |rows: Vec<SubagentRow>| rows.into_iter().map(|row| row.id).collect::<Vec<_>>();
        assert_eq!(
            ids(prepare_rows(&rows, SortMode::DepthFirst, FilterMode::All)),
            ["subagent-a", "subagent-c", "subagent-b"]
        );
        assert_eq!(
            ids(prepare_rows(&rows, SortMode::DurationDesc, FilterMode::All)),
            ["subagent-b", "subagent-a", "subagent-c"]
        );
        assert_eq!(
            ids(prepare_rows(&rows, SortMode::Status, FilterMode::All)),
            ["subagent-a", "subagent-c", "subagent-b"]
        );
        assert_eq!(
            ids(prepare_rows(
                &rows,
                SortMode::DepthFirst,
                FilterMode::Running
            )),
            ["subagent-a"]
        );
        assert_eq!(
            ids(prepare_rows(
                &rows,
                SortMode::DepthFirst,
                FilterMode::Failed
            )),
            ["subagent-b"]
        );
    }

    #[test]
    fn lineage_files_become_rows_with_status_and_elapsed() {
        let dir = tempfile::tempdir().expect("lineage dir");
        std::fs::write(
            dir.path().join("subagent-a.json"),
            serde_json::json!({
                "sub_agent_id": "subagent-a",
                "task": "fix the parser",
                "depth": 1,
                "status": "started",
                "started_at": "2026-12-17T10:00:00Z",
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("subagent-b.json"),
            serde_json::json!({
                "sub_agent_id": "subagent-b",
                "task": "write the test",
                "title": "Parser test",
                "depth": 2,
                "status": "completed",
                "started_at": "2026-12-17T10:00:00Z",
                "ended_at": "2026-12-17T10:01:30Z",
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(dir.path().join("broken.json"), "{not json").unwrap();

        let rows = read_lineage(dir.path());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].status, SubagentStatus::Running);
        assert_eq!(rows[0].task, "fix the parser");
        assert_eq!(rows[1].status, SubagentStatus::Completed);
        // A row shows the title of the call when it has one.
        assert_eq!(rows[1].task, "Parser test");
        assert_eq!(rows[1].elapsed_secs, 90);
        assert!(read_lineage(&dir.path().join("missing")).is_empty());
    }
}
